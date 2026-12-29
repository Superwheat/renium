import * as path from "path";
import { runJsonCli, runTextCli, type ExplorerConfig, type ExplorerHistoryEntry, type ExplorerHistoryGroup } from "./fileExplorerCore";

type SyncHistoryRow = {
  id: string;
  time: string;
  command: string;
  files: string[];
  fileCount?: number;
  undone?: boolean;
  undid?: string[];
};

const PROPERTY_EDIT = "bytecode-apply-property-batch";
const COMMANDS: Record<string, string> = {
  [PROPERTY_EDIT]: "Edit", ba: "Batch edit", cp: "Copy", cr: "Add", im: "Import", init: "New project",
  lon: "Live Sync", mv: "Move", pl: "Pull", ps: "Push", ren: "Rename", rev: "Undo", rm: "Delete", ro: "Live Sync",
  se: "Script edit", sy: "Sync",
};

/** The entry of `rbx rev --list`, and the file of it, that an id of the History tab names. */
export function syncHistoryTarget(id: string | undefined): { entry: string; file?: string } | undefined {
  const match = /^sync:(\d+)(?::(.+))?$/.exec(id ?? "");
  return match ? { entry: match[1], file: match[2] } : undefined;
}

/** What the commands and syncs of Renium changed, without the edits that `shown` has already. */
export function syncHistoryGroups(rows: SyncHistoryRow[], shown: ExplorerHistoryEntry[]): ExplorerHistoryGroup[] {
  const known = new Set<string>();
  for (const edit of shown.filter((entry) => entry.propertyName)) {
    const row = rows.find(({ id, command }) => command === PROPERTY_EDIT && !known.has(id)
      && Number(id) <= edit.createdUnixMs && edit.createdUnixMs - Number(id) < 10_000);
    if (row) {
      known.add(row.id);
    }
  }
  return rows.filter((row) => !known.has(row.id)).map((row) => {
    const created = Date.parse(row.time);
    const at = new Date(created);
    const time = at.toDateString() === new Date().toDateString() ? at.toLocaleTimeString() : at.toLocaleString();
    const names = row.files.map((file) => path.posix.basename(file).replace(/\.renium$/i, ""));
    const count = row.fileCount ?? names.length;
    const group = { createdUnixMs: created, firstCreatedUnixMs: created, lastCreatedUnixMs: created, entryCount: 1 };
    return {
      ...group,
      id: `sync:${row.id}`,
      title: `${COMMANDS[row.command] ?? `rbx ${row.command}`}: ${names.slice(0, 3).join(", ")}${count > 3 ? ` and ${count - 3} more` : ""}`,
      subtitle: row.undone ? `${time} · undone` : time,
      targetCount: count,
      services: [],
      undone: row.undone === true,
      items: row.files.map((file) => {
        const id = `sync:${row.id}:${file}`;
        return {
          ...group, id, openId: id, restoreId: id, service: "", className: "", pathSegments: [], createdLabel: time,
          timeLabel: "", targetLabel: file, editCount: 1, hasSourceBackup: true, hasSettingsBackup: false,
          wholeOnly: row.undone === true || /\.renium$/i.test(file),
        };
      }),
    };
  });
}

export async function listSyncHistory(config: ExplorerConfig): Promise<SyncHistoryRow[]> {
  return (await runJsonCli<{ entries?: SyncHistoryRow[] }>(config, ["rev", "--list", "--limit", "200"])).entries ?? [];
}

/** A file as it was before the entry, a store as its text. */
export function textBeforeSync(config: ExplorerConfig, entry: string, file: string): Promise<string> {
  return runTextCli(config, ["rev", "--sync", entry, "--path", file, "--print"]);
}

export function revertSync(config: ExplorerConfig, entry: string, file?: string): Promise<{ changedPaths?: string[]; restored?: string }> {
  return runJsonCli(config, ["rev", "--sync", entry, ...(file ? ["--path", file] : ["--details"])]);
}
