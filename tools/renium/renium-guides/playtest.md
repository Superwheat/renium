# Play: tests, sessions and saves

`rbx test` is one check in one call. `rbx play -s` opens a session for several calls. The names a chunk may use (`me`, `stand`, any ModuleScript) are in [live Luau](runtime.md), paths such as `Main.Shop` and clicks in [input](input.md).

Put the game in the state the check needs instead of waiting for it: set the value, call the function, open the menu, hold the round. Wait only for what cannot be set, such as loading and replication.

## Test a change in one call: `rbx test`

```powershell
rbx test --push Shop --saves copy --until 'DataService.get(me)' --server 'Shop.Buy(me, "Sword") return DataService.get(me).Coins' --shot
rbx test --at Workspace.Lobby.Pad --client-until Main.Shop --read Main.Shop.Title.Text me@Coins
```

It pushes, starts Play or restarts yours, waits, runs the checks, reports the console errors with file and line, and stops the session, also after a failure. `ok` is the verdict, `error` has a line for each fault, and `--fields ok` answers with only these.

- `--push A B` sends these scripts or files, `--push` alone every change. When the push is refused nothing starts.
- `--keep-open` leaves the session running.
- Without `--push` or `-r` it uses a Play that already runs and leaves it open. Give those two only when the session is yours.

## Start a session

```powershell
rbx play -s
rbx play -s --at Workspace.Lobby.Pad --setup 'hum(me).Health = 50' --until 'shared.Ready'
rbx play -s --client-until Main.Shop --read Main.Shop.Title.Text
rbx play -s --device "iPhone 16 Pro" --net high     # see capture-device and network
rbx play -s -w 300                                  # start once another session's Play has ended
rbx play -s --until 'shared.Ready' --console 40 --shot --stop-after
```

- The parts run in this order: `--at`, `--setup`, `--until`, `--client-until`, `--until-console`, then the results.
- The start returns when every character stands in the game with its stats, tools and UI and the loading screen is gone, so add no wait for these. After 10 s, or 30 s for a loading screen or a first character that Roblox is slow to send, it returns anyway and `notReady` names what still changes, and at once when a player fell out of the map. Data the game loads later needs `--until`.
- A game that spawns nobody by itself, such as one that begins in a menu, is not waited for. `--no-ready` waits for no player at all.
- `--at PATH` or `--at X,Y,Z` stands the first player there as `stand(me, ...)` does, and fails the start when they do not get there.
- After a failed wait or chunk the session stays open. Repeat the corrected chunk with `rbx l --server` or `rbx lc`, not with another start.
- While a session runs, `play -s` starts nothing (`alreadyRunning`). Its waits and chunks then run in that session, with all that earlier calls changed there. `play -r` starts fresh. One that the user started in Studio is theirs: `play -r`, `play -x` and `test --push` leave it running and say so, and `-w 300` waits until they end it.

## Wait for a condition and read the result

These options work on `play -s`, `play -r` and `test`:

- `--until EXPR` waits for Luau on the server and returns its value. Paths (`Main.Shop`, `'me@Coins>=50'`) and what reads `PlayerGui` or `LocalPlayer` are checked on the client.
- `--client-until EXPR` does the same on client 1, for what a client shows.
- Seconds are the game's own, in `wait 30s`, in `-t` and in answers. While a command waits, the test runs as fast as the computer works through its frames, so `wait 30s` is often back after 5. It keeps real time while `perf` or a recording runs, someone uses Studio's window, or the game waits for an answer from the web or for the end of a sound.
- `--until-console TEXT` waits for a console line of either side that contains the text.
- `-t SECONDS` holds for all of them: 120 by default, 3600 at most. The checks may take what is left of it.
- `--server LUAU` and `--client LUAU` run in the order you type them, so the second one can read what the first one did.
- `--read PATH...` reads the first client after both. `--console N` returns the last N console lines.
- All of these are read as well when a wait ends unmet. `readAt` then says `timeout` or `error`.
- A wait that ends unmet names what the condition compares and how that went: `State` was Idle, from 12 s on Waiting. When nothing of it has changed for 60 s, a `[wait]` line says so while the wait goes on.

