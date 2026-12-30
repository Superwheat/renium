// Runs Renium's tests from programs compiled on another machine, which
// tools/pack-tests.sh packed: node compiled.mjs PART... in the folder they were
// unpacked in.
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import path from "node:path";

// The simulated days hold each other up within one process, and take most of the
// time. Every test belongs to exactly one part, by its name.
const only = (name, ...skipped) => [name, ...skipped].flatMap((text, index) => (index ? ["--skip", text] : text));
const parts = {
  edits: only("day_sim::seeded_days_of_edits"),
  seeded: only("day_sim::seeded_days_", "day_sim::seeded_days_of_edits"),
  days: only("day_sim::", "day_sim::seeded_days_"),
  automation: only("automation::", "day_sim::"),
  rest: ["--skip", "automation::", "--skip", "day_sim::"],
};

const root = process.cwd();
const { tests, renium, built } = JSON.parse(readFileSync("tests.json", "utf8"));
const folder = path.join(root, "tools", "renium");
const env = {
  ...process.env,
  CARGO_MANIFEST_DIR: folder,
  CARGO_BIN_EXE_renium: path.join(root, renium),
  OUT_DIR: path.join(root, built),
};
// GitHub's Windows machines work on a faster drive than the one of the user's folder.
if (process.platform === "win32" && process.env.RUNNER_TEMP) env.TEMP = env.TMP = process.env.RUNNER_TEMP;

const isMain = (program) => /^renium-[0-9a-f]+(\.exe)?$/.test(path.basename(program));
let failed = false;
const run = (program, args) => {
  console.log(`${path.basename(program)} ${args.join(" ")}`);
  const { status, signal, error } = spawnSync(path.join(root, program), args, { cwd: folder, env, stdio: "inherit" });
  if (status === 0) return;
  failed = true;
  console.log(`${path.basename(program)} ended with ${error ?? signal ?? status}`);
};

for (const part of process.argv.slice(2)) {
  if (!parts[part]) throw new Error(`no part is called ${part}: ${Object.keys(parts).join(", ")}`);
  run(tests.find(isMain), parts[part]);
  if (part === "rest") for (const program of tests) if (!isMain(program)) run(program, []);
}
process.exit(failed ? 1 : 0);
