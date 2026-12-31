# Git, several agents, shared code and live collaboration

## Version control with Git

Run `rbx vci` once in a project. Git then holds the `.renium` stores as text, one line for each property, while the files of the project stay the small, fast ones: `git diff`, `git blame`, a pull request on GitHub and its comments all show the values that changed and who changed them. It also writes the ignore rules. Other clones and worktrees set themselves up with their first `rbx` command; before it, their stores lie there as text, which every command reads too.

```powershell
rbx vci
git add -A; git commit -m "Add the shop"
git diff; git log -p instances/Lighting.renium       # the lines of the stores, by commit and author
rbx cmp HEAD                                        # what is not committed yet, in words
rbx cmp main...feature                              # review a branch in words
rbx cmp HEAD Workspace.Map.Door --log               # who changed it; then git revert COMMIT takes that change back
rbx vcm --staged instances/Lighting.renium --prefer theirs
```

- `rbx vci --github` writes a workflow (`.github/workflows/renium-game-changes.yml`) that sums up on each pull request what it changes in the game, in words, as `rbx cmp main...feature` does, in one comment that follows the branch. It looks at every project and every place of the repository and names those that change. It also does so for models and for stores too large to be text. For a pull request from a fork it stands in the summary of the run. GitHub runs no workflow while a pull request has a conflict, so the comment then tells of the push before. Commit the file. Run the command again after an update of Renium.
- After `rbx vci`, `git add -A` takes what belongs into Git: `src`, `instances`, the project files, the guides, kept checks and `renium-link.json` with `.renium/link.lock.json`. Ignored are the local state in `.renium`, place files in the project root, `sourcemap.json` and `RENIUM/map.md`. If a repository already tracks the map, run `git rm --cached RENIUM/map.md` once.
- Work done in Studio is in Git only once it is in the files: `rbx lst --wait` with Live Sync, else `rbx pl` first.
- A checkout, merge, rebase or stash changes files only. Live Sync sends the changes by itself; without it run `rbx ps`. Nothing of this publishes the place.
- Stores merge per instance and per property, so two branches that add instances or change different properties do not conflict. The merge button of GitHub merges them by lines, as it does scripts, so it reports a conflict where two branches added something at the same place, such as the end of one folder. `git merge main` in the branch on your machine settles that, then push. What such a merge leaves in doubt, such as an instance two branches moved to different places, the next `git pull` prints with the instance it is about.
- A project whose `.gitattributes` still says `*.renium binary` keeps its stores in Git as binary files. `rbx vci` again stages them as text, without your uncommitted changes in them; commit that by itself, so that later diffs show only what changed. Everyone on the project needs Renium 0.7.9 by then: 0.7.8 cannot read those texts. Until then no clone needs `rbx vci`, for the first `rbx` command in it sets up `git diff` and `git merge` and leaves the stores binary. A branch from before that commit takes `git merge main` and `git rebase main` as always. `rbx init` leaves such a project as it is.
- Stores that Git LFS keeps stay there (`storesKeptBy` in the reply of `rbx vci`). Take their line out of `.gitattributes` first to have them as text.
- A store with more than 50,000 instances or a file larger than 8 MB stays binary in Git, for its text would slow down every `git add` and checkout (`storesKeptBinary` in the reply of `rbx vci`). `git diff`, `git blame`, `rbx cmp`, VS Code and the comment of `rbx vci --github` show its changes all the same; the page of the pull request lists the file without its lines.
- A store conflict is printed as `Lighting: [1f0c9a3e] property Brightness: ours=7 theirs=5 (base=3)`. `rbx vcm --staged FILE --prefer ours|theirs` takes that side for the conflicts, `--resolve ID=ours|theirs` (repeatable) for single ones, and all other changes of both stay. Then `git add FILE`. Live Sync waits until the merge, rebase, cherry-pick or revert has ended. `git checkout --ours FILE` would lose everything the other side changed in that store.
- CI needs only `rbx`: `rbx build -o game.rbxl`, `rbx ck src --types` and `rbx test --offline` end with a failing exit code when something is wrong.

## Several agents on one project

Nothing reserves a script or an instance for one agent. Choose by what the agents do:

