import assert from "node:assert/strict";
import * as fs from "node:fs";
import Module from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import { test } from "node:test";
import type * as vscode from "vscode";

class Uri {
  public constructor(
    public readonly scheme: string,
    public readonly path: string,
    public readonly query = "",
  ) {}
  public static from(parts: { scheme: string; path: string; query?: string }): Uri {
    return new Uri(parts.scheme, parts.path, parts.query);
  }
  public static parse(text: string): Uri {
    const [, scheme, rest, query] = /^([^:]+):([^?]*)\??(.*)$/.exec(text)!;
    return new Uri(scheme, rest, query);
  }
  public get fsPath(): string {
    return this.path;
  }
  public toString(): string {
    return `${this.scheme}:${this.path}${this.query && `?${this.query}`}`;
  }
}

class TabInputTextDiff {
  public constructor(
    public readonly original: Uri,
    public readonly modified: Uri,
  ) {}
}

type Provider = { provideTextDocumentContent(uri: Uri): Promise<string> };
const versions = new Map<string, string>();
const shown: unknown[][] = [];
const closed: unknown[] = [];
let provider: Provider;
let opened: (event: { opened: unknown[] }) => void;
const group = { viewColumn: 2, tabs: [] as unknown[] };
const nothing = { dispose: () => undefined };
const stand = {
  Uri,
  TabInputTextDiff,
  EventEmitter: class {},
  Disposable: { from: () => nothing },
  commands: { executeCommand: async (...call: unknown[]) => shown.push(call) },
  window: {
    tabGroups: {
      all: [group],
      close: async (tab: unknown) => closed.push(tab),
      onDidChangeTabs: (listener: typeof opened) => {
        opened = listener;
        return nothing;
      },
    },
  },
  workspace: {
    textDocuments: [],
    createFileSystemWatcher: () => ({
      onDidChange: () => nothing,
      onDidCreate: () => nothing,
      onDidDelete: () => nothing,
    }),
    registerTextDocumentContentProvider: (_scheme: string, given: Provider) => {
      provider = given;
      return nothing;
    },
    fs: {
      readFile: async (uri: Uri) => {
        const held = versions.get(uri.toString());
        assert.ok(held !== undefined, `no ${uri}`);
        return Buffer.from(held);
      },
    },
  },
};

const moduleLoader = Module as unknown as {
  _load(request: string, parent: NodeModule | null, isMain: boolean): unknown;
};
const originalLoad = moduleLoader._load;
moduleLoader._load = (request, parent, isMain) =>
  request === "vscode" ? stand : originalLoad.call(moduleLoader, request, parent, isMain);
const storeDiff = require("../src/storeDiff") as typeof import("../src/storeDiff");
const { resolveConfigPath } = require("../src/utils") as typeof import("../src/utils");
moduleLoader._load = originalLoad;
const textUri = (uri: Uri) => storeDiff.storeTextUri(uri as unknown as vscode.Uri) as unknown as Uri;

const folder = fs.mkdtempSync(path.join(os.tmpdir(), "renium-store-diff-"));
test.after(() => fs.rmSync(folder, { recursive: true, force: true }));
// `renium vc-textconv FILE`, of which node takes the first word as its script.
fs.writeFileSync(
  path.join(folder, "vc-textconv"),
  "process.stdout.write('text of ' + require('fs').readFileSync(process.argv[2], 'utf8'));",
);
storeDiff.registerStoreDiff(() => ({ cliPath: process.execPath, cwd: folder }));

const store = path.join(folder, "Workspace.renium").replace(/\\/g, "/");
const before = new Uri("git", store, "ref=HEAD");
const now = new Uri("file", store);

test("The text of a store comes from the file, a revision or nowhere", async () => {
  fs.writeFileSync(store, "new bytes");
  versions.set(before.toString(), "old bytes");
  const text = (uri: Uri) => provider.provideTextDocumentContent(textUri(uri));
  assert.equal(await text(now), "text of new bytes");
  assert.equal(await text(before), "text of old bytes");
  versions.set(before.toString(), "# Renium store\nas Git has it");
  assert.equal(await text(before), "# Renium store\nas Git has it");
  assert.equal(await text(new Uri("git", store, "ref=none")), "");
  assert.equal(await text(new Uri("file", `${store}.renium`)), "");
});

test("No editor takes the text of a store for the store", () => {
  for (const file of [now, new Uri("file", "/game/Lamp.rbxm")]) {
    assert.ok(storeDiff.isBinaryProjectFile(file as unknown as vscode.Uri));
    assert.ok(!storeDiff.isBinaryProjectFile(textUri(file) as unknown as vscode.Uri));
  }
});

test("A comparison of two stores gives way to one of their texts", async () => {
  const open = async (original: Uri, modified: Uri) => {
    const input = new TabInputTextDiff(original, modified);
    const tab = { input, group, label: "Workspace (HEAD)", isPreview: false };
    group.tabs = [tab];
    shown.length = 0;
    closed.length = 0;
    opened({ opened: [tab] });
    await new Promise((done) => setTimeout(done, 50));
    return tab;
  };
  versions.set(before.toString(), "old bytes");
  versions.set(now.toString(), "new bytes");
  const tab = await open(before, now);
  const options = { preview: false, viewColumn: 2 };
  assert.deepEqual(shown, [["vscode.diff", textUri(before), textUri(now), tab.label, options]]);
  assert.deepEqual(closed, [tab]);

  await open(textUri(before), textUri(now));
  assert.deepEqual(shown, [], "the texts stay");
  await open(new Uri("git", "/game/Main.luau"), new Uri("file", "/game/Main.luau"));
  assert.deepEqual(shown, [], "a script stays");
  versions.set(before.toString(), "# Renium store\na");
  versions.set(now.toString(), "# Renium store\nb");
  await open(before, now);
  assert.deepEqual(shown, [], "versions that are text stay");
});

test("a configured path may begin at the home folder or name it in the middle", () => {
  const root = path.join(os.tmpdir(), "game");
  const home = os.homedir();
  const expected = {
    "~": home,
    "~/bin/rbx": path.join(home, "bin", "rbx"),
    "${userHome}/rbx": path.join(home, "rbx"),
    "${workspaceFolder}/bin/rbx": path.join(root, "bin", "rbx"),
    "bin/rbx": path.join(root, "bin", "rbx"),
    "~old/rbx": path.join(root, "~old", "rbx"),
  };
  for (const [raw, resolved] of Object.entries(expected)) {
    assert.equal(resolveConfigPath(raw, root), resolved, raw);
  }
});
