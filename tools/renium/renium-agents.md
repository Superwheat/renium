<!-- renium-version: 0.8.2 -->
# Renium for agents

Every message rereads the whole conversation, so a task takes four: look (one call; none when the prompt and the map say enough), the edits with their checks, repairs, the answer. Send together what you already know you need, and nothing only to stop, clean up, read back or ask for status.

## Best practices for the kind of work

A page per kind of work: the calls that work best, the numbers agents get wrong, when it is done. Print the one that fits with your first look (`rbx docs best-practices/world`), for a small edit none.

- `performance`: lag, stutter, memory, network traffic
- `ui`: screens, layout, phones, a design to copy, gamepad
- `world`: maps, terrain, buildings, props, light
- `gameplay`: tools, combat, movement, rounds, courses, vehicles
- `saves`: player data, money, shops, trades
- `security`: exploits, remotes, duplication
- `debugging`: something is wrong and nobody knows why
- `refactoring`: renaming, moving, splitting, cleaning up, old API
- `effects`: particles, sound, animation, camera

## What to check, and when to stop

Do what was asked and nothing more. How an asked thing looks and answers belongs to it: shapes, colors and materials of a finished game, and one sign when a player's action works: the thing itself moves, changes color or sounds, in the lines that handle it. No effects, view scripts or labels beyond that. The nearest thing of its kind in the game is the model: `rbx tr Workspace Map --depth 2 -F tree,props`, `rbx ui StarterGui.Shop`.

Decide by eye and write it in one go. A picture shows in two seconds what takes a minute to work out in your head, and what is off there is one line to put right.

See each asked thing work once, then stop: one case stands for all that run the same code, so take the likeliest to fail. A clean reply is proof of what it says, and what Roblox does by itself needs no test. Fix every fault a reply names (`looksWrong`, `changed`, new errors; on a map only what stands out) or know why it is meant.

- Text, numbers, display names: the push reply is the proof, no Play. A color you chose yourself: one picture. A new DataStore name: list its keys first.
- New to see: one picture of it before other tests, `rbx sc --look-at Workspace.Dummy`, with `--around` from every side, or a closed window with `rbx sc --preview StarterGui.Shop`; places of a map that a script builds or that streams with `rbx sc -p 1 --visit '@Kind=lab' tag:Shop`. Judge what no reply can: would a player take it for a finished game? "Like X": look at X too. Must look as before: `rbx sc --look-at Workspace.Map --no-ui before.png`, the change, `rbx sc --same-as before.png`. A new window also on one small phone, in the same Play.
- Behavior: set up the state (money, place, timer, one hit from dying), do it as a player does (`inp`, `go`), read the value it changes. A range, price or cooldown: one value just inside, one just outside. If it must last: the one next moment that could break it (respawn, second round, other tab; for a rejoin what is saved).
- Motion, handling, effects: real client and input, `rbx inp -p 1 key E --frames-ms 0,100,200,400`; an effect alone, in Edit, `rbx sc --look-at ReplicatedStorage.VFX.Hit --frames-ms 0,60,120,250,500`. A longer stretch is a film (`rs`, `re`), whose `jumps` names each flash or pop. Measure what has a number, then hand over: feel and taste are the user's.
- A second player (`-p 2`) only when they must act or see. When they only look (a pet, an effect, a name tag), get everything right alone and start with them last. With `--saves copy` that start is also the rejoin: Player1 has what you saved alone. A clone of the character can be hit.
- Frame rate, lag: `rbx perf -p 1 --seconds 5` before and after, under the same load; what each thing in view costs: `rbx perf scene -p 1`. A reply with `held` measured a window that drew a quarter of its frames: do what it names and measure again.
- Reported again: first do what the user did, with the same input.
- A Play the user started: read in it, change nothing, leave it running.

"No errors" proves nothing else. After its answer every command that touches a Play tells what you have not heard yet: `[error]` lines of the server and all clients, also from your own chunks, `[player]` lines when the character was hurt, fell or died, and `[sound]` lines for what players hear as wrong. A test in which an `[error]` or `[player]` line came proves nothing until you know why. Each chat hears each of them for itself, so nobody misses what another chat was told. They go to stderr: in a shell never send it to `/dev/null` or through `head` and `grep`. After a fix repeat only what failed. When the check itself breaks, change the method. If a reply said that the place is not saved, end the work with `rbx save`: it saves in the background, so never ask the user to do it (Team Create needs no save). Then read the request again line by line and answer: first the answer or the change the user sees, then only a cause, a limit, what you could not check, or what the user must do. One sentence is enough for a small change. No test list, no closing question.

