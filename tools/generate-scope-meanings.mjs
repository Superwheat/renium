// Renews what the steps in a MicroProfiler recording mean, by group and name, from
// the reference that Roblox keeps beside its library for recordings.
import fs from "node:fs";

const source = "https://raw.githubusercontent.com/Roblox/libmp/main/";
const outputPath = new URL(
  "renium/src/studio/automation/microprofiler/meanings.tsv",
  import.meta.url,
);

async function text(path) {
  const response = await fetch(source + path);
  if (!response.ok) {
    throw new Error(`${path}: ${response.status}`);
  }
  return response.text();
}

const lines = (await text("docs/ALL-SCOPES.md")).split(/\r?\n/);
const license = (await text("LICENSE")).trim().split(/\r?\n/);
const rows = new Map();
let group = "";
for (const [index, line] of lines.entries()) {
  group = line.match(/^# .*`(.+)\.md`/)?.[1] ?? group;
  const heading = line.match(/^##+ (.+)$/)?.[1];
  const said = lines.slice(index + 1).find((next) => next.trim());
  const meaning = said?.match(/^\*\*(.+)\*\*$/)?.[1];
  if (!heading || !meaning) {
    continue;
  }
  let dashes = 0;
  const plain = meaning
    .replaceAll("`", "")
    .replace(/\s+\u2014\s+/g, () => (dashes++ ? ", " : ": "))
    .replaceAll("\u2014", "-");
  const names = heading.replace(/\\(.)/g, "$1").replace(/ \((?:and )?variants\)$/, "");
  for (const name of names.split(" / ")) {
    const key = `${group}\t${name.trim()}`;
    if (!rows.has(key)) {
      rows.set(key, plain);
    }
  }
}
const table = [...rows].map(([key, meaning]) => `${key}\t${meaning}`);
fs.writeFileSync(
  outputPath,
  [...license.map((line) => `# ${line}`.trimEnd()), ...table, ""].join("\n"),
);
console.log(`${table.length} steps`);
