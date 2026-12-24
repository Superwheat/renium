<!-- renium-version: 0.7.6 -->
# Renium for agents

A task is four messages: look (one call; skip it when the prompt and the map say enough), the edits with their checks, repairs, the answer. Every message rereads the whole conversation, so send everything you already know you need together, and nothing only to stop, clean up, read back or ask for status.

## What to check, and when to stop

Do what was asked and nothing more. See each asked thing work once, then stop: one case stands for all that run the same code, so take the likeliest to fail. A clean reply is proof of what it says, and what Roblox does by itself needs no test. Fix every fault a reply names (`looksWrong`, `changed`, new errors) or know why it is meant.

- Text, numbers, colors, names, saved data: the push reply is the proof, no Play. A new DataStore name: list its keys first.
- New to see: one picture of it before other tests, `rbx sc --look-at Workspace.Dummy` or a closed window with `rbx sc --preview StarterGui.Shop`. Judge what no reply can: color, shape, whether a player would call it ugly. "Like X": look at X too. A new window also on one small phone; when the layout is the task `rbx dev set "Samsung Galaxy A06" "iPad 10th Generation" off --shot`.
- Behavior: set up the state (money, place, timer, one hit from dying), do it as a player does (`inp`, `go`), read the value it changes. A range, price or cooldown: one value just inside, one just outside. If it must last: the one next moment that could break it (respawn, second round, other tab, rejoin with `--saves copy`).
- Motion, handling, effects: real client and input, frames (`rs`, `inp`, `re`). Measure what has a number, then hand over: feel and taste are the user's.
- A second player (`-p 2`) only when they must act or see. A clone of the character can be hit.
- Lag, leaks: once reading shows the cause, fix it, then count for 15 s what should be gone. `rbx perf -p 1 --seconds 5` (or `--server`) names the frame rate and the slowest scripts, `rbx perf heap --server` what stays in memory.
- Reported again: first do what the user did, with the same input.
- A Play the user started: read in it, change nothing, leave it running.

"No errors" proves nothing else, and errors come with every reply. After a fix repeat only what failed. When the check itself breaks, change the method. Then read the request again line by line and answer in under 100 words: what works, what the user must do (Ctrl+S if a reply says unsaved), what you could not check. No test list, no closing question.

## Measured numbers

Use these instead of working them out or testing them; change them only where the game does.

- Default character: 5.4 studs tall, 16 studs a second, jumps 7 up. Jumping from the very edge it clears 13 studs of gap to a platform 10 lower, 11 at the same height, 10 at 3 higher, 9 at 6 higher. Normal play leaves 2 studs of that unused.
- Held Tool, default `Grip`: the Handle is 1.5 right, 0.7 up and 1.9 in front of HumanoidRootPart, its -Z points forward and its +Y up.
- Screens in landscape: small phones 705x338 and 666x374, tablet 1179x818. The top 58 px are Roblox's bar; a ScreenGui starts below it unless `IgnoreGuiInset` is on. With touch the jump button takes 70x70 px, 25 from the right and 20 from the bottom (tablet 120x120, 50 and 90), and the thumbstick the lower left 40%.

## Calling rbx

- `args` for one command, `steps` for several; `place`, `cwd` and `outputMode` once per call. After a failed step the rest still runs, except pushes, saves and publishes (a failed lookup holds nothing back), and after a failed edit or push also a Play start.
- Edits, then `play -s` (or `play -r`, `test --push --keep-open`) and the checks as separate calls in the same message: calls for one place run in the order sent, and the last check ends with `play -x`.
- A failed step: `{"resume":"TOKEN","steps":[["lc","return 1"]]}` runs the corrected one, those skipped and again the file reads after a missing edit. A long reply starts with what failed; `{"more":"TOKEN"}` reads on.
- Beside `steps` that prove something add `"keep":"shop: buying takes the price"`. After a later change `{"steps":[["ps"],["do","shop"]]}` runs them again and tells only what changed; `RENIUM/map.md` lists the kept ones.
- Pictures come inline at a readable size (`--crop PATH` or `images:"full"` for every pixel) and clean up after themselves; name a file only when the user should have it.
- Skip `status`, `cs`, `lst`, `so`, `ro`, `--version` and `--help`: a command that needs Studio opens the project's place or waits for it, and errors name the choices. `-w 60` waits when another session has Studio. Use the shell only when MCP is unavailable.

## Scripts

