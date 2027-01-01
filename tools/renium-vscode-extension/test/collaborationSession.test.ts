import assert from "node:assert/strict";
import * as fs from "node:fs";
import Module from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import { afterEach, beforeEach, test } from "node:test";

type Editor = { document: { uri: { scheme: string; fsPath: string }; validateRange: (range: unknown) => unknown }; selection?: unknown; shown: Map<unknown, unknown[]>; setDecorations(type: unknown, ranges: unknown[]): void };
const told: string[] = [];
const ran: unknown[][] = [];
const settings: Record<string, unknown> = {};
let clipboard = "";
let answers: unknown[] = [];
let picks: { label: string; mode?: string; action?: string }[] = [];
let files: [string, number][] = [];
let onSelection: (event: { textEditor: unknown }) => void = () => undefined;
const status = { text: "", tooltip: undefined as unknown, backgroundColor: undefined as unknown, visible: false, command: "", name: "", show() { this.visible = true; }, hide() { this.visible = false; }, dispose() {} };
const nothing = () => ({ dispose() {} });
const tell = async (text: string) => { told.push(text); return answers.shift(); };
class Plain { constructor(public a?: unknown, public b?: unknown) {} }
const vscode = {
  window: {
    visibleTextEditors: [] as Editor[],
    createStatusBarItem: () => status,
    createTextEditorDecorationType: (options: unknown) => ({ options, dispose() {} }),
    onDidChangeTextEditorSelection: (run: typeof onSelection) => { onSelection = run; return nothing(); },
    onDidChangeActiveTextEditor: nothing, onDidChangeVisibleTextEditors: nothing,
    showInformationMessage: tell, showWarningMessage: tell, showErrorMessage: tell,
    showInputBox: async () => answers.shift(),
    showQuickPick: async (items: typeof picks) => { picks = items; const wanted = answers.shift(); return items.find(item => item.mode === wanted || item.action === wanted); },
    withProgress: async (_shown: unknown, work: () => Promise<void>) => work(),
    showTextDocument: async (uri: { fsPath: string }) => { ran.push(["show", uri.fsPath]); return { revealRange: (range: unknown) => { ran.push(["reveal", JSON.stringify(range)]); } }; },
  },
  workspace: {
    getConfiguration: () => ({ get: (key: string, otherwise: unknown) => settings[key] ?? otherwise }),
    fs: { readDirectory: async () => files },
  },
  env: { clipboard: { readText: async () => clipboard, writeText: async (text: string) => { clipboard = text; } } },
  commands: { executeCommand: async (...args: unknown[]) => { ran.push(args); } },
  Uri: { file: (fsPath: string) => ({ scheme: "file", fsPath }) },
  EventEmitter: class { event = () => undefined; fire() {} dispose() {} },
  TreeItem: class { constructor(public label: string) {} },
  MarkdownString: class { constructor(public value: string) {} },
  ThemeIcon: Plain, ThemeColor: Plain, Range: Plain, Position: Plain,
  StatusBarAlignment: { Right: 2 }, ProgressLocation: { Notification: 1 }, QuickPickItemKind: { Separator: -1 },
  OverviewRulerLane: { Right: 4 }, TextEditorRevealType: { InCenter: 1 },
};
const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
const original = loader._load;
loader._load = (request, parent, isMain) => request === "vscode" ? vscode : original.call(loader, request, parent, isMain);
const { CollaborationController, relativeProjectPath, summarizeStatus } = require("../src/collaboration");
const { AUTOMATION_OP } = require("../src/automationProtocol.generated");
loader._load = original;

const project = fs.mkdtempSync(path.join(os.tmpdir(), "renium-collab-"));
const INVITE = "wss://room.example/?token=abc";
const hosting = {
  running: true, role: "host", invite: INVITE, connected: true, ready: true, tunnel: true, files: 12,
  participants: [
    { clientId: 1, user: "Me", color: "#111111", self: true, file: "src/Own.luau", selection: { startLine: 1, startCharacter: 0, endLine: 1, endCharacter: 2 } },
    { clientId: 2, user: "Ana", color: "#ff0000", self: false, file: "src/Door.luau", selection: { startLine: 3, startCharacter: 1, endLine: 3, endCharacter: 5 } },
  ],
};
let now: Record<string, unknown>;
let sent: [number, Record<string, unknown>][];
let controller: InstanceType<typeof CollaborationController>;
let liveSync: boolean;
beforeEach(() => {
  told.length = 0; ran.length = 0; answers = []; files = []; clipboard = ""; now = { running: false }; sent = []; liveSync = false;
  for (const key of Object.keys(settings)) { delete settings[key]; }
  vscode.window.visibleTextEditors = [];
  fs.mkdirSync(path.join(project, ".renium"), { recursive: true });
  controller = new CollaborationController({
    output: { appendLine: (line: string) => { told.push(line); } },
    projectRoot: () => project, cliPath: () => "renium", liveSyncRunning: () => liveSync, startLiveSync: async () => { liveSync = true; },
    runOperation: async (op: number, parameters: Record<string, unknown>) => { sent.push([op, parameters]); return { code: 0, output: "", result: now }; },
  });
});
afterEach(() => { controller.dispose(); fs.rmSync(project, { recursive: true, force: true }); });

