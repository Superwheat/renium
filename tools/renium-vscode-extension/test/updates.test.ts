import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import vm from "node:vm";
import { test } from "node:test";
import ts from "typescript";

const source = fs.readFileSync(path.resolve(__dirname, "../../src/extension.ts"), "utf8");
const tree = ts.createSourceFile("extension.ts", source, ts.ScriptTarget.Latest, true);
const names = new Set(["openMenu", "checkForUpdates", "readUpdateStatus", "offerUpdate"]);
const methods: string[] = [];
function visit(node: ts.Node): void {
  if (ts.isMethodDeclaration(node) && names.has(node.name.getText(tree))) { methods.push(node.getText(tree)); }
  ts.forEachChild(node, visit);
}
visit(tree);
assert.equal(methods.length, names.size);
const compiled = ts.transpileModule(`class Updates { ${methods.join("\n")} }; Updates`, {
  compilerOptions: { target: ts.ScriptTarget.ES2022 },
}).outputText;

type Entry = { label: string; action?: string };

/** The menu of a window in which Renium says `status` and the person picks `answer`. */
function opened(status: object | { code: number }, answer?: string) {
  const told: string[] = [];
  const asked: string[][] = [];
  const menu: Entry[] = [];
  const installed: unknown[] = [];
  const say = (kind: string) => async (text: string) => { told.push(`${kind}: ${text}`); return answer; };
  const Updates = vm.runInNewContext(compiled, {
    vscode: { window: { showInformationMessage: say("info"), showErrorMessage: say("error") } },
    UPDATE_RECHECK_INTERVAL_MS: 1, clearTimeout,
    menuSeparator: (label: string) => ({ label }),
    pickMenuAction: async (_title: string, entries: Entry[]) => { menu.push(...entries); return entries[entries.length - 1].action; },
    commandFailure: (result: { code: number }, what: string) => new Error(`${what} ended with ${result.code}`),
    parseCliJsonObject: (text: string) => JSON.parse(text),
  });
  const updates = new Updates();
  let waits = 0;
  Object.assign(updates, {
    getConfig: () => ({}), collaboration: { isActive: () => false }, updateCli: () => "rbx", context: { extensionPath: "." },
    installUpdate: async (found: unknown) => { installed.push(found); },
    scheduleAutomaticUpdateCheck: () => { waits += 1; },
    runCommand: async (_cli: string, words: string[]) => {
      asked.push(words);
      return { code: 0, output: JSON.stringify(status), ...status };
    },
  });
  return { updates, told, asked, menu, installed, waits: () => waits };
}

test("The last entry of the menu checks for updates and offers a new one", async () => {
  const found = { signature: "verified", updateAvailable: true, currentVersion: "0.1.0", latestVersion: "0.2.0" };
  for (const [answer, installs] of [["Update", 1], ["Later", 0]] as const) {
    const window = opened(found, answer);
    await window.updates.openMenu();
    assert.match(window.menu[window.menu.length - 1].label, /Check for Updates$/);
    assert.deepEqual([...window.asked[0]], ["--output-mode", "json", "update", "check"]);
    assert.deepEqual(window.told, ["info: Renium 0.2.0 is available."]);
    assert.equal(window.installed.length, installs);
    assert.equal(window.waits(), 1, "it goes on looking by itself");
  }
});

test("A check without a new version says so, and one that failed or was not signed says why", async () => {
  const current = { signature: "verified", updateAvailable: false, currentVersion: "0.1.0", latestVersion: "0.1.0" };
  for (const [status, said] of [
    [current, /^info: Renium 0\.1\.0 is up to date\.$/],
    [{ ...current, signature: "unsigned" }, /^error: .*signature could not be verified/],
    [{ code: 2 }, /^error: .*Update check ended with 2/],
  ] as const) {
    const window = opened(status);
    await window.updates.checkForUpdates();
    assert.equal(window.told.length, 1);
    assert.match(window.told[0], said);
    assert.equal(window.installed.length, 0);
  }
});
