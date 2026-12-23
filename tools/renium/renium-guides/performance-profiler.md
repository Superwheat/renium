# MicroProfiler and resource limits

See [performance](performance.md) for the main workflow.

## MicroProfiler scopes and spikes

```powershell
rbx perf micro-start --player 1 --frames 256
# Reproduce the issue in that existing session.
rbx perf micro-stop --player 1     # returns the capture's path; --out FILE keeps it there instead
rbx perf analyze PATH.gprx
rbx perf analyze PATH.gprx --frame 84 --scope 'Script|Physics'
rbx perf analyze PATH.gprx --thread Main --counter Luau
```

`micro-start` enables collection without opening the profiler UI. `micro-stop` freezes and saves the current rolling capture, then disables instrumentation. `micro` snapshots without ending collection: Renium briefly pauses its own capture while copying, then resumes it, including if copying fails. It does not control a capture this runtime did not start.
Controls affect the selected **Studio process**, not just one DataModel within it; don't overlap another profiling task. The frame limit is an upper bound: a busy game fills Studio's profiler log after a dozen frames or two. `micro-stop` reports the usable `frames` and the time they cover (`coversMs`), and its `note` says when that is less than the capture ran, so an earlier spike is not in the file. A zero count can occur even when the file contains frame timings or counters. It does not establish that one frame overflowed a thread log.
Retry under lighter load or use `perf --seconds N` for frame timings. Start just before the event and stop within a second after it.

Edit-mode diagnostics can run during a sync, without changing its target or acquiring its mutation lock. Studio must still yield to handle the capture; a busy engine can delay it. Capture the relevant interval, not just the idle frames after the operation.

When you move a dump, move its `.gprx.json` sidecar with it. It records the runtime, PID, Studio/Renium versions, capture time and file hash; analysis checks that it matches. Raw dumps without a sidecar are also supported.

Analysis runs offline, outside Studio. It returns the five slowest frames in the newest continuous segment, with the largest scopes of each. `--counter` lists counters. `--scope`, `--thread` and `--counter` take part of a name, or a pattern with `*`; `|` separates several. `--frame` selects one capture frame; results also give its absolute frame ID. Filters narrow the data; `--top 1–50` bounds output, and `--out FILE.json` saves the result. The original `.gprx` retains all captured data.

Scopes rank by `wallMs`: occupied time for one timer/thread, counting recursive overlap once. `inclusiveMs`, given where it differs, sums calls and can exceed a frame through recursion. Different scopes and threads still overlap; neither is an additive frame breakdown or proof of the critical path. Inspect the relevant thread before naming a cause.
Sleeping threads are separate; use `--scope Sleep` to inspect them. GPU frame bounds alone do not prove a GPU bottleneck. LibMP does not expose scope-instance labels or allocation/network event metadata; automatic `$Script` scopes cannot identify a script by name. User `debug.profilebegin` names remain visible.

The first offline analysis downloads Roblox's hash-pinned LibMP parser; later runs use the local cache. Do not start Play, request protected-property access, paste dump contents into the chat, or build ad-hoc Studio scans for this workflow.

## Constrain resources

Profiles constrain connected Studio process trees, not FPS. The profile is global and reapplies when a connected process is replaced. It does not move windows or take input.

```powershell
rbx pf ls
rbx pf use iphone-11
rbx pf show
rbx pf off
```

Device names are approximate performance tiers, not hardware emulation.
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
