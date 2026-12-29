import * as childProcess from "child_process";
import * as fs from "fs";
import * as path from "path";
import * as vscode from "vscode";
import {
  projectProcessOwner,
  spawnTrackedProcess,
  terminateProcess,
  trackProcess,
} from "./processSupervisor";
import {
  AUTOMATION_OP,
  AUTOMATION_PROTOCOL_VERSION,
  AUTOMATION_RUNTIME_OPS,
} from "./automationProtocol.generated";
import { commandFailure } from "./studioSyncProtocol";
import { delay, prefixProcessOutput } from "./utils";

const DEFAULT_REQUEST_TIMEOUT_MS = 30 * 60 * 1000;
const MAX_OUTPUT_BUFFER_BYTES = 8 * 1024 * 1024;
const MAX_CHANNEL_WAIT_MS = 30_000;
const BIND_TIMEOUT_MS = 15_000;

type AutomationClientConfig = {
  projectRoot: string;
  placeSelector?: string;
  bridgePorts: string;
  bridgeWaitSeconds: number;
  progressHeartbeatSeconds: number;
};

type AutomationError = {
  c: string;
  m: string;
  rt: 0 | 1;
  n: string;
  d?: unknown;
};

const UNBOUND_OPS = new Set<number>([
  AUTOMATION_OP.collabStart,
  AUTOMATION_OP.collabJoin,
  AUTOMATION_OP.collabStop,
  AUTOMATION_OP.collabStatus,
  AUTOMATION_OP.collabAwareness,
]);

export type CommandRunResult = {
  code: number;
  output: string;
  result?: unknown;
  automationError?: AutomationError;
};

type AutomationResponse = {
  v: typeof AUTOMATION_PROTOCOL_VERSION;
  id: number;
  ok: 0 | 1;
  ms: number;
  r?: unknown;
  e?: AutomationError;
  proxyCancellation?: boolean;
};

type PendingRequest = {
  label: string;
  launchedAt: number;
  lastOutputAt: number;
  sawOutput: boolean;
  output: string;
  resolve: (result: CommandRunResult) => void;
  reject: (error: Error) => void;
  heartbeatTimer?: NodeJS.Timeout;
  timeoutTimer?: NodeJS.Timeout;
  quiet: boolean;
};

export function editorBridgeWaitSeconds(config: AutomationClientConfig): number {
  return Math.max(1, Math.min(MAX_CHANNEL_WAIT_MS / 1_000, Number(config.bridgeWaitSeconds) || 8));
}

function operationRequiresRuntime(op: number, parameters: Record<string, unknown>): boolean {
  if (op === AUTOMATION_OP.liveStatus && parameters.filesOnly === true) {
    return false;
  }
  return AUTOMATION_RUNTIME_OPS.has(op)
    || ((op === AUTOMATION_OP.setProperty || op === AUTOMATION_OP.remove) && parameters.editor === true);
}

export class NoStudioError extends Error {
  public constructor() {
    super("No Studio is open for this project. Open the place in Studio, then try again.");
  }
}

export class AutomationClient {
  private process: childProcess.ChildProcessWithoutNullStreams | undefined;
  private processKey: string | undefined;
  private requestId = 1;
  private outputChunks: Buffer[] = [];
  private outputBufferBytes = 0;
  private ready = false;
  private proxyCancellation = false;
  private readyPromise: Promise<void> | undefined;
  private readyResolve: (() => void) | undefined;
  private readyReject: ((error: Error) => void) | undefined;
  private closePromise: Promise<void> | undefined;
  private stopPromise: Promise<void> | undefined;
  private pending = new Map<number, PendingRequest>();
  private context: { key: string; id: number } | undefined;
  private generation = 0;
  private startedAt = 0;

  public constructor(
    private readonly output: vscode.OutputChannel,
    private readonly ownerRoot: () => string,
    private readonly onProcessStopped?: () => void,
    private readonly onMissingProject?: (projectRoot: string) => Promise<boolean>,
  ) {}

