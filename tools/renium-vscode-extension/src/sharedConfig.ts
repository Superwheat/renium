import * as crypto from "crypto";
import * as fs from "fs";
import * as os from "os";
import * as path from "path";

export type SharedConfig = Record<string, unknown>;

const cache = new Map<string, { fingerprint: string; value: SharedConfig }>();
const sourceRootCache = new Map<string, { fingerprint: string; value: string }>();
const scriptNamingCache = new Map<string, { fingerprint: string; value: ProjectScriptNaming }>();
const projectSourceGraphCache = new Map<string, ProjectSourceGraph>();
const STRING_CONFIG_KEYS = new Set([
  "projectRoot", "cliPath", "studioProgram", "studioHeadlessProgram",
  "bridgePorts", "place", "daemon", "gitSync.gitPath", "gitSync.remote", "gitSync.branch",
  "gitSync.commitMessageTemplate", "wallySync.wallyPath",
  "wallySync.packagesDir", "wallySync.targetService", "wallySync.targetName",
  "wallySync.serverPackagesDir", "wallySync.serverTargetService", "wallySync.serverTargetName",
  "wallySync.devPackagesDir", "wallySync.devTargetService", "wallySync.devTargetName",
  "wallySync.realms",
  "link.manifest", "link.folder", "link.cacheDir", "link.gitPath",
]);
const BOOLEAN_CONFIG_KEYS = new Set([
  "yes", "backtrace", "verifyEditorPushSources", "studioHeadless", "studioHeadlessTurns",
  "autoSyncOnSave", "editorLiveSyncEnabled",
  "studioLiveSyncEnabled", "liveSync.overridePackages",
  "gitSync.autoFetch", "gitSync.includeUntracked", "gitSync.confirmBeforePush",
  "gitSync.requireCleanWorktreeBeforePull", "wallySync.runInstall", "link.offline",
  "link.autoApplyOnManifestChange",
]);
const INTEGER_CONFIG_KEYS = new Set([
  "schemaVersion", "autoSyncDebounceMs",
  "liveSync.changesThreshold", "liveSync.diffLinesLimit",
]);
const NUMBER_CONFIG_KEYS = new Set([
  "bridgeWaitSeconds", "progressHeartbeatSeconds",
  "gitSync.timeoutSeconds",
]);
const STRING_ARRAY_CONFIG_KEYS = new Set(["services", "gitSync.stagePaths", "trustedProjects"]);
const ENUM_CONFIG_KEYS = new Map<string, readonly string[]>([
  ["studioAudioMode", ["off", "auto", "mute"]],
  ["studioFpsMode", ["default", "unlock"]],
  ["logLevel", ["off", "error", "warn", "info", "debug", "trace"]],
  ["color", ["auto", "always", "never"]],
  ["agentGuides", ["auto", "always", "never"]],
  ["outputMode", ["text", "json", "pretty"]],
  ["liveSync.initialSyncPriority", ["reconcile", "verify", "studio", "editor", "none"]],
  ["liveSync.initialConflictPreference", ["none", "studio", "editor"]],
  ["liveSync.displayPrompts", ["always", "initial", "never"]],
  ["liveSync.conflictResolution", ["prompt", "filesystem", "studio"]],
  ["gitSync.pullFromStudioBeforePush", ["ask", "always", "never"]],
  ["gitSync.applyPulledChangesToStudio", ["ask", "always", "never"]],
  ["wallySync.applyToStudio", ["ask", "always", "never"]],
  ["link.applyToStudio", ["ask", "always", "never"]],
  ["gitSync.stageMode", ["tracked", "configuredPaths"]],
  ["gitSync.outputBehavior", ["onStart", "onError", "silent"]],
]);
const USER_CONFIG_KEYS = ["studioAudioMode", "studioFpsMode", "studioProgram", "studioHeadlessProgram", "studioHeadlessTurns", "trustedProjects"];
/** Settings of earlier versions that a settings file can still hold. */
const RETIRED_CONFIG_KEYS = new Set(["playTeleportEnabled", "playTeleportNative", "runImport", "studioLiveSyncPollMs"]);
/** Programs that are started, which files of a project do not choose. */
const PROGRAM_CONFIG_KEYS = [["cliPath"], ["gitSync", "gitPath"], ["wallySync", "wallyPath"], ["link", "gitPath"]];
const CONFIG_GROUP_KEYS = new Set(["gitSync", "wallySync", "liveSync", "link"]);

