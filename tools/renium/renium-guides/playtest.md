# Play, live Luau, and consoles

## Decide before starting

Use saved files, offline queries, and focused tests first. A constant change, source edit, or sync check does not require Play when its result can be verified programmatically.

Start Play for a concrete runtime question that those checks cannot answer: replication between clients, input handling, physics, initialization, or an observed runtime failure. Choose the assertion or visual evidence before starting. Batch related checks and reuse a suitable running session; don't restart it for each edit.

A Play test is yours to set up. Put the game in the state the check needs instead of waiting for its own flow to reach it: set the value or attribute, call the function, hold the round or timer loop (`play -s --setup 'RoundService.start = function() end'`), reset or move the character, open the menu directly. Wait only for what cannot be set: loading, replication, an animation that has to finish. Never wait out a round, a countdown, a cooldown or a daily reset unless that flow itself is what you are testing.

## Tests without Studio

`rbx test --offline` runs every `NAME.spec.luau` and `NAME.test.luau` of the project, or the files and folders you name, inside `rbx`: for formulas, tables and rules, and for CI. `describe`, `it`, `expect` work as in TestEZ and Jest, and so do `require`, services, value types, `task`, signals and the project's instances with their properties, attributes and tags. Waits take no time.
What only a running game has (`Instance.new`, players, data stores, physics) fails with a sentence that says so: hand such things to the function as arguments, or test them in Play.

## Sessions

One-client checks (UI, HUD, menus, a single car) use ordinary Play: `rbx play -s`.
`--players N` launches a separate local server plus N client windows, which costs memory and GPU the owner notices; use it only when a second player must act or see something, with the fewest that answer it (two, or one and a late joiner), and `rbx play -x` it as soon as that test ends.
`-p 1` is ordinary Play; `-p 1 --mode play` starts a separate server with one client.

```powershell
rbx test --push RoundHandler --at Workspace.Lobby.Pad --until 'shared.RoundHandler ~= nil' --server 'return shared.RoundHandler.GameState' --shot   # push, restart Play, check, screenshot, surface errors, stop the new session
rbx play -s                         # ordinary Play: one window
rbx play -s --players 2             # local server and two clients
rbx play -s --players 2 --until 'shared.RoundHandler ~= nil'   # wait for the game to load, then set the state the check needs
rbx play -s --no-ready                 # return before the players have joined
rbx play -s --until 'shared.RoundHandler ~= nil' --remember   # keep it: every later start and test waits for it first
rbx play -s --until 'shared.RoundHandler ~= nil' --console 40 --shot --stop-after   # return the console + screenshot, then stop
rbx play -s --at Workspace.Lobby.Pad --until 'me:GetAttribute("Checkpoint") == 1' --console 20 --stop-after   # stand the player on a part first
rbx play -s --client-until Main.Shop --read Main.Shop.Title.Text me@Coins   # wait on client 1, then read it
rbx play -r                         # restart after a code change: same players, waits, setup, position, device, network and saves
rbx play -s -w 300                  # another session's Play is running: start when it has ended
rbx play -s --device "iPhone 16 Pro" --orientation landscape   # start on a device; dev set NAME... switches the running client
rbx cs --wait 30                    # block until a Studio is connected
rbx play -x                         # stops Play
rbx play --kill-orphans             # close test windows whose Edit window was closed or restarted
```

Choose `test --push Main Shop` or `play -r --push Main Shop` after editing those files. Renium stops your previous test first, checks and pushes the selected sources, then launches. A refused push prevents a stale test. Bare `--push` sends all changes. Use `--device NAME` or `--device off` in the same command.

A start already handles dropped launches and stale test windows for this place. Follow its specific remedy on timeout. A failed game condition includes its last observation. Correct that condition or inspect the running session before starting again.