  public isRunning(): boolean {
    return !!this.process
      && !this.process.killed
      && this.process.exitCode === null
      && this.process.signalCode === null;
  }

  public processGeneration(): number {
    return this.generation;
  }

  public async runOperation(
    command: string,
    config: AutomationClientConfig,
    label: string,
    op: number,
    parameters: Record<string, unknown>,
    options: { quietWait?: boolean; timeoutMs?: number; edit?: boolean; poll?: boolean } = {},
  ): Promise<CommandRunResult> {
    await this.ensure(command, config);
    if (op === AUTOMATION_OP.studios || UNBOUND_OPS.has(op)
      || (op === AUTOMATION_OP.studioAudio && parameters.global === true)) {
      return this.send(config, label, op, undefined, parameters, options);
    }
    const requireRuntime = operationRequiresRuntime(op, parameters);
    const waitFrom = options.edit ? this.startedAt : Date.now();
    let contextId = await this.ensureContext(config, requireRuntime, waitFrom, options.poll);
    let result = await this.send(config, label, op, contextId, parameters, options);
    if (result.automationError?.c === "stale_cx") {
      this.context = undefined;
      contextId = await this.ensureContext(config, requireRuntime, waitFrom, options.poll);
      result = await this.send(config, label, op, contextId, parameters, options);
    }
    return result;
  }

  /** The daemon keeps the sourcemap.json of a project that is bound as its files are. */
  public async keepSourcemap(command: string, config: AutomationClientConfig, root: string): Promise<void> {
    await this.ensure(command, config);
    await this.send(
      config,
      "bind",
      AUTOMATION_OP.bind,
      undefined,
      { root, projectOnly: true },
      { quietWait: true },
    );
  }

  public async runReviewedOperation(
    command: string,
    config: AutomationClientConfig,
    label: string,
    op: number,
    parameters: Record<string, unknown>,
    options: { quietWait?: boolean; timeoutMs?: number } = {},
  ): Promise<CommandRunResult> {
    await this.ensure(command, config);
    const requireRuntime = operationRequiresRuntime(op, parameters);
    for (let attempt = 0; attempt < 2; attempt += 1) {
      const contextId = await this.ensureContext(config, requireRuntime);
      const prepared = await this.send(
        config,
        `${label}-review`,
        AUTOMATION_OP.reviewPrepare,
        contextId,
        { op, p: parameters },
        { ...options, quietWait: true },
      );
      if (prepared.automationError?.c === "stale_cx" && attempt === 0) {
        this.context = undefined;
        continue;
      }
      if (prepared.code !== 0) {
        return prepared;
      }
      const result = prepared.result as Record<string, unknown> | undefined;
      const reviewId = typeof result?.reviewId === "string" ? result.reviewId : undefined;
      if (!reviewId) {
        return { code: 1, output: "Review preparation did not return reviewId." };
      }
      const applied = await this.send(
        config,
        label,
        AUTOMATION_OP.reviewApply,
        contextId,
        { reviewId },
        options,
      );
      if (applied.automationError?.c === "stale_cx" && attempt === 0) {
        this.context = undefined;
        continue;
      }
      return applied;
    }
    return { code: 1, output: "Renium context remained stale after rebinding." };
  }

