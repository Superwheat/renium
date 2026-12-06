import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const extensionRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const npmCommand = process.platform === "win32" ? "npm.cmd" : "npm";
const scripts =
  process.env.RENIUM_PREPUBLISH_CLI_ONLY === "1"
    ? ["sync-cli"]
    : ["generate-automation-api", "sync-assets", "sync-cli", "compile"];

for (const script of scripts) {
  const result = spawnSync(npmCommand, ["run", script], {
    cwd: extensionRoot,
    stdio: "inherit",
    windowsHide: true,
  });
  if (result.error) {
    throw result.error;
  }
  if (result.status !== 0) {
    process.exit(result.status ?? 1);
  }
}