- Files only: any number, each in its own Git worktree and branch (`git worktree add ../game-shop -b shop`).
- Studio too: one Studio per agent. In the worktree run `rbx bep -o place.rbxl`, then `rbx so place.rbxl`, before the first command that writes to Studio. Until then `ps`, `l` and `lon` act on the window the other agent uses and overwrite its work. `rbx cs` lists each window with its file. `--base ORIGINAL.rbxl` on `bep` keeps what the files do not hold.
- One folder, where there is no Git or no memory for a Studio each: take turns with a copy each, as below. Renium opens as many Studios as the memory has room for.

With worktrees, when done, commit in each worktree and merge with Git. The result reaches the main Studio through Live Sync or `rbx ps`.

A window does one thing at a time. Requests wait up to 20 seconds, then name the operation that holds it; `-w 60` waits longer. In Play the commands to one player, or to the server, follow each other too. Only beside a chunk that has run for more than a second does another command from a shell go ahead, one at a time, so a script can start `rbx lc -f watch.luau &` and then act. For something that watches longer, `--detach NAME` keeps the player free for all commands.

### Taking turns, each with a copy of the project

```powershell
rbx turn doors --copy                                       # makes your copy, or brings what the project got into it; prints its folder
rbx turn doors 5 "test the locks" --copy -- bash locks.sh   # waits for a Studio, runs the script in the copy, gives Studio back
rbx turn doors --keep                                       # brings your changes into the project and its Studio
```

- Edit in the folder that `--copy` prints, never in the project. Nobody sees your work there before `--keep`, and yours does not change under a test. The copy has what the project maps, and other text files up to 1 MB such as tools and notes. It has no pictures, sounds or other binary files that the project does not map: read those in the project.
- A turn with `--copy` takes in what others kept meanwhile, when you ask and again when it begins, so a turn you prepared an hour ago still fits. If both changed the same lines it says so, with markers in the copy, and your place in line stays.
- It runs in the project's Studio where that is free and you changed scripts alone: each Play then runs the scripts of the copy, and Edit stays as it is. Else a Studio of its own opens beside the others, from the copy, once the memory has room for it, and closes with the turn. There `ps`, `lon` and changes in Edit are yours too. The answer names which one you got (`studio`); `--own` waits for one of your own, for a turn that changes Edit. Where memory is short that can take long: test scripts without it, and keep the changes of Edit together in one such turn.
- `--keep` merges line by line, and store by store per property, and writes nothing where both changed the same lines. Of a value both changed, or a binary file, the project's stands: `projectWon` names it, `yoursBefore` the folder with your version. While somebody has a turn without `--copy`, the project's files may hold what is only being tried, so `--keep` waits with `-w 600`. `onlyInCopy` names pictures and other binary files you made there, which stay in the copy: move what the project needs.
- What a turn changed in the Edit of a Studio of its own goes with it: `rbx pl` before the end brings it into the copy.
- `rbx perf` counts frames while other Studios run beside yours. For the seconds of the recording, commands of the other turns wait, and `others` in the answer tells what still ran.

### Taking turns in the project itself

```powershell
rbx turn doors 5 "test the locks" -- bash locks.sh   # waits, runs it with Studio to itself, gives Studio back
rbx turn doors 10 "fit the new doors"                # gets in line and returns when it is your turn
rbx play -s --turn doors                             # a command of the turn; RENIUM_TURN=doors does it for a script
rbx turn doors -x                                    # gives Studio back and ends the Play you started in the turn
rbx turn                                             # who has Studio, for how long, who is next
```

Without `--copy` a turn works in the files and the Studio of the project, one after another. All edits of its files go through one Live Sync, never started from a second folder, and of two edits of one value the later stays. For both kinds:

- Take a name of your own: Renium cannot tell the agents of one chat apart. In an MCP call `turn doors` stands first, and the lines below it are the turn's.
- Agents get Studio in the order in which they asked. Ask for the minutes the work needs, prepare the files before, rehearse a script with `rbx ck -- bash locks.sh`, and give Studio back as soon as you are done. Beside an answer you hear when others wait and when your time is over.
- In another agent's turn, a command that needs Studio waits 20 s (`-w 600`: longer) or says at once whose turn it is and for how long. Editing, searching, checking and building files goes on. Run `rbx turn doors 10 WHY` in the background: it ends when it is your turn.
- Many agent apps end a command that waits long. Your place in line stays for 2 hours: the same command again waits there, and meanwhile you hold nobody up. With other minutes or another reason it changes them, also while the first one still waits.
- Nobody is cut off. A turn begins when the running command and the Play of the one before have ended. It goes on past its time while something runs in it, and as long as nobody else wants Studio; after that, 60 s without a command end it. A turn nobody uses for 2 minutes goes to the next one, and its place in line stays.
- For a single `play -s`, `test` or edit of an instance, `-w 300` takes a place in the same line.