function fileContentFingerprint(filePath: string): string {
  try {
    const content = fs.readFileSync(filePath);
    return `sha256:${content.length}:${crypto.createHash("sha256").update(content).digest("hex")}`;
  } catch {
    return "-";
  }
}

export type ProjectSourceGraph = {
  roots: string[];
  locations: string[];
  files: string[];
  directories: string[];
  manifests: string[];
  ignored: string[];
  owners: ProjectSourceOwner[];
};

function cloneProjectSourceGraph(graph: ProjectSourceGraph): ProjectSourceGraph {
  return {
    roots: [...graph.roots],
    locations: [...graph.locations],
    files: [...graph.files],
    directories: [...graph.directories],
    manifests: [...graph.manifests],
    ignored: [...graph.ignored],
    owners: graph.owners.map((owner) => ({
      ...owner,
      location: owner.location,
      target: [...owner.target],
    })),
  };
}

export type ProjectSourceOwner = {
  location: string;
  target: string[];
  storeFiles?: boolean;
};

type ProjectScriptNaming = {
  extension: "preserve" | "luau" | "lua";
  serverSuffix: string;
  clientSuffix: string;
  moduleSuffix: string;
  pluginSuffix: string;
  clientRunContextSuffix: string;
};

type ProjectScriptIdentity = {
  className: "Script" | "LocalScript" | "ModuleScript";
  leafName?: string;
  runContext?: "Client" | "Plugin" | "Legacy";
};

function jsonStringEnd(text: string, start: number): number {
  let escaped = false;
  for (let index = start + 1; index < text.length; index += 1) {
    const current = text[index];
    if (escaped) {
      escaped = false;
    } else if (current === "\\") {
      escaped = true;
    } else if (current === "\"") {
      return index;
    }
  }
  throw new Error("Unterminated JSONC string or block comment");
}

function lineCommentEnd(text: string, start: number): number {
  for (let index = start + 2; index < text.length; index += 1) {
    if (text[index] === "\n" || text[index] === "\r") {
      return index - 1;
    }
  }
  return text.length - 1;
}

function blockCommentEnd(text: string, start: number): number {
  const end = text.indexOf("*/", start + 2);
  if (end < 0) {
    throw new Error("Unterminated JSONC string or block comment");
  }
  return end + 1;
}

function blockCommentLineBreaks(text: string, start: number, end: number): string {
  let lineBreaks = "";
  for (let index = start + 2; index < end - 1; index += 1) {
    if (text[index] === "\n" || text[index] === "\r") {
      lineBreaks += text[index];
    }
  }
  return lineBreaks;
}

function stripJsoncComments(text: string): string {
  const parts: string[] = [];
  let segmentStart = 0;
  for (let index = 0; index < text.length; index += 1) {
    const current = text[index];
    const next = text[index + 1];
    if (current === "\"") {
      index = jsonStringEnd(text, index);
      continue;
    }
    if (current === "/" && next === "/") {
      parts.push(text.slice(segmentStart, index));
      index = lineCommentEnd(text, index);
      segmentStart = index + 1;
      continue;
    }
    if (current === "/" && next === "*") {
      const end = blockCommentEnd(text, index);
      parts.push(text.slice(segmentStart, index), blockCommentLineBreaks(text, index, end));
      index = end;
      segmentStart = end + 1;
      continue;
    }
  }
  parts.push(text.slice(segmentStart));
  return parts.join("");
}

function followedByClosingDelimiter(text: string, start: number): boolean {
  let index = start + 1;
  while (index < text.length && /\s/.test(text[index])) {
    index += 1;
  }
  return text[index] === "}" || text[index] === "]";
}

