# Live Luau and consoles

See [playtest](playtest.md) for the main workflow.

## Query the right runtime

```powershell
rbx l "return game.PlaceId"
rbx l --server "return shared.RoundHandler.GameState"   # play server only; fails if none
rbx l --edit "return workspace.Name"                     # Edit window even during Play
rbx lc "return me.Name" 1
rbx wait 'shared.RoundHandler ~= nil' -t 30   # server; -p N for a client
rbx wait --server 'shared.RoundHandler ~= nil' --result 'shared.RoundHandler.GameState' -t 30   # never the screen
rbx wait 'RoundService.State == "Playing"' --result RoundService.Players -t 30   # any module by its name
rbx wait -p 1 'Main.Shop and me@Coins>=50' --read Main.Shop.Title.Text --shot
rbx co --server --level error -n 20
rbx co -p 1 --grep "round|tag" -n 20
```

`l` targets Edit when stopped and the server during Play; `--server` and `--edit` pin it, and an error names where it ran (`[Edit window]`, `[play server]`, `[client 1]`). `lc CODE PLAYER` targets a client by name or number (`2`, `p2`; client 1 without one, the player that `me` is on the server). `l --server -p 2` and `wait --server -p 2` run on the server with `me` as player 2. `lc --server 'DataService.get(me).Coins' CODE` reads that value on the server before the run and once it rests after it (`server: 500 -> 400`), and `--times 3` (also on `l`) runs CODE three times at once and counts equal answers. Edit changes stay in the Studio session until saved, unless Team Create syncs them (see `RENIUM/publishing.md`).

`l` and `lc` read state. They cannot tell you what a player sees; when visibility is the question, record the client and look at the frames (`RENIUM/capture-device.md`), driven by `rbx inp` rather than by calling the game's functions.

`l` and `lc` print each returned value in the shortest form that reads: a string as it is, `nil`, `ok` for none, numbers to 3 decimals (3 significant digits below 1; a value just off a whole number keeps the difference, `5.0001`), `Vector3(1.235, 2, 3.5)`, `CFrame(x, y, z, rot rx, ry, rz)` (Orientation degrees, when rotated), `RGB(163, 162, 165)` for a Color3, `Enum.Material.Wood`, an Instance as `Workspace.Lobby.Door (Part)`, other tables as JSON.
A run that returns one value prints a list of records as a header and a row per record with the keys sorted (`at:Vector3 name open` / `1,2.5,3 Door true`), a list of strings as a line each, and such lists inside a table under `key:`; a JSON table returned as a string prints as the table.
`--output-mode json` keeps exact `results` with their `_type` objects (a table with other keys than names or a plain list is `{"_type":"Table","entries":[{key,value}]}`).

What a run costs is its code plus its result, so:

- Return the values and tables themselves. Don't build text with `string.format`, `tostring` or `JSONEncode`: the code is longer, and text you build prints as it is, up to 17 digits per number.
- Return the answer (a count, the three worst, the one that is wrong), not the data to find it in. Of a result past 12,000 characters the start and the end print, and a line between them names the file under `.renium/cache/` that has all of it; `-o FILE` writes a result to a file and prints one line.
- Code you will run again is sent once: keep it in a file and pass the values, `rbx l -f probe.luau -a "Car 2" -a 5`, read in the file as `local name, n = ...` (`-a` takes JSON, or any other text as a string).
  A function stored in `shared` (`shared.speed = function(name) ... end`, later `return shared.speed("Car 2")`) lasts for the Studio session in Edit and the Play session on the server and each client, but keeps the `require` cache and the `print` of the run that defined it: define it again after a module changes, and have it return what it finds.
- How the code is spelled does not matter: spaces, line breaks and short names change the count by a percent or two.

## Names and steps

Every chunk (`l`, `lc`, `wait`, `--until`, `--setup`, `--server`, `--client`, `--result`) has these names, with no `require`, `GetPlayers()` or `WaitForChild` before them. A local, a global or a Luau name of your own wins. Edit has the modules, the services, `change`, `till` and `saved`, and alone has `server` and `skip`; the rest needs Play, and an error says so.

