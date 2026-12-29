# Performance

Good: the same scene measures faster and looks and plays the same.

1. Find what limits the game.
   - Worse the longer one plays: a leak. `rbx sg --unkept` prints the connections made again and again that nothing ends, each with what makes it. None: `rbx perf -p 1 --repeat 300 'LUAU'` (or `--server`) runs the trigger and names what every run leaves behind. Ordinary `play -s` shows a leak of the server too.
   - Always slow: `play -s --at` the place, `perf -p 1 --seconds 5`. `limit` names what takes the frame. Rendering or the GPU: `perf scene -p 1` gives the milliseconds of each model, look and effect in view, with `--all` of every single thing, and `perf changing -p 1` which moving or changing thing makes lamps draw their shadows again. Physics: its `physics`. Scripts: `scripts`.
   - How much the server works under many players, without the client beside it: `play -s -p 1 --mode play`, `l --server "return crowd(39)"`, `perf --server --seconds 5`: how long it works in a heartbeat with 40 characters. What [`crowd`](../runtime.md) does not cover, it says.
   - Joining: `play -s --join --client-until CONDITION`, the game's own sign that one can play, says what the player waited for; once more with `--net high`. On a slow line: `play -s -p 1 --net slow`, then `net watch -p 1`.
   - Which of several things costs most: `perf -p 1 --variant all '' --variant 'no rain' LUAU --variant 'no shadows' LUAU`, each with one thing off, in one call.
   - Spikes: `perf start -p 1`, cause one, `perf stop -p 1`; `slowestFrames` says what took `longer`. `perf analyze CAPTURE --worst game` opens the worst frames of the game's own work in one call. What an effect or an event costs in each half second after it: `perf -p 1 --seconds 20 --since LUAU --every 5`.
   - Memory: `perf assets -p 1` lists textures, meshes and sounds by size with who uses them, and in `made` each EditableMesh and EditableImage. Only a client has a budget for those: past it the call that makes one returns nil (`refused`). Make them on the client; it draws a mesh of the server's as a plain box.
   - Traffic: `perf network -p 1` names the busiest remotes and the properties the server changes most, then `rbx sg` them.
2. Fix and prove in one message: `play -s`, the worst case, `perf`, `se`, `play -r`, the same again, the changed feature once (on a thing that has just spawned, where things expire), `play -x`. Keep place, camera and render quality the same. Never wait for a leak: shorten its interval in the running game (`l --server "Config.SpawnDelay = 0.1"`) or use `perf --repeat`.

- Compare the milliseconds the CPU and the GPU work, which `limit` gives. `fps` stays the same until the frame is full.
- Time frames of your own on `RenderStepped`, with a clock or a count in the same chunk: that is how Renium knows it. A `task.wait` loop runs on at full speed while the window draws one frame in four. To time how a game starts, `rbx fps unlock` once before Play (Windows and Linux); it stays on for later Plays. Recordings stop at 60 FPS.
- Many moving parts: `BulkMoveTo` with `FireCFrameChanged` costs a third of setting each `CFrame`.
- Runs of the same build differ by up to double. For a small gain let all versions take turns in one run, `perf -p 1 --variant old LUAU --variant new LUAU`, or measure old, new, old, new for `perf compare`.
- On a phone only captures from that phone prove a frame rate. How to get them, and how to make a map cheaper, is in [performance](../performance.md).

- Before you believe a number: `errors` in the reply says whether an error had stopped the game, the draw calls whether the scene was there, `others` whether another program slowed the computer down.

Done: the number fell under the same load. A promised frame rate has to hold in `p95`; 240, Studio's cap, never does.