function stripTrailingCommas(text: string): string {
  const parts: string[] = [];
  let segmentStart = 0;
  for (let index = 0; index < text.length; index += 1) {
    const current = text[index];
    if (current === "\"") {
      index = jsonStringEnd(text, index);
      continue;
    }
    if (current === "," && followedByClosingDelimiter(text, index)) {
      parts.push(text.slice(segmentStart, index));
      segmentStart = index + 1;
      continue;
    }
  }
  parts.push(text.slice(segmentStart));
  return parts.join("");
}

function stripJsonc(text: string): string {
  return stripTrailingCommas(stripJsoncComments(text));
}

function readObject(filePath: string): SharedConfig {
  if (!fs.existsSync(filePath)) {
    return {};
  }
  // Windows PowerShell's `Set-Content -Encoding utf8` starts the file with a
  // byte order mark, which JSON.parse refuses.
  const text = fs.readFileSync(filePath, "utf8").replace(/^\uFEFF/, "");
  let parsed: unknown;
  try {
    parsed = JSON.parse(stripJsonc(text));
  } catch (error) {
    throw new Error(`${filePath}: ${(error as Error).message}`);
  }
  if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) {
    throw new Error(`${filePath} must contain a JSON object`);
  }
  return parsed as SharedConfig;
}

