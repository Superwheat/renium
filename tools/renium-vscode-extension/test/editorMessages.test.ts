import assert from "node:assert/strict";
import * as fs from "node:fs";
import Module from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import { beforeEach, test } from "node:test";

const shown: { kind: string; text: string; choices: unknown[] }[] = [];
const ran: string[] = [];
const commands = new Map<string, (...args: unknown[]) => Promise<unknown>>();
let answer: string | undefined;
const show = (kind: string) => async (text: string, ...choices: unknown[]) => { shown.push({ kind, text, choices }); return answer; };
class MarkdownString {
  constructor(public value = "") {}
  appendText(text: string): this { this.value += text.replace(/[\\`*_{}[\]()#+\-!<>]/g, "\\$&"); return this; }
  appendMarkdown(text: string): this { this.value += text; return this; }
}
const vscode = {
  MarkdownString,
  workspace: { workspaceFolders: [] as unknown[] },
  window: { showErrorMessage: show("error"), showInformationMessage: show("information"), showWarningMessage: show("warning") },
  commands: {
    registerCommand: (id: string, run: (...args: unknown[]) => Promise<unknown>) => { commands.set(id, run); return {}; },
    executeCommand: async (id: string) => { ran.push(id); },
  },
  Uri: { joinPath: (...parts: unknown[]) => ({ fsPath: parts.slice(1).join("/") }) },
  TreeItem: class { constructor(public label: string) {} },
  TreeItemCollapsibleState: { None: 0, Collapsed: 1 },
  ThemeIcon: class {}, ThemeColor: class {}, EventEmitter: class { event = () => undefined; fire() {} },
};
const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
const original = loader._load;
loader._load = (request, parent, isMain) => request === "vscode" ? vscode : original.call(loader, request, parent, isMain);
const { registerCommand, shownFailures } = require("../src/utils");
const { FileExplorerViewProvider } = require("../src/fileExplorerView");
const { FilePropertiesViewProvider } = require("../src/filePropertiesView");
const { PackagesTreeProvider } = require("../src/packagesView");
loader._load = original;

beforeEach(() => { shown.length = 0; ran.length = 0; answer = undefined; });

test("A menu command that fails says why in a message, once", async () => {
  registerCommand("renium.pull", async () => { throw new Error("No Studio is open."); });
  await commands.get("renium.pull")?.();
  assert.deepEqual(shown, [{ kind: "error", text: "No Studio is open.", choices: [] }]);
  const told = new Error("told already");
  shownFailures.add(told);
  registerCommand("renium.push", async () => { throw told; });
  await commands.get("renium.push")?.();
  assert.equal(shown.length, 1);
});

test("A failed action leaves the tree as it is", async () => {
  const errors: string[] = [];
  let receive: (message: unknown) => void = () => undefined;
  const tasks = new Set<Promise<unknown>>();
  const view = Object.assign(Object.create(FileExplorerViewProvider.prototype), {
    extensionUri: {}, activeMessageTasks: tasks, renderHtml: () => "", getHtml: () => "",
    onMessage: async () => { throw new Error("Studio is gone"); },
    pushError: (text: string) => { errors.push(text); },
  });
  const webviewView = {
    visible: false, onDidChangeVisibility() {}, onDidDispose() {},
    webview: { options: {}, html: "", asWebviewUri: () => "", postMessage() {}, onDidReceiveMessage: (handler: typeof receive) => { receive = handler; } },
  };
  try { view.resolveWebviewView(webviewView); } catch { /* the rest draws the page */ }
  for (const type of ["deleteInstance", "pasteInstance", "getRows"]) {
    receive({ type });
    await Promise.allSettled([...tasks]);
  }
  assert.equal(shown.filter(one => one.text === "Explorer action failed. Studio is gone").length, 3);
  assert.deepEqual(errors, ["Studio is gone"], "only the rows themselves are replaced by their error");
});

test("A folder without a project is told in the Explorer alone", async () => {
  const folder = fs.mkdtempSync(path.join(os.tmpdir(), "renium-empty-"));
  try {
    vscode.workspace.workspaceFolders = [{ uri: { fsPath: folder } }];
    const errors: string[] = [];
    const view = Object.assign(Object.create(FileExplorerViewProvider.prototype), {
      projectGeneration: 0, backend: { initialize: async () => { throw new Error("No Renium project in it"); } },
      pushError: (text: string) => { errors.push(text); },
    });
    await view.refresh();
    assert.match(errors[0], /has no Renium project yet.*Start Live Sync.*rbx init/);
    assert.deepEqual(shown, []);
    fs.writeFileSync(path.join(folder, "renium.project.jsonc"), "{}");
    await view.refresh();
    assert.equal(shown.length, 1, "a project that does not open is an error");
  } finally {
    vscode.workspace.workspaceFolders = [];
    fs.rmSync(folder, { recursive: true });
  }
});

test("An attribute never takes the place of another one", async () => {
  const written: unknown[][] = [];
  const view = Object.assign(Object.create(FilePropertiesViewProvider.prototype), {
    model: { setValue: async (_node: unknown, ...set: unknown[]) => { written.push(set); } }, reloadCurrent: async () => undefined,
  });
  const node = { name: "Door", attributes: { Price: 5, Kind: "wall" } };
  await assert.rejects(view.addAttribute(node, "Price", "string"), /Door already has an attribute named Price/);
  await assert.rejects(view.renameAttribute(node, "Kind", "Price"), /already has an attribute named Price/);
  assert.deepEqual(written, []);
  await view.addAttribute(node, "Open", "boolean");
  await view.renameAttribute(node, "Kind", "Sort");
  assert.deepEqual(written, [["attribute", "Open", "false"], ["attribute", "Sort", "\"wall\""], ["attribute", "Kind", "null"]]);
});

test("A package's tooltip shows its name as it is written", () => {
  const view = Object.assign(Object.create(PackagesTreeProvider.prototype), { extensionUri: {}, iconNames: new Set(), selectionGeneration: 0 });
  const item = view.getPackageNodeTreeItem({
    node: { name: "**Free** [x](command:run)", className: "Part", pathSegments: ["a"] }, childCount: 0, nodeKey: "1",
    preview: { name: "`Kit`" }, link: { id: "kit" },
  });
  assert.ok(!item.tooltip.value.includes("[x](command:run)**") && item.tooltip.value.includes("\\[x\\]"), item.tooltip.value);
});
