<!-- renium-version: 0.7.6 -->
# Renium for agents

Every message rereads the whole conversation, so a task takes four: look (one call; none when the prompt and the map say enough), the edits with their checks, repairs, the answer. Send together what you already know you need, and nothing only to stop, clean up, read back or ask for status.

## Best practices for the kind of work

A short guide per kind of work: the calls that work best, the numbers agents get wrong, when it is done. Read the one that fits with your first look, `{"steps":[["docs","best-practices/world"],["tr","Workspace","Map"]]}`. A question or a small edit needs none.

- `performance`: lag, stutter, memory, network traffic
- `ui`: screens, layout, phones, a design to copy, gamepad
- `world`: maps, terrain, buildings, props, light
- `gameplay`: tools, combat, movement, rounds, courses, vehicles
- `saves`: player data, money, shops, trades
- `security`: exploits, remotes, duplication
- `debugging`: something is wrong and nobody knows why
- `refactoring`: renaming, moving, splitting, cleaning up scripts
- `effects`: particles, sound, animation, camera

## What to check, and when to stop

Do what was asked and nothing more. See each asked thing work once, then stop: one case stands for all that run the same code, so take the likeliest to fail. A clean reply is proof of what it says, and what Roblox does by itself needs no test. Fix every fault a reply names (`looksWrong`, `changed`, new errors; on a map only what stands out) or know why it is meant.

- Text, numbers, display names: the push reply is the proof, no Play. A color you chose yourself: one picture. A new DataStore name: list its keys first.
- New to see: one picture of it before other tests, `rbx sc --look-at Workspace.Dummy` or a closed window with `rbx sc --preview StarterGui.Shop`. Judge what no reply can: color, shape, whether a player would call it ugly. "Like X": look at X too. Must look as before: `rbx sc --look-at Workspace.Map --no-ui before.png`, the change, `rbx sc --same-as before.png`. A new window also on one small phone.
- Behavior: set up the state (money, place, timer, one hit from dying), do it as a player does (`inp`, `go`), read the value it changes. A range, price or cooldown: one value just inside, one just outside. If it must last: the one next moment that could break it (respawn, second round, other tab, rejoin).
- Motion, handling, effects: real client and input, `rbx inp -p 1 key E --frames-ms 0,100,200,400`; an effect alone, in Edit, `rbx sc --look-at ReplicatedStorage.VFX.Hit --frames-ms 0,60,120,250,500`. Measure what has a number, then hand over: feel and taste are the user's.
- A second player (`-p 2`) only when they must act or see. A clone of the character can be hit.
- Frame rate, lag: `rbx perf -p 1 --seconds 5` says what limits the frame; measure before and after, under the same load, or let `--a LUAU --b LUAU` switch between both. A reply with `held` comes from a window that drew a quarter of its frames: do what it names and measure again. Growth: repeat what causes it and count what is left.
- Reported again: first do what the user did, with the same input.
- A Play the user started: read in it, change nothing, leave it running.

"No errors" proves nothing else, and errors come with every reply. After a fix repeat only what failed. When the check itself breaks, change the method. Then read the request again line by line and answer: first the answer or the change the user sees, then only a cause, a limit, what you could not check, or what the user must do (Ctrl+S if a reply says unsaved). One sentence is enough for a small change. No test list, no closing question.

## Calling rbx

- `args` for one command, `steps` for several; `place`, `cwd` and `outputMode` once per call. After a failed step the rest still runs, except pushes, saves and publishes (a failed lookup or picture holds nothing back), and after a failed edit or push also a Play start.
- Edits, then `play -s` (or `play -r`, `test --push --keep-open`) and the checks as separate calls in the same message: calls for one place run in the order sent, and the last check ends with `play -x`.
- A failed step: `{"resume":"TOKEN","steps":[["lc","return 1"]]}` runs the corrected one, those skipped and again the file reads after a missing edit. A long reply starts with what failed; `{"more":"TOKEN"}` reads on.
- Beside `steps` that prove something add `"keep":"shop: buying takes the price"`. After a later change `{"steps":[["ps"],["do","shop"]]}` runs them again and tells only what changed; `RENIUM/map.md` lists the kept ones.
- Pictures come inline at a readable size (`--crop PATH` or `images:"full"` for every pixel) and clean up after themselves; name a file only when the user should have it.
- Skip `status`, `cs`, `lst`, `so`, `ro`, `--version` and `--help`: a command that needs Studio opens the project's place or waits for it, and errors name the choices. `-w 60` waits when another session has Studio. Use the shell only when MCP is unavailable.

