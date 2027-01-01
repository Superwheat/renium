import assert from "node:assert/strict";
import * as fs from "node:fs";
import Module from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import { after, beforeEach, test } from "node:test";

const home = fs.mkdtempSync(path.join(os.tmpdir(), "renium-settings-"));
const project = path.join(home, "project");
const before = { ...process.env };
Object.assign(process.env, {
  HOME: home, USERPROFILE: home, APPDATA: path.join(home, "AppData"), XDG_CONFIG_HOME: path.join(home, ".config"),
});
let chosen: Record<string, unknown> = {};
const vscode = {
  workspace: {
    workspaceFolders: [{ uri: { fsPath: project } }],
    getConfiguration: () => ({ inspect: (key: string) => ({ workspaceValue: chosen[key] }) }),
  },
  window: {},
  Uri: { file: (fsPath: string) => ({ fsPath }) },
};
const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
const original = loader._load;
loader._load = (request, parent, isMain) => request === "vscode" ? vscode : original.call(loader, request, parent, isMain);
const { SyncConfigResolver } = require("../src/syncConfig");
const { loadSharedConfig, userConfigPath } = require("../src/sharedConfig");
loader._load = original;

const tools = path.resolve(__dirname, "../../..");
type Setting = { type: string; default?: unknown; enum?: string[] };
const shown: Record<string, Setting> = Object.fromEntries(
  Object.entries(JSON.parse(fs.readFileSync(path.join(tools, "renium-vscode-extension/package.json"), "utf8")).contributes.configuration.properties)
    .map(([name, setting]) => [name.replace("renium.", ""), setting as Setting]),
);
/** What only the editor reads; `rbx cfg` does not take it. */
const ofTheEditor = /^(automaticUpdateChecks|localPlaceUpdateBehavior|collaboration\..*)$/;

function write(file: string, key: string, value: unknown): void {
  const config = key.split(".").reduceRight<unknown>((inner, part) => ({ [part]: inner }), value);
  fs.mkdirSync(path.dirname(file), { recursive: true });
  fs.writeFileSync(file, JSON.stringify(config));
}
function other(setting: Setting): unknown {
  if (setting.enum) { return setting.enum.find(value => value !== setting.default); }
  if (setting.type === "boolean") { return !setting.default; }
  if (setting.type === "array") { return ["Lighting"]; }
  return setting.type === "string" ? "another" : Number(setting.default ?? 0) + 7;
}
/** The names in a list that the command line's source holds. */
function names(file: string, list: RegExp): string[] {
  const text = fs.readFileSync(path.join(tools, "renium", file), "utf8").match(list)?.[1] ?? "";
  return [...text.matchAll(/"([\w.]+)"/g)].map(([, name]) => name);
}

beforeEach(() => {
  chosen = {};
  fs.rmSync(project, { recursive: true, force: true });
  fs.mkdirSync(path.join(project, ".git"), { recursive: true });
  fs.writeFileSync(path.join(project, "renium.project.jsonc"), "{}");
  fs.rmSync(userConfigPath(), { force: true });
});
after(() => {
  for (const name of ["HOME", "USERPROFILE", "APPDATA", "XDG_CONFIG_HOME"]) {
    if (before[name] === undefined) { delete process.env[name]; } else { process.env[name] = before[name]; }
  }
  fs.rmSync(home, { recursive: true, force: true });
});

