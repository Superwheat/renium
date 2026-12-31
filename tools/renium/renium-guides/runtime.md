# Live Luau and consoles

`l` and `lc` read and change the running game, `wait` waits for a state, `co` reads the console. Starting Play and saves are in [playtest](playtest.md). None of these tells what a player sees: for that take a picture ([capture-device](capture-device.md)).

## Run Luau

```powershell
rbx l "return workspace.Gravity"                       # the server during Play, else Edit
rbx l --server "return DataService.get(me).Coins"      # the Play server or an error; -p 2 makes `me` player 2
rbx l --edit "return workspace.Name"                   # Edit, also during Play
rbx lc "return hum(me).Health" 2                       # client 2 (a number or name; client 1 without it)
rbx lc --server 'DataService.get(me).Coins' 'ReplicatedStorage.Buy:FireServer("Sword")'   # server: 500 -> 400
rbx lc --times 3 "return ReplicatedStorage.Buy:InvokeServer('Dog')"                       # three at once, equal answers counted
rbx l -f probe.luau -a "Car 2" -a 5                    # a file and its arguments, which it reads with `local name, n = ...`; 5 is a number
```

- A run has a timeout of 10 s, more when the code itself sleeps or waits in a loop. `-t SECONDS` sets it, 3600 at most. What it printed until then comes back with the error.
- Long code goes in a file (`-f`) or below the command (`rbx l --server - <<'EOF'`, `rbx lc - 2 <<'EOF'`).
- Windows PowerShell 5.1 drops double quotes inside an argument. Write Luau strings there as `[[text]]` or pipe the code.
- During Play a chunk shares the game's `require` cache. In Edit each run loads modules fresh from their source, so keep nothing in them between runs, and clone no module to reload it.
- What Luau changes in Edit is one undo step in Studio and not yet in the files: `rbx pl -s SERVICE` brings it there.

## Return the answer, also a long one

Return values and tables as they are (one expression needs no `return`), without `print`, `tostring`, `string.format` or `JSONEncode`. Return the answer, such as a count or the three worst, not the data to find it in.

- Numbers print with 3 decimals. `--output-mode json` gives them exactly, with types. The last line on stdout is always the result: `note:` and `hint:` lines come before it, on stderr.
- An answer that is too long is cut: past 12,000 characters the start and the end print, with the file that has all of it. `rbx l --read-output FILE --grep TEXT` (or `--offset N`) reads that file, `-o FILE` writes the whole result to a file of yours, for a program to read: a returned string as it is, anything else as one line of JSON (numbers in full with `--output-mode json`). What the code printed is only in the answer.
- When one of several returned values raises an error the others still come back, and the run counts as failed.

## Names every chunk has

They work in `l`, `lc`, `wait` and all chunks of `play` and `test`, without `require`, `GetPlayers` or `WaitForChild`. Your own locals win.

- `me` is the client's own player, on the server the first one or the one `-p` names. `p1`, `p2` and so on are the players by the number `-p` takes.
- `char(p)`, `root(p)`, `hum(p)` give the character, its root part and Humanoid, of `me` without an argument. The first use waits for a respawn.
- The name of a ModuleScript is what `require` returns for it: `DataService.get(me).Coins`. Services go by name too, and on a client `PlayerGui` and `LocalPlayer`. A name that two modules have ends the chunk: `require` the one you mean by its path. `rbx ck -- l '...'` tells such mistakes without Studio.

In Edit there are only the modules, the services, `change`, `till`, `saved`, `server` and `skip`.

## Act and check in one chunk

```powershell
rbx l --server "return stand(me, workspace.Lobby.Coin), change(function() return DataService.get(me).Coins end, function() Shop.Buy(me, 'Sword') end)"
```

- `stand(who, where)` puts a character on a part, model, position or CFrame, or beside a player or NPC, and turns the player's camera to where it faces. It returns `on`, `at`, `touched`, and only when it happened `died`, `moved` (the game took it elsewhere), `falling` or `gone` (the part was removed, such as a pickup). When the chunk does not return that, a `note` tells it.
- `change(what, act, seconds)` reads `what` (a function, a value object or a table of them), runs `act`, and returns `before`, `after` and `seconds` once the value has changed and rests. Without a change it ends after 5 s.
- `till(condition, seconds)` returns the condition's value and the seconds it took, or `false` and the last value (10 s).
- `dummy(where)` puts a copy of your character there to hit, without shield, scripts and tool. Server only.

These need no `pcall` and no check around them.

## Record what happened: `rec`

```powershell
rbx l --server "rec(me, Shop, workspace.Dummy, ReplicatedStorage.SwordHit)"
rbx inp -p 1 click 640,300
rbx l --server "return rec()"
```