function isPortableRelativePath(value: string): boolean {
  if (!value || path.isAbsolute(value)) {
    return false;
  }
  const invalidNames = /^(con|prn|aux|nul|com[1-9]|lpt[1-9])(?:\.|$)/i;
  return value
    .split(/[\\/]/)
    .every((segment) =>
      segment.length > 0 &&
      segment !== ".." &&
      !/[<>:"|?*]/.test(segment) &&
      segment === segment.replace(/[ .]+$/, "") &&
      !invalidNames.test(segment),
    );
}

/** The path of a Rojo node, which can be marked as one that may be missing. */
function nodePath(node: unknown): unknown {
  const value = node && typeof node === "object" ? (node as SharedConfig).$path : undefined;
  return value && typeof value === "object" ? (value as SharedConfig).optional : value;
}

/** A project file, over the Rojo project it goes by, and the files both are in. */
function readProject(filePath: string): { project: SharedConfig; files: string[] } {
  const project = readObject(filePath);
  if (typeof project.rojoProject !== "string" || !isPortableRelativePath(project.rojoProject)) {
    return { project, files: [filePath] };
  }
  const rojo = path.join(path.dirname(filePath), project.rojoProject);
  const shared = readObject(rojo);
  const sourceRoot = nodePath(shared.tree);
  return {
    project: { ...(sourceRoot === undefined ? {} : { sourceRoot }), ...shared, ...project },
    files: [filePath, rojo],
  };
}

export function loadProjectSourceRoot(projectRoot: string): string {
  const filePath = projectFilePath(projectRoot);
  const { project, files } = readProject(filePath);
  const fingerprint = files.map(fileContentFingerprint).join("\0");
  const cached = sourceRootCache.get(filePath);
  if (cached?.fingerprint === fingerprint) {
    return cached.value;
  }
  const value = project.sourceRoot;
  if (value === undefined) {
    sourceRootCache.set(filePath, { fingerprint, value: "src" });
    return "src";
  }
  if (typeof value !== "string" || !isPortableRelativePath(value)) {
    throw new Error(`${filePath} sourceRoot must be a portable relative path`);
  }
  sourceRootCache.set(filePath, { fingerprint, value });
  return value;
}

export function loadProjectSourceLocations(projectRoot: string): string[] {
  return [...loadProjectSourceGraph(projectRoot).locations];
}

export function loadProjectSourceGraph(projectRoot: string): ProjectSourceGraph {
  const key = path.resolve(projectRoot);
  const cached = projectSourceGraphCache.get(key);
  if (cached) {
    return cloneProjectSourceGraph(cached);
  }
  const roots = new Set<string>();
  const locations = new Set<string>();
  const files = new Set<string>();
  const directories = new Set<string>();
  const manifests = new Set<string>();
  const ignored = new Set<string>();
  const owners = new Map<string, ProjectSourceOwner>();
  const visiting = new Set<string>();
  const targetSegments = (value: unknown): string[] | undefined => {
    if (typeof value === "string") {
      const segments = value.split(".");
      return segments.every((segment) => segment.length > 0) ? segments : undefined;
    }
    if (!value || typeof value !== "object" || Array.isArray(value)) {
      return undefined;
    }
    const segments = (value as SharedConfig).segments;
    if (
      !Array.isArray(segments)
      || segments.length === 0
      || !segments.every((segment) => typeof segment === "string" && segment.length > 0)
    ) {
      return undefined;
    }
    return [...segments] as string[];
  };
  const addOwner = (location: string, target: string[], storeFiles = false): void => {
    const normalized = path.resolve(location);
    const ownerKey = `${normalized}\0${JSON.stringify(target)}`;
    owners.set(ownerKey, { location: normalized, target: [...target], ...(storeFiles ? { storeFiles: true } : {}) });
  };
  const watchRoot = (location: string): string | undefined => {
    let candidate = location;
    try {
      const stat = fs.statSync(location);
      if (stat.isFile()) {
        candidate = path.dirname(location);
      }
    } catch {
      if (path.extname(location) !== "") {
        candidate = path.dirname(location);
      }
    }
    while (!fs.existsSync(candidate)) {
      const parent = path.dirname(candidate);
      if (parent === candidate) {
        return undefined;
      }
      candidate = parent;
    }
    return candidate;
  };
  const visitProject = (root: string, filePath: string, targetPrefix: string[]): void => {
    const key = path.resolve(filePath);
    if (visiting.has(key)) {
      throw new Error(`Nested project cycle includes ${key}`);
    }
    visiting.add(key);
    const { project, files: projectFiles } = readProject(key);
    projectFiles.forEach((file) => manifests.add(file));
    const add = (
      value: unknown,
      target: string[],
      recurse: boolean,
      generated = false,
      storeFiles = false,
    ): void => {
      if (typeof value !== "string" || !isPortableRelativePath(value)) {
        return;
      }
      const resolved = path.resolve(root, value);
      if (generated) {
        ignored.add(resolved);
        return;
      }
      addOwner(resolved, target, storeFiles);
      locations.add(resolved);
      try {
        if (fs.statSync(resolved).isFile()) {
          files.add(resolved);
        } else {
          directories.add(resolved);
        }
      } catch {
        if (path.extname(resolved) !== "") {
          files.add(resolved);
        } else {
          directories.add(resolved);
        }
      }
      const watchBase = watchRoot(resolved);
      if (watchBase) {
        roots.add(watchBase);
      }
      const name = path.basename(resolved).toLowerCase();
      if (
        recurse &&
        fs.existsSync(resolved) &&
        fs.statSync(resolved).isFile() &&
        (name.endsWith(".project.json") || name.endsWith(".project.jsonc"))
      ) {
        visitProject(path.dirname(resolved), resolved, target);
      }
    };
    add(
      project.sourceRoot ?? nodePath(project.tree) ?? "src",
      targetPrefix,
      false,
    );
    add("instances", targetPrefix, false, false, true);
    const visitNode = (value: unknown, target: string[]): void => {
      if (!value || typeof value !== "object" || Array.isArray(value)) {
        return;
      }
      const node = value as SharedConfig;
      add(nodePath(node), target, true);
      for (const [name, child] of Object.entries(node)) {
        if (!name.startsWith("$")) {
          visitNode(child, [...target, name]);
        }
      }
    };
    if (project.tree && typeof project.tree === "object" && !Array.isArray(project.tree)) {
      for (const [name, node] of Object.entries(project.tree as SharedConfig)) {
        if (!name.startsWith("$")) {
          visitNode(node, [...targetPrefix, name]);
        }
      }
    }
    if (Array.isArray(project.mounts)) {
      for (const value of project.mounts) {
        if (value && typeof value === "object" && !Array.isArray(value)) {
          const mount = value as SharedConfig;
          const target = targetSegments(mount.target);
          if (target) {
            add(mount.source, [...targetPrefix, ...target], true);
          }
        }
      }
    }
    if (Array.isArray(project.adapters)) {
      for (const value of project.adapters) {
        if (!value || typeof value !== "object" || Array.isArray(value)) {
          continue;
        }
        const adapter = value as SharedConfig;
        const direction = typeof adapter.direction === "string"
          ? adapter.direction.toLowerCase().replace(/[^a-z]/g, "")
          : "toproject";
        if (direction === "fromproject") {
          continue;
        }
        const target = targetSegments(adapter.target);
        if (target) {
          add(adapter.source, [...targetPrefix, ...target], true);
        }
        add(adapter.output, targetPrefix, false, true);
      }
    }
    visiting.delete(key);
  };
  visitProject(projectRoot, projectFilePath(projectRoot), []);
  const value = {
    roots: Array.from(roots).sort(),
    locations: Array.from(locations).sort(),
    files: Array.from(files).sort(),
    directories: Array.from(directories).sort(),
    manifests: Array.from(manifests).sort(),
    ignored: Array.from(ignored).sort(),
    owners: Array.from(owners.values()).sort((left, right) =>
      left.location.localeCompare(right.location)
      || JSON.stringify(left.target).localeCompare(JSON.stringify(right.target))),
  };
  projectSourceGraphCache.set(key, value);
  return cloneProjectSourceGraph(value);
}

export function invalidateProjectSourceGraph(projectRoot?: string): void {
  if (projectRoot === undefined) {
    projectSourceGraphCache.clear();
    sourceRootCache.clear();
    scriptNamingCache.clear();
    cache.clear();
    return;
  }
  const root = path.resolve(projectRoot);
  projectSourceGraphCache.delete(root);
  const insideRoot = (candidate: string): boolean => {
    const relative = path.relative(root, path.resolve(candidate));
    return relative === "" || (!relative.startsWith("..") && !path.isAbsolute(relative));
  };
  for (const key of sourceRootCache.keys()) {
    if (insideRoot(key)) {
      sourceRootCache.delete(key);
    }
  }
  for (const key of scriptNamingCache.keys()) {
    if (insideRoot(key)) {
      scriptNamingCache.delete(key);
    }
  }
  for (const key of cache.keys()) {
    if (insideRoot(key.split("\0").at(-1) ?? key)) {
      cache.delete(key);
    }
  }
}

function loadProjectScriptNaming(projectRoot: string): ProjectScriptNaming {
  const filePath = projectFilePath(projectRoot);
  const fingerprint = fileContentFingerprint(filePath);
  const cached = scriptNamingCache.get(filePath);
  if (cached?.fingerprint === fingerprint) {
    return { ...cached.value };
  }
  const project = readObject(filePath);
  const exportNaming = project.exportNaming;
  const names = exportNaming && typeof exportNaming === "object" && !Array.isArray(exportNaming)
    ? exportNaming as SharedConfig
    : {};
  const suffix = (key: string, fallback: string): string => {
    const value = names[key];
    return typeof value === "string" ? value : fallback;
  };
  const extension = project.scriptExtension === "lua" || project.scriptExtension === "luau"
    ? project.scriptExtension
    : "preserve";
  const value: ProjectScriptNaming = {
    extension,
    serverSuffix: suffix("serverSuffix", ".server"),
    clientSuffix: suffix("clientSuffix", ".client"),
    moduleSuffix: suffix("moduleSuffix", ""),
    pluginSuffix: suffix("pluginSuffix", ".plugin"),
    clientRunContextSuffix: suffix("clientRunContextSuffix", ".run-client"),
  };
  scriptNamingCache.set(filePath, { fingerprint, value });
  return { ...value };
}

export function inferProjectScriptIdentity(
  projectRoot: string,
  fileName: string,
): ProjectScriptIdentity | undefined {
  const naming = loadProjectScriptNaming(projectRoot);
  const extensions = naming.extension === "preserve" ? ["luau", "lua"] : [naming.extension];
  const patterns: Array<[string, ProjectScriptIdentity["className"], ProjectScriptIdentity["runContext"]]> = [
    [naming.clientRunContextSuffix, "Script", "Client"],
    [naming.pluginSuffix, "Script", "Plugin"],
    [naming.serverSuffix, "Script", "Legacy"],
    [naming.clientSuffix, "LocalScript", undefined],
    [naming.moduleSuffix, "ModuleScript", undefined],
  ];
  const candidates = extensions.flatMap((extension) =>
    patterns.map(([configuredSuffix, className, runContext]) => ({
      suffix: `${configuredSuffix}.${extension}`.toLowerCase(),
      className,
      runContext,
    })),
  ).sort((left, right) => right.suffix.length - left.suffix.length);
  const lower = fileName.toLowerCase();
  for (const candidate of candidates) {
    if (lower === `init${candidate.suffix}`) {
      return { className: candidate.className, runContext: candidate.runContext };
    }
    if (lower.endsWith(candidate.suffix) && fileName.length > candidate.suffix.length) {
      return {
        className: candidate.className,
        leafName: fileName.slice(0, fileName.length - candidate.suffix.length),
        runContext: candidate.runContext,
      };
    }
  }
  return undefined;
}

function merge(base: SharedConfig, overlay: SharedConfig): void {
  for (const [key, value] of Object.entries(overlay)) {
    if (value === null) {
      delete base[key];
      continue;
    }
    const existing = base[key];
    if (
      existing &&
      value &&
      typeof existing === "object" &&
      typeof value === "object" &&
      !Array.isArray(existing) &&
      !Array.isArray(value)
    ) {
      merge(existing as SharedConfig, value as SharedConfig);
    } else {
      base[key] = value;
    }
  }
}

function validateSharedConfig(config: SharedConfig): void {
  const visit = (value: SharedConfig, prefix: string): void => {
    for (const [key, item] of Object.entries(value)) {
      const dotted = prefix ? `${prefix}.${key}` : key;
      const enumValues = ENUM_CONFIG_KEYS.get(dotted);
      if (CONFIG_GROUP_KEYS.has(dotted)) {
        if (!item || typeof item !== "object" || Array.isArray(item)) {
          throw new Error(`Renium configuration key '${dotted}' must be an object`);
        }
        visit(item as SharedConfig, dotted);
      } else if (STRING_CONFIG_KEYS.has(dotted)) {
        if (typeof item !== "string") throw new Error(`Renium configuration key '${dotted}' must be a string`);
      } else if (BOOLEAN_CONFIG_KEYS.has(dotted)) {
        if (typeof item !== "boolean") throw new Error(`Renium configuration key '${dotted}' must be a boolean`);
      } else if (INTEGER_CONFIG_KEYS.has(dotted)) {
        if (!Number.isSafeInteger(item) || (dotted === "schemaVersion" && item !== 1)) {
          throw new Error(`Renium configuration key '${dotted}' must be ${dotted === "schemaVersion" ? "the integer 1" : "an integer"}`);
        }
      } else if (NUMBER_CONFIG_KEYS.has(dotted)) {
        if (typeof item !== "number" || !Number.isFinite(item)) {
          throw new Error(`Renium configuration key '${dotted}' must be a number`);
        }
      } else if (STRING_ARRAY_CONFIG_KEYS.has(dotted)) {
        if (!Array.isArray(item) || !item.every((entry) => typeof entry === "string")) {
          throw new Error(`Renium configuration key '${dotted}' must be an array of strings`);
        }
      } else if (enumValues) {
        if (typeof item !== "string" || !enumValues.includes(item)) {
          throw new Error(`Renium configuration key '${dotted}' has an unsupported value`);
        }
      } else if (RETIRED_CONFIG_KEYS.has(dotted)) {
        continue;
      } else {
        throw new Error(`Unknown Renium configuration key '${dotted}'`);
      }
    }
  };
  visit(config, "");
}

function findAncestor(start: string, markers: readonly string[]): string | undefined {
  let current = path.resolve(start);
  for (;;) {
    if (markers.some((marker) => fs.existsSync(path.join(current, marker)))) {
      return current;
    }
    const parent = path.dirname(current);
    if (parent === current) {
      return undefined;
    }
    current = parent;
  }
}

function projectFilePath(projectRoot: string): string {
  const jsonc = path.join(projectRoot, "renium.project.jsonc");
  const json = path.join(projectRoot, "renium.project.json");
  const hasJsonc = fs.existsSync(jsonc);
  const hasJson = fs.existsSync(json);
  if (hasJsonc && hasJson) {
    throw new Error(`${projectRoot} contains both renium.project.jsonc and renium.project.json`);
  }
  return hasJson ? json : jsonc;
}

/** Where the CLI saves user settings, and where an earlier version kept them on Windows. */
export function userConfigFiles(): string[] {
  if (process.platform !== "win32") { return [userConfigPath()]; }
  return [
    path.join(os.homedir(), ".renium", "config.json"),
    path.join(process.env.APPDATA ?? path.join(os.homedir(), "AppData", "Roaming"), "Renium", "config.json"),
  ];
}

export function userConfigPath(): string {
  if (process.platform === "win32") {
    const [current, earlier] = userConfigFiles();
    return !fs.existsSync(current) && fs.existsSync(earlier) ? earlier : current;
  }
  if (process.platform === "darwin") {
    return path.join(os.homedir(), "Library", "Application Support", "Renium", "config.json");
  }
  return path.join(process.env.XDG_CONFIG_HOME ?? path.join(os.homedir(), ".config"), "renium", "config.json");
}

export function userStudioAudioMode(): string | undefined {
  const value = readObject(userConfigPath()).studioAudioMode;
  if (value === undefined) { return undefined; }
  if (value !== "off" && value !== "auto" && value !== "mute") {
    throw new Error("studioAudioMode must be off, auto, or mute");
  }
  return value;
}

export function userStudioFpsMode(): string | undefined {
  const value = readObject(userConfigPath()).studioFpsMode;
  if (value === undefined) { return undefined; }
  if (value !== "default" && value !== "unlock") {
    throw new Error("studioFpsMode must be default or unlock");
  }
  return value;
}

function keepProjectKeys(config: SharedConfig): void {
  for (const key of USER_CONFIG_KEYS) {
    if (config[key] !== undefined) {
      throw new Error(`${key} is global; set it in User settings, not the project`);
    }
  }
  for (const [group, key] of PROGRAM_CONFIG_KEYS) {
    const holder = key ? config[group] : config;
    if (holder && typeof holder === "object") {
      delete (holder as SharedConfig)[key ?? group];
    }
  }
}

export function loadSharedConfig(workspaceRoot: string, projectRoot: string): SharedConfig {
  const workspace = findAncestor(projectRoot, [".git"]) ?? path.resolve(workspaceRoot);
  const experience = findAncestor(projectRoot, ["renium.experience.json"]) ?? path.resolve(projectRoot);
  const place = findAncestor(projectRoot, ["renium.project.jsonc", "renium.project.json"])
    ?? path.resolve(projectRoot);
  const projectFile = projectFilePath(place);
  const files = [
    userConfigPath(),
    path.join(workspace, ".renium", "workspace.config.json"),
    path.join(experience, "renium.config.json"),
    path.join(place, ".renium", "config.json"),
    projectFile,
  ];
  const key = `${workspace}\0${place}`;
  const fingerprint = files
    .map((filePath) => `${filePath}\0${fileContentFingerprint(filePath)}`)
    .join("\0");
  const cached = cache.get(key);
  if (cached?.fingerprint === fingerprint) {
    return cached.value;
  }
  const merged: SharedConfig = { schemaVersion: 1 };
  for (const filePath of files.slice(0, -1)) {
    const config = readObject(filePath);
    if (filePath !== files[0]) { keepProjectKeys(config); }
    merge(merged, config);
  }
  const project = readObject(files[files.length - 1]);
  const settings = project.settings;
  if (settings && typeof settings === "object" && !Array.isArray(settings)) {
    keepProjectKeys(settings as SharedConfig);
    merge(merged, settings as SharedConfig);
  }
  validateSharedConfig(merged);
  cache.set(key, { fingerprint, value: merged });
  return merged;
}

export function sharedConfigValue<T>(config: SharedConfig, dottedKey: string): T | undefined {
  let value: unknown = config;
  for (const segment of dottedKey.split(".")) {
    if (!value || typeof value !== "object" || Array.isArray(value)) {
      return undefined;
    }
    value = (value as SharedConfig)[segment];
  }
  return value as T | undefined;
}
