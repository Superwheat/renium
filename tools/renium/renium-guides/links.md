# Links, version control, and collaboration

See [projects](projects.md) for the main workflow.

## Reusable local/Git links

```powershell
rbx lka --id logger --source links/Logger.luau --path ReplicatedStorage.Shared.Logger
rbx lk
rbx lks
rbx lkb --path ReplicatedStorage.Shared.Logger --remove
```

`lka` adds a target, `lk` applies it, `lks` reports status, `lkb` detaches it (`--remove` also drops its record). Paths are dotted, with `Name[2]` for the second of a name, or a JSON array where a name holds a dot. Sources are project-relative; links are read-only unless `--writable`. Live Sync sends changed paths; otherwise push only when Studio needs them.
Never edit a read-only copy: `se` refuses it with the file to edit instead. `lk` puts the link's text back over a copy changed any other way and says so in `warnings`; `rbx rev --sync latest` brings the replaced text back. A copy that was deleted turns its link off, and the warning has the `lka` command that puts it back.
`lk --check` compares without applying. Package checks, status and read-only push guards compare script files as well as stored data and allow a linked model's placement to differ. Edit the source and reapply a drifting read-only copy; `--override-packages` on a push deliberately bypasses that protection.
Pulls keep read-only `.renium` mirrors at the saved package version, including ordinary local packages and missing targets. Only pulled services are restored; writable and broken links are left alone. Results list `readOnlyLinksRestored`. A difference does not tell which side is newer: shared source files may have changed since the package was saved.
Run `lk` to repack from the source, or push the mirror path to apply the saved package in Studio. An override push keeps its own readback; a later pull restores the package again.
Git sources use `--source-type git --source REPOSITORY --ref REF --subpath PATH`; `lk` refreshes the cached ref, `--offline` requires a cache.
`lkp --link-folder packages --id ID` packages a subtree (same `--path`) and registers its source; reuse the ID with `lka`. `lkd --id ID --action` deletes a package: `delete-unused` refuses active uses, `delete-uses` removes them, `unlink-uses` keeps editable copies.

### Shared links across places

```powershell
rbx --place lobby lkp --share --path ReplicatedStorage.Public
rbx lk --experience
rbx lks --experience
```

`lkp --share` in the source place packs `links/ID.renium` at the experience root, records it in `renium.experience.json` (`sharedLinks`) and links each place with the same path read-only (`--all-places`: every place). Edit only the source, then `rbx lk` in any place (`--experience` from anywhere) re-packs and updates every copy; Live Sync does this itself and pushes each copy. Copies hold read-only script files; other files under their root move to `.renium/link-replaced/ID/`.
Pull restoration also moves stray shared-copy files there, into separate folders so earlier replacements survive. Ordinary packages refuse unowned files; move those files outside the target and retry. Restore failures publish nothing and leave Studio changes pending. Successful restores refresh the sourcemap and Live Sync's file watcher while retaining Studio's exported version for later reconciliation.
A PackageLink right under the root is left out (`strippedPackageLinks`) and dropped from the copies; `rbx upl` unlinks it in the source. Nested packages travel as they are: pushes into packages the account does not own are refused before Studio is touched, so copies get those only unchanged. `rbx build` of one place names the copies that are not as their source. `lks --experience` shows `stale` packs and places as `ok`, `drift` or `missing`.

## Version control

Run `rbx vci` to install Git ignore/diff/merge rules; reruns are safe. `vct` renders stores as text; Git calls `vcm` for store merge conflicts.
Avoid `--untracked-files=all` on generated packages. Git tracks files; a commit or push does not publish Roblox content.

```powershell
rbx vci
git add -A
git commit -m "Add the shop"
git diff main -- instances/Workspace.renium
rbx vcm --staged instances/Lighting.renium --prefer theirs
```

A Renium project is ordinary files, so Git holds the whole place: scripts under `src`, every other instance and property in `instances/*.renium`, and `renium.project.jsonc`. Run `rbx vci` once in every clone (`rbx init --with git` only creates the repository).
It writes `.gitattributes` and the ignore rules, and it sets the diff and merge commands for `.renium` files in that clone's Git config with the path of the Renium installed there, which is why a fresh clone needs it again. Worktrees of one clone share it.

