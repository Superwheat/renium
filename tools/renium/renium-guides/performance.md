# Performance: lag spikes, replication and resource limits

## Access and targeting

Performance diagnostics need no protected-property mode or per-property approval.

Select the intended place and Edit/server/client runtime. Reuse existing sessions; profiling is not a reason to start Play when the data needed is already captured. Keep raw captures tied to their runtime, build and timestamps. Report measured frame times and supporting scopes, not guessed causes or sums of overlapping work.
Frame times of two runs compare only at the same picture size and render quality, which `rbx perf` names as `viewport`. Change the quality (`rbx gfx`) only when the task names a level, and `rbx gfx restore` afterwards.

## Frame rate of an unfocused Studio

Studio draws one frame in four while its window is not the active one (240 FPS becomes 60). Scripts, physics and `Heartbeat` keep their rate, so times measured there leave out most of the drawing and `RenderStepped` comes a quarter as often.
On Windows, whatever times frames lifts that hold from the window it measures and puts it back afterwards: `rbx perf --seconds` and `start`, `perf scene`, `inp --profile`, recordings, and a chunk of `l`, `lc`, `wait` or `test` that uses `RenderStepped`, `Heartbeat` or another frame signal with a clock or a count. On macOS nothing lifts it, but a window nobody has clicked since Studio opened is not held. `perf --server` cannot tell a held window there: measure with `-p 1`. A reply with `held` comes from a window that was held all the same and says what to do; do not take its numbers for the game's.
`rbx fps unlock` (Windows) keeps the hold off for the selected Studio process, also while nothing measures: an unfocused or covered Edit, Play solo or local-test window renders at the rate it has when focused. Studio's frame cap stays, and a focused window is unchanged. `rbx fps default` restores Studio's behaviour and removes Renium's hook; `rbx fps status` reads mode, focus and throttle state. Target a test process with `--player 1`, `--server` or `--pid PID`. Keep the window restored, not minimized.

`--global` keeps the mode as a user setting for every Studio window and Play process, now and later, without a project or connection: `rbx fps unlock|default|status --global`. The same setting is **Renium: Studio FPS Mode** in the editor and `rbx cfg set studioFpsMode unlock --scope user` (`default`, `unlock`; project overrides are rejected).
A command for one window overrides the global mode until the next global change. No Studio file is changed; if the controlling Renium process exits, the hold returns within 5 seconds.

## Measure frames, scripts and memory

```powershell
rbx perf -p 1 --seconds 5        # a client; --server the play server; neither: Edit
rbx perf start -p 1 --seconds 60 # returns at once; act, then
rbx perf stop -p 1               # ends it and gives the same answer
rbx perf -p 1                    # the counters of this moment, no frame times
rbx perf scene -p 1              # milliseconds of each thing in view, and what physics moves
rbx perf assets -p 1             # textures, meshes, sounds and animations in memory, by asset
rbx perf network -p 1            # remotes and replicated changes by name, KB each way, pings
rbx perf -p 1 --repeat 300 'LUAU' # what every run of this leaves behind
```

`--seconds` (0.1 to 120) records every frame with Roblox's MicroProfiler, with no window open, and answers with the largest first. All times are milliseconds per frame:

- `limit`: what sets the frame rate, in a sentence: the CPU, the GPU, a frame cap and the display, or Studio's hold on the window (`held`, above). Behind a cap it says the rates the CPU's and the GPU's own time would allow, so a measurement needs no cap lifted: judge work by those times, not by `fps`. `overBudget` is the share of frames whose own work on the CPU or the GPU is longer than `--budget MS`, 16.7 by default.
- `workMs` (`--server`): how long the server worked in a heartbeat. The interval between heartbeats, `frameMs`, stays the same until the work fills it.
- `splitMs`: the frame divided into `scripts`, `luauGc`, `physics`, `render`, `network`, `sound`, `studio` (its own windows and tools), `other` and `waiting`; the parts add up to `frameMs.mean`. Work on several threads at one moment counts once. `gpuMs` is the GPU's time of the same frames, beside them.
- `viewport`: the size of the picture, with the render quality when it is not automatic.
- `slowestFrames`: the split of the longest and what took `longer` in them than usual, with its callers.
- `scopes`: the longest engine scopes under their callers, by thread (`main`, `workers` together). A job with its two names in brackets is what none of its scopes explains.
- `leftOut`: frames in which more happened than the recorder keeps of a frame. No other number counts them, so a spike can be among them.
- `scripts` (Play): each script's time and allocations, exact, with the engine calls it makes, its `debug.profilebegin` labels in quotes, and `functions` as `name:line ms`. Functions come from Roblox's script profiler, which looks once a millisecond: a function of 0.05 ms needs `--seconds 20`, or a label, which is exact.
- `parallel`: what ran in Parallel Luau, by script and by label, as `Crowd: up to 4 at once, 3.1 ms for 12 ms of work, 2 ms serial`: how long it kept the frame, the work of all workers, and what came after `task.synchronize` or outside.
- `network`: kilobytes a second received and sent, by kind (remotes, properties, physics and others). `pingMs`: the player's ping, with `--server` every player's.
- `render`: draw calls, triangles and instances by pass. `memoryMb`: the largest CPU and GPU memory categories of the Studio process, where each settled and, if higher, its `peak`; `studioReports` is Studio's own total, which holds more than the categories name. `luauMb` is the Luau memory of the chosen side alone.

