import * as fs from "fs";
import * as path from "path";

const PROJECT_FILES = ["renium.experience.json", "renium.project.json", "renium.project.jsonc"] as const;

const OLD_AGENT_MARKER = /^renium-\d+\.\d+\.\d+$/;
const GUIDE_VERSION = /^<!-- renium-version: ([^ ]+) -->$/;

function guideVersion(contents: Buffer): string | undefined {
  return contents.toString("utf8").split(/\r?\n/, 1)[0]?.match(GUIDE_VERSION)?.[1];
}

function agentInstructions(pointer: string, current = ""): string {
  if (current.includes(pointer.trimEnd())) {
    return current;
  }
  if (OLD_AGENT_MARKER.test(current.trimEnd().split(/\r?\n/).at(-1) ?? "")) {
    return pointer;
  }
  const separator = current.length === 0 || current.endsWith("\n\n")
    ? ""
    : current.endsWith("\n") ? "\n" : "\n\n";
  return `${current}${separator}${pointer}`;
}

export function isReniumProjectRoot(projectRoot: string): boolean {
  return PROJECT_FILES.some((name) => fs.existsSync(path.join(projectRoot, name)));
}

/** `rbx init` adds the guides where a coding agent is. Here they are only kept up to date. */
function hasGuides(projectRoot: string): boolean {
  return isReniumProjectRoot(projectRoot) && fs.existsSync(path.join(projectRoot, "RENIUM.md"));
}

export function ensureReniumAgentInstructions(
  extensionRoot: string,
  projectRoot: string,
  force = false,
): string[] {
  if (!fs.existsSync(projectRoot)
    || !fs.statSync(projectRoot).isDirectory()
    || (!force && !hasGuides(projectRoot))) {
    return [];
  }

  const written: string[] = [];
  const write = (target: string, contents: Buffer | string): void => {
    if (fs.existsSync(target) && fs.readFileSync(target).equals(Buffer.from(contents))) {
      return;
    }
    fs.writeFileSync(target, contents);
    written.push(target);
  };

  const packagedGuide = path.join(extensionRoot, "resources", "RENIUM.md");
  const packagedTopics = path.join(extensionRoot, "resources", "RENIUM");
  const sourceRoot = path.resolve(extensionRoot, "..", "renium");
  const guideSource = fs.existsSync(packagedGuide)
    ? packagedGuide
    : path.join(sourceRoot, "renium-agents.md");
  const topicSource = fs.existsSync(packagedTopics)
    ? packagedTopics
    : path.join(sourceRoot, "renium-guides");
  const projectGuide = path.join(projectRoot, "RENIUM.md");
  const packagedGuideContents = fs.readFileSync(guideSource);
  const packagedVersion = guideVersion(packagedGuideContents);
  if (!packagedVersion) {
    throw new Error("The packaged RENIUM.md is missing its version marker.");
  }
  const deferUpdate = !force && fs.existsSync(projectGuide)
    && guideVersion(fs.readFileSync(projectGuide)) !== packagedVersion;
  if (!deferUpdate) {
    write(projectGuide, packagedGuideContents);
    const projectTopics = path.join(projectRoot, "RENIUM");
    fs.mkdirSync(projectTopics, { recursive: true });
    const guides = (folder: string): string[] => ["", "best-practices"]
      .flatMap((part) => fs.existsSync(path.join(folder, part))
        ? fs.readdirSync(path.join(folder, part)).map((name) => path.join(part, name))
        : [])
      .filter((name) => name.endsWith(".md"))
      .sort();
    const topicNames = guides(topicSource);
    for (const name of guides(projectTopics)) {
      // The project's own map, which `rbx` writes.
      if (!topicNames.includes(name) && name !== "map.md") {
        fs.rmSync(path.join(projectTopics, name));
        written.push(path.join(projectTopics, name));
      }
    }
    fs.mkdirSync(path.join(projectTopics, "best-practices"), { recursive: true });
    for (const name of topicNames) {
      write(path.join(projectTopics, name), fs.readFileSync(path.join(topicSource, name)));
    }
  }

  const pointer = fs.readFileSync(path.join(extensionRoot, "resources", "RENIUM.pointer.md"), "utf8");
  // Claude Code inlines `@RENIUM.md` from CLAUDE.md, so the guide is in
  // context before the first command instead of costing a read.
  const claudePointerPath = path.join(extensionRoot, "resources", "CLAUDE.pointer.md");
  const claudePointer = fs.existsSync(claudePointerPath) ? fs.readFileSync(claudePointerPath, "utf8") : pointer;
  for (const name of ["AGENTS.md", "CLAUDE.md"]) {
    const target = path.join(projectRoot, name);
    const saved = fs.existsSync(target) ? fs.readFileSync(target, "utf8") : "";
    if (name === "CLAUDE.md" && saved.toLowerCase().includes("agents.md")) {
      continue;
    }
    // The Claude pointer has more than one line, so a file saved with CRLF
    // holds it with CRLF inside: it is matched on LF text and written back in
    // the file's own line endings.
    const unchanged = saved.replace(/\r\n/g, "\n");
    let current = unchanged;
    const filePointer = name === "CLAUDE.md" ? claudePointer : pointer;
    if (name === "CLAUDE.md" && filePointer !== pointer && current.includes(pointer.trimEnd())) {
      current = current.replace(pointer.trimEnd(), claudePointer.trimEnd());
    }
    // Earlier versions imported the guide alone; the project map is the
    // pointer's last line.
    const guideImport = claudePointer.trimEnd().split("\n").slice(0, -1).join("\n");
    if (name === "CLAUDE.md" && guideImport
      && !current.includes(claudePointer.trimEnd()) && current.includes(guideImport)) {
      current = current.replace(guideImport, claudePointer.trimEnd());
    }
    const merged = agentInstructions(filePointer, current);
    if (merged !== unchanged) {
      write(target, saved.includes("\r\n") ? merged.replace(/\n/g, "\r\n") : merged);
    }
  }
  return written;
}
