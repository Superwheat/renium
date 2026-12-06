import { spawnSync } from "node:child_process";
import path from "node:path";
import { fileURLToPath } from "node:url";

const extensionRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const steps =
  process.env.RENIUM_PREPUBLISH_CLI_ONLY === "1"
    ? [[path.join(extensionRoot, "scripts", "sync-cli.mjs")]]
    : [
        [path.join(extensionRoot, "scripts", "generate-automation-api.mjs")],
        [path.join(extensionRoot, "scripts", "sync-assets.mjs")],
        [path.join(extensionRoot, "scripts", "sync-cli.mjs")],
        [path.join(extensionRoot, "node_modules", "typescript", "bin", "tsc"), "-p", "."],
      ];

for (const args of steps) {
  const result = spawnSync(process.execPath, args, {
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