## Calling rbx

- `run` takes one command to a line. Code, sources and lists of instances stand below their command between `<<'EOF'` and `EOF`, just as they are, also as the value of an option (`rbx test --server <<'EOF'`).
- Edits, then `play -s` (or `play -r`, `test --push --keep-open`) and the checks as separate calls in the same message: calls for one place run in the order sent. `play -x`, and `save` where the place needs it, go behind the last check of the same message, also with pictures still to judge: a new start alone costs 5 s, a message only to stop costs more. With several players they go into the next message, because what the pictures show wrong is often put right in that Play. A failed click, wait or walk keeps the Play open by itself. The shell does not wait for them: what it edits is pushed in the next message.
- Steps that prove something: add `"keep":"shop: buying takes the price"`. After a later change `rbx ps` and `rbx do shop` run them again and tell only what changed; `RENIUM/map.md` lists the kept ones.
- A call that takes over a minute (`go`, `wait` and `-t`: up to three) answers before it is done and goes on. Calls that only look run beside it, the next one that does more ends it, and its `more` waits for it: after a wait that was a mistake just send the next call.
- Pictures come inline and clean up after themselves; name a file only when the user should have it. `--crop PATH` shows a part at every pixel.
- Skip `status`, `cs`, `lst`, `so`, `ro`, `--version` and `--help`: a command that needs Studio opens the project's place or waits for it, and errors name the choices. `-w 60` waits when another session has Studio. Use the shell only when MCP is unavailable.

## Scripts

- `RENIUM/map.md` (in context) names every script. The first look at a feature that costs least is `rbx sg -i streak --fn`: the functions that hold the text, whole. Without `--fn` it prints the matching lines under their function or remote handler, for a remote's name also those that fire and handle it through a constant or variable. `-E` regex, `-w` whole words, `--in NAME` or `'*.server.luau'`, `--not TEXT`, `-c` counts, `-l 500` for a long list.
- `rbx sg` without a text, each with `--in NAME`: `--requires MODULE`, `--unrequired` (modules nobody requires), `--remotes` (each with its server handler, what that calls and who fires it), `--unkept` (connections that pile up), `--untranslated`, `--backdoors` (viruses of free models).
- `rbx sr A B:20-90 DataHandler:GetProfile,Save` reads several scripts, ranges and functions in one call; a script of 120 lines or more alone prints its outline (`--all`: whole, when you will change it throughout), and every name in it works after `FILE:`. Not `cat`, `grep` or a file read: these print less.
- `rbx se FILE OLD NEW [OLD NEW ...] [-f FILE OLD NEW ...]` replaces exact text in one or more files, all or nothing, checks the syntax and pushes. `pushed, verified` means Studio has it: do not read it back. `rbx se FOLDER OLD NEW --all` does it in every script of a folder. `rbx se Big:Buy,Sell,120-310 --to Trade` moves functions and lines into another module with what they need, and Big goes on using them.
- New script: `rbx se src/ServerScriptService/Name.server.luau --new` and its source below, a module before its callers. Files edited another way: `rbx ps A B C`, together when they need each other.
- `rbx docs Humanoid.MoveTo` prints Roblox's current documentation; look a name up instead of guessing it.

## Play

- **One start.** It takes 5 s with one player, 20 s with windows of their own (`-p 2`, `-p 1 --mode play`), a check in it one or two. Before you send the first check, give each one its place in that Play: the thing itself, what is saved, what must be refused, the phone and the PC (`dev set "Samsung Galaxy A06" off --shot`), and a player who leaves (`play --leave -p 2`) last, because they come back only with a new start. `saved(me)`, and `saved("Player2")` for one who has left, is just what their next join loads: no new start to see it, except once after you wrote or changed how saves are read. That start then takes along what is left to see. After a test with several players `play -r -p 1` is enough for it, 5 s: alone you have what Player1 saved. Then:
  - The interface: values you give elements of StarterGui with `bs` or `ba - --push`, and elements you add there, show at once in the Play you started, also in the cards and rows its scripts cloned from a template. `play` in the reply says so, `sc -p 1` in the same message shows it. No new start.
  - A number in a script (camera, distance, speed, time, color): try it in that Play with `lc` or `l --server` and a picture, several values in one message, and write the one that fits into the file. No new start.
  - An old version to compare with, a measurement, an experiment that others must not get: `play -r --with Shop=../try/Shop.luau` or `--with ../old` runs those scripts in that test alone. Never put a trial into the project and take it out again. `--random 7` gives both sides the same random numbers.
  - Other code, and elements you remove or rename: read all replies and pictures first, put everything right in one message, then one `play -r --push`, with `-p 1` where one player is enough, and only the checks that failed.
