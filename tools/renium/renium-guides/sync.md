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

`ps` pushes files or directories, a deleted file by the path it had, and `renium.project.jsonc` for what its `tree` gives; for store edits pass the store file with `-i ID` per instance (with its subtree), or `-u` to upsert without deleting; deletions need the store file without `-i`.
New and edited scripts go straight in, however many. A push, `prop` or `del` with more than `liveSync.changesThreshold` other changes (default 5, 0 = scripts count too) applies nothing and fails with `heldForReview`; `review` lists what would change in Studio, `Workspace.Door: Transparency 0 -> 0.5` for a value and `+` or `-` before an instance that comes or goes; in a batch the pushes, saves, publishes and Play starts after it are held. Explain the effect in plain language, ask the user and rerun with `--yes` only after approval.
Script files named on the `ps` command line apply without the hold if they pass syntax checks. Use `ps -s SERVICE` for a service's store file. Editor and Live Sync reviews also accept `rbx rv apply|skip`. `--no-review` also leaves out protected writes, which `unsupportedProperties` then names.
Work in the place folder, add `--place <alias|placeId>`, or name files from the project root (`places/lobby/src/...`).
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

## Sync conflicts and the first connection

`no_studio` and `rbx status` carry `diagnosis.verdict`: Studio closed or another place open means `rbx ro`, which commands that work from Edit already do by themselves; relay other verdicts unchanged. The verdict also names a Studio that its own Renium panel keeps off: Disconnect was pressed there (with the place and the time), Auto connect or Auto reconnect is off, or the panel's ports differ from the daemon's. Those are the user's settings: say what the verdict says, or reopen the place with `rbx ro`.

Live Sync compares each side with their last common Renium state: one-sided changes transfer, independent edits merge, conflicts wait without overwriting either side. Something you added that both sides now lack was deleted in Studio and synced; ask before restoring it.

A place that opens without work Studio had taken, after a crash or a close without saving, gets it again as soon as Renium opens it (`so`, `ro` or a command that needs Studio), else from the next `rbx ps` (also of one file or service) or `rbx lon`. The answer names what was sent again, or what is still missing there. What was changed in Studio since it opened stays.

`rbx lon`/`rbx lst` list each open conflict as one line: ID, file, instance, field, and what Studio, the files and the last sync hold (scripts: `filesDiff`/`studioDiff`). `rbx lst --details` has the records with whole values and evidence (`filesChangedAt`/`studioChanged`, `decidable`).
Decide each from its values: `rbx lon --resolve ID=studio|editor`, repeated, all in one run (any conflict left open: nothing applies); `--prefer studio|editor` decides all. Compare both edits to the base and propose a merge for the user to confirm. For example, “In the shop script, Studio added a purchase limit and the file fixes a price. I’d keep both.
Apply that?” If both changed the same script, combine the compatible edits in the file before choosing `editor`. `decidable: false` (PackageLink edits, ambiguous pairings): fix by hand. Decisions settle only what both sides changed; one-sided changes go over.
Files you cannot account for (older copies, foreign folders): ask, or take Studio's service with `rbx lof`, `rbx pl -s SERVICE --replace-local`, `rbx lon`. That pull removes scripts Studio lacks, and `rbx rev --sync ID` (IDs from `rbx rev --list`) restores them.

`rbx cfg set liveSync.initialSyncPriority reconcile|verify`: `reconcile` applies the comparison; `verify` lists paths in `rbx lst --details` as `push:` (files differ) or `pull:` (Studio differs) and holds pushes and pulls (`pushesPaused`) until `rbx lon --prefer studio|editor`; without differences it continues in reconcile. `liveSync.initialConflictPreference`: `none`, `studio`, `editor`.

## Manual sync

Without Live Sync, pass files or directories to `ps`; Renium batches them by service.
A store edit pushes what it changed with `--push`. Later, pass its changed paths and settings IDs (`-i Service/ID`, since IDs repeat per store; `--output-mode json` shows them) to keep the push scoped.
`rbx ps` without paths sends every file edit since the last sync; with a store file or `-s SERVICE`, every edit in that service. Studio's own changes and content the files never had stay in Studio, and `note` names their services once: `rbx pl -s SERVICE` brings them into the files. A deleted store file never empties its service: the scripts that have files still go to Studio, the rest of the service stays there, and `note` names the store.
`unsupportedProperties` names, once, each value that Studio does not keep as sent or that nothing can set there; the files keep it and everything else is synced.
What both sides changed merges, in a script Live Sync synced also by lines; where both changed the same thing differently, nothing is sent, and the answer is `ok:false` with the `conflicts` and their IDs for `rbx lon --resolve`. `rbx ps FILE` sends nothing if Studio changed that script since the last sync. Only `--replace-studio` makes Studio hold exactly what the files hold; it undoes Studio's changes and deletes content the files lack, with a FILE only that script's.
A script file or folder you move or rename on disk keeps its instance with attributes, tags and children, as `rbx mv` does; one you also rewrote for the most part under another name counts as a new script. Without its `init` file a script that holds instances becomes a Folder with them.