test("The editor opens a project with any setting that `rbx cfg set` takes", () => {
  const all = new Map(Object.entries(shown).filter(([name]) => !ofTheEditor.test(name)));
  const build = fs.readFileSync(path.join(tools, "renium/build.rs"), "utf8");
  const added = [...build.matchAll(/\(\s*"([\w.]+)"\.to_string\(\),\s*"(\w+)"\.to_string\(\),[^)]*?(?:\)|)[^[]*?vec!\[([^\]]*)\]/g)];
  for (const [, name, type, values] of added) {
    const list = [...values.matchAll(/"(\w+)"/g)].map(([, value]) => value);
    all.set(name, { type, enum: list.length ? list : undefined });
  }
  assert.ok(added.length >= 9 && all.has("yes") && all.has("agentGuides"), [...all.keys()].join());
  for (const [name, setting] of all) {
    for (const value of setting.enum ?? [other(setting)]) {
      write(userConfigPath(), name, value);
      assert.doesNotThrow(() => loadSharedConfig(project, project), `${name}=${JSON.stringify(value)}`);
    }
    write(userConfigPath(), name, { wrong: 1 });
    assert.throws(() => loadSharedConfig(project, project), new RegExp(name.replace(".", "\\.")));
  }
  const retired = names("src/project/config/mod.rs", /RETIRED_SETTINGS: &\[&str\] = &\[([^\]]*)\]/);
  assert.ok(retired.length > 3);
  for (const name of retired) {
    write(userConfigPath(), name, name.endsWith("Limit") ? 5 : name.endsWith("Resolution") ? "prompt" : true);
    assert.doesNotThrow(() => loadSharedConfig(project, project), name);
  }
});

test("A setting of this computer is refused in a project, as on the command line", () => {
  const own = [...names("src/project/config/mod.rs", /USER_SETTINGS: \[&str; \d+\] = \[([^\]]*)\]/), "trustedProjects"];
  assert.ok(own.length > 5);
  for (const name of own) {
    write(path.join(project, ".renium/config.json"), name, "any");
    assert.throws(() => loadSharedConfig(project, project), new RegExp(`${name} is global`));
  }
});

const resolver = () => new SyncConfigResolver({ extensionPath: home }, { appendLine() {} }, () => undefined);
const read = (setting: unknown, config: Record<string, unknown>, name: string): unknown =>
  name.split(".").reduce<unknown>((from, part) => (from as Record<string, unknown>)?.[part], config) ?? setting;

test("The editor works with the default that its settings page shows", () => {
  const config = resolver().get();
  assert.equal(config.projectRoot, project);
  for (const [name, setting] of Object.entries(shown)) {
    if (["projectRoot", "cliPath"].includes(name)) { continue; }
    assert.deepEqual(read(setting.default, config, name.replace(/^liveSync\./, "")), setting.default, name);
  }
});

test("Each setting reaches what it is for, from the editor and from a file of the project", () => {
  const elsewhere = /^(studio(Audio|Fps|Headless|Program).*|projectRoot|automaticUpdateChecks|localPlaceUpdateBehavior|collaboration\..*)$/;
  const plain = JSON.stringify(resolver().get());
  for (const [name, setting] of Object.entries(shown).filter(([name]) => !elsewhere.test(name))) {
    const value = name === "bridgePorts" ? "9001,9002" : other(setting);
    chosen = { [name]: value };
    const fromEditor = JSON.stringify(resolver().get());
    assert.notEqual(fromEditor, plain, `${name} changes nothing`);
    chosen = {};
    if (/(cliPath|gitPath|wallyPath)$/.test(name)) { continue; }
    write(path.join(project, ".renium/config.json"), name, value);
    assert.equal(JSON.stringify(resolver().get()), fromEditor, name);
    fs.rmSync(path.join(project, ".renium"), { recursive: true });
  }
});

test("A value that cannot be used gives way to the nearest that can", () => {
  chosen = { bridgePorts: "8781", bridgeWaitSeconds: 0, autoSyncDebounceMs: 150.7, "gitSync.timeoutSeconds": "soon", services: [" "], logLevel: "LOUD" };
  const config = resolver().get();
  assert.deepEqual(
    [config.bridgePorts, config.bridgeWaitSeconds, config.autoSyncDebounceMs, config.gitSync.timeoutSeconds, config.services.length, config.logLevel],
    ["8781,8782", 1, 150, 120, (shown.services.default as string[]).length, "info"],
  );
  assert.equal(resolver().get({ logLevel: "debug" }).logLevel, "debug", "the plugin's own level goes first");
  vscode.workspace.workspaceFolders.length = 0;
  assert.equal(resolver().tryGet(), undefined);
  vscode.workspace.workspaceFolders.push({ uri: { fsPath: project } });
});
