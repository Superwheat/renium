# Performance

Good: the same scene measures faster and looks and plays the same.

Studio draws one frame in four in a window nobody focuses. On Windows `perf`, recordings and chunks that time frames lift that while they measure. A reply that says `held` measured such a window all the same: do what it names and measure again.

1. Find what limits the game.
   - Worse the longer one plays: a leak. `rbx sg -E '^\s+[\w.]*(Stepped|Heartbeat|Pre\w+|Post\w+):Connect' --fn` prints the frame loops nothing can disconnect; the one started per spawn, hit or remote is it. None: repeat the trigger as in step 2, then `rbx perf heap --server` or `-p 1`. `InstanceCount` does not show leaks.
   - Always slow: `play -s --at` the place, `perf -p 1 --seconds 5`, and `--server` when the cause is unclear. If `slowestFrames` show more render, GPU or physics time than script time, unparent one group after another in one `lc` and time each.
   - Spikes: `perf start -p 1`, cause one, `perf stop -p 1`.
   - Traffic: one `lc` counts `OnClientEvent` per remote for 5 s, then `rbx sg` the busiest. `perf --server` without `--seconds` gives the kilobytes; a client may read 0.
2. Fix and prove in one message: `play -s`, the worst case, `perf`, `se`, `play -r`, the same again, the changed feature once, `play -x`. Keep place, camera and render quality the same. Never wait for a leak: shorten its interval in the running game (`l --server "Config.SpawnDelay = 0.1"`) or fire its event 300 times.

- Compare `p50` and `msPerFrame`. `fps` stays the same until the frame is full.
- Time frames of your own on `RenderStepped`, with a clock or a count in the same chunk: that is how Renium knows it. A `task.wait` loop runs on at full speed while the window draws one frame in four. Recordings stop at 60 FPS.
- Many moving parts: `BulkMoveTo` with `FireCFrameChanged` costs a third of setting each `CFrame`.
- Runs of the same build differ by up to double. For a small gain measure old, new, old, new.

Done: the number fell under the same load. A promised frame rate has to hold in `p95`; 240, Studio's cap, never does.
