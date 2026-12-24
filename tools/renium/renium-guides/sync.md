# Sync

`rbx pl` brings Studio changes into the files and never overwrites or removes local work it has not synced. `rbx ps` sends file edits to Studio and leaves Studio's own changes alone. Live Sync handles both directions, and it is what a user who says sync or start sync asks for.
First connection: `rbx lon` in a new project pulls every service; in a partly pulled one it pulls the services the folder lacks once the files it holds match Studio (a difference there waits as a conflict and nothing is written); a `pi`-imported project pulls once after Studio opens the place; an existing project runs only `rbx lon`.

```powershell
rbx pl
rbx ps src/ServerScriptService/Main.server.luau   # a push of up to 25 scripts reads them back: `verified: true`
rbx lon
rbx lst
rbx lof
```

`ps` pushes files or directories; for store edits pass the store file with `-i ID` per instance (with its subtree), or `-u` to upsert without deleting; deletions need the store file without `-i`.
New and edited scripts go straight in, however many. A push, `prop` or `del` with more than `liveSync.changesThreshold` other changes (default 5, 0 = scripts count too) applies nothing and fails with `heldForReview` and the change list in `review`; in a batch the pushes, saves, publishes and Play starts after it are held. Explain the effect in plain language, ask the user and rerun with `--yes` only after approval.
Script files named on the `ps` command line apply without the hold if they pass syntax checks. Use `ps -s SERVICE` for a service's store file. Editor and Live Sync reviews also accept `rbx rv apply|skip`. `--no-review` also disables protected writes.
Work in the place folder or add `--place <alias|placeId>`.
If bulk reader discovery fails, keep the same `ps` arguments and add `--slow-import` to allow individual field writes.

## Live Sync

Start once for sustained editing. Saved files and Studio edits sync both ways. Unsaved buffers do not sync; file edits during Play wait for Edit mode.
`lon` returns while the first comparison still runs (`daemon.settled: false`); `rbx lon --wait 120` returns once it has settled, or `rbx lst --wait 120` later.
In a Team Create place every collaborator's Renium stays connected and pulls, pushes, runs code and plays; one Renium at a time runs Live Sync there, and the others see its edits through Team Create. Where a collaborator's runs, `rbx lon` is refused with their name, user id, how long it has run and their Renium version, and `lst` shows them as `liveSyncHolder`.
Tell the user; `rbx lon --take-over` moves Live Sync here and ends the collaborator's, so run it only on the user's word. A Live Sync that was taken over stops with the collaborator named in its error. `olderReniums` names collaborators on a Renium older than 0.7.1, which cannot say whether its Live Sync runs.

Trust successful edits while Live Sync reports no problem. Don't poll, push, reread Studio, or launch Play after every save.
Use `rbx lst --wait` (10 s, or a number up to 120) only when the next step needs completed sync, after a reported problem, or when asked.

On failure, inspect `rbx lst --details`, fix the cause, then retry with `rbx rp`. Failed edits stay pending; `rbx dp` discards them.
`lst` restores enabled watchers after a daemon restart; a running daemon alone is no reason to push.

## First connection and conflicts

`no_studio` and `rbx status` carry `diagnosis.verdict`: Studio closed or another place open means `rbx ro`, which commands that work from Edit already do by themselves; relay other verdicts unchanged. The verdict also names a Studio that its own Renium panel keeps off: Disconnect was pressed there (with the place and the time), Auto connect or Auto reconnect is off, or the panel's ports differ from the daemon's. Those are the user's settings: say what the verdict says, or reopen the place with `rbx ro`.

Live Sync compares each side with their last common Renium state: one-sided changes transfer, independent edits merge, conflicts wait without overwriting either side. Something you added that both sides now lack was deleted in Studio and synced; ask before restoring it.

A place closed without saving can reopen older than the files: set `rbx cfg set liveSync.initialSyncPriority verify` before `rbx ro`, then read `rbx lst --details`.