A wait goes on through errors, because scripts may still create what is missing. It ends early when the name exists nowhere, or when a script named in `--push` has failed.

`rbx play -s --until 'EXPR' --remember` keeps the condition in `RENIUM/start.luau`, and every later start and test waits for it first. Commit the file. Correct or delete it when the condition no longer holds. `--plain` starts once without it.

## Restart after an edit, and stop

```powershell
rbx play -r --push Main Shop
rbx play -x
```

- Every start costs its seconds again, 20 with two players. Collect what is wrong, put it right in one message and start once, with only the players the fix needs (`play -r -p 1`). A different device needs none: `dev set`.
- Values that `bs` and `ba` give elements of StarterGui with `--push`, and elements they add there, show in the running Play too when you started it, in every client, and in what its scripts cloned from those elements. `play` in the reply says what shows them. A value a script has changed since the start stays as the script left it, and is named there. Removed and renamed elements, and new ones with scripts in them, need `play -r`.
- Play keeps the scripts it started with. `ps` and Live Sync bring edits into the Edit place meanwhile, so nothing has to be stopped for them; `play -r` starts the new code again with the same players and mode, `--until` and the other waits, `-t`, `--at`, setup, teardown, fixture, device, `--net` and saves (`repeated`). A part you give anew replaces the old one, `--plain` drops all but players and mode, and with fewer players a condition or setup that names one of the others is left out.
- `--server`, `--client`, `--read`, `--console` and `--shot` are not repeated.
- `play -x` returns when `BindToClose` and the saves have finished, with the errors they raised, and `play -s` can follow at once.
- A reply holds the errors you have not been told yet, and `earlierErrors` names the most frequent of the others with how often they came. `rbx co -e` lists all of them while Play runs.
- A script that filters replies loses these errors. Have it start with `rbx play -s --fail-on-errors`: once the game's scripts raise an error, the start and every later command in this session still answer but exit with 1, so nothing measured in a broken version passes. Roblox's own errors and those of your chunks do not count.

## Try other scripts in one test

`--with` starts a test in which other scripts run in place of the project's. The project's files, the Edit window, Live Sync and everybody else keep theirs, and the next start has the project's again: nothing to push, to put back or to agree on. Use it for an experiment, a measurement, an old version, or a repair while somebody else works on the same script.

```powershell
rbx play -s --with Shop=../try/Shop.luau             # one script, its new text in a file anywhere
rbx play -s --with ../old                            # every script of a folder laid out like the project
rbx play -s --with ../try/Pay.server.luau --with Rain=   # the script of that name, and none called Rain
rbx test --with ../old --random 7 --server 'return shared.score'
```

- A folder has the scripts to try at the same paths as the project, `../old/src/ServerScriptService/Main.server.luau`; scripts it lacks stay the project's. A whole copy of the project, such as `git worktree add ../old COMMIT`, runs its scripts and none it lacks.
- A path the project does not have adds a script. Only scripts are tried; other instances come from the Edit window, and a script that is not pushed yet is not in it.
- `trial` in the answer names the scripts that differ. `rbx co` shows lines of the files tried.
- `--random SEED` has the game draw the same random numbers in every such start: `math.random`, `Random.new()` and seeds from the clock. `stillRandom` names lines it cannot reach, such as `GenerateGUID`. The order in which players and loading take their numbers can still differ.
- To compare old and new give both the same `--random`, and one of them `--with`.
- With one player it is an ordinary Play in the open Studio, whose player has the saves of your account. `--saves copy` keeps what the scripts tried write out of them. `-p 2` and `-p 1 --mode play` start servers of their own as ever. An older Studio without a window does so with one player too, who is then Player1 without your saves.
- `play -r` starts the project's scripts, also after a trial; give `--with` and `--random` again to keep them.
- Whoever works in a trial that another agent started is told so, and by which command, until it ends.
- `rbx ck -- rbx play -s --with ../try`, or `rbx ck -- bash turn.sh` for a whole script, tells before the start whether the folder fits the project.

## Several players, late joins and leaving

