import * as vscode from "vscode";
import * as fs from "fs";
import * as os from "os";
import * as path from "path";
import { isReniumProjectRoot } from "./agentInstructions";

export const SETTINGS_FILE_NAME = "__roblox_sync_settings.renium";

const PLACE_FILE_FORMATS = ["rbxl", "rbxlx"] as const;
const MODEL_FILE_FORMATS = ["rbxm", "rbxmx"] as const;

export type RobloxPlaceFormat = typeof PLACE_FILE_FORMATS[number];
export type RobloxModelFormat = typeof MODEL_FILE_FORMATS[number];

/** Failures that a message has already told the user about. */
export const shownFailures = new WeakSet<object>();

/** Registers a command of the menus, whose failure is shown unless a message already did. */
export function registerCommand(id: string, run: (...args: any[]) => unknown): vscode.Disposable {
  return vscode.commands.registerCommand(id, async (...args: unknown[]) => {
    try {
      return await run(...args);
    } catch (error) {
      if (!shownFailures.has(error as object)) {
        void vscode.window.showErrorMessage(error instanceof Error ? error.message : String(error));
      }
    }
  });
}

export function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

export async function collectFilesRecursively(root: string): Promise<string[]> {
  const files: string[] = [];
  const stack = [root];
  while (stack.length > 0) {
    const directory = stack.pop();
    if (!directory) {
      continue;
    }
    let entries: fs.Dirent[];
    try {
      entries = await fs.promises.readdir(directory, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const entry of entries) {
      const filePath = path.join(directory, entry.name);
      if (entry.isDirectory()) {
        stack.push(filePath);
      } else if (entry.isFile()) {
        files.push(filePath);
      }
    }
  }
  return files;
}

export function safeObject(value: unknown): Record<string, unknown> {
  return recordValue(value) ?? {};
}

export function recordValue(value: unknown): Record<string, unknown> | undefined {
  return value && typeof value === "object" && !Array.isArray(value)
    ? value as Record<string, unknown>
    : undefined;
}

export function safeArray(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

export function prefixProcessOutput(prefix: string, data: Buffer | string): string {
  const lines = data.toString().replace(/\r\n/g, "\n").split("\n");
  if (lines.length === 1) {
    return `[${prefix}] ${lines[0]}`;
  }
  return lines
    .filter((line, index) => line.length > 0 || index < lines.length - 1)
    .map((line) => `[${prefix}] ${line}`)
    .join("\n") + "\n";
}

export function isScriptClass(className: unknown): boolean {
  return className === "Script" || className === "LocalScript" || className === "ModuleScript";
}

export function robloxScriptFileName(name: unknown, className: string | undefined): string {
  const safeName = String(name ?? "Script").replace(/[<>:"/\\|?*\x00-\x1f]/g, "_");
  if (/\.(lua|luau)$/i.test(safeName)) {
    return safeName;
  }
  if (className === "Script") {
    return `${safeName}.server.luau`;
  }
  if (className === "LocalScript") {
    return `${safeName}.client.luau`;
  }
  return `${safeName}.luau`;
}

/** A folder `rbx` works in: it holds a Renium project, or a Rojo one. */
export function isProjectFolder(folder: string): boolean {
  return isReniumProjectRoot(folder)
    || ["default.project.json", "default.project.jsonc"].some((name) => fs.existsSync(path.join(folder, name)));
}

/** Whether the project of a folder goes by a Rojo project file, which a team may use with Rojo's own tools. */
export function goesByRojoProject(folder: string): boolean {
  for (const name of ["renium.project.jsonc", "renium.project.json"]) {
    const file = path.join(folder, name);
    if (fs.existsSync(file)) {
      const text = fs.readFileSync(file, "utf8").replace(/^\s*\/\/.*$/gm, "");
      return /"rojoProject"\s*:/.test(text);
    }
  }
  return isProjectFolder(folder);
}

let projectFolder: string | undefined;

/** The folder Renium works on: of several, the last one chosen, else the first that holds a project. */
export function pickWorkspaceRoot(): string | undefined {
  const folders = (vscode.workspace.workspaceFolders ?? []).map((folder) => folder.uri.fsPath);
  projectFolder = folders.find((folder) => folder === projectFolder) ?? folders.find(isProjectFolder) ?? folders[0];
  return projectFolder;
}

export function chooseProjectFolder(folder: string | undefined): void {
  projectFolder = folder;
}

export function editorProjectFolder(editor: vscode.TextEditor | undefined): string | undefined {
  const folder = editor && vscode.workspace.getWorkspaceFolder(editor.document.uri)?.uri.fsPath;
  return folder && isProjectFolder(folder) ? folder : undefined;
}

export function isReniumSettingsFileName(fileName: string): boolean {
  return fileName.toLowerCase().endsWith(".renium");
}

export function safeFileComponent(value: unknown): string {
  const cleaned = String(value ?? "item")
    .trim()
    .replace(/[^A-Za-z0-9._-]+/g, "_")
    .replace(/^_+|_+$/g, "")
    .slice(0, 80);
  return cleaned || "item";
}

function ensureRobloxFileExtension(filePath: string, format: string, formats: readonly string[]): string {
  const expected = `.${format}`;
  const current = path.extname(filePath).toLowerCase();
  if (current === expected) {
    return filePath;
  }
  if (formats.some((candidate) => current === `.${candidate}`)) {
    return `${filePath.slice(0, -current.length)}${expected}`;
  }
  return `${filePath}${expected}`;
}

function robloxFileFormatFromPath<T extends string>(filePath: string, formats: readonly T[]): T | undefined {
  const extension = path.extname(filePath).toLowerCase();
  return formats.find((format) => extension === `.${format}`);
}

export function ensurePlaceFileExtension(filePath: string, format: RobloxPlaceFormat): string {
  return ensureRobloxFileExtension(filePath, format, PLACE_FILE_FORMATS);
}

export function robloxPlaceFormatFromPath(filePath: string): RobloxPlaceFormat | undefined {
  return robloxFileFormatFromPath(filePath, PLACE_FILE_FORMATS);
}

export function ensureModelFileExtension(filePath: string, format: RobloxModelFormat): string {
  return ensureRobloxFileExtension(filePath, format, MODEL_FILE_FORMATS);
}

export function robloxModelFormatFromPath(filePath: string): RobloxModelFormat | undefined {
  return robloxFileFormatFromPath(filePath, MODEL_FILE_FORMATS);
}

export function resolveConfigPath(raw: string, root: string): string {
  const replaced = raw
    .replaceAll("${workspaceFolder}", root)
    .replaceAll("${userHome}", os.homedir())
    .replace(/^~(?=[\\/]|$)/, () => os.homedir());
  return path.isAbsolute(replaced) ? path.normalize(replaced) : path.normalize(path.join(root, replaced));
}

export function filesystemPathKey(filePath: string): string {
  const resolved = path.resolve(filePath);
  return process.platform === "win32" ? resolved.toLowerCase() : resolved;
}

export function isPathInside(filePath: string, rootPath: string): boolean {
  const relative = path.relative(filesystemPathKey(rootPath), filesystemPathKey(filePath));
  return relative === "" || (!!relative && !relative.startsWith("..") && !path.isAbsolute(relative));
}

export function compactCommandOutput(output: string, maxLines: number, maxChars: number): string {
  const text = output
    .replace(/\r\n/g, "\n")
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean)
    .slice(-maxLines)
    .join(" | ");
  return text.length <= maxChars ? text : `...${text.slice(-maxChars)}`;
}

export function ensureFileExists(filePath: string): void {
  if (!fs.existsSync(filePath)) {
    throw new Error(`Required file not found: ${filePath}`);
  }
}

export function isLuaSourcePath(filePath: string): boolean {
  return /\.(lua|luau)$/i.test(filePath);
}

export function normalizeServices(requested: readonly string[], fallback: readonly string[]): string[] {
  const services = new Set(requested.map((service) => service.trim()).filter(Boolean));
  if (services.size === 0) {
    fallback.forEach((service) => services.add(service));
  }
  return [...services];
}

export function samePathSegments(left: readonly string[], right: readonly string[]): boolean {
  return left.length === right.length && left.every((segment, index) => segment === right[index]);
}

export function tabInputUris(input: unknown, scheme?: string): vscode.Uri[] {
  const candidate = (input ?? {}) as { uri?: unknown; original?: unknown; modified?: unknown };
  return [candidate.uri, candidate.original, candidate.modified].filter(
    (value): value is vscode.Uri => value instanceof vscode.Uri && (!scheme || value.scheme === scheme),
  );
}

export function fileTabs(shown: (filePath: string) => boolean): vscode.Tab[] {
  return vscode.window.tabGroups.all.flatMap((group) => group.tabs)
    .filter((tab) => tabInputUris(tab.input, "file").some((uri) => shown(uri.fsPath)));
}

/** Tabs of scripts whose files moved show the new file, with what was not saved. */
export async function followMovedFiles(files: readonly (readonly [from: string, to: string])[]): Promise<void> {
  const target = new Map(files.map(([from, to]) => [filesystemPathKey(from), to]));
  const moved = fileTabs((file) => (target.get(filesystemPathKey(file)) ?? file) !== file)
    .filter((tab) => tab.input instanceof vscode.TabInputText)
    .sort((a, b) => Number(a.isActive) - Number(b.isActive));
  const front = vscode.window.activeTextEditor;
  for (const tab of moved) {
    const uri = (tab.input as vscode.TabInputText).uri;
    const viewColumn = tab.group.viewColumn;
    const old = vscode.workspace.textDocuments.find((document) => document.uri.toString() === uri.toString());
    const selection = vscode.window.visibleTextEditors.find((editor) => editor.document === old)?.selection;
    const unsaved = old?.isDirty ? old.getText() : undefined;
    if (unsaved !== undefined) {
      await vscode.window.showTextDocument(uri, { viewColumn });
      await vscode.commands.executeCommand("workbench.action.revertAndCloseActiveEditor");
    }
    const document = await vscode.workspace.openTextDocument(vscode.Uri.file(target.get(filesystemPathKey(uri.fsPath))!));
    if (unsaved !== undefined) {
      const edit = new vscode.WorkspaceEdit();
      edit.replace(document.uri, document.validateRange(new vscode.Range(0, 0, document.lineCount, 0)), unsaved);
      await vscode.workspace.applyEdit(edit);
    }
    await vscode.window.showTextDocument(document, { viewColumn, preserveFocus: true, preview: false, selection });
    if (unsaved === undefined) {
      await vscode.window.tabGroups.close(tab, true);
    }
  }
  if (moved.length > 0 && front && !target.has(filesystemPathKey(front.document.uri.fsPath))) {
    await vscode.window.showTextDocument(front.document, { viewColumn: front.viewColumn, preserveFocus: true });
  }
}
