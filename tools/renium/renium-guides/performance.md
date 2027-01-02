# Performance: frame rate, memory, traffic

These commands answer by name and path, let variants take turns so that noise falls out, and keep Studio drawing at full speed behind other windows. Look here before you write a script that measures:

| Question | Command |
|---|---|
| What limits the frame rate, which script is slow, what makes the spikes | `rbx perf -p 1 --seconds 5`, the server with `--server` |
| What did the worst frames do, without Studio's own work | `rbx perf analyze FILE --worst game` |
| What did a scope, script or label take in every frame, or in one moment | `rbx perf analyze FILE --scope NAME --each frame`, `--during 2..4.5` ([profiler](performance-profiler.md)) |
| What does the name of a scope mean | `rbx perf means updatePerform` |
| What does each model, look, light, shadow and effect in view cost | `rbx perf scene -p 1` |
| What does every single thing cost, with its scripts, or only a few | `rbx perf scene -p 1 --all`, `rbx perf scene -p 1 Workspace.Map Workspace.Lamp` |
| What do moving and changing things make others cost, which lamps draw their shadows again | `rbx perf changing -p 1` |
| Which things make lamps draw their shadows again in one moment, such as an event | `rbx perf changing -p 1 --since LUAU` |
| What does it cost at the size of a player's screen | `rbx perf -p 1 --seconds 5 --size 1440p` |
| Which of these things costs most, is it faster without them | `rbx perf -p 1 --variant all '' --variant 'no rain' LUAU` |
| What does an explosion or an opened menu cost | `rbx perf -p 1 --seconds 20 --since LUAU --every 5` |
| Is the new explosion faster than the old one | `rbx perf -p 1 --since LUAU --a LUAU --b LUAU` |
| Which textures, meshes and sounds fill the memory | `rbx perf assets -p 1` |
| What leaks | `rbx perf -p 1 --repeat 300 LUAU`, `rbx perf heap --server`, `rbx sg --unkept` |
| What fills the connection | `rbx perf network -p 1` |
| Which of two builds is faster | `rbx play -r --random 7 --with ../old` starts the other one, `rbx perf compare A B A B` compares their recordings |

## What is slow and limits the frame rate: `rbx perf --seconds`

```powershell
rbx perf -p 1 --seconds 5              # a client
rbx perf --server --seconds 5          # the server
rbx perf start -p 1 --seconds 60       # returns at once: act, then
rbx perf stop -p 1                     # the same answer
```

`perf stop` is an error when nothing has started to record since the last one; `--capture ID` gives that recording's answer again. `perf` never starts Play, and without `--seconds` it only reads the counters of the moment. The answer has the largest first, in ms per frame:

- `limit` says in a sentence whether the CPU, the GPU or a frame cap sets the rate. Judge work by the CPU and GPU times it names, not by `fps`, which stays the same until the frame is full.
- `overBudget` is the share of frames that need more than `--budget MS` (16.7). `slowestFrames` says what took `longer` in the spikes, without what Studio and Renium did in them. A frame that one of those made long, a chunk of yours included, is under `notTheGames`. `leftOut` counts frames too full to record, so a spike can be among them.
- `splitMs` divides the frame and adds up to it. `scopes` overlap and do not. `studio` (its own windows) and `renium` are not the game's: `rbx perf analyze CAPTURE --worst game` ranks the frames without them.
- `scripts` is exact per script and per `debug.profilebegin("NAME")` label. Its `functions` are sampled once a millisecond, so one of 0.05 ms needs `--seconds 20` or a label. What a module does counts for the script that called it, and once more in a line of its own that ends in `(sampled)`.
- `workMs` with `--server` is how long the server worked in a heartbeat. A live one has 16.67 ms.
- `memoryMb` and `gpuMs` belong to the whole Studio process, `luauMb` to the side you chose.
- `errors` are those of the game since this Play began. A game that an error stopped at its start measures as a fast one.
- `others` names the programs that took much of the processors or the graphics card meanwhile. A slow frame can be theirs: measure again without them, or compare variants, which they slow down alike. Type checks, offline tests, `cmp`, `rf` and `analyze` that Renium runs for other agents need no such care: they keep to an eighth of the processors until the measurement ends, and take that much longer.
- `processors` names those that Studio was held on. Where the processors of a computer fall into groups with a cache each, Studio runs faster or slower on one than on another, and the system moves it as it likes, so one scene can measure far apart within minutes. `perf` and chunks that time frames hold it on one group with 12 or more, the one with the largest cache that the system has awake, and let it go afterwards. Compare only numbers of the same group. On a Mac nothing can hold it: `efficiencyCores` says when much of its work ran on the slow ones.
- `recorder` says when starting, ending and reading the recording (`perf stop`) held frames up, by `workspace:GetServerTimeNow()`. They are not in this answer, but in what the game or a chunk of yours times itself meanwhile: leave them out there.
- `memory` says how much memory of the computer is free and what Studio holds of it, as `rbx status` does. When it runs out, Studio or a test can end at any moment. Renium says so beside the answer of any command, while a long one still runs, and before a Play or a Studio starts: `[memory] Only 1.4 of 32 GB of memory are free`, with the programs that hold most and the one that grew most. End what is yours, or tell the user which program it is. Studio keeps part of what each Play took: `rbx ro` opens it anew. When a Studio is gone that Renium did not close, the next command says how much was free just before.
- `capture` is the recording for [`perf analyze`](performance-profiler.md): the worst frames with their contents, a scope in every frame, the moment an effect played, what a name means. `--out FILE` keeps it.