## Scripts

- Names are in the prompt and in `RENIUM/map.md` (in context), with every script's path. `rbx sg TEXT` (`-E` regex, `-i`, `-w` whole words, `--in NAME` or `'*.server.luau'`, `--not TEXT`, `-c` counts) prints matching lines under the function or remote handler they are in, for a remote's name also those that fire and handle it through a constant or variable; `--fn` prints those functions whole: the first look at a feature that costs least (`rbx sg -i streak --fn`). `-l 500` lifts the limit on long lists. `rbx sg --requires MODULE` prints who requires a module, `--unrequired` the modules nobody requires, `--remotes` each remote with its server handler, what that calls and who fires it, `--unkept` the event connections that pile up, `--untranslated` the texts no LocalizationTable has, `--backdoors` what viruses in free models are made of (all with `--in NAME`).
- `rbx sr A B:20-90 DataHandler:GetProfile,Save` reads several scripts, ranges and functions in one call; a script of 120 lines or more alone prints its outline (`--all`: whole, when you will change it throughout), and every name in it works after `FILE:`. Not `cat`, `grep` or a file read: these print less.
- `rbx se FILE OLD NEW [OLD NEW ...] [-f FILE OLD NEW ...]` replaces exact text in one or more files, all or nothing, checks the syntax and pushes. The reply ends with `pushed, verified`, or with why not. `rbx se FOLDER OLD NEW --all` does it in every script of a folder, `rbx se Big:Buy,Sell,120-310 --to Trade` moves functions and lines into another module with what they need, and Big goes on using them. Old games: `rbx ck src --types` lists type errors as Studio does and the old names of Roblox's API, `rbx se src --modernize` writes the new ones that do the same for certain and lists the others, `rbx se src --strict` begins with `--!strict` every script without a type error under it. New script: its source as `stdin` to `rbx se src/ServerScriptService/Name.server.luau --new`. A file edited another way: `rbx ps FILE`. A clean push means Studio has it: do not read it back. Create a module before its callers, and push files that need each other in one `rbx ps A B C`.
- `rbx docs Humanoid.MoveTo` prints Roblox's current documentation; look a name up instead of guessing it.

## Play