```powershell
rbx play -s -p 2                 # a server and two clients, each in a window of its own
rbx play --add-players 1         # one joins late
rbx play --leave -p 2            # the server kicks client 2, PlayerRemoving fires, its window closes
rbx play -s -p 1 --mode play     # a server of its own with one client
```

Every client costs memory and GPU, so start the fewest that answer the question (8 at most, [without windows](advanced.md) 50) and stop them when it is answered. A player keeps the number for the whole session, and one who joins later gets a new one. The others see that one has left a moment after the reply: `wait -p 1 CONDITION` before you read their screen. When a window crashes, the server keeps its player until the connection times out; `--leave -p N` removes them at once. When a test with windows of its own ends in one Studio, Studio shows those of all other open places as ended too; their windows and every `rbx` command go on, and `rbx play -x` there ends them. Ordinary Play has one player and takes neither `--add-players` nor `--leave`: `rbx play -r -p 2` restarts it with two.

## Tests that save

With API access on, Play writes to the live game's data. Start every test that earns, spends, buys or saves with `--saves copy`:

```powershell
rbx test --saves copy --push Shop --until 'DataService.get(me)' --server 'Shop.Buy(me, "Sword")' --rejoin 'return DataService.get(me).Items'
rbx play -r --seed 'Main/Player_{id}={"Coins":5}'   # start with this save
rbx play -s --saves fresh                           # start over: the copy is reset to the real data
```

- The unchanged game reads its real saves, and every write to data stores and memory stores goes to a throwaway copy. Memory stores start empty. Put no fake store into the game's code and clean nothing up.
- `--rejoin LUAU` ends the session after the checks, so the game saves, starts it again with the same waits and returns the chunk's value as `rejoined`.
- `--seed STORE/KEY=JSON` (repeatable) puts a save into the copy before the start, such as an old or a broken one. `{id}` is your user id, `null` removes the key. It brings `--saves copy` with it.
- The copy lasts while the place stays open in that Studio. Later starts go on with it, `--saves real` returns to the live data, and `startedFrom` says what a session began with.
- With several players the user ids are -1, -2 and so on. Player1 has your saves where the id is a part of its own in the key (`Player_-1`), the others start as new players. In the copy it is the same: `play -r -p 1` after a test with two loads what Player1 saved, in ordinary Play and so in 5 s, and `play -r -p 2` after a test alone gives Player1 what you saved.
- `return saved(me)` on the server returns all that the stores hold for that player, `saved("Player2")` also after that one has left. It waits for a save that is under way. For a real player's saves see `saved` in [live Luau](runtime.md).
- `saves` in the reply lists `changedKeys`, and `refused` requests that were not sent: a result that needed one proves nothing. `saves.notRead` names a player for whom the game has asked nothing yet.
- `AwardBadge` returns true and awards nothing (`saves.badges`), while `UserHasBadge` gives the real answer. Without the copy the badge is really awarded.
- Messages of a published place still reach its live servers. Purchases in Studio are always mocked.
- Play does not start, and names the line, when the game uses something without a copy, such as `GetDistributedCounter`, `QueueService`, `SavePlaceAsync`, or HTTP requests that can change data on another site. `--block-http` starts it all the same: only GET requests work then.
- A Play the user starts within about 3 s of the end of such a test still uses the copy, or within 40 s where the test never connected. A later one uses the real saves.

In a place that is not published `--saves copy` works with stores that start empty, and `MessagingService` reaches the test's own server. Without it every store raises an error there and `MessagingService` calls never return, so call them in `task.spawn`. What several servers do together is tested in Edit with `server()` ([live Luau](runtime.md)).

## Setup, teardown and fixtures

```powershell
rbx test --setup 'RoundService.start = function() end stand(me, workspace.Arena)' --server 'return RoundService.State' --teardown 'shared.TestRound = nil'
rbx test --fixture tests/shop.json
```

```json
{"ready":"shared.ProfileLoaded == true","setup":"shared.TestMenu = true","teardown":"shared.TestMenu = nil","verify":"return shared.TestMenu == nil"}
```