  public async ensure(
    command: string,
    config: AutomationClientConfig,
  ): Promise<void> {
    if (!fs.existsSync(command)) {
      throw new Error(`Required file not found: ${command}`);
    }
    const key = this.daemonKey(command, config);
    if (this.isRunning() && this.processKey === key) {
      await this.awaitReady(config);
      return;
    }
    await this.stop();
    const { child, closed } = spawnTrackedProcess(command, [
      "bd",
      "-w",
      String(Math.max(1, config.bridgeWaitSeconds)),
      "-P",
      config.bridgePorts,
      "--parent-pid",
      String(process.pid),
      "--editor-stdio",
    ], config.projectRoot);
    this.closePromise = closed;
    this.process = child;
    this.generation += 1;
    this.startedAt = Date.now();
    this.processKey = key;
    this.outputChunks = [];
    this.outputBufferBytes = 0;
    this.ready = false;
    this.readyPromise = new Promise<void>((resolve, reject) => {
      this.readyResolve = resolve;
      this.readyReject = reject;
    });
    child.once("spawn", () => {
      this.ready = true;
      this.readyResolve?.();
      this.readyResolve = undefined;
      this.readyReject = undefined;
    });
    child.stdout.on("data", (data: Buffer | string) => this.handleOutput(command, data, false));
    child.stderr.on("data", (data: Buffer | string) => this.handleOutput(`${command}:err`, data, true));
    child.on("error", (error: Error) => {
      this.output.appendLine(`[renium] bridge daemon error: ${error.message}`);
      this.readyReject?.(error);
      this.rejectPending(error);
    });
    child.on("exit", (code: number | null) => {
      const error = new Error(`Persistent bridge daemon exited with code ${code ?? 0}`);
      if (code !== 0 && code !== null) {
        this.output.appendLine(`[renium] bridge daemon exited code=${code}`);
      }
      this.readyReject?.(error);
      this.rejectPending(error);
    });
    child.on("close", () => this.clearProcess(child));
    await this.awaitReady(config);
  }

  public stop(reason = new Error("Persistent bridge daemon was stopped.")): Promise<void> {
    if (this.stopPromise) {
      return this.stopPromise;
    }
    const stop = this.stopProcess(reason);
    const tracked = stop.finally(() => {
      if (this.stopPromise === tracked) {
        this.stopPromise = undefined;
      }
    });
    this.stopPromise = tracked;
    return tracked;
  }

  private daemonKey(command: string, config: AutomationClientConfig): string {
    let binaryMtimeMs = 0;
    try {
      binaryMtimeMs = Math.floor(fs.statSync(command).mtimeMs);
    } catch {
    }
    return JSON.stringify({
      command,
      binaryMtimeMs,
      projectRoot: config.projectRoot,
      bridgePorts: config.bridgePorts,
      bridgeWaitSeconds: Math.max(1, config.bridgeWaitSeconds),
    });
  }

  private async ensureContext(
    config: AutomationClientConfig,
    requireRuntime: boolean,
    waitFrom = Date.now(),
    poll = false,
  ): Promise<number> {
    const key = JSON.stringify({
      projectRoot: path.resolve(config.projectRoot),
      place: config.placeSelector ?? "",
      daemon: this.processKey ?? "",
    });
    if (this.context?.key === key) {
      return this.context.id;
    }
    const waitMs = editorBridgeWaitSeconds(config) * 1_000 + 2_000;
    let deadline = waitFrom + waitMs;
    let observedConnection = false;
    let offeredInit = false;
    while (true) {
      const bound = await this.send(
        config,
        "bind",
        AUTOMATION_OP.bind,
        undefined,
        { root: config.projectRoot, place: config.placeSelector },
        // The first request also starts Renium's background process.
        { quietWait: true, timeoutMs: BIND_TIMEOUT_MS },
      );
      if (bound.code !== 0) {
        // A folder never becomes a project on its own; the user is asked once.
        if (
          bound.automationError?.c === "no_project"
          && !offeredInit
          && this.onMissingProject
          && await this.onMissingProject(config.projectRoot)
        ) {
          offeredInit = true;
          deadline = Date.now() + waitMs;
          continue;
        }
        throw commandFailure(bound, "Opening this project");
      }
      const result = bound.result as Record<string, unknown> | undefined;
      const id = Number(result?.id);
      if (!Number.isSafeInteger(id) || id < 1) {
        throw new Error("Renium bind response omitted the context ID.");
      }
      if (typeof result?.runtimeId === "string" && result.runtimeId.length > 0) {
        this.context = { key, id };
        return id;
      }
      if (!requireRuntime) {
        return id;
      }
      if (poll) {
        throw new NoStudioError();
      }
      if (observedConnection) {
        throw new Error("Connected Studio windows do not match this project's target. Open the paired place or select the intended place, then retry.");
      }
      let runtimeConnected = false;
      do {
        // Renium answers once a Studio connects or this time is over.
        const waitSeconds = Math.max(0, deadline - Date.now()) / 1_000;
        const status = await this.send(
          config,
          "studios",
          AUTOMATION_OP.studios,
          id,
          { waitSeconds },
          { quietWait: true, timeoutMs: waitSeconds * 1_000 + 2_000 },
        );
        if (status.code !== 0) {
          break;
        }
        const studios = status.result as Record<string, unknown> | undefined;
        if (studios?.mayConnect === false) {
          break;
        }
        const clients = studios?.clients;
        if (Array.isArray(clients) && clients.length > 0) {
          runtimeConnected = true;
          observedConnection = true;
          break;
        }
      } while (Date.now() < deadline);
      if (!runtimeConnected) {
        throw new NoStudioError();
      }
    }
  }