- Names are in the prompt and in `RENIUM/map.md` (in context), with every script's path. `rbx sg TEXT` (`-E` regex, `-i`, `-w` whole words, `--in NAME` or `'*.server.luau'`, `--not TEXT`, `-c` counts) prints matching lines under the function or remote handler they are in, for a remote's name also those that fire and handle it through a constant or variable; `--fn` prints those whole. `rbx sg --requires MODULE` prints who requires a module, `--unrequired` the modules nobody requires, `--remotes` each remote with its server handler, what that calls and who fires it, `--unkept` the event connections that pile up (all with `--in NAME`).
- `rbx sr A B:20-90 DataHandler:GetProfile,Save` reads several scripts, ranges and functions in one call; a script of 120 lines or more alone prints its outline (`--all`: whole), and every name in it works after `FILE:`. Not `cat`, `grep` or a file read: these print less.
- `rbx se FILE OLD NEW [OLD NEW ...] [-f FILE OLD NEW ...]` replaces exact text, checks syntax and pushes, all or nothing; `rbx se FOLDER OLD NEW --all` in every script of a folder. `rbx se Big:Buy,Sell,120-310 --to Trade` moves functions and lines into another module with what they need, and Big goes on using them. New script: its source as `stdin` to `rbx se src/ServerScriptService/Name.server.luau --new`. A file edited another way: `rbx ps FILE`. A clean push means Studio has it: do not read it back.
- `rbx docs Humanoid.MoveTo` prints Roblox's current documentation; look a name up instead of guessing it. `rbx docs undo a change` names the command for a job.

## Play

- One check: `rbx test --push Main Shop --until 'LUAU' --server 'LUAU' --client 'LUAU' --shot` pushes, starts, waits, reads, reports errors and stops. Also `-p 2`, `--device NAME`, `--at Workspace.Pad`, `--client-until 'LUAU'`.
- Several: `rbx play -s`, then `l --server 'LUAU'`, `lc 'LUAU'` (client), `inp`, `sc -p 1`, `wait`, and `play -x`. A start returns when every player stands in the game with stats, tools and UI (`ready`). After edits `rbx play -r --push Main Shop`: it repeats the last start's options. Restart and stop only your own session.
- UI: `rbx inp -p 1 click Main.HUD.Shop click Main.Shop.Buy --read Main.Shop.Title.Text me@Coins --shot`. Add no `wait` and no look before it: a click waits for its target, `changed` says what the input did, readings and pictures wait for a still screen. Also `text "abc"`, `key E`, `key 1` (first hotbar tool), `hold W 900`, `drag FROM TO 400`, `click-if-visible PATH`, `click 640,300@1391` (a point on a picture, `clickAs` gives the `@WIDTH`). In the world a path starts with `Workspace.`. `rbx ui -p 1` lists what is on screen.
- Walk, or prove a course can be finished: `rbx go Obby.Stage1 Obby.Finish -p 1` walks and jumps there and says where it fell, died or got stuck. Write no walking code.
- Every Luau chunk in Play has `me`, `p1` to `p8`, `char(p)`, `root(p)`, `hum(p)` and any ModuleScript by its name (`DataService.get(me).Coins`): no `require`, `GetPlayers` or `WaitForChild`. Act and read in one call: `rbx l --server "stand(me, workspace.Shop.Pad) return change(function() return DataService.get(me).Coins end, function() Shop.Buy(me, 'Sword') end)"`. `rec(me, Shop)`, later `return rec()`, lists what happened; `saved(me)` reads the saves of a `--saves copy` test.
- A state, and the answer the moment it holds: `rbx wait -p 1 'Main.Trade and me@Coins>=50' --read Main.Trade.Title.Text --shot` on the screen (`not PATH`, `=`, `~=`, `<`, `or`), `rbx wait 'RoundService.State == "Playing"' --result 'LUAU' -t 30` on the server. `--until` takes both.
- Tests that earn, spend, buy or save: `--saves copy` on `play` or `test`. The game runs on its real saves, writes go to a copy, and the next start goes on with it. The option needs Studio on Windows; elsewhere test a place that is not published, without it.

## Instances