test("A host starts a session, gets the invite on the clipboard, and is offered Live Sync", async () => {
  settings["collaboration.displayName"] = " Robin ";
  now = hosting;
  answers = ["tunnel", "Start Live Sync"];
  await controller.start();
  assert.deepEqual(sent[0], [AUTOMATION_OP.collabStart, { root: project, name: "Robin", tunnel: true }]);
  assert.equal(clipboard, INVITE);
  assert.ok(liveSync);
  assert.equal(status.text, "$(broadcast) 1");
  assert.ok(status.visible);
  await controller.start();
  assert.equal(told.at(-1), "A collaboration session is already running for this project.");
});

test("A relay of the settings goes first in the choice and into the session", async () => {
  settings["collaboration.relayUrl"] = "wss://own.example";
  now = hosting;
  liveSync = true;
  answers = ["relay"];
  await controller.start();
  assert.deepEqual(picks.map(pick => pick.mode), ["relay", "tunnel", "local"]);
  assert.equal(sent[0][1].relay, "wss://own.example");
});

test("A guest joins with the host's link, and is asked before files are replaced", async () => {
  now = { ...hosting, role: "guest", invite: undefined };
  files = [[".git", 2], ["src", 2]];
  answers = [INVITE, undefined];
  await controller.join();
  assert.match(told[0], /already has files.*`rbx rev` brings them back/);
  assert.deepEqual(sent, []);
  answers = [INVITE, "Join"];
  await controller.join();
  assert.deepEqual(sent[0], [AUTOMATION_OP.collabJoin, { root: project, invite: INVITE, name: undefined }]);
  assert.equal(told.at(-1), "Joined. Project files fill in as the room syncs.");
  await controller.join();
  assert.equal(told.at(-1), "Leave the current collaboration session before joining another.");
});

test("The view lists the session, the invite, who is in it and what needs a choice", async () => {
  now = { ...hosting, conflicts: ["src/Both.luau"], overruled: ["src/Gone.luau"] };
  await controller.poll();
  const items = controller.getChildren().map((node: unknown) => controller.getTreeItem(node));
  assert.deepEqual(items.map((item: { label: string }) => item.label), ["Hosting, 1 other, synced", "Copy invite link", "Me (you)", "Ana", "src/Both.luau"]);
  assert.deepEqual(items[3].command.arguments, [2]);
  assert.match((status.tooltip as { value: string }).value, /src\/Both\.luau[\s\S]*Gave way to another change: src\/Gone\.luau/);
  assert.ok(status.backgroundColor, "a conflict colors the status bar");
  await controller.revealParticipant(2);
  assert.deepEqual(ran.at(-2), ["show", path.join(project, "src", "Door.luau")]);
  now = { running: false };
  await controller.poll();
  assert.deepEqual(controller.getChildren(), []);
  assert.ok(!status.visible);
});

test("Others' cursors show in the files that are open, unless the setting hides them", async () => {
  const editor = (file: string): Editor => ({
    document: { uri: { scheme: "file", fsPath: path.join(project, file) }, validateRange: range => range },
    shown: new Map(), setDecorations(type, ranges) { this.shown.set(type, ranges); },
  });
  const [door, own] = [editor("src/Door.luau"), editor("src/Own.luau")];
  vscode.window.visibleTextEditors = [door, own];
  now = hosting;
  await controller.poll();
  assert.deepEqual([...door.shown.values()].map(ranges => ranges.length), [1]);
  assert.deepEqual([...own.shown.values()].flat(), [], "nobody sees their own cursor marked");
  settings["collaboration.showCursors"] = false;
  await controller.poll();
  assert.deepEqual([...door.shown.values()].flat(), []);
});

test("Where somebody writes goes out once, and as a path of the project", async () => {
  now = hosting;
  await controller.poll();
  sent = [];
  const at = (line: number) => ({ line, character: 0 });
  const textEditor = { document: { uri: { scheme: "file", fsPath: path.join(project, "src", "Door.luau") } }, selection: { start: at(1), end: at(2) } };
  for (let times = 0; times < 2; times += 1) {
    onSelection({ textEditor });
    onSelection({ textEditor });
    await new Promise(resolve => setTimeout(resolve, 180));
  }
  const cursors = sent.filter(([op]) => op === AUTOMATION_OP.collabAwareness);
  assert.deepEqual(cursors.map(([, parameters]) => parameters.state), [{ file: "src/Door.luau", selection: { startLine: 1, startCharacter: 0, endLine: 2, endCharacter: 0 } }]);
  assert.equal(relativeProjectPath(project, path.join(project, "..", "other.luau")), undefined);
});

test("A new invite after a restart and the end of a session are told once", async () => {
  now = hosting;
  await controller.poll();
  now = { ...hosting, invite: `${INVITE}2` };
  await controller.poll();
  assert.equal(clipboard, `${INVITE}2`);
  now = { ...now, ended: true };
  await controller.poll();
  await controller.poll();
  assert.equal(told.filter(text => text.startsWith("The host ended")).length, 1);
  assert.equal(summarizeStatus(now), "The host ended the session");
  now = { running: false };
  await controller.stop();
  assert.equal(sent.at(-1)?.[0], AUTOMATION_OP.collabStop);
  assert.ok(!controller.isActive());
});

test("A folder without a project is not asked about, so it gets no .renium", async () => {
  fs.rmSync(path.join(project, ".renium"), { recursive: true });
  await controller.poll();
  assert.deepEqual(sent, []);
});