All four run on the server, and `verify` must return true. `test` runs teardown and verify before it stops, also after a failed check. `play -s --fixture FILE` leaves the setup in place, and `play -x --fixture FILE` runs teardown and verify and stops. A fixture needs a fresh session and does not undo saves.

## Kept checks: run a test again by name

Give steps that prove something a name, and run it after every later change:

```json
{"run":"play -s\ninp -p 1 click Main.HUD.Shop --read Main.Shop\nplay -x","keep":"shop: the button opens the shop"}
```

```powershell
rbx do                                       # list the kept checks
rbx do shop trade                            # one after the other, each in its own session; what you changed goes first with rbx ps
rbx do shop --accept                         # what it answers now is right
rbx do shop trade --with try/new-shop        # on changed scripts that are not in the project yet, as `play --with` takes them
rbx do --keep 'buy item=Dog price=50: buying takes the price'   # stdin: a command per line, with {item} and {price} in it
rbx do buy item=Cat price=80                 # with other values
```

- Steps are kept once all of them worked, with their answers, in `RENIUM/checks/shop.txt`. Commit that file. When the UI changes, correct the step in it and run `rbx do shop --accept`.
- Edits of files, pushes and source reads are left out of a check, and the reply names them. `do` pushes nothing itself.
- Steps you write into a check by hand may also edit, push or publish.
- What `l --edit` steps change is in the Play that starts after them, and `do` undoes it when the check ends.
- `do` answers `same as before`, or only what differs with its step, or the failed step with a picture. `images:"all"` adds the pictures. The result stands in the first line, and again in the last one when notes follow.
- An error that did not come when the check was kept fails it, whichever step it came in, unless a script of Roblox's own raised it. Errors known then stand in its file as `# error:` lines. When a check fails, the reply names the scripts that changed since it last passed.
- What sounds and what vanishes from the world beside an input depends on the moment, so in `changed` it is told and never fails a check. What came each time stands in the file as `# also:` lines; the reply says once when it did not come. To prove a sound, or that a thing is gone, read it: `--result` with what you expect.
- An update of Renium does not break a check. Where an earlier version left a value open (`<varies>`), the reply names it once with what it is now: write that into the file if the check should prove it. Of a step whose whole answer is open it says that nothing is compared: delete the line `| <varies>` below it, and the next run keeps the answer.
- When something differs, `do` runs the check once more. What was as kept in one of the two runs is told and stays checked. A number that is a little different every time gets a range (`<0.4..0.66s>`), and only long ids and times become `<varies>`, which is not checked; the reply names both. Anything else fails with the old and both new values until you `--accept` it: that gives numbers a range and leaves other parts open. Let the value you test settle first (`--until`), and start with `--saves fresh` when the check changes saved data.
- `rbx ps`, `rbx se` and `rbx ck` list `brokenChecks`: kept checks that use a function or module no script has any more, also in script files their steps run. `rbx ck --types` also finds arguments that no longer fit. `rbx sg` searches the checks and those files too.
- It starts Play when the check needs it, leaves a session that was open running, and restarts one that is older than the place. It does not touch a Play someone started in Studio. Steps with `--saves copy` get a new copy of the real data on every run.

## Tests without Studio: unit tests, or any Luau script on the files

```powershell
rbx test --offline                          # every NAME.spec.luau and NAME.test.luau, also in CI
rbx test --offline checks/prices.luau       # any script, inside or outside src: what it prints and returns
rbx test --offline --with ../try            # the tests as they end with the scripts of that folder
```

Most game code is tried this way in a second, also while Studio is busy: `return require(game.ReplicatedStorage.Prices).of(5)`. `-` in place of a file takes the script below the command. A script outside `src` never reaches Studio.