- **Saves:** when joining, playing or leaving can change player data, start every test with `--saves copy` (Studio on Windows; elsewhere use a place that is not published). The game reads its real saves, writes go to a copy, and the next start goes on with it. Badges are held back too; messages to other servers stay real.
- One check: `rbx test --push Main Shop --saves copy --until 'LUAU' --server 'LUAU' --client 'LUAU' --shot` pushes, starts, waits, reads, reports errors and stops. Also `-p 2`, `--device NAME`, `--net high` (lag), `--at Workspace.Pad`, `--client-until 'LUAU'`, `--rejoin 'LUAU'` (reads again after a rejoin). `--server` and `--client` run in the order typed, `--read` after them.
- Several: `rbx play -s --saves copy`, then `l --server 'LUAU'`, `lc 'LUAU'` (client; `--times 3` at once, `--server 'LUAU'` read before and after), `inp`, `sc -p 1`, `wait`, and `play -x`. A start returns when every player stands in the game with stats, tools and UI (`ready`) and the loading screen is gone; `notReady` names what still changes, and a slow profile needs `--until`. After edits `rbx play -r --push Main Shop`: it repeats the last start's options. Restart and stop only your own session.
- UI: `rbx inp -p 1 click Main.HUD.Shop click Main.Shop.Buy --read Main.Shop.Title.Text me@Coins --shot`. Add no `wait` and no look before it: a click waits up to 2 s for its target, `changed` says what it did on the screen and to the player and which sounds it played (read the rest on the server), readings and pictures wait for a still screen. Also `text "abc"`, `key E`, `key 1` (first hotbar tool), `hold W 900`, `drag FROM TO 400`, `click-if-visible PATH`, fingers of a phone `touch 1 X,Y touch-move 1 +60,0 touch-up 1`, `click 640,300@1391` (a point on a picture, `clickAs` gives the `@WIDTH`). `--sample 'root(me).Position.Y'` gives a value over the time of the keys, beside the run before your edit. In the world a path starts with `Workspace.`. `rbx ui -p 1` lists what is on screen.
- Walk, or prove a course can be finished: `rbx go Obby.Stage1 Obby.Finish -p 1` walks and jumps there and says every place where it fell, died or got stuck; without Play it plans the way in Edit and names the tightest jumps. Write no walking code.
- Every Luau chunk in Play has `me`, `p1` to `p8`, `char(p)`, `root(p)`, `hum(p)` and any ModuleScript by its name (`DataService.get(me).Coins`): no `require`, `GetPlayers` or `WaitForChild`. Act and read in one call: `rbx l --server "stand(me, workspace.Shop.Pad) return change(function() return DataService.get(me).Coins end, function() Shop.Buy(me, 'Sword') end)"`. `rec(me, Shop)`, later `return rec()`, lists what happened; for NPCs `rec(workspace.Enemies)` tells who got stuck, fell, stood in walls or shook, for a vehicle, lift or ragdoll `rec(workspace.Car)` its top speed, turning circle, landing, riders and joints that cannot work, and `rec("boss", function() return { phase = boss.Phase } end)` how any value went; it also tells when animation markers came, a handler that ran twice for one press, and on a client whom the camera follows; `saved(me)` reads the saves of a `--saves copy` test, `rbx l --edit 'return saved("NAME")'` those of a real player.
- A state, and the answer the moment it holds: `rbx wait -p 1 'Main.Trade and me@Coins>=50' --read Main.Trade.Title.Text --shot` on the screen (`not PATH`, `=`, `~=`, `<`, `or`), `rbx wait 'RoundService.State == "Playing"' --result 'LUAU' -t 30` on the server. `--until` takes both.
- Online play: `rbx net set -p 2 --preset poor` is lag for client 2, `rbx lc 'return fuzz(REMOTE, GOOD ARGUMENTS)'` a client that cheats. Parties, teleports, matchmaking, receipts and whatever servers share need no Play: `rbx l "local a, b = server(), server() a.require('Queue') ..."` (`RENIUM/runtime.md`).

## Instances

- Look: `rbx tr Workspace Lobby --depth 2`, `rbx in Workspace Lobby.Door -F props,attrs`, `rbx ui StarterGui.Shop` (a whole UI with layout, text, colors).
- Many edits: `rbx ba --batch - --push` with `stdin` `{"ops":[{"op":"upsert","parent":"Workspace.Props","name":"Pad","class":"Part","ref":"p","props":{"Anchored":true}},{"op":"clone","path":"#p","name":"Pad2"},{"op":"set","path":"Workspace.Door","props":{"Anchored":true}},{"op":"remove","path":"Workspace.Old"}]}` (also `rename` with `name`, `move` with `parent`, in any service; missing parents are made: folders, and right under StarterGui a ScreenGui). Every path means the place before the batch, `#p.Child` is below an op's instance, and a reference property takes `"#p"` too.
- Animations: an op with `"class":"KeyframeSequence"`, `"mirror":1` and `"keyframes":{"0":{"LeftFoot":{"at":[0,0,-0.8]},"RightUpperArm":[30,0,0],"markers":{"Step":""}},"0.25":{…}}`: degrees, or with `at` where a foot or hand is in studs (`rbx docs data`). `rbx sc --look-at R15 --play Walk`, or a rig's path, shows its poses and names what is wrong with the motion. Joints without C0 and C1 leave their parts where they stand.
- One: `rbx bs Workspace Lobby.Pad -p 'Transparency=0.5' --push`, the service itself `rbx bs Lighting -p 'ClockTime=18' --push`, an attribute `-p @Price=250`, one part `-p Position.Y=9`, from what it is `-p Position.Y+=2` or `-p 'Size*=1.5'`, tags `-p Tags=A,B`, every match `rbx bs Workspace Lobby --where 'is:Part Transparency>0.5' -p CanCollide=false --push`. `-p ClassName=ScrollingFrame` (in a batch `"class"` in `set`) changes the class and keeps the values and children. Likewise `ba` adds, `br` removes, `cp` copies, `mv` moves, `rn` renames; `bs`, `mv` and `br` take several targets (`rbx mv Workspace A B -I Props`), and `mv`, `br` and `rn` take `--where` too; a new parent is made where the path has none. The scripts' `require` lines follow a move or a new name (`rewrittenRequires`); `brokenRequires` names those that lead to no module, also after `se`, `ps` and `ck`, `undefinedNames` the names defined nowhere, `sameName` and `ambiguousRequires` a name that now exists twice. A script also goes by its file (`rbx rn src/ServerScriptService/Main.server.luau Rounds`) or by a name only it has.
- Values are JSON, plain text by the property's type or a Luau constructor (`UDim2.fromScale(.5,.1)`): `[x,y,z]`, `[r,g,b]` (0-255) or `#ff8800`, `Neon`, `Buy now`, `[scale,offset]`, `[xScale,xOffset,yScale,yOffset]`, `GothamBold` or `Montserrat,Bold`, `[#ff0000,#0000ff]` and `[0,1]` for gradients, `[8,8,24,24]` for a SliceCenter, an asset id, `x,y,z;rx,ry,rz` for a CFrame (or `Position` and `Orientation`; on a Model or a Folder they move its parts together, on an Attachment also `WorldPosition` and `WorldAxis`), `inf` for a force without limit, `Workspace.Lobby.Pad` for a reference (`--where is:Model -p PrimaryPart=Body` takes each Model's own Body); what `tr`, `in` and `ui` print is taken back. A new attribute takes its type from the text (`1,2,3` Vector3, `#ff8800` Color3, `007` text), named in `attributeTypes` where two were possible.
- Terrain: `rbx terrain world.luau --push` builds the ground from code or a PNG height map, scatters props on it, and judges and draws the whole world (`--help` shows a world file). Write no voxels yourself.
- Computed builds: `rbx l --edit 'LUAU'` runs in Studio as one undo step; `rbx pl -s SERVICE` then brings the result into the files.