  private send(
    config: AutomationClientConfig,
    label: string,
    op: number,
    contextId: number | undefined,
    parameters: Record<string, unknown>,
    options: { quietWait?: boolean; timeoutMs?: number } = {},
  ): Promise<CommandRunResult> {
    return new Promise<CommandRunResult>((resolve, reject) => {
      const proc = this.process;
      if (!proc || proc.killed || !proc.stdin.writable) {
        reject(new Error("Persistent bridge daemon is not running."));
        return;
      }
      const launchedAt = Date.now();
      const id = this.requestId++;
      const pending: PendingRequest = {
        label,
        launchedAt,
        lastOutputAt: launchedAt,
        sawOutput: false,
        output: "",
        resolve,
        reject,
        quiet: options.quietWait === true,
      };
      if (!pending.quiet) {
        const heartbeatMs = Math.max(2, Math.round(config.progressHeartbeatSeconds)) * 1000;
        pending.heartbeatTimer = setInterval(() => {
          const now = Date.now();
          const elapsedSec = ((now - launchedAt) / 1000).toFixed(1);
          const idleSec = ((now - pending.lastOutputAt) / 1000).toFixed(1);
          this.output.appendLine(
            pending.sawOutput
              ? `[renium] ${label}: daemon still running (${elapsedSec}s elapsed, idle ${idleSec}s)`
              : `[renium] ${label}: waiting for daemon output (${elapsedSec}s elapsed)`,
          );
        }, heartbeatMs);
      }
      const timeoutMs = this.requestTimeoutMs(config, op, options.timeoutMs);
      pending.timeoutTimer = setTimeout(() => {
        if (!this.pending.has(id)) {
          return;
        }
        const message = `[renium] ${label}: request timed out after ${Math.round(timeoutMs / 1000)}s; cancelling the request.\n`;
        this.output.appendLine(message.trim());
        this.finishRequest(id, { code: 124, output: pending.output + `\n${message}` });
        if (this.proxyCancellation) {
          try {
            proc.stdin.write(`${JSON.stringify({ cancel: id })}\n`, "utf8", error => {
              if (error) { void this.stop(error); }
            });
          } catch (error) {
            void this.stop(error instanceof Error ? error : new Error(String(error)));
          }
        } else {
          // Older proxies cancel only by closing their control sockets on exit.
          void this.stop(new Error(`Persistent bridge request timed out (${label}).`));
        }
      }, timeoutMs);
      this.pending.set(id, pending);
      const request = `${JSON.stringify({
        v: AUTOMATION_PROTOCOL_VERSION,
        id,
        op,
        ...(contextId === undefined ? {} : { cx: contextId }),
        p: parameters,
      })}\n`;
      const writeFailed = (): void => {
        if (this.pending.has(id)) {
          this.finishRequest(id, {
            code: 1,
            output: `${pending.output}\nThe daemon transport closed before the request was written.`,
          });
        }
        void this.stop(new Error("Persistent bridge daemon transport closed."));
      };
      try {
        proc.stdin.write(request, "utf8", (error) => {
          if (error) {
            writeFailed();
          }
        });
      } catch {
        writeFailed();
      }
    });
  }

