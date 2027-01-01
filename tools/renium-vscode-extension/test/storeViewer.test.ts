import assert from "node:assert/strict";
import * as fs from "node:fs";
import Module from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import { after, beforeEach, test } from "node:test";

class TabInputTextDiff { constructor(public original: Uri, public modified: Uri) {} }
class Uri {
  constructor(public scheme: string, public path: string, public query = "") {}
  static file(fsPath: string): Uri { return new Uri("file", fsPath.replace(/\\/g, "/")); }
  static from(parts: { scheme: string; path: string; query?: string }): Uri { return new Uri(parts.scheme, parts.path, parts.query); }
  static parse(text: string): Uri { const [, scheme, rest, , query] = text.match(/^(\w[\w-]*):([^?]*)(\?(.*))?$/) ?? []; return new Uri(scheme, rest, query ?? ""); }
  get fsPath(): string { return path.normalize(this.path); }
  toString(): string { return `${this.scheme}:${this.path}${this.query ? `?${this.query}` : ""}`; }
}
const ran: unknown[][] = [];
const closed: unknown[] = [];
const revisions = new Map<string, Uint8Array>();
let opened: (event: { opened: unknown[] }) => void = () => undefined;
let changed: (uri: Uri) => void = () => undefined;
let provider: { provideTextDocumentContent(uri: Uri): Promise<string>; onDidChange: unknown };
const fired: string[] = [];
const vscode = {
  Uri, TabInputTextDiff,
  Disposable: { from: () => ({ dispose() {} }) },
  EventEmitter: class { event = () => undefined; fire(uri: Uri) { fired.push(uri.toString()); } },
  commands: { executeCommand: async (...args: unknown[]) => { ran.push(args); } },
  workspace: {
    textDocuments: [] as { uri: Uri }[],
    fs: { readFile: async (uri: Uri) => { const bytes = revisions.get(uri.toString()); if (!bytes) { throw new Error("not there"); } return bytes; } },
    createFileSystemWatcher: () => ({ onDidChange: (run: typeof changed) => { changed = run; }, onDidCreate() {}, onDidDelete() {} }),
    registerTextDocumentContentProvider: (_scheme: string, one: typeof provider) => { provider = one; },
  },
  window: { tabGroups: { all: [] as { tabs: unknown[] }[], close: async (tab: unknown) => { closed.push(tab); }, onDidChangeTabs: (run: typeof opened) => { opened = run; } } },
};
const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
const original = loader._load;
loader._load = (request, parent, isMain) => request === "vscode" ? vscode : original.call(loader, request, parent, isMain);
const { registerStoreDiff, storeTextUri, isBinaryProjectFile } = require("../src/storeDiff");
loader._load = original;
import { decodeSettingsStoreBytes, decodeSettingsStoreToTree, MAX_STORE_DROPPED_BYTES } from "../src/settingsStoreDecode";
import { projectProcessOwner, spawnTrackedProcess, terminateProcess, terminateProcessesForOwner } from "../src/processSupervisor";
import { compareExplorerNodes, canonicalExplorerServiceName, DEFAULT_SYNC_SERVICES, isImportStageName } from "../src/serviceDefaults";

const folder = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "renium-store-")));
after(() => fs.rmSync(folder, { recursive: true, force: true, maxRetries: 5 }));
/** A program in the place of `rbx`: Node with a script that is named like the command. */
function command(name: string, script: string): string {
  fs.writeFileSync(path.join(folder, name), script);
  return process.execPath;
}
beforeEach(() => { ran.length = 0; closed.length = 0; fired.length = 0; revisions.clear(); });

test("A comparison of two stores shows their text in the place of the binary files", async () => {
  registerStoreDiff(() => ({ cliPath: process.execPath, cwd: folder }));
  const [old, now] = [new Uri("git", "/game/Workspace.renium", "HEAD"), Uri.file("/game/Workspace.renium")];
  revisions.set(old.toString(), Buffer.from([1, 2, 3]));
  revisions.set(now.toString(), Buffer.from([1, 2, 4]));
  const group = { viewColumn: 2, tabs: [] as unknown[] };
  const tab = { input: new TabInputTextDiff(old, now), group, label: "Workspace.renium (HEAD)", isPreview: true };
  group.tabs.push(tab);
  vscode.window.tabGroups.all = [group];
  opened({ opened: [tab] });
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(ran.length, 1);
  const [id, left, right, label, options] = ran[0];
  assert.deepEqual([id, String(left), String(right), label, options],
    ["vscode.diff", storeTextUri(old).toString(), storeTextUri(now).toString(), "Workspace.renium (HEAD)", { preview: true, viewColumn: 2 }]);
  assert.deepEqual(closed, [tab]);
  const text = Buffer.from("# Renium store\nWorkspace\n");
  revisions.set(old.toString(), text);
  revisions.set(now.toString(), text);
  opened({ opened: [tab, { ...tab, input: new TabInputTextDiff(Uri.file("/a.luau"), Uri.file("/b.luau")) }] });
  await new Promise(resolve => setTimeout(resolve, 20));
  assert.equal(ran.length, 1, "what is text already stays as it is, and so does a script");
});