`rec(thing, ...)` records from now on, across calls, and `rec()` returns the lines with their times. The next `rec(thing)` after that starts over.

- A player, NPC or rig: health, deaths, respawns, attributes, `leaderstats`, children, and each animation with its speed and the moment every marker came. `unheardMarkers` names markers no script listens to. For an animation a client plays the server knows only the ID.
- A module: the calls of its functions with what they returned, all of them (`rec(Shop)`) or one (`rec(Shop, "Buy")`).
- A RemoteEvent, bindable, prompt, ClickDetector, button or tool: what it receives and its presses. For a RemoteFunction record the module function it calls. `2 times at once` means the handler is connected twice.
- A function: `rec("boss", function() return { phase = boss.Phase, gap = (root(me).Position - boss.Root.Position).Magnitude } end)` tells how any value went. Positions, parts or models it returns are watched as units, for games that keep their enemies in tables.
- A folder of NPCs, one NPC or a player: how many came, died and vanished, how far each walked, and where one got stuck, fell, stood in a wall, turned back and forth, floated or jumped in place. On a client also who walks without an animation. For minutes: `rec`, then `rbx wait 120s` or `rbx go` through the map, then `rec()`.
- A vehicle, lift, platform, door or ragdoll: `rec(workspace.Car)` on the server gives top speed, acceleration, stopping distance, turning circles, time in the air, landing, whether it tipped or shook, where a lift rested, what broke off, how riders slid, and first the joints that cannot work. Drive it with `rbx inp -p 1 kd W wait 8s kd D wait 5s ku D ku W wait 4s`. On a client that only watches it tells whether it stutters. `rec(workspace)` or a folder measures each model with constraints in it, beside its NPCs. A player's ragdoll is `rec(char(me))`. Try a value in the running game, measure again, and write the good one with `rbx bs`.
- The camera: on a client `rec(me)` tells whom it follows, for spectating also when that player leaves or dies. Look at it with `rbx sc -p 1` without `--look-at`.

## Many players, a cheating client, streaming

- `crowd(count, act, perSecond)` gives the server the work of up to 100 more players until `crowd(0)`. On the server `rbx l --server "return crowd(39)"` adds 39 walking characters, `Crowd1` and on. On a client `rbx lc "return crowd(39, function() ReplicatedStorage.Shoot:FireServer(Vector3.zAxis) end, 5)"` sends what they would send, 5 times a second each. `Players:GetPlayers()` does not grow, and a limit per player counts all of it as one. To see what loops over players cost, compare `perf --server` in a Play with one and with three players: half of the difference is one player's.
- `fuzz(remote, ...)` on a client takes the arguments an honest client sends. It sends none, each kind of wrong one in turn, then 50 good calls at once. Errors of the handlers follow the answer. Read on the server whether something was granted.
- `restream(thing)` on a client walks so far away that a part or model streams out, and comes back. Before that Play run `rbx l --edit "workspace.StreamOutBehavior = Enum.StreamOutBehavior.Opportunistic"`, and set `Default` again after it. `rbx perf -p 1 --repeat 4 'restream(workspace.Chest)'` names handlers that are connected once more every time.

## Read or repair a player's saves: `saved`

```powershell
rbx l --server "return saved(me)"                      # in a Play with --saves copy
rbx l --edit 'return saved("Ann")'                     # the real saves of any player, by name or id, in the published place
rbx l --edit 'return saved("Ann", function(saves) local save = saves["Main/Player_7"] assert(save.Coins == 5) save.Coins = 500 end)'
```

In Edit each key comes as `Store/key` with `now`, `savedAt` and `was` (by time, the fields that were different). The function writes only the keys it changes, and nothing when it raises an error or the game has saved the key since. A `note` says when the player may still be in the game, whose server would overwrite the repair. Ask the user before you write.

## Several servers in one Edit chunk

Studio plays one server, so parties, teleports, matchmaking, receipts, global events, leaderboards and session locks are tested in Edit. Each `server()` loads the game's modules for itself, and all share data stores, memory stores, messages, purchases, badges and teleports that start empty, last for the chunk and never reach Roblox.

```powershell
rbx l "local a, b = server(), server() local ann, bob = a.join('Ann', 1), b.join('Bob', 2) a.require('Queue').Add(ann) b.require('Queue').Add(bob) skip(61) return a.require('Queue').Pair(), a.calls"
rbx l "local a, b = server(), server() a.require('Shop') b.require('Shop') local ann = a.join('Ann', 1) a.lose.ProcessReceipt = 1 a.buy(ann, 123) a.crash() b.join('Ann', 1) task.wait(1) return b.require('Shop').Load(1), b.calls"
```