  private requestTimeoutMs(
    config: AutomationClientConfig,
    op: number,
    requestedTimeoutMs?: number,
  ): number {
    if (op === AUTOMATION_OP.liveStatus) {
      const bridgeWaitMs = (Math.max(1, Number(config.bridgeWaitSeconds) || 1) + 3) * 1000;
      return Math.max(
        5_000,
        Math.min(MAX_CHANNEL_WAIT_MS, Math.max(bridgeWaitMs, Math.floor(requestedTimeoutMs ?? 0))),
      );
    }
    return Math.max(
      1_000,
      Math.min(DEFAULT_REQUEST_TIMEOUT_MS, Math.floor(Number(requestedTimeoutMs) || DEFAULT_REQUEST_TIMEOUT_MS)),
    );
  }

  private async awaitReady(config: AutomationClientConfig): Promise<void> {
    if (this.ready) {
      return;
    }
    const readyPromise = this.readyPromise;
    if (!readyPromise) {
      throw new Error("Persistent bridge daemon was not started.");
    }
    const timeoutMs = Math.max(
      1_000,
      Math.min(
        MAX_CHANNEL_WAIT_MS,
        (Math.max(1, Number(config.bridgeWaitSeconds) || 1) + 2) * 1000,
      ),
    );
    let timer: NodeJS.Timeout | undefined;
    try {
      await Promise.race([
        readyPromise,
        new Promise<void>((_resolve, reject) => {
          timer = setTimeout(
            () => reject(
              new Error(`Persistent bridge daemon did not become ready within ${Math.round(timeoutMs / 1000)}s.`),
            ),
            timeoutMs,
          );
        }),
      ]);
    } catch (error) {
      const reason = error instanceof Error ? error : new Error(String(error));
      await this.stop(reason);
      throw reason;
    } finally {
      if (timer) {
        clearTimeout(timer);
      }
    }
  }

  private handleOutput(prefix: string, data: Buffer | string, isStderr: boolean): void {
    if (isStderr && !Array.from(this.pending.values()).some((pending) => pending.quiet)) {
      this.output.append(prefixProcessOutput(prefix, data));
    }
    if (isStderr) {
      const text = data.toString();
      if (text.includes("held for review in Studio")) {
        void vscode.window.showInformationMessage("Studio's Renium Review window shows what this push would change and waits for Apply or Skip.");
      }
      this.appendOutputToActiveRequest(text);
      return;
    }
    const chunk = Buffer.isBuffer(data) ? data : Buffer.from(data);
    let offset = 0;
    while (offset < chunk.length) {
      const newline = chunk.indexOf(10, offset);
      const end = newline < 0 ? chunk.length : newline;
      const part = chunk.subarray(offset, end);
      this.outputBufferBytes += part.length;
      if (this.outputBufferBytes > MAX_OUTPUT_BUFFER_BYTES) {
        const error = new Error("Bridge proxy response exceeded the 8 MiB protocol limit.");
        this.output.appendLine(`[renium] bridge protocol error: ${error.message}`);
        void this.stop(error);
        return;
      }
      this.outputChunks.push(part);
      if (newline < 0) {
        return;
      }
      const frame = this.outputChunks.length === 1
        ? part
        : Buffer.concat(this.outputChunks, this.outputBufferBytes);
      this.outputChunks = [];
      this.outputBufferBytes = 0;
      this.processLine(frame.toString("utf8").replace(/\r$/, ""));
      offset = newline + 1;
    }
  }

