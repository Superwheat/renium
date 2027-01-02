import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import * as fs from "node:fs";
import Module from "node:module";
import * as os from "node:os";
import * as path from "node:path";
import { after, beforeEach, test } from "node:test";

class CancellationError extends Error {}
const asked: string[] = [];
const ran: unknown[][] = [];
let answers: (string | undefined)[] = [];
const ask = async (text: string | { title?: string }) => {
  const question = typeof text === "string" ? text : text.title ?? "";
  asked.push(question);
  return /\?|Push target|Git Commit|Git Remote|Branch$/.test(question) ? answers.shift() : undefined;
};
const vscode = {
  CancellationError,
  workspace: { isTrusted: true },
  window: {
    showInformationMessage: ask, showWarningMessage: ask, showErrorMessage: ask, showInputBox: ask,
    showQuickPick: async (branches: string[]) => { asked.push(branches.join()); return answers.shift(); },
  },
  commands: { executeCommand: async (...args: unknown[]) => { ran.push(args); } },
  env: { openExternal: async (uri: string) => { ran.push(["open", uri]); } },
  Uri: { parse: (text: string) => text, file: (fsPath: string) => ({ fsPath, path: fsPath }) },
};
const loader = Module as unknown as { _load(request: string, parent: NodeModule | null, isMain: boolean): unknown };
const original = loader._load;
loader._load = (request, parent, isMain) => request === "vscode" ? vscode : original.call(loader, request, parent, isMain);
const { GitController } = require("../src/gitController");
loader._load = original;

const folder = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), "renium-git-")));
after(() => fs.rmSync(folder, { recursive: true, force: true, maxRetries: 5 }));
const git = (at: string, ...args: string[]) => execFileSync("git", args, { cwd: at, encoding: "utf8", windowsHide: true }).trim();
const own = (at: string) => { git(at, "config", "user.name", "Somebody"); git(at, "config", "user.email", "some@body.example"); git(at, "config", "core.autocrlf", "false"); };
const write = (at: string, file: string, text: string) => {
  fs.mkdirSync(path.dirname(path.join(at, file)), { recursive: true });
  fs.writeFileSync(path.join(at, file), text);
};
const DOOR = "src/ServerScriptService/Door.server.luau";

let number = 0;
/** A remote, a project that has it, and another clone that somebody else works in. */
function place(settings: Record<string, unknown> = {}) {
  const at = path.join(folder, String(number += 1));
  const [remote, project, friend] = ["remote.git", "project", "friend"].map(name => path.join(at, name));
  fs.mkdirSync(at);
  git(at, "init", "--quiet", "--bare", "--initial-branch=main", remote);
  git(at, "clone", "--quiet", "-c", "core.autocrlf=false", remote, project);
  own(project);
  git(project, "checkout", "--quiet", "-B", "main");
  write(project, "renium.project.jsonc", "{}");
  write(project, DOOR, "print(1)\n");
  git(project, "add", "-A");
  git(project, "commit", "--quiet", "-m", "Start");
  git(project, "push", "--quiet", "-u", "origin", "main");
  git(at, "clone", "--quiet", "-c", "core.autocrlf=false", remote, friend);
  own(friend);
  const told: string[] = [];
  const pushed: string[][] = [];
  const config = {
    projectRoot: project,
    gitSync: {
      gitPath: "git", remote: "origin", branch: "", autoFetch: true, pullFromStudioBeforePush: "never", stageMode: "tracked",
      stagePaths: ["src"], includeUntracked: false, commitMessageTemplate: "Renium sync", confirmBeforePush: true,
      requireCleanWorktreeBeforePull: true, applyPulledChangesToStudio: "always", timeoutSeconds: 60, outputBehavior: "onError", ...settings,
    },
  };
  let generation = 1;
  const controller = new GitController({
    context: { subscriptions: [] }, output: { show() {}, appendLine: (line: string) => { told.push(line); } },
    getConfig: () => config, enqueue: async (_name: string, task: () => Promise<void>) => task(),
    experienceChanging: () => false, experienceGeneration: () => generation,
    servicesForProjectSourcePath: () => ["ServerScriptService"], isProjectSourcePath: (file: string) => file.includes("src"),
    pushEditorPathsNow: async (paths: string[]) => { pushed.push(paths.map(one => path.relative(config.projectRoot, one).split(path.sep).join("/"))); return true; },
    noteProgrammaticEditorWrite: async (request: { fileWrites?: string }) => { told.push(`files ${request.fileWrites}`); },
    pullFromStudio: async () => { told.push("pull from Studio"); write(project, DOOR, "print('Studio')\n"); },
  });
  const friendPushes = (file: string, text: string) => {
    git(friend, "pull", "--quiet");
    write(friend, file, text);
    git(friend, "add", "-A");
    git(friend, "commit", "--quiet", "-m", "Theirs");
    git(friend, "push", "--quiet");
  };
  return { remote, project, controller, told, pushed, config, friendPushes, next: () => { generation += 1; } };
}
beforeEach(() => { asked.length = 0; ran.length = 0; answers = []; vscode.workspace.isTrusted = true; });

