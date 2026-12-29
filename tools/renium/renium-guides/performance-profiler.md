# MicroProfiler captures and slow computers

What limits the frame rate is in [performance](performance.md).

## Look into a recording: `perf analyze`

Every measurement names its `capture`, a file that is read without Studio:

```powershell
rbx perf analyze FILE.gprx --scope 'raycast*'   # a scope, script or label: callers, contents, worst frame
rbx perf analyze FILE.gprx --frame 84           # one frame, by the number the lists give
rbx perf analyze FILE.gprx --thread workers     # the scopes of one thread
rbx perf analyze FILE.gprx --counter memorygpu/ # the engine's counters
rbx perf analyze FILE.gprx --out all.json       # the split of every frame
rbx perf analyze A.gprx B.gprx --scope pets     # a line for each of several, with that scope
```

- A filter is part of a name, `*` stands for any text, `|` separates several. `--frame` goes with the others, `--top N` sets the length of the lists.
- `x6` is how often a scope ran per frame, `>` leads into the scope that is all of its caller. `waitOnGpu` is waiting, not work. [What Roblox's scopes do](https://github.com/Roblox/libmp/blob/main/docs/ALL-SCOPES.md).
- `debug.profilebegin("spawnPets")` and `debug.profileend()` give your own code a name with its exact time and allocations.
- When you move a `.gprx`, move its `.gprx.json` along. Files that Studio saved itself, and the `.x.html` of a phone or server, are read too, with scripts by name only.
- One recording runs at a time per Studio, and none while its MicroProfiler window is open.

## Play as on a slow phone or computer: `rbx pf`

```powershell
rbx play -s -p 1 --mode play                      # a player with a process of its own
rbx pf use galaxy-a14 -p 1                        # or how many times slower: rbx pf use 4x -p 1
rbx pf off -p 1
```

With `-p` one player of a test works that many times slower, on Windows, Mac and Linux: scripts, physics and what the processor does for a frame, on every thread. The server, the other players and Studio stay as fast as they are, so what a slow player misses, sees late or does late shows beside them. An ordinary Play has everything in one process and refuses it.

- Every time in that client is a slow player's, also those the game measures itself. `perf` says so in `slowed`. Compare code with `--a` and `--b` as usual, but give a time as one of this game only without `pf`.
- The devices are rough tiers by the speed of one processor core, counted from this computer, and `pf use` answers with the number. The graphics card, memory and what Roblox itself does otherwise on a phone are not slowed or limited: look at `rbx gfx 1` for the picture and at `memory` of `rbx perf -p 1` for what the client holds.
- `play -r` gives each player its slowness again.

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
