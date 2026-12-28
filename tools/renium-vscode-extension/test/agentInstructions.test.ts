import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { test } from "node:test";

import { ensureReniumAgentInstructions } from "../src/agentInstructions";

test("Renium guide uses one marked pointer in project instructions", () => {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), "renium-agent-instructions-"));
  const extension = path.join(root, "extension");
  const project = path.join(root, "project");
  const pointer = "\u2063Read and follow RENIUM.md.\u2063\n";
  const guideImport = "\u2063Follow the Renium guide imported below.\u2063\n@RENIUM.md\n";
  const claudePointer = `${guideImport}@RENIUM/map.md\n`;
  fs.mkdirSync(path.join(extension, "resources"), { recursive: true });
  fs.mkdirSync(path.join(extension, "resources", "RENIUM"));
  fs.mkdirSync(project);
  fs.writeFileSync(path.join(project, "renium.project.jsonc"), "{\"schemaVersion\":1}\n");
  fs.writeFileSync(path.join(extension, "resources", "RENIUM.pointer.md"), pointer);
  fs.writeFileSync(path.join(extension, "resources", "CLAUDE.pointer.md"), claudePointer);
  fs.writeFileSync(
    path.join(extension, "resources", "RENIUM.md"),
    "<!-- renium-version: 0.2.6 -->\n# Current guide\n",
  );
  fs.writeFileSync(path.join(extension, "resources", "RENIUM", "data.md"), "# Data guide\n");

  const agents = path.join(project, "AGENTS.md");
  const claude = path.join(project, "CLAUDE.md");
  fs.writeFileSync(agents, "# Old\n\nrenium-0.1.4\n");
  fs.writeFileSync(claude, "Read and follow AgEnTs.Md.\n");
  assert.deepEqual(ensureReniumAgentInstructions(extension, project), [], "nobody asked for guides");
  assert.deepEqual(ensureReniumAgentInstructions(extension, project, true), [
    path.join(project, "RENIUM.md"),
    path.join(project, "RENIUM", "data.md"),
    agents,
  ]);
  assert.equal(
    fs.readFileSync(path.join(project, "RENIUM.md"), "utf8"),
    "<!-- renium-version: 0.2.6 -->\n# Current guide\n",
  );
  assert.equal(fs.readFileSync(path.join(project, "RENIUM", "data.md"), "utf8"), "# Data guide\n");
  assert.equal(fs.readFileSync(agents, "utf8"), pointer);
  assert.equal(fs.readFileSync(claude, "utf8"), "Read and follow AgEnTs.Md.\n");

  const dataGuide = path.join(project, "RENIUM", "data.md");
  const removedGuide = path.join(project, "RENIUM", "removed.md");
  fs.writeFileSync(path.join(extension, "resources", "RENIUM", "data.md"), "# Updated data guide\n");
  fs.writeFileSync(removedGuide, "# Removed guide\n");
  const map = path.join(project, "RENIUM", "map.md");
  fs.writeFileSync(map, "# Map\n");
  const practice = path.join("RENIUM", "best-practices", "ui.md");
  fs.mkdirSync(path.join(extension, "resources", "RENIUM", "best-practices"));
  fs.writeFileSync(path.join(extension, "resources", practice), "# UI\n");
  assert.deepEqual(new Set(ensureReniumAgentInstructions(extension, project)), new Set([
    removedGuide,
    dataGuide,
    path.join(project, practice),
  ]));
  assert.equal(fs.readFileSync(map, "utf8"), "# Map\n");
  assert.equal(fs.readFileSync(dataGuide, "utf8"), "# Updated data guide\n");
  assert.equal(fs.existsSync(removedGuide), false);

  fs.writeFileSync(agents, "# Project rules\n");
  fs.writeFileSync(claude, "# Claude rules\n");
  assert.deepEqual(ensureReniumAgentInstructions(extension, project), [agents, claude]);
  assert.equal(fs.readFileSync(agents, "utf8"), `# Project rules\n\n${pointer}`);
  assert.equal(fs.readFileSync(claude, "utf8"), `# Claude rules\n\n${claudePointer}`);
  assert.deepEqual(ensureReniumAgentInstructions(extension, project), []);

  fs.writeFileSync(claude, `# Claude rules\n\n${pointer}`);
  assert.deepEqual(ensureReniumAgentInstructions(extension, project), [claude]);
  assert.equal(fs.readFileSync(claude, "utf8"), `# Claude rules\n\n${claudePointer}`);
  assert.deepEqual(ensureReniumAgentInstructions(extension, project), []);

  fs.writeFileSync(claude, `# Claude rules\n\n${guideImport}`);
  assert.deepEqual(ensureReniumAgentInstructions(extension, project), [claude]);
  assert.equal(fs.readFileSync(claude, "utf8"), `# Claude rules\n\n${claudePointer}`);
  assert.deepEqual(ensureReniumAgentInstructions(extension, project), []);

  const windows = (text: string): string => text.replace(/\n/g, "\r\n");
  fs.writeFileSync(claude, windows(`# Claude rules\n\n${guideImport}`));
  assert.deepEqual(ensureReniumAgentInstructions(extension, project), [claude]);
  assert.equal(fs.readFileSync(claude, "utf8"), windows(`# Claude rules\n\n${claudePointer}`));
  assert.deepEqual(ensureReniumAgentInstructions(extension, project), []);

  const ordinary = path.join(root, "ordinary");
  fs.mkdirSync(path.join(ordinary, ".renium"), { recursive: true });
  fs.writeFileSync(path.join(ordinary, "sourcemap.json"), "{}");
  assert.deepEqual(ensureReniumAgentInstructions(extension, ordinary), []);
  assert.equal(fs.existsSync(path.join(ordinary, "AGENTS.md")), false);
  fs.rmSync(root, { recursive: true, force: true });
});