## Links: one source, several copies

```powershell
rbx lka --id logger --source links/Logger.luau --path ReplicatedStorage.Shared.Logger
rbx lk                 # bring every copy up to date after an edit of the source
rbx lks                # which copies differ
rbx lkb --path ReplicatedStorage.Shared.Logger --remove
```

- Edit the source, never a copy: copies are read-only unless the link was added with `--writable`. `lk` writes the source over a changed copy and warns; `rbx rev --sync latest` brings that text back.
- A source is a project path, or `--source-type git --source REPOSITORY --ref REF --subpath PATH`. `lk --offline` uses the cache, `lk --check` only compares.
- `rbx lkp --link-folder links --id ID --path ReplicatedStorage.Shared` packs an existing subtree into a source for `lka --id ID`. Without `--link-folder` it goes to the library of this computer, `Documents/Renium/Packages`, for other projects of yours: `rbx lka --id ID --source '~global/ID.renium' --path PATH` there. Teammates do not have that file, so for them pack into the project.
- `rbx lkd --id ID` deletes an unused package; `--action delete-uses` also removes its copies, `--action unlink-uses` keeps them as normal instances.
- A pull puts read-only copies back (`readOnlyLinksRestored`). That does not tell which side is newer: run `lk` to take the source, or push the copy's path to apply the package in Studio. `--override-packages` pushes a changed copy until the next pull.
- A link whose source cannot be reached stops no other work: its copy stays as it is and read-only, and each command says so in one line. Put the source back, or `rbx lkb --link ID` makes the copy yours.
- Deleting a copy turns its link off; the warning holds the `lka` call that puts it back. A copy you rename or move, with a command or as a file, stays linked under its new path with the next `lk`.
- Links that two branches added come together in a merge on your machine, and the merge button of GitHub may call them a conflict. Where both changed the same link, `rbx vcm --staged renium-link.json --prefer ours|theirs` decides it.

### Shared code across places

`rbx --place lobby lkp --share --path ReplicatedStorage.Public` makes the subtree of `lobby` the source, and every place that has the same path follows it read-only (`--all-places`: also those without it). Edit it only in `lobby`, then `rbx lk --experience`; Live Sync does this by itself. `rbx lks --experience` shows `stale` packs and each place as `ok`, `drift` or `missing`. After the folder got another name or parent in `lobby`, `rbx --place lobby lkp --share --id ID --path PATH` names where it is now; the copies stay where they are.

Other files found under a shared copy move to `.renium/link-replaced/ID/`. A Roblox PackageLink at the root is left out (`strippedPackageLinks`).

## Live collaboration

```powershell
rbx collab start --relay                                                    # prints the invite
rbx collab join wss://host.trycloudflare.com/?token=abc -r C:/proj
rbx collab status
rbx collab stop
```

- Every participant's folder mirrors the project. Changes to different lines, and to different instances or properties of one store, are merged. Lines two people changed keep both versions between `<<<<<<<` and `>>>>>>>`: keep one and save.
- `collab status` says how things are: `ready` once the files are there, `conflicts` the files with such markers, `overruled` the values that gave way to another participant's, `error` what is wrong and what helps. `rbx rev` has your version of what gave way, and files others deleted.
- `join` fills an empty folder and overwrites an existing one. A folder that was in the session before keeps its work: what changed in it since is merged, only deletions are not taken over.
- A session outlives restarts, sleep and lost connections. It goes on once Renium's background process runs again on that computer (`rbx collab status` starts it), and what was changed meanwhile is merged.
- Without `--relay` the room is on the host's computer, and after a restart there it has a new invite: `rbx collab invite` prints it, and the others run `rbx collab join NEW_INVITE` in their folder. `collab stop` on the host ends it for all.
- A relay keeps the room and the invite. `rbx collab relay deploy` once puts one into the user's free Cloudflare account (needs Node.js and maybe a browser sign-in); `relay set URL` uses an existing one. Run `deploy` again after an update when `collab status` asks for it. A project above 32 MB needs a session without a relay.
- Only the host runs Live Sync; the others see results through Team Create or the host.
- Nothing is deleted for the others when somebody's whole folder goes, but leave with `collab stop` first.
- One session per folder: stop the first before you start another.
