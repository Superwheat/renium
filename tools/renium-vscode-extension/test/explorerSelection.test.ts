import assert from "node:assert/strict";
import * as fs from "node:fs";
import Module from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import { test } from "node:test";
import { parseExplorerMessage } from "../src/explorerMessages";

const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
const original = loader._load;
const workspace: { workspaceFolders?: { uri: { fsPath: string } }[] } = {};
const vscode = { workspace, window: undefined, TabInputText: undefined, Uri: undefined };
loader._load = (request, parent, isMain) => request === "vscode" ? vscode : original.call(loader, request, parent, isMain);
const { ExplorerBackendClient } = require("../src/explorerBackendClient");
const { historyOf } = require("../src/fileExplorerCore");
const { FileExplorerViewProvider } = require("../src/fileExplorerView");
const { syncHistoryGroups, syncHistoryTarget } = require("../src/syncHistory");
const { FilePropertiesViewProvider } = require("../src/filePropertiesView");
const { chooseProjectFolder, pickWorkspaceRoot } = require("../src/utils");
loader._load = original;

test("history group failures retain completed paths and stop before later entries", async () => {
  const projectRoot = path.resolve("history-test");
  const calls: string[] = [];
  const view = Object.assign(Object.create(FileExplorerViewProvider.prototype), {
    readHistoryManifest: (id: string) => ({
      manifest: { service: "Workspace", settingsId: id },
      entryDir: path.join(projectRoot, ".renium", "editor-history", id),
    }),
    revertHistoryEntry: async (_config: unknown, manifest: string) => {
      const id = path.basename(path.dirname(manifest));
      calls.push(id);
      if (id === "bad") { throw new Error("Source destination is occupied"); }
      return { ok: true, changedPaths: ["instances/Workspace.renium"] };
    },
  });
  const result = await view.applyHistoryRestores({ projectRoot }, ["good", "bad", "later"]);
  assert.deepEqual(calls, ["good", "bad"]);
  assert.equal(result.restored, 1);
  assert.deepEqual(result.changedPaths, [path.join(projectRoot, "instances/Workspace.renium")]);
  assert.equal(result.failure.id, "bad");
  assert.match(result.failure.message, /occupied/);
  view.readHistoryManifest = () => undefined;
  const missing = await view.applyHistoryRestores({ projectRoot }, ["missing"]);
  assert.equal(missing.restored, 0);
  assert.match(missing.failure.message, /not found/);
});

test("The history shows each change once, by what it did", () => {
  const row = (id: number, command: string, files: string[], more = {}) => ({ id: String(id), time: new Date(id).toISOString(), command, files, ...more });
  const rows = [
    row(9000, "rm", ["instances/Workspace.renium"], { undone: true }),
    row(5000, "bytecode-apply-property-batch", ["instances/Workspace.renium"]),
    row(4000, "bytecode-apply-property-batch", ["instances/Workspace.renium"]),
    row(1000, "se", ["instances/Lighting.renium", "src/A.luau"]),
  ];
  const groups = syncHistoryGroups(rows, [{ propertyName: "Size", createdUnixMs: 5200 }]);
  assert.deepEqual(groups.map((group: { title: string }) => group.title), ["Delete: Workspace", "Edit: Workspace", "Script edit: Lighting, A.luau"]);
  assert.deepEqual(groups.map((group: { undone: boolean }) => group.undone), [true, false, false]);
  assert.deepEqual(groups[2].items.map((item: { wholeOnly: boolean }) => item.wholeOnly), [true, false]);
  assert.deepEqual(syncHistoryTarget(groups[2].items[1].id), { entry: "1000", file: "src/A.luau" });
  assert.equal(syncHistoryTarget("1000-1-Workspace-Size"), undefined);
});

