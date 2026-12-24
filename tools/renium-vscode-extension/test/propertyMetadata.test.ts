import assert from "node:assert/strict";
import { test } from "node:test";
import fs from "node:fs";
import path from "node:path";
import Module from "node:module";

test("defaults come from the bundled database, read once until it is replaced", () => {
  let revision = 1;
  const reads: string[] = [];
  const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
  const original = loader._load;
  const bundled: Record<string, () => unknown> = {
    "roblox-properties.generated.json": () => ({ classes: { Fixture: { Value: { type: "Bool", visible: true, displayName: `Value ${revision}` } } } }),
    "rbx-dom-database.json": () => ({ Classes: { Fixture: { Properties: { Value: { Name: "Value", Scriptability: "ReadWrite", DataType: { Value: "Bool" } } }, DefaultProperties: { Value: { Bool: true } } } } }),
  };
  const filesystem = {
    ...fs,
    statSync: () => ({ size: 100, mtimeMs: revision }),
    readFileSync: (name: string) => {
      assert.equal(path.basename(path.dirname(name)), "resources");
      reads.push(path.basename(name));
      return JSON.stringify(bundled[path.basename(name)]());
    },
  };
  loader._load = (request, parent, isMain) => request === "fs" ? filesystem
    : request === "vscode" ? {} : original.call(loader, request, parent, isMain);
  let properties: typeof import("../src/explorerProperties");
  try {
    properties = require("../src/explorerProperties");
  } finally {
    loader._load = original;
  }
  const row = () => properties.propertyRowsForNode({ className: "Fixture", properties: {} } as never)[0];
  for (const expected of [1, 1, 2]) {
    revision = expected;
    assert.equal(row().displayName, `Value ${expected}`);
    assert.equal(row().value, true);
    assert.equal(reads.length, expected * 2);
  }
});
