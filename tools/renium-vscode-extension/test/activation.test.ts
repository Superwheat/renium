import assert from "node:assert/strict";
import * as fs from "node:fs";
import { test } from "node:test";

import { announced, end, project, registered, shown, start } from "./editor";

test("The extension starts in any folder with all it announces, and leaves nothing running", async () => {
  start();
  await new Promise(resolve => setTimeout(resolve, 700));
  const inProject = fs.readdirSync(project);
  await end();
  const commands = registered.get("commands") ?? [];
  assert.equal(new Set(commands).size, commands.length, "the editor refuses a name that is taken");
  assert.deepEqual(announced.commands.map((one: { command: string }) => one.command).filter((id: string) => !commands.includes(id)), []);
  const views = ["registerWebviewViewProvider", "createTreeView", "registerTreeDataProvider"].flatMap(name => registered.get(name) ?? []);
  assert.deepEqual(announced.views.reniumContainer.map((view: { id: string }) => view.id).filter((id: string) => !views.includes(id)), []);
  assert.deepEqual(registered.get("registerCustomEditorProvider"), announced.customEditors.map((one: { viewType: string }) => one.viewType));
  assert.deepEqual(shown, [], "a folder without a project is no reason for a message");
  assert.deepEqual(inProject, []);
});
