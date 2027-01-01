import * as childProcess from "child_process";
import * as fs from "fs";
import * as path from "path";
import * as vscode from "vscode";
import {
  AutomationClient,
  editorBridgeWaitSeconds,
  NoStudioError,
  type CommandRunResult,
} from "./automationClient";
import {
  ensureReniumAgentInstructions,
} from "./agentInstructions";
import {
  bundledReniumCliPath,
  findExecutableOnPath,
  reniumBinaryName,
} from "./cliResolution";
import {
  commandFailure,
  pullNote,
  rejectedPush,
  conflictLines,
  conflictQuestion,
  parseCliJsonObject,
  parseEditorPushSummary,
  parseStudioChangeState,
  studioChangeStateFromValue,
  summaryNumber,
  type StudioChangeState,
  type StudioEditorAction,
} from "./studioSyncProtocol";
import {
  projectProcessOwner,
  spawnTrackedProcess,
  terminateAllProcesses,
  terminateProcess,
  terminateProcessesForOwner,
} from "./processSupervisor";
import {
  ExperienceManifest,
  ExperiencePlace,
  activeExperienceAlias,
  experiencePlaceAliasesInOrder,
  normalizePlaceAlias,
  normalizePublishedPlaceName,
  readExperienceManifest,
  resolveActiveExperiencePlace,
  resolveExperiencePlaceByAlias,
  resolveExperiencePlaceRoot,
  setActiveExperiencePlace,
  uniquePlaceAlias,
  writeExperienceManifest,
} from "./experience";
import {
  FileExplorerController,
  logPackageDragDebug,
} from "./fileExplorer";
import { GitController } from "./gitController";
import { renderCommandArgs } from "./gitSync";
import {
  PackageSyncController,
  type PendingPackageSource,
} from "./packageSyncController";
import {
  collectFilesRecursively,
  ensureFileExists,
  ensurePlaceFileExtension,
  filesystemPathKey,
  isPathInside,
  isLuaSourcePath,
  isReniumSettingsFileName,
  normalizeServices,
  chooseProjectFolder,
  editorProjectFolder,
  goesByRojoProject,
  isProjectFolder,
  pickWorkspaceRoot,
  recordValue,
  resolveConfigPath,
  robloxPlaceFormatFromPath,
  safeFileComponent,
  tabInputUris,
  prefixProcessOutput,
  registerCommand,
  shownFailures,
  type RobloxPlaceFormat,
} from "./utils";
import { SettingsStoreEditorProvider } from "./settingsStoreViewer";
import { registerStoreDiff } from "./storeDiff";
import { isRobloxModel } from "./pluginDistribution";
import {
  LinkDecorationProvider,
  PackageScriptContentProvider,
  PackageScriptDecorationProvider,
  PackagesTreeProvider,
  packageScriptUriInfo,
  type CliLinkStatusLink,
  type LinkedPackageScriptPreviewRequest,
  type OpenPackageScriptTab,
  type PackageTreeElement,
} from "./packagesView";
import {
  ProjectSourceGraph,
  ProjectSourceOwner,
  invalidateProjectSourceGraph,
  loadProjectSourceGraph,
  loadProjectSourceRoot,
} from "./sharedConfig";
import {
  SyncConfigResolver,
  type ReniumLogLevel,
  type SyncConfig,
} from "./syncConfig";
import { AUTOMATION_OP } from "./automationProtocol.generated";
import { CollaborationController } from "./collaboration";
import { watchStudioAudioSettings, watchStudioFpsSettings } from "./studioAudioSettings";

const RENIUM_OPEN_PACKAGE_SCRIPT_TABS_STATE_KEY = "renium.openPackageScriptTabs";
const RENIUM_ACTIVE_EXPERIENCE_PLACES_STATE_KEY = "renium.activeExperiencePlaces";
const RENIUM_PLACE_PROJECT_FILES = [
  "renium.project.jsonc",
  "renium.project.json",
  "default.project.json",
  "default.project.jsonc",
  "sourcemap.json",
  "renium-link.json",
  "wally.toml",
  "wally.lock",
  "Packages",
  ".renium",
] as const;
const RENIUM_SINGLE_PLACE_FILES = [
  "renium.project.jsonc",
  "renium.project.json",
  "default.project.json",
  "default.project.jsonc",
  "sourcemap.json",
  "renium-link.json",
  ".renium",
] as const;

type ActionMenuItem = vscode.QuickPickItem & { action: string };

function menuSeparator(label: string): vscode.QuickPickItem {
  return { label, kind: vscode.QuickPickItemKind.Separator };
}

async function pickMenuAction(
  title: string,
  items: Array<ActionMenuItem | vscode.QuickPickItem>,
): Promise<string | undefined> {
  const picked = await vscode.window.showQuickPick(items, {
    title,
    placeHolder: "Choose an action",
  });
  const action = (picked as Partial<ActionMenuItem> | undefined)?.action;
  return typeof action === "string" ? action : undefined;
}

function reniumPlaceProjectPaths(root: string): string[] {
  return [...new Set([loadProjectSourceRoot(root), ...RENIUM_PLACE_PROJECT_FILES])];
}

function hasSinglePlaceProject(root: string): boolean {
  return [loadProjectSourceRoot(root), ...RENIUM_SINGLE_PLACE_FILES]
    .some((name) => fs.existsSync(path.join(root, name)));
}

type InspectedSetting<T> = {
  workspace: T | undefined;
  global: T | undefined;
};

function inspectSetting<T>(
  configuration: vscode.WorkspaceConfiguration,
  section: string,
): InspectedSetting<T> {
  const inspected = configuration.inspect<T>(section);
  return {
    workspace: inspected?.workspaceFolderValue ?? inspected?.workspaceValue,
    global: inspected?.globalValue,
  };
}

async function setWorkspaceDefault<T>(
  configuration: vscode.WorkspaceConfiguration,
  section: string,
  value: T,
  inspected: InspectedSetting<T>,
): Promise<void> {
  if (inspected.workspace === undefined && inspected.global === undefined) {
    await configuration.update(
      section,
      value,
      vscode.ConfigurationTarget.WorkspaceFolder,
    );
  }
}

type BridgeClientInfo = {
  runtimeId?: string;
  role?: string;
  placeId?: number;
  gameId?: number;
  placeName?: string;
  localFile?: string;
  pid?: number;
};

type LocalPlaceUpdateBehavior = "ask" | "leaveOpen" | "saveAndClose" | "terminate";

type ConnectedStudioPlace = {
  runtimeId?: string;
  placeId: number;
  gameId?: number;
  placeName: string;
};

type CliExportGameFileResult = {
  ok?: boolean;
  output?: string;
  format?: string;
  services?: string[];
  serviceCount?: number;
  instances?: number;
};

type ReniumUpdateStatus = {
  currentVersion?: string;
  latestVersion?: string;
  updateAvailable?: boolean;
  signature?: string;
};

type HandledStudioActions = {
  acknowledged: string[];
  updateVersion?: string;
};

type EditorPushOptions = {
  force?: boolean;
  fullSync?: boolean;
  projectRoot?: string;
  verifySources?: boolean;
  taskName?: string;
  targetSettingsId?: string;
  targetSettingsIds?: string[];
  targetProperty?: string;
  targetProperties?: string[];
  upsertInstancesOnly?: boolean;
};

type ExperienceChangeSnapshot = {
  alias?: string;
  projectRoot?: string;
  pendingLinkPackageSourcePaths: Array<[string, PendingPackageSource]>;
};

type ProjectRootConfigurationSnapshot = {
  folder?: string;
  globalValue?: string;
  workspaceValue?: string;
  workspaceFolderValue?: string;
};

type EditorPushOutcome = "applied" | "skipped";

type EditorDirectPushRequest = {
  force?: boolean;
  projectRoot?: string;
  settingsFile?: string;
  service?: string;
  settingsId?: string;
  className?: string;
  pathSegments?: string[];
  pathOrdinals?: number[];
  changedPaths?: string[];
};

type EditorPropertyPushRequest = EditorDirectPushRequest & {
  scope?: "metadata" | "property" | "attribute";
  property?: string;
  value?: unknown;
};

type EditorDeletePushRequest = EditorDirectPushRequest;

type EditorDirectPushContext = {
  cfg: SyncConfig;
  service: string;
  projectRoot: string;
  changedPaths: string[];
};

type ProgrammaticEditorWriteRequest = {
  paths?: string[] | string;
  fileWrites?: "pause" | "resume" | "queue";
  acknowledgedSide?: "editor" | "studio";
};

type SourcemapNode = {
  name?: string;
  className?: string;
  filePaths?: unknown;
  children?: unknown;
};

type SourcemapCache = {
  path: string;
  mtimeMs: number;
  root: SourcemapNode;
};

const CLI_BINARY = reniumBinaryName();
const DEFAULT_COMMAND_TIMEOUT_MS = 30 * 60 * 1000;
const UPDATE_RECHECK_INTERVAL_MS = 6 * 60 * 60 * 1000;
const MAX_COMMAND_TIMEOUT_MS = 30 * 60 * 1000;

function safePlaceFileName(name: string, format: RobloxPlaceFormat): string {
  return `${safeFileComponent(name || "Game")}.${format}`;
}

async function executeCommandBestEffort(command: string, ...args: unknown[]): Promise<void> {
  try {
    await vscode.commands.executeCommand(command, ...args);
  } catch {
  }
}

export class RobloxSyncController {
  private readonly output: vscode.OutputChannel;
  private readonly statusItem = vscode.window.createStatusBarItem(vscode.StatusBarAlignment.Right, 200);
  public readonly collaboration: CollaborationController;
  private queue: Promise<void> = Promise.resolve();
  private liveSyncGraphRefreshTimer: NodeJS.Timeout | undefined;
  private liveSyncGraphRefreshPending = false;
  private liveSyncGraphRefreshRunning = false;
  private liveSyncProjectRoot: string | undefined;
  private studioLiveSyncGeneration = 0;
  private studioActionPollTimer: NodeJS.Timeout | undefined;
  private studioActionPollInFlight = false;
  private studioLiveSyncStarted = false;
  private editorLiveSyncRuntimeEnabled = false;
  private daemonPendingCount = 0;
  private studioRuntimeSettings: Record<string, unknown> | undefined;
  private conflictMarkerWarnedKeys = new Set<string>();
  private readonly automationClient: AutomationClient;
  private readonly configResolver: SyncConfigResolver;
  public readonly git: GitController<SyncConfig>;
  public readonly packages: PackageSyncController<SyncConfig>;
  private publishedPlaceNames = new Map<number, string>();
  private publishedRootPlaceIds = new Map<number, number>();
  private bridgeServeRequested = false;
  private liveSyncOwnsServe = false;
  private liveSyncStartPromise: Promise<void> | undefined;
  private liveSyncStartupInProgress = false;
  private liveSyncStartupFilePauseHeld = false;
  private daemonFileSyncTransition: Promise<void> = Promise.resolve();
  private liveSyncStopRequested = false;
  private liveSyncAwaitsStudio = false;
  private autoSyncTimer: NodeJS.Timeout | undefined;
  private pendingAutoPaths = new Set<string>();
  private activeTaskName: string | undefined;
  private experienceChangeInProgress = false;
  private experienceGeneration = 0;
  private configuredProjectRoot: string | undefined;
  private projectRootConfigurationSnapshot: ProjectRootConfigurationSnapshot = {};
  private configurationChangeQueue: Promise<void> = Promise.resolve();
  private sourcemapCache: SourcemapCache | undefined;
  private readonly consoleOutput = vscode.window.createOutputChannel("Renium Console");
  private consoleFollowTimer: NodeJS.Timeout | undefined;
  private consoleFollowRunning = false;
  private consoleFollowGeneration = 0;
  private consoleFollowInFlightGeneration: number | undefined;
  private consoleFollowSeq = 0;
  private consoleFollowEpoch: string | undefined;
  private consoleFollowFromOldest = false;
  private consoleFollowError: string | undefined;
  private consoleFollowOwnsServe = false;
  private displayedLiveSyncPrompt = false;
  private endConflictQuestion?: () => void;
  private luauSourcemapQueue: Promise<void> = Promise.resolve();
  private updateCheckTimer: NodeJS.Timeout | undefined;
  private updateCheckPromise: Promise<ReniumUpdateStatus> | undefined;
  private updateInstallPromise: Promise<void> | undefined;
  private daemonFileSyncEnabled = false;
  private daemonFileSyncGeneration = 0;
  private daemonFileSyncRestartTimer: NodeJS.Timeout | undefined;
  private daemonFileSyncRestartAttempts = 0;
  private daemonFileSyncStatusTimer: NodeJS.Timeout | undefined;
  private daemonFileSyncStatusInFlight = false;
  private daemonFileSyncError: string | undefined;
  private reconcileResolutionPromise: Promise<StudioChangeState | undefined> | undefined;
  private disposed = false;

  public constructor(private readonly context: vscode.ExtensionContext) {
    const output = vscode.window.createOutputChannel("Renium");
    this.output = output;
    this.configResolver = new SyncConfigResolver(
      this.context,
      output,
      (experienceRoot) => this.restoreActiveExperiencePlace(experienceRoot),
    );
    const appendLine = output.appendLine.bind(output);
    output.appendLine = (value: string): void => {
      if (this.shouldWriteOutput(this.outputLevel(value))) {
        appendLine(value);
      }
    };
    this.automationClient = new AutomationClient(
      output,
      () => this.configuredProjectRoot ?? this.context.extensionPath,
      () => this.scheduleDaemonFileSyncRestart(),
      (projectRoot) => this.offerProjectInit(projectRoot),
    );
    this.git = new GitController<SyncConfig>({
      context: this.context,
      output: this.output,
      getConfig: () => this.getConfig(),
      enqueue: (taskName, task) => this.enqueue(taskName, task),
      experienceChanging: () => this.experienceChangeInProgress,
      experienceGeneration: () => this.experienceGeneration,
      servicesForProjectSourcePath: (filePath, config) =>
        this.servicesForProjectSourcePath(filePath, config),
      isProjectSourcePath: (filePath, config) => this.isProjectSourcePath(filePath, config),
      pushEditorPathsNow: (paths, options) => this.pushEditorPathsNow(paths, options),
      noteProgrammaticEditorWrite: (request) => this.noteProgrammaticEditorWrite(request),
      pullFromStudio: async (config) => {
        await this.runExport({
          services: config.services,
          notifyOnSuccess: false,
          reason: "",
          destructive: true,
        });
      },
    });
    this.packages = new PackageSyncController<SyncConfig>({
      output: this.output,
      getConfig: () => this.getConfig(),
      tryGetConfig: () => this.tryGetConfig(),
      enqueue: (taskName, task) => this.enqueue(taskName, task),
      experienceChanging: () => this.experienceChangeInProgress,
      experienceGeneration: () => this.experienceGeneration,
      logResolvedConfig: (config) => this.logResolvedConfig(config),
      runCommand: (command, args, cwd, label, heartbeat, options) =>
        this.runCommand(command, args, cwd, label, heartbeat, options),
      canUseStudioPushPipeline: () => this.canUseStudioPushPipeline(),
      noteStudioPushSkipped: (reason) => this.noteStudioPushSkipped(reason),
      pushEditorPathsNow: (paths, options) => this.pushEditorPathsNow(paths, options),
      pushEditorDeleteNow: (request) => this.pushEditorDeleteNow(request).catch(this.keepEditForStudio),
      noteProgrammaticEditorWrite: (request) => this.noteProgrammaticEditorWrite(request),
      isEditorLiveSyncActive: () => this.isEditorLiveSyncActive(),
      executeCommandBestEffort,
    });
    this.restoreActiveExperiencePlace();
    const initialConfig = pickWorkspaceRoot() ? this.getConfig() : undefined;
    if (initialConfig) {
      this.configuredProjectRoot = initialConfig.projectRoot;
      this.projectRootConfigurationSnapshot = this.captureProjectRootConfiguration();
      this.ensureAgentInstructions(initialConfig.experienceRoot);
      void this.configureLuauSourcemapForEditor(vscode.window.activeTextEditor);
    }
    this.statusItem.command = "renium.openMenu";
    this.statusItem.show();
    this.updateStatusBar();
    this.collaboration = new CollaborationController({
      output: this.output,
      projectRoot: () => this.tryGetConfig()?.projectRoot ?? pickWorkspaceRoot(),
      cliPath: () => this.tryGetConfig()?.cliPath,
      liveSyncRunning: () =>
        this.getConfig().editorLiveSyncEnabled ||
        this.editorLiveSyncRuntimeEnabled ||
        this.liveSyncStartPromise !== undefined,
      startLiveSync: () => this.startLiveSync(),
      runOperation: (op, parameters, options) => {
        const cfg = this.getConfig();
        return this.runAutomationOperation(cfg.cliPath, cfg, "collab", op, parameters, options);
      },
    });
  }

  private ensureAgentInstructions(projectRoot: string): string[] {
    try {
      const written = ensureReniumAgentInstructions(
        this.context.extensionPath,
        projectRoot,
      );
      for (const filePath of written) {
        this.output.appendLine(`[renium] wrote ${filePath}`);
      }
      return written;
    } catch (error) {
      this.output.appendLine(
        `[renium] could not create agent instructions: ${error instanceof Error ? error.message : String(error)}`,
      );
      return [];
    }
  }

  private captureProjectRootConfiguration(): ProjectRootConfigurationSnapshot {
    const root = this.getWorkspaceRoot();
    const inspected = vscode.workspace
      .getConfiguration("renium", vscode.Uri.file(root))
      .inspect<string>("projectRoot");
    return {
      folder: root,
      globalValue: inspected?.globalValue,
      workspaceValue: inspected?.workspaceValue,
      workspaceFolderValue: inspected?.workspaceFolderValue,
    };
  }

  private async restoreProjectRootConfiguration(snapshot: ProjectRootConfigurationSnapshot): Promise<void> {
    chooseProjectFolder(snapshot.folder);
    const root = this.getWorkspaceRoot();
    const configuration = vscode.workspace.getConfiguration("renium", vscode.Uri.file(root));
    const current = this.captureProjectRootConfiguration();
    const updates: Array<["globalValue" | "workspaceValue" | "workspaceFolderValue", vscode.ConfigurationTarget]> = [
      ["globalValue", vscode.ConfigurationTarget.Global],
      ["workspaceValue", vscode.ConfigurationTarget.Workspace],
      ["workspaceFolderValue", vscode.ConfigurationTarget.WorkspaceFolder],
    ];
    for (const [key, target] of updates) {
      if (current[key] !== snapshot[key]) {
        await configuration.update("projectRoot", snapshot[key], target);
      }
    }
    this.projectRootConfigurationSnapshot = snapshot;
  }

  public createAgentInstructions(): void {
    const cfg = this.getConfig();
    if (!isProjectFolder(cfg.experienceRoot)) {
      throw new Error("Open a Renium project before creating agent instructions, or create one here with rbx init.");
    }
    const written = ensureReniumAgentInstructions(
      this.context.extensionPath,
      cfg.experienceRoot,
      true,
    );
    vscode.window.showInformationMessage(
      written.length > 0
        ? "Updated Renium agent instructions."
        : "Renium agent instructions are up to date.",
    );
  }

  private isManagedLuauSourcemapSetting(
    value: string,
    workspaceRoot: string,
    experienceRoot: string,
  ): boolean {
    const absolute = path.resolve(workspaceRoot, value);
    const relative = path.relative(experienceRoot, absolute).replaceAll(path.sep, "/");
    return relative === "sourcemap.json" ||
      /^places\/[^/]+\/sourcemap\.json$/i.test(relative);
  }

  private async configureLuauSourcemap(
    cfg: SyncConfig,
    projectRoot: string,
  ): Promise<void> {
    if (
      !vscode.extensions.getExtension("JohnnyMorganz.luau-lsp") ||
      !isProjectFolder(cfg.experienceRoot)
    ) {
      return;
    }
    const folder = vscode.workspace.getWorkspaceFolder(vscode.Uri.file(cfg.experienceRoot));
    if (!folder) {
      return;
    }
    const relative = path.relative(
      folder.uri.fsPath,
      path.join(projectRoot, "sourcemap.json"),
    );
    if (!relative || relative === ".." || relative.startsWith(`..${path.sep}`) || path.isAbsolute(relative)) {
      return;
    }
    const sourcemapFile = relative.replaceAll(path.sep, "/");
    const luau = vscode.workspace.getConfiguration("luau-lsp.sourcemap", folder.uri);
    const sourcemap = inspectSetting<string>(luau, "sourcemapFile");
    const selectedSourcemap = sourcemap.workspace ?? sourcemap.global;
    if (
      selectedSourcemap &&
      selectedSourcemap !== sourcemapFile &&
      !this.isManagedLuauSourcemapSetting(
        selectedSourcemap,
        folder.uri.fsPath,
        cfg.experienceRoot,
      )
    ) {
      this.output.appendLine(
        `[renium] keeping custom Luau sourcemap setting ${selectedSourcemap}`,
      );
      return;
    }
    const autogenerate = inspectSetting<boolean>(luau, "autogenerate");
    const generator = inspectSetting<string>(luau, "generatorCommand");
    if (
      autogenerate.workspace === true ||
      autogenerate.global === true ||
      generator.workspace?.trim() ||
      generator.global?.trim()
    ) {
      this.output.appendLine("[renium] keeping custom Luau sourcemap generation settings");
      return;
    }
    // These three together are what this function leaves behind, perhaps on a machine without `rojo`.
    const isKeptHere =
      autogenerate.workspace === false &&
      inspectSetting<boolean>(luau, "enabled").workspace === true &&
      inspectSetting<boolean>(luau, "includeNonScripts").workspace === true;
    if (goesByRojoProject(projectRoot) && !isKeptHere && findExecutableOnPath("rojo")) {
      this.output.appendLine("[renium] leaving the Luau sourcemap to `rojo sourcemap`, as the team has it");
      return;
    }
    try {
      if (!fs.existsSync(path.join(projectRoot, "sourcemap.json"))) {
        await this.runCommand(cfg.cliPath, ["sm"], projectRoot, "Sourcemap", 0, { quietLog: true });
      }
      await setWorkspaceDefault(luau, "enabled", true, inspectSetting(luau, "enabled"));
      await setWorkspaceDefault(luau, "autogenerate", false, autogenerate);
      await setWorkspaceDefault(
        luau,
        "includeNonScripts",
        true,
        inspectSetting(luau, "includeNonScripts"),
      );
      if (sourcemap.workspace !== sourcemapFile && sourcemap.global === undefined) {
        await luau.update(
          "sourcemapFile",
          sourcemapFile,
          vscode.ConfigurationTarget.WorkspaceFolder,
        );
      }
      await this.automationClient.keepSourcemap(cfg.cliPath, cfg, projectRoot);
    } catch (error) {
      this.output.appendLine(
        `[renium] could not configure Luau sourcemap: ${error instanceof Error ? error.message : String(error)}`,
      );
    }
  }

  /** With several folders open, moves to the project of the file in front. Live Sync keeps its own. */
  public async followEditor(editor: vscode.TextEditor | undefined): Promise<void> {
    await this.queue;
    const folder = editorProjectFolder(vscode.window.activeTextEditor);
    if (
      folder
      && folder !== pickWorkspaceRoot()
      && !this.experienceChangeInProgress
      && !this.liveSyncStartPromise
      && !this.editorLiveSyncRuntimeEnabled
      && !this.getConfig().editorLiveSyncEnabled
    ) {
      chooseProjectFolder(folder);
      this.restoreActiveExperiencePlace();
      await this.onConfigurationChanged();
      return this.followEditor(vscode.window.activeTextEditor);
    }
    await this.configureLuauSourcemapForEditor(editor);
  }

  public configureLuauSourcemapForEditor(
    editor: vscode.TextEditor | undefined,
  ): Promise<void> {
    const update = async (): Promise<void> => {
      try {
        const cfg = this.getConfig();
        let projectRoot = cfg.projectRoot;
        if (editor?.document.uri.scheme === "file") {
          const manifest = readExperienceManifest(cfg.experienceRoot);
          if (manifest) {
            for (const place of Object.values(manifest.places)) {
              const placeRoot = resolveExperiencePlaceRoot(cfg.experienceRoot, place.root);
              if (isPathInside(editor.document.uri.fsPath, placeRoot)) {
                projectRoot = placeRoot;
                break;
              }
            }
          }
        }
        await this.configureLuauSourcemap(cfg, projectRoot);
      } catch (error) {
        this.output.appendLine(
          `[renium] could not select Luau sourcemap: ${error instanceof Error ? error.message : String(error)}`,
        );
      }
    };
    const queued = this.luauSourcemapQueue.then(update, update);
    this.luauSourcemapQueue = queued.catch(() => {});
    return queued;
  }

