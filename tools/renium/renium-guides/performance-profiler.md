# MicroProfiler captures and slow computers

What limits the frame rate is in [performance](performance.md).

## Look into a recording: `perf analyze`

Every measurement names its `capture`, a file that is read without Studio:

```powershell
rbx perf analyze FILE.gprx --worst game         # the worst frames by the game's own work, each with its contents
rbx perf analyze FILE.gprx --scope 'raycast*'   # a scope, script or label: callers, contents, worst frame
rbx perf analyze FILE.gprx --scope 'updatePerform|pets' --each frame   # both in every frame, in one table
rbx perf analyze FILE.gprx --during 2..4.5      # only that time (seconds), beside the rest of the recording
rbx perf analyze FILE.gprx --frame 84           # one frame, by the number the lists give, or 84-120
rbx perf analyze FILE.gprx --thread workers     # the scopes of one thread
rbx perf analyze FILE.gprx --counter memorygpu/ # the engine's counters
rbx perf analyze FILE.gprx --out all.json       # every frame as JSON: the split, with --scope also those scopes
rbx perf analyze A.gprx B.gprx --scope pets     # a line for each of several, with that scope
rbx perf means updatePerform Id_Screen          # what the names of scopes mean
```

One call reads the whole recording, so never loop over frames or read the file yourself:

- **Bad frames.** `--worst` takes `game` (the CPU without Studio's own and Renium's work), `scripts`, another part of `splitMs`, `gpu`, `frame` (all of it) or the name of a scope. For each of the 5 worst (`--top`) it tells what took longer than usual, the scopes and the scripts. `msInAFrame` shows whether they are rare or the rule.
- **Whose it is.** `studio` and `renium` in `splitMs` are work that no player's computer has, and `overBudget` says how many frames would still be too long without it. Scopes `(not the game's)` are Studio's windows and Roblox's own panels. In `render`, `UI` is the game's interface.
- **Over time.** `--each frame` has a line for each frame, `--each second` for each second, `--each 0.5` for each half. The columns are what `--scope` finds, or the split without it: `1.5 x12 [DrawCount 38]` is 1.5 ms in 12 runs whose labels add up to 38. The answer ends after 500 lines and says so in its last one: `--during` takes a part, `--out FILE` has every frame.
- **A moment.** `--during` takes a label or scope (`boom`: the frames in which it ran) or two edges, `boom..boomOver`, `boom..+2` (2 s from it on), `..3`. `longer` is what took more there than in `otherFrames`. It goes with `--scope`, `--each` and `--worst`. Set the marks in the running code, also in a chunk: `debug.profilebegin("boom") debug.profileend()`. The name is part of a name here too, and `"'boom'"` with its quotes is only that label.
- **Several states.** Put a label such as `MARK_dark` or `MARK_wave` into every frame: `--each 'MARK_*'` puts the frames of each together, a line for each.
- **A script's functions.** `--scope Pets` also lists the functions of the scripts with that name, `--scope Pets.step` only `step` (`functions`, each with its ms in a frame, from the samples of the whole recording).
- A filter is part of a name, `*` stands for any text, `|` separates several. `--frame` goes with the others, `--top N` sets the length of the lists.
- `x6` is how often a scope ran per frame, `>` leads into the scope that is all of its caller. `waitOnGpu` is waiting, not work. `means` in an answer says what its scopes do, from [Roblox's list](https://github.com/Roblox/libmp/blob/main/docs/ALL-SCOPES.md).
- `debug.profilebegin("spawnPets")` and `debug.profileend()` give your own code a name with its exact time and allocations.
- When you move a `.gprx`, move its `.gprx.json` along. Files that Studio saved itself, and the `.x.html` of a phone or server, are read too, with scripts by name only.
- One recording runs at a time per Studio, and none while its MicroProfiler window is open.

## Play as on a slow phone or computer: `rbx pf`

```powershell
rbx play -s --pf galaxy-a14                       # slow from the join on; or how many times slower: --pf 4x
rbx pf use 4x -p 1                                # changes a player with a process of its own (play -s -p 1 --mode play)
rbx pf off -p 1
```

With `-p` one player of a test works that many times slower, on Windows, Mac and Linux: scripts, physics and what the processor does for a frame, on every thread. The server, the other players and Studio stay as fast as they are, so what a slow player misses, sees late or does late shows beside them. An ordinary Play has everything in one process and refuses it. A look at the times: the same Luau with `rbx lc` in both players. On a computer whose processors are all busy it becomes slower still.

- Every time in that client is a slow player's, also those the game measures itself. `perf` says so in `slowed`. Compare code with `--a` and `--b` as usual, but give a time as one of this game only without `pf`.
- The devices are rough tiers by the speed of one processor core, counted from this computer, and `pf use` answers with the number. The graphics card, memory and what Roblox itself does otherwise on a phone are not slowed or limited: take `rbx gfx set --play 1 -p 1` for the picture, as a weak phone draws no shadows of lamps, and look at `memory` of `rbx perf -p 1` for what the client holds.
- `play -r` gives each player its slowness again, with `--pf` from the join on.

All of Studio instead, on Windows:

```powershell
rbx pf ls                                         # the profiles this computer can enforce
rbx pf use iphone-11
rbx pf show
rbx pf off
rbx pf adv cpu=40 cores=4 headroom=2g save=slow-test   # your own, then: rbx pf use slow-test
```

A profile limits CPU, cores, memory and priority of every connected Studio until `pf off`. The names stand for rough tiers: GPU, storage and screen are not limited. Judge the GPU by `gpuMs`, the look by `rbx gfx`, the screen by `rbx dev set`.

- `cpu` is percent of the whole computer, `cores` logical processors, `headroom` memory above what is in use, `prio` `normal`, `below` or `low`. `mem=1g` caps the memory and can crash Studio, so it needs `risk=crash`.
- Run `rbx pf cal` after a change of hardware or power mode.