Pulls restore read-only `.renium` link mirrors from their saved packages (`readOnlyLinksRestored` lists them; a difference does not tell which copy is newer). Push the link path to apply the package in Studio, or edit the source and run `lk`. Restores are not user edits in Live Sync. `ps --override-packages` bypasses push protection; a later pull restores the package again. See [links](links.md) for stray files.

`ps --verify` compares script sources and pushes nothing (`sourceVerifyErrors` lists mismatches; all scripts without paths). Every script push verifies all pushed script sources automatically (`sourceVerified`, `verified: true`); `--verify-sources` is accepted for compatibility but no longer needed. Reads of `Instance.Source` are no substitute: an open ScriptDocument can differ.

Place- and experience-level settings controlled by Roblox Game Settings / Creator Dashboard (such as `Players.MaxPlayers`, `PreferredPlayers`, permissions, and API access) are not applied from `.rbxl` or `.renium` files on live servers; configure them on the Creator Dashboard or via `rbx oc` (for example `rbx oc place update`). Exports and comparisons keep whatever Studio last wrote.

## File-backed undo

Every command that changes scripts or instances in the files (`se`, `bs`, `ba`, `bb`, `br`, `mv`, `rn`, `cp`, `pi`, `pl`, Live Sync, `rev` itself) first keeps what it changes in `.renium/editor-history`, as one entry however much it does. `rbx rev --list` names the `time`, `command` and `files` of the newest 20 entries (`--limit 50` for more); edits you make outside Renium are not kept. The newest 200 entries stay, up to 256 MB.
`rbx rev --sync latest` takes back the newest entry that is not `undone`, whole: a removed script with its children and attributes, a batch with every operation, a rename or move with all it touched. A returned `historyId` or an ID from the list selects another entry, `--service NAME` the newest that changed that service. Edits made since stay and `laterEditsKept` names their files; where they changed the same thing, nothing is written and the error names it and what to run instead. `undo` in the answer does the command again. An entry of `ps` holds what Studio had.
`rbx rev --path SCRIPT` (its file, instance path or name) puts the whole text of one script back as it was before the last command that changed it, wherever the script is now, and says which command that was; a second one takes it back again. Edits made after that command go with the text: `note` says so and `undo` brings them back. `--sync ID` picks another entry and `--print` only prints the text. A removed script comes back as its file alone; take the entry back whole for its attributes and children. Entries without an `id` are small pushes; `--path` reads those.

To go back several entries at once, `rbx rev --preview ID` checks and records the chain from the newest through ID and `rbx rev --through ID` applies it; where the chain changed since, it shows the current entries and stops.
Live Sync transfers restored files; otherwise add `--apply-studio`. `--details` lists every restored path.

## Packages owned by others

Pushes into Roblox packages this account does not own are refused; `rbx se` over a folder leaves their scripts as they are and names the package in `foreignPackages`. Revert to the package's content, or unlink it in Studio (right-click the root, Unlink from Package).

## Protect local work

`rbx pl -s StarterGui --wait 30` (several services: `-s StarterGui,Workspace` or `-s StarterGui -s Workspace`) checks each script, store and adapter source against its latest pull, push or Live Sync; a place file that `pi` read or `bep -o` wrote counts as a sync once Studio opens it.
`rbx pi PLACE` over a project stops and lists the files that changed since the last import or sync; `rbx pi PLACE --replace-local` overwrites and deletes them, and `rbx rev` brings them back.
Local additions, edits, deletions, restored files and files that were never synced stay, listed in `keptFiles`, and `next` gives the `rbx ps` that sends them. What Studio changed in the same files comes in beside them. Where both changed one value or script, the files' stays, `conflicts` lists the file, `ok` is false and its service stays dirty; `rbx ps` lists what is to be decided. `removedPaths` lists synced files that went away because Studio no longer has them.
The result shows the first 20 paths in each list and totals in `changedPathCount`, `removedPathCount`, `keptFileCount` and `conflictCount`.

Inspect the differences before choosing a side. Use `rbx ps` to send local edits. To take Studio's copy of the entire selected service, use `rbx pl -s StarterGui --replace-local`. A deleted store file is written again by a plain `rbx pl`. `--wait 30` means `--wait-seconds 30` wherever the command has no other `--wait` option.

If `mv --push` loses its connection during the move or the following push, reconnect and run the returned MCP check. If only the source exists, run the returned reparent command, then check again. If only the destination exists, finish with the returned scoped `ps` command. Inspect both paths before proceeding in any other state.

`rbx ro --check` reports the selected place, `alreadyOpen`, `connected` and the available runtime identity without launching. `rbx status` reports the window and available log evidence. `rbx dm status` includes active and queued requests, project, time in phase and held Studio gates.