  private configuredExperienceRoot(): string | undefined {
    const workspaceRoot = pickWorkspaceRoot();
    if (!workspaceRoot) {
      return undefined;
    }
    const cfg = vscode.workspace.getConfiguration("renium", vscode.Uri.file(workspaceRoot));
    return resolveConfigPath(cfg.get<string>("projectRoot", "${workspaceFolder}"), workspaceRoot);
  }

  private restoreActiveExperiencePlace(
    experienceRoot = this.configuredExperienceRoot(),
  ): void {
    if (!experienceRoot) {
      return;
    }
    const stored = this.context.workspaceState.get<Record<string, string>>(
      RENIUM_ACTIVE_EXPERIENCE_PLACES_STATE_KEY,
      {},
    );
    setActiveExperiencePlace(experienceRoot, stored[filesystemPathKey(experienceRoot)]);
    try {
      const active = resolveActiveExperiencePlace(experienceRoot);
      if (active) {
        setActiveExperiencePlace(experienceRoot, active.alias);
      }
    } catch {
    }
  }

  private async persistActiveExperiencePlace(experienceRoot: string, alias: string): Promise<void> {
    setActiveExperiencePlace(experienceRoot, alias);
    const stored = {
      ...this.context.workspaceState.get<Record<string, string>>(
        RENIUM_ACTIVE_EXPERIENCE_PLACES_STATE_KEY,
        {},
      ),
      [filesystemPathKey(experienceRoot)]: alias,
    };
    try {
      await this.context.workspaceState.update(RENIUM_ACTIVE_EXPERIENCE_PLACES_STATE_KEY, stored);
    } catch (error) {
      throw new Error(
        `Could not save the active place selection. ${error instanceof Error ? error.message : String(error)}`,
      );
    }
  }

  private captureExperienceChange(experienceRoot: string): ExperienceChangeSnapshot {
    return {
      ...this.captureProjectSyncState(),
      alias: activeExperienceAlias(experienceRoot),
    };
  }

  private captureProjectSyncState(projectRoot = this.configuredProjectRoot): ExperienceChangeSnapshot {
    return {
      projectRoot,
      pendingLinkPackageSourcePaths: this.packages.pendingSourceEntries(),
    };
  }

  private restoreProjectSyncState(snapshot: ExperienceChangeSnapshot): void {
    this.configuredProjectRoot = snapshot.projectRoot;
    this.daemonPendingCount = 0;
    this.packages.restorePendingSources(
      snapshot.pendingLinkPackageSourcePaths,
      snapshot.projectRoot,
      this.experienceGeneration,
    );
    this.liveSyncProjectRoot = snapshot.projectRoot;
    this.sourcemapCache = undefined;
    this.studioRuntimeSettings = undefined;
    this.packages.resetStatusCache();
  }

  private resetProjectScopedCaches(): void {
    this.sourcemapCache = undefined;
    this.studioRuntimeSettings = undefined;
    this.conflictMarkerWarnedKeys.clear();
    this.packages.resetStatusCache();
  }

  private async rollbackExperienceChange(
    experienceRoot: string,
    snapshot: ExperienceChangeSnapshot,
    resumeLiveSync: boolean,
  ): Promise<void> {
    setActiveExperiencePlace(experienceRoot, snapshot.alias);
    this.restoreProjectSyncState(snapshot);
    try {
      await this.configureLuauSourcemapForEditor(vscode.window.activeTextEditor);
      await vscode.commands.executeCommand("renium.fileExplorer.switchProject");
    } finally {
      this.experienceChangeInProgress = false;
    }
    this.packages.notifyLinksChanged();
    this.updateStatusBar();
    if (this.bridgeServeRequested && !this.isBridgeDaemonRunning()) {
      await this.serve({ silent: true, bestEffort: true });
    }
    if (resumeLiveSync) {
      await this.startLiveSync({ silent: true, bestEffort: true });
    }
    if (snapshot.projectRoot) {
      this.packages.resumePendingSources(
        snapshot.projectRoot,
        this.experienceGeneration,
      );
    }
  }

  private async prepareExperienceChange(): Promise<boolean> {
    if (this.experienceChangeInProgress) {
      throw new Error("Another place change is already in progress.");
    }
    if (this.activeTaskName) {
      throw new Error(`Wait for ${this.activeTaskName} to finish before changing places.`);
    }
    const resumeLiveSync = !!(
      this.liveSyncStartPromise ||
      this.editorLiveSyncRuntimeEnabled
    );
    const previousProjectRoot = this.configuredProjectRoot;
    this.experienceGeneration += 1;
    this.experienceChangeInProgress = true;
    try {
      await vscode.commands.executeCommand("renium.fileExplorer.prepareProjectSwitch");
      if (resumeLiveSync) {
        await this.stopLiveSync({ silent: true });
      }
      this.daemonPendingCount = 0;
      if (this.activeTaskName) {
        throw new Error(`Wait for ${this.activeTaskName} to finish before changing places.`);
      }
      if (this.autoSyncTimer) {
        clearTimeout(this.autoSyncTimer);
        this.autoSyncTimer = undefined;
      }
      this.packages.pausePendingSources();
      this.pendingAutoPaths.clear();
      await this.stopConsoleFollow();
      if (previousProjectRoot) {
        await terminateProcessesForOwner(projectProcessOwner(previousProjectRoot));
      }
      await this.stopBridgeDaemon();
      return resumeLiveSync;
    } catch (error) {
      await vscode.commands.executeCommand("renium.fileExplorer.cancelProjectSwitch");
      this.experienceChangeInProgress = false;
      throw error;
    }
  }

  private async finishExperienceChange(experienceRoot: string, alias: string): Promise<void> {
    const active = resolveExperiencePlaceByAlias(experienceRoot, alias);
    setActiveExperiencePlace(experienceRoot, alias);
    this.configuredProjectRoot = active.projectRoot;
    fs.mkdirSync(active.projectRoot, { recursive: true });
    this.daemonPendingCount = 0;
    this.resetProjectScopedCaches();
    await this.configureLuauSourcemapForEditor(vscode.window.activeTextEditor);
    await vscode.commands.executeCommand("renium.fileExplorer.switchProject");
    this.ensureAgentInstructions(experienceRoot);
    this.packages.notifyLinksChanged();
    this.updateStatusBar();
    if (this.bridgeServeRequested && !this.isBridgeDaemonRunning()) {
      await this.serve({ silent: true, bestEffort: true });
    }
    await this.persistActiveExperiencePlace(experienceRoot, alias);
    this.experienceChangeInProgress = false;
    this.packages.resumePendingSources(
      active.projectRoot,
      this.experienceGeneration,
    );
  }

  private async activateExperiencePlace(experienceRoot: string, alias: string): Promise<void> {
    resolveExperiencePlaceByAlias(experienceRoot, alias);
    const snapshot = this.captureExperienceChange(experienceRoot);
    const resumeLiveSync = await this.prepareExperienceChange();
    try {
      await this.finishExperienceChange(experienceRoot, alias);
    } catch (error) {
      await this.rollbackExperienceChange(experienceRoot, snapshot, resumeLiveSync);
      throw error;
    }
    if (resumeLiveSync) {
      await this.startLiveSync({ silent: true, bestEffort: true });
    }
  }

  private async renameWorkspacePath(source: string, target: string): Promise<void> {
    const edit = new vscode.WorkspaceEdit();
    edit.renameFile(vscode.Uri.file(source), vscode.Uri.file(target), {
      overwrite: false,
      ignoreIfExists: false,
    });
    if (!(await vscode.workspace.applyEdit(edit))) {
      throw new Error(`Could not move ${source} to ${target}.`);
    }
  }

  private configuredLogLevel(): ReniumLogLevel {
    return this.configResolver.configuredLogLevel(this.studioRuntimeSettings);
  }

  private readonly declinedInitRoots = new Set<string>();

  private async offerProjectInit(projectRoot: string): Promise<boolean> {
    if (this.declinedInitRoots.has(projectRoot)) {
      return false;
    }
    const cliPath = this.tryGetConfig()?.cliPath;
    if (!cliPath || !fs.existsSync(cliPath)) {
      return false;
    }
    const choice = await vscode.window.showInformationMessage(
      `${projectRoot} has no Renium project yet. Initialize one here? This writes renium.project.jsonc, and guides for coding agents where one is installed.`,
      "Initialize",
      "Not now",
    );
    if (choice !== "Initialize") {
      this.declinedInitRoots.add(projectRoot);
      return false;
    }
    const { child, closed } = spawnTrackedProcess(cliPath, ["init"], projectRoot);
    let stderr = "";
    child.stderr.on("data", (chunk: Buffer | string) => {
      stderr += String(chunk);
    });
    child.stdout.on("data", () => undefined);
    await closed;
    if (child.exitCode !== 0) {
      void vscode.window.showErrorMessage(`Renium: rbx init failed: ${stderr.trim() || `exit ${child.exitCode}`}`);
      return false;
    }
    this.output.appendLine(`[renium] initialized a project in ${projectRoot}`);
    return true;
  }

  private outputLevel(message: string): Exclude<ReniumLogLevel, "off"> {
    const normalized = message.toLowerCase();
    if (normalized.includes("[trace]") || normalized.includes(" trace:")) {
      return "trace";
    }
    if (normalized.includes("[debug]") || normalized.includes(" debug:")) {
      return "debug";
    }
    if (normalized.includes("warning") || normalized.includes(" warn") || normalized.includes("conflict")) {
      return "warn";
    }
    if (normalized.includes(" failed") || normalized.includes(" error") || normalized.includes("rejected") || normalized.includes("could not")) {
      return "error";
    }
    return "info";
  }

  private shouldWriteOutput(level: Exclude<ReniumLogLevel, "off">): boolean {
    const minimum = this.configuredLogLevel();
    if (minimum === "off") {
      return false;
    }
    const rank: Record<Exclude<ReniumLogLevel, "off">, number> = {
      error: 0,
      warn: 1,
      info: 2,
      debug: 3,
      trace: 4,
    };
    return rank[level] <= rank[minimum];
  }

  public dispose(): void {
    this.collaboration.dispose();
    this.disposed = true;
    this.daemonFileSyncEnabled = false;
    this.daemonFileSyncError = undefined;
    if (this.daemonFileSyncRestartTimer) {
      clearTimeout(this.daemonFileSyncRestartTimer);
      this.daemonFileSyncRestartTimer = undefined;
    }
    if (this.daemonFileSyncStatusTimer) {
      clearTimeout(this.daemonFileSyncStatusTimer);
      this.daemonFileSyncStatusTimer = undefined;
    }
    if (this.autoSyncTimer) {
      clearTimeout(this.autoSyncTimer);
      this.autoSyncTimer = undefined;
    }
    if (this.updateCheckTimer) {
      clearTimeout(this.updateCheckTimer);
      this.updateCheckTimer = undefined;
    }
    this.packages.dispose();
    this.disposeLiveSyncRuntime();
    this.stopStudioActionPolling();
    void this.stopConsoleFollow({ releaseServe: false });
    void this.stopBridgeDaemon();

    this.statusItem.dispose();
    this.consoleOutput.dispose();
    this.output.dispose();
  }

  private isEditorLiveSyncActive(): boolean {
    const cfg = this.getConfig();
    return cfg.editorLiveSyncEnabled && this.editorLiveSyncRuntimeEnabled;
  }

  private canUseStudioPushPipeline(): boolean {
    if (this.isEditorLiveSyncActive()) {
      return true;
    }
    return this.bridgeServeRequested && this.isBridgeDaemonRunning();
  }

  private noteStudioPushSkipped(reason: string): void {
    this.output.appendLine(`[renium] Studio push skipped: ${reason}`);
  }

  public keepEditForStudio = (error: unknown): "skipped" => {
    if (!(error instanceof NoStudioError)) {
      throw error;
    }
    this.noteStudioPushSkipped(error.message);
    return "skipped";
  };

  public async openMenu(): Promise<void> {
    const cfg = this.getConfig();
    const liveSyncRunning = cfg.editorLiveSyncEnabled || this.editorLiveSyncRuntimeEnabled || this.liveSyncStartPromise !== undefined;
    const placeName = cfg.activePlace?.name ?? cfg.activePlaceAlias;
    const action = await pickMenuAction(placeName ? `Renium: ${placeName}` : "Renium", [
      menuSeparator("Sync"),
      ...(this.endConflictQuestion ? [{
        label: "$(question) Choose a Side for Live Sync",
        description: this.daemonFileSyncError,
        action: "startLive" as const,
      }] : []),
      {
        label: "$(cloud-download) Pull from Studio",
        description: "Replace project files with the current Studio place",
        action: "pullFromStudio",
      },
      {
        label: "$(cloud-upload) Push to Studio",
        description: "Replace the current Studio place with project files",
        action: "pushToStudio",
      },
      {
        label: liveSyncRunning ? "$(circle-slash) Stop Live Sync" : "$(broadcast) Start Live Sync",
        description: liveSyncRunning
          ? "Stop synchronizing new Studio and project changes"
          : "Keep Studio and project files synchronized in both directions",
        action: liveSyncRunning ? "stopLive" : "startLive",
      },
      {
        label: cfg.autoSyncOnSave ? "$(circle-slash) Disable Sync on Save" : "$(history) Enable Sync on Save",
        description: cfg.autoSyncOnSave
          ? "Stop sending saved file changes to Studio"
          : "Send saved file changes to Studio when Live Sync is off",
        action: "toggleAuto",
      },
      menuSeparator("Collaboration"),
      {
        label: this.collaboration.isActive() ? "$(broadcast) Collaboration Session" : "$(broadcast) Collaborate",
        description: this.collaboration.isActive()
          ? "Invite link, participants, leave"
          : "Share this project live or join an invite",
        action: "collab",
      },
      menuSeparator("Project"),
      {
        label: "$(list-tree) Places...",
        description: "Add, switch, rename, or reorder experience places",
        action: "managePlaces",
      },
      {
        label: "$(git-branch) Git",
        description: "Review changes and pull, commit, or push the project",
        action: "gitSync",
      },
      {
        label: "$(package) Packages & Links...",
        description: "Install packages and update linked content",
        action: "packagesAndLinks",
      },
      {
        label: "$(save) Build & Export...",
        description: "Build the project or write place and snapshot files",
        action: "buildAndExport",
      },
      menuSeparator("Tools"),
      {
        label: "$(radio-tower) Studio Tools...",
        description: "Manage the Studio connection, console, and plugin",
        action: "studioTools",
      },
      {
        label: "$(tools) Settings & Diagnostics...",
        description: "Configure or diagnose Renium and open help or logs",
        action: "settingsAndDiagnostics",
      },
      {
        label: "$(versions) Check for Updates",
        description: "Check for and install a newer Renium version",
        action: "update",
      },
    ]);

    switch (action) {
      case "pullFromStudio":
        await this.pullFromStudio();
        return;
      case "pushToStudio":
        await this.pushToStudio();
        return;
      case "managePlaces":
        await this.managePlaces();
        return;
      case "collab":
        await this.collaboration.menu();
        return;
      case "startLive":
        await this.startLiveSync();
        return;
      case "stopLive":
        await this.stopLiveSync();
        return;
      case "gitSync":
        await this.git.openGitSync();
        return;
      case "packagesAndLinks":
        await this.openPackagesAndLinks();
        return;
      case "buildAndExport":
        await this.openBuildAndExport();
        return;
      case "studioTools":
        await this.openStudioTools();
        return;
      case "settingsAndDiagnostics":
        await this.openProjectTools();
        return;
      case "update":
        await this.checkForUpdates();
        return;
      case "toggleAuto":
        await this.toggleAutoSyncOnSave();
        return;
      default:
        return;
    }
  }

  private async openPackagesAndLinks(): Promise<void> {
    switch (await pickMenuAction("Renium: Packages & Links", [
      {
        label: "$(package) Sync Wally Packages",
        description: "Install dependencies and update their package instances",
        action: "wally",
      },
      {
        label: "$(link) Sync Links",
        description: "Update linked targets from their sources",
        action: "syncLinks",
      },
      {
        label: "$(add) Add Link...",
        description: "Reuse a local, Git, or Wally source elsewhere in the project",
        action: "addLink",
      },
    ])) {
      case "wally":
        await this.packages.syncWallyPackages();
        return;
      case "syncLinks":
        await this.packages.linkApply();
        return;
      case "addLink":
        await this.packages.addLinkInteractive();
        return;
    }
  }

  private async openBuildAndExport(): Promise<void> {
    switch (await pickMenuAction("Renium: Build & Export", [
      {
        label: "$(package) Build Project",
        description: "Build the outputs configured for the active place",
        action: "build",
      },
      {
        label: "$(cloud-upload) Publish Place...",
        description: "Publish from Studio or build and upload with Open Cloud",
        action: "publish",
      },
      {
        label: "$(save) Export Place File...",
        description: "Write a standalone .rbxl or .rbxlx file from project files",
        action: "placeFile",
      },
    ])) {
      case "build":
        await this.buildProject();
        return;
      case "publish":
        await this.publishPlace();
        return;
      case "placeFile":
        await this.exportGameFile();
        return;
    }
  }

  private async openStudioTools(): Promise<void> {
    const cfg = this.getConfig();
    const liveSyncRunning = cfg.editorLiveSyncEnabled || this.editorLiveSyncRuntimeEnabled || this.liveSyncStartPromise !== undefined;
    const serving = this.bridgeServeRequested && this.isBridgeDaemonRunning();
    const items: Array<ActionMenuItem | vscode.QuickPickItem> = [menuSeparator("Studio")];
    if (!liveSyncRunning) {
      items.push({
        label: serving ? "$(debug-disconnect) Stop Studio Connection" : "$(radio-tower) Start Studio Connection",
        description: serving
          ? "Stop accepting connections from the Studio plugin"
          : "Allow the Studio plugin to connect to this project",
        action: serving ? "stopConnection" : "startConnection",
      });
    }
    items.push(
      {
        label: this.consoleFollowRunning ? "$(debug-pause) Pause Studio Console" : "$(terminal) Follow Studio Console",
        description: this.consoleFollowRunning
          ? "Stop streaming new Studio output"
          : "Stream Studio output into the editor",
        action: "console",
      },
      {
        label: "$(unmute) Studio Audio",
        description: "Mute, unmute, or mute automatically when Studio is unfocused",
        action: "audio",
      },
      menuSeparator("Plugin"),
      {
        label: "$(cloud-download) Install or Update Studio Plugin",
        description: "Install this Renium version in Roblox Studio",
        action: "install",
      },
      {
        label: "$(tools) Repair Studio Plugin",
        description: "Reinstall the matching plugin if setup is damaged",
        action: "repair",
      },
      {
        label: "$(trash) Uninstall Studio Plugin...",
        description: "Remove Renium from Roblox Studio",
        action: "uninstall",
      },
    );
    switch (await pickMenuAction("Renium: Studio Tools", items)) {
      case "startConnection":
        await this.serve();
        return;
      case "stopConnection":
        await this.stopServe();
        return;
      case "console":
        await this.followStudioConsole();
        return;
      case "audio":
        await this.studioAudio();
        return;
      case "install":
        await this.installStudioPlugin();
        return;
      case "repair":
        await this.repairInstallation();
        return;
      case "uninstall":
        await this.uninstallStudioPlugin();
        return;
    }
  }

  public async studioAudio(): Promise<void> {
    const scope = await pickMenuAction("Renium: Studio Audio", [
      { label: "All Studio Windows", description: "Persistent default, including newly opened windows", action: "global" },
      { label: "Selected Window", description: "Override until this window closes or the global mode changes", action: "window" },
    ]);
    if (!scope) { return; }
    const global = scope === "global";
    const action = await pickMenuAction(`Renium: Studio Audio (${global ? "all windows" : "selected window"})`, [
      { label: "Mute", action: "mute" },
      { label: global ? "Restore Audio" : "Unmute", description: global ? "Restore prior mute states and disable global control" : undefined, action: "unmute" },
      { label: "Mute While Unfocused", description: global ? "Unmute on focus; remember for current and future Studio windows" : "Unmute on focus; lasts until Studio closes", action: "auto" },
      { label: "Turn Off Audio Control", description: "Restore only Renium's mute changes", action: "off" },
    ]);
    if (!action) { return; }
    try {
      if (global) {
        await this.applyGlobalStudioAudio(action);
      } else {
        const cfg = this.getConfig();
        const result = await this.runAutomationOperation(cfg.cliPath, cfg, "audio", AUTOMATION_OP.studioAudio, { action });
        if (result.code !== 0) { throw commandFailure(result, "Studio setting"); }
      }
      void vscode.window.showInformationMessage(`Studio audio (${global ? "all windows" : "selected window"}): ${action === "auto" ? "mute while unfocused" : action}.`);
    } catch (error) {
      void vscode.window.showErrorMessage(`Studio audio: ${error instanceof Error ? error.message : String(error)}`);
    }
  }

  public async applyGlobalStudioAudio(mode: string): Promise<void> {
    const result = await this.runCommand(this.updateCli(), ["audio", mode, "--global"],
      this.context.extensionPath, "audio", 2, { quietLog: true, timeoutMs: 15000 });
    if (result.code !== 0) { throw commandFailure(result, "Studio setting"); }
  }

  public async applyGlobalStudioFps(mode: string): Promise<void> {
    const result = await this.runCommand(this.updateCli(), ["fps", mode, "--global"],
      this.context.extensionPath, "fps", 2, { quietLog: true, timeoutMs: 15000 });
    if (result.code !== 0) { throw commandFailure(result, "Studio setting"); }
  }

  private async connectedStudioPlaces(): Promise<ConnectedStudioPlace[]> {
    const cfg = this.getConfig();
    const waitSeconds = editorBridgeWaitSeconds(cfg);
    const result = await this.runAutomationOperation(
      cfg.cliPath,
      cfg,
      "current-place",
      AUTOMATION_OP.studios,
      { all: true, waitSeconds },
      { timeoutMs: waitSeconds * 1_000 + 1_000 },
    );
    if (result.code !== 0) {
      throw commandFailure(result, "Reading the connected Studio places");
    }
    const payload = result.result as { studios?: unknown } | undefined;
    const clients = (Array.isArray(payload?.studios) ? payload.studios : [])
      .map((value): ConnectedStudioPlace | undefined => {
        const client = recordValue(value) as BridgeClientInfo | undefined;
        if (!client) {
          return undefined;
        }
        const placeId = Number(client.placeId);
        const gameId = Number(client.gameId);
        const placeName = typeof client.placeName === "string" ? client.placeName.trim() : "";
        if (
          String(client.role ?? "").toLowerCase() !== "edit" ||
          !Number.isSafeInteger(placeId) ||
          placeId < 0 ||
          !placeName
        ) {
          return undefined;
        }
        return {
          runtimeId: typeof client.runtimeId === "string" ? client.runtimeId : undefined,
          placeId,
          gameId: Number.isSafeInteger(gameId) && gameId >= 0 ? gameId : undefined,
          placeName,
        };
      })
      .filter((value): value is ConnectedStudioPlace => value !== undefined);
    const unique = Array.from(new Map(
      clients.map((client) => [
        client.runtimeId || `${client.gameId}:${client.placeId}:${client.placeName}`,
        client,
      ]),
    ).values());
    return unique;
  }

  private async currentStudioPlace(
    connected?: ConnectedStudioPlace[],
  ): Promise<ConnectedStudioPlace | undefined> {
    const unique = connected ?? await this.connectedStudioPlaces();
    if (unique.length === 0) {
      void vscode.window.showErrorMessage("No Studio place is connected. Open the place in Studio, then try again.");
      return undefined;
    }
    const resolved = await Promise.all(unique.map(async (client) => ({
      ...client,
      placeName: await this.publishedPlaceName(client.placeId) ?? client.placeName,
    })));
    if (resolved.length === 1) {
      return resolved[0];
    }
    const picked = await vscode.window.showQuickPick(
      resolved.map((client) => ({
        label: client.placeName,
        description: client.placeId && client.gameId
          ? `PlaceId ${client.placeId}, GameId ${client.gameId}`
          : "Unpublished place",
        client,
      })),
      {
        title: "Choose Studio Place",
        placeHolder: "Choose the Studio place to use",
      },
    );
    return picked?.client;
  }