The recording costs about 0.05 ms of a frame and stays in memory until it ends. A solo Play runs server, client and Edit in one process, so a recording holds all of them; scripts this side's profile does not name (the other side's, Roblox's, plugins') are summed in one line, and `perf analyze FILE --scope NAME` shows one of them. `--server` there gives only what is surely the server's: its scripts, its heartbeat's rate, its counters. `rbx play -r -p 1 --mode play` gives the server a process of its own, and `limit` then says how long it works of the 16.67 ms a live one has; the drawing of its window is not counted.
A Mac's GPU runs slower when it has little to do, so its `gpuMs` is comparable only at the same frame rate.
`capture` is the saved recording, for `analyze` and `compare` ([MicroProfiler](performance-profiler.md)). Without `--out FILE` it stays out of the project and Renium removes it later; name a file only when the user should have it.
`stop` ends the latest recording of its runtime, so `perf start -p 1 --seconds 60`, `inp ...`, `perf stop -p 1` fit in one batch. The recorder holds 128 MB, about half a minute of a large game at 60 frames a second; a longer recording keeps its first part, and a `note` says how much. These commands never start Play, and nothing is recorded while none runs.

To time a piece of code, use `os.clock` in `rbx lc` or `rbx l --server` (see [runtime](runtime.md)). To see what a lag does to the game, a `Heartbeat` handler connected by a chunk holds the frame as a game script does.

## Is it faster

```powershell
rbx perf -p 1 --seconds 20 --a 'game.Lighting.GlobalShadows = true' --b 'game.Lighting.GlobalShadows = false'
rbx perf compare a1.gprx b1.gprx a2.gprx b2.gprx
```

`--a` and `--b` are Luau that switches the running game to one variant and to the other. They take turns while one recording runs, and A stays at the end; each must be able to follow the other. What a variant connects in Play ends when the other one begins, and the frames of a switch do not count.
`answer` begins with who wins: the one whose slow frames (p95) need less and of whose frames fewer need more than `--budget MS` (16.7), so a shorter median with spikes loses. After it come CPU and GPU apart, "B takes 0.6 ms less per frame, 6.5 instead of 7.1" or "no difference that can be measured, less than 0.1 ms"; what the turns of one variant differ among themselves is the `noise`. "No verdict" names its reason: a cap set the rate of both, the GPU's time is missing, Studio held the window, or the pictures, runtimes or devices differ.
Two builds that cannot be switched while running are measured in turns, A B A B, with `--out`, and given to `compare` in that order. One of each cannot tell a change from the noise between two runs. `compare` adds `memoryMb`, CPU and GPU, settled and peak.

Only a capture from the device itself proves its frame rate; `analyze` and `compare` read the `.x.html` it saves like a `.gprx`. On a phone the user turns on MicroProfiler in the game's Settings, opens the address it shows (`IP:1338/256` for the last 256 frames) in a browser on a computer in the same network and saves the file there. For a live server they join a game they can edit on a computer, open the Developer Console (Ctrl+F9), MicroProfiler, Server, and record up to 60 frames; the file is in Roblox's `logs` folder.

## What costs drawing, physics, memory and traffic

These look at everything in the place and disturb the game for a moment: do not measure frame times meanwhile.

