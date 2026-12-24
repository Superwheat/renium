import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";

const [artifactRoot, version, repository, outputPath, minimumVersionPath] = process.argv.slice(2);
if (!artifactRoot || !version || !repository || !outputPath) {
  throw new Error("Usage: node generate-update-manifest.mjs ARTIFACT_ROOT VERSION OWNER/REPO OUTPUT [MINIMUM_VERSION_FILE]");
}

// The file names the oldest version that keeps working; builds before it
// refuse commands until updated. No file, or an empty one, retires nothing.
const minimumVersion =
  minimumVersionPath && fs.existsSync(minimumVersionPath) ? fs.readFileSync(minimumVersionPath, "utf8").trim() : "";
if (minimumVersion) {
  const numbers = (text) => /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$/.exec(text)?.slice(1).map(Number);
  const [minimum, release] = [numbers(minimumVersion), numbers(version)];
  if (!minimum) {
    throw new Error(`${minimumVersionPath} must hold one version like 1.2.3, not ${minimumVersion}`);
  }
  const differing = release ? minimum.findIndex((part, index) => part !== release[index]) : 0;
  if (!release || (differing !== -1 && minimum[differing] > release[differing])) {
    throw new Error(`The minimum version ${minimumVersion} is above the release ${version}`);
  }
}

const privateKeyBase64 = process.env.RENIUM_UPDATE_PRIVATE_KEY?.trim();
const publicKeyBase64 = process.env.RENIUM_UPDATE_PUBLIC_KEY?.trim();
if (!privateKeyBase64 || !publicKeyBase64) {
  throw new Error("RENIUM_UPDATE_PRIVATE_KEY and RENIUM_UPDATE_PUBLIC_KEY are required");
}

function walk(directory) {
  const files = [];
  for (const entry of fs.readdirSync(directory, { withFileTypes: true })) {
    const entryPath = path.join(directory, entry.name);
    if (entry.isDirectory()) {
      files.push(...walk(entryPath));
    } else if (entry.isFile()) {
      files.push(entryPath);
    }
  }
  return files;
}

const files = walk(artifactRoot);
const byName = new Map();
for (const file of files) {
  const name = path.basename(file);
  const entries = byName.get(name) ?? [];
  entries.push(file);
  byName.set(name, entries);
}

function one(name) {
  const matches = byName.get(name) ?? [];
  if (matches.length !== 1) {
    throw new Error(`Expected one ${name}, found ${matches.length}`);
  }
  return matches[0];
}

function artifact(name) {
  const file = one(name);
  return {
    url: `https://github.com/${repository}/releases/download/v${version}/${name}`,
    sha256: crypto.createHash("sha256").update(fs.readFileSync(file)).digest("hex"),
  };
}

// Renium 0.7.6 fails where a Linux row names a plugin; later versions take the
// one of any other row, which is the same file.
const platforms = [
  ["linux-aarch64", `renium-${version}-linux-arm64.zip`, `renium-${version}-linux-arm64.vsix`, false],
  ["linux-x86_64", `renium-${version}-linux-x64.zip`, `renium-${version}-linux-x64.vsix`, false],
  ["macos-aarch64", `renium-${version}-macos-arm64.zip`, `renium-${version}-darwin-arm64.vsix`, true],
  ["macos-x86_64", `renium-${version}-macos-x64.zip`, `renium-${version}-darwin-x64.vsix`, true],
  ["windows-aarch64", `renium-${version}-windows-arm64.zip`, `renium-${version}-win32-arm64.vsix`, true],
  ["windows-x86_64", `renium-${version}-windows-x64.zip`, `renium-${version}-win32-x64.vsix`, true],
];
const components = {};
for (const [platform, coreName, extensionName, hasPlugin] of platforms) {
  components[platform] = {
    cli: artifact(coreName),
    plugin: hasPlugin ? artifact("Renium.rbxm") : null,
    extension: artifact(extensionName),
  };
}

const payload = {
  schemaVersion: 1,
  version,
  components,
};
const privateKey = crypto.createPrivateKey({
  key: Buffer.from(privateKeyBase64, "base64"),
  format: "der",
  type: "pkcs8",
});
if (privateKey.asymmetricKeyType !== "ed25519") {
  throw new Error("RENIUM_UPDATE_PRIVATE_KEY must be an Ed25519 PKCS#8 DER key");
}
const publicKey = crypto.createPublicKey(privateKey).export({ format: "der", type: "spki" });
const rawPublicKey = publicKey.subarray(publicKey.length - 32).toString("base64");
if (rawPublicKey !== publicKeyBase64) {
  throw new Error("RENIUM_UPDATE_PUBLIC_KEY does not match the signing key");
}
const signature = crypto.sign(null, Buffer.from(JSON.stringify(payload)), privateKey).toString("base64");
const manifest = { payload, signature };
// Signed apart from the payload: builds before 0.6.18 verify the payload's
// signature over the fields they know, so a field added to it would stop
// their updates.
if (minimumVersion) {
  manifest.minimumVersion = minimumVersion;
  manifest.minimumVersionSignature = crypto
    .sign(null, Buffer.from(`renium-minimum-version:${minimumVersion}`), privateKey)
    .toString("base64");
}
fs.writeFileSync(outputPath, `${JSON.stringify(manifest, null, 2)}\n`);