- `a.require(NAME)` is that server's module, `a.game` its `game`. `server{MaxPlayers=, PlaceId=, PrivateServerId=, run=}` sets what differs. `run=function(s) s.require('Match').start() end` starts it, and also each server a teleport opens for that place.
- `a.join(name, userId, joinData)` returns a player without a character, into which the modules can put `leaderstats`. What they send with `FireClient` goes nowhere. `a.leave(player)` lets them go, `a.close()` runs `BindToClose`, `a.crash()` ends the server without it.
- `skip(seconds)` moves the servers' clock on, with expirations and their `task.wait` and `task.delay`. `skip(86400) task.wait(1)` is the next day.
- `a.fail.SetAsync = 2` refuses the next two such calls. `a.lose.SetAsync = 2` lets them write and loses the answer. Both take every call of data stores, memory stores, messages, teleports and badges. `a.calls` counts them.
- `a.buy(player, productId)` runs the `ProcessReceipt` a module set and returns whether it was acknowledged. If not, the receipt comes again at the player's next purchase or join on any server. `a.lose.ProcessReceipt = 1` crashes between grant and acknowledgement.
- `TeleportService` moves players with their join data and opens the target server when there is none. `server('Ann')` is the server the player is on now. `a.fail[ann] = 1` fails that player's next teleport, and `TeleportInitFailed` fires on `a`.
- Calls take 20 to 120 ms, so start those of two servers with `task.spawn` to find a race. Size limits raise errors as on Roblox, request budgets do not.
- Nobody has a badge at the start, and every badge id exists.

## Wait for a state

```powershell
rbx wait 'RoundService.State == "Playing"' --result RoundService.Players -t 30    # server
rbx wait -p 1 'Main.Shop and me@Coins>=50' --read Main.Shop.Title.Text --shot     # what client 1 shows
rbx wait 30s
```

- The condition is a Luau expression, a chunk with its own `return`, or paths on a client's screen ([input](input.md) has their forms). `--server` never reads it as a path.
- `-t` is 60 s by default, 3600 at most. It takes the place of a loop of `l` calls.
- `--result`, `--read` and `--shot` run once, when it holds or the time is up (`readAt`).
- It goes on through errors, since a script may still create what is missing. `--strict` ends at the first one, `--tolerant` at none.
- Calls to different clients and the server run at the same time, those to the same one after each other. A wait in Edit lets other commands in between.

## Read the console

```powershell
rbx co --server --level error -n 20
rbx co -p 1 --grep "round|tag"
rbx co --all --level error
```

Filters search the whole kept console before `-n` (50) cuts it. `--grep` is a regex, `-F` makes it plain text, and `--since-seq N` goes on from the `nextSeq` of an earlier reply. You need it seldom: new errors of both sides follow the answer of every command that touches the Play, once with stack and line of source, and in short when they have come ten times as often. Each agent in a shared Play hears all of them, and `your FILE` or `of another agent` tells whose chunk raised one. A stack that names `cloud_ID` or `user_NAME` comes from a Studio plugin, not from the game.

## Listeners, background loops and long samples

What a chunk connects or schedules in Play goes on for 120 s after it returns and then stops, connections too, so one call can count into `_G` and a later one read it. An `[ended]` line after your next command says when that time is over. What it prints after the return is in the console (`rbx co`). In Edit, and after an error, it ends with the chunk. For longer:

```powershell
rbx lc --detach probe "state.n = 0 while true do state.n += 1 task.wait(1) end" 1    # --lifetime SECONDS, 600 by default
rbx lc --collect probe 1 --stop
```

It returns as soon as the code first yields. `--collect` gives `state`, what it printed and `done`, and `--stop` also ends it.

A function kept in `shared` can be called by later chunks as long as Play runs. Define it again after a module changes.

## Time a piece of code

Take `os.clock` around it in `lc` or `l --server`. A loop runs as in a game script and yields after 0.2 s, which a `warning` tells: time less at once then. Edit runs the same code several times slower, so its times say nothing about the game. What limits the frame rate is in [performance](performance.md).

## When a step of a batch fails

A failed `ck` also holds later pushes, saves and publishes; a failed lookup or picture does not. After a `wait`, `go` or start that failed, the steps that act in that Play or measure it are held until a new start, because they would test another state than you meant. Pictures, `ui`, `co` and `play -x` still run. The answer has the `resume` token and says which step to send again; the token alone runs the skipped ones. The last eight pages of a long reply can be read again with their `more` token. `timing:true` reports the time per step.