test("The history of an instance begins with what is not committed yet", async () => {
  const folder = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "renium-history-")));
  const script = path.join(folder, "rbx.js");
  const supervisor = require("../src/processSupervisor");
  const spawn = supervisor.spawnTrackedProcess;
  supervisor.spawnTrackedProcess = (_program: string, args: string[], cwd: string) => spawn(process.execPath, [script, ...args], cwd);
  try {
    const answers = (now: string, log: string) => {
      fs.writeFileSync(script, `
        const asked = process.argv.slice(2).join(" ").replace("--output-mode text cmp HEAD --path Workspace.Door", "door");
        const answer = { door: ${JSON.stringify(now)}, "door --log": ${JSON.stringify(log)} }[asked];
        const bytes = Buffer.from(answer ?? "");
        const inside = bytes.indexOf(0xc3) + 1;
        if (answer) { process.stdout.write(bytes.subarray(0, inside)); setTimeout(() => process.stdout.write(bytes.subarray(inside)), 50); } else { process.stderr.write("no history for " + asked); process.exitCode = 1; }`);
      return historyOf({ cliPath: "rbx", projectRoot: folder }, "Workspace.Door");
    };
    const log = "a1b2c3 Jürgen, 2 days ago\n  Door.Size 4, 8, 1 -> 4, 9, 1\n";
    assert.equal(await answers("HEAD to the files\nDoor.Color red -> blue\nEverything else is the same\n", log),
      `Not committed yet\n  Door.Color red -> blue\n${log}`);
    assert.equal(await answers("HEAD to the files\nEverything else is the same\n", log), log);
    assert.equal(await answers("HEAD to the files\nDoor added\n", ""), "Not committed yet\n  Door added\n", "an instance that is new has no commit");
    await assert.rejects(answers("", ""), /no history for/);
  } finally {
    supervisor.spawnTrackedProcess = spawn;
    fs.rmSync(folder, { recursive: true, force: true, maxRetries: 5 });
  }
});

test("Explorer message boundary rejects malformed payloads while retaining optional defaults", () => {
  for (const input of [null, [], {}, { type: "constructor" }, { type: "getRows", start: "0" },
    { type: "getRows", count: Infinity }, { type: "getRows", mode: "invalid" },
    { type: "restoreHistoryGroup", historyIds: [1] }, { type: "moveInstance", targetId: {} },
    { type: "storeSelect", node: { properties: [] } }]) {
    assert.equal(parseExplorerMessage(input), undefined);
  }
  for (const input of [{ type: "getRows" }, { type: "getRows", start: 0, count: 120, mode: "search" },
    { type: "createInstance", nodeId: "parent", className: "Folder" }, { type: "storeSelect", node: {} }]) {
    assert.equal(parseExplorerMessage(input), input);
  }
});