Compare two runs only at the same picture size and render quality (`viewport`), and change the quality only when the task names one. The window of a test is smaller than a player's screen, so the graphics card has less to do in it: `--size 1440p` (1080p, 4k, `1920x1200`) has the view drawn in that size while it is measured, also with `start`, `scene` and `changing`. On a Mac with a Retina screen `viewport` tells Studio's size and the pixels: `1280x720 drawn in 2560x1440 pixels`. To look around at that size, `rbx dev set 1440p` keeps it until `dev set off`; on a Retina screen that draws two pixels for each point, four times as many as the player has, so take `gpuMs` with `--size` there. On a Mac compare `gpuMs` only at the same frame rate, since its GPU slows down when it has little to do.

Ordinary Play runs server, client and Edit in one process, and all three work in each frame of the player. So its FPS are lower than a player's (`ordinaryPlay` says so): good for comparing one change with another, not for telling how fast the game is. For that, and for the server alone, use `rbx play -r -p 1 --mode play`, with `crowd(39)` ([live Luau](runtime.md)) for the work of 40 players on the server. A recording holds about half a minute of a large game; `note` says when it was longer.

How the game plays on a weak phone, its join included: `rbx play -s --pf galaxy-a14` ([slow computers](performance-profiler.md)).

## Unfocused windows: `held` and `rbx fps`

Studio draws one frame in four in a window nobody focuses. `perf`, recordings, `inp --profile` and chunks that time `RenderStepped` or `Heartbeat` lift that while they measure. A reply with `held` measured such a window all the same: do what it says and take none of its numbers.

- `rbx fps unlock` keeps the full rate also while nothing measures (`-p 1`, `--server`, `--global` for every window now and later). The window must not be minimized. Leave it on when you are done: `rbx fps default` puts Studio's behavior back for everyone who works with it, so only the user asks for that.
- `rbx fps 60 -p 1` draws no more frames a second than that, as a 60 Hz display or a slow device does, and the scripts that run each frame run as rarely. Any number from 5 to 500. In an ordinary Play the server shares it. It ends with the test, or with `rbx fps default -p 1`.

## Studio without a window

[There](advanced.md) nothing holds the frame rate back. With a graphics card `perf` has Studio draw at 1920x1080 while it measures, and answers as usual. On a computer without one it measures without drawing: scripts, physics, animation, the server, memory and traffic are right, the counters of drawing are left out, and `scene` counts draw calls and triangles but no times. How fast a player's computer draws can only be measured with a graphics card.

## Is it faster: `--variant`, `--a` and `--b`

```powershell
rbx perf -p 1 --variant all '' --variant 'no shadows' 'local l = game.Lighting l.GlobalShadows = false return function() l.GlobalShadows = true end' --variant 'no rain' 'workspace.Rain.Enabled = false return function() workspace.Rain.Enabled = true end'
rbx perf -p 1 --seconds 20 --a 'game.Lighting.GlobalShadows = true' --b 'game.Lighting.GlobalShadows = false'
rbx perf compare a1.gprx b1.gprx a2.gprx b2.gprx
```

