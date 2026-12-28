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

## Play as on a slow computer: `rbx pf`

```powershell
rbx pf ls                                         # the profiles this computer can enforce
rbx pf use iphone-11
rbx pf show
rbx pf off
rbx pf adv cpu=40 cores=4 headroom=2g save=slow-test   # your own, then: rbx pf use slow-test
```

Windows only; on a Mac or Linux let a `Heartbeat` handler use up the time ([performance](performance.md)). A profile limits CPU, cores, memory and priority of every connected Studio until `pf off`. The names stand for rough tiers: GPU, storage and screen are not limited. Judge the GPU by `gpuMs`, the look by `rbx gfx`, the screen by `rbx dev set`.

- `cpu` is percent of the whole computer, `cores` logical processors, `headroom` memory above what is in use, `prio` `normal`, `below` or `low`. `mem=1g` caps the memory and can crash Studio, so it needs `risk=crash`.
- Run `rbx pf cal` after a change of hardware or power mode.
