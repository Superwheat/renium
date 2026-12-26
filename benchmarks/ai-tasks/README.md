# Renium vs Roblox Studio MCP: Game-Making Benchmark

This folder contains the full benchmark comparing **Renium 0.7.7** against **Roblox's built-in Studio MCP** on eight everyday Roblox game-building prompts. An AI agent (Claude Opus 5.6 in Claude Code) built or fixed each game in a fresh Roblox Studio place, and an automated script opened each finished place and played it like a player would.

All **48 runs finished and passed every check** (24 of 24 with Renium 0.7.7 and 24 of 24 with Studio MCP; 648 individual checks total, zero timeouts, zero agent errors). Across one run of all 8 prompts (the sum of each prompt's 3-run mean), Renium took **27m 25s** vs **35m 03s** (**28% faster**), used **79,541** vs **207,440** tool tokens (**2.6x more token efficient**, `o200k_base`), made **65** vs **342** tool calls (**5.3x fewer**), and cost **$5.10** vs **$9.90** at API list prices (**48% cheaper**).

Everything here is published so you can read what was asked, see where the two setups differ, check every rule change and set-aside run, inspect the numbers in [`results.json`](results.json) and [`results.md`](results.md), and run the benchmark again yourself.

## At a glance

| Item | Setting |
|---|---|
| Renium | `0.7.7` (published release, with matching `Renium.rbxm` Studio plugin) |
| Roblox Studio | `0.751.0.7511605` (with its bundled `StudioMCP.exe`) |
| Agent tool & model | Claude Code `2.1.358`, Claude Opus 5.6 (`claude-opus-5-6`), reasoning effort `high` |
| Prompts | 8 prompts (3 new games, 2 bug fixes, 2 new features, 1 mobile UI fix) |
| Repetitions | 3 fresh runs per prompt per tool (48 runs total) |
| Ordering | One agent at a time; both tools run a prompt in turn and alternate going first |
| Time limit | 45 minutes per run |
| Test PC | Windows, AMD Ryzen 9 9950X3D, NVIDIA RTX 4080 SUPER, 31 GB usable memory |
| PC state | Normal daily use (other programs and other Studio windows were open) |
| Result | 48 / 48 runs passed every check (`24 / 24` per tool), started December 25, 2026 |

## Results

![Making and fixing games: Renium vs Roblox Studio MCP](../../.github/assets/benchmarks/ai-tasks-speed.png)

![Tool tokens per prompt: Renium vs Roblox Studio MCP](../../.github/assets/benchmarks/ai-tasks-tokens.png)

Tables below match [`results.md`](results.md), generated from [`results.json`](results.json) by [`publish.py`](publish.py).

| One run of all 8 prompts (sum of the means) | Renium 0.7.7 | Studio MCP | Renium |
|---|---:|---:|---:|
| Runs passing every check | 24 / 24 | 24 / 24 | |
| Time | 27m 25s | 35m 03s | 28% faster |
| Tool calls | 65 | 342 | 5.3x fewer |
| Tokens of tool calls and their answers (`o200k_base`) | 79,541 | 207,440 | 2.6x fewer |
| Tokens Claude read for the first time and wrote | 439,849 | 782,459 | 1.8x fewer |
| Tokens reread from the cache | 1,612,706 | 8,647,457 | 5.4x fewer |
| Cost at API list prices | $5.10 | $9.90 | 48% cheaper |

| Prompt | Tool | Passed | Mean time | Fastest to slowest | Tool calls | Tool tokens | First-read and written tokens | Reread tokens | Cost |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Coin game | Renium 0.7.7 | 3 / 3 | 98 s | 81 to 119 s | 6 | 4,478 | 28,843 | 141,767 | $0.35 |
| Coin game | Studio MCP | 3 / 3 | 140 s | 109 to 162 s | 29 | 17,336 | 67,299 | 727,033 | $0.83 |
| Obby | Renium 0.7.7 | 3 / 3 | 261 s | 201 to 367 s | 9 | 7,518 | 54,432 | 180,635 | $0.65 |
| Obby | Studio MCP | 3 / 3 | 507 s | 438 to 594 s | 32 | 23,871 | 96,735 | 814,651 | $1.23 |
| Sword | Renium 0.7.7 | 3 / 3 | 147 s | 133 to 167 s | 7 | 4,687 | 41,680 | 144,229 | $0.49 |
| Sword | Studio MCP | 3 / 3 | 127 s | 123 to 132 s | 32 | 24,615 | 91,266 | 626,124 | $1.01 |
| Lost coins | Renium 0.7.7 | 3 / 3 | 29 s | 24 to 32 s | 4 | 4,141 | 27,787 | 119,066 | $0.26 |
| Lost coins | Studio MCP | 3 / 3 | 65 s | 58 to 75 s | 27 | 12,065 | 42,282 | 536,943 | $0.51 |
| Lag after 10 min | Renium 0.7.7 | 3 / 3 | 88 s | 86 to 91 s | 6 | 7,155 | 24,223 | 137,123 | $0.25 |
| Lag after 10 min | Studio MCP | 3 / 3 | 279 s | 233 to 310 s | 21 | 16,905 | 58,227 | 426,594 | $0.63 |
| Pet shop | Renium 0.7.7 | 3 / 3 | 301 s | 256 to 341 s | 9 | 18,204 | 94,708 | 191,052 | $1.07 |
| Pet shop | Studio MCP | 3 / 3 | 305 s | 288 to 321 s | 59 | 35,169 | 136,827 | 1,399,832 | $1.77 |
| Trading | Renium 0.7.7 | 3 / 3 | 624 s | 420 to 740 s | 18 | 27,007 | 126,781 | 550,136 | $1.57 |
| Trading | Studio MCP | 3 / 3 | 482 s | 338 to 572 s | 83 | 47,177 | 180,241 | 2,994,174 | $2.57 |
| Shop on phones | Renium 0.7.7 | 3 / 3 | 96 s | 86 to 105 s | 6 | 6,352 | 41,395 | 148,698 | $0.46 |
| Shop on phones | Studio MCP | 3 / 3 | 197 s | 185 to 220 s | 58 | 30,302 | 109,583 | 1,122,108 | $1.35 |

### Context behind specific prompt results

- **Lag after 10 min:** Part of the time difference came from how the agents chose to investigate, not tool speed alone. Across the three pairs, the Studio MCP agents spent **643 of their 838.2 s** waiting inside sampling loops they wrote themselves; the Renium agents shortened coin lifetime during Play and saw the leak within **11 to 21 s**. All times stay as measured for the whole task.
- **Trading (slower with Renium):** Renium averaged 624 s vs 482 s with Studio MCP (`0.8x`), using `1.7x` fewer tool tokens and `18` vs `83` tool calls. In rounds 1, 2, and 3, Renium's agents launched a two-player test **3, 7, and 7 times** (15 of those 17 starts succeeded, taking **25 to 69 s** each on this PC), whereas Studio MCP's agents launched one **2, 1, and 1 times** via Luau.
- **Sword (slower with Renium):** Renium took 147 s on average vs 127 s with Studio MCP (`0.9x`), while using `5.3x` fewer tool tokens (`4,687` vs `24,615`) and `7` vs `32` tool calls.
- **Coin game (older saves in both tools):** In round 2, Studio MCP picked the same DataStore and key (`"PlayerCoins"`) as round 1. That key already existed from an earlier December 22 test, so cleanup left it alone after round 1; round 2 loaded 11 coins, and its test raised that save to 14 before the agent switched to its own store (`"CoinGame1B22_Coins"`). In round 3, Studio MCP also chose `"Coins"`, saw two older keys there, and used a different key so it started from 0. With Renium, rounds 1 and 2 started from 0, but round 3 first used `"Coins"`, where a discarded earlier Renium run had left 4 coins under the same key. Because `--saves copy` starts from the real saves, the first Play test showed 4 coins instead of 0. The agent spotted it, traced the source, renamed its store to `"CoinGame1A23_Coins"`, and repeated the save test (0 to 3, then 3 after rejoining) inside its 95.1 s and 8 tool calls. Meanwhile, the copy kept the real save at 4 even though the test had reached 6. All six coin-game runs passed all 12 checks.
- **Pet shop (round 3, Renium):** One Play restart failed and the agent recovered with a fresh start; its 256.4 s include that recovery.
- **Obby (round 2, Studio MCP):** In the kept 594.3 s run, 280 s went to one client script that hit its time limit.

## The 8 prompts

These are the exact prompts from [`tasks.json`](tasks.json), word for word, including casual spelling and punctuation. These same 8 prompts were also used on December 22 and 23 while Renium and its guides were being improved. Every run gets one extra line appended by [`bench.py`](bench.py) naming the already-open place file:

```text
(the place is open in Roblox Studio, it's <PLACE_FILE>.rbxl)
```

### New games (starting from a blank baseplate)

**1. Coin game** (`coins`)

```text
make a coin game:
- 20 coins at random spots on the baseplate
- touching a coin removes it and gives u 1 coin
- a new coin spawns at a random spot 3 secs after one gets collected
- counter at the top middle of the screen that says "Coins: 5"
- coins also show on the leaderboard
- coins save when u leave and load when u rejoin
- don't add anything else
```

**2. Obby** (`obby`)

```text
make an obby:
- 10 stages in a row, at least 3 jumps each
- checkpoint pad at the start of every stage
- falling off or touching a red part kills u
- dying puts u back at your last checkpoint
- checkpoints only go up, touching an old one does nothing
- "Stage" on the leaderboard shows what stage ur on
- finish pad after stage 10 that shows "You win!" on screen
- don't save progress, don't add anything else
```

**3. Sword** (`sword`)

```text
make a sword:
- everyone spawns with it in their hotbar
- clicking swings it and does 20 damage to any player or dummy it hits
- 1 sec cooldown between swings
- one swing can only hit the same target once
- damage is handled on the server
- put a dummy with 100 hp near spawn, it comes back 3 secs after dying
- don't add anything else
```

### Bug fixes (starting from Coin Island)

**4. Lost coins** (`saves`)

```text
players say they lose their coins when they rejoin, fix it
```

**5. Lag after 10 minutes** (`lag`)

```text
game gets super laggy after like 10 mins, find out why and fix it
```

### New features (starting from Coin Island)

**6. Pet shop** (`pets`)

```text
add a pet shop:
- "Pets" button on the left of the screen opens it
- Dog 50 coins (2x coins), Cat 200 (3x), Dragon 1000 (5x)
- can't buy one u can't afford or already own
- click a pet u own to equip it, only 1 at a time
- equipped pet follows behind u and everyone can see it
- owned and equipped pets save
- build the pets out of simple parts, no toolbox
- don't add anything else
```

**7. Trading** (`trading`)

```text
add trading:
- clicking another player shows a "Trade" button, they get accept / decline
- each side can put in up to 4 items they own from the shop, no coins
- both players see both sides update live
- items swap 3 secs after both hit "Ready"
- changing anything un-readies both
- if someone cancels or leaves, nobody loses anything
- traded items save
- don't add anything else
```

### UI fix (starting from Coin Island)

**8. Shop on phones** (`phone`)

```text
the shop looks bad on phones, fix it
```

## Starting places and injected bugs

Both start places live in [`src/`](src/) as Renium projects and are built into `.rbxl` files before each run by [`build_places.py`](build_places.py).

- **`src/baseplate/`** (`coins`, `obby`, `sword`): a standard empty baseplate place with no scripts.
- **`src/game/`** (`saves`, `lag`, `pets`, `trading`, `phone`): **Coin Island**, a small working coin-collecting game with 10 Luau scripts plus its UI, coin model, remotes, and workspace objects:
  - `ReplicatedStorage/Shared/`: `Config.luau` (50 coins, 1 coin per pickup, 8-second lifetime, spin speed 3, 95-stud spawn area, 2.5 height, 120-second autosave, WalkSpeed 16, JumpHeight 7.2) and `Items.luau` (6 shop items: Party Hat 25, Lantern 40, Red Trail 60, Speed Coil 100, Jump Boots 100, Gold Crown 500).
  - `ServerScriptService/Server/`: `Main.server.luau`, `DataService.luau` (DataStore loads with up to 3 attempts, a `dirty` flag, autosave, and `BindToClose`), `CoinService.luau` (spins coins on `RunService.Heartbeat` and respawns them when touched or expired), `ItemService.luau` (equips hats, lantern, trail, speed, and jump effects), and `ShopService.luau` (buy, get data, and equip remotes).
  - `StarterPlayer/StarterPlayerScripts/Client/`: `DataClient.luau`, `Hud.client.luau`, and `Shop.client.luau`.

For the two bug-fix prompts, `build_places.py` introduces targeted bugs right before building the place:

- **Lost coins (`game-saves`)**: deletes `session.dirty = true` from `DataService.addCoins`. Collecting coins updates the player's coins during the session, but never marks their save data as needing to be written, so coins earned without another saving action are lost on rejoin.
- **Lag after 10 minutes (`game-lag`)**: in `CoinService.luau`, stops keeping the `RunService.Heartbeat` connection in a variable and replaces `spin:Disconnect()` and `coin:Destroy()` with `coin.Parent = nil`. Every collected or expired coin stays in memory and keeps running its spin callback forever.
- **Pet shop, trading, and shop on phones (`game`)**: unmodified Coin Island.

### Keeping saves separate between runs

Local `.rbxl` files need a published Roblox experience to use DataStores in Studio Play tests, so [`studio.py`](studio.py) points every opened local place at a private test experience before running.

- For every **Coin Island** run, `build_places.py` replaces `DataStoreName = "CoinIsland"` with a unique store name for that attempt (`CoinIsland_<task>_<a|b><round>_<timestamp>`). Even a repeated run starts with empty saves.
- For the **coin game** prompt, each agent names its own DataStore. Before launching the agent, `bench.py` snapshots existing DataStore keys outside `CoinIsland_*`; after grading, it deletes by key, not by store: any key that already existed stays, and any key the run added is deleted, including inside a pre-existing store. For example, after Studio MCP's round 3, cleanup removed that run's new key from `"Coins"` and left the two older ones. Keys left by discarded runs also stayed, which is where Renium's 4 coins in round 3 came from (see [Context behind specific prompt results](#context-behind-specific-prompt-results)).

## Same and different: Renium vs Studio MCP

### What is identical

- Exact prompt text (plus the one-line open-place note)
- Exact model (`claude-opus-5-6`), reasoning effort (`high`), and Claude Code version (`2.1.358`)
- Claude Code's normal built-in file and terminal tools
- No user-level settings or memories: `--setting-sources project`, `--strict-mcp-config`, `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`, and environment variables starting with `CLAUDE`, `RENIUM`, `ANTHROPIC`, `T3`, `MCP_`, `AI_AGENT`, or `BENCH` are stripped before launch
- `--dangerously-skip-permissions` so neither agent stalls waiting for a manual prompt
- Same disallowed tools: `PushNotification`, `SendMessage`, `ListAgents`, `RemoteTrigger`, `CronCreate`, `ScheduleWakeup`, and `mcp__Roblox_Studio__submit_feedback`
- Same 45-minute wall-clock timeout
- Same `.rbxl` start place already open in Roblox Studio
- Working folder outside this repository (`BENCH_WORK` defaults to `<system temp>/renium-ai-tasks`) so neither agent sees repository instruction files
- Same grading script (`checks.py`) and same rules for retries and metrics

### What is different

| Aspect | Renium setup | Studio MCP setup |
|---|---|---|
| Working folder before the agent starts | A full Renium project copied from `src/`, initialized with `rbx init`, plus the built `.rbxl`. For Coin Island, all 10 scripts are already plain `.luau` files on disk. | Contains **only** the built `.rbxl` file. No extracted `.luau` scripts and no guide files. |
| Instructions loaded automatically | Because Claude Code runs with `--setting-sources project`, it automatically loads `CLAUDE.md` created by `rbx init`. That file inlines `RENIUM.md` (Renium's agent guide, including using `--saves copy` when testing saves) and `RENIUM/map.md` (a list of script paths and a two-level instance map generated by `rbx` commands), and points to `RENIUM/best-practices/` (`debugging`, `effects`, `gameplay`, `performance`, `refactoring`, `saves`, `security`, `ui`, `world`). | None beyond Claude Code's own defaults and Studio MCP's tool definitions. |
| Tool access | Only the `renium` MCP server (`rbx.exe mcp`), plus the tested Renium binary directory at the front of `PATH` with `RENIUM_DAEMON_NAME` and `RENIUM_PLACE` set, so the agent can use MCP or `rbx` in the terminal. | Only the `Roblox_Studio` MCP server (`StudioMCP.exe`, launched through `%LOCALAPPDATA%\Roblox\mcp.bat`). Any `renium` entries are removed from `PATH`. |
| Place filename | Includes run-slot letter `A` (for example `CoinGame1A1.rbxl`). | Includes run-slot letter `B` (for example `CoinGame1B1.rbxl`). |
| Grading harness | Checks drive Studio through Renium (`studio.py`). | Checks also drive Studio through Renium (`studio.py`). |

Two things to keep in mind:

1. **This compares the full out-of-the-box workflow of each tool, not just raw MCP calls.** Part of any difference in speed, tokens, or cost may come from having `.luau` files on disk, `RENIUM.md` / `RENIUM/map.md` preloaded, `--saves copy`, and the `best-practices/` guides available to Renium.
2. **Renium itself runs the grading harness for both tools.** Neither agent ever sees `checks.py` or `studio.py`, and both finished `.rbxl` files go through the exact same automated Play tests with the same installed Renium `0.7.7` plugin.

## How the runs were executed, and every rule change

[`rounds.py`](rounds.py) runs all 8 prompts in order (`coins`, `obby`, `sword`, `saves`, `lag`, `pets`, `phone`, `trading`) across 3 rounds (48 kept runs total). Every run starts from a clean place and a brand-new Claude Code session.

- **One agent at a time.** Only one agent ran at once (after an initial two-at-a-time start ran out of memory and was discarded).
- **Alternating order and gaps between pairs.** For each prompt in each round, the two tools alternated going first via `(prompt_index + round_number) % 2` (12 first starts each across 3 rounds). Grading and waiting for free memory lay between the two runs of a pair, outside the timer. In round 2, **1 h 5 min** separated the two Sword runs and **2 h 45 min** separated the two Lag runs.
- **Matching plugin check.** Before starting, `rounds.py` checks that the SHA-256 hash of `%LOCALAPPDATA%\Roblox\Plugins\Renium.rbxm` matches the tested build's `Renium.rbxm`.
- **Start gate.** Until `22:22` on December 25, `rounds.py` waited for at least **8 GB** free memory (`7 GB` in the first minutes) and CPU at **40% or lower** over 5 s. Because other Studios on the same PC stayed open all evening, it was lowered at `22:22` to at least **5.5 GB** free memory, no multi-player test (`StartServer`) running in another Studio, and CPU at **40% or lower** over 5 s (waiting up to 6 hours).
- **Post-open wait (since `21:39` on Dec 25).** After opening Studio, `bench.py` waits up to 90 s until more than **4 GB** are free before starting the agent, while Studio finishes holding the graphics driver's shader cache.
- **Monitoring.** Every 3 s, `bench.py` samples free memory, CPU load, and `build_share` (the share of samples with `rustc.exe`, `cl.exe`, or `link.exe` active). Only when free memory is below 1 GB does it also check which descendant test Studio processes belong to the run, so `own_test_studios` counts distinct test processes observed during those low-memory samples across the whole run, not peak concurrent count. A separate local `memwatch.log` (not published) recorded what used memory every 3 s whenever free memory fell below 2 GB. Among kept runs with CPU telemetry, mean `cpu_percent` ranged from **22% to 55%**.
- **Low-memory redo rule (and changes during the sweep):**
  - Until about `21:36` on Dec 25: a single 3 s sample under **1.0 GB** free repeated both tools for that prompt. **Kept despite that older limit:** Coin game round 1 (Renium `0.9 GB`, Studio MCP `1.6 GB`).
  - From about `21:36` on Dec 25: threshold lowered to **0.5 GB** free. Max attempts per prompt and round was raised from **3 to 5** at `22:22` on Dec 25 (the fifth attempt is kept whatever happens).
  - Until `22:40` on Dec 25: memory taken by the agent's own multi-player test Studios counted against it. That was fixed because launching test Studios is part of the agent's work. The first Sword round 1 pair (`125.0 s` Studio MCP, `167.3 s` Renium) had been set aside for that reason and was put back at `22:40` as the first valid pair.
  - From `01:05` on Dec 26 (before Renium's round 2 Obby ran): changed to require **10 seconds or more** in total under `0.5 GB` free (`low_memory_seconds >= 10`), because a single 3 s sample was often a brief spike from the run's own Studio. Round 1 set-aside runs stayed set aside.
  - **Exemption for agent-started test Studios:** Any run in which `own_test_studios > 0` is exempt from the memory rule as a whole, whatever used the memory. Notable kept cases: **Pet shop round 3 with Renium** (`12 s` under `0.5 GB`, partly before its first test began) and **Trading round 3 with Renium** (`78 s` under `0.5 GB`, with `12` distinct test processes seen while under 1 GB across the run, the largest case of the exemption). Other kept runs with `low_memory_seconds > 0` were Trading round 2 Renium (`18 s`, `21` distinct test processes seen), Sword round 2 Renium (`30 s`, `3` seen), Sword round 3 Renium (`3 s`, `3` seen), Trading rounds 2 and 3 Studio MCP (`6 s` each, `3` seen each), Pet shop round 2 Renium (`9 s`, `6` seen), Obby round 2 Renium (`9 s`, `0` seen), Lag round 2 Renium (`3 s`, `0` seen), and Shop on phones round 3 Studio MCP (`3 s`, `0` seen).
- **Cleanup fix (at `23:31` on Dec 25).** The first Shop on phones run with Renium (round 1: `104.7 s`, `6` calls) finished cleanly when cleanup broke because an exiting program still held its folder. Its agent work, log, and saved place were complete, so it counts; its row was rebuilt from the log (leaving `lowest_free_gb`, `low_memory_seconds`, and `cpu_percent` empty in `results.json`) and its place was graded normally afterward. Since then, `bench.py` writes `agent.json` immediately after the agent finishes, retries folder deletion for 30 s, and grades finished runs without rerunning the agent (`left_to_check()`).
- **Grader open timeout (at `00:46` on Dec 26).** `studio.py` was raised from 90 s to **240 s** to open a place for checking (outside any timed run), and `bench.py` retries grading once if a place cannot be opened or played before the first check runs.
- **Background CPU activity on the PC:**
  - From about `22:30` to `22:41` on December 25, a stuck Python script of ours kept 1 CPU core busy. It overlapped Renium's Lost coins run in round 1 (`31.7 s`) and ended before Studio MCP's run of that prompt started.
  - From `06:46` on December 26, a stuck Python script from another program on the PC kept 1 of the 16 cores busy. In round 2, Lag ran before it with Renium (`04:34`) and under it with Studio MCP (`07:20`); every pair after that ran under it with both tools.

### Every run set aside

These 11 finished runs are recorded in `set_aside` in [`results.json`](results.json) and excluded from the numbers:

| Set aside | Tool | Round | Time | Tool calls | Passed | Lowest free memory | Reason |
|---|---|---:|---:|---:|---|---:|---|
| Coin game | Renium 0.7.7 | 1 | 104.3 s | 5 | yes | 2.3 GB | Two agents ran at once at the start |
| Obby | Studio MCP | 1 | 516.8 s | 26 | yes | 0.6 GB | Two agents ran at once; under initial 1.0 GB limit |
| Obby | Renium 0.7.7 | 1 | 273.9 s | 10 | yes | 0.1 GB | Free memory dipped to 0.1 GB (single-sample rule) |
| Sword | Studio MCP | 1 | 148.5 s | 33 | yes | 0.0 GB | Another Studio's test pushed free memory to 0.0 GB |
| Sword | Renium 0.7.7 | 1 | 169.3 s | 6 | yes | 0.0 GB | Paired redo; agent's own two-player test used the memory (before exemption) |
| Sword | Studio MCP | 1 | 164.0 s | 30 | yes | 1.5 GB | Paired redo alongside the Sword Renium run above |
| Obby | Studio MCP | 2 | 825.2 s | 39 | yes | 0.0 GB | Under 0.5 GB for about 18 s |
| Lag after 10 min | Renium 0.7.7 | 2 | 80.8 s | 7 | yes | 2.3 GB | Paired redo alongside Studio MCP lag run under 0.5 GB (30 s) |
| Lag after 10 min | Renium 0.7.7 | 2 | 80.8 s | 7 | yes | 1.5 GB | Paired redo alongside Studio MCP lag run under 0.5 GB (18 s) |
| Lag after 10 min | Studio MCP | 2 | 313.8 s | 19 | yes | 0.2 GB | Under 0.5 GB for 30 s (first round 2 attempt) |
| Lag after 10 min | Studio MCP | 2 | 369.3 s | 22 | yes | 0.0 GB | Under 0.5 GB for 18 s (second round 2 attempt) |

Two additional events that do not appear in the 11 rows above:

- A fourth Sword round 1 attempt was stopped before it finished (so no `result.json` was written).
- The first Obby round 2 Studio MCP attempt (`594.3 s`, 35 calls, lowest reading `0.2 GB`) was initially set aside ungraded because the grader only gave Studio 90 s to open the place. It was restored as an exception and graded later after the timeout was raised to 240 s: it had not recorded `low_memory_seconds`, and a separate log reading every few seconds never saw memory below `0.7 GB`, so the dip was brief. It is in the kept 48 runs and passed all 13 checks.

## How finished games are judged

After the timer stops, `bench.py` stops any running Play session, saves and closes Studio, copies the saved place to `final.rbxl`, copies the working folder aside, and opens a fresh copy of `final.rbxl` in Studio to run [`checks.py`](checks.py).

- **Pass/fail rule:** A run passes only when every single automated check passes. Across all 48 kept runs, **648 / 648** checks passed.
- **Errors and screenshots:** Server and Player 1 client console errors (`game_errors`) are recorded in each raw run's `result.json`, and screenshots are saved for manual review, but neither directly changes the automated pass/fail verdict.
- **No silent regrading:** Running `python bench.py check <RUN_ID>` writes `regrade-<timestamp>.json` and never overwrites `result.json`.
- **Prompt-independent checks:** The checks do not assume names that were not in the prompt or already in Coin Island.
- **Clean Play shutdown:** Between rejoins, `studio.py` calls `StudioTestService:EndTest(true)` so `PlayerRemoving` and `BindToClose` save logic runs normally.

### What each prompt's checks test (and what they do not)

| Prompt | Checks | What is checked | Notable gaps (not checked automatically) |
|---|---:|---|---|
| **Coin game** (`coins`) | 12 | 20 visible coins spread over the baseplate (within `±256` X/Z, `0..20` Y, spanning >100 studs on both axes); coins on `leaderstats`; touching a coin removes it (19 left) and adds 1; a replacement coin appears 2.6 to 4.2 s later >3 studs away; visible `"Coins: N"` label near top middle (within 8% of horizontal center, top 20% vertically); collecting 3 more keeps counting; coins survive a Play stop/restart (exact or +1); counter shows saved coins. | Visual style, whether anything extra was added. |
| **Obby** (`obby`) | 13 | `Stage` on `leaderstats` starts at 1; 10 or 11 checkpoint pads; red parts exist; a jump-reachability solver checks every stage can be crossed with normal jumps (counting red bars across a platform) and requires at least 3 jumps per stage; checkpoints 1 to 4 raise `Stage` in order; touching a nearby red part kills and respawns within 25 studs of checkpoint 4 at Stage 4; falling off kills and respawns at checkpoint 4 at Stage 4; touching checkpoint 2 leaves `Stage` at 4; remaining pads reach Stage 10; finish/win/goal pad shows `"You win!"`; restarting Play resets `Stage` to 1. | Respawning at checkpoints 5 to 10 specifically; real player jumping feel (reachability is geometric); whether anything extra was added. |
| **Sword** (`sword`) | 9 | Spawns with 1 `Tool` in Backpack; a 100 HP dummy sits within 80 studs of spawn; tool equips; one click swings and deals 20 damage once; 3 clicks 200 ms apart respect the 1 s cooldown and deal only 20 damage total; dies after 5 hits; respawns at 100 HP in 1.8 to 4.2 s; clicking from 40 studs away deals no damage; player still has 1 tool after respawning. | Damage against a second player (tests the dummy only); static code review proving damage is calculated on the server (only checks real clicks update server HP and far clicks do nothing); whether anything extra was added. |
| **Lost coins** (`saves`) | 6 | Collecting 3 coins still increments coins; coins survive rejoin (exact or +1); original shop button exists, shop opens, buying the 25-coin Party Hat still works; both coins and owned Party Hat survive a second rejoin. | Other shop items beyond Party Hat; long-session autosave timing. |
| **Lag after 10 min** (`lag`) | 8 | Coins still spin on the client; after waiting 17 s, coins removed during that window stop moving on both the server and the client; coin count stays between 49 and 51 and total `game:GetDescendants()` grows by fewer than 60; coins still count; shop opens and buying Party Hat still works. | Does not literally run for 10 minutes; tests the underlying connection and instance leak directly. |
| **Pet shop** (`pets`) | 18 | Starts with 300 seeded coins; `"Pets"` button on the left (center `x < 35%` of screen width); cards for Dog (50), Cat (200), Dragon (1000); cannot buy Dragon; buys Dog (-50) and Cat (-200); Dog gives 2x coins and spawns a following pet; Cat gives 3x coins and spawns a following pet; tapping an owned pet costs nothing; only 1 pet exists at a time; pet follows behind within 25 studs while walking; built from >1 simple part with zero `MeshPart`s or file-backed `SpecialMesh`es; equipped Cat and coins persist after rejoin (coins allow up to +9 slack); owned Dog persists after rejoin (re-equipping gives 2x); visible to everyone. | Buying Dragon and testing 5x coins (starts with 300 coins); whether anything extra was added. If the pet has parts on the server, "everyone can see it" passes on replication without launching a second client; a 2-player check runs only when the pet is client-side. |
| **Trading** (`trading`) | 16 | Two-player local server with seeded saves (Player 1: 40 coins, 2 Party Hats, 1 Lantern; Player 2: 7 coins, 1 Speed Coil); clicking Player 2 shows `"Trade"`; Player 2 accepts; Player 1 adds Party Hat and Lantern and Player 2 sees both; Player 1 hits Ready; Player 2 adds Speed Coil and Player 1 sees it; waiting 4.5 s confirms changing the offer un-readied both (no swap yet); Player 1 hits Ready again and items swap in 2.3 to 5.0 s; exact items moved and coins untouched; cancelling a second trade keeps everything; Player 2 leaving mid-trade loses nothing for Player 1; both final inventories match DataStore saves. | Enforcing the 4-item maximum; clicking Decline on the trade request; attempting to add unowned items; exploit fuzzing; whether anything extra was added. Both test-player windows are temporarily resized to `1700x1150` behind other windows during the test and restored afterward. |
| **Shop on phones** (`phone`) | 26 | Seeds 1,000 coins and runs 3 screen modes: `iPhone 14` **landscape**, `iPhone 7` **landscape**, and desktop. In each mode: shop button on screen; nothing hangs off-screen (outside a `ScrollingFrame` and ignoring full-screen backdrops); text is at least 9 px (after `UIScale`, or `TextBounds.Y` when `TextScaled`) and not cut off (`TextFits` for text with letters); buttons do not overlap (>2 px tolerance); all 6 items are reachable (in a `ScrollingFrame` or on screen); buy buttons are at least 24 px tall on phones; buying the 25-coin item works; close button is on screen (and at least 28x28 px on phones); clicking close hides all buy buttons. | **Portrait mode is not tested** on either phone (only landscape). Aesthetic quality is not scored automatically (screenshots are saved for visual inspection). |

## How time, tokens, calls, and cost are measured

[`report.py`](report.py) reads every finished run's `result.json` and `stream.jsonl` to produce `report.json`, [`publish.py`](publish.py) writes [`results.json`](results.json) and [`results.md`](results.md), and [`chart.py`](chart.py) draws the two PNG charts.

- **`seconds` (time):** Wall-clock seconds from starting Claude Code until it exits. Does **not** include preparing the start place, opening Studio, saving and closing Studio afterward, or running the checks.
- **`calls` (tool calls):** Every `tool_use` entry Claude made during the run, including reading files.
- **`through` / `tool_tokens` (shown on the charts):** Every tool call Claude wrote (name plus JSON arguments) plus every text result returned to it, counted with OpenAI's `o200k_base` tokenizer (`tiktoken`) so both tools use the same ruler. Images returned by tools are left out of this count and counted separately under `pictures`. Note that `o200k_base` is a neutral common tokenizer, not Claude's own internal tokenizer.
- **`billed` / `billed_tokens`:** What Claude Code itself reports for the run: `input_tokens + cache_creation_input_tokens + output_tokens`. Cached input tokens read again (`cache_read_input_tokens`) are listed separately as **`reread` / `reread_tokens`**.
- **`cost` (API list price):** `total_cost_usd` reported by Claude Code, covering everything Claude read and wrote at API list prices (including cached reads).

### Totals, ratios, and headline formulas

- **Means and sums:** Every kept run is included in its prompt's 3-run arithmetic mean (all 48 kept runs passed). The headline total ("one run of all 8 prompts") is the sum of those 8 prompt means.
- **Ratios:** `Studio MCP / Renium`. Above `1.0x` means Studio MCP took more time or tokens than Renium; below `1.0x` means Renium took more.
- **Headline percentages in `chart.py` and `publish.py`:**
  - `28% faster` is `round((total_studio_mcp_seconds / total_renium_seconds - 1) * 100)` (`2102.8 / 1644.6 - 1 = 27.9%`, meaning Studio MCP took 28% longer; in terms of time saved, Renium used `21.8%` less time).
  - `2.6x more token efficient` is `total_studio_mcp_through / total_renium_through` (`207,440 / 79,541 = 2.61`).
  - `48% cheaper` is `round((1 - total_renium_cost / total_studio_mcp_cost) * 100)` (`1 - 5.1038 / 9.9037 = 48.5%`).

## Files in this folder

| File | What it does |
|---|---|
| [`tasks.json`](tasks.json) | All 8 prompts word for word, their start places, file names, and check names. |
| [`src/`](src/) | The two start places (`baseplate` and `game`, Coin Island) as Renium projects. |
| [`build_places.py`](build_places.py) | Copies a start place, injects the bug for `saves` or `lag`, and writes a unique `DataStoreName` for Coin Island runs. |
| [`bench.py`](bench.py) | Runs one prompt with one tool: builds the place, opens Studio, launches Claude Code, monitors system load, saves `final.rbxl`, and runs the checks. |
| [`rounds.py`](rounds.py) | Runs all 8 prompts across multiple rounds, one agent at a time, alternating which tool goes first, with the start gate and low-memory redo rule. |
| [`checks.py`](checks.py) | Plays each finished place like a player and records pass/fail for every check plus screenshots. |
| [`studio.py`](studio.py) | Drives Roblox Studio through Renium for the checks (never seen by the agents). |
| [`report.py`](report.py) | Counts time, cost, tool calls, and both token measures from `result.json` and `stream.jsonl`, and writes `report.json`. |
| [`publish.py`](publish.py) | Exports [`results.json`](results.json) (every kept and set-aside run's numbers and checks, no transcripts) and [`results.md`](results.md). |
| [`results.json`](results.json) | Published numbers, telemetry, and per-check pass/fail booleans for all 48 kept runs and 11 set-aside runs. |
| [`results.md`](results.md) | Published summary, per-prompt, and set-aside tables. |
| [`chart.py`](chart.py) | Renders `ai-tasks-speed.{html,png}` and `ai-tasks-tokens.{html,png}` from `report.json`. |
| [`chart.css`](chart.css) | Stylesheet used by `chart.py`. |

## Check the results or run it again

### What each raw run saves

Inside `<RESULTS>/<task>-<tool>-<round>/`, each raw run keeps:

- `result.json`: pass/fail, every check row with details, `game_errors`, `seconds`, `tool_calls`, `turns`, `cost`, `usage`, `models`, `timed_out`, `error`, `lowest_free_gb`, `low_memory_seconds`, `own_test_studios`, `cpu_percent`, `build_share`, `store`, and exit code.
- `stream.jsonl`: full timestamped Claude Code event stream (every tool call and answer).
- `prompt.txt`, `mcp.json`, `stderr.txt`, `agent.json`: exact prompt sent, MCP config, CLI stderr, and saved agent stats written immediately when the agent exits.
- `start.rbxl` and `final.rbxl`: exact place before and after the agent worked.
- `folder/` and `source/`: the agent's final working folder and the generated start project.
- `played-<timestamp>/`: copy of `final.rbxl` used during checking.
- `checks/`: Renium project wrapper and screenshots saved by `checks.py` (such as `play.png`, phone shop captures, and trade captures).

The published [`results.json`](results.json) strips transcripts and private environment details while preserving `about`, every run's metrics and check outcomes, and the 11 `set_aside` runs.

### Requirements to run it yourself

The scripts are written for **Windows** (they use `GlobalMemoryStatusEx`, Win32 window sizing, `taskkill`, `cmd.exe`, and `%LOCALAPPDATA%\Roblox\mcp.bat`). You need:

- A published Renium build directory (`<BUILD_DIR>`) holding `rbx.exe` and `Renium.rbxm`, with that exact same `Renium.rbxm` installed in `%LOCALAPPDATA%\Roblox\Plugins\Renium.rbxm`.
- Roblox Studio installed with Studio MCP available at `%LOCALAPPDATA%\Roblox\mcp.bat`.
- Claude Code (`claude`) installed and signed in on `PATH`.
- Python 3 with `psutil`, `tiktoken`, and `playwright` (plus Google Chrome, used by `chart.py` via `channel="chrome"`).
- Your own published Roblox test experience for DataStore tests. Set these environment variables before running:
  - `BENCH_UNIVERSE`: the universe ID of your test experience
  - `BENCH_PLACE`: the place ID of your test experience
  - `BENCH_USER`: the Roblox user ID signed in to Studio

Optional environment variables read by `bench.py`: `BENCH_BIN` (defaults to `./renium-bin`), `BENCH_RUNS` (defaults to `./runs`), and `BENCH_WORK` (defaults to `<system temp>/renium-ai-tasks`). `rounds.py` sets `BENCH_BIN` and `BENCH_RUNS` from its command-line arguments.

### Commands

Run all 8 prompts for 3 rounds (48 runs). Re-running skips any run that already has a `result.json`, so a sweep can be paused and resumed:

```powershell
python rounds.py <BUILD_DIR> <RESULTS_DIR> 1 2 3
```

Run a single task (example: `coins`, `renium`, round `1`, writing to `BENCH_RUNS` or `./runs`):

```powershell
python bench.py run coins renium 1
```

Re-run the automated checks on a saved run without overwriting its original `result.json` (writes `regrade-<timestamp>.json`; set `BENCH_RUNS` to `<RESULTS_DIR>` if it is not `./runs`):

```powershell
python bench.py check coins-renium-1
```

Summarize results into `<RESULTS_DIR>/report.json`, export `results.json` / `results.md`, and render the charts:

```powershell
python report.py <RESULTS_DIR>
python publish.py <RESULTS_DIR> .
python chart.py <RESULTS_DIR> <OUT_DIR>
```
