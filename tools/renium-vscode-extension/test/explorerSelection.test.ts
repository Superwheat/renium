import assert from "node:assert/strict";
import Module from "node:module";
import * as path from "node:path";
import { test } from "node:test";
import { parseExplorerMessage } from "../src/explorerMessages";

const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
const original = loader._load;
loader._load = (request, parent, isMain) => request === "vscode" ? {} : original.call(loader, request, parent, isMain);
const { FileExplorerViewProvider } = require("../src/fileExplorerView");
const { FilePropertiesViewProvider } = require("../src/filePropertiesView");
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
