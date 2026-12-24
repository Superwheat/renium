# Performance: lag spikes, replication and resource limits

## Access and targeting

Performance diagnostics need no protected-property mode or per-property approval.

Select the intended place and Edit/server/client runtime. Reuse existing sessions; profiling is not a reason to start Play when the data needed is already captured. Keep raw captures tied to their runtime, build and timestamps. Report measured frame times and supporting scopes, not guessed causes or sums of overlapping work.
Record the render quality with the numbers (`rbx gfx`, `--player N` for a client): frame times at level 21 and at automatic are different measurements. Change it only when the task names a level, and `rbx gfx restore` afterwards.

## Frame rate of an unfocused Studio

Studio renders one frame in four while its window is not the active one (240 FPS becomes 60), so frame rates measured in a window nobody focuses are held there. On Windows, `rbx fps unlock` removes that hold for the selected Studio process: an unfocused or covered Edit, Play solo or local-test window renders at the rate it has when focused.
Studio's frame cap stays, and a focused window is unchanged. `rbx fps default` restores Studio's behaviour and removes Renium's hook; `rbx fps status` reads mode, focus and throttle state. Target a test process with `--player 1`, `--server` or `--pid PID`. Keep the window restored, not minimized, and say with any frame rate whether the hold was on.

`--global` keeps the mode as a user setting for every Studio window and Play process, now and later, without a project or connection: `rbx fps unlock|default|status --global`. The same setting is **Renium: Studio FPS Mode** in the editor and `rbx cfg set studioFpsMode unlock --scope user` (`default`, `unlock`; project overrides are rejected).
A command for one window overrides the global mode until the next global change. No Studio file is changed; if the controlling Renium process exits, the hold returns within 5 seconds.

## Measure frames, scripts and memory

```powershell
rbx perf -p 1 --seconds 5        # a client; --server the play server; neither: Edit
rbx perf -p 1                    # the counters of this moment
rbx perf start -p 1 --seconds 60 # returns at once; act, then
rbx perf stop -p 1               # ends it and gives the same answer
rbx perf export -p 1             # every frame as JSON, returns its path
```

`--seconds` (0.1 to 120) measures and answers in one call:

- `fps` and `heartbeatMs`: the rate of Heartbeats and the time from one to the next (`mean`, `p50`, `p95`, `max`).
- `slowestFrames`: the five longest, each with when it came and what the engine reported for it.
- `slowestScripts` (Play): from Roblox's script profiler, CPU milliseconds per frame of each script with the engine calls it made, and its slowest `functions` as `name:line ms`. `scriptsMissing` says why there are none.
- `memory`: `luauMb` is the Luau memory of the chosen side alone. `studioProcess` covers the whole Studio process, Edit, server and clients in it together, so it is the same whichever side you ask.

`start`, `read`, `stop` and `export` use the latest capture of their runtime, so they fit in one batch without its ID: `perf start -p 1 --seconds 60`, `inp ...`, `perf stop -p 1`. `read` looks at one that goes on; `--page N` gives raw samples.
A new capture replaces the last one; export it first if needed. Captures end at 120 seconds or 60,000 frames. These commands never start Play, and nothing is sampled while none runs.
Without `--out FILE` the files of `export`, `heap`, `micro` and `micro-stop` stay out of the project and Renium removes them later; name a file only when the user should have it.

Times are milliseconds; network rates are **kilobytes per second**. Memory categories require tracking. `unavailable` names what a side cannot measure; it is not zero.
Engine timings overlap and may keep their last value during a stall. Do not add timings or infer a cause from one counter.

To time a piece of code, use `os.clock` in `rbx lc` or `rbx l --server` (see [runtime](runtime.md)). To see what a lag does to the game, a `Heartbeat` handler connected by a chunk holds the frame as a game script does.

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
That is how a departed Player, a destroyed car or a finished round stays in memory. Snapshot, drive the suspected leak (kick players, run rounds), snapshot again and compare `unparentedInstances` and the counts; about 15 s before and after the fix is enough. The file holds every path (`Refs`) and the full per-script graph (`Report.Graph`). What chunks run by `rbx` hold is only counted, in `leftOut`.
Edit mode has no heap report; the snapshot needs a running Play session.