  private async robloxJson(url: string, label: string): Promise<unknown> {
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 1_000);
    try {
      const response = await fetch(url, { signal: controller.signal });
      return response.ok ? await response.json() : undefined;
    } catch (error) {
      this.output.appendLine(
        `[renium] ${label} failed: ${error instanceof Error ? error.message : String(error)}`,
      );
      return undefined;
    } finally {
      clearTimeout(timeout);
    }
  }

  private async publishedPlaceName(placeId: number): Promise<string | undefined> {
    if (placeId <= 0) {
      return undefined;
    }
    const cached = this.publishedPlaceNames.get(placeId);
    if (cached) {
      return cached;
    }
    const raw = await this.robloxJson(
      `https://economy.roblox.com/v2/assets/${placeId}/details`,
      `Place name lookup for ${placeId}`,
    );
    const details = recordValue(raw);
    if (!details) {
      return undefined;
    }
    if (
      Number(details.AssetId) !== placeId ||
      Number(details.AssetTypeId) !== 9 ||
      typeof details.Name !== "string"
    ) {
      return undefined;
    }
    const name = details.Name.trim();
    if (!name) {
      return undefined;
    }
    this.publishedPlaceNames.set(placeId, name);
    return name;
  }

  private async publishedRootPlaceId(gameId: number): Promise<number | undefined> {
    if (gameId <= 0) {
      return undefined;
    }
    const cached = this.publishedRootPlaceIds.get(gameId);
    if (cached) {
      return cached;
    }
    const raw = await this.robloxJson(
      `https://games.roblox.com/v1/games?universeIds=${gameId}`,
      `Starting place lookup for ${gameId}`,
    );
    const data = recordValue(raw)?.data;
    if (!Array.isArray(data)) {
      return undefined;
    }
    const gameDetails = data.map(recordValue).find((value) => Number(value?.id) === gameId);
    if (!gameDetails) {
      return undefined;
    }
    const rootPlaceId = Number(gameDetails.rootPlaceId);
    if (!Number.isSafeInteger(rootPlaceId) || rootPlaceId <= 0) {
      return undefined;
    }
    this.publishedRootPlaceIds.set(gameId, rootPlaceId);
    return rootPlaceId;
  }

  public async addCurrentPlace(connectedPlace?: ConnectedStudioPlace): Promise<void> {
    let shouldSync = false;
    let resumeLiveSync = false;
    try {
      const current = connectedPlace
        ? {
          ...connectedPlace,
          placeName: await this.publishedPlaceName(connectedPlace.placeId) ?? connectedPlace.placeName,
        }
        : await this.currentStudioPlace();
      if (!current) {
        return;
      }
      if (current.gameId === undefined) {
        void vscode.window.showErrorMessage(
          "The connected Studio plugin did not report GameId. Install the current plugin and try again.",
        );
        return;
      }
      const cfg = this.getConfig();
      const experienceRoot = cfg.experienceRoot;
      this.ensureAgentInstructions(experienceRoot);
      let manifest = readExperienceManifest(experienceRoot);
      const firstPlace = manifest === undefined;
      if (manifest && manifest.gameId > 0 && current.gameId > 0 && manifest.gameId !== current.gameId) {
        await vscode.window.showErrorMessage(
          `This place belongs to GameId ${current.gameId}, but this project belongs to GameId ${manifest.gameId}.`,
          { modal: true },
        );
        return;
      }
      const currentPlaceId = current.placeId;
      const rootPlaceId = await this.publishedRootPlaceId(current.gameId);
      if (manifest && rootPlaceId) {
        const rootEntry = Object.entries(manifest.places)
          .find(([, place]) => place.placeId === rootPlaceId);
        if (rootEntry && manifest.startPlace !== rootEntry[0]) {
          manifest = {
            ...manifest,
            startPlace: rootEntry[0],
          };
          writeExperienceManifest(experienceRoot, manifest);
        }
      }
      const existing = manifest
        ? Object.entries(manifest.places).find(([, place]) =>
          currentPlaceId > 0
            ? place.placeId === currentPlaceId
            : place.placeId === 0 && place.name === current.placeName)
        : undefined;
      if (existing && manifest) {
        const [existingAlias, existingPlace] = existing;
        const correctedAlias = normalizePublishedPlaceName(current.placeName, currentPlaceId);
        const generatedFromOldName =
          existingAlias === normalizePublishedPlaceName(existingPlace.name, currentPlaceId);
        if (
          currentPlaceId > 0 &&
          generatedFromOldName &&
          correctedAlias !== existingAlias &&
          !manifest?.places[correctedAlias] &&
          !fs.existsSync(path.join(experienceRoot, "places", correctedAlias))
        ) {
          await this.renameExperiencePlace(
            experienceRoot,
            {
              alias: existingAlias,
              manifest,
              place: existingPlace,
            },
            correctedAlias,
            current.placeName,
          );
          void vscode.window.showInformationMessage(
            `Updated ${existingAlias} to ${correctedAlias} using the published place name.`,
          );
          return;
        }
        if (existingPlace.name !== current.placeName) {
          manifest.places[existingAlias] = {
            ...existingPlace,
            name: current.placeName,
          };
          writeExperienceManifest(experienceRoot, manifest);
        }
        await this.activateExperiencePlace(experienceRoot, existingAlias);
        void vscode.window.showInformationMessage(`Switched to ${existingAlias}.`);
        return;
      }
      const alias = uniquePlaceAlias(
        experienceRoot,
        manifest,
        current.placeName,
        currentPlaceId,
      );
      const originalManifest = manifest;
      manifest = manifest
        ? {
          ...manifest,
          placeOrder: [...manifest.placeOrder],
          places: { ...manifest.places },
        }
        : {
          version: 2,
          gameId: current.gameId,
          startPlace: alias,
          placeOrder: [],
          places: {},
        };
      if (manifest.gameId === 0 && current.gameId > 0) {
        manifest.gameId = current.gameId;
      }
      const placeRoot = path.posix.join("places", alias);
      manifest.places[alias] = {
        placeId: currentPlaceId,
        name: current.placeName,
        root: placeRoot,
      };
      if (currentPlaceId > 0) {
        manifest.placeOrder.push(currentPlaceId);
      }
      if (rootPlaceId === currentPlaceId) {
        manifest.startPlace = alias;
      }
      const absolutePlaceRoot = resolveExperiencePlaceRoot(experienceRoot, placeRoot);
      const createdPlaceRoot = !fs.existsSync(absolutePlaceRoot);
      const migratedPaths: Array<{ source: string; target: string }> = [];
      const experienceSnapshot = this.captureExperienceChange(experienceRoot);
      resumeLiveSync = await this.prepareExperienceChange();
      try {
        fs.mkdirSync(absolutePlaceRoot, { recursive: true });
        if (firstPlace) {
          for (const name of reniumPlaceProjectPaths(experienceRoot)) {
            const source = path.join(experienceRoot, name);
            const target = path.join(absolutePlaceRoot, name);
            if (!fs.existsSync(source)) {
              continue;
            }
            await this.renameWorkspacePath(source, target);
            migratedPaths.push({ source, target });
          }
        }
        writeExperienceManifest(experienceRoot, manifest);
        await this.finishExperienceChange(experienceRoot, alias);
      } catch (error) {
        for (const migrated of migratedPaths.reverse()) {
          if (!fs.existsSync(migrated.target) || fs.existsSync(migrated.source)) {
            continue;
          }
          try {
            await this.renameWorkspacePath(migrated.target, migrated.source);
          } catch (rollbackError) {
            this.output.appendLine(
              `[renium] place migration rollback failed: ${rollbackError instanceof Error ? rollbackError.message : String(rollbackError)}`,
            );
          }
        }
        if (createdPlaceRoot && fs.existsSync(absolutePlaceRoot)) {
          try {
            fs.rmdirSync(absolutePlaceRoot);
          } catch (cleanupError) {
            this.output.appendLine(
              `[renium] place folder cleanup failed: ${cleanupError instanceof Error ? cleanupError.message : String(cleanupError)}`,
            );
          }
        }
        if (originalManifest) {
          writeExperienceManifest(experienceRoot, originalManifest);
        } else {
          fs.rmSync(path.join(experienceRoot, "renium.experience.json"), { force: true });
        }
        await this.rollbackExperienceChange(experienceRoot, experienceSnapshot, resumeLiveSync);
        throw error;
      }
      void vscode.window.showInformationMessage(
        `Added ${current.placeName} as ${alias}. Starting its first pull from Studio.`,
      );
      shouldSync = true;
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.output.appendLine(`[renium] add current place failed: ${message}`);
      void vscode.window.showErrorMessage(`Could not add the current place. ${message}`);
      return;
    }
    if (shouldSync) {
      try {
        await this.syncActivePlace();
      } finally {
        if (resumeLiveSync) {
          await this.startLiveSync({ silent: true, bestEffort: true });
        }
      }
    }
  }

  public async managePlaces(): Promise<void> {
    try {
      const cfg = this.getConfig();
      const active = resolveActiveExperiencePlace(cfg.experienceRoot);
      const items: ActionMenuItem[] = [
        {
          label: "$(add) Add Connected Place",
          description: "Add the current Studio place to this experience",
          action: "addCurrentPlace",
        },
      ];
      if (active) {
        items.push(
          {
            label: "$(arrow-swap) Switch Place...",
            description: "Choose which experience place is active",
            action: "switchPlace",
          },
          {
            label: "$(edit) Rename Place...",
            description: "Rename the active place and its project folder",
            action: "renamePlace",
          },
          {
            label: "$(list-ordered) Reorder Places...",
            description: "Change the order in which places appear",
            action: "reorderPlaces",
          },
        );
      }
      const picked = await vscode.window.showQuickPick(items, {
        title: "Renium: Places",
        placeHolder: "Choose an action",
      });
      if (!picked) {
        return;
      }
      switch (picked.action) {
        case "addCurrentPlace":
          await this.addCurrentPlace();
          return;
        case "switchPlace":
          await this.switchPlace();
          return;
        case "renamePlace":
          await this.renamePlace();
          return;
        case "reorderPlaces":
          await this.reorderPlaces();
          return;
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.output.appendLine(`[renium] manage places failed: ${message}`);
      void vscode.window.showErrorMessage(`Could not manage places. ${message}`);
    }
  }

  public async switchPlace(): Promise<void> {
    try {
      const cfg = this.getConfig();
      const manifest = readExperienceManifest(cfg.experienceRoot);
      if (!manifest) {
        void vscode.window.showInformationMessage("Add the current Studio place first.");
        return;
      }
      const rootPlaceId = await this.publishedRootPlaceId(manifest.gameId);
      const currentAlias = resolveActiveExperiencePlace(cfg.experienceRoot)?.alias;
      const picked = await vscode.window.showQuickPick(
        experiencePlaceAliasesInOrder(manifest)
          .map((alias) => {
            const place = manifest.places[alias];
            const startingPlace = rootPlaceId
              ? place.placeId === rootPlaceId
              : alias === manifest.startPlace;
            const status = [
              startingPlace ? "Starting place" : "",
              alias === currentAlias ? "Current" : "",
              place.name,
            ].filter(Boolean);
            return {
              label: alias,
              description: status.join(" | "),
              detail: place.placeId > 0 ? `PlaceId ${place.placeId}` : "Unpublished place",
              alias,
            };
          }),
        {
          title: "Switch Place",
          placeHolder: currentAlias ? `Current: ${currentAlias}` : "Choose a place",
        },
      );
      if (!picked || picked.alias === currentAlias) {
        return;
      }
      await this.activateExperiencePlace(cfg.experienceRoot, picked.alias);
      void vscode.window.showInformationMessage(`Switched to ${picked.alias}.`);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.output.appendLine(`[renium] switch place failed: ${message}`);
      void vscode.window.showErrorMessage(`Could not switch places. ${message}`);
    }
  }

  public async reorderPlaces(): Promise<void> {
    try {
      const cfg = this.getConfig();
      const initialManifest = readExperienceManifest(cfg.experienceRoot);
      if (!initialManifest) {
        void vscode.window.showInformationMessage("Add the current Studio place first.");
        return;
      }
      let manifest: ExperienceManifest = initialManifest;
      if (manifest.placeOrder.length < 2) {
        void vscode.window.showInformationMessage("Add another published place before changing the order.");
        return;
      }
      while (true) {
        const activeAlias = resolveActiveExperiencePlace(cfg.experienceRoot)?.alias;
        const orderedAliases = experiencePlaceAliasesInOrder(manifest)
          .filter((alias) => manifest.places[alias].placeId > 0);
        const selected = await vscode.window.showQuickPick(
          orderedAliases.map((alias, index) => {
            const place = manifest.places[alias];
            const status = [
              alias === manifest.startPlace ? "Starting place" : "",
              alias === activeAlias ? "Current" : "",
              place.name,
            ].filter(Boolean);
            return {
              label: `${index + 1}. ${alias}`,
              description: status.join(" | "),
              detail: place.placeId > 0 ? `PlaceId ${place.placeId}` : "Unpublished place",
              alias,
            };
          }),
          {
            title: "Reorder Places",
            placeHolder: "Choose a place to move; press Escape when finished",
          },
        );
        if (!selected) {
          return;
        }
        const currentIndex = orderedAliases.indexOf(selected.alias);
        const destination = await vscode.window.showQuickPick(
          orderedAliases.map((alias, index) => ({
            label: `Position ${index + 1}`,
            description: index === currentIndex ? "Current position" : `Currently ${alias}`,
            index,
          })),
          {
            title: `Move ${selected.alias}`,
            placeHolder: "Choose its new position",
          },
        );
        if (!destination) {
          return;
        }
        if (destination.index === currentIndex) {
          continue;
        }
        const placeOrder: number[] = [...manifest.placeOrder];
        placeOrder.splice(currentIndex, 1);
        placeOrder.splice(destination.index, 0, manifest.places[selected.alias].placeId);
        manifest = {
          ...manifest,
          placeOrder,
        };
        writeExperienceManifest(cfg.experienceRoot, manifest);
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.output.appendLine(`[renium] reorder places failed: ${message}`);
      void vscode.window.showErrorMessage(`Could not reorder places. ${message}`);
    }
  }

  public async renamePlace(): Promise<void> {
    try {
      const cfg = this.getConfig();
      const active = resolveActiveExperiencePlace(cfg.experienceRoot);
      if (!active) {
        void vscode.window.showInformationMessage("Add the current Studio place first.");
        return;
      }
      const input = await vscode.window.showInputBox({
        title: "Rename Current Place Alias",
        prompt: `Rename ${active.alias}. This does not rename the place in Roblox.`,
        value: active.alias,
        validateInput: (value) =>
          /[a-z0-9]/i.test(value)
            ? undefined
            : "Use at least one English letter or number.",
      });
      if (input === undefined) {
        return;
      }
      const alias = normalizePlaceAlias(input, active.place.placeId);
      if (alias === active.alias) {
        return;
      }
      if (active.manifest.places[alias]) {
        void vscode.window.showErrorMessage(`The alias '${alias}' already exists.`);
        return;
      }
      const nextRoot = path.posix.join("places", alias);
      const targetRoot = resolveExperiencePlaceRoot(cfg.experienceRoot, nextRoot);
      if (fs.existsSync(targetRoot)) {
        void vscode.window.showErrorMessage(`${targetRoot} already exists.`);
        return;
      }
      await this.renameExperiencePlace(cfg.experienceRoot, active, alias, active.place.name);
      void vscode.window.showInformationMessage(`Renamed ${active.alias} to ${alias}.`);
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.output.appendLine(`[renium] rename place failed: ${message}`);
      void vscode.window.showErrorMessage(`Could not rename the place alias. ${message}`);
    }
  }

  private async renameExperiencePlace(
    experienceRoot: string,
    active: {
      alias: string;
      manifest: ExperienceManifest;
      place: ExperiencePlace;
    },
    alias: string,
    placeName: string,
  ): Promise<void> {
    const nextRoot = path.posix.join("places", alias);
    const sourceRoot = resolveExperiencePlaceRoot(experienceRoot, active.place.root);
    const targetRoot = resolveExperiencePlaceRoot(experienceRoot, nextRoot);
    const experienceSnapshot = this.captureExperienceChange(experienceRoot);
    const resumeLiveSync = await this.prepareExperienceChange();
    const sourceExists = fs.existsSync(sourceRoot);
    const places = Object.fromEntries(
      Object.entries(active.manifest.places).map(([currentAlias, place]): [string, ExperiencePlace] =>
        currentAlias === active.alias
          ? [alias, { ...place, name: placeName, root: nextRoot }]
          : [currentAlias, place]),
    );
    const renamed: ExperienceManifest = {
      ...active.manifest,
      startPlace: active.manifest.startPlace === active.alias ? alias : active.manifest.startPlace,
      places,
    };
    let sourceMoved = false;
    let targetCreated = false;
    try {
      fs.mkdirSync(path.dirname(targetRoot), { recursive: true });
      if (sourceExists) {
        await this.renameWorkspacePath(sourceRoot, targetRoot);
        sourceMoved = true;
      } else {
        fs.mkdirSync(targetRoot);
        targetCreated = true;
      }
      writeExperienceManifest(experienceRoot, renamed);
      await this.finishExperienceChange(experienceRoot, alias);
    } catch (error) {
      try {
        if (sourceMoved && fs.existsSync(targetRoot) && !fs.existsSync(sourceRoot)) {
          await this.renameWorkspacePath(targetRoot, sourceRoot);
        } else if (targetCreated && fs.existsSync(targetRoot)) {
          fs.rmdirSync(targetRoot);
        }
      } catch (rollbackError) {
        const message = rollbackError instanceof Error ? rollbackError.message : String(rollbackError);
        this.output.appendLine(`[renium] place rename rollback failed: ${message}`);
      }
      try {
        writeExperienceManifest(experienceRoot, active.manifest);
      } catch (rollbackError) {
        const message = rollbackError instanceof Error ? rollbackError.message : String(rollbackError);
        this.output.appendLine(`[renium] place manifest rollback failed: ${message}`);
      }
      await this.rollbackExperienceChange(experienceRoot, experienceSnapshot, resumeLiveSync);
      throw error;
    }
    if (resumeLiveSync) {
      await this.startLiveSync({ silent: true, bestEffort: true });
    }
  }

  public async installStudioPlugin(): Promise<void> {
    const assetName = "Renium.rbxm";
    await vscode.window.withProgress(
      { location: vscode.ProgressLocation.Notification, title: "Installing Studio plugin..." },
      async () => {
        const workspaceRoot = pickWorkspaceRoot();
        const localBundles = [
          this.context.asAbsolutePath(path.join("assets", assetName)),
          ...(workspaceRoot ? [path.join(workspaceRoot, "tools", "plugin_ws_bridge", assetName)] : []),
        ];
        const sourcePath = localBundles.find((localBundle) => {
          if (!fs.existsSync(localBundle)) {
            return false;
          }
          const candidateBytes = fs.readFileSync(localBundle);
          if (isRobloxModel(candidateBytes)) {
            return true;
          }
          this.output.appendLine(`[plugin-install] ignored invalid bundled model: ${localBundle}`);
          return false;
        });
        const cfg = this.getConfig();
        const result = await this.runCommand(
          cfg.cliPath,
          sourcePath ? ["setup", "--file", sourcePath] : ["setup"],
          cfg.projectRoot,
          "Studio plugin setup",
          cfg.progressHeartbeatSeconds,
        );
        if (result.code !== 0) {
          void vscode.window.showErrorMessage(
            `Studio plugin setup failed. ${commandFailure(result, "Setup").message}`,
          );
          return;
        }
        this.output.appendLine(`[plugin-install] ${sourcePath ?? "downloaded by Renium"}`);
        void vscode.window.showInformationMessage(
          "Studio plugin installed. Restart Roblox Studio to load it.",
        );
      },
    );
  }

  private async prepareExplicitSync(): Promise<boolean> {
    const cfg = this.getConfig();
    this.ensureAgentInstructions(cfg.experienceRoot);
    await this.configureLuauSourcemapForEditor(vscode.window.activeTextEditor);
    const manifest = readExperienceManifest(cfg.experienceRoot);
    if (!manifest && !hasSinglePlaceProject(cfg.experienceRoot)) {
      await this.addCurrentPlace();
      return false;
    }
    if (manifest) {
      const connected = await this.connectedStudioPlaces();
      const current = connected.length === 1
        ? connected[0]
        : await this.currentStudioPlace(connected);
      if (!current) {
        return false;
      }
      const matching = Object.entries(manifest.places).find(([, place]) =>
        current.placeId > 0
          ? place.placeId === current.placeId
          : place.placeId === 0 && place.name === current.placeName);
      if (!matching) {
        await this.addCurrentPlace(current);
        return false;
      }
      if (matching[0] !== cfg.activePlaceAlias) {
        await this.activateExperiencePlace(cfg.experienceRoot, matching[0]);
      }
    }
    return true;
  }

  public async pullFromStudio(): Promise<void> {
    if (await this.prepareExplicitSync()) {
      await this.syncActivePlace("studio");
    }
  }

  public async pushToStudio(): Promise<void> {
    if (await this.prepareExplicitSync()) {
      await this.syncActivePlace("editor");
    }
  }

  public async openProjectTools(): Promise<void> {
    switch (await pickMenuAction("Renium: Settings & Diagnostics", [
      menuSeparator("Project"),
      {
        label: "$(check) Diagnose Project",
        description: "Check project files, required tools, and Studio integration",
        action: "doctor",
      },
      {
        label: "$(json) Open Project Configuration",
        description: "Edit settings for the active place",
        action: "config",
      },
      menuSeparator("Help"),
      {
        label: "$(book) Show CLI Documentation",
        description: "Read the Renium guides",
        action: "docs",
      },
      {
        label: "$(output) Show Output",
        description: "Open Renium extension logs",
        action: "output",
      },
    ])) {
      case "doctor":
        await this.runProjectDoctor();
        break;
      case "config":
        await this.openProjectConfiguration();
        break;
      case "docs":
        await this.openCliDocumentation();
        break;
      case "output":
        this.output.show(true);
        break;
    }
  }

  private projectManifestPath(cfg = this.getConfig()): string {
    const jsonc = path.join(cfg.projectRoot, "renium.project.jsonc");
    const json = path.join(cfg.projectRoot, "renium.project.json");
    return fs.existsSync(json) && !fs.existsSync(jsonc) ? json : jsonc;
  }

  private requireProjectManifest(cfg = this.getConfig()): string {
    const manifest = this.projectManifestPath(cfg);
    if (!fs.existsSync(manifest)) {
      throw new Error(`Project configuration not found: ${manifest}`);
    }
    return manifest;
  }

  private async runProjectCommand(
    taskName: string,
    cliCommand: string,
    args: string[],
  ): Promise<CommandRunResult | undefined> {
    let result: CommandRunResult | undefined;
    await this.enqueue(taskName, async () => {
      const cfg = this.getConfig();
      const command = cfg.cliPath;
      ensureFileExists(command);
      this.output.show(false);
      this.output.appendLine(`[renium] ${taskName}: ${command} ${renderCommandArgs(args)}`);
      result = await this.runCommand(
        command,
        args,
        cfg.projectRoot,
        taskName,
        cfg.progressHeartbeatSeconds,
      );
      if (result.code !== 0) {
        throw commandFailure(result, cliCommand);
      }
    });
    return result;
  }

  public async runProjectDoctor(): Promise<void> {
    const cfg = this.getConfig();
    await this.runProjectCommand("Project diagnosis", "doctor", [
      "doctor",
      "--root",
      cfg.projectRoot,
    ]);
  }

  public async buildProject(): Promise<void> {
    const cfg = this.getConfig();
    const manifest = this.requireProjectManifest(cfg);
    await this.runProjectCommand("Project build", "build", [
      "build",
      "--project",
      manifest,
      ...(goesByRojoProject(cfg.projectRoot) ? [] : ["--sourcemap"]),
    ]);
  }

  public async openProjectConfiguration(): Promise<void> {
    const cfg = this.getConfig();
    const manifest = this.requireProjectManifest(cfg);
    await vscode.window.showTextDocument(vscode.Uri.file(manifest), { preview: false });
  }

  public async publishPlace(): Promise<void> {
    const cfg = this.getConfig();
    const manifest = this.requireProjectManifest(cfg);
    const mode = await vscode.window.showQuickPick([
      { label: "Studio (default)", description: "Publish the selected Edit session using your Studio login", cloud: false },
      { label: "Open Cloud", description: "Build saved project files and upload using ROBLOX_API_KEY", cloud: true },
    ], { title: "Publish Place", placeHolder: "Choose the source to publish" });
    if (!mode) return;
    const args = ["publish", "--project", manifest, "--output-mode", "json"];
    if (mode.cloud) args.push("--open-cloud");
    const preview = await this.runProjectCommand("Publish preview", "publish", [...args, "--dry-run"]);
    const plan = recordValue(preview?.result);
    if (typeof plan?.gameId !== "number" || typeof plan.placeId !== "number") {
      throw new Error("Publish preview did not confirm a destination; nothing was published");
    }
    const answer = await vscode.window.showWarningMessage(
      `Publish place ${plan.placeId} in universe ${plan.gameId}?`,
      { modal: true, detail: `${mode.cloud ? "Saved project files" : "The current Studio Edit state"} will become the published version. This does not publish packages or restart running servers.` },
      "Publish",
    );
    if (answer !== "Publish") return;
    if (mode.cloud) {
      args.push("--universe", String(plan.gameId), "--place-id", String(plan.placeId));
    } else if (plan.method === "studioPublishAs") {
      args.push("--as", String(plan.placeId), "--universe", String(plan.gameId));
    } else {
      args.push("--place", `${plan.gameId}:${plan.placeId}`);
    }
    await this.runProjectCommand("Publish place", "publish", args);
  }

  public async openCliDocumentation(): Promise<void> {
    const folder = path.join(this.context.extensionPath, "resources");
    const topics = fs.readdirSync(path.join(folder, "RENIUM")).filter((name) => name.endsWith(".md"));
    const guides = ["RENIUM.md", ...topics.map((name) => path.join("RENIUM", name))].map((name) => {
      const file = path.join(folder, name);
      return { label: /^# (.+)$/m.exec(fs.readFileSync(file, "utf8"))?.[1] ?? name, description: path.parse(name).name, file };
    });
    const guide = await vscode.window.showQuickPick(guides, { title: "Renium Documentation", placeHolder: "Choose a guide", matchOnDescription: true });
    if (guide) {
      await vscode.commands.executeCommand("markdown.showPreview", vscode.Uri.file(guide.file));
    }
  }

  public async followStudioConsole(): Promise<void> {
    if (this.consoleFollowRunning) {
      await this.stopConsoleFollow();
      this.consoleOutput.appendLine("[Renium console paused]");
      this.consoleOutput.show(false);
      return;
    }
    const cfg = this.getConfig();
    const command = cfg.cliPath;
    ensureFileExists(command);
    const startedServe = !this.bridgeServeRequested;
    this.bridgeServeRequested = true;
    this.consoleFollowOwnsServe = startedServe;
    try {
      await this.automationClient.ensure(command, cfg);
    } catch (error) {
      if (startedServe) {
        this.bridgeServeRequested = false;
        this.consoleFollowOwnsServe = false;
        await this.stopBridgeDaemon();
      }
      throw error;
    }
    const generation = ++this.consoleFollowGeneration;
    this.consoleFollowRunning = true;
    this.consoleFollowError = undefined;
    this.consoleOutput.appendLine("[Renium console resumed]");
    this.consoleOutput.show(false);
    void this.pollStudioConsole(generation);
  }

  private async pollStudioConsole(generation: number): Promise<void> {
    if (
      !this.consoleFollowRunning ||
      generation !== this.consoleFollowGeneration ||
      !this.bridgeServeRequested ||
      this.consoleFollowInFlightGeneration === generation
    ) {
      return;
    }
    this.consoleFollowInFlightGeneration = generation;
    let drainImmediately = false;
    try {
      const cfg = this.getConfig();
      const command = cfg.cliPath;
      const result = await this.runAutomationOperation(
        command,
        cfg,
        "console-follow",
        AUTOMATION_OP.console,
        {
          limit: 200,
          sinceSeq: this.consoleFollowSeq,
          fromOldest: this.consoleFollowFromOldest,
        },
        { quietWait: true, timeoutMs: 5000, poll: true },
      );
      if (
        !this.consoleFollowRunning
        || generation !== this.consoleFollowGeneration
        || !this.bridgeServeRequested
      ) {
        return;
      }
      if (result.code !== 0) {
        throw commandFailure(result, "Console request");
      }
      const value = recordValue(result.result);
      if (!value) {
        throw new Error("Console request returned an invalid result.");
      }
      const epoch = typeof value.epoch === "string" ? value.epoch : undefined;
      if (this.consoleFollowEpoch && epoch !== this.consoleFollowEpoch) {
        this.consoleFollowSeq = 0;
        this.consoleFollowFromOldest = true;
        this.consoleOutput.appendLine("[Studio console restarted]");
        drainImmediately = true;
      } else {
        const entries = Array.isArray(value.entries) ? value.entries : [];
        for (const entry of entries) {
          const row = recordValue(entry);
          if (row) {
            this.consoleOutput.appendLine(`[${String(row.type ?? row.level ?? "output")}] ${String(row.message ?? "")}`);
          }
        }
        const nextSeq = Number(value.nextSeq);
        if (Number.isFinite(nextSeq) && nextSeq >= 0) {
          this.consoleFollowSeq = Math.floor(nextSeq);
        }
        this.consoleFollowFromOldest = false;
        drainImmediately = value.hasMore === true;
        if (value.truncated === true) {
          this.consoleOutput.appendLine("[Studio console output was truncated before Renium could read it]");
        }
      }
      this.consoleFollowEpoch = epoch;
      this.consoleFollowError = undefined;
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      if (this.consoleFollowRunning && generation === this.consoleFollowGeneration && message !== this.consoleFollowError) {
        this.consoleFollowError = message;
        this.consoleOutput.appendLine(error instanceof NoStudioError
          ? "[Waiting for Studio: open the place of this project]"
          : `[Renium console error] ${message}`);
      }
    } finally {
      if (this.consoleFollowInFlightGeneration === generation) {
        this.consoleFollowInFlightGeneration = undefined;
      }
      if (
        this.consoleFollowRunning
        && generation === this.consoleFollowGeneration
        && this.bridgeServeRequested
      ) {
        this.consoleFollowTimer = setTimeout(() => {
          this.consoleFollowTimer = undefined;
          void this.pollStudioConsole(generation);
        }, drainImmediately ? 0 : this.consoleFollowError ? 1_000 : 250);
      }
    }
  }

  private async stopConsoleFollow(options: { releaseServe?: boolean } = {}): Promise<void> {
    this.consoleFollowRunning = false;
    this.consoleFollowGeneration += 1;
    if (this.consoleFollowTimer) {
      clearTimeout(this.consoleFollowTimer);
      this.consoleFollowTimer = undefined;
    }
    const ownedServe = this.consoleFollowOwnsServe;
    this.consoleFollowOwnsServe = false;
    if (
      options.releaseServe !== false
      && ownedServe
      && !this.editorLiveSyncRuntimeEnabled
      && !this.liveSyncStartPromise
      && !this.liveSyncStartupInProgress
    ) {
      this.bridgeServeRequested = false;
      this.stopStudioActionPolling();
      await this.stopBridgeDaemon();
      this.updateStatusBar();
    }
  }

  private updateCli(): string {
    const bundled = bundledReniumCliPath(this.context.extensionPath);
    if (fs.existsSync(bundled)) {
      return bundled;
    }
    const configured = this.tryGetConfig()?.cliPath;
    if (configured && fs.existsSync(configured)) {
      return configured;
    }
    throw new Error("The Renium updater is not installed.");
  }

  private currentEditorCli(): string {
    const appRoot = vscode.env.appRoot;
    const product = JSON.parse(fs.readFileSync(path.join(appRoot, "product.json"), "utf8")) as {
      applicationName: string;
      serverApplicationName: string;
    };
    // The server behind a remote folder brings its own Node and has another command.
    const server = ["node", "node.exe"].some((name) => fs.existsSync(path.join(appRoot, name)));
    const name = server ? product.serverApplicationName : product.applicationName;
    const fileNames = process.platform === "win32" ? [`${name}.cmd`, `${name}.exe`] : [name];
    // A Linux package keeps the command two folders above the program's files.
    const directories = [
      path.join(appRoot, "bin"),
      path.join(appRoot, "..", "..", "bin"),
      ...(process.env.PATH ?? "").split(path.delimiter).filter(Boolean),
    ];
    const found = directories
      .flatMap((directory) => fileNames.map((fileName) => path.join(directory, fileName)))
      .find((candidate) => fs.existsSync(candidate));
    if (!found) {
      throw new Error(`Renium cannot find the ${name} command that updates this extension.`);
    }
    return found;
  }

  private async readUpdateStatus(): Promise<ReniumUpdateStatus> {
    if (this.updateCheckPromise) {
      return this.updateCheckPromise;
    }
    this.updateCheckPromise = (async () => {
      const result = await this.runCommand(
        this.updateCli(),
        ["--output-mode", "json", "update", "check"],
        this.context.extensionPath,
        "update-check",
        2,
        { quietLog: true, timeoutMs: 30_000 },
      );
      if (result.code !== 0) {
        throw commandFailure(result, "Update check");
      }
      const status = parseCliJsonObject<ReniumUpdateStatus>(result.output);
      if (!status || status.signature !== "verified") {
        throw new Error("The release manifest signature could not be verified.");
      }
      return status;
    })();
    try {
      return await this.updateCheckPromise;
    } finally {
      this.updateCheckPromise = undefined;
    }
  }

  private async waitForDeferredUpdate(resultPath: string, version: string): Promise<void> {
    const deadline = Date.now() + 30_000;
    while (Date.now() < deadline) {
      if (fs.existsSync(resultPath)) {
        const result = JSON.parse(fs.readFileSync(resultPath, "utf8")) as {
          ok?: boolean;
          version?: string;
          error?: string;
          helper?: string;
        };
        if (result.version === version) {
          for (let attempt = 0; attempt < 20; attempt += 1) {
            try {
              if (result.helper && fs.existsSync(result.helper)) {
                fs.rmSync(result.helper);
              }
              fs.rmSync(resultPath);
              break;
            } catch {
              await new Promise((resolve) => setTimeout(resolve, 50));
            }
          }
          if (!result.ok) {
            throw new Error(result.error || `Renium ${version} could not be installed.`);
          }
          return;
        }
      }
      await new Promise((resolve) => setTimeout(resolve, 100));
    }
    throw new Error(`Renium ${version} did not finish installing within 30 seconds.`);
  }

  private async connectedLocalStudioCount(): Promise<number | undefined> {
    const cfg = this.tryGetConfig();
    if (!cfg || !this.isBridgeDaemonRunning()) {
      return 0;
    }
    const result = await this.runAutomationOperation(
      cfg.cliPath, cfg, "update-studios", AUTOMATION_OP.studios, {}, { quietWait: true, timeoutMs: 5_000 },
    ).catch(() => undefined);
    const clients = recordValue(result?.result)?.clients;
    if (!Array.isArray(clients)) {
      return undefined;
    }
    return (clients as BridgeClientInfo[]).filter((client) =>
      client.role === "edit"
      && (Boolean(client.localFile) || !(Number(client.gameId) > 0 && Number(client.placeId) > 0))
    ).length;
  }

  private async chooseLocalPlaceUpdateBehavior(): Promise<{
    behavior: Exclude<LocalPlaceUpdateBehavior, "ask">;
    localCount?: number;
  } | undefined> {
    const configured = vscode.workspace.getConfiguration("renium")
      .get<LocalPlaceUpdateBehavior>("localPlaceUpdateBehavior", "ask");
    const localCount = await this.connectedLocalStudioCount();
    if (localCount === 0) {
      return { behavior: "leaveOpen", localCount };
    }
    if (configured !== "ask") {
      return { behavior: configured, localCount };
    }
    const count = localCount === undefined ? "A connected local Studio place may be open" :
      `${localCount} connected local Studio place${localCount === 1 ? " is" : "s are"} open`;
    const choice = await vscode.window.showWarningMessage(
      `${count}. What should Renium do while updating the Studio plugin?`,
      "Leave Open",
      "Save and Close",
      "Terminate Without Saving",
    );
    const behavior = choice === "Leave Open" ? "leaveOpen" :
      choice === "Save and Close" ? "saveAndClose" :
        choice === "Terminate Without Saving" ? "terminate" : undefined;
    if (!behavior) {
      return undefined;
    }
    const remember = await vscode.window.showInformationMessage(
      "Use this choice automatically for future Renium updates?",
      "Always",
      "Just Once",
    );
    if (remember === "Always") {
      await vscode.workspace.getConfiguration("renium").update(
        "localPlaceUpdateBehavior",
        behavior,
        vscode.ConfigurationTarget.Global,
      );
    }
    return { behavior, localCount };
  }

  private async installUpdate(status: ReniumUpdateStatus, requestedByStudio = false): Promise<void> {
    if (this.updateInstallPromise) {
      return this.updateInstallPromise;
    }
    const version = status.latestVersion;
    if (!version || (!status.updateAvailable && !requestedByStudio)) {
      vscode.window.showInformationMessage("Renium is up to date.");
      return;
    }
    const localPlaces = await this.chooseLocalPlaceUpdateBehavior();
    if (!localPlaces) {
      return;
    }
    this.updateInstallPromise = Promise.resolve(vscode.window.withProgress({
      location: vscode.ProgressLocation.Notification,
      title: `Installing Renium ${version}`,
    }, async () => {
      await this.stopConsoleFollow();
      await this.disposeLiveSyncRuntime();
      this.bridgeServeRequested = false;
      this.stopStudioActionPolling();
      const result = await this.runCommand(
        this.updateCli(),
        [
          "--output-mode", "json",
          "update", "apply",
          "--extension-root", path.dirname(this.context.extensionPath),
          "--editor-cli", this.currentEditorCli(),
          "--local-places", localPlaces.behavior === "leaveOpen" ? "leave-open" :
            localPlaces.behavior === "saveAndClose" ? "save-and-close" : "terminate",
        ],
        this.context.extensionPath,
        "update-apply",
        2,
        { quietLog: true, timeoutMs: 5 * 60 * 1000 },
      );
      if (result.code !== 0) {
        throw commandFailure(result, "Update installation");
      }
      const applied = parseCliJsonObject<{ resultPath?: string }>(result.output);
      if (applied?.resultPath) {
        await this.waitForDeferredUpdate(applied.resultPath, version);
      }
    }));
    try {
      await this.updateInstallPromise;
    } finally {
      this.updateInstallPromise = undefined;
    }
    const studioNote = localPlaces.behavior === "leaveOpen" && localPlaces.localCount !== 0
      ? " Local Studio windows were left open; restart them when you want to load the updated plugin."
      : "";
    const choice = await vscode.window.showInformationMessage(
      `Renium ${version} is installed. Reload the editor to use it.${studioNote}`,
      "Reload Editor",
    );
    if (choice === "Reload Editor") {
      await vscode.commands.executeCommand("workbench.action.reloadWindow");
    }
  }

  private async offerUpdate(status: ReniumUpdateStatus): Promise<void> {
    if (!status.updateAvailable || !status.latestVersion) {
      return;
    }
    const choice = await vscode.window.showInformationMessage(
      `Renium ${status.latestVersion} is available.`,
      { modal: true },
      "Update",
      "Later",
    );
    if (choice === "Update") {
      await this.installUpdate(status);
    }
  }

  // A window can stay open for days, so the check repeats for as long as it does.
  public scheduleAutomaticUpdateCheck(delayMs = 1500): void {
    if (this.updateCheckTimer) {
      clearTimeout(this.updateCheckTimer);
      this.updateCheckTimer = undefined;
    }
    if (!vscode.workspace.getConfiguration("renium").get<boolean>("automaticUpdateChecks", true)) {
      return;
    }
    this.updateCheckTimer = setTimeout(() => {
      this.updateCheckTimer = undefined;
      void (async () => {
        try {
          const status = await this.readUpdateStatus();
          await this.offerUpdate(status);
        } catch (error) {
          this.output.appendLine(`[renium] update check skipped: ${error instanceof Error ? error.message : String(error)}`);
        }
        this.scheduleAutomaticUpdateCheck(UPDATE_RECHECK_INTERVAL_MS);
      })();
    }, delayMs);
  }

  public async checkForUpdates(): Promise<void> {
    if (this.updateCheckTimer) {
      clearTimeout(this.updateCheckTimer);
      this.updateCheckTimer = undefined;
    }
    try {
      const status = await this.readUpdateStatus();
      if (status.updateAvailable) {
        await this.offerUpdate(status);
      } else {
        vscode.window.showInformationMessage(`Renium ${status.currentVersion ?? ""} is up to date.`.trim());
      }
    } catch (error) {
      vscode.window.showErrorMessage(`Could not check for Renium updates. ${error instanceof Error ? error.message : String(error)}`);
    }
    this.scheduleAutomaticUpdateCheck(UPDATE_RECHECK_INTERVAL_MS);
  }

  public async repairInstallation(): Promise<void> {
    await this.runProjectCommand("Installation repair", "setup", ["setup", "--repair"]);
  }

  public async uninstallStudioPlugin(): Promise<void> {
    const choice = await vscode.window.showWarningMessage(
      "Remove the Renium Studio plugin?",
      { modal: true },
      "Uninstall",
    );
    if (choice !== "Uninstall") {
      return;
    }
    await this.runProjectCommand("Plugin uninstall", "setup", ["setup", "--uninstall"]);
  }

  private async syncActivePlace(direction: "studio" | "editor" = "studio"): Promise<void> {
    await this.enqueue(direction === "editor" ? "Push to Studio" : "Pull from Studio", async () => {
      if (direction === "editor") {
        const cfg = this.getConfig();
        const changedPaths = await this.collectInitialEditorLiveSyncPathsAsync(cfg);
        if (changedPaths.length === 0) {
          throw new Error(`No project source files exist under ${this.sourceRoot(cfg)}`);
        }
        const outcome = await this.runEditorPush(changedPaths, cfg, { fullSync: true });
        vscode.window.showInformationMessage(outcome === "applied"
          ? "Push to Studio completed."
          : "Push to Studio was skipped in its review, nothing was sent. Push again to see the review again.");
        return;
      }
      await this.runExport({
        services: this.getConfig().services,
        notifyOnSuccess: true,
        reason: "Pull from Studio completed",
        destructive: true,
      });
    });
  }

  public async exportGameFile(): Promise<void> {
    const cfg = this.getConfig();
    const pickedFormat = await vscode.window.showQuickPick([
      {
        label: "rbxl",
        description: "Binary Roblox place file",
        format: "rbxl" as RobloxPlaceFormat,
      },
      {
        label: "rbxlx",
        description: "XML Roblox place file",
        format: "rbxlx" as RobloxPlaceFormat,
      },
    ], {
      title: "Export Game File",
      placeHolder: "Roblox place format",
    });
    if (!pickedFormat) {
      return;
    }

    const saveUri = await vscode.window.showSaveDialog({
      title: "Export Game File",
      saveLabel: "Export Game",
      defaultUri: vscode.Uri.file(path.join(cfg.projectRoot, safePlaceFileName(path.basename(cfg.projectRoot), pickedFormat.format))),
      filters: {
        "Roblox Place Files": ["rbxl", "rbxlx"],
      },
    });
    if (!saveUri) {
      return;
    }

    const format = robloxPlaceFormatFromPath(saveUri.fsPath) ?? pickedFormat.format;
    const outputPath = ensurePlaceFileExtension(saveUri.fsPath, format);

    await this.enqueue("Export game file", async () => {
      const runCfg = this.getConfig();
      const selectedServices = normalizeServices(runCfg.services, runCfg.services);
      const command = runCfg.cliPath;
      ensureFileExists(command);
      const args = [
        "bep",
        "-r",
        runCfg.projectRoot,
        "-d",
        runCfg.srcDir,
        "-s",
        selectedServices.join(","),
        "-o",
        outputPath,
        "--format",
        format,
      ];

      this.output.show(false);
      this.logResolvedConfig(runCfg);
      this.output.appendLine(`[renium] export game file command: ${command} ${renderCommandArgs(args)}`);
      const result = await this.runCommand(command, args, runCfg.projectRoot, "export-game-file", runCfg.progressHeartbeatSeconds);
      if (result.code !== 0) {
        throw commandFailure(result, "Game file export");
      }

      const parsed = parseCliJsonObject<CliExportGameFileResult>(result.output);
      const finalOutputPath = typeof parsed?.output === "string" && parsed.output.trim().length > 0
        ? parsed.output
        : outputPath;
      const instanceSummary = typeof parsed?.instances === "number" && Number.isFinite(parsed.instances)
        ? ` (${parsed.instances} instances)`
        : "";
      vscode.window.showInformationMessage(`Exported game file to ${finalOutputPath}${instanceSummary}.`);
    });
  }

  public async serve(options: { silent?: boolean; bestEffort?: boolean } = {}): Promise<void> {
    const cfg = this.getConfig();
    this.bridgeServeRequested = true;
    this.liveSyncOwnsServe = false;
    this.consoleFollowOwnsServe = false;
    try {
      await this.automationClient.ensure(cfg.cliPath, cfg);
    } catch (err) {
      this.bridgeServeRequested = false;
      this.updateStatusBar();
      if (options.bestEffort) {
        this.output.appendLine(`[renium] serve failed: ${err instanceof Error ? err.message : String(err)}`);
        return;
      }
      throw err;
    }

    this.output.appendLine(`[renium] serve ready: plugin can connect on ${cfg.bridgePorts}`);
    this.scheduleStudioActionPoll(250);
    this.updateStatusBar();
    if (!options.silent) {
      vscode.window.showInformationMessage(`Serve started. Studio can now connect (ports ${cfg.bridgePorts}).`);
    }
  }

  public async stopServe(options: { silent?: boolean } = {}): Promise<void> {
    await this.stopConsoleFollow({ releaseServe: false });
    if (this.editorLiveSyncRuntimeEnabled || this.liveSyncStartPromise) {
      await this.stopLiveSync({ silent: true });
    }
    this.bridgeServeRequested = false;
    this.liveSyncOwnsServe = false;
    this.stopStudioActionPolling();
    await this.stopBridgeDaemon();
    this.updateStatusBar();
    if (!options.silent) {
      vscode.window.showInformationMessage("Serve stopped.");
    }
  }

  public async startLiveSync(
    options: { silent?: boolean; bestEffort?: boolean } = {},
  ): Promise<void> {
    if (this.endConflictQuestion && !options.silent) {
      await vscode.commands.executeCommand("notifications.showList");
      return;
    }
    if (this.liveSyncStartPromise) {
      await this.liveSyncStartPromise;
      return;
    }
    this.liveSyncStopRequested = false;
    this.liveSyncAwaitsStudio = false;
    const startPromise = this.startLiveSyncInternal(options);
    this.liveSyncStartPromise = startPromise;
    try {
      await startPromise;
    } finally {
      if (this.liveSyncStartPromise === startPromise) {
        this.liveSyncStartPromise = undefined;
        this.scheduleStudioActionPoll();
      }
    }
  }

  private async startLiveSyncInternal(
    options: { silent?: boolean; bestEffort?: boolean } = {},
  ): Promise<void> {
    this.stopStudioActionPolling();
    this.liveSyncStartupInProgress = true;
    this.liveSyncStartupFilePauseHeld = false;
    const alreadyRunning = this.editorLiveSyncRuntimeEnabled;
    try {
      const cfg = this.getConfig();
      if (!alreadyRunning) {
        try {
          ensureFileExists(cfg.cliPath);
        } catch (error) {
          if (!options.bestEffort) { throw error; }
          this.output.appendLine('[renium] editor live sync skipped: ' + String(error));
          return;
        }
        this.liveSyncProjectRoot = cfg.projectRoot;
        if (!options.silent) { this.declinedInitRoots.delete(cfg.projectRoot); }
        invalidateProjectSourceGraph(cfg.projectRoot);
        if (loadProjectSourceGraph(cfg.projectRoot).locations.length === 0) {
          const message = `No project source directory exists for ${cfg.projectRoot}`;
          if (!options.bestEffort) { throw new Error(message); }
          this.output.appendLine('[renium] editor live sync skipped: ' + message);
          return;
        }
      }
      if ((!alreadyRunning || (cfg.studioLiveSyncEnabled && !this.studioLiveSyncStarted))
        && !await this.ensureLiveSyncServeReady(cfg, options)) {
        return;
      }
      if (this.liveSyncStopRequested) { return; }
      await this.setEditorLiveSyncEnabled(true);
      if (this.liveSyncStopRequested) { return; }
      let liveCfg = this.getConfig();
      if (!alreadyRunning) { this.displayedLiveSyncPrompt = false; }
      let initialState = await this.setDaemonFileSync(liveCfg, true, !alreadyRunning);
      // Only this fresh-start path owns the file-write pause.
      this.liveSyncStartupFilePauseHeld = !alreadyRunning && !!initialState;
      if (this.liveSyncStopRequested) { return; }
      liveCfg = this.effectiveLiveSyncConfig(liveCfg);
      initialState = await this.resolveReconciliation(liveCfg, initialState, !alreadyRunning);
      if (!initialState) {
        await this.stopUnresolvedLiveSync();
        this.liveSyncStartupFilePauseHeld = false;
        return;
      }
      if (this.liveSyncStopRequested) { return; }
      if (!alreadyRunning || (liveCfg.studioLiveSyncEnabled && !this.studioLiveSyncStarted)) {
        await this.startStudioLiveSyncRuntime(liveCfg, { ...options, initialState });
      }
      if (this.liveSyncStopRequested) { return; }
      if (this.liveSyncStartupFilePauseHeld) {
        await this.controlDaemonFileWrites(liveCfg, "resume", []);
        this.liveSyncStartupFilePauseHeld = false;
      }
      this.updateStatusBar();
      if (!options.silent) {
        vscode.window.showInformationMessage(initialState.daemon?.mode === "verify"
          ? "Studio and project files were checked. Live sync is off in Verify mode."
          : alreadyRunning ? "Live sync is already running." : "Live sync started: saved files ↔ Studio.");
      }
    } catch (err) {
      if (this.liveSyncStopRequested) {
        return;
      }
      if (this.daemonFileSyncEnabled) {
        try {
          await this.setDaemonFileSync(this.getConfig(), false);
          this.liveSyncStartupFilePauseHeld = false;
        } catch {
        }
      }
      await this.disposeLiveSyncRuntime();
      await this.setEditorLiveSyncEnabled(false);
      throw err;
    } finally {
      if (this.liveSyncStartupFilePauseHeld && this.daemonFileSyncEnabled && !this.liveSyncStopRequested) {
        try {
          if (!this.editorLiveSyncRuntimeEnabled) {
            await this.setDaemonFileSync(this.getConfig(), false);
          } else {
            await this.controlDaemonFileWrites(this.getConfig(), "resume", []);
            this.liveSyncStartupFilePauseHeld = false;
          }
        } catch (error) {
          this.output.appendLine(
            `[renium] live sync startup cleanup failed: ${error instanceof Error ? error.message : String(error)}`,
          );
        }
      }
      this.liveSyncStartupInProgress = false;
      if (this.liveSyncGraphRefreshPending) {
        this.liveSyncGraphRefreshPending = false;
        const projectRoot = this.liveSyncProjectRoot ?? this.tryGetConfig()?.projectRoot;
        if (projectRoot) {
          this.scheduleLiveSyncGraphRefresh(projectRoot);
        }
      }
    }
  }

  private async ensureLiveSyncServeReady(
    cfg: SyncConfig,
    options: { bestEffort?: boolean } = {},
  ): Promise<boolean> {
    const startedServe = !this.bridgeServeRequested;
    this.bridgeServeRequested = true;
    if (this.consoleFollowOwnsServe) {
      this.consoleFollowOwnsServe = false;
      this.liveSyncOwnsServe = true;
    } else if (startedServe) {
      this.liveSyncOwnsServe = true;
    }
    try {
      await this.automationClient.ensure(cfg.cliPath, cfg);
      const result = await this.runAutomationOperation(
        cfg.cliPath,
        cfg,
        "live-sync-wait-for-plugin",
        AUTOMATION_OP.liveStatus,
        {
          services: normalizeServices(cfg.services, cfg.services).join(","),
          bridgeWaitSeconds: editorBridgeWaitSeconds(cfg),
          bridgePorts: cfg.bridgePorts,
          contextBound: true,
        },
        { quietWait: true },
      );
      if (result.code !== 0) {
        const detail = result.output
          .replace(/\r\n/g, "\n")
          .split("\n")
          .map((line) => line.trim())
          .filter((line) => line.length > 0)
          .slice(-4)
          .join(" ")
          .slice(-700);
        throw new Error(`Studio plugin bridge did not connect.${detail ? ` ${detail}` : " Check that the Renium Studio plugin is running, then retry."}`);
      }
      return true;
    } catch (err) {
      if (options.bestEffort) {
        this.liveSyncAwaitsStudio = true;
        this.output.appendLine(`[renium] Live Sync starts when Studio is there: ${err instanceof Error ? err.message : String(err)}`);
        return false;
      }
      if (startedServe) {
        this.bridgeServeRequested = false;
        this.liveSyncOwnsServe = false;
        await this.stopBridgeDaemon();
      }
      throw err;
    }
  }

  private async startStudioLiveSyncRuntime(
    cfg: SyncConfig,
    options: { bestEffort?: boolean; initialState?: StudioChangeState } = {},
  ): Promise<void> {
    if (!cfg.studioLiveSyncEnabled) {
      await this.stopStudioLiveSyncRuntime();
      return;
    }
    try {
      if (this.studioLiveSyncStarted) {
        return;
      }
      const generation = ++this.studioLiveSyncGeneration;
      this.studioLiveSyncStarted = true;
      const initialState = options.initialState ?? await this.getStudioChangeState(cfg, cfg.services, {
        start: true,
        replaceServices: true,
      });
      if (generation !== this.studioLiveSyncGeneration || !this.studioLiveSyncStarted) {
        return;
      }
      if (initialState.daemon?.mode === "verify") {
        this.output.appendLine("[renium] Studio and project files are in verify-only mode; no live changes will be written.");
        await this.stopStudioLiveSyncRuntime();
        return;
      }
      if (initialState.twoWaySyncEnabled === false) {
        this.output.appendLine("[renium] Studio -> editor live sync is disabled in the Renium Studio plugin settings.");
        await this.stopStudioLiveSyncRuntime();
        return;
      }
      this.updateDaemonFileSyncStatus(initialState.daemon, cfg);
    } catch (err) {
      await this.stopStudioLiveSyncRuntime();
      const message = err instanceof Error ? err.message : String(err);
      this.output.appendLine(`[renium] Studio -> editor live sync start failed: ${message}`);
      if (!options.bestEffort) {
        throw err;
      }
    }
  }

  private stopStudioLiveSyncRuntime(): Promise<void> {
    this.studioLiveSyncGeneration += 1;
    this.studioLiveSyncStarted = false;
    return Promise.resolve();
  }

  private async getStudioChangeState(
    cfg: SyncConfig,
    services: string[],
    options: {
      replaceServices?: boolean;
      ackRuntimeSettingsSeq?: number;
      ackActionIds?: string[];
      runtimeId?: string;
      start?: boolean;
      poll?: boolean;
    } = {},
  ): Promise<StudioChangeState> {
    const command = cfg.cliPath;
    ensureFileExists(command);
    if (
      typeof options.ackRuntimeSettingsSeq === "number"
      || options.ackActionIds?.length
    ) {
      if (typeof options.runtimeId !== "string" || options.runtimeId.length === 0) {
        throw new Error("Studio change acknowledgment is missing its plugin runtime id.");
      }
    }

    const operation = options.start === false
      ? AUTOMATION_OP.liveStatus
      : AUTOMATION_OP.liveStart;
    const result = await this.runAutomationOperation(
      command,
      cfg,
      "studio-change-state",
      operation,
      {
        bridgeWaitSeconds: editorBridgeWaitSeconds(cfg),
        bridgePorts: cfg.bridgePorts,
        services: normalizeServices(services, cfg.services).join(","),
        replaceServices: options.replaceServices === true,
        ...(typeof options.ackRuntimeSettingsSeq === "number" && Number.isFinite(options.ackRuntimeSettingsSeq)
          ? { ackRuntimeSettingsSeq: Math.max(0, Math.floor(options.ackRuntimeSettingsSeq)) }
          : {}),
        ...(options.ackActionIds?.length ? { ackActions: options.ackActionIds.join(",") } : {}),
        ...(typeof options.runtimeId === "string" && options.runtimeId.length > 0
          ? { runtimeId: options.runtimeId }
          : {}),
        manageFiles: false,
        contextBound: true,
      },
      { quietWait: true, poll: options.poll },
    );
    if (result.code !== 0) {
      throw commandFailure(result, "Studio change state");
    }
    return this.consumeStudioChangeState(result, cfg, services);
  }

  private async consumeStudioChangeState(
    result: CommandRunResult,
    cfg: SyncConfig,
    services: string[],
  ): Promise<StudioChangeState> {
    const state = studioChangeStateFromValue(result.result) ?? parseStudioChangeState(result.output);
    if (!state) {
      throw new Error("Studio change state did not return a plugin result.");
    }
    this.updateDaemonFileSyncStatus(state.daemon, cfg);
    if (state.runtimeSettingChanges && Object.keys(state.runtimeSettingChanges).length > 0) {
      this.studioRuntimeSettings = {
        ...this.studioRuntimeSettings,
        ...state.runtimeSettingChanges,
      };
    }
    const handledActions = await this.handleStudioEditorActions(state.editorActions);
    const runtimeSettingsSeq = typeof state.runtimeSettingsSeq === "number"
      && Number.isFinite(state.runtimeSettingsSeq)
      ? Math.max(0, Math.floor(state.runtimeSettingsSeq))
      : undefined;
    if (handledActions.acknowledged.length > 0 || runtimeSettingsSeq !== undefined) {
      await this.getStudioChangeState(cfg, services, {
        start: false,
        ackRuntimeSettingsSeq: runtimeSettingsSeq,
        ackActionIds: handledActions.acknowledged,
        runtimeId: state.runtimeId,
      });
    }
    if (handledActions.updateVersion) {
      void this.readUpdateStatus()
        .then((status) => this.installUpdate(status, true))
        .catch((error) => vscode.window.showErrorMessage(
          `Could not install Renium ${handledActions.updateVersion}. ${error instanceof Error ? error.message : String(error)}`,
        ));
    }
    return state;
  }

  private async setDaemonFileSync(
    cfg: SyncConfig,
    running: boolean,
    filesPaused = false,
    resolveConflictPreference?: "studio" | "editor",
  ): Promise<StudioChangeState | undefined> {
    const previous = this.daemonFileSyncTransition;
    let release!: () => void;
    this.daemonFileSyncTransition = new Promise<void>((resolve) => {
      release = resolve;
    });
    await previous;
    try {
      if (running && this.liveSyncStopRequested) {
        return undefined;
      }
      return await this.setDaemonFileSyncNow(
        cfg,
        running,
        filesPaused,
        resolveConflictPreference,
      );
    } finally {
      release();
    }
  }

  private async setDaemonFileSyncNow(
    cfg: SyncConfig,
    running: boolean,
    filesPaused = false,
    resolveConflictPreference?: "studio" | "editor",
  ): Promise<StudioChangeState | undefined> {
    const result = await this.runAutomationOperation(
      cfg.cliPath,
      cfg,
      running ? "live-sync-start" : "live-sync-stop",
      running ? AUTOMATION_OP.liveStart : AUTOMATION_OP.liveStop,
      {
        services: normalizeServices(cfg.services, cfg.services).join(","),
        bridgeWaitSeconds: editorBridgeWaitSeconds(cfg),
        bridgePorts: cfg.bridgePorts,
        contextBound: true,
        manageFiles: true,
        pullChanges: cfg.studioLiveSyncEnabled,
        filesPaused: running && filesPaused,
        resetFilesPaused: running && filesPaused,
        replaceServices: running,
        initialSyncMode: cfg.initialSyncPriority,
        initialConflictPreference: cfg.initialConflictPreference,
        ...(resolveConflictPreference ? { resolveConflictPreference } : {}),
      },
      { quietWait: true },
    );
    if (result.code !== 0) {
      throw commandFailure(result, "Live sync");
    }
    if (!running) {
      this.daemonFileSyncEnabled = false;
      this.liveSyncStartupFilePauseHeld = false;
      this.daemonFileSyncRestartAttempts = 0;
      this.daemonPendingCount = 0;
      this.daemonFileSyncError = undefined;
      if (this.daemonFileSyncStatusTimer) {
        clearTimeout(this.daemonFileSyncStatusTimer);
        this.daemonFileSyncStatusTimer = undefined;
      }
    }
    this.updateDaemonFileSyncStatus(recordValue(result.result)?.daemon, cfg);
    this.daemonFileSyncEnabled = running;
    this.daemonFileSyncGeneration = running ? this.automationClient.processGeneration() : 0;
    this.daemonFileSyncRestartAttempts = 0;
    if (this.daemonFileSyncRestartTimer) {
      clearTimeout(this.daemonFileSyncRestartTimer);
      this.daemonFileSyncRestartTimer = undefined;
    }
    if (running) {
      this.scheduleDaemonFileSyncStatusPoll();
    }
    this.updateStatusBar();
    return running ? this.consumeStudioChangeState(result, cfg, cfg.services) : undefined;
  }

  private async resolveReconciliation(
    cfg: SyncConfig,
    state: StudioChangeState | undefined,
    filesPaused: boolean,
  ): Promise<StudioChangeState | undefined> {
    if (!state || state.daemon?.mode !== "verify" || cfg.initialSyncPriority !== "reconcile") {
      return state;
    }
    const reason = state.daemon.error ?? "Studio and project files contain changes that cannot be merged automatically.";
    if (state.daemon.resolutionRequired !== true || cfg.initialConflictPreference !== "none") {
      this.output.appendLine(`[renium] ${reason}`);
      if (this.canDisplayLiveSyncPrompt(cfg)) {
        this.displayedLiveSyncPrompt = true;
        void vscode.window.showErrorMessage(`${reason} Neither side was changed.`);
      }
      return undefined;
    }
    if (!this.canDisplayLiveSyncPrompt(cfg)) {
      this.output.appendLine(`[renium] ${reason}`);
      return undefined;
    }
    this.displayedLiveSyncPrompt = true;
    const conflicts = state.daemon.conflicts ?? [];
    const stopped = new Promise<undefined>((resolve) => {
      this.endConflictQuestion = () => resolve(undefined);
    });
    const ask = () => Promise.race([stopped, vscode.window.showWarningMessage(
      conflictQuestion(conflicts),
      "Keep Studio",
      "Keep Project Files",
      "Show Differences",
    )]);
    let choice = await ask();
    while (choice === "Show Differences") {
      conflicts.flatMap(conflictLines).forEach((line) => this.output.appendLine(line));
      this.output.show(true);
      choice = await ask();
    }
    this.endConflictQuestion = undefined;
    if (!choice) {
      return undefined;
    }
    const preference = choice === "Keep Studio" ? "studio" : "editor";
    const resolved = await this.setDaemonFileSync(cfg, true, filesPaused, preference);
    if (resolved?.daemon?.mode !== "reconcile") {
      const unresolved = resolved?.daemon?.error ?? "Renium could not safely reconcile the remaining differences.";
      this.output.appendLine(`[renium] ${unresolved}`);
      void vscode.window.showErrorMessage(`${unresolved} Neither side was changed.`);
      return undefined;
    }
    return resolved;
  }

  private canDisplayLiveSyncPrompt(cfg: SyncConfig): boolean {
    return cfg.displayPrompts === "always" ||
      (cfg.displayPrompts === "initial" && !this.displayedLiveSyncPrompt);
  }

  private async stopUnresolvedLiveSync(): Promise<void> {
    if (this.daemonFileSyncEnabled) {
      await this.setDaemonFileSync(this.getConfig(), false);
    }
    await this.disposeLiveSyncRuntime();
    await this.setEditorLiveSyncEnabled(false);
  }

  private scheduleDaemonFileSyncRestart(): void {
    if (
      this.disposed
      || !this.daemonFileSyncEnabled
      || this.liveSyncStopRequested
      || this.daemonFileSyncRestartTimer
    ) {
      return;
    }
    const delayMs = this.experienceChangeInProgress
      ? 250
      : Math.min(5000, this.daemonFileSyncRestartAttempts === 0
        ? 100
        : 250 * 2 ** Math.min(this.daemonFileSyncRestartAttempts, 5));
    this.daemonFileSyncRestartTimer = setTimeout(() => {
      this.daemonFileSyncRestartTimer = undefined;
      if (this.disposed || !this.daemonFileSyncEnabled || this.liveSyncStopRequested) {
        return;
      }
      if (this.experienceChangeInProgress) {
        this.scheduleDaemonFileSyncRestart();
        return;
      }
      const cfg = this.tryGetConfig();
      if (!cfg || !this.isEditorLiveSyncActive()) {
        this.scheduleDaemonFileSyncRestart();
        return;
      }
      void this.setDaemonFileSync(cfg, true).catch((error) => {
        this.daemonFileSyncRestartAttempts += 1;
        this.output.appendLine(
          `[renium] live sync file watcher restart failed: ${error instanceof Error ? error.message : String(error)}`,
        );
        this.scheduleDaemonFileSyncRestart();
      });
    }, delayMs);
  }

  private scheduleDaemonFileSyncStatusPoll(delayMs = 750): void {
    if (
      this.disposed
      || !this.daemonFileSyncEnabled
      || this.liveSyncStopRequested
      || this.daemonFileSyncStatusTimer
    ) {
      return;
    }
    this.daemonFileSyncStatusTimer = setTimeout(() => {
      this.daemonFileSyncStatusTimer = undefined;
      void this.pollDaemonFileSyncStatus();
    }, delayMs);
  }

  private async pollDaemonFileSyncStatus(): Promise<void> {
    if (
      this.daemonFileSyncStatusInFlight
      || this.disposed
      || !this.daemonFileSyncEnabled
      || this.liveSyncStopRequested
    ) {
      return;
    }
    if (
      !this.automationClient.isRunning()
      || this.daemonFileSyncGeneration !== this.automationClient.processGeneration()
    ) {
      this.scheduleDaemonFileSyncRestart();
      this.scheduleDaemonFileSyncStatusPoll();
      return;
    }
    const cfg = this.tryGetConfig();
    if (!cfg || this.experienceChangeInProgress) {
      this.scheduleDaemonFileSyncStatusPoll();
      return;
    }
    this.daemonFileSyncStatusInFlight = true;
    try {
      const result = await this.runAutomationOperation(
        cfg.cliPath,
        cfg,
        "live-sync-files-status",
        AUTOMATION_OP.liveStatus,
        {
          contextBound: true,
          manageFiles: true,
          filesOnly: true,
        },
        { quietWait: true },
      );
      if (result.code === 0) {
        const state = studioChangeStateFromValue(result.result) ?? parseStudioChangeState(result.output);
        const daemon = recordValue(recordValue(result.result)?.daemon);
        this.updateDaemonFileSyncStatus(daemon, cfg);
        if ((state?.editorActionCount ?? 0) > 0 || (state?.runtimeSettingChangeCount ?? 0) > 0) {
          await this.getStudioChangeState(cfg, cfg.services, { start: false });
        }
      }
    } catch (error) {
      this.output.appendLine(
        `[renium] live sync file status failed: ${error instanceof Error ? error.message : String(error)}`,
      );
    } finally {
      this.daemonFileSyncStatusInFlight = false;
      this.scheduleDaemonFileSyncStatusPoll();
    }
  }

  private renderDaemonFileSyncStatus(status: Record<string, unknown>): void {
    this.daemonPendingCount = Array.isArray(status.pendingPaths)
      ? status.pendingPaths.filter((entry) => typeof entry === "string" && entry.length > 0).length
      : 0;
    const error = typeof status.error === "string" && status.error.trim().length > 0
      ? status.error.trim()
      : undefined;
    if (error !== this.daemonFileSyncError) {
      this.daemonFileSyncError = error;
      if (error) {
        this.output.appendLine(`[renium] Live Sync: ${error}`);
      }
    }
    this.updateStatusBar();
  }

  private updateDaemonFileSyncStatus(value: unknown, cfg = this.tryGetConfig()): void {
    const status = recordValue(value);
    if (!status || !cfg) {
      return;
    }
    this.renderDaemonFileSyncStatus(status);
    const liveCfg = this.effectiveLiveSyncConfig(cfg);
    if (this.daemonFileSyncEnabled && status.running !== true) {
      this.scheduleDaemonFileSyncRestart();
    }
    if (status.mode === "verify" && this.studioLiveSyncStarted) {
      void this.stopStudioLiveSyncRuntime();
    } else if (
      status.mode === "reconcile"
      && !this.studioLiveSyncStarted
      && !this.liveSyncStartupInProgress
      && this.isEditorLiveSyncActive()
      && liveCfg.studioLiveSyncEnabled
    ) {
      void this.startStudioLiveSyncRuntime(liveCfg, { bestEffort: true });
    }
    if (
      status.mode === "verify"
      && typeof status.error === "string"
      && liveCfg.initialSyncPriority === "reconcile"
      && this.isEditorLiveSyncActive()
      && !this.liveSyncStartupInProgress
      && !this.reconcileResolutionPromise
    ) {
      const resolution = this.resolveReconciliation(
        liveCfg,
        studioChangeStateFromValue({ daemon: status }),
        status.paused === true,
      );
      this.reconcileResolutionPromise = resolution;
      void resolution
        .then(async (resolved) => {
          if (!resolved) {
            await this.stopUnresolvedLiveSync();
          }
        })
        .catch((error) => {
          this.output.appendLine(
            `[renium] reconciliation failed: ${error instanceof Error ? error.message : String(error)}`,
          );
        })
        .finally(() => {
          if (this.reconcileResolutionPromise === resolution) {
            this.reconcileResolutionPromise = undefined;
          }
        });
    }
    this.updateStatusBar();
  }

  private async controlDaemonFileWrites(
    cfg: SyncConfig,
    action: "pause" | "resume" | "settle" | "queue" | "notify",
    paths: string[],
    acknowledgedSide?: "editor" | "studio",
  ): Promise<void> {
    if (!this.isEditorLiveSyncActive()) {
      return;
    }
    let startedPaused = false;
    if (
      !this.automationClient.isRunning()
      || this.daemonFileSyncGeneration !== this.automationClient.processGeneration()
    ) {
      startedPaused = action !== "queue" && action !== "notify";
      await this.setDaemonFileSync(cfg, true, startedPaused);
      if (action === "pause") {
        return;
      }
    }
    for (let attempt = 0; attempt < 2; attempt += 1) {
      const fileWrites = startedPaused && action === "settle" ? "resume" : action;
      const result = await this.runAutomationOperation(
        cfg.cliPath,
        cfg,
        "live-sync-files",
        AUTOMATION_OP.liveStatus,
        {
          contextBound: true,
          manageFiles: true,
          ...(fileWrites === "pause" || fileWrites === "resume" ? { fileWrites } : {}),
          ...(action === "queue" ? { queuePaths: paths } : {}),
          ...(action === "notify" ? { notifyPaths: paths } : {}),
          ...(fileWrites === "resume" || action === "settle" ? { settlePaths: paths } : {}),
          ...(acknowledgedSide && paths.length > 0 ? { acknowledgedSide } : {}),
        },
        { quietWait: true },
      );
      if (result.code !== 0) {
        throw commandFailure(result, "Live sync file control");
      }
      const daemon = recordValue(recordValue(result.result)?.daemon);
      this.updateDaemonFileSyncStatus(daemon, cfg);
      if (daemon?.running === true) {
        return;
      }
      if (attempt > 0) {
        throw new Error("Live sync file watcher did not start.");
      }
      startedPaused = action !== "queue" && action !== "notify";
      await this.setDaemonFileSync(cfg, true, startedPaused);
      if (action === "pause") {
        return;
      }
    }
  }

  private async handleStudioEditorActions(
    actions: StudioEditorAction[] | undefined,
  ): Promise<HandledStudioActions> {
    if (!Array.isArray(actions)) {
      return { acknowledged: [] };
    }
    const acknowledged: string[] = [];
    let updateVersion: string | undefined;
    const cfg = this.getConfig();
    for (const action of actions) {
      if (action?.type === "revealScript") {
        if (await this.revealStudioScript(action, cfg) && action.id) {
          acknowledged.push(action.id);
        }
        continue;
      }
      if (action?.type === "installUpdate" && action.id) {
        acknowledged.push(action.id);
        updateVersion = action.version;
      }
    }
    return { acknowledged, updateVersion };
  }

  private async revealStudioScript(action: StudioEditorAction, cfg: SyncConfig): Promise<boolean> {
    const sourcePath = this.resolveStudioSourcePathFromSourcemap(cfg, action);
    if (!sourcePath || !fs.existsSync(sourcePath)) {
      this.output.appendLine("[renium] reveal script is waiting for a matching source file.");
      return false;
    }
    const document = await vscode.workspace.openTextDocument(vscode.Uri.file(sourcePath));
    const editor = await vscode.window.showTextDocument(document, { preview: false });
    return filesystemPathKey(editor.document.uri.fsPath) ===
      filesystemPathKey(sourcePath);
  }

  private resolveStudioSourcePathFromSourcemap(cfg: SyncConfig, action: StudioEditorAction): string | undefined {
    const pathSegments = Array.isArray(action.pathSegments) ? action.pathSegments.map(String) : [];
    if (pathSegments.length === 0) {
      return undefined;
    }

    let node = this.loadSourcemapRoot(cfg);
    if (!node) {
      return undefined;
    }
    const pathOrdinals = Array.isArray(action.pathOrdinals) ? action.pathOrdinals.map(Number) : [];
    const firstSegment = node.name === pathSegments[0] ? 1 : 0;
    for (let index = firstSegment; index < pathSegments.length; index += 1) {
      node = this.sourcemapChildForSegment(node, pathSegments[index], pathOrdinals[index]);
      if (!node) {
        return undefined;
      }
    }
    return this.sourcemapNodeSourcePath(cfg, node);
  }

  private loadSourcemapRoot(cfg: SyncConfig): SourcemapNode | undefined {
    const sourcemapPath = path.join(cfg.projectRoot, "sourcemap.json");
    try {
      const stat = fs.statSync(sourcemapPath);
      if (this.sourcemapCache?.path === sourcemapPath && this.sourcemapCache.mtimeMs === stat.mtimeMs) {
        return this.sourcemapCache.root;
      }
      const root = recordValue(JSON.parse(fs.readFileSync(sourcemapPath, "utf8"))) as SourcemapNode | undefined;
      if (!root) {
        return undefined;
      }
      this.sourcemapCache = { path: sourcemapPath, mtimeMs: stat.mtimeMs, root };
      return root;
    } catch {
      return undefined;
    }
  }

  private sourcemapChildForSegment(
    parent: SourcemapNode,
    segment: string,
    rawOrdinal: number | undefined,
  ): SourcemapNode | undefined {
    if (!Array.isArray(parent.children)) {
      return undefined;
    }
    const matches = parent.children
      .map(recordValue)
      .filter((child): child is SourcemapNode => child?.name === segment);
    if (typeof rawOrdinal === "number" && Number.isFinite(rawOrdinal)) {
      return matches[Math.max(1, Math.floor(rawOrdinal)) - 1] ?? (matches.length === 1 ? matches[0] : undefined);
    }
    return matches.length === 1 ? matches[0] : undefined;
  }

  private sourcemapNodeSourcePath(cfg: SyncConfig, node: SourcemapNode): string | undefined {
    if (!Array.isArray(node.filePaths)) {
      return undefined;
    }
    const rawPath = node.filePaths.map(String).find(isLuaSourcePath);
    if (!rawPath) {
      return undefined;
    }
    const sourcePath = path.isAbsolute(rawPath) ? path.resolve(rawPath) : path.resolve(cfg.projectRoot, rawPath);
    return this.isProjectSourcePath(sourcePath, cfg) ? sourcePath : undefined;
  }

  private scheduleStudioActionPoll(delayMs = 750): void {
    this.stopStudioActionPolling();
    if (
      !this.bridgeServeRequested ||
      !this.isBridgeDaemonRunning() ||
      this.editorLiveSyncRuntimeEnabled ||
      this.liveSyncStartPromise
    ) {
      return;
    }
    this.studioActionPollTimer = setTimeout(() => {
      this.studioActionPollTimer = undefined;
      void this.pollStudioActions();
    }, delayMs);
  }

  private stopStudioActionPolling(): void {
    if (this.studioActionPollTimer) {
      clearTimeout(this.studioActionPollTimer);
      this.studioActionPollTimer = undefined;
    }
  }

  private async pollStudioActions(): Promise<void> {
    if (this.studioActionPollInFlight) {
      this.scheduleStudioActionPoll();
      return;
    }
    const cfg = this.getConfig();
    if (
      !this.bridgeServeRequested ||
      !this.isBridgeDaemonRunning() ||
      this.editorLiveSyncRuntimeEnabled ||
      this.liveSyncStartPromise
    ) {
      return;
    }
    this.studioActionPollInFlight = true;
    try {
      await this.getStudioChangeState(cfg, cfg.services, { start: false, poll: true });
      if (this.liveSyncAwaitsStudio && cfg.editorLiveSyncEnabled) {
        void this.startLiveSync({ silent: true, bestEffort: true });
      }
    } catch {
    } finally {
      this.studioActionPollInFlight = false;
      this.scheduleStudioActionPoll();
    }
  }

  private effectiveLiveSyncConfig(cfg: SyncConfig): SyncConfig {
    const settings = this.studioRuntimeSettings;
    if (!settings) {
      return cfg;
    }
    const initialSyncPriority = settings.initialSyncPriority === "verify"
      ? "verify"
      : settings.initialSyncPriority === "reconcile"
        ? "reconcile"
        : cfg.initialSyncPriority;
    const initialConflictPreference = settings.initialConflictPreference === "studio"
      ? "studio"
      : settings.initialConflictPreference === "editor"
        ? "editor"
        : settings.initialConflictPreference === "none"
          ? "none"
          : cfg.initialConflictPreference;
    const displayPrompts = settings.displayPrompts === "initial"
      ? "initial"
      : settings.displayPrompts === "never"
        ? "never"
        : settings.displayPrompts === "always"
          ? "always"
          : cfg.displayPrompts;
    return {
      ...cfg,
      initialSyncPriority,
      initialConflictPreference,
      displayPrompts,
      overridePackages: typeof settings.overridePackages === "boolean" ? settings.overridePackages : cfg.overridePackages,
    };
  }

  private logEditorChangedPaths(label: string, filePaths: string[], cfg: SyncConfig): void {
    const maxEntries = 25;
    for (const filePath of filePaths.slice(0, maxEntries)) {
      this.output.appendLine(`[renium] ${label}: ${path.relative(cfg.projectRoot, filePath)}`);
    }
    if (filePaths.length > maxEntries) {
      this.output.appendLine(`[renium] ${label}: ${filePaths.length - maxEntries} more file(s)`);
    }
  }

  private async collectInitialEditorLiveSyncPathsAsync(cfg: SyncConfig): Promise<string[]> {
    const settingsPathsByDirectory = new Map<string, string>();
    const otherPaths: string[] = [];
    const graph = loadProjectSourceGraph(cfg.projectRoot);
    const files = new Set(graph.files);
    for (const root of graph.directories) {
      for (const filePath of await collectFilesRecursively(root)) files.add(filePath);
    }
    for (const filePath of files) {
      const fileName = path.basename(filePath);
      if (isReniumSettingsFileName(fileName)) {
        settingsPathsByDirectory.set(filesystemPathKey(filePath), filePath);
      } else {
        otherPaths.push(filePath);
      }
    }
    return [
      ...Array.from(settingsPathsByDirectory.values()).sort((a, b) => this.comparePathsForStableOrder(a, b)),
      ...otherPaths.sort((a, b) => this.comparePathsForStableOrder(a, b)),
    ];
  }

  private async partitionUnresolvedConflictMarkerPaths(
    paths: string[],
  ): Promise<{ pushable: string[]; blocked: string[] }> {
    const pushable: string[] = [];
    const blocked: string[] = [];
    for (const filePath of paths) {
      const key = filesystemPathKey(filePath);
      if (isLuaSourcePath(filePath) && await this.fileHasConflictMarkers(filePath)) {
        this.output.appendLine(
          `[renium] live-sync: holding back ${filePath}: unresolved conflict markers present; resolve them to resume syncing this file.`,
        );
        if (!this.conflictMarkerWarnedKeys.has(key)) {
          this.conflictMarkerWarnedKeys.add(key);
          void vscode.window.showWarningMessage(
            `${path.basename(filePath)} has unresolved merge conflict markers and won't sync to Studio until resolved.`,
            "Open File",
          ).then((choice) => {
            if (choice === "Open File") {
              void vscode.window.showTextDocument(vscode.Uri.file(filePath));
            }
          });
        }
        blocked.push(filePath);
        continue;
      }
      if (this.conflictMarkerWarnedKeys.delete(key)) {
        this.output.appendLine(`[renium] live-sync: ${filePath} conflict markers resolved; resuming sync.`);
      }
      pushable.push(filePath);
    }
    return { pushable, blocked };
  }

  private async fileHasConflictMarkers(filePath: string): Promise<boolean> {
    let content: string;
    try {
      content = await fs.promises.readFile(filePath, "utf8");
    } catch {
      return false;
    }
    return /^<{7} /m.test(content) && /^>{7} /m.test(content);
  }

  public async noteProgrammaticEditorWrite(request: ProgrammaticEditorWriteRequest): Promise<void> {
    const cfg = this.getConfig();
    const rawPaths = Array.isArray(request.paths)
      ? request.paths
      : request.paths !== undefined
        ? [request.paths]
        : [];
    const paths = [...new Set(rawPaths
      .map((value) => String(value ?? "").trim())
      .filter((value) => value.length > 0)
      .map((value) => path.isAbsolute(value) ? path.resolve(value) : path.resolve(cfg.projectRoot, value))
      .filter((value) => this.isProjectSourcePath(value, cfg)))];
    if (paths.length === 0 && request.fileWrites === undefined) {
      return;
    }

    if (request.fileWrites === "pause") {
      await this.controlDaemonFileWrites(cfg, "pause", paths);
    } else if (request.fileWrites === "resume") {
      await this.controlDaemonFileWrites(cfg, "resume", paths, request.acknowledgedSide);
    } else if (request.fileWrites === "queue") {
      await this.controlDaemonFileWrites(cfg, "queue", paths);
    } else {
      await this.controlDaemonFileWrites(cfg, "settle", paths, request.acknowledgedSide);
    }
  }

  public async stopLiveSync(options: { silent?: boolean } = {}): Promise<void> {
    this.liveSyncStopRequested = true;
    this.liveSyncAwaitsStudio = false;
    this.endConflictQuestion?.();
    const wasRunning = this.liveSyncStartPromise !== undefined
      || this.editorLiveSyncRuntimeEnabled
      || this.daemonFileSyncEnabled;
    const startup = this.liveSyncStartPromise;
    if (wasRunning) {
      const cfg = this.getConfig();
      try {
        await this.setDaemonFileSync(cfg, false);
      } catch (err) {
        this.liveSyncStopRequested = false;
        if (startup) {
          try {
            await startup;
          } catch {
          }
        }
        if (this.liveSyncStartupFilePauseHeld && this.daemonFileSyncEnabled) {
          try {
            await this.controlDaemonFileWrites(cfg, "resume", []);
            this.liveSyncStartupFilePauseHeld = false;
          } catch {
          }
        }
        this.output.appendLine(
          `[renium] live sync stop failed: ${err instanceof Error ? err.message : String(err)}`,
        );
        this.scheduleDaemonFileSyncStatusPoll();
        this.updateStatusBar();
        throw err;
      }
    }
    await this.disposeLiveSyncRuntime();
    await this.setEditorLiveSyncEnabled(false);
    if (startup) {
      try {
        await startup;
      } catch {
      }
      await this.disposeLiveSyncRuntime();
      await this.setEditorLiveSyncEnabled(false);
    }
    if (this.liveSyncOwnsServe) {
      this.liveSyncOwnsServe = false;
      if (this.consoleFollowRunning) {
        this.consoleFollowOwnsServe = true;
        this.scheduleStudioActionPoll();
      } else {
        this.bridgeServeRequested = false;
        await this.stopBridgeDaemon();
      }
    } else if (!this.bridgeServeRequested) {
      await this.stopBridgeDaemon();
    } else {
      this.scheduleStudioActionPoll();
    }
    this.updateStatusBar();
    if (!options.silent) {
      vscode.window.showInformationMessage(wasRunning
        ? "Live sync stopped."
        : "Live sync is not running.");
    }
  }

  public async pushEditorPathsNow(paths: string[] | string, options: EditorPushOptions = {}): Promise<boolean> {
    const cfg = this.getConfig();
    const projectRoot = typeof options.projectRoot === "string" && options.projectRoot.length > 0
      ? options.projectRoot
      : cfg.projectRoot;
    const changedPaths = (Array.isArray(paths) ? paths : [paths])
      .map((value) => String(value))
      .filter((value) => value.length > 0)
      .map((value) => path.resolve(projectRoot, value));
    if (changedPaths.length === 0) {
      return false;
    }
    if (this.experienceChangeInProgress) {
      void vscode.window.showWarningMessage("Wait for the place change to finish.");
      return false;
    }
    if (filesystemPathKey(projectRoot) !== filesystemPathKey(cfg.projectRoot)) {
      return false;
    }
    if (options.force === true && !this.canUseStudioPushPipeline()) {
      await this.serve({ silent: true });
    }
    if (!options.force && !this.isEditorLiveSyncActive()) {
      this.disposeLiveSyncRuntime();
      this.updateStatusBar();
      return false;
    }
    if (options.force === true && !this.canUseStudioPushPipeline()) {
      this.noteStudioPushSkipped("serve/live sync is not active");
      return false;
    }

    let pushed = false;
    let completed = false;
    try {
      await this.enqueue(options.taskName ?? "Editor -> Studio sync", async () => {
        const runCfg = this.getConfig();
        if (
          filesystemPathKey(projectRoot) !== filesystemPathKey(runCfg.projectRoot)
          || (!options.force && !this.isEditorLiveSyncActive())
        ) {
          this.output.appendLine("[renium] editor direct sync cancelled before apply");
          return;
        }
        if (options.force === true && !this.canUseStudioPushPipeline()) {
          this.noteStudioPushSkipped("serve/live sync is not active");
          return;
        }
        const classified = await this.partitionUnresolvedConflictMarkerPaths(changedPaths);
        const pathsToPush = classified.pushable;
        if (classified.blocked.length > 0) {
          await this.controlDaemonFileWrites(runCfg, "queue", classified.blocked);
        }
        if (pathsToPush.length === 0) {
          completed = true;
          pushed = classified.blocked.length === 0;
          return;
        }
        this.logEditorChangedPaths("Editor -> Studio", pathsToPush, runCfg);
        const outcome = await this.runEditorPush(pathsToPush, runCfg, options).catch(this.keepEditForStudio);
        if (outcome === "skipped") {
          await this.controlDaemonFileWrites(runCfg, "queue", pathsToPush);
        }
        completed = true;
        pushed = outcome === "applied" && classified.blocked.length === 0;
      });
    } catch (error) {
      await this.controlDaemonFileWrites(cfg, "queue", changedPaths);
      throw error;
    }
    if (!completed) {
      await this.controlDaemonFileWrites(cfg, "queue", changedPaths);
    }
    return pushed;
  }

  private prepareDirectEditorPush(
    request: EditorDirectPushRequest,
  ): EditorDirectPushContext | undefined {
    const cfg = this.getConfig();
    const service = String(request.service ?? "").trim();
    const projectRoot = typeof request.projectRoot === "string" && request.projectRoot.length > 0
      ? request.projectRoot
      : cfg.projectRoot;
    const settingsFile = String(request.settingsFile ?? "").trim();
    const changedPaths = Array.from(new Set([
      ...(Array.isArray(request.changedPaths) ? request.changedPaths : []),
      ...(settingsFile.length > 0 ? [settingsFile] : []),
    ].map((filePath) => String(filePath).trim()).filter((filePath) => filePath.length > 0)));
    if (this.experienceChangeInProgress) {
      void vscode.window.showWarningMessage("Wait for the place change to finish.");
      return undefined;
    }
    if (!request.force && !this.isEditorLiveSyncActive()) {
      return undefined;
    }
    if (request.force === true && !this.canUseStudioPushPipeline()) {
      this.noteStudioPushSkipped("serve/live sync is not active");
      return undefined;
    }
    if (
      request.projectRoot
      && filesystemPathKey(request.projectRoot) !== filesystemPathKey(cfg.projectRoot)
    ) {
      return undefined;
    }
    return { cfg, service, projectRoot, changedPaths };
  }

  private async finishDirectEditorPush(
    kind: "property" | "delete",
    result: CommandRunResult,
    context: EditorDirectPushContext,
  ): Promise<EditorPushOutcome> {
    const { cfg, changedPaths } = context;
    const retain = async (): Promise<void> => {
      await this.controlDaemonFileWrites(cfg, "queue", changedPaths);
    };
    if (result.code !== 0) {
      await retain();
      throw commandFailure(result, `Editor ${kind} push`);
    }
    const summary = parseEditorPushSummary(result.output, result.result);
    if (!summary) {
      await retain();
      throw new Error(`Editor ${kind} push did not return a Studio apply result.`);
    }
    if (summary.skippedByReview === true) {
      await retain();
      return "skipped";
    }
    if (summary.ok === false || summaryNumber(summary, "errors") > 0) {
      await retain();
      throw rejectedPush(summary, `the ${kind}`);
    }
    if (changedPaths.length > 0) {
      await this.controlDaemonFileWrites(cfg, "settle", changedPaths, "editor");
    }
    return "applied";
  }

  public async pushEditorPropertyNow(request: EditorPropertyPushRequest): Promise<EditorPushOutcome> {
    if (request.force === true && !this.canUseStudioPushPipeline()) {
      await this.serve({ silent: true });
    }
    const context = this.prepareDirectEditorPush(request);
    if (!context) {
      return "skipped";
    }
    const { cfg, service, changedPaths } = context;

    const property = String(request.property ?? "").trim();
    const pathSegments = Array.isArray(request.pathSegments)
      ? request.pathSegments.map((segment) => String(segment)).filter((segment) => segment.length > 0)
      : [];
    if (!service || !property || pathSegments.length === 0) {
      await this.controlDaemonFileWrites(cfg, "queue", changedPaths);
      throw new Error("Editor property push requires service, property, and path segments.");
    }

    const command = cfg.cliPath;
    ensureFileExists(command);
    const bridgeWaitSeconds = editorBridgeWaitSeconds(cfg);
    const settingsId = String(request.settingsId ?? "").trim();
    const automationParameters = {
      editor: true,
      bridgeWaitSeconds,
      bridgePorts: cfg.bridgePorts,
      service,
      className: String(request.className ?? ""),
      pathSegments,
      pathOrdinals: Array.isArray(request.pathOrdinals) ? request.pathOrdinals : [],
      scope: request.scope ?? "property",
      property,
      value: request.value ?? null,
      ...(settingsId.length > 0 ? { settingsId } : {}),
      overridePackages: this.effectiveLiveSyncConfig(cfg).overridePackages,
    };
    let result = await this.runAutomationOperation(
      command,
      cfg,
      "editor-property",
      AUTOMATION_OP.setProperty,
      automationParameters,
      { quietWait: true, edit: true },
    );
    if (
      result.automationError?.c === "rejected"
      && result.automationError.n === "review-prepare"
    ) {
      result = await this.runReviewedAutomationOperation(
        command,
        cfg,
        "editor-property",
        AUTOMATION_OP.setProperty,
        automationParameters,
        { quietWait: true },
      );
    }
    return this.finishDirectEditorPush("property", result, context);
  }

  public async pushEditorDeleteNow(request: EditorDeletePushRequest): Promise<EditorPushOutcome> {
    if (request.force === true && !this.canUseStudioPushPipeline()) {
      await this.serve({ silent: true });
    }
    const context = this.prepareDirectEditorPush(request);
    if (!context) {
      return "skipped";
    }
    const { cfg, service, changedPaths } = context;

    const pathSegments = Array.isArray(request.pathSegments)
      ? request.pathSegments.map((segment) => String(segment)).filter((segment) => segment.length > 0)
      : [];
    if (!service || pathSegments.length <= 1) {
      await this.controlDaemonFileWrites(cfg, "queue", changedPaths);
      throw new Error("Editor delete push requires service and a non-root path.");
    }

    const command = cfg.cliPath;
    ensureFileExists(command);
    const bridgeWaitSeconds = editorBridgeWaitSeconds(cfg);
    const settingsId = String(request.settingsId ?? "").trim();
    const result = await this.runAutomationOperation(
      command,
      cfg,
      "editor-delete",
      AUTOMATION_OP.remove,
      {
        editor: true,
        bridgeWaitSeconds,
        bridgePorts: cfg.bridgePorts,
        service,
        className: String(request.className ?? ""),
        pathSegments,
        pathOrdinals: Array.isArray(request.pathOrdinals) ? request.pathOrdinals : [],
        ...(settingsId.length > 0 ? { settingsId } : {}),
        overridePackages: this.effectiveLiveSyncConfig(cfg).overridePackages,
      },
      { quietWait: true, edit: true },
    );
    return this.finishDirectEditorPush("delete", result, context);
  }

  public async onDocumentSaved(doc: vscode.TextDocument): Promise<void> {
    if (this.experienceChangeInProgress || doc.isUntitled || doc.uri.scheme !== "file") {
      return;
    }

    const cfg = this.getConfig();
    if (!cfg.editorLiveSyncEnabled) {
      this.disposeLiveSyncRuntime();
      this.updateStatusBar();
    }

    if (
      cfg.editorLiveSyncEnabled &&
      this.editorLiveSyncRuntimeEnabled &&
      this.isProjectSourcePath(doc.uri.fsPath, cfg)
    ) {
      try {
        await this.controlDaemonFileWrites(cfg, "notify", [doc.uri.fsPath]);
      } catch (error) {
        this.output.appendLine(
          `[renium] live sync could not forward saved file: ${error instanceof Error ? error.message : String(error)}`,
        );
        this.scheduleDaemonFileSyncRestart();
      }
      return;
    }

    if (!cfg.autoSyncOnSave) {
      return;
    }

    if (!this.isProjectSourcePath(doc.uri.fsPath, cfg)) {
      return;
    }
    this.pendingAutoPaths.add(path.resolve(doc.uri.fsPath));

    if (this.autoSyncTimer) {
      clearTimeout(this.autoSyncTimer);
    }

    this.autoSyncTimer = setTimeout(() => {
      const paths = Array.from(this.pendingAutoPaths);
      this.pendingAutoPaths.clear();

      void this.syncSavedPaths(paths);
    }, Math.max(100, cfg.autoSyncDebounceMs));
  }

  private async syncSavedPaths(paths: string[]): Promise<void> {
    try {
      if (!this.canUseStudioPushPipeline()) {
        await this.serve({ silent: true });
      }
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      this.output.appendLine(`[renium] sync on save could not start the Studio connection: ${message}`);
      this.output.show(true);
      vscode.window.showErrorMessage(`Sync on save failed. ${message}`);
      return;
    }
    await this.pushEditorPathsNow(paths, {
      force: true,
      taskName: "Sync on save",
    }).catch(() => undefined);
  }

  private async runEditorPush(
    changedPaths: string[],
    cfg: SyncConfig,
    options: EditorPushOptions = {},
  ): Promise<EditorPushOutcome> {
    const command = cfg.cliPath;
    ensureFileExists(command);
    const bridgeWaitSeconds = editorBridgeWaitSeconds(cfg);
    const verifySources = options.fullSync !== true
      && (options.verifySources === true || cfg.verifyEditorPushSources);
    const changedPathArgs = options.fullSync === true
      ? []
      : changedPaths.map((changedPath) => this.editorChangedPathArg(changedPath, cfg.projectRoot));
    const targetSettingsId = typeof options.targetSettingsId === "string" ? options.targetSettingsId.trim() : "";
    const targetSettingsIds = [
      ...(targetSettingsId.length > 0 ? [targetSettingsId] : []),
      ...(Array.isArray(options.targetSettingsIds) ? options.targetSettingsIds : []),
    ]
      .map((value) => String(value).trim())
      .filter((value) => value.length > 0);
    const uniqueTargetSettingsIds = [...new Set(targetSettingsIds)];
    const targetProperties = [
      ...(typeof options.targetProperty === "string" ? [options.targetProperty] : []),
      ...(Array.isArray(options.targetProperties) ? options.targetProperties : []),
    ]
      .map((value) => String(value).trim())
      .filter((value) => value.length > 0);
    const parameters = {
      bridgeWaitSeconds,
      bridgePorts: cfg.bridgePorts,
      changedPaths: changedPathArgs,
      targetSettingsIds: uniqueTargetSettingsIds,
      targetProperties: [...new Set(targetProperties)],
      verifySources,
      upsertInstancesOnly: options.upsertInstancesOnly === true,
      overridePackages: this.effectiveLiveSyncConfig(cfg).overridePackages,
      ...(cfg.linkSync.cacheDir.length > 0 ? { linkCacheDir: cfg.linkSync.cacheDir } : {}),
      destructive: options.fullSync === true,
    };
    const result = options.fullSync === true
      ? await this.runReviewedAutomationOperation(
        command,
        cfg,
        "editor-push",
        AUTOMATION_OP.push,
        parameters,
        { quietWait: true },
      )
      : await this.runAutomationOperation(
        command,
        cfg,
        "editor-push",
        AUTOMATION_OP.push,
        parameters,
        { quietWait: true, edit: true },
      );

    const skipped = result.automationError?.c === "review_skipped";
    if (result.code !== 0 && !skipped) {
      throw commandFailure(result, "Editor push");
    }
    const summary = parseEditorPushSummary(result.output, result.result);
    if (skipped || summary?.skippedByReview === true) {
      this.output.appendLine("[renium] editor push was skipped in Studio and remains pending");
      return "skipped";
    }
    if (!summary) {
      throw new Error("Editor push did not return a Studio apply result.");
    }
    if (typeof summary.note === "string") {
      this.output.appendLine(`[renium] ${summary.note}`);
    }
    const sourceVerified = summaryNumber(summary, "sourceVerified");
    const sourceVerifyFailed = summaryNumber(summary, "sourceVerifyFailed");
    const errors = summaryNumber(summary, "errors");
    if (summary.ok === false || errors > 0 || sourceVerifyFailed > 0) {
      throw rejectedPush(summary, "the project files");
    }
    const existingSourceSaves = changedPaths.filter((changedPath) => isLuaSourcePath(changedPath) && fs.existsSync(changedPath)).length;
    if (verifySources && existingSourceSaves > 0 && sourceVerified < existingSourceSaves) {
      this.output.appendLine(
        `[renium] editor push verification warning: verified ${sourceVerified}/${existingSourceSaves} saved Lua source file(s).`,
      );
    }
    return "applied";
  }

  public onConfigurationChanged(event?: vscode.ConfigurationChangeEvent): Promise<void> {
    if (!event || event.affectsConfiguration("renium.automaticUpdateChecks")) {
      this.scheduleAutomaticUpdateCheck();
    }
    const apply = this.configurationChangeQueue.then(() => this.applyConfigurationChanged(event));
    this.configurationChangeQueue = apply.catch(() => undefined);
    return apply.catch((error) => {
      const message = error instanceof Error ? error.message : String(error);
      this.output.appendLine(`[renium] configuration reload failed: ${message}`);
      void vscode.window.showErrorMessage(`Could not reload Renium configuration. ${message}`);
    });
  }

  private async applyConfigurationChanged(event?: vscode.ConfigurationChangeEvent): Promise<void> {
    if (!pickWorkspaceRoot()) {
      this.liveSyncStopRequested = true;
      this.daemonFileSyncEnabled = false;
      this.daemonFileSyncError = undefined;
      if (this.daemonFileSyncRestartTimer) {
        clearTimeout(this.daemonFileSyncRestartTimer);
        this.daemonFileSyncRestartTimer = undefined;
      }
      if (this.daemonFileSyncStatusTimer) {
        clearTimeout(this.daemonFileSyncStatusTimer);
        this.daemonFileSyncStatusTimer = undefined;
      }
      await this.disposeLiveSyncRuntime();
      await this.stopBridgeDaemon();
      this.editorLiveSyncRuntimeEnabled = false;
      this.daemonPendingCount = 0;
      this.configuredProjectRoot = undefined;
      this.liveSyncProjectRoot = undefined;
      this.projectRootConfigurationSnapshot = {};
      this.updateStatusBar();
      return;
    }
    const cfg = this.getConfig();
    const editorLiveSyncChanged = event?.affectsConfiguration("renium.editorLiveSyncEnabled") === true;
    const studioLiveSyncChanged = !event || event.affectsConfiguration("renium.studioLiveSyncEnabled");
    const projectRootChanged = event?.affectsConfiguration("renium.projectRoot") === true
      || (this.configuredProjectRoot !== undefined
        && filesystemPathKey(this.configuredProjectRoot) !== filesystemPathKey(cfg.projectRoot));
    if (!this.configuredProjectRoot) {
      this.configuredProjectRoot = cfg.projectRoot;
      this.projectRootConfigurationSnapshot = this.captureProjectRootConfiguration();
      this.daemonPendingCount = 0;
      this.resetProjectScopedCaches();
      await this.configureLuauSourcemapForEditor(vscode.window.activeTextEditor);
      await vscode.commands.executeCommand("renium.fileExplorer.switchProject");
      this.ensureAgentInstructions(cfg.experienceRoot);
      this.packages.resumePendingSources(cfg.projectRoot, this.experienceGeneration, 1000);
    } else if (projectRootChanged) {
      const previousRoot = this.configuredProjectRoot;
      if (
        previousRoot !== undefined
        && filesystemPathKey(previousRoot) === filesystemPathKey(cfg.projectRoot)
      ) {
        this.configuredProjectRoot = cfg.projectRoot;
        this.projectRootConfigurationSnapshot = this.captureProjectRootConfiguration();
      } else {
        const previousConfiguration = this.projectRootConfigurationSnapshot;
        const previousState = this.captureProjectSyncState(previousRoot);
        const resumeLiveSync = !!(
          this.liveSyncStartPromise
          || this.editorLiveSyncRuntimeEnabled
        );
        this.experienceChangeInProgress = true;
        let explorerPrepared = false;
        try {
          await this.queue.catch(() => undefined);
          this.experienceGeneration += 1;
          await this.stopConsoleFollow();
          await vscode.commands.executeCommand("renium.fileExplorer.prepareProjectSwitch");
          explorerPrepared = true;
          if (previousRoot) {
            await terminateProcessesForOwner(projectProcessOwner(previousRoot));
          }
          if (this.liveSyncProjectRoot !== undefined) {
            await this.disposeLiveSyncRuntime();
          }
          this.daemonPendingCount = 0;
          if (previousRoot) {
            invalidateProjectSourceGraph(previousRoot);
          }
          invalidateProjectSourceGraph(cfg.projectRoot);
          this.configuredProjectRoot = cfg.projectRoot;
          if (resumeLiveSync) {
            this.liveSyncProjectRoot = cfg.projectRoot;
          }
          this.projectRootConfigurationSnapshot = this.captureProjectRootConfiguration();
          this.resetProjectScopedCaches();
          await this.configureLuauSourcemapForEditor(vscode.window.activeTextEditor);
          await vscode.commands.executeCommand("renium.fileExplorer.switchProject");
          explorerPrepared = false;
          this.ensureAgentInstructions(cfg.experienceRoot);
          this.packages.resumePendingSources(
            cfg.projectRoot,
            this.experienceGeneration,
            1000,
          );
        } catch (error) {
          await this.restoreProjectRootConfiguration(previousConfiguration);
          this.restoreProjectSyncState(previousState);
          if (previousRoot) {
            invalidateProjectSourceGraph(previousRoot);
          }
          if (explorerPrepared) {
            await vscode.commands.executeCommand("renium.fileExplorer.switchProject");
            explorerPrepared = false;
          } else {
            await vscode.commands.executeCommand("renium.fileExplorer.cancelProjectSwitch");
          }
          await this.configureLuauSourcemapForEditor(vscode.window.activeTextEditor);
          if (this.bridgeServeRequested && !this.isBridgeDaemonRunning()) {
            await this.serve({ silent: true, bestEffort: true });
          }
          if (resumeLiveSync) {
            await this.startLiveSync({ silent: true, bestEffort: true });
          }
          if (previousRoot) {
            this.packages.resumePendingSources(
              previousRoot,
              this.experienceGeneration,
            );
          }
          throw error;
        } finally {
          if (explorerPrepared) {
            await vscode.commands.executeCommand("renium.fileExplorer.cancelProjectSwitch");
          }
          this.experienceChangeInProgress = false;
        }
      }
    }
    const bridgeConfigChanged = !event || [
      "renium.cliPath",
      "renium.projectRoot",
      "renium.bridgeWaitSeconds",
      "renium.bridgePorts",
    ].some((key) => event.affectsConfiguration(key));
    if (bridgeConfigChanged) {
      await this.stopConsoleFollow();
    }
    if (bridgeConfigChanged) {
      await this.stopBridgeDaemon();
      if (this.bridgeServeRequested) {
        void this.serve({ silent: true, bestEffort: true });
      } else if (cfg.editorLiveSyncEnabled && this.editorLiveSyncRuntimeEnabled) {
        void this.prewarmPersistentBridgeDaemon("configuration");
      }
    }
    if (!cfg.editorLiveSyncEnabled && this.editorLiveSyncRuntimeEnabled) {
      await this.disposeLiveSyncRuntime();
      if (!this.bridgeServeRequested) {
        await this.stopBridgeDaemon();
      }
    }
    if (
      (editorLiveSyncChanged || projectRootChanged) &&
      cfg.editorLiveSyncEnabled &&
      !this.editorLiveSyncRuntimeEnabled &&
      !this.liveSyncStartPromise
    ) {
      void this.startLiveSync({ silent: true, bestEffort: true });
    }
    if (cfg.editorLiveSyncEnabled && this.editorLiveSyncRuntimeEnabled && !this.liveSyncStartupInProgress) {
      const initialState = studioLiveSyncChanged
        ? await this.setDaemonFileSync(cfg, true)
        : undefined;
      if (cfg.studioLiveSyncEnabled) {
        void this.startStudioLiveSyncRuntime(cfg, { bestEffort: true, initialState });
      } else {
        await this.stopStudioLiveSyncRuntime();
      }
    }
    if (!event || event.affectsConfiguration("renium.gitSync") || event.affectsConfiguration("renium.projectRoot")) {
      void this.git.refreshView();
    }
    if (
      !event
      || event.affectsConfiguration("renium.link")
      || event.affectsConfiguration("renium.projectRoot")
    ) {
      this.packages.invalidateLinkStatusCache();
    }
    this.updateStatusBar();
  }

  public async prewarmPersistentBridgeDaemon(reason = "activation"): Promise<void> {
    const cfg = this.getConfig();
    if (!this.bridgeServeRequested && !(cfg.editorLiveSyncEnabled && this.editorLiveSyncRuntimeEnabled)) {
      return;
    }
    if (!fs.existsSync(cfg.cliPath)) {
      this.output.appendLine(
        `[renium] bridge daemon prewarm skipped (${reason}): CLI does not exist yet: ${cfg.cliPath}`,
      );
      return;
    }

    try {
      await this.automationClient.ensure(cfg.cliPath, cfg);
      this.output.appendLine(`[renium] bridge daemon prewarm ready (${reason})`);
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err);
      this.output.appendLine(`[renium] bridge daemon prewarm skipped (${reason}): ${message}`);
    }
  }

  private async toggleAutoSyncOnSave(): Promise<void> {
    const cfg = vscode.workspace.getConfiguration("renium");
    const enabled = cfg.get<boolean>("autoSyncOnSave", false);
    await cfg.update("autoSyncOnSave", !enabled, vscode.ConfigurationTarget.Workspace);

    this.updateStatusBar();
    vscode.window.showInformationMessage(`Auto sync on save ${!enabled ? "enabled" : "disabled"}.`);
  }

  private async enqueue(taskName: string, task: () => Promise<void>): Promise<void> {
    if (this.experienceChangeInProgress) {
      void vscode.window.showWarningMessage("Wait for the place change to finish.");
      return;
    }
    const generation = this.experienceGeneration;
    const run = async (): Promise<void> => {
      if (generation !== this.experienceGeneration || this.experienceChangeInProgress) {
        return;
      }
      try {
        this.setActiveTask(taskName);
        await task();
      } catch (err) {
        if (err instanceof vscode.CancellationError) {
          return;
        }
        const failure = err instanceof Error ? err : new Error(String(err));
        this.output.appendLine(`[renium] task failed: ${taskName}: ${failure.message}`);
        this.output.show(true);
        vscode.window.showErrorMessage(`${taskName} failed. ${failure.message}`);
        shownFailures.add(failure);
        throw failure;
      } finally {
        this.setActiveTask(undefined);
      }
    };

    const queued = this.queue.catch(() => undefined).then(run);
    this.queue = queued.catch(() => undefined);
    await queued;
  }

  private async runExport(options: {
    services: string[];
    notifyOnSuccess: boolean;
    reason: string;
    quietLog?: boolean;
    destructive?: boolean;
  }): Promise<CommandRunResult> {
    const cfg = this.getConfig();
    const selectedServices = normalizeServices(options.services, cfg.services);
    const command = cfg.cliPath;
    ensureFileExists(command);

    const quietLog = options.quietLog === true;
    if (!quietLog) {
      this.output.show(false);
      this.logResolvedConfig(cfg);
      this.output.appendLine(
        `[renium] export daemon command: ${command} bd -w ${Math.max(1, cfg.bridgeWaitSeconds)} -P ${cfg.bridgePorts}`,
      );
    }

    const operation = AUTOMATION_OP.pull;
    const parameters = {
      services: selectedServices,
      bridgeWaitSeconds: editorBridgeWaitSeconds(cfg),
      bridgePorts: cfg.bridgePorts,
      destructive: options.destructive === true,
    };
    const result = options.destructive === true
      ? await this.runReviewedAutomationOperation(
        command,
        cfg,
        "pull",
        operation,
        parameters,
        { quietWait: quietLog },
      )
      : await this.runAutomationOperation(
        command,
        cfg,
        "export",
        operation,
        parameters,
        { quietWait: quietLog },
      );
    if (result.code !== 0) {
      throw commandFailure(result, "Export");
    }

    if (options.notifyOnSuccess) {
      await executeCommandBestEffort("renium.fileExplorer.refreshServices", selectedServices);
    }

    const pulled = recordValue(result.result) ?? {};
    if (typeof pulled.next === "string") {
      this.output.appendLine(`[renium] ${pulled.next}`);
    }
    if (options.notifyOnSuccess && options.reason) {
      vscode.window.showInformationMessage(`${options.reason}.${pullNote(pulled)}`);
    }
    return result;
  }

  private runAutomationOperation(
    command: string,
    cfg: SyncConfig,
    label: string,
    op: number,
    parameters: Record<string, unknown>,
    options: { quietWait?: boolean; timeoutMs?: number; edit?: boolean; poll?: boolean } = {},
  ): Promise<CommandRunResult> {
    return this.automationClient.runOperation(command, cfg, label, op, parameters, options);
  }

  private runReviewedAutomationOperation(
    command: string,
    cfg: SyncConfig,
    label: string,
    op: number,
    parameters: Record<string, unknown>,
    options: { quietWait?: boolean; timeoutMs?: number } = {},
  ): Promise<CommandRunResult> {
    return this.automationClient.runReviewedOperation(command, cfg, label, op, parameters, options);
  }

  private isBridgeDaemonRunning(): boolean {
    return this.automationClient.isRunning();
  }

  private stopBridgeDaemon(reason?: Error): Promise<void> {
    return this.automationClient.stop(reason);
  }

  public async detectedCliVersion(cliPath: string): Promise<string | undefined> {
    const result = await this.runCommand(
      cliPath,
      ["--version"],
      path.dirname(cliPath),
      "CLI version check",
      10,
      { quietLog: true, timeoutMs: 5_000 },
    );
    if (result.code !== 0) {
      return undefined;
    }
    return result.output.match(/(\d+\.\d+\.\d+)/)?.[1];
  }

  private runCommand(
    command: string,
    args: string[],
    cwd: string,
    label: string,
    progressHeartbeatSeconds: number,
    options: { quietLog?: boolean; timeoutMs?: number } = {},
  ): Promise<CommandRunResult> {
    return new Promise<CommandRunResult>((resolve, reject) => {
      const quietLog = options.quietLog === true;
      const timeoutMs = Math.max(
        1_000,
        Math.min(MAX_COMMAND_TIMEOUT_MS, Math.floor(Number(options.timeoutMs) || DEFAULT_COMMAND_TIMEOUT_MS)),
      );
      const launchedAt = Date.now();
      let lastOutputAt = launchedAt;
      let sawOutput = false;
      let capturedOutput = "";
      let settled = false;
      let timedOut = false;
      let heartbeatTimer: NodeJS.Timeout | undefined;
      let timeoutTimer: NodeJS.Timeout | undefined;
      let child: childProcess.ChildProcess;

      const appendOutput = (text: string): void => {
        capturedOutput += text;
        if (capturedOutput.length > 8_000_000) {
          capturedOutput = capturedOutput.slice(-8_000_000);
        }
      };
      const cleanup = (): void => {
        if (heartbeatTimer) {
          clearInterval(heartbeatTimer);
          heartbeatTimer = undefined;
        }
        if (timeoutTimer) {
          clearTimeout(timeoutTimer);
          timeoutTimer = undefined;
        }
      };
      const finish = (code: number): void => {
        if (settled) {
          return;
        }
        settled = true;
        cleanup();
        const elapsedSec = ((Date.now() - launchedAt) / 1000).toFixed(1);
        if (!quietLog || code !== 0) {
          this.output.appendLine(`[renium] ${label}: exited code=${code} after ${elapsedSec}s`);
        }
        resolve({ code, output: capturedOutput });
      };
      const fail = (err: Error): void => {
        if (settled) {
          return;
        }
        settled = true;
        cleanup();
        reject(err);
      };

      try {
        child = spawnTrackedProcess(command, args, cwd).child;
      } catch (err) {
        fail(err instanceof Error ? err : new Error(String(err)));
        return;
      }
      if (!quietLog) {
        this.output.appendLine(
          `[renium] ${label}: spawned pid=${child.pid ?? "unknown"} at ${new Date(launchedAt).toISOString()}`,
        );
      }

      const heartbeatMs = Math.max(2, Math.round(progressHeartbeatSeconds)) * 1000;
      heartbeatTimer = quietLog
        ? undefined
        : setInterval(() => {
          const now = Date.now();
          const elapsedSec = ((now - launchedAt) / 1000).toFixed(1);
          const idleSec = ((now - lastOutputAt) / 1000).toFixed(1);
          if (!sawOutput) {
            this.output.appendLine(`[renium] ${label}: waiting for first output (${elapsedSec}s elapsed)`);
          } else {
            this.output.appendLine(`[renium] ${label}: still running (${elapsedSec}s elapsed, idle ${idleSec}s)`);
          }
        }, heartbeatMs);

      timeoutTimer = setTimeout(() => {
        timedOut = true;
        appendOutput(`\n[renium] ${label}: timed out after ${Math.round(timeoutMs / 1000)}s; terminating the process.\n`);
        void terminateProcess(child).finally(() => finish(124));
      }, timeoutMs);

      this.bindProcessOutput(child, path.basename(command), () => {
        sawOutput = true;
        lastOutputAt = Date.now();
      }, (text) => {
        appendOutput(text);
      }, { quietLog });

      child.on("error", (err) => {
        fail(err);
      });
      child.on("close", (code) => {
        finish(timedOut ? 124 : code ?? 130);
      });
    });
  }

  private bindProcessOutput(
    child: childProcess.ChildProcess,
    prefix: string,
    onActivity?: () => void,
    onChunk?: (text: string) => void,
    options: { quietLog?: boolean } = {},
  ): void {
    // A chunk can end inside a multi-byte character; the stream decodes
    // across chunk borders, where a toString per chunk would damage it.
    child.stdout?.setEncoding("utf8");
    child.stderr?.setEncoding("utf8");
    child.stdout?.on("data", (data: Buffer | string) => {
      onActivity?.();
      onChunk?.(data.toString());
      if (!options.quietLog) {
        this.output.append(prefixProcessOutput(prefix, data));
      }
    });

    child.stderr?.on("data", (data: Buffer | string) => {
      onActivity?.();
      onChunk?.(data.toString());
      if (!options.quietLog) {
        this.output.append(prefixProcessOutput(`${prefix}:err`, data));
      }
    });
  }

  public settingsStoreViewerCli(): { cliPath: string; cwd: string } | undefined {
    if (!pickWorkspaceRoot()) {
      return undefined;
    }
    const cfg = this.getConfig();
    if (!cfg.cliPath) {
      return undefined;
    }
    return { cliPath: cfg.cliPath, cwd: cfg.projectRoot };
  }

  private getConfig(): SyncConfig {
    return this.configResolver.get(this.studioRuntimeSettings);
  }

  private tryGetConfig(): SyncConfig | undefined {
    return this.configResolver.tryGet(this.studioRuntimeSettings);
  }

  private logResolvedConfig(config: SyncConfig): void {
    this.configResolver.log(config);
  }

  private getWorkspaceRoot(): string {
    return this.configResolver.workspaceRoot();
  }

  private sourceRoot(cfg: SyncConfig): string {
    return path.join(cfg.projectRoot, cfg.srcDir);
  }

  private isProjectSourcePath(
    filePath: string,
    cfg: SyncConfig,
    sourceGraph = loadProjectSourceGraph(cfg.projectRoot),
  ): boolean {
    if (sourceGraph.ignored.some((ignored) => isPathInside(filePath, ignored))) {
      return false;
    }
    return sourceGraph.files.some((location) =>
      filesystemPathKey(filePath) === filesystemPathKey(location))
      || sourceGraph.directories.some((location) => isPathInside(filePath, location));
  }

  private sourceLocationIsFile(location: string): boolean {
    try {
      return fs.statSync(location).isFile();
    } catch {
      return path.extname(location) !== "";
    }
  }

  private sourceOwnersForPath(
    filePath: string,
    sourceGraph: ProjectSourceGraph,
  ): ProjectSourceOwner[] {
    const matches = sourceGraph.owners.filter((owner) =>
      this.sourceLocationIsFile(owner.location)
        ? filesystemPathKey(filePath) === filesystemPathKey(owner.location)
        : isPathInside(filePath, owner.location));
    const specificity = matches.reduce(
      (maximum, owner) => Math.max(maximum, path.resolve(owner.location).split(path.sep).length),
      0,
    );
    return matches.filter((owner) =>
      path.resolve(owner.location).split(path.sep).length === specificity);
  }

  private servicesForProjectSourcePath(
    filePath: string,
    cfg: SyncConfig,
    sourceGraph = loadProjectSourceGraph(cfg.projectRoot),
  ): string[] {
    if (!this.isProjectSourcePath(filePath, cfg, sourceGraph)) {
      return [];
    }
    const matches = this.sourceOwnersForPath(filePath, sourceGraph);
    if (matches.length === 0) {
      return [];
    }
    const byLower = new Map(cfg.services.map((service) => [service.toLowerCase(), service]));
    const services = new Set<string>();
    let ambiguous = false;
    for (const owner of matches) {
      const fixed = owner.target[0];
      if (fixed) {
        const service = byLower.get(fixed.toLowerCase());
        if (service) {
          services.add(service);
        }
        continue;
      }
      if (this.sourceLocationIsFile(owner.location)) {
        ambiguous = true;
        continue;
      }
      const relative = path.relative(owner.location, filePath);
      const component = relative.split(path.sep)[0];
      const first = owner.storeFiles ? component.replace(/\.renium$/i, "") : component;
      const service = first && first !== "." ? byLower.get(first.toLowerCase()) : undefined;
      if (service) {
        services.add(service);
      } else {
        ambiguous = true;
      }
    }
    return ambiguous && services.size === 0 ? [...cfg.services] : [...services];
  }

  private comparePathsForStableOrder(a: string, b: string): number {
    const left = filesystemPathKey(a);
    const right = filesystemPathKey(b);
    return left < right ? -1 : left > right ? 1 : 0;
  }

  private editorChangedPathArg(filePath: string, projectRoot: string): string {
    if (!isPathInside(filePath, projectRoot)) {
      return filePath;
    }
    return path.relative(projectRoot, filePath);
  }
  private updateStatusBar(): void {
    const experienceRoot = this.configuredExperienceRoot();
    const placeAlias = experienceRoot ? activeExperienceAlias(experienceRoot) : undefined;
    const statusText = placeAlias ? `Renium - ${placeAlias}` : "Renium";
    const placeTooltip = placeAlias ? ` for ${placeAlias}` : "";
    const pendingCount = this.daemonPendingCount;
    const pendingText = pendingCount > 0 ? ` (${pendingCount})` : "";
    const pendingTooltip = pendingCount > 0
      ? `; ${pendingCount} editor change${pendingCount === 1 ? "" : "s"} waiting`
      : "";
    if (this.activeTaskName) {
      this.statusItem.text = `$(sync~spin) ${statusText}${pendingText}`;
      this.statusItem.tooltip = `${this.activeTaskName} in progress${placeTooltip}${pendingTooltip}`;
      return;
    }

    if (this.daemonFileSyncError) {
      this.statusItem.text = `$(error) ${statusText}${pendingText}`;
      this.statusItem.tooltip = `Live sync needs attention${placeTooltip}: ${this.daemonFileSyncError}`;
      return;
    }

    const config = vscode.workspace.getConfiguration("renium");
    const autoEnabled = config.get<boolean>("autoSyncOnSave", false);
    const liveSyncEnabled = this.editorLiveSyncRuntimeEnabled;

    if (liveSyncEnabled) {
      this.statusItem.text = `$(sync~spin) ${statusText}${pendingText}`;
      this.statusItem.tooltip = `Live sync running${placeTooltip}${pendingTooltip}`;
      return;
    }

    if (this.bridgeServeRequested && this.isBridgeDaemonRunning()) {
      this.statusItem.text = `$(radio-tower) ${placeAlias ? `Serving - ${placeAlias}` : "Serving"}${pendingText}`;
      this.statusItem.tooltip = `Bridge server is running${placeTooltip}; Studio plugin can connect${pendingTooltip}`;
      return;
    }

    if (autoEnabled) {
      this.statusItem.text = `$(sync) ${statusText}${pendingText}`;
      this.statusItem.tooltip = `Auto sync on save is enabled${placeTooltip}${pendingTooltip}`;
      return;
    }

    this.statusItem.text = `$(sync) ${statusText}${pendingText}`;
    this.statusItem.tooltip = `${placeAlias ? `Open Renium menu for ${placeAlias}` : "Open Renium menu"}${pendingTooltip}`;
  }

  private setActiveTask(taskName: string | undefined): void {
    this.activeTaskName = taskName;
    this.updateStatusBar();
  }

  private disposeLiveSyncRuntime(): Promise<void> {
    const importDrain = this.stopStudioLiveSyncRuntime();
    if (this.liveSyncGraphRefreshTimer) {
      clearTimeout(this.liveSyncGraphRefreshTimer);
      this.liveSyncGraphRefreshTimer = undefined;
    }
    return importDrain;
  }

  private scheduleLiveSyncGraphRefresh(projectRoot: string): void {
    if (this.liveSyncGraphRefreshTimer) {
      clearTimeout(this.liveSyncGraphRefreshTimer);
    }
    this.liveSyncGraphRefreshTimer = setTimeout(() => {
      this.liveSyncGraphRefreshTimer = undefined;
      void this.restartLiveSyncAfterGraphChange(projectRoot);
    }, 100);
  }

  private async restartLiveSyncAfterGraphChange(projectRoot: string): Promise<void> {
    if (this.liveSyncGraphRefreshRunning) {
      this.liveSyncGraphRefreshPending = true;
      return;
    }
    this.liveSyncGraphRefreshRunning = true;
    try {
      const cfg = this.tryGetConfig();
      if (!cfg || filesystemPathKey(cfg.projectRoot) !== filesystemPathKey(projectRoot)) {
        return;
      }
      invalidateProjectSourceGraph(projectRoot);
      await vscode.commands.executeCommand("renium.fileExplorer.refreshProjectGraph");
      if (this.liveSyncStartupInProgress) {
        this.liveSyncGraphRefreshPending = true;
        return;
      }
    } finally {
      this.liveSyncGraphRefreshRunning = false;
      if (this.liveSyncGraphRefreshPending && !this.liveSyncStartupInProgress) {
        this.liveSyncGraphRefreshPending = false;
        this.scheduleLiveSyncGraphRefresh(projectRoot);
      }
    }
  }

  public onProjectGraphChanged(projectRoot: string): void {
    const cfg = this.getConfig();
    if (filesystemPathKey(projectRoot) !== filesystemPathKey(cfg.projectRoot)) {
      return;
    }
    invalidateProjectSourceGraph(projectRoot);
    this.packages.invalidateLinkStatusCache();
    if (this.editorLiveSyncRuntimeEnabled && !this.liveSyncGraphRefreshRunning) {
      this.scheduleLiveSyncGraphRefresh(projectRoot);
    }
  }

  public async shutdown(): Promise<void> {
    await this.disposeLiveSyncRuntime();
    await this.stopConsoleFollow({ releaseServe: false });
    await this.stopBridgeDaemon();
    await terminateAllProcesses();
    this.dispose();
  }

  public async discardPendingEditorChanges(): Promise<void> {
    const count = this.daemonPendingCount;
    if (count === 0) {
      vscode.window.showInformationMessage("No editor changes are pending.");
      return;
    }
    await this.runDaemonPendingOperation(AUTOMATION_OP.discardPending);
    vscode.window.showInformationMessage(
      count === 1
        ? "Discarded one pending editor change."
        : `Discarded ${count} pending editor changes.`,
    );
  }

  public async retryPendingEditorChanges(): Promise<void> {
    if (this.daemonPendingCount === 0) {
      vscode.window.showInformationMessage("No editor changes are pending.");
      return;
    }
    if (!this.editorLiveSyncRuntimeEnabled) {
      await this.startLiveSync({ silent: true });
    }
    await this.runDaemonPendingOperation(AUTOMATION_OP.retryPending);
  }

  private async runDaemonPendingOperation(operation: number): Promise<void> {
    const cfg = this.getConfig();
    const result = await this.runAutomationOperation(
      cfg.cliPath,
      cfg,
      operation === AUTOMATION_OP.retryPending ? "live-sync-retry" : "live-sync-discard",
      operation,
      {
        bridgeWaitSeconds: editorBridgeWaitSeconds(cfg),
        bridgePorts: cfg.bridgePorts,
        contextBound: true,
        manageFiles: true,
      },
      { quietWait: true },
    );
    if (result.code !== 0) {
      throw new Error(result.automationError?.m ?? "Could not update pending live-sync changes.");
    }
    this.updateDaemonFileSyncStatus(recordValue(result.result)?.daemon, cfg);
  }

  private async setEditorLiveSyncEnabled(enabled: boolean): Promise<void> {
    this.editorLiveSyncRuntimeEnabled = enabled;
    const cfg = vscode.workspace.getConfiguration("renium");
    if (cfg.get<boolean>("editorLiveSyncEnabled", false) !== enabled) {
      await cfg.update("editorLiveSyncEnabled", enabled, vscode.ConfigurationTarget.Workspace);
    }
    this.updateStatusBar();
  }
}

let activeController: RobloxSyncController | undefined;
let activeFileExplorerController: FileExplorerController | undefined;

export function activate(context: vscode.ExtensionContext): void {
  const bundledCliPath = bundledReniumCliPath(context.extensionPath);
  if (fs.existsSync(bundledCliPath)) {
    context.environmentVariableCollection.prepend("PATH", `${path.dirname(bundledCliPath)}${path.delimiter}`);
  } else {
    context.environmentVariableCollection.delete("PATH");
  }
  chooseProjectFolder(editorProjectFolder(vscode.window.activeTextEditor));
  const controller = new RobloxSyncController(context);
  context.subscriptions.push(watchStudioAudioSettings(
    mode => controller.applyGlobalStudioAudio(mode),
    error => { void vscode.window.showErrorMessage(`Studio audio: ${error instanceof Error ? error.message : String(error)}`); },
  ));
  if (process.platform === "win32") {
    context.subscriptions.push(watchStudioFpsSettings(
      mode => controller.applyGlobalStudioFps(mode),
      error => { void vscode.window.showErrorMessage(`Studio FPS: ${String(error)}`); },
    ));
  }
  activeController = controller;
  controller.scheduleAutomaticUpdateCheck();
  void (async () => {
    const cli = controller.settingsStoreViewerCli();
    const extensionVersion = String(context.extension.packageJSON.version ?? "");
    if (cli && extensionVersion && fs.existsSync(cli.cliPath)) {
      const cliVersion = await controller.detectedCliVersion(cli.cliPath);
      if (cliVersion && cliVersion !== extensionVersion) {
        void vscode.window.showWarningMessage(
            `This extension is v${extensionVersion} but ${CLI_BINARY} is v${cliVersion}. Update whichever is older so they match. Syncing may misbehave until then.`,
        );
      }
    }
  })().catch(() => undefined);
  const fileExplorerController = new FileExplorerController(context, controller.git.actions());
  activeFileExplorerController = fileExplorerController;
  const linkDecorationProvider = new LinkDecorationProvider(controller.packages);
  let packagesProvider: PackagesTreeProvider;
  const packageScriptProvider = new PackageScriptContentProvider((linkId, nodeKey) =>
    packagesProvider.packageScriptSourceFor(linkId, nodeKey),
  );
  const packageScriptDecorationProvider = new PackageScriptDecorationProvider();
  packagesProvider = new PackagesTreeProvider(
    controller.packages,
    context.extensionUri,
    packageScriptProvider,
    (link) => fileExplorerController.setExternalPackageDrag(link),
  );
  const packagesTreeView = vscode.window.createTreeView("renium.packages", {
    treeDataProvider: packagesProvider,
    dragAndDropController: packagesProvider,
    showCollapseAll: false,
  });
  const clearPackageTreeSelection = (): void => {
    const selectedPackage = packagesTreeView.selection[0];
    if (!selectedPackage) {
      return;
    }
    void (async () => {
      await executeCommandBestEffort("list.clear");
      setTimeout(() => {
        const currentSelection = packagesTreeView.selection[0];
        if (currentSelection && currentSelection !== selectedPackage) {
          return;
        }
        packagesProvider.clearSelection(selectedPackage);
        setTimeout(() => {
          void packagesProvider.restoreExpansion(packagesTreeView);
        }, 0);
      }, 0);
    })();
  };
  const packageTabKey = (tab: OpenPackageScriptTab): string => `${tab.linkId}\u0000${tab.nodeKey}`;
  const openPackageScriptTabs = (): OpenPackageScriptTab[] => {
    const tabs = new Map<string, OpenPackageScriptTab>();
    for (const group of vscode.window.tabGroups.all) {
      for (const tab of group.tabs) {
        for (const uri of tabInputUris(tab.input)) {
          const info = packageScriptUriInfo(uri);
          if (info) {
            tabs.set(packageTabKey(info), info);
          }
        }
      }
    }
    return Array.from(tabs.values());
  };
  const persistOpenPackageScriptTabs = (): void => {
    void context.workspaceState.update(RENIUM_OPEN_PACKAGE_SCRIPT_TABS_STATE_KEY, openPackageScriptTabs());
  };
  const restoreOpenPackageScriptTabs = async (): Promise<void> => {
    const raw = context.workspaceState.get<unknown>(RENIUM_OPEN_PACKAGE_SCRIPT_TABS_STATE_KEY, []);
    const saved = (Array.isArray(raw) ? raw : [])
      .map((value): OpenPackageScriptTab | undefined => {
        const record = value as { linkId?: unknown; nodeKey?: unknown };
        const linkId = typeof record.linkId === "string" ? record.linkId.trim() : "";
        const nodeKey = typeof record.nodeKey === "string" ? record.nodeKey.trim() : "";
        return linkId && nodeKey ? { linkId, nodeKey } : undefined;
      })
      .filter((value): value is OpenPackageScriptTab => !!value);
    if (saved.length === 0) {
      return;
    }
    const alreadyOpen = new Set(openPackageScriptTabs().map(packageTabKey));
    for (const tab of saved) {
      if (alreadyOpen.has(packageTabKey(tab))) {
        continue;
      }
      await packagesProvider.openPackageScriptByKey(tab.linkId, tab.nodeKey, {
        preview: false,
        preserveFocus: true,
      });
    }
    persistOpenPackageScriptTabs();
  };

  const resolveViewerCli = () => controller.settingsStoreViewerCli();
  context.subscriptions.push(
    controller,
    fileExplorerController,
    vscode.window.onDidChangeActiveTextEditor((editor) => {
      void controller.followEditor(editor);
    }),
    registerStoreDiff(resolveViewerCli),
    vscode.window.registerCustomEditorProvider(
      SettingsStoreEditorProvider.viewType,
      new SettingsStoreEditorProvider(
        context.extensionUri,
        resolveViewerCli,
        (node) => fileExplorerController.showSettingsStorePropertiesReadonly(node),
      ),
      { supportsMultipleEditorsPerDocument: true, webviewOptions: { retainContextWhenHidden: true } },
    ),
    registerCommand("renium.openMenu", () => controller.openMenu()),
    registerCommand("renium.collab.start", () => controller.collaboration.start()),
    registerCommand("renium.collab.join", () => controller.collaboration.join()),
    registerCommand("renium.collab.stop", () => controller.collaboration.stop()),
    registerCommand("renium.collab.copyInvite", () => controller.collaboration.copyInvite()),
    registerCommand("renium.collab.menu", () => controller.collaboration.menu()),
    vscode.commands.registerCommand("renium.collab.reveal", (id: number) => controller.collaboration.revealParticipant(id)),
    vscode.window.registerTreeDataProvider("renium.collaboration", controller.collaboration),
    registerCommand("renium.installStudioPlugin", () => controller.installStudioPlugin()),
    registerCommand("renium.projectTools", () => controller.openProjectTools()),
    registerCommand("renium.projectDoctor", () => controller.runProjectDoctor()),
    registerCommand("renium.projectBuild", () => controller.buildProject()),
    registerCommand("renium.placePublish", () => controller.publishPlace()),
    registerCommand("renium.projectConfig", () => controller.openProjectConfiguration()),
    registerCommand("renium.projectDocs", () => controller.openCliDocumentation()),
    registerCommand("renium.createAgentInstructions", () => controller.createAgentInstructions()),
    registerCommand("renium.followConsole", () => controller.followStudioConsole()),
    registerCommand("renium.checkUpdates", () => controller.checkForUpdates()),
    registerCommand("renium.repairInstallation", () => controller.repairInstallation()),
    registerCommand("renium.uninstallStudioPlugin", () => controller.uninstallStudioPlugin()),
    registerCommand("renium.openExplorer", () => vscode.commands.executeCommand("workbench.view.extension.reniumContainer")),
    vscode.commands.registerCommand("renium.projectGraphChanged", (projectRoot?: string) => {
      if (typeof projectRoot === "string" && projectRoot.length > 0) {
        controller.onProjectGraphChanged(projectRoot);
      }
    }),
    registerCommand("renium.managePlaces", () => controller.managePlaces()),
    registerCommand("renium.addCurrentPlace", () => controller.addCurrentPlace()),
    registerCommand("renium.switchPlace", () => controller.switchPlace()),
    registerCommand("renium.renamePlace", () => controller.renamePlace()),
    registerCommand("renium.gitSync", () => controller.git.openGitSync()),
    registerCommand("renium.gitSync.status", () => controller.git.gitStatus()),
    registerCommand("renium.gitSync.fetch", () => controller.git.gitFetch()),
    registerCommand("renium.gitSync.pull", () => controller.git.gitPull()),
    registerCommand("renium.gitSync.commitAndPush", () => controller.git.gitCommitAndPush()),
    registerCommand("renium.gitSync.pullFromStudioAndPush", () => controller.git.gitCommitAndPush({ pullFromStudioFirst: true })),
    registerCommand("renium.gitSync.connectRepo", () => controller.git.gitConnectRepo()),
    registerCommand("renium.gitSync.publishBranch", () => controller.git.gitPublishBranch()),
    registerCommand("renium.gitSync.createBranch", () => controller.git.gitCreateBranch()),
    registerCommand("renium.gitSync.checkoutBranch", () => controller.git.gitCheckoutBranch()),
    registerCommand("renium.gitSync.openRemote", () => controller.git.gitOpenRemote()),
    registerCommand("renium.pullFromStudio", () => controller.pullFromStudio()),
    registerCommand("renium.studioAudio", () => controller.studioAudio()),
    registerCommand("renium.pushToStudio", () => controller.pushToStudio()),
    registerCommand("renium.exportGameFile", () => controller.exportGameFile()),
    registerCommand("renium.syncWallyPackages", () => controller.packages.syncWallyPackages()),
    registerCommand("renium.link.apply", () => controller.packages.linkApply()),
    registerCommand("renium.link.add", () => controller.packages.addLinkInteractive()),
    registerCommand("renium.link.status", () => controller.packages.showLinkStatus()),
    registerCommand("renium.link.break", (uri?: vscode.Uri) => controller.packages.breakLinkForFile(uri)),
    registerCommand("renium.link.revealSource", (uri?: vscode.Uri) => controller.packages.revealLinkSourceForFile(uri)),
    registerCommand("renium.link.addFromFile", (uri?: vscode.Uri) => controller.packages.addLinkFromFile(uri)),
    vscode.commands.registerCommand("renium.link.packInstance", (request: { service?: string; pathSegments?: string[]; id?: string; resave?: boolean }) =>
      controller.packages.packInstanceLink(request),
    ),
    vscode.commands.registerCommand("renium.link.resavePackage", (request: { service?: string; pathSegments?: string[] }) =>
      controller.packages.resavePackageLink(request),
    ),
    vscode.commands.registerCommand("renium.link.relinkPackage", (request: { service?: string; pathSegments?: string[] }) =>
      controller.packages.relinkPackageTarget(request),
    ),
    vscode.commands.registerCommand("renium.link.breakInstance", (request: { service?: string; pathSegments?: string[]; silent?: boolean; refreshExplorer?: boolean }) =>
      controller.packages.breakInstanceLink(request),
    ),
    vscode.window.registerFileDecorationProvider(linkDecorationProvider),
    vscode.window.registerFileDecorationProvider(packageScriptDecorationProvider),
    packageScriptProvider,
    vscode.workspace.registerTextDocumentContentProvider("renium-package", packageScriptProvider),
    packagesProvider,
    packagesTreeView,
    packagesTreeView.onDidExpandElement((event) => {
      packagesProvider.noteExpansion(event.element, true);
    }),
    packagesTreeView.onDidCollapseElement((event) => {
      packagesProvider.noteExpansion(event.element, false);
    }),
    packagesTreeView.onDidChangeSelection((event) => {
      const selected = event.selection[0];
      if (!packagesProvider.isCurrentElement(selected)) {
        return;
      }
      fileExplorerController.clearExplorerSelection();
      void packagesProvider.showSelection(selected);
    }),
    fileExplorerController.onDidSelectExplorerNode(() => {
      clearPackageTreeSelection();
    }),
    registerCommand("renium.packages.refresh", () => packagesProvider.refresh()),
    vscode.commands.registerCommand("renium.packages.openItem", (item?: PackageTreeElement) => packagesProvider.openItem(item)),
    vscode.commands.registerCommand("renium.packages.armInsert", (linkId?: string, name?: string) => {
      const id = String(linkId ?? "").trim();
      if (!id) {
        return;
      }
      fileExplorerController.setExternalPackageDrag({
        id,
        name: typeof name === "string" && name.length > 0 ? name : id,
        mode: "armed",
      });
      logPackageDragDebug(`packages.armInsert: armed ${id} name=${typeof name === "string" ? name : ""}`);
      void vscode.commands.executeCommand("workbench.view.extension.reniumContainer");
    }),
    vscode.commands.registerCommand("renium.packages.insertAtPath", (request?: { linkId?: string; service?: string; pathSegments?: string[] }) =>
      controller.packages.insertPackageAtPath(request ?? {}),
    ),
    registerCommand("renium.packages.viewUses", (link?: PackageTreeElement | CliLinkStatusLink | string) =>
      controller.packages.viewPackageUses(packagesProvider.linkFromElement(link)),
    ),
    registerCommand("renium.packages.delete", (link?: PackageTreeElement | CliLinkStatusLink | string) =>
      controller.packages.deletePackage(packagesProvider.linkFromElement(link)),
    ),
    vscode.commands.registerCommand("renium.packages.openLinkedScriptPreview", (request?: LinkedPackageScriptPreviewRequest) =>
      packagesProvider.openLinkedScriptPreview(request),
    ),
    vscode.window.tabGroups.onDidChangeTabs(() => {
      persistOpenPackageScriptTabs();
    }),
    controller.packages.onLinksChanged(() => {
      refreshLinkManifestWatcher();
      void controller.packages.refreshLinkPackageSourceWatchers().catch(() => undefined);
      void linkDecorationProvider.refresh();
      void controller.packages.pushLinkStateToExplorer();
      packagesProvider.refresh();
    }),
    registerCommand("renium.startLiveSync", () => controller.startLiveSync()),
    registerCommand("renium.stopLiveSync", () => controller.stopLiveSync()),
    registerCommand("renium.retryPendingEditorChanges", () => controller.retryPendingEditorChanges()),
    registerCommand("renium.discardPendingEditorChanges", () => controller.discardPendingEditorChanges()),
    registerCommand("renium.serve", () => controller.serve()),
    registerCommand("renium.stopServe", () => controller.stopServe()),
    vscode.commands.registerCommand("renium.pushEditorPathsNow", (paths: string[] | string, options?: EditorPushOptions) =>
      controller.pushEditorPathsNow(paths, options),
    ),
    vscode.commands.registerCommand("renium.pushEditorPropertyNow", (request: EditorPropertyPushRequest) =>
      controller.pushEditorPropertyNow(request).catch(controller.keepEditForStudio),
    ),
    vscode.commands.registerCommand("renium.pushEditorDeleteNow", (request: EditorDeletePushRequest) =>
      controller.pushEditorDeleteNow(request).catch(controller.keepEditForStudio),
    ),
    vscode.commands.registerCommand("renium.noteProgrammaticEditorWrite", (request: ProgrammaticEditorWriteRequest) =>
      controller.noteProgrammaticEditorWrite(request),
    ),
    vscode.workspace.onDidSaveTextDocument((doc) => {
      void controller.onDocumentSaved(doc);
    }),
    vscode.workspace.onDidChangeConfiguration((event) => {
      if (event.affectsConfiguration("renium")) {
        void controller.onConfigurationChanged(event);
      }
    }),
    vscode.workspace.onDidChangeWorkspaceFolders(() => {
      void controller.onConfigurationChanged().then(() => {
        if (controller.settingsStoreViewerCli()) {
          controller.packages.scheduleStartupLinkRefresh();
        }
      });
    }),
  );

  let linkManifestWatcherPath = "";
  let linkManifestWatcherGeneration = -1;
  let linkManifestDisposables: vscode.Disposable[] = [];
  let linkApplyTimer: NodeJS.Timeout | undefined;
  const sameLinkManifestPath = (left: string, right: string): boolean => {
    return filesystemPathKey(left) === filesystemPathKey(right);
  };
  const onLinkManifestChanged = (uri: vscode.Uri): void => {
    let active: { filePath: string; autoApply: boolean; projectRoot: string; generation: number };
    try {
      active = controller.packages.activeLinkManifest();
    } catch {
      return;
    }
    if (uri.scheme !== "file" || !sameLinkManifestPath(uri.fsPath, active.filePath)) {
      return;
    }
    controller.packages.invalidateLinkStatusCache();
    if (active.autoApply) {
      if (linkApplyTimer) {
        clearTimeout(linkApplyTimer);
      }
      const captured = active;
      linkApplyTimer = setTimeout(() => {
        linkApplyTimer = undefined;
        void controller.packages.linkApply({
          silent: true,
          expectedProjectRoot: captured.projectRoot,
          expectedGeneration: captured.generation,
        }).catch(() => undefined);
      }, 1500);
    }
  };
  const refreshLinkManifestWatcher = (): void => {
    let active: { filePath: string; autoApply: boolean; projectRoot: string; generation: number };
    try {
      active = controller.packages.activeLinkManifest();
    } catch {
      return;
    }
    if (
      linkManifestDisposables.length > 0
      && sameLinkManifestPath(active.filePath, linkManifestWatcherPath)
      && active.generation === linkManifestWatcherGeneration
    ) {
      return;
    }
    for (const disposable of linkManifestDisposables) {
      disposable.dispose();
    }
    if (linkApplyTimer) {
      clearTimeout(linkApplyTimer);
      linkApplyTimer = undefined;
    }
    const watcher = vscode.workspace.createFileSystemWatcher(
      new vscode.RelativePattern(path.dirname(active.filePath), path.basename(active.filePath)),
    );
    linkManifestWatcherPath = active.filePath;
    linkManifestWatcherGeneration = active.generation;
    linkManifestDisposables = [
      watcher,
      watcher.onDidChange(onLinkManifestChanged),
      watcher.onDidCreate(onLinkManifestChanged),
      watcher.onDidDelete(onLinkManifestChanged),
    ];
  };
  refreshLinkManifestWatcher();
  context.subscriptions.push(
    new vscode.Disposable(() => {
      for (const disposable of linkManifestDisposables) {
        disposable.dispose();
      }
      linkManifestDisposables = [];
      if (linkApplyTimer) {
        clearTimeout(linkApplyTimer);
        linkApplyTimer = undefined;
      }
    }),
  );

  if (controller.settingsStoreViewerCli()) {
    void linkDecorationProvider.refresh();
    void controller.packages.pushLinkStateToExplorer();
    void controller.packages.refreshLinkPackageSourceWatchers().catch(() => undefined);
    controller.packages.scheduleStartupLinkRefresh();
  }
  setTimeout(() => {
    void restoreOpenPackageScriptTabs().catch(() => undefined);
  }, 500);

  const cfg = vscode.workspace.getConfiguration("renium");
  if (cfg.get<boolean>("editorLiveSyncEnabled", false) === true) {
    void controller.startLiveSync({ silent: true, bestEffort: true });
  }
}

export async function deactivate(): Promise<void> {
  const controller = activeController;
  const fileExplorerController = activeFileExplorerController;
  activeController = undefined;
  activeFileExplorerController = undefined;
  const results = await Promise.allSettled([
    fileExplorerController?.prepareShutdown(),
    controller?.shutdown(),
  ]);
  const failures = results
    .filter((result): result is PromiseRejectedResult => result.status === "rejected")
    .map((result) => result.reason);
  if (failures.length === 1) {
    throw failures[0];
  }
  if (failures.length > 1) {
    throw new AggregateError(failures, "Renium shutdown failed.");
  }
}