- `me` is the client's own player, on the server the first one or the one `-p` names; `p1`, `p2` and so on are the players by the number that `-p` takes, which each keeps when another leaves. A chunk that names one waits up to 5 s for the first player to join.
- `char(p)`, `root(p)`, `hum(p)` (`me` without an argument) give the living character: the first use in a chunk waits until a dead player has respawned, and otherwise the error says why (`Ann is dead and did not respawn within 5 s; CharacterAutoLoads is off, ...`). After that they give what the player has now, so a chunk that kills `me` can wait for `hum(me).Health <= 0` and then for another `char(me)`.
- The name of any ModuleScript is what `require` returns for it in the running game: `DataService.get(me).Coins`. Two modules of one name are an error with both paths. A service goes by its name too (`Players`, `Lighting`), and on a client `PlayerGui` and `LocalPlayer`.
- `stand(who, where)` puts a character on a part, model, attachment, position or CFrame, or beside a player or NPC, at the right height and with no speed, and watches until it rests. It returns `on` (what is under its feet), `at` and `touched`, and only when it happened `died`, `moved` (the game took it elsewhere), `falling` (nothing under it holds it, and why) or `gone` (the part was removed, such as a pickup). A player's camera turns to where the character then faces. After `moved` the reply names the lines of the project that place characters (`placesCharacters`).
- `dummy(where)` puts a copy of your character there to hit, in full health and without shield, scripts and tool, and returns it; on the server only.
- `crowd(count, act, perSecond)` gives the server the work of up to 100 more players until `crowd(0)`. `rbx l --server "return crowd(39)"` puts 39 characters in Workspace, `Crowd1` and on, that walk about as if their clients moved them. `act`, called with the number of the player and its character `perSecond` times a second for each, plays what they do: on a client what it would send, `rbx lc "return crowd(39, function() game.ReplicatedStorage.Shoot:FireServer(Vector3.zAxis) end, 5)"`, through the game's own handlers, on the server any call of the game.
  - All of it comes from the players there are: `Players:GetPlayers()` does not grow, and a limit the game sets for each player counts it as one. For loops over players, their data and what goes out to each client compare `perf --server` of `rbx play -r -p 1 --mode play` and `-p 3`; half of the difference is one player's.
- `change(what, act, seconds)` reads `what` (a function, a value object, or a table of them), runs `act` and returns `before`, `after` and `seconds` as soon as the value has changed and rests, for a table only the fields that changed. `note` says `unchanged for 5 s` when nothing did; `act` holds what the act returned or its error.
- `till(condition, seconds)` returns the condition's value and the seconds it took, or `false` and what it was at the end (10 s).
- `rec(thing, ...)` records from now on, across chunks: health, deaths and respawns of a player or NPC, attributes, value objects, `leaderstats`, children that come and go, what a remote or bindable receives, presses of a prompt, ClickDetector, button or tool, and the calls of a module with what they returned (`rec(Shop, "Buy")`, or `rec(Shop)` for all of its functions). `rec()` returns the lines with their times. It follows a respawned character and a replaced object of the same name. The next `rec(thing)` after a read starts over and puts recorded functions back.
  - The same event more than once in a moment is one line: `ClaimChest (Ann, Chest) 2 times at once, as from a handler connected 2 times`.
  - Animations of a player, NPC or rig: when each was played and at what speed, when each of its markers really came (`Slash marker "Hit" 0.15 s after it began, 0.3 s into the clip`), and which marker a stop cut off. The server knows an animation that a client plays by its ID only. Beside the target and the remote it is the whole blow on one clock: `rbx l --server "rec(me, workspace.Dummy, game.ReplicatedStorage.SwordHit)"`, the attack with `inp`, `rbx l --server "return rec()"`. `unheardMarkers` names markers that no script of the project listens to.
  - On a client `rec(me)` or `rec(workspace.CurrentCamera)` tells whom the camera follows, with `(removed)`, `(dead)` or `(falling)` behind the name, or `"nothing"`. For a player who watches another one: `rbx lc "rec(me)" 1`, `rbx play --leave -p 2`, `rbx lc "return rec()" 1`, then `rbx sc -p 1` for what they see. Take that picture without `--look-at`, which points the camera elsewhere and hides the fault.
  - A folder with NPCs, one NPC or `me.Character` is watched as units: how many came, died and vanished, how far each walked, and every fault once with its worst case and its places: fell, walked on the spot (and against what), stood inside something solid or on top of others, turned back and forth, stopped again and again on the way, floated or sank in, changed place at once, stood in one another. On a client (`lc`) also who walks with no animation playing. For minutes: `rec`, then `rbx wait 120s` or `rbx go` through the map, then `rec()`.
  - A vehicle, lift, platform, ragdoll or wall is measured as it moves (`rec(workspace.Car)`): top speed, the time from rest to half and to 90% of it, the way it needs to stop or how fast it still is long after the throttle was let go, the tightest circle when slow and near top speed, whether it goes straight with no steering, time in the air, how hard it came down and how soon it settled, how far a door or a fan turned, what it leaned, slid, tipped over or shook, joints pulled apart, the places a lift rested at, the pieces something broke into (what a joint still holds is one), and how far each rider slid on it or when it left them behind. First come the joints that cannot work. A character is measured each time it goes limp, a player as `rec(char(me))`. Record on the server, which also tells who simulates it while who drives, and on a client that only watches for whether it stutters there: `rbx l --server "rec(workspace.Car) workspace.Car.Seat:Sit(hum(me))"`, `rbx inp -p 1 kd W wait 8s kd D wait 5s ku D ku W wait 4s`, `rbx l --server "return rec()"`. Set a value in the running game (`rbx l --server "workspace.Car.Body.Spring.Damping = 400"`), measure again, and keep the good one with `rbx bs`.
