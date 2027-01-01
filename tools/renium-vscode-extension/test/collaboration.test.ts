import assert from "node:assert/strict";
import * as fs from "node:fs";
import Module from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import { test } from "node:test";
import type * as vscode from "vscode";

import { AUTOMATION_OP } from "../src/automationProtocol.generated";
import type { CollabStatus } from "../src/collaboration";

class Position {
  public constructor(public readonly line: number, public readonly character: number) {}
}
class Range {
  public constructor(public readonly start: Position, public readonly end: Position) {}
}
class Labeled {
  public constructor(public readonly label: string) {}
}

const nothing = { dispose: () => undefined };
const answers = { mode: "tunnel", input: undefined as string | undefined, warning: undefined as string | undefined };
const said: string[] = [];
const bar = { text: "", visible: false, show: () => { bar.visible = true; }, hide: () => { bar.visible = false; }, dispose: () => undefined };
const editors: unknown[] = [];
let clipboard = "";
let selected: (event: { textEditor: unknown }) => void = () => undefined;
const message = async (text: string): Promise<string | undefined> => {
  said.push(text);
  return answers.warning;
};
const stand = {
  Position,
  Range,
  TreeItem: Labeled,
  ThemeIcon: class {},
  ThemeColor: class {},
  MarkdownString: class {},
  EventEmitter: class {
    public readonly event = () => nothing;
    public fire(): void {}
    public dispose(): void {}
  },
  StatusBarAlignment: { Right: 2 },
  OverviewRulerLane: { Right: 4 },
  ProgressLocation: { Notification: 15 },
  QuickPickItemKind: { Separator: -1 },
  Uri: { file: (fsPath: string) => ({ scheme: "file", fsPath }) },
  commands: { executeCommand: async () => undefined },
  env: { clipboard: { readText: async () => clipboard, writeText: async (text: string) => { clipboard = text; } } },
  window: {
    visibleTextEditors: editors,
    createStatusBarItem: () => bar,
    createTextEditorDecorationType: (look: { after: { contentText: string } }) => ({ name: look.after.contentText.trim(), dispose: () => undefined }),
    onDidChangeTextEditorSelection: (listener: typeof selected) => {
      selected = listener;
      return nothing;
    },
    onDidChangeActiveTextEditor: () => nothing,
    onDidChangeVisibleTextEditors: () => nothing,
    showInformationMessage: message,
    showWarningMessage: message,
    showInputBox: async () => answers.input,
    showQuickPick: async (items: { mode?: string }[]) => items.find((item) => item.mode === answers.mode),
    withProgress: async (_options: unknown, work: () => Promise<void>) => work(),
  },
  workspace: {
    getConfiguration: () => ({ get: (_name: string, otherwise: unknown) => otherwise }),
    fs: { readDirectory: async () => [["src", 2]] },
  },
};

const moduleLoader = Module as unknown as {
  _load(request: string, parent: NodeModule | null, isMain: boolean): unknown;
};
const originalLoad = moduleLoader._load;
moduleLoader._load = (request, parent, isMain) =>
  request === "vscode" ? stand : originalLoad.call(moduleLoader, request, parent, isMain);
const { CollaborationController } = require("../src/collaboration") as typeof import("../src/collaboration");
moduleLoader._load = originalLoad;

const root = fs.mkdtempSync(path.join(os.tmpdir(), "renium-collaboration-"));
fs.mkdirSync(path.join(root, ".renium"));
test.after(() => fs.rmSync(root, { recursive: true, force: true }));

function controller(room: { status: CollabStatus }) {
  const asked: [number, Record<string, unknown>][] = [];
  const made = new CollaborationController({
    output: { appendLine: (line: string) => said.push(line) } as unknown as vscode.OutputChannel,
    projectRoot: () => root,
    cliPath: () => "rbx",
    liveSyncRunning: () => true,
    startLiveSync: async () => undefined,
    runOperation: async (op, parameters) => {
      asked.push([op, parameters]);
      if (op === AUTOMATION_OP.collabStop) {
        room.status = { running: false };
      }
      return { code: 0, result: room.status } as never;
    },
  });
  return { made, asked };
}

