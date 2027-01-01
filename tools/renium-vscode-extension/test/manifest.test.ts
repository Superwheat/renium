import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import { test } from "node:test";

const extension = path.resolve(__dirname, fs.existsSync(path.join(__dirname, "../package.json")) ? ".." : "../..");
const manifest = JSON.parse(fs.readFileSync(path.join(extension, "package.json"), "utf8"));
const source = fs
  .readdirSync(path.join(extension, "src"))
  .map((file) => fs.readFileSync(path.join(extension, "src", file), "utf8"))
  .join("\n");

test("Each setting that VS Code shows is read", () => {
  const shown = Object.keys(manifest.contributes.configuration.properties);
  assert.ok(shown.length > 40);
  const unread = shown.filter((setting) => {
    const name = setting.replace(/^renium\./, "");
    return !source.includes(`"${name}"`) && !source.includes(`"${setting}"`);
  });
  assert.deepEqual(unread, []);
});

test("Each command that VS Code shows is there", () => {
  const shown = manifest.contributes.commands.map((command: { command: string }) => command.command);
  assert.deepEqual(shown.filter((command: string) => !source.includes(`"${command}"`)), []);
});

test("VS Code forwards no port of Renium's background process", () => {
  const ports = manifest.contributes.configurationDefaults["remote.portsAttributes"];
  const ignored = Object.entries(ports as Record<string, { onAutoForward: string }>)
    .filter(([, port]) => port.onAutoForward === "ignore")
    .map(([pattern]) => new RegExp(pattern));
  const is = (command: string) => ignored.some((pattern) => pattern.test(command));
  assert.ok(is("/home/me/.renium/bin/renium bridge-daemon --ports 1"));
  assert.ok(is('"C:\\Renium\\bin\\renium.exe" bd --ports 1'));
  assert.ok(!is("node server.js --bd 1"));
});

test("Packages and Collaboration start collapsed", () => {
  const views = Object.values(manifest.contributes.views).flat() as { id: string; visibility?: string }[];
  for (const id of ["renium.packages", "renium.collaboration"]) {
    assert.equal(views.find((view) => view.id === id)?.visibility, "collapsed", id);
  }
});