- `restream(thing)` on a client (`lc`) takes the character so far away that a part or model streams out, and back, and says when it was `gone` and `back`. It takes 6 s and a place with StreamingEnabled that lets go of far things: before Play `rbx l --edit "workspace.StreamOutBehavior = Enum.StreamOutBehavior.Opportunistic"`, and `Default` again after the test. `rbx perf -p 1 --repeat 4 'restream(workspace.Chest)'` names in `scriptMemory` the handlers that are connected once more every time.
  - A function is read every frame: `rec("boss", function() return { phase = boss.Phase, state = boss.State } end, "gap", function() return (root(me).Position - dog:GetPivot().Position).Magnitude end)`. Each change is a line, a number that never rests one line with its lowest, highest and average, and many alike changes one line with their count. Positions, parts or models it returns are units, for a game that keeps them in tables: `function() local at = {} for _, e in Enemies.Active do at[e.Id] = Vector3.new(e.X, 3, e.Z) end return at end`.
- `fuzz(remote, ...)` on a client is the player who cheats: `...` is what an honest client sends. It sends no arguments, then the good ones with one of them wrong at a time (nil, NaN, infinities, huge and negative numbers, other types, long text), then 50 good calls at once, and returns how many it sent and what a RemoteFunction answered. What the server's handlers raised is under `stepErrors`; whether something was granted, ask the server.
- `server()` makes a game server inside an Edit chunk, for parties, teleports, matchmaking, receipts, badges, leaderboards, global events and locks: see below.
- `saved(who)` returns every key with the player's id or name that the game has read or written, as `Store/key`, from a Play started with `--saves copy`.
  In Edit of the published place it takes any player's name or id and reads their real saves, with no Open Cloud key: `rbx l --edit 'return saved("Ann")'` finds every key with that id in the stores the code names, also under spellings that only other players' keys have. Each has `now`, `savedAt` and `was`: by time, the fields that were different then.
  `rbx l --edit 'return saved("Ann", function(saves) local save = saves["Main/Player_7"] assert(save.Coins == 5) save.Coins = 500 end)'` repairs them; an error in the function writes nothing. It writes only the keys the function changed, refuses one that the game has saved since the read, and returns `before` and `after`, with a `note` when the last save is so new that the player may be in the game, whose server would overwrite the repair.

```powershell
rbx l --server "return stand(me, workspace.Lobby.Coin), change(function() return DataService.get(me).Coins end, function() Shop.Buy(me, 'Sword') end)"
rbx l --server "rec(me, Shop) stand(me, workspace.Map.Lava) task.wait(3) return rec()"
```

These report what the game did and throw only when they cannot run at all, so they need no `pcall` and no check around them.
A `return` with several values or fields keeps the good ones when one raises an error: `{"coins":40,"level":"error: attempt to index nil with 'Level'"}`. The run still counts as failed, here and in `--server`, `--client` and `--result` of a test or wait. An unknown child or property names the nearest ones there are, or what the instance holds, and an error about nil names the expression that was nil and what its module has instead.

## Several servers in one Edit chunk

Studio runs one server, so code that spans servers is tested in Edit. Each `server()` loads the game's modules apart from the others and all share memory stores, data stores, messages, purchases, badges and teleports that last for the chunk, start empty and ask Roblox for nothing, in a published place too:

```powershell
rbx l "local a, b = server(), server() local ann, bob = a.join('Ann', 1), b.join('Bob', 2) a.require('Queue').Add(ann) b.require('Queue').Add(bob) skip(61) return a.require('Queue').Pair(), a.calls"
rbx l "local a, b = server(), server() a.require('Shop') b.require('Shop') local ann = a.join('Ann', 1) a.lose.ProcessReceipt = 1 a.buy(ann, 123) a.crash() b.join('Ann', 1) task.wait(1) return b.require('Shop').Load(1), b.calls"
```