`rbx lon`/`rbx lst` list each open conflict as one line: ID, file, instance, field, and what Studio, the files and the last sync hold (scripts: `filesDiff`/`studioDiff`). `rbx lst --details` has the records with whole values and evidence (`filesChangedAt`/`studioChanged`, `decidable`).
Decide each from its values: `rbx lon --resolve ID=studio|editor`, repeated, all in one run (any conflict left open: nothing applies); `--prefer studio|editor` decides all. Compare both edits to the base and propose a merge for the user to confirm. For example, “In the shop script, Studio added a purchase limit and the file fixes a price. I’d keep both.
Apply that?” If both changed the same script, combine the compatible edits in the file before choosing `editor`. `decidable: false` (PackageLink edits, ambiguous pairings): fix by hand. Decisions settle only what both sides changed; one-sided changes go over.
Files you cannot account for (older copies, foreign folders): ask, or take Studio's service with `rbx lof`, `rbx pl -s SERVICE --replace-local`, `rbx lon`. That pull removes scripts Studio lacks, and `rbx rev --sync ID` (IDs from `rbx rev --list`) restores them.

`rbx cfg set liveSync.initialSyncPriority reconcile|verify`: `reconcile` applies the comparison; `verify` lists paths in `rbx lst --details` as `push:` (files differ) or `pull:` (Studio differs) and holds pushes and pulls (`pushesPaused`) until `rbx lon --prefer studio|editor`; without differences it continues in reconcile. `liveSync.initialConflictPreference`: `none`, `studio`, `editor`.

## Manual sync

Without Live Sync, pass files or directories to `ps`; Renium batches them by service.
A store edit pushes what it changed with `--push`. Later, pass its changed paths and settings IDs (`-i Service/ID`, since IDs repeat per store; `--output-mode json` shows them) to keep the push scoped.
`rbx ps` without paths sends every file edit since the last sync; with a store file or `-s SERVICE`, every edit in that service. Studio's own changes and content the files never had stay in Studio, and `note` names their services: `rbx pl -s SERVICE` brings them into the files.
Where Studio changed the same script or value too, both edits merge; if they changed something differently, nothing is sent, and the answer is `ok:false` with the `conflicts` and their IDs for `rbx lon --resolve`. `rbx ps FILE` sends nothing if Studio changed that script since the last sync. Only `--replace-studio` makes Studio hold exactly what the files hold; it undoes Studio's changes and deletes content the files lack, with a FILE only that script's.
A script file or folder you move or rename on disk keeps its instance with attributes, tags and children, as `rbx mv` does; one you also rewrote for the most part under another name counts as a new script. Without its `init` file a script that holds instances becomes a Folder with them.

Pulls restore read-only `.renium` link mirrors from their saved packages (`readOnlyLinksRestored` lists them; a difference does not tell which copy is newer). Push the link path to apply the package in Studio, or edit the source and run `lk`. Restores are not user edits in Live Sync. `ps --override-packages` bypasses push protection; a later pull restores the package again. See [links](links.md) for stray files.

`ps --verify` compares script sources and pushes nothing (`sourceVerifyErrors` lists mismatches; all scripts without paths). Every script push verifies all pushed script sources automatically (`sourceVerified`, `verified: true`); `--verify-sources` is accepted for compatibility but no longer needed. Reads of `Instance.Source` are no substitute: an open ScriptDocument can differ.

Place- and experience-level settings controlled by Roblox Game Settings / Creator Dashboard (such as `Players.MaxPlayers`, `PreferredPlayers`, permissions, and API access) are not applied from `.rbxl` or `.renium` files on live servers; configure them on the Creator Dashboard or via `rbx oc` (for example `rbx oc place update`). Exports and comparisons keep whatever Studio last wrote.

## File-backed undo