test("Commit & Push sends what changed in the project, and nothing else, after it was confirmed", async () => {
  const { controller, project, remote } = place();
  write(project, DOOR, "print(2)\n");
  write(project, "src/ServerScriptService/New.luau", "return 1\n");
  write(project, "notes.txt", "mine\n");
  answers = [undefined];
  await assert.rejects(controller.gitCommitAndPush(), CancellationError);
  assert.match(asked[0], /1 staged file\(s\)\. Push target: origin\/main\./);
  assert.equal(git(remote, "log", "--oneline", "main").split("\n").length, 1, "nothing goes out before the answer");
  answers = ["Commit & Push", "Door says two"];
  await controller.gitCommitAndPush();
  assert.equal(git(remote, "log", "-1", "--format=%s", "main"), "Door says two");
  assert.equal(git(remote, "show", "--name-only", "--format=", "main"), DOOR);
  assert.match(asked.at(-1) ?? "", /^Pushed \w+ to origin\/main\.$/);
  await assert.rejects(controller.gitCommitAndPush(), /Untracked files are excluded unless renium.gitSync.includeUntracked/);
});

test("A project opened through a link to a folder above its repository is the one Git knows", async () => {
  const { controller, project, remote, config, pushed, friendPushes } = place({ confirmBeforePush: false });
  const link = path.join(folder, "link");
  fs.symlinkSync(path.dirname(project), link, "junction");
  config.projectRoot = path.join(link, "project");
  write(project, DOOR, "print(2)\n");
  answers = ["Through the link"];
  await controller.gitCommitAndPush();
  assert.equal(git(remote, "show", "--name-only", "--format=", "main"), DOOR);
  friendPushes("src/ServerScriptService/Theirs.luau", "return 1\n");
  await controller.gitPull();
  assert.deepEqual(pushed, [["src/ServerScriptService/Theirs.luau"]]);
});

test("New files go along where the setting says so, and Studio's state where it was asked for", async () => {
  const { controller, project, remote, told } = place({ includeUntracked: true, confirmBeforePush: false, pullFromStudioBeforePush: "ask" });
  write(project, "src/ServerScriptService/New.luau", "return 1\n");
  answers = ["Pull from Studio", "With Studio"];
  await controller.gitCommitAndPush();
  assert.ok(told.includes("pull from Studio"));
  assert.deepEqual(git(remote, "show", "--name-only", "--format=", "main").split("\n"), [DOOR, "src/ServerScriptService/New.luau"]);
});

test("A push stops at commits of others, at files staged before, and a commit that fails leaves nothing staged", async () => {
  const { controller, project, friendPushes } = place({ confirmBeforePush: false });
  write(project, DOOR, "print(2)\n");
  git(project, "add", DOOR);
  await assert.rejects(controller.gitCommitAndPush(), /1 file\(s\) are already staged/);
  git(project, "reset", "--quiet");
  git(project, "config", "user.useConfigOnly", "true");
  git(project, "config", "--unset", "user.email");
  const before = { ...process.env };
  Object.assign(process.env, { GIT_CONFIG_GLOBAL: path.join(folder, "none"), GIT_CONFIG_NOSYSTEM: "1" });
  for (const name of ["EMAIL", "GIT_AUTHOR_EMAIL", "GIT_COMMITTER_EMAIL"]) { delete process.env[name]; }
  try {
    answers = ["Words"];
    await assert.rejects(controller.gitCommitAndPush(), /Git commit failed/);
    assert.equal(git(project, "diff", "--cached", "--name-only"), "");
  } finally {
    for (const name of ["GIT_CONFIG_GLOBAL", "GIT_CONFIG_NOSYSTEM"]) { delete process.env[name]; }
    Object.assign(process.env, before);
  }
  own(project);
  friendPushes("src/ServerScriptService/Window.server.luau", "print('w')\n");
  await assert.rejects(controller.gitCommitAndPush(), /the remote has new commits\. Pull first/);
});

