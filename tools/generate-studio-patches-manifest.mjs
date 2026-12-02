import crypto from "node:crypto";
import fs from "node:fs";
import path from "node:path";

const [patchesDir, helpersDir, releaseTag, activeStudioVersion, repository, outputPath, existingManifestPath] =
  process.argv.slice(2);

if (!patchesDir || !helpersDir || !releaseTag || !activeStudioVersion || !repository || !outputPath) {
  throw new Error(
    "Usage: node generate-studio-patches-manifest.mjs PATCHES_DIR HELPERS_DIR RELEASE_TAG ACTIVE_STUDIO_VERSION OWNER/REPO OUTPUT [EXISTING_MANIFEST]"
  );
}

const privateKeyBase64 = process.env.RENIUM_UPDATE_PRIVATE_KEY?.trim();
const publicKeyBase64 = process.env.RENIUM_UPDATE_PUBLIC_KEY?.trim();
if (!privateKeyBase64 || !publicKeyBase64) {
  throw new Error("RENIUM_UPDATE_PRIVATE_KEY and RENIUM_UPDATE_PUBLIC_KEY are required");
}

function sha256File(filePath) {
  return crypto.createHash("sha256").update(fs.readFileSync(filePath)).digest("hex");
}

let previousPatches = {};
if (existingManifestPath && fs.existsSync(existingManifestPath)) {
  try {
    const parsed = JSON.parse(fs.readFileSync(existingManifestPath, "utf8"));
    if (parsed?.payload?.patches && typeof parsed.payload.patches === "object") {
      previousPatches = parsed.payload.patches;
    }
  } catch {
    previousPatches = {};
  }
}

const helperFiles = [
  ["studioHelper", "renium-studio-helper.dll"],
  ["audio", "renium-audio.dll"],
  ["fps", "renium-fps.dll"],
  ["launch", "renium-launch.dll"],
];

const builtHelpers = {};
for (const [key, fileName] of helperFiles) {
  const full = path.join(helpersDir, fileName);
  if (fs.existsSync(full)) {
    builtHelpers[key] = {
      url: `https://github.com/${repository}/releases/download/${releaseTag}/${fileName}`,
      sha256: sha256File(full),
    };
  }
}

const patches = { ...previousPatches };
const specFiles = fs
  .readdirSync(patchesDir)
  .filter((name) => name.endsWith(".json"))
  .sort();

for (const name of specFiles) {
  const spec = JSON.parse(fs.readFileSync(path.join(patchesDir, name), "utf8"));
  const version = spec.studioVersion;
  if (!version) {
    throw new Error(`Missing studioVersion in ${name}`);
  }
  const prev = previousPatches[version];
  const isActive = version === activeStudioVersion;
  const locators = {
    submitTaskRva: spec.windowsX64?.locators?.submitTaskRva ?? null,
    submitTaskAnchors: spec.windowsX64?.locators?.submitTaskAnchors ?? [],
    submitTaskSignature: spec.windowsX64?.locators?.submitTaskSignature ?? null,
    serializerSignature: spec.windowsX64?.locators?.serializerSignature ?? null,
  };
  const helpers = isActive
    ? {
        studioHelper: builtHelpers.studioHelper ?? null,
        audio: builtHelpers.audio ?? null,
        fps: builtHelpers.fps ?? null,
        launch: builtHelpers.launch ?? null,
      }
    : prev?.windowsX64?.helpers ?? {
        studioHelper: null,
        audio: null,
        fps: null,
        launch: null,
      };
  patches[version] = {
    studioVersion: version,
    patchRevision: Number(spec.patchRevision ?? 1),
    releaseTag: isActive ? releaseTag : prev?.releaseTag ?? `studio-patch-${version}`,
    publishedAt: spec.publishedAt ?? new Date().toISOString().slice(0, 10),
    notes: spec.notes ?? "",
    windowsX64: {
      imageSha256: spec.windowsX64?.imageSha256 ?? null,
      locators,
      helpers,
    },
  };
}

// Keep keys sorted deterministically so Rust serde_json::to_vec(&payload) matches byte-for-byte.
const sortedPatches = {};
for (const key of Object.keys(patches).sort()) {
  sortedPatches[key] = patches[key];
}

const payload = {
  schemaVersion: 1,
  generatedAtUnix: Math.floor(Date.now() / 1000),
  patches: sortedPatches,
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

const signature = crypto
  .sign(null, Buffer.from(JSON.stringify(payload)), privateKey)
  .toString("base64");

fs.writeFileSync(outputPath, `${JSON.stringify({ payload, signature }, null, 2)}\n`);