`rbx test` runs one check.
It starts Play (restarting when `--push` or `-r` is given), waits on `--until` / `--client-until` / `--until-console`, evaluates `--server` / `--client` chunks, captures `--shot` (returned inline as an image via `rbx mcp`), surfaces server and client console errors with local `.luau` source lines (`-> file:line | code`), and stops a session it started even if a wait fails.
`ok` is the verdict, of a `play -s` as well: it is false as soon as a wait, `--at`, the setup, a chunk or the picture did not come out, and `error` has a line for each (`--fields ok` answers with both).
With nothing running, `test --push` starts ordinary Play unless `-p N` is given, whatever ran before; a running session of yours restarts with the players it has.
Use `--keep-open` to leave that session running. If Play is already running, `rbx test --until EXPR` reuses it and reports `alreadyRunning:true` and `stopped:false`. Use `--push` or `-r` only if the running session is yours.
`rbx play -x` and `rbx play --stop-after` also collect console errors automatically before stopping (omitting them when there are none; `--errors` prints empty sections too).
In a session that ran before the call, `play -s`, `play -x` and `test` report only the errors that no reply has had yet; `earlierErrors` counts the older ones, and `rbx co --all --level error` lists them while Play runs.

Joins and leaves in a running several-client test: `rbx play --add-players 1` adds a client (8 at most) and returns its name, `rbx play --leave -p 2` has the server kick client 2's player (`PlayerRemoving` fires) and closes its window. A player keeps the number for the whole session: `-p 3` and `p3` stay Player3 after Player2 has left, and a client added later gets a new one. Ordinary Play (also what `-p 1` starts) has one player and takes neither: `rbx play -r -p 2` restarts it with two. A client window with a game view below 960x540 is enlarged once when it opens, without coming to the front.
Across such cycles the play server's `Stats.InstanceCount` grows by about 300 per cycle while `#game:GetDescendants()` and memory stay flat (measured over three cycles): those are engine-side objects outside the DataModel that Studio's test server keeps per client that ever connected, not a game leak. Judge leaks by DataModel counts and `rbx perf heap`, not by InstanceCount.

`play -s`, `play -r` and `test` return when the players can be used, so no wait for the character, `leaderstats`, a tool or `PlayerGui` belongs after them: every client's character is alive and stands on something, nothing new has appeared among its stats, attributes, tools and UI for 0.3 s, and no loading screen covers the game.
After 10 s they return anyway and `notReady` names what still changes. A loading screen gets 30 s, or 10 s before a condition of your own (`--until 'DataService.get(me)'`); one on the screen (`--client-until 'Main.Loading'`) does not wait for the end of it. A game with `CharacterAutoLoads` off, or one that spawns nobody within 5 s (a menu first), is not waited for. Data a game loads after that (a slow profile) needs `--until`; with `--saves copy` the start itself waits until the game's store requests are answered, and `saves.notRead` names a player for whom it has asked nothing yet. A server or player that does not come up within 60 s fails the start (`playersReady: false`); `--no-ready` skips the players.
`rbx play -s --join --client-until Main.Shop` also says what the player waited for, in ordinary Play, with `--net high` as well. `phases` go from the start over the launch, game.Loaded and the character to `ready`, the condition you gave or else the moment the player can be used. `waits` name script and call (`WaitForChild`, `InvokeServer`, `PreloadAsync`, a store) with their seconds, `scripts` who worked longest, `frozen` the frames of 0.1 s and more, `assets` when the last one was asked for. `unseen` is the time in which the recorder lost what scripts did, and `missing` what Studio does not do at all. The launch copies the place and is Studio's: compare it between builds, and count what comes after it for the player.
`ready` has one line per player: `Player1 stands on Workspace.SpawnLocation at 0,3,0; spawn shield for 9 s; leaderstats Coins 0; tools Sword (held); attributes Team Red`, with the health of one who is hurt.

