import assert from "node:assert/strict";
import * as fs from "node:fs";
import Module from "node:module";
import * as path from "node:path";
import { test } from "node:test";
import * as vm from "node:vm";
import ts from "typescript";
import { fileExplorerWebviewHtml } from "../src/fileExplorerWebview";

const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
const original = loader._load;
loader._load = (request, parent, isMain) => request === "vscode" ? {} : original.call(loader, request, parent, isMain);
const { linkPathKey, nodeLinkPathKey } = require("../src/fileExplorerCore");
loader._load = original;

const html = fileExplorerWebviewHtml({
  assetBase: "", classNames: [], availableIconNames: new Set(), initialRows: "[]", maxStoreDroppedBytes: 1,
});
const script = html.split("<script>")[1].split("</script>")[0];
const tree = ts.createSourceFile("explorer.js", script, ts.ScriptTarget.Latest, true, ts.ScriptKind.JS);
const functions = new Map<string, string>();
const listeners: string[] = [];
function visit(node: ts.Node): void {
  if (ts.isFunctionDeclaration(node) && node.name) { functions.set(node.name.text, node.getText(tree)); }
  if (ts.isExpressionStatement(node) && /^\w+\.addEventListener\(/.test(node.getText(tree))) { listeners.push(node.getText(tree)); }
  ts.forEachChild(node, visit);
}
visit(tree);

type Row = { id: string; parentId: string | null; kind: string; hasChildren?: boolean; expanded?: boolean; linkPathKey?: string };
type Key = { key: string; shiftKey?: boolean; ctrlKey?: boolean };

/** The functions and listeners of the Explorer's page around a tree of four rows. */
function page(platform = "Win32") {
  const posted: Record<string, unknown>[] = [];
  const handlers = new Map<string, ((event: unknown) => void)[]>();
  const fire = (name: string, event: unknown) => { for (const handler of handlers.get(name) ?? []) { handler(event); } };
  const element = (name: string) => ({
    value: "", innerHTML: "", scrollTop: 0, clientHeight: 200, offsetWidth: 10, offsetHeight: 10, style: {} as Record<string, string>,
    classList: { add() {}, remove() {}, contains: () => false },
    focus() {},
    addEventListener(type: string, handler: (event: unknown) => void) { handlers.set(`${name}.${type}`, [...handlers.get(`${name}.${type}`) ?? [], handler]); },
    dispatchEvent(event: { type: string }) { fire(`${name}.${event.type}`, event); },
  });
  const rows: Row[] = [
    { id: "service", parentId: null, kind: "service", hasChildren: true, expanded: true },
    { id: "folder", parentId: "service", kind: "instance", hasChildren: true, expanded: false },
    { id: "door", parentId: "service", kind: "instance" },
    { id: "lamp", parentId: "service", kind: "instance" },
  ];
  const context: vm.Context = vm.createContext({
    vscode: { postMessage: (message: Record<string, unknown>) => { posted.push(message); } },
    nodes: Object.fromEntries(rows.map(row => [row.id, row])), rowCache: rows, flatRows: [], rowWindowStart: 0, ROW_HEIGHT: 22,
    tree: element("tree"), search: element("search"), menu: element("menu"), classPicker: element("classPicker"),
    navigator: { platform }, window: { innerWidth: 500, innerHeight: 500 }, Event: class { constructor(public type: string) {} },
    selectedId: null, menuNode: null, menuX: 0, menuY: 0, filter: "", searchRevealId: null, searchMatchCount: 0, searchRevision: 3,
    loadingIds: {}, selectTimer: 0, hasClipboardInstance: true, linkKeys: {}, suppressRenameFocusoutRender: false,
    applySelection: (id: string) => { context.selectedId = id; }, syncSelectionToHost() {}, postSelection() {}, captureScrollAnchor() {},
    render() {}, visibleStart: () => 0, visibleCount: () => 9, closeMenus() {}, hideSearchSuggestions() {}, rememberPointerEvent() {},
    startRename: (id: string) => { posted.push({ type: "rename", nodeId: id }); }, flatRowIndex: () => -1,
    setTimeout: () => 1, clearTimeout() {},
    finishPointerRenameCleanup() {}, selectNode: (id: string) => { context.selectedId = id; }, showClassPickerForButton: (_button: unknown, id: string) => { posted.push({ type: "pick", nodeId: id }); },
  });
  for (const name of ["rowIndexOf", "selectRow", "arrowKey", "toggleNode", "jumpMatch", "nodeLinkState", "canDesyncPackage"]) {
    const text = functions.get(name);
    assert.ok(text, `no function ${name} in the page`);
    vm.runInContext(text, context);
  }
  for (const listener of listeners) {
    if (/^(tree|search)\.addEventListener\('(keydown|contextmenu|click)'/.test(listener)) { vm.runInContext(listener, context); }
  }
  const press = (where: string, event: Key) => {
    let taken = false;
    const all = { shiftKey: false, ctrlKey: false, metaKey: false, altKey: false, target: { tagName: "DIV" }, preventDefault() { taken = true; } };
    fire(`${where}.keydown`, { ...all, ...event });
    return taken;
  };
  const menuOf = (id: string): string[] => {
    const row = { dataset: { id } };
    fire("tree.contextmenu", { target: { closest: () => row }, preventDefault() {}, clientX: 1, clientY: 1 });
    return [...String(context.menu.innerHTML).matchAll(/data-c="(\w+)"/g)].map(found => found[1]);
  };
  const click = (id: string, on?: string) => {
    const part = { dataset: { id }, classList: { contains: () => false } };
    fire("tree.click", { target: { closest: (wanted: string) => wanted === ".row" || wanted === on ? part : null }, preventDefault() {}, stopPropagation() {} });
  };
  return { context, posted, press, menuOf, click };
}

test("The arrow keys go through the tree, open and close it", () => {
  const { context, posted, press } = page();
  const at = (key: string) => { assert.ok(press("tree", { key }), `${key} is taken`); return context.selectedId; };
  assert.deepEqual(["ArrowDown", "ArrowDown", "ArrowDown", "ArrowUp"].map(at), ["service", "folder", "door", "folder"]);
  assert.equal(at("ArrowRight"), "folder");
  assert.deepEqual([posted.at(-1)?.type, posted.at(-1)?.nodeId], ["expandNode", "folder"]);
  assert.equal(at("ArrowRight"), "door", "an open one leads to what it holds");
  assert.equal(at("ArrowLeft"), "service", "one without children leads to its parent");
  at("ArrowLeft");
  assert.deepEqual([posted.at(-1)?.type, posted.at(-1)?.nodeId], ["collapseNode", "service"]);
  assert.equal(press("tree", { key: "ArrowDown", ctrlKey: true }), false, "the editor's own keys stay its own");
});

test("Delete removes the chosen instance, on a Mac Backspace too, and never a service", () => {
  for (const [platform, key, removes] of [["Win32", "Delete", true], ["Win32", "Backspace", false], ["MacIntel", "Backspace", true]] as const) {
    const { context, posted, press } = page(platform);
    context.selectedId = "door";
    press("tree", { key });
    assert.deepEqual(posted.map(message => [message.type, message.nodeId]), removes ? [["deleteInstance", "door"]] : [], `${platform} ${key}`);
    posted.length = 0;
    context.selectedId = "service";
    press("tree", { key });
    assert.equal(posted.length, 0);
  }
});

test("The keys of a search go to the next match, back, into the tree, and clear it", () => {
  const { context, posted, press } = page();
  Object.assign(context, { filter: "door", searchMatchCount: 2 });
  press("search", { key: "Enter" });
  press("search", { key: "Enter", shiftKey: true });
  assert.deepEqual(posted.map(message => [message.type, message.delta]), [["jumpMatch", 1], ["jumpMatch", -1]]);
  context.search.value = "door";
  press("search", { key: "Escape" });
  assert.equal(context.search.value, "");
  assert.equal(press("search", { key: "Escape" }), false, "an empty search leaves the key alone");
  press("search", { key: "ArrowDown" });
  assert.equal(context.selectedId, "service");
});

test("The menu of a linked instance breaks its link, a broken one links it again", () => {
  const { context, menuOf } = page();
  const key = nodeLinkPathKey({ kind: "instance", service: "Workspace", name: "Door", pathSegments: ["Workspace", "Lobby", "Door"] });
  assert.equal(linkPathKey("Workspace", ["Workspace", "Lobby", "Door"]), key, "what a link names is what a row is called");
  context.nodes.door.linkPathKey = key;
  const link = (names: string[]) => names.filter(name => /link/i.test(name));
  assert.deepEqual(link(menuOf("door")), ["createLink"]);
  context.linkKeys = { [key]: "linked" };
  assert.deepEqual(link(menuOf("door")), ["resaveLink", "breakLink"]);
  context.linkKeys = { [key]: "broken" };
  assert.deepEqual(link(menuOf("door")), ["resaveLink", "relinkLink"]);
  assert.deepEqual(link(menuOf("service")), []);
  assert.ok(menuOf("door").includes("deleteInstance") && !menuOf("service").includes("deleteInstance"));
});

test("The menu stays inside a small view", () => {
  const style = html.match(/#menu\{[^}]*\}/)?.[0] ?? "";
  assert.match(style, /max-height:calc\(100% - 8px\)/);
  assert.match(style, /overflow:auto/);
});

test("Every command and setting the editor shows is one that exists", () => {
  const root = path.resolve(__dirname, "../..");
  const shown = JSON.parse(fs.readFileSync(path.join(root, "package.json"), "utf8")).contributes;
  const source = fs.readdirSync(path.join(root, "src")).map(file => fs.readFileSync(path.join(root, "src", file), "utf8")).join("\n");
  const commands = new Set<string>(shown.commands.map((one: { command: string }) => one.command));
  for (const command of commands) {
    assert.match(source, new RegExp(`\\(\\s*"${command.replace(/\./g, "\\.")}",\\s*(async )?\\(`), `nothing runs ${command}`);
  }
  const used = [...JSON.stringify(shown.menus).matchAll(/"command":"([^"]+)"/g), ...JSON.stringify(shown.viewsWelcome).matchAll(/command:([\w.]+)/g)];
  assert.ok(used.length > 10);
  for (const [, command] of used) {
    assert.ok(commands.has(command) || !command.startsWith("renium."), `a menu names ${command}`);
  }
  for (const setting of Object.keys(shown.configuration.properties)) {
    const name = setting.split(".").at(-1) as string;
    assert.ok(source.includes(name), `nothing reads ${setting}`);
  }
});

test("The button that adds a child leaves the row open or closed as it is", () => {
  const { context, posted, click } = page();
  click("folder", ".addBtn");
  assert.deepEqual(posted.map(message => [message.type, message.nodeId]), [["pick", "folder"]]);
  assert.equal(context.selectedId, "folder");
  click("folder", ".twisty");
  assert.equal(posted.at(-1)?.type, "expandNode");
});

/** The page's own functions with what they need around them. */
function functionsOf(names: string[], around: Record<string, unknown>): vm.Context {
  const context = vm.createContext(around);
  for (const name of names) {
    const text = functions.get(name);
    assert.ok(text, `no function ${name} in the page`);
    vm.runInContext(text, context);
  }
  return context;
}

test("A large search loads ahead of a fast scroll, and nothing that is there already", () => {
  const posted: { type: string; start: number; count: number; mode: string }[] = [];
  let later: (() => void) | undefined;
  const rows: Record<number, Row> = {};
  const have = (start: number, count: number) => { for (let at = start; at < start + count; at++) { rows[at] = { id: `${at}`, parentId: null, kind: "instance" }; } };
  const view = { start: 0 };
  const context = functionsOf(["firstMissingRow", "lastMissingRow", "cachedWindow", "schedulePrefetch", "requestRows"], {
    vscode: { postMessage: (message: typeof posted[0]) => { posted.push(message); } },
    filter: "part", totalRows: 20_000, rowCache: rows, rowCacheMode: "search", flatRows: [], rowWindowStart: 0, searchRevision: 1,
    searchInitialLoading: false, prefetchTimer: null, prefetchPending: false, rowRequestPending: false, scrollVelocityRows: 0, scrollDirection: 1,
    lastRequestedStart: -1, lastRequestedCount: 0, lastRequestMode: "search", visibleStart: () => view.start, visibleCount: () => 40,
    setTimeout: (run: () => void) => { later = run; return 1; }, clearTimeout() {}, resetRowCache() {}, renderFlatRows() {},
  });
  const ahead = () => { posted.length = 0; vm.runInContext("prefetchPending=false;schedulePrefetch()", context); later?.(); return posted.map(({ type, start }) => `${type} ${start}`); };
  have(0, 1800);
  assert.deepEqual(ahead(), ["prefetchRows 1800"]);
  have(1800, 1800);
  assert.deepEqual(ahead(), [], "what is near is there");
  context.scrollVelocityRows = 6000;
  assert.deepEqual(ahead(), ["prefetchRows 3600"], "a fast scroll looks further ahead");
  // Where the scroll outran it, the rows in view are asked for at once.
  posted.length = 0;
  view.start = 9000;
  vm.runInContext("requestRows(false)", context);
  assert.equal(posted.length, 1);
  assert.ok(posted[0].type === "getRows" && posted[0].start <= 9000 && posted[0].start + posted[0].count >= 9040, JSON.stringify(posted));
  assert.equal(context.flatRows.length, 40, "rows that load hold their place");
});

test("An ended search shows the tree again, also when its matches still arrive", () => {
  const posted: Record<string, unknown>[] = [];
  const handlers = new Map<string, (event: unknown) => void>();
  const painted: string[] = [];
  const nothing = () => undefined;
  const context = functionsOf(["decodeRow", "rememberRows", "resetRowCache", "pruneRowCache", "cachedWindow", "firstMissingRow", "renderFlatRows"], {
    vscode: { postMessage: (message: Record<string, unknown>) => { posted.push(message); } },
    window: { addEventListener: (_type: string, run: (event: unknown) => void) => { handlers.set("message", run); } },
    search: { value: "", addEventListener: (type: string, run: (event: unknown) => void) => { handlers.set(type, run); } },
    document: { activeElement: null }, tree: { scrollTop: 400 }, nodes: {}, loadingIds: {}, rowCache: {}, rowCacheCount: 0, flatRows: [],
    filter: "door", searchRevision: 4, searchLoading: true, searchInitialLoading: true, searchRequested: true, searchRevealId: "door",
    prefetchTimer: null, searchDebounce: null, selectTimer: 0, selectionRevision: 0, selectedId: null, lastRequestedCount: 0,
    rowCacheSnapshotVersion: null, rowCacheViewVersion: null, ROW_HEIGHT: 22, ROW_SERVICE: 1, ROW_HAS_CHILDREN: 2,
    visibleStart: () => 0, visibleCount: () => 2, rowHtml: (row: Row) => `<${row.id}>`, paintRows: (text: string) => { painted.push(text); },
    hideSearchSuggestions: nothing, updateSearchMeta: nothing, clearTimeout: nothing, save: nothing, syncSelectionToHost: nothing,
    captureScrollAnchor: () => null, requestRows: nothing, schedulePrefetch: nothing, render: () => vm.runInContext("renderFlatRows()", context),
  });
  for (const begin of ["window.addEventListener('message'", "search.addEventListener('input'"]) {
    vm.runInContext(listeners.find(listener => listener.startsWith(begin))!, context);
  }
  const rows = (mode: string, ids: string[]) => handlers.get("message")!({ data: {
    type: "rowsWindow", mode, start: 0, totalRows: ids.length, rows: ids.map(id => ({ id })), ...mode === "search" ? { revision: 4 } : {},
  } });
  handlers.get("input")!({});
  assert.deepEqual(posted.map(({ type, mode, revealId }) => [type, mode, revealId]), [["clearSearch", "normal", "door"]]);
  rows("search", ["door"]);
  assert.match(painted.at(-1)!, /Loading/, "matches of the search that ended are no tree");
  rows("normal", ["Workspace", "Lighting"]);
  assert.equal(painted.at(-1), "<Workspace><Lighting>");
  assert.deepEqual([context.searchLoading, context.searchInitialLoading, context.searchMatchCount], [false, false, 0]);
});

test("The filters are suggested when a search starts, and once", () => {
  const shown = new Set<string>();
  const context = functionsOf(["canShowSearchSuggestions", "showSearchSuggestionsOnce", "hideSearchSuggestions"], {
    activeTab: "explorer", search: { value: "door" }, searchSuggestionsShownThisFocus: false,
    suggestions: { classList: { add: (name: string) => shown.add(name), remove: (name: string) => shown.delete(name) } },
  });
  const offered = () => { vm.runInContext("showSearchSuggestionsOnce()", context); return shown.has("active"); };
  assert.equal(offered(), false, "not over a search that is there");
  context.search.value = "";
  assert.equal(offered(), true);
  vm.runInContext("hideSearchSuggestions()", context);
  assert.equal(offered(), false);
});