  private appendOutputToActiveRequest(text: string): void {
    const active = this.pending.values().next().value as PendingRequest | undefined;
    if (!active) {
      return;
    }
    active.output += text;
    if (active.output.length > 8_000_000) {
      active.output = active.output.slice(-8_000_000);
    }
    active.sawOutput = true;
    active.lastOutputAt = Date.now();
  }

  private processLine(line: string): void {
    let payload: AutomationResponse;
    try {
      payload = JSON.parse(line) as AutomationResponse;
    } catch (error) {
      this.output.appendLine(
        `[renium] bridge daemon returned invalid protocol JSON: ${error instanceof Error ? error.message : String(error)}`,
      );
      return;
    }
    if (payload.v !== AUTOMATION_PROTOCOL_VERSION || (payload.ok !== 0 && payload.ok !== 1)) {
      this.output.appendLine("[renium] bridge daemon returned an incompatible protocol response.");
      return;
    }
    this.proxyCancellation = payload.proxyCancellation === true;
    const id = Number(payload.id ?? 0);
    const pending = this.pending.get(id);
    if (!pending) {
      return;
    }
    if (payload.e?.c === "stale_cx") {
      this.context = undefined;
    }
    let output = pending.output;
    if (payload.e?.m) {
      output += `\n${payload.e.m}\n`;
    }
    this.finishRequest(id, {
      code: payload.ok === 1 ? 0 : 1,
      output,
      result: payload.r,
      automationError: payload.e,
    });
  }

  private finishRequest(id: number, result: CommandRunResult): void {
    const pending = this.pending.get(id);
    if (!pending) {
      return;
    }
    if (pending.heartbeatTimer) {
      clearInterval(pending.heartbeatTimer);
    }
    if (pending.timeoutTimer) {
      clearTimeout(pending.timeoutTimer);
    }
    this.pending.delete(id);
    if (!pending.quiet) {
      const elapsedSec = ((Date.now() - pending.launchedAt) / 1000).toFixed(1);
      this.output.appendLine(`[renium] ${pending.label}: daemon result code=${result.code} after ${elapsedSec}s`);
    }
    pending.resolve(result);
  }

  private rejectPending(error: Error): void {
    for (const [id, pending] of this.pending) {
      if (pending.heartbeatTimer) {
        clearInterval(pending.heartbeatTimer);
      }
      if (pending.timeoutTimer) {
        clearTimeout(pending.timeoutTimer);
      }
      this.pending.delete(id);
      pending.reject(error);
    }
  }

  private clearProcess(process: childProcess.ChildProcess): void {
    if (this.process !== process) {
      return;
    }
    this.process = undefined;
    this.processKey = undefined;
    this.outputChunks = [];
    this.outputBufferBytes = 0;
    this.ready = false;
    this.readyPromise = undefined;
    this.proxyCancellation = false;
    this.readyResolve = undefined;
    this.readyReject = undefined;
    this.closePromise = undefined;
    this.context = undefined;
    this.onProcessStopped?.();
  }

  private async stopProcess(reason: Error): Promise<void> {
    const proc = this.process;
    if (!proc) {
      this.rejectPending(reason);
      this.readyReject?.(reason);
      this.ready = false;
      this.readyPromise = undefined;
      this.readyResolve = undefined;
      this.readyReject = undefined;
      return;
    }
    try {
      proc.stdin.end();
    } catch {
    }
    this.readyReject?.(reason);
    this.rejectPending(reason);
    const closed = this.closePromise ?? trackProcess(proc, projectProcessOwner(this.ownerRoot()));
    let closedGracefully = false;
    await Promise.race([
      closed.then(() => {
        closedGracefully = true;
      }),
      delay(500),
    ]);
    if (!closedGracefully) {
      await terminateProcess(proc);
    }
    this.clearProcess(proc);
  }
}
