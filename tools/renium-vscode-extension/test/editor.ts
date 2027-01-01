/** The extension, started in an editor that only remembers what it is told and asked. */
import * as fs from "node:fs";
import Module from "node:module";
import * as os from "node:os";
import * as path from "node:path";

export const home = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "renium-start-")));
export const project = path.join(home, "project");
fs.mkdirSync(project);
Object.assign(process.env, { HOME: home, USERPROFILE: home, APPDATA: home, LOCALAPPDATA: home, XDG_CONFIG_HOME: home, PATH: home });

export const registered = new Map<string, string[]>();
export const shown: string[] = [];
export const settings: Record<string, unknown> = {};
export const commands = new Map<string, (...args: unknown[]) => unknown>();
/** What was asked, started and told since the last look. */
export const seen: string[] = [];
/** What the next questions are answered with: a label, a text, or nothing for none. */
export const answers: unknown[] = [];
const disposable = () => ({ dispose() {} });
type Item = string | { label?: string; title?: string; kind?: number };
async function question(how: string, first: unknown, more: unknown[]): Promise<unknown> {
  const labels = (items: unknown[]) => items.map(item => typeof item === "string" ? item : (item as { label?: string })?.label).filter(Boolean);
  if (how === "showQuickPick") {
    const items = await first as Item[];
    const title = (more[0] as { title?: string; placeHolder?: string } | undefined);
    const answer = answers.shift();
    const chosen = items.find(item => labels([item])[0] === answer);
    seen.push(`choose ${title?.title ?? title?.placeHolder ?? ""}: ${chosen ? answer : labels(items).join(", ")}`);
    return chosen;
  }
  if (how === "showTextDocument") { seen.push(`show ${(first as { fsPath?: string }).fsPath ?? "a text"}`); return {}; }
  const text = typeof first === "string" ? first : (first as { title?: string; prompt?: string })?.title ?? (first as { prompt?: string })?.prompt ?? "";
  if (/Message$/.test(how)) { shown.push(text); }
  const choices = /Message$/.test(how) ? labels(more) : [];
  seen.push(`${/Message$/.test(how) ? "say" : "ask"} ${text}${choices.length ? ` [${choices.join(", ")}]` : ""}`);
  if (/Message$/.test(how) && !choices.length) { return undefined; }
  const answer = answers.shift();
  return how === "showOpenDialog" && answer ? [answer] : answer;
}
/** Takes every call, and remembers under which name something was registered. */
const part = (known: Record<string, unknown> = {}): unknown => new Proxy(known, {
  get: (target, name) => {
    if (name in target || typeof name === "symbol") { return target[name as string]; }
    if (/^(register|create)/.test(name)) {
      return (id: unknown) => {
        registered.set(name, [...registered.get(name) ?? [], String(id)]);
        return new Proxy(disposable(), { get: (one, key) => key in one ? one[key as "dispose"] : key === "selection" ? [] : () => disposable() });
      };
    }
    if (/^onDid/.test(name)) { return disposable; }
    if (/^show/.test(name)) { return (first: unknown, ...more: unknown[]) => question(name, first, more); }
    return undefined;
  },
});
class Plain { constructor(...given: unknown[]) { Object.assign(this, { given }); } }
export class Uri { scheme = "file"; path: string; constructor(public fsPath: string) { this.path = fsPath; } static file(at: string) { return new Uri(at); } static joinPath(base: Uri, ...parts: string[]) { return new Uri(path.join(base.fsPath, ...parts)); } }
const vscode = {
  workspace: part({
    isTrusted: true, workspaceFolders: [{ uri: Uri.file(project) }], textDocuments: [],
    getConfiguration: () => ({ get: (key: string, otherwise: unknown) => settings[key] ?? otherwise, inspect: (key: string) => ({ workspaceValue: settings[key] }), update: async (key: string, value: unknown) => { seen.push(`set ${key}=${JSON.stringify(value)}`); } }),
    getWorkspaceFolder: () => undefined,
  }),
  window: part({ withProgress: async (_shown: unknown, work: (progress: unknown, token: unknown) => unknown) => work({ report() {} }, { onCancellationRequested: disposable }), visibleTextEditors: [], tabGroups: { all: [], onDidChangeTabs: disposable } }),
  commands: {
    registerCommand: (id: string, run: (...args: unknown[]) => unknown) => { registered.set("commands", [...registered.get("commands") ?? [], id]); commands.set(id, run); return disposable(); },
    executeCommand: async (...args: unknown[]) => { if (args[0] !== "setContext") { seen.push(`run ${args.map(one => typeof one === "string" ? one : JSON.stringify(one)).join(" ")}`); } },
  },
  env: part({ clipboard: { readText: async () => "", writeText: async (text: string) => { seen.push(`copy ${text}`); } }, appRoot: home, appName: "Editor" }), languages: part(), extensions: part({ getExtension: () => undefined }),
  EventEmitter: class { event = disposable; fire() {} dispose() {} },
  Disposable: class { constructor(private readonly end: () => void) {} dispose() { this.end(); } static from = disposable; },
  Uri, ThemeIcon: Plain, ThemeColor: Plain, TreeItem: Plain, MarkdownString: Plain, RelativePattern: Plain, Range: Plain, Position: Plain, TabInputTextDiff: Plain, CancellationError: class extends Error {},
  StatusBarAlignment: { Left: 1, Right: 2 }, TreeItemCollapsibleState: {}, ProgressLocation: {}, ViewColumn: {}, ConfigurationTarget: {}, QuickPickItemKind: {}, FileType: {}, OverviewRulerLane: {}, TextEditorRevealType: {},
};
const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
const original = loader._load;
loader._load = (request, parent, isMain) => request === "vscode" ? vscode : original.call(loader, request, parent, isMain);
const { activate, deactivate, RobloxSyncController } = require("../src/extension");
const { AutomationClient } = require("../src/automationClient");
export { AutomationClient, RobloxSyncController };

const root = path.resolve(__dirname, "../..");
export const announced = JSON.parse(fs.readFileSync(path.join(root, "package.json"), "utf8")).contributes;
const subscriptions: { dispose(): unknown }[] = [];
export function start(): void {
  const state = { get: (_key: string, otherwise: unknown) => otherwise, update: async () => undefined, keys: () => [] };
  activate({
    extensionPath: root, extensionUri: Uri.file(root), extension: { packageJSON: { version: "0.0.1" } }, subscriptions,
    environmentVariableCollection: { prepend() {}, delete() {} }, workspaceState: state, globalState: state,
    globalStorageUri: Uri.file(home), storageUri: Uri.file(home), logUri: Uri.file(home), asAbsolutePath: (at: string) => path.join(root, at),
  });
}
export async function end(): Promise<void> {
  await deactivate();
  for (const one of subscriptions) { one.dispose(); }
  fs.rmSync(home, { recursive: true, force: true, maxRetries: 5 });
}