Every command that overwrites or deletes script files (`se`, `br`, `ba`, `pi`, `pl`, Live Sync, `rev` itself) first keeps their text in `.renium/editor-history`. `rbx rev --list` names each entry's `time`, `command` and `files`; edits you make outside Renium are not kept.
`rbx rev --path FILE` puts one script back as it was before the last command that changed it, wherever the script is now, and says which command that was; a second one takes it back again. Edits made outside Renium before that command stay. `--sync ID` picks another entry and `--print` only prints the text. A deleted script comes back as its file: attributes and children that were only in the store do not.
`rbx rev --sync latest` undoes the newest entry whole (a returned `historyId` or an ID from the list selects another); it refuses newer edits and unconfirmed transactions, and `undo` in its answer takes it back. An entry of `ps` holds what Studio had. Entries without an `id` are small pushes; `--path FILE` reads those.

Live Sync transfers restored files; otherwise add `--apply-studio`. `--details` lists every restored path.

## Packages owned by others

Pushes into Roblox packages this account does not own are refused. Revert to the package's content, or unlink it in Studio (right-click the root, Unlink from Package).

## Protect local work

`rbx pl -s StarterGui --wait 30` (several services: `-s StarterGui,Workspace` or `-s StarterGui -s Workspace`) checks each script, store and adapter source against its latest pull, push or Live Sync; a place file that `pi` read or `bep -o` wrote counts as a sync once Studio opens it.
`rbx pi PLACE` over a project stops and lists the files that changed since the last import or sync; `rbx pi PLACE --replace-local` overwrites and deletes them, and `rbx rev` brings them back.
Local additions, edits, deletions, restored files and files that were never synced stay, listed in `keptFiles`, and `next` gives the `rbx ps` that sends them. When Studio's copy differs too, `conflicts` lists the file, `ok` is false and its service stays dirty; `rbx ps` merges those. A store stays too where Studio removed or moved a script the files edited. `removedPaths` lists synced files that went away because Studio no longer has them.
The result shows the first 20 paths in each list and totals in `changedPathCount`, `removedPathCount`, `keptFileCount` and `conflictCount`.

Inspect the differences before choosing a side. Use `rbx ps` to send local edits. To take Studio's copy of the entire selected service, use `rbx pl -s StarterGui --replace-local`. A deleted store file is written again by a plain `rbx pl`. `--wait 30` means `--wait-seconds 30` wherever the command has no other `--wait` option.

`rbx rev --list` shows the newest 20 entries and the total. Use `rbx rev --list --limit 50` for more. `rbx rev --preview ID` checks and records the chain from the newest entry through ID. `rbx rev --through ID` rechecks and applies that chain locally. If the chain changed, it shows the current entries and stops. Review them with a fresh preview. Inspect one file with `rbx rev --sync ID --path FILE --print`.

If `mv --push` loses its connection during the move or the following push, reconnect and run the returned MCP check. If only the source exists, run the returned reparent command, then check again. If only the destination exists, finish with the returned scoped `ps` command. Inspect both paths before proceeding in any other state.

`rbx ro --check` reports the selected place, `alreadyOpen`, `connected` and the available runtime identity without launching. `rbx status` reports the window and available log evidence. `rbx dm status` includes active and queued requests, project, time in phase and held Studio gates.

## Short forms

- `pl --wait 30` keeps every local file, edit and deletion Renium has not synced (`keptFiles`, `conflicts`), also on the first pull; `next` says how to send them, and `removedPaths` lists files that went away because Studio no longer has them. `pl -s SERVICE --replace-local` replaces that service. Conflicted services stay dirty.
  `ps` without paths sends the file edits and leaves Studio's own changes alone, named in `note`; `ps --replace-studio` undoes those too. Path lists show 20 entries, then a total. `--wait` aliases `--wait-seconds` where available. `rev --list --limit 50` shows more history. `rev --through ID` requires a matching `rev --preview ID` and stops if the chain changed.
- `ro --check` reports connection and target. `dm status` shows active work. After interrupted `mv --push`, run the returned check. Reparent if only the source exists, then confirm only the destination exists before the scoped push.
