# Sync

`rbx lon` starts Live Sync, which keeps files and Studio in step both ways: this is what a user means by "sync". Without it `rbx pl` brings Studio's changes into the files and `rbx ps` sends file edits to Studio. Neither overwrites work of the other side that was not synced yet.

## Live Sync

```powershell
rbx lon --wait 120     # start, and return once both sides agree
rbx lst                # problems, conflicts, what is pending
rbx lof                # stop
```

- A new project gets every service from Studio, a partly pulled one those it lacks. After `rbx pi FILE` run `rbx pl` once in the opened place first.
- Saved files go to Studio by themselves, so push nothing and do not poll. During Play they reach the Edit place too; the running test keeps its scripts until `rbx play -r`. Use `rbx lst --wait` (10 s, `--wait 120` at most) only when the next step needs them in Studio, or needs Studio's last changes in the files, as before a commit: what was added, changed or deleted there by then is written when it returns with `settled: true`.
- After a failure `rbx lst --details` names the cause; fix it, then `rbx rp` tries again. `rbx dp` discards the pending edits.
- `error` in the `liveSync` part of `rbx status` means that Live Sync holds something back, even with `running: true`; `notInStudio` names files whose edits Studio lacks because of it. A `lastError` goes with the next sync that works.
- In a Team Create place one collaborator's Renium runs Live Sync and the others get its edits through Team Create. If `lon` is refused, tell the user who runs it (`liveSyncHolder`). `lon --take-over` ends theirs, so ask first. Pushes, pulls and Play work without it.
- Other files in the source folders, such as notes and pictures, are yours alone: no sync sends or removes them. So is a symlink that leads out of the repository ([configuration](configuration.md)).
- Two names that differ only in upper and lower case are refused, because Windows and the Mac take them for one. So are two files for one script (`Shop.luau` and `Shop/init.luau`) and a script file that is not UTF-8 text. Live Sync holds back only such a file and sends the others.
- When Studio does not connect, `rbx status` has the reason in `diagnosis.verdict`. Pass it on: Disconnect pressed in the panel, Auto connect off or other ports are the user's settings.
- What Studio lost in a crash or by closing unsaved is sent again when Renium opens the place, or by the next `ps` or `lon`.

## Sync conflicts

What only one side changed goes over, and independent edits merge. A conflict is a value that both sides changed differently; nothing is overwritten until it is decided.

```powershell
rbx lst                                       # one line each: ID, file, instance, and the value of Studio, files and last sync
rbx lon --resolve 0a1b2c3d=studio --resolve 4e5f6a7b=editor
```

- Compare both values with the last sync, tell the user in plain words what each side did, recommend the result that keeps both intents, and apply it when they agree. `editor` means the files.
- Decide all conflicts in one run, because nothing applies while one is open. `--prefer studio|editor` decides them all; its `note` names what the other side lost, and `rbx rev --sync latest`, run next, brings that back.
- If both changed one script, first write the merged text into the file, then choose `editor`.
- `rbx lst --details` prints whole values and when each side changed. What says `decidable: false` you change yourself, in the files or in Studio.
- If something you added is gone on both sides, someone deleted it in Studio. Ask before you restore it.
- For files nobody can account for start with `rbx lon --initial-sync-priority verify`: it writes nothing and `lst --details` lists what differs as `push:` and `pull:`, until `rbx lon --prefer studio|editor`. To take Studio's side of one service run `rbx lof`, `rbx pl -s SERVICE --replace-local`, `rbx lon`.
- `rbx cfg set liveSync.initialSyncPriority verify` makes that the rule for the place.

## Push file edits

```powershell
rbx ps                                    # every file edit since the last sync
rbx ps src/ServerScriptService/Main.server.luau src/ReplicatedStorage
rbx ps -s Workspace                       # every edit in one service's store
rbx ps instances/Workspace.renium -i ID   # one instance with what it holds
```

