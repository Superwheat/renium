import assert from "node:assert/strict";
import Module from "node:module";
import { test } from "node:test";

const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
const original = loader._load;
const told: string[] = [];
loader._load = (request, parent, isMain) => request === "vscode" ? { window: { showInformationMessage: (text: string) => { told.push(text); } } } : original.call(loader, request, parent, isMain);
const { AutomationClient, NoStudioError } = require("../src/automationClient") as typeof import("../src/automationClient");
const { commandFailure, conflictQuestion, pullNote, rejectedPush, studioChangeStateFromValue } = require("../src/studioSyncProtocol") as typeof import("../src/studioSyncProtocol");
loader._load = original;

test("unmatched connected Studios cannot cause a bind loop; a newly ready target can bind", async () => {
  for (const ready of [false, true]) {
    const client = new AutomationClient({ appendLine() {} } as never, () => "") as any;
    let binds = 0;
    let statuses = 0;
    client.send = async (_config: unknown, label: string) => {
      if (label === "bind") {
        binds++;
        assert.ok(binds <= 2, "must not spin on unrelated windows");
        return { code: 0, result: { id: 1, runtimeId: ready && binds === 2 ? "target" : null } };
      }
      assert.equal(label, "studios");
      statuses++;
      return { code: 0, result: { clients: [{ runtimeId: "connected" }] } };
    };
    const result = client.ensureContext({ projectRoot: process.cwd(), bridgeWaitSeconds: 1 }, true);
    if (ready) { assert.equal(await result, 1); }
    else { await assert.rejects(result, /do not match this project's target/); }
    assert.equal(binds, 2);
    assert.equal(statuses, 1);
  }
});

test("an edit waits for Studio only while Renium has just started", async () => {
  const client = new AutomationClient({ appendLine() {} } as never, () => "") as any;
  const seen: string[] = [];
  client.send = async (_config: unknown, label: string) => {
    seen.push(label);
    assert.ok(seen.length < 9, "must not ask without a pause");
    return { code: 0, result: label === "bind" ? { id: 1 } : { clients: [] } };
  };
  await assert.rejects(client.ensureContext({ projectRoot: process.cwd(), bridgeWaitSeconds: 8 }, true, 0), NoStudioError);
  assert.deepEqual(seen, ["bind", "studios"]);
  await assert.rejects(client.ensureContext({ projectRoot: process.cwd(), bridgeWaitSeconds: 8 }, true, undefined, true), NoStudioError);
  assert.deepEqual(seen.slice(2), ["bind"], "a look in the background waits for nothing");
});

test("a new project waits for Studio as long as Renium's answer takes, not counting the question", async () => {
  const client = new AutomationClient({ appendLine() {} } as never, () => "", undefined, async () => { asked = true; return true; }) as any;
  let asked = false;
  let ready = false;
  client.send = async (_config: unknown, label: string, _op: number, _id: number, parameters: { waitSeconds: number }, options: { timeoutMs: number }) => {
    if (label === "bind") {
      return asked
        ? { code: 0, result: { id: 1, runtimeId: ready ? "studio" : null } }
        : { code: 1, automationError: { c: "no_project" }, output: "" };
    }
    assert.ok(parameters.waitSeconds > 9 && options.timeoutMs > parameters.waitSeconds * 1_000);
    ready = true;
    return { code: 0, result: { clients: [{ runtimeId: "studio" }] } };
  };
  assert.equal(await client.ensureContext({ projectRoot: process.cwd(), bridgeWaitSeconds: 8 }, true, 0), 1);
});

test("a project that cannot be opened says why, and its first request has time to start Renium", async () => {
  const client = new AutomationClient({ appendLine() {} } as never, () => "") as any;
  client.send = async (_config: unknown, _label: string, _op: number, _id: number, _parameters: unknown, options: { timeoutMs: number }) => {
    assert.ok(options.timeoutMs >= 10_000);
    return { code: 1, automationError: { c: "port_taken", m: "Another Renium has the port" }, output: "" };
  };
  await assert.rejects(client.ensureContext({ projectRoot: process.cwd(), bridgeWaitSeconds: 1 }, true), /Another Renium has the port/);
});

function reader(): { feed(data: Buffer | string): void; lines: string[]; errors: Error[] } {
  const lines: string[] = [];
  const errors: Error[] = [];
  const client = new AutomationClient({ appendLine() {} } as never, () => "") as unknown as {
    handleOutput(prefix: string, data: Buffer | string, stderr: boolean): void;
    processLine(line: string): void;
    stop(error: Error): Promise<void>;
  };
  client.processLine = line => { lines.push(line); };
  client.stop = async error => { errors.push(error); };
  return { feed: data => client.handleOutput("test", data, false), lines, errors };
}

test("protocol size bound counts bytes per frame and accepts the exact boundary", () => {
  const limit = 8 * 1024 * 1024;
  const exact = reader();
  exact.feed(Buffer.alloc(limit, 120));
  exact.feed("\n");
  assert.equal(exact.lines[0].length, limit);
  assert.deepEqual(exact.errors, []);
  for (const suffix of ["x", "x\n"]) {
    const oversized = reader();
    oversized.feed(Buffer.from("é".repeat(limit / 2)));
    oversized.feed(suffix);
    assert.equal(oversized.errors.length, 1);
    assert.equal(oversized.lines.length, 0);
  }
});

test("a push that Studio holds for review says where the review waits", () => {
  const client = new AutomationClient({ appendLine() {} } as never, () => "") as any;
  client.pending.set(1, { quiet: true, output: "" });
  client.handleOutput("rbx:err", "[renium] editor push held for review in Studio (id=review-1, changes=8)\n", true);
  assert.match(told.join(), /Renium Review window/);
});

test("one request timeout cancels only its ID with a capable proxy", async () => {
  const writes: string[] = [];
  const stops: Error[] = [];
  const client = new AutomationClient({ appendLine() {} } as never, () => "") as any;
  client.process = { killed: false, stdin: {
    writable: true,
    write: (text: string, _encoding: string, callback: (error?: Error) => void) => {
      writes.push(text);
      callback();
    },
  } };
  client.stop = async (error: Error) => { stops.push(error); };
  client.requestTimeoutMs = (_config: unknown, _op: number, timeout: number) => timeout;
  const config = { progressHeartbeatSeconds: 2 };
  // Capability arrives in ordinary replies; no extra startup request is needed.
  client.processLine(JSON.stringify({ v: 1, id: 0, ok: 1, proxyCancellation: true }));
  const slow = client.send(config, "slow", 1, undefined, {}, { quietWait: true, timeoutMs: 5 });
  const healthy = client.send(config, "healthy", 1, undefined, {}, { quietWait: true, timeoutMs: 1_000 });
  const result = await slow;
  assert.equal(result.code, 124);
  assert.deepEqual(JSON.parse(writes[2]), { cancel: 1 });
  assert.equal(client.pending.size, 1);
  assert.deepEqual(stops, []);
  client.processLine(JSON.stringify({ v: 1, id: 1, ok: 1, r: "late", proxyCancellation: true }));
  assert.equal(client.pending.size, 1, "late reply must not finish another request");
  client.processLine(JSON.stringify({ v: 1, id: 2, ok: 1, r: "healthy", proxyCancellation: true }));
  assert.equal((await healthy).result, "healthy");
  client.clearProcess(client.process);
  assert.equal(client.proxyCancellation, false);
});

test("protocol framing accepts large replies and joined frames without an aggregate limit", () => {
  const frame = JSON.stringify({ value: "x".repeat(1_100_000) });
  const joined = `${frame}\n`.repeat(8);
  for (const size of [65_536, joined.length]) {
    const r = reader();
    for (let offset = 0; offset < joined.length; offset += size) {
      r.feed(joined.slice(offset, offset + size));
    }
    assert.deepEqual(r.errors, []);
    assert.deepEqual(r.lines, Array(8).fill(frame));
  }
});

test("protocol framing preserves UTF-8 split anywhere, CRLF, and trailing partial lines", () => {
  const frame = JSON.stringify({ text: "é🚗こんにちは" });
  const bytes = Buffer.from(`${frame}\r\npartial`);
  const r = reader();
  for (const byte of bytes) { r.feed(Buffer.from([byte])); }
  assert.deepEqual(r.lines, [frame]);
  r.feed(" end\n");
  assert.deepEqual(r.lines, [frame, "partial end"]);
  assert.deepEqual(r.errors, []);
});

test("a failed command is reported with the reason it gave", () => {
  for (const [output, message, expected] of [
    ['log line\n{"error":"Studio is signed out","ok":false}\n', undefined, "Studio is signed out"],
    ['{"error":"from the output","ok":false}', "from the daemon", "from the daemon"],
    ["warming up\nsegmentation fault\n", undefined, "segmentation fault"],
    ["", undefined, "Export exited with code 1"],
  ] as const) {
    const automationError = message ? { m: message } : undefined;
    assert.equal(commandFailure({ code: 1, output, automationError }, "Export").message, expected);
  }
});

test("A push that was not applied gives the reason", () => {
  const unsent = { ok: false, error: "Nothing was sent: Studio changed the same thing", conflicts: ["1a P: changed"] };
  assert.equal(rejectedPush(unsent, "the property").message, "Nothing was sent: Studio changed the same thing. Start Live Sync to choose a side.");
  assert.equal(rejectedPush({ sourceVerifyErrors: ["A differs", "B differs"] }, "the project files").message, "A differs; B differs");
  assert.equal(rejectedPush({ ok: false }, "the property").message, "Studio did not apply the property");
});

test("A pull that kept files names the button that goes on", () => {
  const kept = { keptFiles: ["a", "b"], keptFileCount: 20, conflicts: ["a"], next: "`rbx ps a` sends it" };
  assert.equal(pullNote(kept), " Files with changes Studio does not have were kept: 19. Push to Studio sends them. Files changed on both sides were kept: 1. Start Live Sync to choose a side.");
  assert.equal(pullNote({ ok: true }), "");
});

test("A sync that needs a side names what both sides changed", () => {
  const conflicts = (count: number) => studioChangeStateFromValue({
    daemon: { conflicts: Array.from({ length: count }, (_, index) => ({ id: "0eb10baf", detail: `src/${index}.luau changed on both sides` })) },
  })!.daemon!.conflicts!;
  assert.match(conflictQuestion(conflicts(1)), /^src\/0\.luau changed on both sides\. Keep which side there\?/);
  assert.match(conflictQuestion(conflicts(5)), /2\.luau changed on both sides; 2 more\. Keep/);
  assert.match(conflictQuestion([{ detail: "P: Studio removed it; deciding studio removes it; deciding editor keeps it" }]), /^P: Studio removed it\. Keep/);
});
