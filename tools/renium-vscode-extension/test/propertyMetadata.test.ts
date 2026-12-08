import assert from "node:assert/strict";
import { test } from "node:test";
import fs from "node:fs";
import path from "node:path";
import Module from "node:module";

test("metadata is read once across projects and invalidates on replacement", () => {
  let revision = 1;
  let metadataReads = 0;
  const apiReads = new Map<string, number>();
  const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
  const original = loader._load;
  const isMetadata = (name: string) => name.endsWith("roblox-properties.generated.json");
  const isApi = (name: string) => name.endsWith(`${path.sep}API-Dump.json`);
  const filesystem = {
    ...fs,
    existsSync: (name: string) => isMetadata(name) || isApi(name),
    statSync: (name: string) => ({ size: 100, mtimeMs: isMetadata(name) ? revision : 1 }),
    readFileSync: (name: string) => {
      if (isMetadata(name)) {
        metadataReads += 1;
        return JSON.stringify({ classes: { Fixture: { Value: { type: "String", visible: true, displayName: `Value ${revision}` } } } });
      }
      assert.ok(isApi(name));
      apiReads.set(name, (apiReads.get(name) ?? 0) + 1);
      return JSON.stringify({ Classes: {}, Enums: {} });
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
  const node = { className: "Fixture", properties: {} } as never;
  const rows = (project: string) => properties.propertyRowsForNode(node, { projectRoot: path.resolve(project) } as never);
  for (const project of ["project-a", "project-b", "project-a"]) {
    assert.equal(rows(project)[0].displayName, "Value 1");
  }
  assert.equal(metadataReads, 1);
  assert.deepEqual([...apiReads.values()], [1, 1]);
  revision = 2;
  assert.equal(rows("project-a")[0].displayName, "Value 2");
  assert.equal(rows("project-b")[0].displayName, "Value 2");
  assert.equal(metadataReads, 2);
});