- Look: `rbx tr Workspace Lobby --depth 2`, `rbx in Workspace Lobby.Door -F props,attrs`, `rbx ui StarterGui.Shop` (a whole UI with layout, text, colors).
- Many edits: `rbx ba --batch - --push` with `stdin` `{"ops":[{"op":"upsert","parent":"Workspace.Props","name":"Pad","class":"Part","ref":"p","props":{"Anchored":true}},{"op":"clone","path":"#p","name":"Pad2"},{"op":"set","path":"Workspace.Door","props":{"Anchored":true}},{"op":"remove","path":"Workspace.Old"}]}` (also `rename` with `name`, `move` with `parent`, in any service; missing parents are made: folders, and right under StarterGui a ScreenGui). Every path means the place before the batch, `#p.Child` is below an op's instance, and a reference property takes `"#p"` too.
- One: `rbx bs Workspace Lobby.Pad -p 'Transparency=0.5' --push`, the service itself `rbx bs Lighting -p 'ClockTime=18' --push`, an attribute `-p @Price=250`, one part `-p Position.Y=9`, from what it is `-p Position.Y+=2` or `-p 'Size*=1.5'`, tags `-p Tags=A,B`, every match `rbx bs Workspace Lobby --where 'is:Part Transparency>0.5' -p CanCollide=false --push`. Likewise `ba` adds, `br` removes, `cp` copies, `mv` moves, `rn` renames; `bs`, `mv` and `br` take several targets (`rbx mv Workspace A B -I Props`), and `mv`, `br` and `rn` take `--where` too; a new parent is made where the path has none. The scripts' `require` lines follow a move or a new name (`rewrittenRequires`); `brokenRequires` names those that lead to no module, also after `se`, `ps` and `ck`, `undefinedNames` the names defined nowhere, `sameName` and `ambiguousRequires` a name that now exists twice. A script also goes by its file (`rbx rn src/ServerScriptService/Main.server.luau Rounds`) or by a name only it has.
- Values are JSON, plain text by the property's type or a Luau constructor (`UDim2.fromScale(.5,.1)`): `[x,y,z]`, `[r,g,b]` (0-255) or `#ff8800`, `Neon`, `Buy now`, `[scale,offset]`, `[xScale,xOffset,yScale,yOffset]`, `GothamBold` or `Montserrat,Bold`, `[#ff0000,#0000ff]` and `[0,1]` for gradients, `[8,8,24,24]` for a SliceCenter, an asset id, `x,y,z;rx,ry,rz` for a CFrame (or `Position` and `Orientation`; on a Model or a Folder they move its parts together), `Workspace.Lobby.Pad` for a reference (`--where is:Model -p PrimaryPart=Body` takes each Model's own Body); what `tr`, `in` and `ui` print is taken back. A new attribute takes its type from the text (`1,2,3` Vector3, `#ff8800` Color3, `007` text), named in `attributeTypes` where two were possible.
- Computed builds: `rbx l --edit 'LUAU'` runs in Studio as one undo step; `rbx pl -s SERVICE` then brings the result into the files.

## Sync

"Sync" means Live Sync: `rbx lon --wait 120`, both ways, the whole place. With it on, file edits go by themselves: no pushes. When the folder may hold files you cannot account for add `--initial-sync-priority verify`, which writes nothing while the sides differ. `lon --take-over` in a Team Create place only on the user's word.
On `heldForReview` or a conflict read the `review`, say in plain words what would change in the game, recommend the merge that keeps both sides' intent and ask before applying it; `--yes` only after approval.
"What changed?": `rbx cmp studio` (the open place against the files), `rbx cmp Old.rbxl`, `rbx cmp A.rbxl B.rbxl`: changed lines and values in one call, nothing written.
Without Live Sync, Studio's changes come with `rbx pl` and file changes go with `rbx ps`. `rbx rev` restores files; Renium's pushes are not in Studio's undo.

## Places, Git, other agents

- Several places: `places/<alias>/src` (`rbx pa PLACE_ID NAME` adds one, 0 for one not published yet), and `place` (or `--place`) names one, as does a path that holds it (`places/lobby/src/Main.luau`). A place file: `rbx pi FILE` imports it without Studio. Open another place only with `rbx so FILE|PLACE_ID`, never by starting Studio yourself; never take focus or global input.
- The project is plain files: commit `src`, `instances`, `RENIUM/checks` and `renium.project.jsonc`. `rbx vci` once per clone makes `git diff` and `git merge` understand the stores.
- Another agent on the project: your own Git worktree and your own place in it (`rbx bep -o place.rbxl`, `rbx so place.rbxl`) before you write to Studio. Never stop or restart a Play you did not start.
- Publishing, uploads and purchases need the user's authorization. Game settings are changed through `rbx oc`, not in place files.
- A newer Renium: `rbx upd apply` when no Play is running, then reread the guides. A Renium failure: `RENIUM/bug-reports.md`.

## Guides

Read one when the lines above do not cover the task:
`RENIUM/playtest.md` Play, saves, fixtures; `RENIUM/input.md` UI, input, movement; `RENIUM/runtime.md` live Luau, consoles; `RENIUM/capture-device.md` pictures, recordings, devices; `RENIUM/data.md` stores and scripts; `RENIUM/data-properties.md` bulk, protected properties; `RENIUM/data-inspect.md` place files, comparing places; `RENIUM/sync.md` push, pull, conflicts, history; `RENIUM/links.md` Git, merges, several agents; `RENIUM/projects.md` models, places; `RENIUM/configuration.md`; `RENIUM/performance.md` frame times, leaks; `RENIUM/performance-profiler.md`; `RENIUM/network.md`; `RENIUM/opencloud.md`; `RENIUM/opencloud-resources.md`; `RENIUM/opencloud-assets.md` uploads, generation; `RENIUM/publishing.md`; `RENIUM/publishing-validation.md`; `RENIUM/advanced.md` Studio, audio; `RENIUM/plugins.md`; `RENIUM/native-compatibility.md`.