A condition every test of the game needs is typed once: `rbx play -s --until 'EXPR' --remember` keeps it in `RENIUM/start.luau` when it held. The file is committed, never synced to Studio and named in the map; every later start and test waits for it before `--at`, setup and its own `--until`. One that no longer holds fails the start, and `error` has the part that is false; correct or delete the file. `--plain` starts once without it.
Play keeps the scripts it started with; after editing server or client code, `rbx play -r` stops, lets Live Sync apply the edits it deferred during Play (`appliedPending` when some are still waiting), and restarts the session with the mode and player count it was started with (`-p N` or `--mode` override them; a session started from Studio's own buttons restarts as ordinary Play and `restartNote` says so);
a plain `play -r` also repeats the last start's waits (`--until`, `--client-until`, `--until-console`, `-t`), its fixture, setup and teardown, `--at`, device, `--net` and saves, and lists them in `repeated`. A part given anew replaces that part; `--plain` drops them all. `--result`, `--client-result`, `--console` and `--shot` are not repeated.
`--until EXPR` returns once the server expression is true (`-t SECONDS`, default 120, up to an hour), so no loop is needed before the first test step; its value comes back as text, a table as JSON. An expression that reads PlayerGui or LocalPlayer runs on that client (`ranOn`): the server does not see what client scripts change there.
`--client-until EXPR` waits the same way on client 1, after `--until` when both are given (`clientUntil`, `clientUntilSeconds`): a UI check waits for the panel itself, not for a guessed game time. A condition on what a client shows needs no Luau, here and in `--until`: `Main.Shop`, `not Main.Loading`, `'Main.Shop.Title.Text~=""'`, `'me@Coins>=50'` (the input guide has the forms). One that starts with a module's name (`RoundService.State == "Playing"`) runs as Luau on the server, or on the client when only that has the module; `PlayerGui.RoundService` names a GUI all the same.
`--until-console TEXT` returns once a server or client console line contains the text (`untilConsole` has `side`, `seconds` and the `entry`, or `timedOut`), so a message check needs no timed wait.
Once the waits hold, `--result 'LUAU'` runs on the server and `--client-result 'LUAU'` on the first client, returned as `result` and `clientResult`: the state check belongs in the same call as the start, not in a second session. They run in the order you type them (`--server` and `--client` in `test`), so `--client 'Shop.Buy:FireServer("Sword")' --server 'return DataService.get(me).Coins'` reads what the client's call did. `--read PATH...` reads the first client without Luau (`read`), after both. `--read`, `--client-result` and `--shot` wait for a still screen themselves, up to 1.5 s; `--no-settle` reads at once. A wait that ends unmet returns them as well, with `--shot` and `--console`, and `readAt` says `timeout` or `error`.
With `--push NAME...` a wait also ends as soon as one of those scripts cannot go on: an error outside its functions, an endless loop, or a `WaitForChild` for something that nothing in the place is called and no script makes. The error is that script's, with file and line. An error in one of its functions, or an `Infinite yield` that may still end, is named once the time is up. `consoleErrors` of a failed start lists the `Infinite yield` warnings of all scripts, that of any other `test` or `play -s` those that nothing in the place can end.
Each may run for what the waits left of `-t` (at least 10 s). A start that leaves a menu or a loading picture over the screen or the HUD hidden says so in `screen`, with the click that closes the menu or the wait that ends with the picture; `--read` says `shown, behind PATH` of what such a picture covers. A chunk that fails leaves a session of `play -s` running: rerun the corrected chunk with `rbx l --server` or `rbx lc`, not with another start.
A standalone `play -s` leaves the session running on a failed wait, even with `--stop-after`. With both `--until` and `--client-until`, `--result` is read after the client condition holds.
`--at PATH` (an instance path, or a position `x,y,z`) waits for the first player's character, puts it there as `stand(me, ...)` does and lets the contact register before `--until` runs; `at` is what `stand` returns (`on`, `at`, `touched`). A path that is not there, or a player the game takes elsewhere before that, fails the start at once and no check runs.
`untilSeconds` is how long the condition took; `--console N` prints the last N server entries and, in ordinary Play, the client's after the result line, as `[level] message` under `server console:` / `client console:`: repeats fold into ` (xN)`, messages differing only in an id, and assets that did not load, into ` (+N similar: IDS OR PATHS)`, a stack frame follows its error.

`play -x` returns once every test DataModel is gone, so the game's `BindToClose` work and data saves have finished; client windows disappear a moment later. When that took more than 3 s, `waitedFor` names the scripts whose `BindToClose` held it up (on a Mac only the time). `play -s` can follow at once: after a stop, Studio's own Stop button or a test that ended by itself, the start goes out as soon as Studio takes it.
`play -s` while a session runs starts nothing: the result says `alreadyRunning: true`, and its waits and results run in that session with whatever earlier calls left there (clones, changed values, `_G`); `play -r` starts fresh. `startNote` names the scripts that changed after the session started and that it therefore runs in their old form. With `-p N` it joins a session of N clients and refuses any other.
Several agents can work in one Play: their commands run between and beside the `wait` of another one. When another agent restarts or stops it, the next command of yours says when that was and by which command; what you had set up is gone then. A start Studio drops because the place is still opening is requested again.
Play ends with its Studio. The next command says so; one that would then answer from the Edit window (`sc`, `dev NAME`, `l`, `wait`) fails once instead. `play -r` starts the same session again.
`status` and `cs` list `orphans`: test windows whose Edit window has exited, which can block the next multi-client start. `play -s` closes the ones of its own place first (`closedOrphans`); `play --kill-orphans` closes them all (with `--place` that place's only).

`mode: "play"` means ordinary Play; several `ready` lines, or player names in `clients`, mean a server plus client windows are running. Stop only a session you started or were asked to stop. `play -s`, `status` and `cs` give each runtime's Studio `pid`. File edits during Play can wait for Edit mode; that alone is not a sync failure.

## Kept checks

Keep a batch that proves something and run it by name after every later change, instead of writing its steps again. Next to `steps`, `"keep":"shop: buying takes the price"` writes them with their answers to `RENIUM/checks/shop.txt` once all of them worked. Where other steps ran in the session before them, the first `do` runs them in a session of their own and keeps those answers. A shell gives the commands on stdin:

```powershell
rbx do --keep 'buy item=Dog price=50: buying takes the price'   # stdin: one command per line, with {item} and {price} in it
rbx do                                       # lists the kept checks, as RENIUM/map.md does
rbx do shop                                  # shop: same as before (6 steps, 9 s)
rbx do shop trade                            # one after the other, each in its own session
rbx do buy item=Cat price=80                 # with other values: the answers in full
rbx do shop --accept                         # what it answers now is right
```

After an edit send `{"steps":[["ps"],["do","shop"]]}`. `do` pushes nothing itself, and names edited scripts that Studio holds otherwise.
The reply says `same as before` (`images:"all"` adds its pictures), or only what differs with its step (`4 l --server ...: Coins 40 -> 0`), or the step that failed with its whole answer and a picture of the client. A difference counts once two fresh sessions agree on it, so times, ids and positions need no care: what varied is left open as `<varies>` in the file and named in the reply. When the value you wanted to test is among those, make it settle first (`--until`), or start with `play -s --saves fresh` when the check changes saved data. Steps kept from a session with `--saves copy` get a new copy of the real data on every run, and never the live saves.
A check starts Play when it needs it, uses a session that is already open and leaves that open, and restarts it when the place changed since it started or when its answers differ from the kept ones; the reply then says `Play restarted`. It never touches a session someone started in Studio.
Edits, pushes, source reads, image names and Luau in Edit that builds something are left out of a check, and the reply names the steps. Luau files from outside the project are copied into it. The file is the check: commit it, and correct a step in it by hand when the UI changes, then run `rbx do NAME --accept`.

## Tests that save

Play runs the game's real server code. With Studio API access enabled, its DataStore writes (currency, inventories, progress) change the live game's data. Start every test that earns, spends, buys or saves with `--saves copy`:

```powershell
rbx test --saves copy --push Shop --until 'DataService.get(me)' --server 'Shop.Buy(me, "Sword")' --rejoin 'return DataService.get(me).Items'
rbx play -r --seed 'Main/Player_{id}={"Coins":5}'   # start with this save
rbx play -s --saves fresh                           # start over from the real data
```

`--rejoin` ends the session after the checks, so the game saves, starts it again with the same waits and returns what its chunk gives there as `rejoined`.
`--seed STORE/KEY=JSON` (repeatable) puts a save into the copy before the game starts: one of an older form, a broken one, a rich player. `{id}` in the key is your user id, `null` takes the key away, and the option brings `--saves copy` with it.

The unchanged game loads its real data, then saves, loads and rejoins as usual, but every write goes to a throwaway copy: data stores with their versions and metadata, ordered data stores and memory stores (which start empty). Don't replace the game's save code with a fake store and don't clean up by hand.
It covers solo and multi-client tests and saves made while Play closes (`BindToClose`). In a several-client test Player1 plays with your saves where the key has the user id as a part of its own (`Player_-1`, `-1`), and goes on with them when you play alone; the others (ids -2, -3) start as new players. The copy lasts across Play sessions while the same place stays open in that Studio and Renium runs; `startedFrom` says when one ended with its Studio. `play -r` and `test --push` keep the choice of the last start; `--saves real` goes back to the live data.
A place that is not published or has no API access works the same way with stores that start empty. `MessagingService` works there within the test: a server hears what it publishes itself.
Without `--saves copy`, a place that is not published raises an error for every data and memory store, and `MessagingService` calls never return: start them with `task.spawn`. What several servers do together is tested in Edit ([several servers](runtime.md)).

`return saved(me)` on the server returns what the stores hold for that player, without naming a store or key. The real saves of any player are read and repaired without Play: `saved` in [live Luau](runtime.md).

The result carries `saves`: `separate: true`, `startedFrom` (the real data, an earlier test's copy, or empty stores and why), `changedKeys`, and `refused` when a request was not sent. Do not count a result that needed a refused request as proof.

Play does not start, and names the script and line, when the game uses something without a copy: `MemoryStoreService:GetDistributedCounter`, `QueueService`, `PlayerDataService`, `AssetService:SavePlaceAsync` or `CreatePlaceAsync`, or, with HTTP requests enabled, `PostAsync`, `RequestAsync` or `CreateWebStreamClient`, which can change data on another site. `--block-http` starts a game with such web requests anyway: requests that only read (GET) still work and all others fail.

Without the Renium daemon the test's saves fail; they never reach the live stores. Studio returns to the real stores 40 seconds after the last such Play closed, so a Play you start by hand before that still uses the copy, and `rbx play -s` with real saves waits for it (`waitedForSavesMs`). Badge awards are held back too: `AwardBadge` returns true as if it had worked, once per player and badge, `saves.badges` lists them as `user/badge`, and `UserHasBadge` goes on giving the real answer. Without the copy Studio sends the award to Roblox, as a game server does, so count on a real badge. The `MessagingService` messages of a published place go out as usual. A purchase in Studio is only mocked and costs nothing. The option needs Studio on Windows. Elsewhere test a place that is not published, such as a file from `rbx bep -o test.rbxl`: it has no real saves. In a published one don't spend or alter saved data without asking.

## Start from a known state

The default readiness check covers the player. Check profile loading with `--until 'shared.ProfileLoaded == true'`, replicated state with `--client-until 'workspace:GetAttribute("Ready") == true'` or a menu with `rbx inp wait-for Main.Menu 5s`. A server setup chunk can put a test player straight into the scenario. `rbx test --setup 'shared.TestRound = true' --teardown 'shared.TestRound = nil' --server 'return shared.TestRound'` runs setup before assertions.
Setup and checks use the names of [live Luau](runtime.md): `--setup 'stand(me, workspace.Arena) hum(me).Health = 50'` waits for the character by itself, and `--server 'return DataService.get(me)'` needs no `require`.

Reuse `rbx test --fixture tests/shop.json` for a project-owned fixture like

```json
{"ready":"shared.ProfileLoaded == true","setup":"shared.TestMenu = true","teardown":"shared.TestMenu = nil","verify":"return shared.TestMenu == nil"}
```

Readiness runs on the Play server. `rbx test` runs teardown and verify before it stops the session, including after a failed check. `rbx play -s --fixture FILE` leaves the setup in place for the steps that follow; `rbx play -x --fixture FILE` runs teardown and verify, then stops.
In the batch that started Play, or a call sent with it, `play -x` checks the launch ID before running teardown or verify. Verify must return true. Verify persistent data separately. A fixture cannot roll back DataStore writes; `--saves copy` keeps them out of the live game. A fixture requires a fresh session.

Every wait goes on through expression errors, since scripts may still create what is missing. It ends before `-t` only when the loaded game keeps giving an error that cannot go away: a name that no global, service or ModuleScript has, a member its module lacks and no script names, a mistake in the expression itself, a child that nothing in the place is called and no script names, or an object only the server has. The error says which, with the nearest name.
`rbx wait --strict` ends at the first error, `--tolerant` at none. `inp`, `lc` and `l --server` include new error lines under `stepErrors` when present, starting after the Play report. Use `play -s --console 5 --fields ok` in MCP to select only the verdict. For explicit history run `rbx co --client -p 1 -n 30` or `rbx co --server --level error`.