- `--variant NAME LUAU`, once for each, switches the running game to a variant. They take turns in one recording, and the first stays at the end. This finds what costs most in one call: switch one thing off in each variant.
- A variant either sets everything that the others change, or returns a function that undoes it before the next one begins. What it connects ends then by itself.
- Each variant has a line with its CPU and GPU time in the middle and what its slow frames need (`p95`), each beside the first variant with the noise (±), and its draw calls and triangles. Below it stand the scopes and scripts that took more or less. Draw calls that differ where they should not mean that something else was in view.
- `--a` and `--b` do the same for two and have more numbers. `answer` names the winner by its slow frames (p95) and frames over budget, then CPU and GPU apart, or says that no difference can be measured. `changed` names the scopes.
- Two builds that cannot be switched are recorded in turns, A B A B, each with `--out`, and compared in that order. `rbx play -r --random 7` starts the project and `rbx play -r --random 7 --with ../old` the other build, both with the same random numbers and neither put into the project ([Play](playtest.md)). One of each cannot tell a change from noise: even on the same processors with nothing beside it, single measurements of the same scene differ.

## What something costs after it began: `--since`

```powershell
rbx perf -p 1 --seconds 20 --since 'require(Effects).explode()' --every 5   # runs it every 5 s
rbx perf start -p 1 --seconds 15 --since 'return game.ReplicatedStorage.Exploded.OnClientEvent'
rbx l --server 'require(Bombs).explode()'                                   # or a click, or a wait
rbx perf stop -p 1
```

- `since` has a line for the frames before, and one for each half second after it (`--step`, `--top` of them): the middle, slow and longest frame, CPU, GPU, draw calls and triangles, with what took longer than before below it. An average over the whole time hides a peak of 0.2 s.
- With `--a` and `--b`, or `--variant`, it compares them over the event, such as a wave that comes once in 20 s: each run of it belongs to one of them, in turns, and has a recording of its own. Six runs with each are the default, `--every` says how many seconds of each are measured (5). The answer has the FPS of both and their difference, with its noise, or says `no difference shown`.
- The time begins when the Luau is done, or each time the event fires that it returns. Several times are put together, which tells a peak of the effect from a chance one. `sinceEvent` in `slowestFrames` is the time of each.

## MicroProfiler captures from a phone or a live server

Only a capture from the device itself proves its frame rate. `analyze` and `compare` read the `.x.html` it saves. The user has to take it:

- Phone: turn on MicroProfiler in the game's Settings, open the address it shows (`IP:1338/256`) in a browser on a computer in the same network, and save the file there.
- Live server: join a game they can edit, open the Developer Console (Ctrl+F9), MicroProfiler, Server, and record. The file is in Roblox's `logs` folder.

## What costs drawing, physics, memory and traffic

```powershell
rbx perf scene -p 1                    # GPU and CPU ms of each model, look, light and effect in view
rbx perf scene -p 1 --all              # the same of every single thing, with its scripts
rbx perf changing -p 1                 # what each thing that moves or changes makes the others cost
rbx perf assets -p 1                   # textures, meshes, sounds and animations in memory, with who uses them
rbx perf network -p 1                  # remotes and replicated changes by name, KB each way, pings
```

They disturb the game for a moment, so measure no frame times meanwhile.