function deferred<T>() {
  let resolve!: (value: T) => void;
  let reject!: (error: Error) => void;
  const promise = new Promise<T>((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

test("late Explorer selection cannot replace the latest selection or revive a cleared/project-switched one", async () => {
  for (const outcome of ["second", "clear", "project", "stale-error"]) {
    const first = deferred<unknown>();
    const second = deferred<unknown>();
    const shown: string[] = [];
    const view = Object.assign(Object.create(FileExplorerViewProvider.prototype), {
      selectionSerial: 0, projectGeneration: 0, propertyOnlyStaleServices: new Set(),
      serviceFromNodeId: () => "Workspace", nodeFromBackend: (node: unknown) => node,
      backend: { selectDetails: (id: string) => id === "a" ? first.promise : second.promise },
      model: { rememberNode: (node: unknown) => node },
      propertiesProvider: { show: async (node: { id: string }) => { shown.push(node.id); } },
      actions: {},
    });
    const pending = view.selectNode("a");
    if (outcome === "clear") { view.clearSelection(); }
    else if (outcome === "project") { view.projectGeneration += 1; }
    else {
      const selected = view.selectNode("b");
      second.resolve({ details: { id: "b" } });
      await selected;
    }
    if (outcome === "stale-error") { first.reject(new Error("old request failed")); }
    else { first.resolve({ details: { id: "a" } }); }
    await pending;
    const newer = outcome === "second" || outcome === "stale-error";
    assert.deepEqual(shown, newer ? ["b"] : []);
    assert.equal(view.selectedId, newer ? "b" : undefined);
  }
});

test("Properties drops stale detail loads and refreshes after a newer selection", async () => {
  for (const refresh of [false, true]) {
    const first = deferred<unknown>();
    const second = deferred<unknown>();
    const shown: string[] = [];
    const a = { treeId: "a", service: "Workspace" };
    const b = { treeId: "b", service: "Workspace" };
    const view = Object.assign(Object.create(FilePropertiesViewProvider.prototype), {
      projectGeneration: 0, selectionRevision: 0, currentNode: a,
      model: {
        getNode: () => a,
        loadDetails: (node: { treeId: string }) => node.treeId === "a" ? first.promise : second.promise,
      },
      pushCurrent: () => { shown.push(view.currentNode.treeId); },
    });
    const old = refresh ? view.refreshCurrent() : view.show(a);
    const latest = view.show(b);
    second.resolve(b);
    await latest;
    first.resolve(a);
    await old;
    assert.equal(view.currentNode.treeId, "b");
    assert.deepEqual(shown, ["b"]);
  }
});

test("An instance chosen before the Properties view is ready shows once it is", async () => {
  const shown: unknown[] = [];
  const message = { type: "package", id: "door" };
  const view = Object.assign(Object.create(FilePropertiesViewProvider.prototype), {
    webviewReady: false, currentPackageMessage: message,
    webviewView: { webview: { postMessage: (sent: unknown) => { shown.push(sent); } } },
  });
  view.pushCurrent();
  assert.deepEqual(shown, [], "the page would lose it");
  await view.onMessage({ type: "ready" });
  assert.deepEqual(shown, [message]);
});

test("An edit left by choosing another instance is stored on its own instance and answered, also while its service is read again", async () => {
  for (const rereading of [false, true]) {
    const chosen = deferred<unknown>();
    const nodes = {
      a: { treeId: "a", service: "Workspace", attributes: { Speed: 1 } },
      b: { treeId: "b", service: "Workspace", attributes: {} },
    };
    const written: unknown[] = [];
    const answers: unknown[] = [];
    const view = Object.assign(Object.create(FilePropertiesViewProvider.prototype), {
      projectGeneration: 0, selectionRevision: 0, currentNode: nodes.a, mutationAdmissionOpen: true,
      model: {
        getNode: (id: "a" | "b") => rereading ? undefined : nodes[id],
        loadDetails: (node: { treeId: string }) => node.treeId === "b" ? chosen.promise : nodes.a,
        setValue: async (...set: unknown[]) => { written.push([(set[0] as { treeId: string }).treeId, ...set.slice(1)]); },
      },
      setPropertyFromWebview: async (node: { treeId: string }, name: string, value: unknown) => { written.push([node.treeId, name, value]); },
      pendingPropertyFinalSets: new Map(),
      pushCurrent: () => {},
      webviewView: { webview: { postMessage: (message: unknown) => { answers.push(message); } } },
    });
    const latest = view.show(nodes.b);
    await view.onMessage({ type: "setProperty", nodeTreeId: "a", propertyName: "Transparency", propertyValue: 0.3 });
    await view.onMessage({ type: "setAttribute", nodeTreeId: "a", attributeName: "Speed", attributeValue: 2 });
    view.mutationAdmissionOpen = false;
    await view.onMessage({ type: "setProperty", nodeTreeId: "a", propertyName: "Transparency", propertyValue: 0.4 });
    assert.deepEqual(written, [["a", "Transparency", 0.3], ["a", "attribute", "Speed", "2"]]);
    assert.deepEqual(answers, Array(2).fill({ type: "propertyCommitDone", propertyName: "Transparency" }));
    chosen.resolve(nodes.b);
    await latest;
    assert.equal(view.currentNode.treeId, "b");
  }
});

test("A tab shows the new file of a script that was renamed or moved outside the editor", async () => {
  class TabInputText { public constructor(public readonly uri: unknown) {} }
  class Uri {
    public constructor(public readonly fsPath: string) {}
    public readonly scheme = "file";
    public static file = (file: string) => new Uri(file);
  }
  const [from, to, other] = ["Old.luau", "New.luau", "Other.luau"].map((name) => path.resolve("src", name));
  const tabs = [from, other].map((file) => ({ input: new TabInputText(new Uri(file)), group: { viewColumn: 1 } }));
  const calls: string[] = [];
  Object.assign(vscode, {
    TabInputText, Uri,
    workspace: Object.assign(workspace, { textDocuments: [], openTextDocument: async (uri: Uri) => ({ uri }) }),
    window: {
      visibleTextEditors: [],
      tabGroups: {
        all: [{ tabs }],
        close: async (tab: typeof tabs[0]) => { calls.push(`close ${(tab.input.uri as Uri).fsPath}`); },
      },
      showTextDocument: async (document: { uri: Uri }) => { calls.push(`show ${document.uri.fsPath}`); },
    },
  });
  const backend = Object.assign(Object.create(ExplorerBackendClient.prototype), {
    request: async () => ({ moved: [[from, to]] }),
  });
  await backend.reloadServices(["ServerStorage"]);
  assert.deepEqual(calls, [`show ${to}`, `close ${from}`]);
});

test("The Explorer scrolls to an instance that was just added, pasted or moved", async () => {
  for (const currentMode of ["normal", "search"]) {
    const requested: unknown[][] = [];
    const view = Object.assign(Object.create(FileExplorerViewProvider.prototype), {
      currentMode, rowWindow: { start: 0, count: 100 },
      propertiesProvider: { show: async () => {} },
      backend: { reloadServices: async () => {}, revealNode: async (id: string) => ({ rowIndex: id === "new" ? 900 : 0 }) },
      requestRows: async (...request: unknown[]) => { requested.push(request); },
    });
    await view.refreshAfterMutation({ treeId: "new" }, ["Workspace"]);
    await view.refreshAfterMutation(undefined, ["Workspace"]);
    assert.deepEqual(requested, [currentMode === "normal" ? [850, 100, "normal", true] : [0, 100, "search", false], [0, 100, currentMode, false]]);
  }
});

test("The Explorer finds the instance of a row also while its service is read again", async () => {
  const view = Object.assign(Object.create(FileExplorerViewProvider.prototype), {
    nodeFromBackend: (node: unknown) => node,
    backend: { selectDetails: async (id: string) => {
      if (id === "gone") { throw new Error("Node not found"); }
      return { details: { id } };
    } },
    model: { getNode: (id: string) => id === "known" ? { id } : undefined, rememberNode: (node: unknown) => node },
  });
  assert.deepEqual(await view.nodeOf("known"), { id: "known" });
  assert.deepEqual(await view.nodeOf("reread"), { id: "reread" });
  assert.equal(await view.nodeOf("gone"), undefined);
  assert.equal(await view.nodeOf(undefined), undefined);
});

test("A change outside the editor refreshes the selected instance, and clears one that is gone", async () => {
  for (const gone of [false, true]) {
    const calls: string[] = [];
    const view = Object.assign(Object.create(FileExplorerViewProvider.prototype), {
      projectGeneration: 0, selectedId: "a",
      serviceFromNodeId: () => "Workspace", nodeFromBackend: (node: unknown) => node,
      backend: { selectDetails: async (id: string) => {
        if (gone) { throw new Error("Node not found"); }
        return { details: { id } };
      } },
      model: { rememberNode: (node: { id: string }) => { calls.push(`remember ${node.id}`); } },
      propertiesProvider: {
        refreshCurrentForServices: async (services: string[]) => { calls.push(`refresh ${services}`); },
        resetProjectState: () => { calls.push("clear"); },
      },
    });
    await view.refreshSelected(["Lighting"]);
    await view.refreshSelected(["Workspace"]);
    assert.deepEqual(calls, gone ? ["clear"] : ["remember a", "refresh Workspace"]);
    assert.equal(view.selectedId, gone ? undefined : "a");
  }
});

test("Closing the window while the Explorer reads a service again shows no error", async () => {
  const reload = deferred<void>();
  const shown: string[] = [];
  Object.assign(vscode, { window: { showErrorMessage: (text: string) => { shown.push(text); } } });
  const view = Object.assign(Object.create(FileExplorerViewProvider.prototype), {
    projectGeneration: 0, propertyOnlyStaleServices: new Set(), pushError: (text: string) => { shown.push(text); },
    stopPackageCursorPolling: () => {}, model: { invalidateServices: () => {} },
    backend: { reloadServices: () => reload.promise, dispose: () => reload.reject(new Error("Explorer backend request 3 cancelled.")) },
  });
  Object.assign(workspace, {
    workspaceFolders: [{ uri: { fsPath: os.tmpdir() } }],
    getConfiguration: () => ({ get: (_key: string, fallback: unknown) => fallback, inspect: () => undefined }),
  });
  const pending = view.refreshServices(["Workspace"]);
  view.dispose();
  await pending;
  assert.deepEqual(shown, []);
});

test("Of several folders Renium works on the chosen one, else on the first that holds a project", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "renium-folders-"));
  const [web, a, b] = ["web", "a", "b"].map((name) => path.join(root, name));
  fs.mkdirSync(path.join(web, "src"), { recursive: true });
  for (const project of [a, b]) {
    fs.mkdirSync(project);
    fs.writeFileSync(path.join(project, "renium.project.jsonc"), "{}");
  }
  const open = (...folders: string[]) => { workspace.workspaceFolders = folders.map((fsPath) => ({ uri: { fsPath } })); };
  open(web, a, b);
  assert.equal(pickWorkspaceRoot(), a);
  chooseProjectFolder(b);
  assert.equal(pickWorkspaceRoot(), b);
  open(web, a);
  assert.equal(pickWorkspaceRoot(), a);
  for (const name of ["default.project.json", "default.project.jsonc"]) {
    fs.writeFileSync(path.join(web, name), "{}");
    chooseProjectFolder(undefined);
    assert.equal(pickWorkspaceRoot(), web);
    fs.rmSync(path.join(web, name));
  }
  open(web);
  assert.equal(pickWorkspaceRoot(), web);
  workspace.workspaceFolders = undefined;
  assert.equal(pickWorkspaceRoot(), undefined);
  fs.rmSync(root, { recursive: true });
});
