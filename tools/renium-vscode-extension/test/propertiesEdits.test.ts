import assert from "node:assert/strict";
import fs from "node:fs";
import Module from "node:module";
import path from "node:path";
import { test } from "node:test";

const told: string[] = [];
const vscode = { window: { showErrorMessage: (text: string) => { told.push(text); } } };
// The package gets this from rbx-dom when it is built.
const database = { Classes: { Part: {
  Properties: Object.fromEntries([["CastShadow", "Bool"], ["Color", "Color3"], ["BrickColor", "BrickColor"]].map(([Name, Value]) =>
    [Name, { Name, Scriptability: "ReadWrite", DataType: { Value } }])),
  DefaultProperties: { CastShadow: { Bool: true }, BrickColor: { BrickColor: 194 } },
} } };
const resource = (file: string) => path.resolve(__dirname, "../../resources", path.basename(file));
const isDatabase = (file: string) => path.basename(file) === "rbx-dom-database.json";
const filesystem = {
  ...fs,
  statSync: (file: string) => isDatabase(file) ? { size: 1, mtimeMs: 1 } : fs.statSync(resource(file)),
  readFileSync: (file: string) => isDatabase(file) ? JSON.stringify(database) : fs.readFileSync(resource(file), "utf8"),
};
const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
const original = loader._load;
loader._load = (request, parent, isMain) => request === "vscode" ? vscode : request === "fs" ? filesystem : original.call(loader, request, parent, isMain);
const { FilePropertiesViewProvider } = require("../src/filePropertiesView");
loader._load = original;

test("An edit in Properties is taken back and repeated, also one of a default, and a refused one leaves the value there was", async () => {
  const sent: { type: string; properties?: { properties: { name: string; value: unknown }[] } }[] = [];
  const stored: string[] = [];
  const inStudio: unknown[] = [];
  let refused = "";
  const node = {
    treeId: "part", service: "Workspace", kind: "instance", name: "Part", className: "Part", parentTreeId: null, settingsFile: "",
    pathSegments: ["Workspace", "Part"], pathOrdinals: [], children: [], attributes: {},
    properties: { Color: { _type: "Color3", r: 196 / 255, g: 40 / 255, b: 28 / 255 } } as Record<string, unknown>,
  };
  const view = new FilePropertiesViewProvider({
    getNode: () => node, loadDetails: async () => node, findNodeForReference: () => undefined,
    setValue: async (_node: unknown, _scope: string, name: string, json: string) => {
      if (refused) { throw new Error(refused); }
      assert.notEqual(json, undefined, "missing field value");
      stored.push(`${name} ${json}`);
      return [];
    },
    pushPropertyToStudio: async (_node: unknown, _scope: string, name: string, value: unknown) => { inStudio.push([name, value]); },
  }, {});
  Object.assign(view, { currentNode: node, webviewReady: true, webviewView: { webview: { postMessage: (message: typeof sent[0]) => { sent.push(message); } } } });
  const shown = (name: string) => {
    const update = sent.filter(message => message.type === "updateProperties").at(-1)!;
    return update.properties!.properties.find(row => row.name === name)!.value;
  };
  const act = async (type: string, propertyName?: string, propertyValue?: unknown) => {
    await view.onMessage({ type, propertyName, propertyValue, nodeTreeId: "part" });
    await view.studioPropertyPushChain;
  };
  await act("setProperty", "CastShadow", false);
  await act("undo", "CastShadow");
  await act("redo");
  await act("undo");
  assert.deepEqual(stored, ["CastShadow false", "CastShadow true", "CastShadow false", "CastShadow true"]);
  assert.deepEqual(inStudio, [false, true, false, true].map(value => ["CastShadow", value]));
  assert.equal(shown("CastShadow"), true);
  refused = "The store is in use";
  await act("setProperty", "CastShadow", false);
  assert.deepEqual(told, ["Failed to update property. The store is in use"]);
  assert.equal(shown("CastShadow"), true, "a refused value does not stay");
  assert.deepEqual(sent.at(-1), { type: "propertyCommitDone", propertyName: "CastShadow" });
  refused = "";
  assert.equal((shown("BrickColor") as { Number?: number; number?: number }).Number, 21, JSON.stringify(shown("BrickColor")));
  await act("setProperty", "BrickColor", 23);
  assert.match(stored.at(-1)!, /^Color \{/);
  assert.equal((shown("BrickColor") as { Number?: number }).Number, 23);
});