test("The text of a store comes from Renium, for the file and for a revision", async () => {
  registerStoreDiff(() => ({ cliPath: command("vc-textconv", "process.stdout.write('text of ' + require('fs').readFileSync(process.argv[2], 'latin1'))"), cwd: folder }));
  const store = path.join(folder, "Workspace.renium");
  fs.writeFileSync(store, "binary");
  assert.equal(await provider.provideTextDocumentContent(storeTextUri(Uri.file(store))), "text of binary");
  assert.equal(await provider.provideTextDocumentContent(storeTextUri(Uri.file(`${store}2`))), "");
  const old = new Uri("git", "/game/Old.renium", "HEAD");
  assert.equal(await provider.provideTextDocumentContent(storeTextUri(old)), "", "a file that is new has no older text");
  revisions.set(old.toString(), Buffer.from("older"));
  assert.equal(await provider.provideTextDocumentContent(storeTextUri(old)), "text of older");
  revisions.set(old.toString(), Buffer.from("# Renium store\nas it is"));
  assert.equal(await provider.provideTextDocumentContent(storeTextUri(old)), "# Renium store\nas it is");
  vscode.workspace.textDocuments = [{ uri: storeTextUri(Uri.file(store)) }, { uri: Uri.file(store) }];
  changed(Uri.file(store));
  assert.deepEqual(fired, [storeTextUri(Uri.file(store)).toString()], "an open comparison follows the file");
  registerStoreDiff(() => ({ cliPath: command("vc-textconv", "process.stderr.write('not a store'); process.exitCode = 1"), cwd: folder }));
  await assert.rejects(provider.provideTextDocumentContent(storeTextUri(Uri.file(store))), /not a store/);
  assert.ok(isBinaryProjectFile(Uri.file("/a/Model.RBXM")) && !isBinaryProjectFile(Uri.file("/a/renium.luau")));
  assert.ok(!isBinaryProjectFile(storeTextUri(Uri.file(store))), "the text does not open in the viewer again");
});

test("The store viewer gives the tree, or why there is none, and keeps nothing", async () => {
  const store = path.join(folder, "Lighting.renium");
  fs.writeFileSync(store, "x");
  const shows = (script: string, options = {}) => {
    command("view", script);
    return decodeSettingsStoreToTree(process.execPath, folder, store, options);
  };
  const tree = await shows("console.log(JSON.stringify({ roots: [{ name: 'Lighting', children: [] }] }))");
  assert.ok(tree.ok, JSON.stringify(tree));
  const wrong = await shows("process.stderr.write('damaged'); process.exitCode = 1");
  assert.ok(!wrong.ok && wrong.error.includes("damaged"), JSON.stringify(wrong));
  const slow = await shows("setTimeout(() => undefined, 30000)", { timeoutMs: 300 });
  assert.ok(!slow.ok, "it does not wait for ever");
  const large = await shows("console.log('x'.repeat(5000))", { maxOutputBytes: 1000 });
  assert.ok(!large.ok);
  const gone = await decodeSettingsStoreToTree(process.execPath, folder, folder);
  assert.deepEqual(gone, { ok: false, error: "The selected path is not a regular file." });
  const limited = await shows("", { maxInputBytes: 0.5 });
  assert.ok(!limited.ok);
  const left = () => fs.readdirSync(os.tmpdir()).filter(name => name.startsWith("renium-view-")).length;
  const before = left();
  await decodeSettingsStoreBytes(process.execPath, folder, Buffer.from("x"));
  assert.equal(left(), before);
  const dropped = await decodeSettingsStoreBytes(process.execPath, folder, Buffer.alloc(MAX_STORE_DROPPED_BYTES + 1));
  assert.ok(!dropped.ok && dropped.error.includes("16 MiB"));
});

test("Processes of a project end with it, and no others", async () => {
  const other = path.join(folder, "other");
  fs.mkdirSync(other);
  const wait = ["-e", "setInterval(() => undefined, 1000)"];
  const [one, two] = [spawnTrackedProcess(process.execPath, wait, folder), spawnTrackedProcess(process.execPath, wait, other)];
  await terminateProcessesForOwner(projectProcessOwner(folder));
  await one.closed;
  assert.equal(two.child.exitCode ?? two.child.signalCode, null);
  await terminateProcess(two.child);
  await two.closed;
});

test("The Explorer lists the services as Studio does, then by class and name", () => {
  const node = (className: string, name = className) => ({ id: name, name, className });
  const sorted = [node("Part", "b"), node("Folder", "z"), node("Lighting"), node("Part", "A"), node("Camera"), node("Workspace")].sort(compareExplorerNodes);
  assert.deepEqual(sorted.map(one => one.name), ["Workspace", "Lighting", "Camera", "z", "A", "b"]);
  assert.equal(DEFAULT_SYNC_SERVICES[0], "Workspace");
  assert.equal(canonicalExplorerServiceName(" replicatedstorage "), "ReplicatedStorage");
  assert.ok(isImportStageName(".Workspace.12-3.renium-import") && !isImportStageName("Workspace"));
});