- `scene -p 1` keeps the camera still and hides one thing after the other on that client, round after round for 15 s (`--seconds`, up to 60): models, looks (mesh, material and texture) and kinds (transparent parts, particles, lights, shadows, guis, each full-screen effect). A line such as `transparent parts: GPU 42.4 ±9.5 ms, CPU 0.3 ±0.4 ms, 40 draw calls` is what a frame took less without them, with the noise of the rounds; a time below its ± is no cost that can be told, and more seconds make it smaller. Stand where the game is slow. Things overlap, so the lines do not add up, and one that hides others from the view can cost less than nothing. Everything is shown again at the end, also after an error. `physics`, alone with `--server`, lists the moving assemblies with parts and contacts by model, and each character with its state, animations and parts.
- `assets` lists every texture by its real memory with an instance that names it, what is loaded but shown by nothing now, sounds and animations with their users, and meshes of one exact size under several IDs, most often one mesh uploaded again. One ID is loaded once, however many use it. Two uploads of one picture have different IDs and cannot be told. `made` has each EditableMesh with its vertices and triangles and each EditableImage with its size, once however many instances show it; an image takes 4 bytes a pixel, a mesh about 0.6 KB a vertex, by which its memory is reckoned. `refused` counts the calls for which a client had no budget left. The budget depends on the device and Studio's client has one too, 80 MB on a Mac; Edit and the server have none. With `--server` it lists what the server's scripts made.
- `network` counts for `--seconds N` (5 by default) the remotes each side receives, and which properties, attributes and new instances the server changes: how often, the bytes of one and KB a second, estimated from the values. `engine` is what the connection really carried each way, on average and at `most`: under `server` for all its players together, under `client` for this one; `pingMs` is every player's ping. A cheating player can read all that `toClient` lists. `framesPerSecond` is the server's: Studio runs it at up to 240 and slower on a busy computer, and then says how much more or less often a live one sends what goes out every frame. RemoteFunctions are not counted.

## What grows

`perf -p 1 --repeat N LUAU` (`--server` runs it there) runs the code N times, 2 to 2000, one a frame, and compares client and server after the first five (fewer when N is small), after half of the others and after the last: `instances` by class and parent, `unparentedInstances` with who holds them, `luauObjects` such as connections and tables, `scriptMemory` by function and `scriptMsPerFrame`. It lists what grew in both halves alike, as `Frame in Players.Ann.PlayerGui.Shop.List: 1 a run, 310 now`. What grew in one half only, such as a pool that fills up once, is in `grewUnevenly` with both numbers; more runs tell whether it goes on. The look after them comes 2 seconds late, so effects that end sooner do not count.
Use the call that is suspected, a remote or `require(Shop).open()`, not a copy of what it does.

## What a map costs

`rbx f Workspace is:BasePart --count-by CanTouch,CastShadow,MeshId,Parent.Name -l 10` says in one call what a map is made of and where most of it is. Then change all of it at once, 25,000 parts in some seconds, and prove that it looks the same (`rbx sc --same-as`, see [capture-device](capture-device.md)):

- Joints between anchored parts hold nothing, and each is an instance that the server and every client keep: `rbx br Workspace --where 'is:Weld Part0.Anchored=true Part1.Anchored=true' --push` (also WeldConstraint and Motor6D). First `rbx sg -E 'Weld|Joint|Anchored = false'`: a script that lets the parts fall needs them.
- `CanTouch` and `CanQuery` cost where characters move through many parts. `rbx sg Touched` and `rbx sg -E 'Raycast|GetPartBounds'` tell which parts need them; the rest `rbx bs Workspace Map --where 'is:BasePart' -p CanTouch=false --push`.
- A table for each of 200,000 records takes 1 KB each: `rbx perf heap --server` names the script. One array per value (`positions[id]`, `kinds[id]`) and a table only for records that changed take a seventh of it.

## Luau heap snapshots

```powershell
rbx perf heap --server
rbx perf heap -p 1 --top 15
```

`heap` asks the play server or a play client for the report behind Studio's Luau Heap tool and saves it as JSON at the returned `path`. The answer lists the five largest (`--top N` for more) memory categories, object tags, userdata classes and scripts, and `unparentedInstanceReferences`: Instances no longer in the DataModel that Luau still references, those of one name and script together, with `heldBy` leading from the table field to the script that keeps them.
That is how a departed Player, a destroyed car or a finished round stays in memory. Where one line of Luau is not enough to drive the leak (kick players, run rounds), snapshot before and after it and compare `unparentedInstances` and the counts; about 15 s each is enough. The file holds every path (`Refs`) and the full per-script graph (`Report.Graph`). What chunks run by `rbx` hold is only counted, in `leftOut`.
Edit mode has no heap report; the snapshot needs a running Play session.