- `a.require(NAME)` is that server's module, `a.game` its `game` with `JobId`, `Players` and the services. `server{MaxPlayers=, PlaceId=, PrivateServerId=, run=}` sets what it differs in. `run=function(s) s.require('Match').start() end` starts it, and in the same way each server that a teleport opens for that place.
- `a.join(name, userId, joinData)` returns a player with attributes, `Kick` and `GetJoinData`, but no character; `a.leave(player)`; `a.close()` runs `BindToClose`; `a.crash()` ends the server without it: its loops stop, its open calls get no answer, and what it had read from a queue is back after the invisibility time.
- `skip(seconds)` moves the clock of the servers on, not that of your chunk: `os.time`, `os.date`, `os.clock`, `DateTime.now`, `GetServerTimeNow`, every expiration, and their `task.wait` and `task.delay`, which end in the next frame. `skip(86400) task.wait(1)` is the next day.
- `a.fail.SetAsync = 2` refuses the next two such calls before they write; `a.lose.SetAsync = 2` lets them write and loses the answer, an error for the caller too. Both take every call of data stores, memory stores, messages, teleports and badges by its name. `a.calls` counts them.
- `a.buy(player, productId)` runs the `ProcessReceipt` that a module has set there and returns whether the purchase is acknowledged. If not, the same receipt comes again with the player's next purchase and at their next join, on any server. `a.lose.ProcessReceipt = 1` is a crash between the grant and the acknowledgement.
- `TeleportService` takes players and their join data to the server with that reserved id, access code or `JobId`, otherwise to another public one of the place with room, and opens it if there is none. `server('Ann')` is the server that player is on now, nil on the way. `a.fail[ann] = 1` fails that player's next teleport: they stay, and `TeleportInitFailed` fires on `a` with the options for the retry, as it does for a full or ended server.
- Nobody has a badge at the start, and every badge id exists and is enabled.
- Every call takes 20 to 120 ms as if by network, so calls of two servers overlap: start them with `task.spawn` to find the race. Every server gets copies of its own of values and messages. Limits that raise an error on Roblox (1 KB a message, 32 KB a value, functions, instances and tables with mixed keys, an expiration that is missing) do so here; request budgets do not.

## Wait and measure

Wait for what cannot be set (loading, replication); a state the game reaches by its own flow, such as a round ending, is set directly instead (see [playtest](playtest.md)).
To wait for runtime state, use `rbx wait EXPR -t SECONDS` (returns the value; 60 s unless `-t` says otherwise, up to an hour), never a shell loop of `l` calls with sleeps; use `--shot` for a capture when the wait ends. Reserve `rbx wait 30s` (also `500ms`, `2m`) for a fixed sampling window.
`l` and `lc` stop a run after 10 s (`-t N` raises it, up to an hour); what it printed until then comes back with the error, so a long measurement prints each sample as it takes it, and the error names the line and the call it was still in (``on line 3, still in `workspace:WaitForChild("Shop")` ``). The default grows to cover `task.wait(N)` sleeps written into the code, and to 30 s for code that waits inside a loop.
`EXPR` is an expression or a chunk with its own `return` (`'local p = workspace:FindFirstChild("P"); return p ~= nil'`); a timeout prints `{"ok":false,"timedOut":true,"value":...}` and exits 1, so no shell `timeout` is needed.
A wait for a death that is just over ends at once: `Ann died 6 s ago and has respawned`. Its `error` names the part that does not hold, a missing child with where one is, an object that is not streamed in and what hides a GUI element; `screen` names the menu that is open.
`--result LUAU` (also on `play -s --until`) runs once after the condition holds, or when the wait ends without it (`readAt`), and returns `result` with tables intact, replacing a separate `l --server` read; it may run for what is left of `-t`.
A wait on a play runtime holds only that runtime; a wait in the Edit window polls in short slices and lets other commands run between them, so `rbx l --edit` can set what it waits for.
`co` filters (`--level`, `--grep` regex, `-F` for plain text) search the whole retained console before the `-n` limit and report `scanned` and `matched`, so `matched: 0` means nothing matched, not that the filter was ignored. A runner error from a module that failed to load lists the lines Studio logged during the run.
In Edit, each `l` run requires ModuleScripts fresh from their current source, so module tables don't persist between runs; don't clone a module to reload it (a clone has no Parent, so its `script.Parent` is nil). During Play, `l` and `lc` share the running game's `require` cache.