## Sync

"Sync" means Live Sync: `rbx lon --wait 120`, both ways, the whole place. With it on, file edits go by themselves: no pushes. When the folder may hold files you cannot account for add `--initial-sync-priority verify`, which writes nothing while the sides differ. `lon --take-over` in a Team Create place only on the user's word.
On `heldForReview` or a conflict read the `review`, say in plain words what would change in the game, recommend the merge that keeps both sides' intent and ask before applying it; `--yes` only after approval.
"What changed?": `rbx cmp studio` (the open place against the files), `rbx cmp Old.rbxl`, `rbx cmp A.rbxl B.rbxl`: changed lines and values in one call, nothing written.
Without Live Sync, Studio's changes come with `rbx pl` and file changes go with `rbx ps`. `rbx rev` restores files; Renium's pushes are not in Studio's undo.

## Places, Git, other agents

- Several places: `places/<alias>/src` (`rbx pa PLACE_ID NAME` adds one, 0 for one not published yet), and `place` (or `--place`) names one, as does a path that holds it (`places/lobby/src/Main.luau`). A place file: `rbx pi FILE` imports it without Studio. Open another place only with `rbx so FILE|PLACE_ID`, never by starting Studio yourself; never take focus or global input.
- The project is plain files: commit `src`, `instances`, `RENIUM/checks` and `renium.project.jsonc`. `rbx vci` once per clone makes `git diff` and `git merge` understand the stores. Who changed it and when: `rbx cmp HEAD Workspace.Map.Door --log`; `git revert` takes one old change back and keeps the later ones. CI needs only `rbx`: `rbx build`, `rbx ck src --types`, `rbx test --offline` (the `NAME.spec.luau` scripts, without Studio).
- Another agent on the project: your own Git worktree and your own place in it (`rbx bep -o place.rbxl`, `rbx so place.rbxl`) before you write to Studio. Never stop or restart a Play you did not start.
- Publishing, uploads and purchases need the user's authorization. Game settings are changed through `rbx oc`, not in place files.
- A newer Renium: `rbx upd apply` when no Play is running, then reread the guides. A Renium failure: `RENIUM/bug-reports.md`.

## When a command is not above

`rbx docs undo a change` names the command for a job and what its guide says. `rbx docs` lists the guides, `rbx docs sync` prints one.