- `ps` also takes the path a deleted file or folder had, and `renium.project.jsonc` for what its `tree` defines. `-u` adds and updates without deleting; `-i` never deletes either, but puts the file's values over what Studio changed there itself, which a `note` then names.
- A named file that is nowhere does not stop the others: they are sent, and `notFound` names it.
- Scripts are read back from Studio (`verified: true`). `rbx ps --verify` only compares the scripts and names those that differ in `sourceVerifyErrors`. Do not check with `Instance.Source`, because an open script can differ from it.
- More than 5 changes other than scripts are not sent but come back as `heldForReview` with the list in `review` (`Workspace.Door: Transparency 0 -> 0.5` for a value, `+` or `-` before an instance that comes or goes), and later pushes, saves and Play starts of the call are held. Explain the effect, ask, and repeat with `--yes`. While Live Sync runs only `--replace-studio` is held: the edits go to Studio by themselves. `liveSync.changesThreshold` sets the number. A review that waits in Studio takes `rbx rv apply` or `rbx rv skip`. `--no-review` sends all but protected properties, which `unsupportedProperties` then names.
- A script that Studio changed at other lines is merged there, and your file keeps its own text until you pull. `conflicts` in the answer lists with an ID what both sides changed, and nothing was sent: decide it as above. `rbx lst` shows only the conflicts of Live Sync. `--replace-studio` makes Studio hold exactly what the files hold, undoing its own changes; with a FILE it does so for that script only.
- `note` names services with changes only Studio has, such as values it changes itself when it opens a place, or with values the files no longer give. They stay in Studio; the note says how to see them, bring them into the files or undo them. Where the push itself had nothing to send, the answer then has `nothingSent` instead of `unchanged`. `unsupportedProperties` names values of the files that Studio does not hold after the push; the files keep them, and each `rbx ps` sends them again.
- A script file you move or rename keeps its instance with attributes, tags and children. If you also rewrite most of it, it counts as a new script. A script that holds instances becomes a Folder when its `init` file goes, or its `X.luau` beside the folder `X`. A folder you delete with its scripts takes its Folder out of Studio, unless that holds attributes, tags or other instances: `rbx br PATH` removes it then.
- If the error says that the bulk reader failed, repeat the same call with `--slow-import`.
- A push into a Roblox package of another owner is refused; `rbx se` over a folder leaves its scripts as they are and names it in `foreignPackages`. Put the package's content back or let the user unlink it in Studio.

Game settings such as `Players.MaxPlayers`, permissions and API access do not reach live servers from files. Change them with `rbx oc`, for example `rbx oc place update`.

## Pull Studio's changes

`rbx pl` takes all services, `rbx pl -s StarterGui,Workspace` some. Your unsynced files stay and are listed in `keptFiles`; `next` gives the `rbx ps` that sends them. Where both sides changed one thing, the files keep theirs, `conflicts` names the file and `rbx ps` lists what to decide. `removedPaths` are synced files that Studio no longer has.

`rbx pl -s SERVICE --replace-local` takes Studio's copy whole and removes scripts Studio lacks; `rbx rev` brings them back.

## File-backed undo

```powershell
rbx rev --sync latest           # take back what the last command changed, whole
rbx rev --list                  # the last 20 commands with ID, time and files
rbx rev --sync ID
rbx rev --path Shop             # one script as it was before the last command that changed it
```

- `rev` changes the files; the next `rbx ps` has Studio follow, or `--apply-studio` at once. What somebody changed in Studio since stays; where it is the same thing the undo takes back, the files are back and `conflicts` lists it to decide as above.
- Every Renium command that changes files is kept, Live Sync and `rev` itself too, 200 entries at most; the entry of a push holds what Studio had before it. Edits made by other tools are not kept.
- `--sync latest` once more goes one step further back. What Studio changed by itself stays there and out of your files. Later edits stay too (`laterEditsKept`). Where they changed the same thing, nothing is written and the error names what to run. `undo` in the answer does the command again.
- `--service NAME` takes back the newest command that changed the service. `--through ID` goes back over all entries from the newest to ID; `--preview ID` checks that first.
- `--path` puts back the whole text, so later edits in that script go too. `--print` only shows it. A deleted script comes back without attributes and children; undo its entry instead to get them.
- Without Live Sync add `--apply-studio` to change Studio as well.