- `scene`: stand where the game is slow. It hides one thing after the other and compares the frames with those right before and after, without a recording, whose own work would count. In 15 s (`--seconds`) it finds the models, looks and kinds that take most and puts the others together. `not timed` stands at those that take less than the ten largest (`--top`): name one as a path to time it. `scripts` is what each script takes of a frame meanwhile. Things overlap, so the lines do not add up. `physics` (alone with `--server`) lists the moving assemblies and the characters.
- Every single thing: `scene -p 1 --all` takes the whole view apart. `scene -p 1 Workspace.Map` does that with one place, several paths measure just those, and `-` reads them from stdin, one a line. It goes on until every number is sure, some seconds for a thing and longer while other programs work; `--seconds` sets the time instead, shorter or for surer numbers. The list is saved while it grows (`file`): `--resume FILE` goes on after an interruption. `--top` sets how many lines the answer has; the file has all. What a thing makes others cost by moving is not in its line, `changing` tells that.
- 99 of 100 times the real cost is within the ±. `under 0.05 ms` means that it cannot be told from nothing. `check` is the same measurement with nothing hidden. On a Mac the graphics chip changes its own speed all the time, so its GPU times need more turns: give `--seconds` or go by `changing`, whose looks are longer; CPU times and counts are as sure as elsewhere.
- `changing`: names what moves or changes by itself, how often, which lamps draw their shadows again for it, and what a frame takes more when of all these only that one changes. `still` is the view with all of them hidden and kept still. `alsoChanging` cannot be hidden, such as the time of day.
- `changing --since LUAU`: the same question for one moment, without hiding anything. The Luau starts the event, or returns the one it waits for (`return game.ReplicatedStorage.Exploded.OnClientEvent`, then fire it within a minute, before this from `rbx l --server --detach`). For each half second (`--step`) of the 10 s after it (`--seconds`) it tells the draw calls of shadows, how many sides of lamps are drawn again, and which things do that, with what each does alone. Several things often reach the same lamps, and then stopping one of them gains nothing: `stopInThisOrder` has the shortest way down, with the draw calls left after each step. They are estimates that count every side alike and can be a third off, so prove the end of it with `--variant`.
- Why a small fan can cost more than its room: the engine draws the parts whose middles are in one block of 128x64x128 studs together. Any change of one of them (place, size, color, transparency, a decal or a mesh on it, that it comes or goes, even while invisible or without `CastShadow`) makes every lamp with `Shadows` draw them again whose `Range` reaches the box around all parts of that block, however far the changed one is. Each side of a lamp counts by itself: a PointLight has six, a SpotLight one. The sun does the same where the block throws a shadow into the view. One such part is enough, so stop all of them or none is gained. A Model with a Humanoid, a mesh with bones and a part longer than 192 studs (96 high) are drawn by themselves and wake only what their own box reaches: a Humanoid with `EvaluateStateMachine`, `RequiresNeck` and `BreakJointsOnDeath` off in the Model of the fan does it. Text on a `SurfaceGui`, particles, beams, highlights, attributes and `CanCollide` wake none.
- `assets`: a mesh or picture uploaded twice has two IDs and is loaded twice. Meshes of the same size are listed together, two uploads of one picture are not found. `made` lists EditableImages (4 bytes a pixel) and EditableMeshes, `refused` the calls for which a client had no budget left.
- `network` counts for 5 s (`--seconds`). `engine` is what the connection really carried, under `server` for all players together. A cheating player can read all that `toClient` lists. Studio's server runs at up to 240 frames a second, so what goes out every frame goes out less often live; the reply gives the factor. RemoteFunctions are not counted.

## Memory leaks: what grows

```powershell
rbx perf -p 1 --repeat 300 'require(Shop).open()'     # --server runs it there
rbx perf heap --server                                # what stays in memory and which script holds it
```

- `--repeat N LUAU` runs the suspected call N times (2 to 2000), one a frame, and lists what grew with every run on client and server. Use the game's own call, not a copy of it. `grewUnevenly` is what grew in one half only, such as a pool that fills up once: more runs tell.
- `perf heap` takes a snapshot in Play. `unparentedInstanceReferences` are Instances that are gone from the game while Luau still holds them, with `heldBy` leading to the script: departed players, finished rounds. When one call cannot cause the leak, take one before and one after it and compare.
- `Stats.InstanceCount` of a test server grows by about 300 for every client that joins and leaves. That is Studio's own and no leak.

## Make a map cheaper

`rbx f Workspace is:BasePart --count-by CanTouch,CastShadow,MeshId,Parent.Name -l 10` tells what a map is made of. Change all of it at once and prove the look with `rbx sc --same-as` ([capture-device](capture-device.md)).

- Joints between anchored parts hold nothing but cost server and clients an instance each: `rbx br Workspace --where 'is:Weld Part0.Anchored=true Part1.Anchored=true' --push`, also for WeldConstraint and Motor6D. First check with `rbx sg -E 'Weld|Joint|Anchored = false'` that no script lets these parts fall.
- `CanTouch` and `CanQuery` cost where characters move through many parts. `rbx sg Touched` and `rbx sg -E 'Raycast|GetPartBounds'` tell which parts need them. For the rest: `rbx bs Workspace Map --where 'is:BasePart' -p CanTouch=false --push`.
- A table for each of 200,000 records takes 1 KB each. One array per value (`positions[id]`, `kinds[id]`) takes a seventh of that.