test("A pull brings the others' files, pushes them to Studio, and keeps Live Sync off them meanwhile", async () => {
  const { controller, project, told, pushed, friendPushes } = place();
  await controller.gitPull();
  assert.equal(asked.at(-1), "Git pull is already up to date.");
  friendPushes(DOOR, "print('theirs')\n");
  write(project, DOOR, "print('mine')\n");
  await assert.rejects(controller.gitPull(), /the worktree has local changes/);
  git(project, "checkout", "--quiet", "--", ".");
  await controller.gitPull();
  assert.equal(fs.readFileSync(path.join(project, DOOR), "utf8"), "print('theirs')\n");
  assert.deepEqual(pushed, [[DOOR]]);
  assert.deepEqual(told.filter(line => line.startsWith("files")), ["files pause", "files resume"]);
  assert.ok(ran.some(([id, services]) => id === "renium.fileExplorer.refreshServices" && String(services) === "ServerScriptService"));
  friendPushes(DOOR, "print('again')\n");
  write(project, DOOR, "print('mine')\n");
  git(project, "commit", "--quiet", "-am", "Mine");
  await assert.rejects(controller.gitPull(), /the branch has diverged/);
});

test("Pulled files go to Studio only after a yes, where the setting asks", async () => {
  const { controller, pushed, friendPushes } = place({ applyPulledChangesToStudio: "ask" });
  friendPushes(DOOR, "print('theirs')\n");
  answers = [undefined];
  await controller.gitPull();
  assert.ok(asked.includes("Apply 1 pulled project source file(s) to Studio now?"));
  assert.deepEqual(pushed, []);
});

test("The Git tab shows branch, distance and the files of this place", async () => {
  const { controller, project, friendPushes } = place();
  friendPushes(DOOR, "print('theirs')\n");
  write(project, DOOR, "print('mine')\n");
  write(project, "notes.txt", "mine\n");
  const { refresh, runAction } = controller.actions();
  const view = await refresh({ fetch: true, projectRoot: project });
  assert.deepEqual([view.branch, view.upstream, view.ahead, view.behind, view.connected], ["main", "origin/main", 0, 1, true]);
  assert.deepEqual(view.entries.map((entry: { path: string }) => entry.path), [DOOR]);
  assert.match(view.message, /1 remote commit\(s\) available to pull\. 1 repository change\(s\) outside/);
  await assert.rejects(refresh({ projectRoot: path.join(project, "other") }), /The active Renium place changed/);
  await runAction("fetch", { projectRoot: project });
  assert.equal(asked.at(-1), "Fetched origin.");
});

test("Branches are made, published and changed from the editor", async () => {
  const { controller, project, remote } = place({ confirmBeforePush: false });
  answers = ["doors"];
  await controller.gitCreateBranch();
  assert.equal(git(project, "branch", "--show-current"), "doors");
  await controller.gitPublishBranch();
  assert.match(git(remote, "branch"), /doors/);
  answers = ["main"];
  await controller.gitCheckoutBranch();
  assert.equal(git(project, "branch", "--show-current"), "main");
  write(project, DOOR, "print(2)\n");
  await controller.gitCheckoutBranch();
  assert.equal(asked.at(-1), "Checkout is blocked while local changes are present.");
  for (const wrong of ["", "two words", "-d", "a..b", "a~1", "a:b"]) {
    assert.ok(controller.validateBranchName(wrong), wrong);
  }
  assert.equal(controller.validateBranchName("feature/doors"), undefined);
});

test("A folder without a repository gets one and its remote, without showing a password", async () => {
  const project = path.join(folder, "bare-project");
  write(project, "renium.project.jsonc", "{}");
  const { controller, config } = place();
  config.projectRoot = project;
  const view = await controller.actions().refresh({ projectRoot: project });
  assert.equal(view.message, "This folder has no Git repository yet. Connect Remote... sets one up.");
  answers = ["Initialize Repository", "origin", "https://me:secret@github.com/some/body.git"];
  await controller.gitConnectRepo();
  assert.equal(git(project, "remote", "get-url", "origin"), "https://me:secret@github.com/some/body.git");
  assert.ok(!asked.join().includes("secret"), asked.join());
  await controller.gitOpenRemote();
  assert.deepEqual(ran.at(-1), ["open", "https://github.com/some/body"]);
});

test("Git runs nothing in a folder that is not trusted, and nothing once the place was changed", async () => {
  const { controller, project, next } = place();
  const token = controller.captureGitProjectToken();
  next();
  await assert.rejects(controller.gitFetch(token), /The active Renium place changed/);
  vscode.workspace.isTrusted = false;
  for (const run of [() => controller.gitFetch(), () => controller.gitPull(), () => controller.gitCommitAndPush(), () => controller.gitConnectRepo()]) {
    await assert.rejects(run(), /not trusted/);
  }
  const view = await controller.actions().refresh({ projectRoot: project });
  assert.equal(view.trusted, false);
});
