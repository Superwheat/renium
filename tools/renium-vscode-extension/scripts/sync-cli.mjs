import childProcess from "node:child_process";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const extensionRoot = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const repoRoot = path.resolve(extensionRoot, "..", "..");
const binaryName = process.platform === "win32" ? "renium.exe" : "renium";
const configuredSource = process.env.RENIUM_CLI_BUILD?.trim();
const candidates = [
  configuredSource,
  path.join(repoRoot, "tools", "renium", "target", "release", binaryName),
  path.join(repoRoot, binaryName),
].filter(Boolean);
const source = candidates.find((candidate) => fs.existsSync(candidate) && fs.statSync(candidate).isFile());
if (!source) {
  throw new Error(`Renium CLI was not found. Build tools/renium in release mode or set RENIUM_CLI_BUILD.`);
}

const packageJson = JSON.parse(fs.readFileSync(path.join(extensionRoot, "package.json"), "utf8"));
const targetPlatform = process.env.RENIUM_CLI_TARGET_PLATFORM?.trim() || process.platform;
const targetArchitecture = process.env.RENIUM_CLI_TARGET_ARCH?.trim() || process.arch;
const foreignTarget = targetPlatform !== process.platform || targetArchitecture !== process.arch;
const declaredVersion = process.env.RENIUM_CLI_VERSION?.trim();
if (foreignTarget && declaredVersion) {
  if (declaredVersion !== String(packageJson.version)) {
    throw new Error(`Renium CLI version ${declaredVersion} does not match extension v${packageJson.version}.`);
  }
} else {
  const versionResult = childProcess.spawnSync(source, ["--version"], {
    encoding: "utf8",
    windowsHide: true,
  });
  const versionOutput = `${versionResult.stdout ?? ""}\n${versionResult.stderr ?? ""}`;
  const versionMatch = versionOutput.match(/^renium\s+(\d+\.\d+\.\d+)\s*$/m);
  if (versionResult.status !== 0 || versionMatch?.[1] !== String(packageJson.version)) {
    throw new Error(`Renium CLI at ${source} does not match extension v${packageJson.version}.`);
  }
}

const destinationDir = path.join(extensionRoot, "bin", `${targetPlatform}-${targetArchitecture}`);
fs.mkdirSync(destinationDir, { recursive: true });
const destination = path.join(destinationDir, targetPlatform === "win32" ? "renium.exe" : "renium");
fs.copyFileSync(source, destination);
fs.copyFileSync(
  path.join(repoRoot, "tools", "renium", "renium-agents.md"),
  path.join(destinationDir, "renium-agents.md"),
);
const wineProgram = path.join(path.dirname(source), "renium.exe");
if (targetPlatform === "linux" && fs.existsSync(wineProgram)) {
  fs.copyFileSync(wineProgram, path.join(destinationDir, "renium.exe"));
}
const guideDestination = path.join(destinationDir, "renium-guides");
fs.rmSync(guideDestination, { recursive: true, force: true });
fs.cpSync(path.join(repoRoot, "tools", "renium", "renium-guides"), guideDestination, {
  recursive: true,
});
const launcher = path.join(destinationDir, "rbx");
fs.copyFileSync(path.join(repoRoot, "tools", "renium", "package", "rbx"), launcher);
if (targetPlatform === "win32") {
  fs.copyFileSync(path.join(repoRoot, "tools", "renium", "package", "rbx.cmd"), path.join(destinationDir, "rbx.cmd"));
  fs.rmSync(path.join(destinationDir, "rbx-run.ps1"), { force: true });
} else if (process.platform !== "win32") {
  fs.chmodSync(destination, 0o755);
  fs.chmodSync(launcher, 0o755);
}

process.stdout.write(`Bundled ${source} as ${destination}\n`);
