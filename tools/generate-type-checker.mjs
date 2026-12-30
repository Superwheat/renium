// Renews tools/renium/type-checker.json for a release of Renium: the type
// checker and the types of Roblox's API it may use, by their SHA-256. From the
// same types it writes the events, methods and callbacks of each class, which
// `rbx test --offline` knows its instances by.
import crypto from "node:crypto";
import fs from "node:fs";
import zlib from "node:zlib";

const repository = "JohnnyMorganz/luau-lsp";
const types = "scripts/globalTypes.None.d.luau";
const builds = ["win64", "macos", "linux-x86_64", "linux-arm64"];
const outputPath = new URL("renium/type-checker.json", import.meta.url);
const membersPath = new URL("renium/src/project/unit_members.txt", import.meta.url);

async function download(url) {
  const response = await fetch(url);
  if (!response.ok) {
    throw new Error(`${url}: ${response.status}`);
  }
  return Buffer.from(await response.arrayBuffer());
}

const api = async (route) =>
  JSON.parse(await download(`https://api.github.com/repos/${repository}/${route}`));

function sha256(bytes) {
  return crypto.createHash("sha256").update(bytes).digest("hex");
}

function programIn(zip) {
  let at = zip.readUInt32LE(zip.lastIndexOf("PK\x05\x06") + 16);
  while (zip.readUInt32LE(at) === 0x02014b50) {
    const nameEnd = at + 46 + zip.readUInt16LE(at + 28);
    if (zip.toString("utf8", at + 46, nameEnd).startsWith("luau-lsp")) {
      const local = zip.readUInt32LE(at + 42);
      const start = local + 30 + zip.readUInt16LE(local + 26) + zip.readUInt16LE(local + 28);
      const held = zip.subarray(start, start + zip.readUInt32LE(at + 20));
      return zip.readUInt16LE(at + 10) === 0 ? held : zlib.inflateRawSync(held);
    }
    at = nameEnd + zip.readUInt16LE(at + 30) + zip.readUInt16LE(at + 32);
  }
  throw new Error("The archive holds no luau-lsp");
}

function membersOf(source) {
  const classes = new Map();
  const declared = /^declare extern type (\w+)(?: extends (\w+))? with\n(.*?)^end$/gms;
  for (const [, name, base, body] of source.replaceAll("\r\n", "\n").matchAll(declared)) {
    classes.set(name, { base, body });
  }
  const isObject = (name) =>
    name === "Object" || (classes.has(name) && isObject(classes.get(name).base));
  const lines = [];
  for (const [name, { body }] of classes) {
    const kinds = [
      /^\t(\w+): RBXScriptSignal/gm,
      /^\t+function (\w+)\(/gm,
      /^\t(\w+): \(.*\) -> /gm,
    ].map((kind) => [...new Set([...body.matchAll(kind)].map((found) => found[1]))].sort().join(" "));
    if (isObject(name) && kinds.some(Boolean)) {
      lines.push(`${name}/${kinds.join(":").replace(/:+$/, "")}`);
    }
  }
  return `${lines.sort().join("\n")}\n`;
}

const version = process.argv[2] ?? (await api("releases/latest")).tag_name;
const programs = {};
for (const build of builds) {
  const url = `https://github.com/${repository}/releases/download/${version}/luau-lsp-${build}.zip`;
  programs[build] = sha256(programIn(await download(url)));
}
const [{ sha: commit }] = await api(`commits?per_page=1&path=${types}`);
const declarations = await download(
  `https://raw.githubusercontent.com/${repository}/${commit}/${types}`
);
const known = { version, programs, commit, types: sha256(declarations) };
fs.writeFileSync(outputPath, `${JSON.stringify(known, null, 2)}\n`);
fs.writeFileSync(membersPath, membersOf(declarations.toString("utf8")));
console.log(`luau-lsp ${version}, types of ${commit}`);