- `--with` takes a folder laid out like the project, or `Shop=try/Shop.luau`, as `play` does: those scripts stand in place of the project's, tests included, and the files stay as they are. Options that only a Play has are refused.
- Scripts have the project's instances and those they make themselves, with events, attributes, tags, `Clone`, `PivotTo`, `ScaleTo` and `QueryDescendants`, and Roblox's value types. Values, errors, the order of events and `Random` with a seed come out as in Studio. Specs also have `describe`, `it` and `expect` as in TestEZ and Jest.
- `Raycast`, `Spherecast`, `Blockcast`, `Shapecast` and the `GetPart...` calls meet the parts of the place by their shape, with filters and collision groups. A union or mesh is met by the collision shape saved with it. `notes` in the answer name what stood in as a box, and say when the place has Terrain, which casts pass through.
- Also there: frames (`Heartbeat`, `BindToRenderStep`), tweens, `Debris`, bindables and remotes, attribute and tag signals, the camera's points and rays, health and damage, sounds as states, data stores in memory, JSON, Base64 and hashes.
- `EditableMesh` and `EditableImage` work: scripts build meshes, draw pictures and read them back, and `CreateMeshPartAsync` makes a part with its size. How they look is seen in Studio. Casts meet such a part as a box.
- `me`, `p2`, `char()`, `root()` and `hum()` make players with a character, as in [live Luau](runtime.md). A script outside the project also has the modules and services by name.
- A test is the server's. Name it `Camera.client.spec.luau`, or keep it below StarterPlayer or StarterGui, and it is a client's: with `LocalPlayer`, `PlayerGui` and `RenderStepped`. Remotes reach whoever listens in the test, on both sides.
- `fire(signal, ...)` sets off any event: `fire(part.Touched, root())`, `fire(remote.OnServerEvent, me, "buy")`, `fire(UserInputService.InputBegan, { KeyCode = Enum.KeyCode.E }, false)`.
- `fake(instance, { Member = value })` stands in for what only a running game or Roblox has: `fake(MarketplaceService, { UserOwnsGamePassAsync = function() return true end })`. Without it such a member fails and says so. Physics, pathfinding, animations and the layout of UI are tested in Play.
- `fake(module, value)` does it for a ModuleScript: whoever requires it after that gets `value`, until the next test file.
- Every frame event comes 60 times a second of the test's time; `fps(120)` changes that from there on. A wait of the script itself that never ends is told with its line: mostly it looks at another instance of that name, or for a value nobody sets.
- A folder with the files of a project is enough, without `renium.project.jsonc`: a copy to try things in.
- A run ends when it has worked for 120 s, not counting what other programs take, and the answer has what came until then and the line it was at.
- `model("map.rbxm")` gives the instances of a model file, to put into `workspace`. `rbx mep Workspace.Map -o map.rbxm --server` writes one out of the test that runs, with what scripts built there.
- Scripts of the game do not run by themselves: require the module you test.
- Waits take no time, and the clock moves only with them, `os.clock` too. `took(function() Path.find(a, b) end)` measures code by the real one: it runs it often enough, prints the milliseconds with their noise and returns them. `took({ old = function() ... end, new = function() ... end })` lets several take turns for a second and says how many times as long the slower ones take. That decides between two ways to write something; what it takes of a frame is measured in Play ([live Luau](runtime.md)). As in Roblox, only scripts with `--!native` run as machine code there. A run without `took` makes machine code of all that takes long, so that it ends sooner.
- A long answer is cut in the middle and names the file that has all of it.

## What a joining player waits for

`rbx play -s --join --client-until Main.Shop` records the join of ordinary Play, also with `--net high`. What arrives on a line that carries little: `--net slow -p 1` and `rbx net watch -p 1` ([network](network.md)). `phases` lead from the launch to the condition, `waits` name script and call with their seconds, `scripts` who worked longest, `frozen` the frames of 0.1 s and more. Leave the launch out of the time a player waits, because it is Studio's own; compare it only between builds.

## Shared sessions and leftover windows

- Several agents can work in one Play, and one's `wait` does not hold up the others. When another agent restarts or stops it, your next command says so, and what you had set up is gone. Agents that each need a Play of their own take turns with `rbx turn NAME MINUTES WHY --copy`, several at once where the memory allows it ([links](links.md)).
- When Studio closes, its Play is gone too. `play -r` starts the same session again.
- The windows of a test you started close with their Edit window. Any that stayed (`orphans` in `status`) are closed by `rbx sx` or `rbx play -x` for this place, by `rbx play --kill-orphans` for every place.