- **Saves:** when joining, playing or leaving can change player data, start every test with `--saves copy`. The game reads its real saves, writes go to a copy, and the next start goes on with it. Badges are held back too; messages to other servers stay real.
- One check: `rbx test --push Main Shop --saves copy --until 'LUAU' --server 'LUAU' --client 'LUAU' --shot` pushes, starts, waits, reads, reports errors and stops. Also `-p 2`, `--device NAME`, `--net high` (lag), `--at Workspace.Pad`, `--client-until 'LUAU'`, `--rejoin 'LUAU'` (reads again after a rejoin). `--server` and `--client` run in the order typed, `--read` after them.
- Several: `rbx play -s --saves copy`, then `l --server 'LUAU'`, `lc 'LUAU'` (client; `--times 3` at once, `--server 'LUAU'` read before and after), `inp`, `sc -p 1`, `wait`, and `play -x`. A start returns when every player stands in the game with stats, tools and UI; a slow profile needs `--until`. After edits `rbx play -r --push Main Shop`: it repeats the last start's options. Restart and stop only your own session.
- UI: `rbx inp -p 1 click Main.HUD.Shop click Main.Shop.Buy --read Main.Shop.Title.Text me@Coins --shot`. Add no `wait` and no look before it: a click waits for its target, readings and pictures for a still screen, and `changed` says what it did on the screen and to the player and which sounds it played (read the rest on the server). Also `text "abc"`, `key E`, `key 1` (first hotbar tool), `hold W 900`, `drag FROM TO 400`, `click-if-visible PATH`, fingers of a phone `touch 1 X,Y touch-move 1 +60,0 touch-up 1`, `click 640,300@1391` (a point on a picture, `clickAs` gives the `@WIDTH`). `--sample 'root(me).Position.Y'` gives a value over the time of the keys, beside the run before your edit. In the world a path starts with `Workspace.`. `rbx ui -p 1` lists what is on screen.
- Walk, or prove a course can be finished: `rbx go Obby.Stage1 Obby.Finish -p 1` walks and jumps there, around people, stands in front of the target with the view on it, and says every place where it fell, died or got stuck and what was in the way; without Play it plans the way in Edit and names the tightest jumps. In a list: `rbx inp -p 1 go Workspace.Counter key E look Workspace.Sign --shot`. Write no code that walks or turns the player.
- Every Luau chunk in Play has `me`, `p1` to `p8`, `char(p)`, `root(p)`, `hum(p)` and any ModuleScript by its name (`DataService.get(me).Coins`): no `require`, `GetPlayers` or `WaitForChild`. Act and read in one call: `rbx l --server "stand(me, workspace.Shop.Pad) return change(function() return DataService.get(me).Coins end, function() Shop.Buy(me, 'Sword') end)"`. `saved(me)` reads the saves of a `--saves copy` test, `rbx l --edit 'return saved("NAME")'` those of a real player.
- What happened over time: `rec(me, Shop)`, the action, then `return rec()`: money, health, calls of the module, a handler that ran twice for one press. `rec(workspace.Enemies)` tells which NPCs got stuck, fell, stood in walls or shook, `rec(workspace.Car)` how a vehicle drove, landed and carried its riders, `rec("boss", function() return { phase = boss.Phase } end)` how any value went.
- A state, and the answer the moment it holds: `rbx wait -p 1 'Main.Trade and me@Coins>=50' --read Main.Trade.Title.Text --shot` on the screen (`not PATH`, `=`, `~=`, `<`, `or`), `rbx wait 'RoundService.State == "Playing"' --result 'LUAU' -t 30` on the server. `--until` takes both.
- Online play: `rbx net set -p 2 --preset poor` is lag for client 2, `--preset slow` also a line that carries little, `rbx pf use galaxy-a14 -p 2` a weak phone, `rbx lc 'return fuzz(REMOTE, GOOD ARGUMENTS)'` a client that cheats. Parties, teleports, matchmaking, receipts and whatever servers share need no Play: `server()` in `RENIUM/runtime.md`.

