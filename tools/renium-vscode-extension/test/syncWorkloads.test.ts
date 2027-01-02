import assert from "node:assert/strict";
import Module from "node:module";
import { test } from "node:test";
import * as path from "node:path";

const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
const original = loader._load;
let queryCount = 0;
const ran: string[] = [];
let query: Record<string, unknown> = {};
const queryResult = Promise.resolve({ sourcePaths: ["a.luau", "b.luau"] });
loader._load = (request, parent, isMain) => {
  if (request === "vscode") { return {}; }
  if (request === "./fileExplorer") { return { logPackageDragDebug: () => undefined }; }
  if (request === "./fileExplorerCore") {
    return {
      getExplorerConfig: () => ({ projectRoot: "test" }),
      settingsFileForService: () => "test.renium",
      runBytecodeBatchOne: (_cfg: unknown, _file: unknown, _service: unknown, op: Record<string, unknown>) => {
        queryCount += 1;
        query = op;
        return queryResult;
      },
      normalizeId: (service: string, id: string) => `${service}:${id}`,
      runJsonCli: async (_cfg: unknown, args: string[]) => {
        ran.push(args.filter((arg) => arg !== "-r" && arg !== "test").join(" "));
        return { rootSettingsId: "copy", changedPaths: [] };
      },
    };
  }
  return original.call(loader, request, parent, isMain);
};
const { PackageSyncController } = require("../src/packageSyncController") as typeof import("../src/packageSyncController");
const { FileExplorerModel } = require("../src/fileExplorerModel") as typeof import("../src/fileExplorerModel");
loader._load = original;

type Pending = { projectRoot: string; generation: number };
type TestController = {
  pendingLinkPackageSourcePaths: Map<string, Pending>;
  flushLinkPackageSourceChanges(root: string, generation: number): Promise<void>;
  linkApply(): Promise<void>;
};
const root = path.resolve("test-project");
const source = path.join(root, "shared.renium");
function controller(): TestController {
  return Object.assign(Object.create(PackageSyncController.prototype), {
    host: {
      getConfig: () => ({ projectRoot: root }),
      experienceGeneration: () => 1,
      experienceChanging: () => false,
      output: { appendLine: () => undefined },
    },
    pendingLinkPackageSourcePaths: new Map([[source, { projectRoot: root, generation: 1 }]]),
    invalidateLinkStatusCache: () => undefined,
    resolveLinkStatus: async () => ({ kind: "success", value: { links: [{ id: "shared", sourcePath: source, activeTargetCount: 1 }] } }),
    absoluteLinkSourcePath: (_cfg: unknown, file: string) => file,
    refreshFileExplorerSafe: async () => undefined,
    scheduleLinkPackageSourceFlush: () => undefined,
    linkApply: async () => undefined,
  }) as TestController;
}

test("overlapping flushes serialize and do not repeat acknowledged events", async () => {
  const c = controller();
  let active = 0;
  let peak = 0;
  let applies = 0;
  c.linkApply = async () => {
    active += 1;
    applies += 1;
    peak = Math.max(peak, active);
    await new Promise<void>((resolve) => setImmediate(resolve));
    active -= 1;
  };
  await Promise.all(Array.from({ length: 100 }, () => c.flushLinkPackageSourceChanges(root, 1)));
  assert.equal(peak, 1);
  assert.equal(applies, 1);
});

test("failed apply preserves pending work and rejects stale project generations", async () => {
  const c = controller();
  c.linkApply = async () => { throw new Error("backend unavailable"); };
  await c.flushLinkPackageSourceChanges(root, 1);
  assert.equal(c.pendingLinkPackageSourcePaths.size, 1);
  let applied = false;
  c.linkApply = async () => { applied = true; };
  await c.flushLinkPackageSourceChanges(root, 0);
  assert.equal(applied, false);
  await c.flushLinkPackageSourceChanges(root, 1);
  assert.equal(applied, true);
});

test("new save during an apply remains pending for the next flush", async () => {
  const c = controller();
  let applied = 0;
  c.linkApply = async () => {
    applied += 1;
    if (applied === 1) { c.pendingLinkPackageSourcePaths.set(source, { projectRoot: root, generation: 1 }); }
  };
  await c.flushLinkPackageSourceChanges(root, 1);
  assert.equal(c.pendingLinkPackageSourcePaths.size, 1);
  await c.flushLinkPackageSourceChanges(root, 1);
  assert.equal(applied, 2);
  assert.equal(c.pendingLinkPackageSourcePaths.size, 0);
});

test("subtree sources use one query regardless of loaded child count", async () => {
  const model = new FileExplorerModel();
  queryCount = 0;
  const node = { kind: "instance", service: "Workspace", settingsId: "canonical", projectionSettingsId: "projected", children: Array(1000).fill("child") };
  const sources = await model.sourcePathsForSubtree(node as Parameters<typeof model.sourcePathsForSubtree>[0]);
  assert.deepEqual(sources, ["a.luau", "b.luau"]);
  assert.equal(queryCount, 1);
  assert.deepEqual(query, { type: "sources", id: "projected" });
});

test("An instance copied or moved into another service shows before it is pushed", async () => {
  const steps: string[] = [];
  const model = Object.assign(Object.create(FileExplorerModel.prototype), {
    projectGeneration: 0,
    nodesById: new Map([["Lighting:copy", "copied"], ["Lighting:a", "moved"]]),
    ensureLoaded: async (node: unknown) => node, ensureDetails: async (node: unknown) => node, isDescendantOf: () => false,
    openSourcePaths: async () => [], loadChildren: async () => undefined, reloadParentChildren: async () => undefined,
    onWritten: async (node: unknown) => { steps.push(`show ${node}`); }, pushChangedPathsToStudio: async () => { steps.push("push"); },
    withPausedProjectWrite: async (write: () => Promise<unknown>, finish: (written: unknown) => Promise<unknown>) => {
      const written = await write();
      await finish(written);
      return written;
    },
  });
  const door = { kind: "instance", treeId: "Workspace:a", service: "Workspace", settingsId: "a" };
  const lighting = { kind: "service", treeId: "service:Lighting", service: "Lighting", settingsId: "root" };
  assert.equal(await model.cloneInstance(door, lighting), "copied");
  assert.equal(await model.moveInstance(door, lighting), "moved");
  assert.deepEqual(ran, ["clone Workspace -i a --to-service Lighting", "mv Workspace -i a --to-service Lighting"]);
  assert.deepEqual(steps, ["show copied", "push", "show moved", "push"]);
});

test("An instance can be worked on while its service is read again, as right after a rename", async () => {
  const model = new FileExplorerModel();
  const door = (settingsFile: string) => ({ kind: "instance", treeId: "Workspace:a", service: "Workspace", settingsId: "a", settingsFile, loaded: true, detailsLoaded: true, children: [] }) as never;
  const here = door(path.join("test", "src", "Workspace.renium"));
  assert.equal(await model.ensureLoaded(here), here);
  assert.equal(await model.loadDetails(here), here);
  await assert.rejects(model.ensureLoaded(door(path.join("other", "src", "Workspace.renium"))), /no longer belongs/);
});