const session: CollabStatus = {
  running: true,
  role: "host",
  invite: "wss://one.example/?token=a",
  connected: true,
  ready: true,
  files: 12,
  conflicts: ["src/Both.luau"],
  participants: [
    { clientId: 1, user: "Host", color: "#111111", self: true },
    {
      clientId: 2,
      user: "Guest",
      color: "#222222",
      self: false,
      file: "src/Main.luau",
      selection: { startLine: 1, startCharacter: 2, endLine: 3, endCharacter: 4 },
    },
  ],
};

test("A shared project is started, shown, and left", async () => {
  const room = { status: session };
  const marked = new Map<string, Range[]>();
  const editor = {
    document: { uri: { scheme: "file", fsPath: path.join(root, "src", "Main.luau") }, validateRange: (range: Range) => range },
    selection: new Range(new Position(5, 0), new Position(5, 7)),
    setDecorations: (type: { name: string }, ranges: Range[]) => marked.set(type.name, ranges),
  };
  editors.push(editor);
  const { made, asked } = controller(room);
  try {
    assert.deepEqual(made.getChildren(), []);
    await made.start();
    assert.deepEqual(asked[0], [AUTOMATION_OP.collabStart, { root, name: undefined, tunnel: true }]);
    assert.equal(clipboard, session.invite);
    assert.ok(bar.visible);
    assert.equal(bar.text, "$(broadcast) 1");
    const labels = () => made.getChildren().map((node) => made.getTreeItem(node).label);
    assert.deepEqual(labels(), ["Hosting, 1 other, synced", "Copy invite link", "Host (you)", "Guest", "src/Both.luau"]);
    assert.deepEqual(marked.get("Guest"), [new Range(new Position(1, 2), new Position(3, 4))]);

    selected({ textEditor: editor });
    selected({ textEditor: editor });
    await new Promise((done) => setTimeout(done, 300));
    const told = asked.filter(([op]) => op === AUTOMATION_OP.collabAwareness);
    const selection = { startLine: 5, startCharacter: 0, endLine: 5, endCharacter: 7 };
    assert.deepEqual(told, [[AUTOMATION_OP.collabAwareness, { root, state: { file: "src/Main.luau", selection } }]]);

    room.status = { ...session, invite: "wss://two.example/?token=b", participants: [] };
    await made.poll();
    assert.equal(clipboard, "wss://two.example/?token=b");
    assert.deepEqual(marked.get("Guest"), []);
    clipboard = "";
    await made.copyInvite();
    assert.equal(clipboard, "wss://two.example/?token=b");

    await made.stop();
    assert.equal(asked.at(-1)?.[0], AUTOMATION_OP.collabStop);
    assert.ok(!bar.visible);
    assert.deepEqual(made.getChildren(), []);
  } finally {
    made.dispose();
  }
});

test("Joining asks before files are replaced and tells when the host ended", async () => {
  const invite = "wss://one.example/?token=a";
  const room: { status: CollabStatus } = { status: { ...session, role: "guest" } };
  const { made, asked } = controller(room);
  try {
    answers.input = ` ${invite} `;
    await made.join();
    assert.deepEqual(asked, []);
    answers.warning = "Join";
    await made.join();
    assert.deepEqual(asked[0], [AUTOMATION_OP.collabJoin, { root, invite, name: undefined }]);
    assert.ok(made.isActive());
    said.length = 0;
    room.status = { ...room.status, connected: false, ended: true };
    await made.poll();
    await made.poll();
    assert.equal(said.filter((text) => text.startsWith("The host ended the collaboration.")).length, 1);
    assert.equal(made.getTreeItem(made.getChildren()[0]).label, "The host ended the session");
  } finally {
    made.dispose();
  }
});
