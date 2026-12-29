import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import { URLSearchParams } from "url";
import * as vscode from "vscode";
import { spawnTrackedProcess } from "./processSupervisor";

export const STORE_TEXT_SCHEME = "renium-store";

type ReniumCliResolver = () => { cliPath: string; cwd: string } | undefined;

/** How the text of a store starts, as the repository holds it and as an older `rbx vci` gave it. */
const TEXT_STORES = ["# Renium store", "# renium store"];

function isText(bytes: Uint8Array): boolean {
  const start = Buffer.from(bytes.subarray(0, 32)).toString("latin1");
  return bytes.length === 0 || TEXT_STORES.some((text) => start.startsWith(text));
}

/** A store or model file, whichever version of it a URI names. */
export function isBinaryProjectFile(uri: vscode.Uri): boolean {
  return /\.(renium|rbxm)$/i.test(uri.path);
}

/**
 * The document that shows the file of `source` as lines of text. Its name does
 * not end as a store's does: VS Code would open the store viewer on it.
 */
export function storeTextUri(source: vscode.Uri): vscode.Uri {
  return vscode.Uri.from({
    scheme: STORE_TEXT_SCHEME,
    path: `${source.path}.txt`,
    query: new URLSearchParams({ of: source.toString() }).toString(),
  });
}

function sourceOf(uri: vscode.Uri): vscode.Uri {
  return vscode.Uri.parse(new URLSearchParams(uri.query).get("of") ?? "", true);
}

function textOfFile(cliPath: string, cwd: string, filePath: string): Promise<string> {
  return new Promise((resolve, reject) => {
    const { child } = spawnTrackedProcess(cliPath, ["vc-textconv", filePath], cwd);
    const out: Buffer[] = [];
    const failure: Buffer[] = [];
    child.stdout.on("data", (data: Buffer) => out.push(data));
    child.stderr.on("data", (data: Buffer) => failure.push(data));
    child.once("error", reject);
    child.once("close", (code) => {
      if (code === 0) {
        resolve(Buffer.concat(out).toString("utf8"));
      } else {
        reject(new Error(Buffer.concat(failure).toString("utf8").trim() || `renium exited with code ${code}`));
      }
    });
  });
}

/** Gives the text of stores and models, from the working tree or from a revision. */
class StoreTextProvider implements vscode.TextDocumentContentProvider {
  private readonly changed = new vscode.EventEmitter<vscode.Uri>();
  public readonly onDidChange = this.changed.event;

  constructor(private readonly resolveCli: ReniumCliResolver) {}

  public refresh(file: vscode.Uri): void {
    const wanted = storeTextUri(file).toString();
    for (const document of vscode.workspace.textDocuments) {
      if (document.uri.toString() === wanted) {
        this.changed.fire(document.uri);
      }
    }
  }

  public async provideTextDocumentContent(uri: vscode.Uri): Promise<string> {
    const source = sourceOf(uri);
    const cli = this.resolveCli();
    if (!cli) {
      throw new Error("Renium was not found. Set renium.cliPath to it.");
    }
    if (source.scheme === "file") {
      return fs.existsSync(source.fsPath) ? textOfFile(cli.cliPath, cli.cwd, source.fsPath) : "";
    }
    let bytes: Uint8Array;
    try {
      bytes = await vscode.workspace.fs.readFile(source);
    } catch {
      // The revision does not have the file.
      return "";
    }
    if (isText(bytes)) {
      return Buffer.from(bytes).toString("utf8");
    }
    const folder = await fs.promises.mkdtemp(path.join(os.tmpdir(), "renium-diff-"));
    try {
      const file = path.join(folder, path.basename(source.path));
      await fs.promises.writeFile(file, bytes);
      return await textOfFile(cli.cliPath, cli.cwd, file);
    } finally {
      await fs.promises.rm(folder, { recursive: true, force: true });
    }
  }
}

/** Whether VS Code can show a side of a comparison itself. */
async function showsAsText(uri: vscode.Uri): Promise<boolean> {
  try {
    return isText(await vscode.workspace.fs.readFile(uri));
  } catch {
    return true;
  }
}

/**
 * VS Code compares two versions of a store, from Source Control, the timeline
 * or the history of a file, as the binary files they are. Their text takes the
 * place of such a comparison. One whose sides are text already, as those of a
 * pull request are, stays as it is, with the comments that belong to it.
 */
async function showAsText(tab: vscode.Tab): Promise<void> {
  const input = tab.input;
  if (
    !(input instanceof vscode.TabInputTextDiff)
    || ![input.original, input.modified].some(isBinaryProjectFile)
    || [input.original, input.modified].some((uri) => uri.scheme === STORE_TEXT_SCHEME)
  ) {
    return;
  }
  const { group, label, isPreview } = tab;
  const text = await Promise.all([input.original, input.modified].map(showsAsText));
  if (text.every(Boolean)) {
    return;
  }
  await vscode.commands.executeCommand(
    "vscode.diff",
    storeTextUri(input.original),
    storeTextUri(input.modified),
    label,
    { preview: isPreview, viewColumn: group.viewColumn },
  );
  // The new tab took the place of the old one where that was a preview.
  const old = vscode.window.tabGroups.all
    .flatMap((candidate) => candidate.tabs)
    .filter((candidate) => candidate.group.viewColumn === group.viewColumn)
    .find((candidate) => candidate.input instanceof vscode.TabInputTextDiff
      && candidate.input.original.toString() === input.original.toString()
      && candidate.input.modified.toString() === input.modified.toString());
  if (old) {
    await vscode.window.tabGroups.close(old, true);
  }
}

export function registerStoreDiff(resolveCli: ReniumCliResolver): vscode.Disposable {
  const provider = new StoreTextProvider(resolveCli);
  const watcher = vscode.workspace.createFileSystemWatcher("**/*.{renium,rbxm}");
  return vscode.Disposable.from(
    vscode.workspace.registerTextDocumentContentProvider(STORE_TEXT_SCHEME, provider),
    vscode.window.tabGroups.onDidChangeTabs((event) => {
      for (const tab of event.opened) {
        void showAsText(tab);
      }
    }),
    watcher,
    watcher.onDidChange((uri) => provider.refresh(uri)),
    watcher.onDidCreate((uri) => provider.refresh(uri)),
    watcher.onDidDelete((uri) => provider.refresh(uri)),
  );
}