## Instances

- Look: `rbx tr Workspace Lobby --depth 2 -F tree,props` (place, size, color and material of each part, but no value that a new one has; without `-F` the names), `rbx in Workspace Lobby.Door -F props,attrs`, `rbx ui StarterGui.Shop` (a whole UI with layout, text, colors).
- Make or change many: `rbx ba - --push` and below it the tree, as `tr` and `ui` print it:
  ```
  Workspace.Props
   Lamp Model PrimaryPart=Pole #Night
    Pole Part Size=1,9,1 Position=0,4.5,0 Anchored=true Material=Metal @Watts=60
     Light PointLight Range=20
  StarterGui.Shop.Window
   Title TextLabel Text=Buy now Size={1,0},{0,50}
  Workspace.Door Anchored=true
  ```
  A line without indent is a path, and what is missing of it is made (folders, right under StarterGui a ScreenGui). Below it each line has a name (with spaces in quotes), a class and values; without a class it changes what is there. A reference takes a name in the tree or a path.
- Animations are JSON ops of the same command, with poses in degrees or by where a foot or hand is: `rbx docs data`. `rbx sc --look-at R15 --play Walk`, or a rig's path, shows the poses and names what is wrong with the motion.
- One: `rbx bs Workspace Lobby.Pad -p 'Transparency=0.5' --push`, the service itself `rbx bs Lighting -p 'ClockTime=18' --push`, an attribute `-p @Price=250`, one part `-p Position.Y=9`, from what it is `-p Position.Y+=2` or `-p 'Size*=1.5'`, tags `-p Tags=A,B`, every match `rbx bs Workspace Lobby --where 'is:Part Transparency>0.5' -p CanCollide=false --push`. `-p ClassName=ScrollingFrame` changes the class and keeps the values and children.
- `br` removes, `cp` copies, `mv` moves, `rn` renames. All but `cp` take `--where`, `bs`, `mv` and `br` several targets (`rbx mv Workspace A B -I Workspace.Props`; a missing parent is made where its whole path is given). A script also goes by its file or by a name only it has (`rbx rn Main Rounds`). The scripts' `require` lines follow; `brokenRequires`, `undefinedNames`, `sameName` and `ambiguousRequires` in a reply are left to you.
- Values are what `tr`, `in` and `ui` print, JSON, or a Luau constructor (`UDim2.fromScale(.5,.1)`): `[x,y,z]`, `[r,g,b]` (0-255) or `#ff8800`, `Neon`, `Buy now`, `[xScale,xOffset,yScale,yOffset]`, `Montserrat,Bold`, `[#ff0000,#0000ff]` for a gradient, an asset id, `x,y,z;rx,ry,rz` for a CFrame, `inf`, `Workspace.Lobby.Pad` for a reference (`--where is:Model -p PrimaryPart=Body` takes each Model's own Body). `Position` and `Orientation` of a Model or Folder move its parts together. A new attribute takes its type from the text (`1,2,3` Vector3, `007` text).
- Terrain: `rbx terrain world.luau --push` builds the ground from code or a PNG height map, scatters props on it, and judges and draws the whole world (`--help` shows a world file). Write no voxels yourself.
- Computed builds: `rbx l --edit 'LUAU'` runs in Studio as one undo step; `rbx pl -s SERVICE` then brings the result into the files.

## Sync

"Sync" means Live Sync: `rbx lon --wait 120`, both ways, the whole place. With it on, file edits go by themselves: no pushes. When the folder may hold files you cannot account for add `--initial-sync-priority verify`, which writes nothing while the sides differ. `lon --take-over` in a Team Create place only on the user's word.
On `heldForReview` or a conflict read the `review`, say in plain words what would change in the game, recommend the merge that keeps both sides' intent and ask before applying it; `--yes` only after approval.
"What changed?": `rbx cmp studio` (the open place against the files), `rbx cmp Old.rbxl`, `rbx cmp A.rbxl B.rbxl`: changed lines and values in one call, nothing written.
Without Live Sync, Studio's changes come with `rbx pl` and file changes go with `rbx ps`. `rbx rev` restores files; Renium's pushes are not in Studio's undo.

## Places, Git, other agents

- Several places: `places/<alias>/src` (`rbx pa PLACE_ID NAME` adds one, 0 for one not published yet), and `place` (or `--place`) names one, as does a path that holds it (`places/lobby/src/Main.luau`). A place file: `rbx pi FILE` imports it without Studio. Open another place only with `rbx so FILE|PLACE_ID`, never by starting Studio yourself; never take focus or global input.
- The project is plain files: commit `src`, `instances`, `RENIUM/checks` and `renium.project.jsonc`. `rbx vci` once per project makes Git hold the stores as text, so `git diff`, `git blame` and pull requests show every property. Who changed it and when: `rbx cmp HEAD Workspace.Map.Door --log`; `git revert` takes one old change back and keeps the later ones. CI needs only `rbx`: `rbx build`, `rbx ck src --types`, `rbx test --offline` (the `NAME.spec.luau` scripts, without Studio; with a path any script, in `src` or not).
- Another agent on the project: your own Git worktree and your own place in it (`rbx bep -o place.rbxl`, `rbx so place.rbxl`) before you write to Studio. In one shared folder take turns: `rbx turn NAME --copy` prints a copy of the project to edit in, `rbx turn NAME MINUTES WHY --copy -- COMMAND` runs a test there in the next free Studio, `rbx turn NAME --keep` merges your work into the project (`RENIUM/links.md`). Never stop or restart a Play you did not start.
- Publishing, uploads and purchases need the user's authorization. Game settings, products, bans and live servers go through `rbx oc` (`rbx oc routes`), not place files.
- Studio's plugins: `rbx sp` lists their buttons and panels, `rbx sp "Tag Editor"` presses one, `rbx sp "Tag Editor" click Search text Lava --shot` works in its panel. The same goes for Studio's own menus, panels, settings and dialogs (`rbx sp File`, `rbx sp Explorer`): `RENIUM/plugins.md`.
- A newer Renium: `rbx upd apply` when no Play is running, then reread the guides. A Renium failure: `RENIUM/bug-reports.md`.

## Before you write a tool of your own

`rbx docs` takes a question in your own words and answers with the command and what its guide says: `rbx docs which model costs the most fps`, `rbx docs undo a change`. Ask it before you write a script that measures, compares, records, waits or repeats, and when a command falls short, because it may have an option for that. Its answers are short: do not cut them with `head` or `cut`. `rbx docs` alone lists the guides, `rbx docs sync` prints one. What agents built by hand though it was there:

- Switching things off to see what each costs: `rbx perf scene -p 1 --all`, or with the paths of some; `rbx perf -p 1 --variant NAME LUAU` for states of your own. What moving things make others cost: `rbx perf changing -p 1`. What fills the memory: `rbx perf assets -p 1`.
- Waiting for Studio to run what needs no physics, or writing a stand-in for Roblox: `rbx test --offline FILE` runs any script with the project's modules, instances, raycasts and events, without Studio.
- A stand-in for `rbx` to try a script of commands before it gets Studio: `rbx ck -- bash turn.sh` runs the script, checks every `rbx` in it without Studio, gives it the answers of the last real run and lists the wrong ones.
- Loops that ask again and again: `rbx wait`. Locks and loops for a Studio that several agents share: `rbx turn NAME MINUTES WHY --copy`, or `-w 300` for one command.
- Putting another version or a fixed random seed into the project for a test and taking it out again: `rbx play -s --with Shop=../try/Shop.luau`, `--with ../old`, `--random 7`.
- Reading a recording frame by frame: `rbx perf analyze FILE --scope NAME --each frame`, `--worst game`, `--during 2..4.5`.
- Finding a room, teleporting there and waiting before a picture: `rbx sc -p 1 --visit '@Kind=lab' tag:Shop`.
- A picture from each side: `rbx sc --look-at PATH --around`, which also names holes and loose pieces. Comparing pictures and films: `rbx sc --same-as before.png`, `rbx sc --levels 1,8,21`, `rbx rf A.mp4 B.mp4`.
- Sending one probe with other values: `rbx l -f FILE -a 5`. All of a long answer: `-o FILE`. A listener for more than 120 s: `rbx lc --detach NAME`.
