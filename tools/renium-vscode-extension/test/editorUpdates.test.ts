import assert from "node:assert/strict";
import Module from "node:module";
import { test } from "node:test";

const order: string[] = [];
let answers: (string | undefined)[] = [];
const anything: unknown = new Proxy(class {}, {
  get: (target, name) => name === "prototype" ? target.prototype : name === Symbol.toPrimitive ? () => "" : anything,
  apply: () => anything,
});
const window = {
  withProgress: async (shown: { title: string }, work: () => Promise<void>) => {
    order.push(`begins: ${shown.title}`);
    try { await work(); } finally { order.push("ends"); }
  },
  showInformationMessage: async (text: string, ...choices: unknown[]) => { order.push(`${text} [${choices.filter(one => typeof one === "string").join(", ")}]`); return answers.shift(); },
};
const vscode = new Proxy({}, {
  get: (_target, name) => name === "window" ? window
    : name === "commands" ? { executeCommand: async (id: string) => { order.push(id); } }
      : name === "ProgressLocation" ? { Notification: 1 } : anything,
});
const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
const original = loader._load;
loader._load = (request, parent, isMain) => request === "vscode" ? vscode : original.call(loader, request, parent, isMain);
const { RobloxSyncController } = require("../src/extension");
loader._load = original;

function editor(run: () => Promise<unknown>): { calls: string[][]; offerUpdate(status: unknown): Promise<void>; installUpdate(status: unknown): Promise<void> } {
  order.length = 0;
  const calls: string[][] = [];
  const nothing = () => undefined;
  return Object.assign(Object.create(RobloxSyncController.prototype), {
    calls, context: { extensionPath: "/editor/extensions/renium" }, chooseLocalPlaceUpdateBehavior: async () => ({ behavior: "leaveOpen", localCount: 0 }),
    stopConsoleFollow: async () => undefined, disposeLiveSyncRuntime: async () => undefined, stopStudioActionPolling: nothing,
    updateCli: () => "renium", currentEditorCli: () => "code",
    runCommand: async (_cli: string, args: string[]) => { calls.push(args); return run(); },
  });
}
const newer = { updateAvailable: true, latestVersion: "9.0.0" };

test("A newer Renium is offered until somebody chooses, and Later installs nothing", async () => {
  const one = editor(async () => ({ code: 0, output: "{}" }));
  answers = ["Later"];
  await one.offerUpdate(newer);
  assert.deepEqual(order, ["Renium 9.0.0 is available. [Update, Later]"]);
  await one.offerUpdate({ updateAvailable: false, latestVersion: "9.0.0" });
  assert.equal(order.length, 1);
  assert.deepEqual(one.calls, []);
});

test("An update ends its progress before it asks for a reload", async () => {
  const one = editor(async () => ({ code: 0, output: "{}" }));
  answers = ["Update", "Reload Editor"];
  await one.offerUpdate(newer);
  assert.deepEqual(order, [
    "Renium 9.0.0 is available. [Update, Later]", "begins: Installing Renium 9.0.0", "ends",
    "Renium 9.0.0 is installed. Reload the editor to use it. [Reload Editor]", "workbench.action.reloadWindow",
  ]);
  const args = one.calls[0];
  assert.deepEqual(args.slice(2, 4), ["update", "apply"]);
  assert.equal(args[args.indexOf("--editor-cli") + 1], "code");
  assert.equal(args[args.indexOf("--local-places") + 1], "leave-open");
});

test("Two windows' worth of clicks install an update once, and a failed one can be tried again", async () => {
  let fails = true;
  const one = editor(async () => { await new Promise(resolve => setTimeout(resolve, 5)); return fails ? { code: 1, output: "", error: "no network" } : { code: 0, output: "{}" }; });
  answers = [];
  const both = await Promise.allSettled([one.installUpdate(newer), new Promise(resolve => setTimeout(resolve, 1)).then(() => one.installUpdate(newer))]);
  assert.deepEqual(both.map(result => result.status), ["rejected", "rejected"]);
  assert.equal(one.calls.length, 1);
  assert.ok(!order.some(text => text.includes("is installed")));
  fails = false;
  await one.installUpdate(newer);
  assert.equal(one.calls.length, 2);
});
