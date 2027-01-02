import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import { test } from "node:test";

import { AUTOMATION_OP } from "../src/automationProtocol.generated";
import { DEFAULT_SYNC_SERVICES } from "../src/serviceDefaults";
import { announced, answers, AutomationClient, commands, end, home, project, RobloxSyncController, seen, settings, start, Uri } from "./editor";

const names = new Map(Object.entries(AUTOMATION_OP).map(([name, op]) => [op, name]));
const answer = { code: 0, output: "{}", result: {} };
const asks = async (_cli: string, _config: unknown, _label: string, op: number, parameters: unknown) => {
  seen.push(`studio ${names.get(op as never)} ${JSON.stringify(parameters)}`);
  return answer;
};
Object.assign(AutomationClient.prototype, { runOperation: asks, runReviewedOperation: asks, ensure: async () => { seen.push("background process starts"); }, stop: async () => { seen.push("background process stops"); } });
Object.assign(RobloxSyncController.prototype, {
  runCommand: async (_cli: string, args: string[]) => { seen.push(`rbx ${args.join(" ")}`); return answer; },
});

/**
 * commands.txt holds what each command of the editor asks, starts and says. A
 * command has the answers behind it that its questions get, one after the
 * other; a question without one is cancelled. What the run gave is printed
 * where it differs.
 */
test("Every command of the editor does what it did", async () => {
  fs.writeFileSync(path.join(project, "renium.project.jsonc"), "{}");
  const script = path.join(project, "src/ServerScriptService/Door.server.luau");
  fs.mkdirSync(path.dirname(script), { recursive: true });
  fs.writeFileSync(script, "print(1)\n");
  const cli = path.join(home, "renium");
  fs.writeFileSync(cli, "");
  settings.cliPath = cli;
  // A packaged extension has the plugin with it; a folder of sources need not.
  fs.mkdirSync(path.join(home, "assets"));
  fs.writeFileSync(path.join(home, "assets/Renium.rbxm"), Buffer.from("<roblox!\x89\xff\r\n\x1a\n\0\0", "latin1"));
  start();
  await new Promise(resolve => setTimeout(resolve, 100));
  const kept = fs.readFileSync(path.resolve(__dirname, "../../test/commands.txt"), "utf8").split(/\r?\n/).filter(Boolean);
  const lines = kept.filter(line => !line.startsWith(" "));
  const told: string[] = [];
  const services = new RegExp(DEFAULT_SYNC_SERVICES.join("\"?,\\s?\"?"), "g");
  const plain = (text: string) => text.replace(/\\+/g, "/").replace(services, "ALL SERVICES");
  for (const line of lines) {
    const [id, ...given] = line.split(" < ");
    seen.length = 0;
    answers.splice(0, answers.length, ...given.map(one => one.startsWith("HOME/") ? Uri.file(path.join(home, one.slice(5))) : one));
    await Promise.race([commands.get(id)?.(), new Promise(resolve => setTimeout(resolve, 3000))]);
    told.push(line, ...seen.map(one => `  ${plain(one).replaceAll(plain(project), "PROJECT").replaceAll(plain(home), "HOME")}`));
  }
  await end();
  if (told.join("\n") !== kept.join("\n")) { console.log(told.map(one => `>>${one}`).join("\n")); }
  assert.deepEqual(told, kept);
  // What these show lies in files that only a packaged extension has.
  const elsewhere = ["renium.createAgentInstructions", "renium.projectDocs", "renium.fileExplorer.refresh"];
  const all: string[] = announced.commands.map((one: { command: string }) => one.command);
  assert.deepEqual(all.filter(id => !elsewhere.includes(id) && !lines.some(line => line.split(" < ")[0] === id)), []);
});