Return values instead of printing. Luau errors and timeouts print `error: MESSAGE` with the line of your chunk (`line 2`, or `probe.luau:2` with that line for `-f`) and exit nonzero; captured `print`/`warn` lines print first as `[level] message`, tables with their content, without entering Studio Output. An error in a thread the chunk started is an error of the run, with what it returned.
`co` reads game/Studio messages: a header line with `nextSeq` (continue with `--since-seq`), then one `[level] message` line per entry; `--output-mode json` keeps entry objects with `time`. An empty `co` result means there were none; don't re-read `LogService` with `l` or `lc`.
A stack naming `cloud_<id>` or `user_<name>` scripts comes from an installed Studio plugin, not the game.

Keep live queries bounded. Don't run nested descendant scans over saved data. Requests to different play runtimes (the server, each client) run concurrently; two requests to the same runtime run one after another, so a long `lc` on client 1 never holds up client 2. MCP calls for one place still run in the order sent.
During Play, what an `l` or `lc` chunk connects or schedules (`:Connect`, `task.delay`, `task.spawn`) stays alive for 120 s after the chunk returns: one call arms a listener that counts into `_G`, a later call reads the count (a `print` after the return is not captured). In Edit, and after an error or a timeout, a run's threads end with it.
To sample for longer or keep output, detach a runner: `rbx lc --detach NAME CODE PLAYER` returns as soon as the code first yields and keeps its threads alive (`--lifetime` seconds, default 600); record into the `state` table, act, then read it with `rbx lc --collect NAME PLAYER` (`--stop` removes it).
The result carries `state`, captured `output`, `done` and the final `results`. A Renium call takes about 30 ms inside the process; the rest of what you measure is your shell.

To time code, take `os.clock` around it in `lc` or `l --server`: a chunk's loop runs as in a game script and yields only after 0.2 s without a yield, which stops runaway loops. The answer then has a `warning` with the frames let through and their milliseconds; time less at once. Each turn of a loop costs about 3 ns more than in a game script.
Edit runs the same code several times slower, so its times say nothing about the game. For what limits the frame rate and the slowest scripts use `rbx perf -p 1 --seconds 5` ([performance](performance.md)).

For larger programs, pipe code to `rbx l -` or `rbx lc - PLAYER`, or run a file with `-f FILE`. In PowerShell, single-quote code and double an embedded apostrophe. Windows PowerShell 5.1 also drops double quotes inside an argument; Renium notices and runs nothing. There, put a backslash before each one (`'return game:GetService(\"Players\")'`), write Luau strings as `[[text]]` or pipe the code.

## Edit in Studio with Luau

Only for what no command covers (computed edits): `rbx l --edit 'LUAU'` applies as one undo step and returns the chunk's value, so return what verifies it; `rbx pl -s SERVICE` afterwards brings the result into the files. Inspect any `keptFiles` and `conflicts`.

## Stopped batches and long answers

Steps that check something and will run again belong in a kept check (`RENIUM/playtest.md`). For a cached long answer, run `rbx l --read-output FILE --offset 12000` or add `--grep TEXT` to filter lines before paging.

After a failed step only what could spread a broken state is held: later pushes, saves and publishes, and after a failed edit or push also a Play start. Reads, `l`, `lc`, input, `play -x`, captures and edits that only touch files still run. A failed lookup (`sr`, `sg`, `in`, `q`, `status`) or picture (`sc`, `rs`, `re`, `co`) holds nothing; a failed `ck` does. Between calls sent together for one place only a failed change holds them, and the held one names it.
A step whose arguments or Luau cannot run is refused before step 1 and counts as failed; the other steps run by the same rule.
The answer names the failed and the skipped steps, a long one at its very start. `{"resume":"TOKEN"}` runs the skipped ones, with `steps` the corrected ones too, each in its place: several failed steps take several corrected `steps`. A file read after the missing edit is named too (`step 3 read the files without that edit`), and the resume runs it again. When a Play start was skipped, the resume also repeats the runtime steps after it.
A long reply comes in pages: `{"more":"TOKEN"}` reads the next one, and the last eight pages can be read again.
MCP `timing:true` reports queue, worker acquisition and execution time. Overlapping calls, a Play start and runs of lookups do not trigger batching tips. An MCP update waits for the replacement CLI. The next command uses it. Reconnect only to refresh the MCP host and its advertised options.
