# MicroProfiler and resource limits

See [performance](performance.md) for the main workflow.

## More of a recording

`rbx perf -p 1 --seconds 5` and `perf stop` name their `capture`. Its path goes on to:

```powershell
rbx perf analyze FILE.gprx                      # the same answer again
rbx perf analyze FILE.gprx --frame 84           # one frame, by the number the lists give
rbx perf analyze FILE.gprx --scope 'raycast*'   # a scope, script or label: callers, contents, worst frame
rbx perf analyze FILE.gprx --thread workers     # one thread's scopes
rbx perf analyze FILE.gprx --counter memorygpu/ # the engine's counters
rbx perf analyze FILE.gprx --out all.json       # with the split of every frame
```

A filter is part of a name; `*` stands for any text and `|` separates several. `--frame` goes with the others, and `--top 1–50` sets the length of the lists. Analysis runs offline.

Scopes are named `Group/Name` as Roblox names them ([what each does](https://github.com/Roblox/libmp/blob/main/docs/ALL-SCOPES.md)). `x6` is how often one ran per frame, `>` leads into a scope that is all of its caller, and brackets hold what its labels said: `[Model.PivotTo x3]`, `[Triangles 149482]`.
Scopes of different threads overlap in time, so only `splitMs` adds up to the frame. A long `waitOnGpu` is waiting, not work.
Name your own code with `debug.profilebegin("spawnPets")` and `debug.profileend()`: the label appears under its script with its exact time and allocations.

The MicroProfiler belongs to the whole Studio process: one recording at a time, and none while its window is in use. Edit can be recorded during a sync; a busy engine delays the answer.
The first frames of a recording are older than its start and are left out. When you move a capture, move its `.gprx.json` along: it holds the script profile, the runtime, the versions and the file's hash. A `.gprx` that Studio saved itself and the `.x.html` of a phone or a server ([how to get one](performance.md)) are read too, with scripts by name only; `device` names where it was recorded.

## Constrain resources

Profiles constrain connected Studio process trees, not FPS. The profile is global and reapplies when a connected process is replaced. It does not move windows or take input.

```powershell
rbx pf ls
rbx pf use iphone-11
rbx pf show
rbx pf off
```

Device names are approximate performance tiers, not hardware emulation: a profile limits the CPU, cores, memory and priority of Studio's processes. It does not limit the GPU, memory speed, storage or screen. Judge the GPU by `gpuMs` at the level `rbx gfx` sets, and the screen with `rbx dev set`.
`ls` shows tiers this host can enforce; profiles cannot grant extra resources.
First use calibrates if needed. Run `pf cal` after hardware or power-mode changes.

```powershell
rbx pf adv cpu=25 cores=2 headroom=1g prio=low
rbx pf adv cpu=40 cores=4 headroom=2g save=slow-test
rbx pf use slow-test
```

- `cpu`: aggregate CPU percent.
- `cores`: logical processors.
- `headroom`: memory allowed above current committed memory.
- `prio`: `normal`, `below`, or `low`.
- `mem=1g`: absolute memory cap; can crash Studio and requires `risk=crash`.

Windows applies and verifies Job Object limits. `pf off` removes limits; neutral job membership lasts until process exit.
macOS/Linux report profiles unavailable when controls cannot be enforced.