- Committed: `src`, `instances`, `renium.project.jsonc`, `RENIUM/checks`, `RENIUM/start.luau`, the guides (`RENIUM.md`, `RENIUM/`, `AGENTS.md`, `CLAUDE.md`), `.renium/.gitignore` and link locks. Ignored: the rest of `.renium` (local sync state), place files at the project root, `sourcemap.json` and `RENIUM/map.md`, which Renium rewrites from the stores. A repository that already tracks the map: `git rm --cached RENIUM/map.md` once.
- Git sees files only. Work done in Studio is in a commit once it is in the files: with Live Sync on that happens by itself (`rbx lst --wait` when unsure), otherwise `rbx pl` first. `rbx ck` checks the scripts Git reports as changed before a commit.
- CI needs only the `rbx` program: `rbx build -o game.rbxl`, `rbx ck src --types`, `rbx test --offline`. Each ends with a failing exit code when something is wrong.
- A checkout, merge, pull or rebase changes files only. With Live Sync on, the changed files go to Studio like any other file edit, also those of a stash or another branch: Renium waits while Git works, and of a service whose store file is away only the scripts that are there go to Studio until the file is back. With it off, send them with `rbx ps` (every change) or `rbx ps FILE...`. Publishing stays a separate step.
- To review a branch or a merge read `rbx cmp main...feature` or `rbx cmp HEAD~1 HEAD`: scripts line by line, instances and values in words. `git diff` and `git log -p` show a store as text (`rbx vct FILE` prints the same).
- Who changed it: `rbx cmp HEAD Workspace.Map.Door --log` lists the commits that touched this instance or script, newest first, each with its author, date and what became of it.
- One change of long ago back: find its commit so and `git revert COMMIT`. Everything later stays; only a value that was changed again since is a conflict.
- `git merge` and `git rebase` merge stores per instance and per property, by the identity of each instance. Two branches that add different instances, or change different properties of the same instance, merge with no conflict. Scripts merge as text.
- A store conflict stops the merge and names each one, for example `Lighting: property Brightness: ours=7 theirs=5 (base=3)`; alike ones share a line.
  Decide from those values: `rbx vcm --staged FILE --prefer ours|theirs` takes that side for the conflicts and keeps every other change of both sides, then correct a single value with `rbx bs` where the other side was right, and `git add FILE`. `git checkout --ours FILE` or `--theirs FILE` takes one side's whole store and loses the other side's changes in it.
- `rbx rev` is Renium's own record of what its commands changed in this folder. It is not Git history and is not committed.

## Several agents on one project

Every session on a machine goes through one Renium daemon, and each Studio window takes one request at a time. Writes to a window (pushes, pulls, Live Sync, Play start and stop) run one after another. A request made to look at the Edit window (`l --edit`, `co`, `sc`, `ui`) waits up to 20 seconds for its turn, then is refused with the name of the operation that holds the window. Requests to a Play server or client queue behind the one running there and are not refused.

Nothing reserves a script, an instance or a Play session for one agent. Choose the setup from what the agents do:

- **Files only** (scripts, stores, offline queries, `rbx bep`): any number of agents, each in its own Git worktree and branch (`git worktree add ../game-shop -b shop`). No Studio is involved, and Git merges the results as above.
- **One Studio, one folder**: agents may share reads and file edits, and Live Sync sends each edit. They also share the one Play session of that window: `test` and `play -r` restart it for everyone, so restart or stop only a session you started (`rbx cs` shows whether one runs). Two direct edits of the same instance apply in the order they arrive, and the later one stays.
- **A Studio per agent**: in the agent's worktree build a place from its files and open it: `rbx bep -o place.rbxl`, then `rbx so place.rbxl`. `so` binds that folder to that window, so the agent's pushes, Luau and Play go there and nowhere else. `--base ORIGINAL.rbxl` on `bep` keeps what the files do not hold (collision hulls, unions, terrain materials). Root place files are ignored by Git.

A folder that has not opened a place of its own talks to the Studio that is connected. From a second worktree, `rbx l`, `rbx ps` and `rbx lon` then act on the other agent's window and overwrite its work with this folder's files. Before the first write in a new worktree, open its own place, and check with `rbx cs`, which lists each window with its file.

Live Sync belongs to one folder per window. Never start it from a second folder against the same window.

When the work is done, each agent commits in its worktree, the branches are merged with Git, and the merged files reach the main Studio through Live Sync or `rbx ps`. In a Team Create place every collaborator's Renium works in the same place at once, and only Live Sync is limited to one of them (see the root guide).

## Live collaboration

```powershell
rbx collab start --relay
rbx collab relay deploy
rbx collab join wss://host.trycloudflare.com/?token=abc -r C:/proj
rbx collab status
rbx collab invite
rbx collab stop
```

`start` shares the project's files as one live document and prints an invite; every participant's folder mirrors it. Edits of different lines merge; lines both sides changed keep both versions between `<<<<<<<`/`>>>>>>>` markers.
Without `--relay` the room runs on the host through a Cloudflare quick tunnel and dies with it; with `--relay` a relay keeps the room and its history, and its copy wins over a local folder on join.
`relay deploy` publishes the relay to the user's free Cloudflare account once (needs Node.js; may open a browser sign-in) and makes it the default; `relay set URL` picks an existing one.
`join` fills an empty folder from the room and overwrites an existing one. Only the host runs Live Sync; others edit files and see results through Team Create or the host.
`status` lists participants, their open file and selection. Never start a second session for one folder; stop the first.
