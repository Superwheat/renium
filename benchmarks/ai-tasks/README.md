# Renium vs Roblox Studio MCP vs robloxstudio-mcp: Game-Making Benchmark

This folder documents the game-making benchmark comparing **Renium** against **Roblox's built-in Studio MCP** and **[robloxstudio-mcp](https://github.com/Chrrxs/robloxstudio-mcp)** on eight everyday Roblox game-building prompts. An AI agent (Claude Opus 5.6 at high effort in Claude Code) built or fixed each game in a fresh Roblox Studio place, and an automated script opened each finished place and played it like a player would.

> **Current results (Renium 0.7.8, Linux):** All **72 runs finished and passed every check** (24 of 24 per tool; 990 individual checks, zero timeouts, zero agent errors, zero rounds set aside). Across one run of all 8 prompts (sum of each prompt's 3-run mean), Renium 0.7.8 took **1,146 s** (`19m 06s`), **71,314** tool tokens (`o200k_base`), **38.3** tool calls, and **$4.60**; Studio MCP took **2,159 s** (`35m 59s`, Renium **88% faster**), **180,039** tokens (**2.5x**), **342.3** calls, and **$8.96**; robloxstudio-mcp 3.7.0 took **1,608 s** (`26m 48s`, Renium **40% faster**), **95,945** tokens (**1.3x**), **308.0** calls, and **$6.12**. Blind quality scores (Claude Opus 5.6 judges): **95.1%**, **95.1%**, and **94.4%** (no clear difference; **94.5%**, **95.1%**, **94.4%** using the first result of one re-judged Renium game).

The 0.7.8 benchmark ran on **Linux (Studio in Wine)**, while the earlier 0.7.7 benchmark ran on a **Windows PC**. Their raw seconds must not be placed side by side; compare each tool's lead inside its own benchmark. A [repeat run with Renium 0.7.9](#repeat-run-with-renium-079-linux) (cost, tokens, calls, and quality only; times are not published), the earlier 0.7.8 sets, and the full 0.7.7 Windows benchmark remain published below.

## 0.7.8 Benchmark (final-0.7.8, Linux)

### At a glance

| Item | Setting |
|---|---|
| Renium | `0.7.8`, measured commit `09e127992` (8 later release commits listed below) |
| Studio MCP | Bundled with Roblox Studio `0.751.0.7511605` (Windows binary in Wine) |
| robloxstudio-mcp | `@chrrxs/robloxstudio-mcp` `3.7.0` (`--auto-install-plugin --compact --defer-tools`) |
| Roblox Studio | `0.751.0.7511605` |
| Agent tool & model | Claude Code `2.1.358`, Claude Opus 5.6 (`claude-opus-5-6`), reasoning effort `high` |
| Prompts | 8 prompts (3 new games, 2 bug fixes, 2 new features, 1 mobile UI fix) |
| Repetitions | 3 fresh runs per prompt per tool (72 runs total) |
| Time limit | 45 minutes per run |
| Machine | Linux, Studio in Wine (Vinegar), 61 processors, 198 GB RAM, RTX 4090, one virtual screen per game |
| Timing window | December 27, 2026, `20:15:42` to `22:50:15 UTC+1`, uninterrupted |
| Result | 72 / 72 games passed every check (`24 / 24` per tool), 0 set aside, 0 frozen Wines |

### Summary (one run of all 8 prompts, sum of the means)

![Making and fixing games: time per prompt (Renium 0.7.8 vs Studio MCP and robloxstudio-mcp)](../../.github/assets/benchmarks/ai-tasks-speed-0.7.8.png)

![Making and fixing games: tool tokens per prompt (Renium 0.7.8 vs Studio MCP and robloxstudio-mcp)](../../.github/assets/benchmarks/ai-tasks-tokens-0.7.8.png)

Tables match [`results.md`](results.md), exported from [`results.json`](results.json).

| One run of all 8 prompts | Renium 0.7.8 | Studio MCP | robloxstudio-mcp |
|---|---:|---:|---:|
| Games passing every check | 24 / 24 | 24 / 24 | 24 / 24 |
| Time | 1,146 s (19m 06s) | 2,159 s (35m 59s) | 1,608 s (26m 48s) |
| Tool calls | 38.3 | 342.3 | 308.0 |
| Tokens of tool calls and answers (`o200k_base`) | 71,314 | 180,039 | 95,945 |
| Tokens read for the first time and written | 404,787 | 706,292 | 461,284 |
| Tokens reread from the cache | 1,261,600 | 6,899,407 | 4,991,151 |
| Cost at API list prices | $4.60 | $8.96 | $6.12 |
| Quality score (blind, Opus 5.6 judges) | 95.1% | 95.1% | 94.4% |

**Lead of Renium 0.7.8** (how much more the other tool needed):

| Over | Time | Tool tokens (`o200k_base`) | First-read and written tokens | Cost |
|---|---:|---:|---:|---:|
| Studio MCP | 88% faster (`1.88x`) | `2.5x` of Renium's | `1.7x` of Renium's | `1.95x` of Renium's (`49% cheaper`) |
| robloxstudio-mcp | 40% faster (`1.40x`) | `1.3x` of Renium's | `1.1x` of Renium's | `1.33x` of Renium's (`25% cheaper`) |

Lead in time by individual round: vs Studio MCP **84%**, **88%**, and **93%** faster; vs robloxstudio-mcp **41%**, **33%**, and **47%** faster.

Renium was slower on one prompt: **Pet shop** vs robloxstudio-mcp (`266 s` vs `261 s`). Those published times have network waits subtracted (`265.6 s` for Renium and `261.1 s` for robloxstudio-mcp); measured straight by the clock, they were `275.5 s` and `281.8 s`.

**What counts as a tool call:** every call Claude made during a game, including calls to Claude Code's own tools (such as `ToolSearch` to load deferred tools or reading a file) that never reached the tool under test. Those accounted for **0 of 115** calls in Renium 0.7.8 games, **50 of 1,027** in Studio MCP games, and **57 of 924** in robloxstudio-mcp games. Tool tokens include those calls and answers too; tool descriptions are counted in first-read tokens, not in tool tokens.

### Per-prompt breakdown (0.7.8, final-0.7.8)

| Prompt | Tool | Passed | Mean time | Each round | Calls | Tool tokens | First-read and written tokens | Reread tokens | Cost |
|---|---|---:|---:|---|---:|---:|---:|---:|---:|
| Coin game | Renium 0.7.8 | 3 / 3 | 98 s | 79, 111, 104 s | 6.0 | 4,394 | 34,783 | 176,103 | $0.40 |
| Coin game | Studio MCP | 3 / 3 | 100 s | 102, 94, 103 s | 19.3 | 11,054 | 47,547 | 488,639 | $0.58 |
| Coin game | robloxstudio-mcp | 3 / 3 | 116 s | 151, 100, 98 s | 26.3 | 6,213 | 35,348 | 467,841 | $0.48 |
| Obby | Renium 0.7.8 | 3 / 3 | 178 s | 169, 178, 188 s | 4.3 | 6,477 | 51,379 | 109,741 | $0.60 |
| Obby | Studio MCP | 3 / 3 | 524 s | 314, 640, 616 s | 26.0 | 17,195 | 81,273 | 504,932 | $1.01 |
| Obby | robloxstudio-mcp | 3 / 3 | 348 s | 402, 326, 315 s | 37.7 | 12,226 | 72,448 | 617,219 | $0.98 |
| Sword | Renium 0.7.8 | 3 / 3 | 110 s | 104, 119, 106 s | 4.3 | 5,576 | 40,185 | 120,335 | $0.46 |
| Sword | Studio MCP | 3 / 3 | 120 s | 103, 132, 126 s | 28.7 | 10,602 | 56,684 | 384,430 | $0.68 |
| Sword | robloxstudio-mcp | 3 / 3 | 136 s | 109, 151, 148 s | 27.3 | 5,898 | 40,355 | 365,310 | $0.52 |
| Lost coins | Renium 0.7.8 | 3 / 3 | 33 s | 32, 34, 33 s | 2.7 | 4,903 | 22,684 | 91,885 | $0.22 |
| Lost coins | Studio MCP | 3 / 3 | 61 s | 58, 65, 60 s | 26.7 | 10,924 | 39,344 | 443,053 | $0.47 |
| Lost coins | robloxstudio-mcp | 3 / 3 | 51 s | 40, 58, 54 s | 17.3 | 4,780 | 21,427 | 256,064 | $0.26 |
| Lag after 10 min | Renium 0.7.8 | 3 / 3 | 88 s | 81, 88, 95 s | 3.7 | 6,821 | 27,610 | 107,238 | $0.27 |
| Lag after 10 min | Studio MCP | 3 / 3 | 293 s | 312, 298, 270 s | 22.0 | 19,361 | 56,380 | 385,701 | $0.60 |
| Lag after 10 min | robloxstudio-mcp | 3 / 3 | 171 s | 125, 183, 204 s | 25.3 | 7,647 | 28,790 | 383,801 | $0.36 |
| Pet shop | Renium 0.7.8 | 3 / 3 | 266 s | 306, 232, 259 s | 6.7 | 18,818 | 92,007 | 274,360 | $1.08 |
| Pet shop | Studio MCP | 3 / 3 | 294 s | 338, 263, 279 s | 59.7 | 28,562 | 124,112 | 859,777 | $1.56 |
| Pet shop | robloxstudio-mcp | 3 / 3 | 261 s | 242, 264, 277 s | 61.7 | 20,518 | 88,866 | 859,480 | $1.17 |
| Trading | Renium 0.7.8 | 3 / 3 | 295 s | 266, 318, 301 s | 6.7 | 19,234 | 99,153 | 270,301 | $1.17 |
| Trading | Studio MCP | 3 / 3 | 539 s | 551, 464, 602 s | 96.0 | 52,970 | 197,020 | 2,794,123 | $2.75 |
| Trading | robloxstudio-mcp | 3 / 3 | 363 s | 333, 353, 404 s | 67.7 | 24,979 | 111,145 | 1,426,485 | $1.57 |
| Shop on phones | Renium 0.7.8 | 3 / 3 | 79 s | 79, 83, 75 s | 4.0 | 5,093 | 36,987 | 111,636 | $0.39 |
| Shop on phones | Studio MCP | 3 / 3 | 229 s | 276, 226, 184 s | 64.0 | 29,371 | 103,932 | 1,038,750 | $1.32 |
| Shop on phones | robloxstudio-mcp | 3 / 3 | 162 s | 167, 110, 209 s | 44.7 | 13,683 | 62,905 | 614,950 | $0.78 |

### Quality score (0.7.8, `final-0.7.8`)

Played, judged, and opened on December 27 and 28, 2026 (key opened at `00:35 UTC+1`, after all 72 games had their results). Numbers: [`quality/final-0.7.8/quality.json`](quality/final-0.7.8/quality.json), table: [`quality/final-0.7.8/quality.md`](quality/final-0.7.8/quality.md), method: [`quality/method.md`](quality/method.md), corrections: [`quality/corrected-final-0.7.8.json`](quality/corrected-final-0.7.8.json), script: `python quality/chance.py final-0.7.8`.

- **Renium 95.1%, Studio MCP 95.1%, robloxstudio-mcp 94.4%. There is no clear difference between the three.**
- Renium minus Studio MCP: `+0.03` points (95% range `-0.6` to `+0.7`; differences this large occur in `95%` of 20,000 random deals per prompt).
- Renium minus robloxstudio-mcp: `+0.7` points (95% range `-0.1` to `+1.5`; `18%` of random deals are as large).
- Studio MCP minus robloxstudio-mcp: `+0.7` points (`11%` of random deals are as large).
- Asked for (measured by a script playing the game): `99.6%`, `99.8%`, and `99.6%` (`63` of `72` games hit everything asked for).
- Made well (three blind judges reviewing pictures): `87.5%`, `87.2%`, and `85.7%`.

| Prompt | Renium | Studio MCP | robloxstudio-mcp | Made well |
|---|---:|---:|---:|---|
| All prompts | 95% | 95% | 94% | 88% vs 87% vs 86% |
| Coin game | 94% | 94% | 93% | 89% vs 88% vs 85% |
| Obby | 92% | 95% | 92% | 83% vs 90% vs 83% |
| Sword | 95% | 94% | 93% | 90% vs 88% vs 87% |
| Lost coins | 100% | 100% | 100% | nothing to see was asked for |
| Lag after 10 min | 100% | 100% | 100% | nothing to see was asked for |
| Pet shop | 98% | 96% | 96% | 97% vs 92% vs 93% |
| Trading | 95% | 96% | 96% | 90% vs 91% vs 91% |
| Shop on phones | 86% | 87% | 86% | 76% vs 75% vs 75% |

- **Where points were lost on what was asked for:** Shop on phones, and nothing else. All nine games have a button below the 44 points Apple recommends on at least one screen (two Studio MCP shops lose a quarter of what the other seven lose there).
- **Where judges separated the tools:** Obby (`90%` made well for all three Studio MCP games, `77` to `88%` Renium, `75` to `90%` robloxstudio-mcp; in the two lowest, one Renium and one robloxstudio-mcp, a huge plain slab lies under the course and fills most of the view) and Pet shop (`97%` Renium, `93%` robloxstudio-mcp, `92%` Studio MCP).

**What must be disclosed alongside the quality score:**

- The score comes from the makers of Renium. Rules, scripts, judgements, and the key are published in [`quality/`](quality/) to verify; the pictures the judges saw (about `260 MB` per 72-game set) are **not** published.
- **One game was played and judged again before the key was opened, chosen by its random name. It turned out to be Renium's (`trading-renium-31`), and it changes the order.** With its first result, Studio MCP would be ahead: **Renium 94.5%, Studio MCP 95.1%, robloxstudio-mcp 94.4%**.
  - In its first play, the script's first click on the other player opened no Trade button, so the first two pictures did not show the button and request named in their captions (`78.3%` first result, `93.3%` when replayed).
  - Under the pre-existing rule, a game is replayed and re-judged from scratch whenever a picture fails to show what its caption names because of the script or chance. It was treated as chance because the same click worked later in that play, in both repeats of it, and in the replay; whether the click or the game failed that one time is unknown. The first result is kept in [`quality/final-0.7.8/set-aside/`](quality/final-0.7.8/set-aside/).
- The judges are three calls of **Claude Opus 5.6**, the same model that built the games for all three tools. The three judges of a game sit `3.0` points apart on average (`15.0` at most).
- Rules, questions, and scripts are the same as set 2's (including its five corrections), frozen before the first game of `final-0.7.8` ran ([`quality/corrected-final-0.7.8.json`](quality/corrected-final-0.7.8.json)).
- The person or agent who played the games had read run reports naming the tool behind some games; random names do not undo that.
- Games were played on the same Linux machine in Wine, with Renium `6bfa7c75c` driving Studio for all three tools (not the measured commit `09e127992`).
- No judge found unasked-for extras in any game, so that rule deducted zero points.
- From `23:32` to `23:34`, other tests on the machine overloaded its graphics card; the coin games played then passed all checks and their films showed what they should.
- This is the third 0.7.8 set (set 2 scored **94.4%**, **94.1%**, **93.4%**; the 18-game Pet shop and Trading rerun has its own scores in [`quality/again-0.7.8/`](quality/again-0.7.8/)). Do not compare scores point by point with 0.7.7, and do not fold quality scores into run times.

### Why there is a third set of 72 games

- **Measured after earlier results were known.** Renium trailed `robloxstudio-mcp` in the second 0.7.8 set (`2,176 s` vs `1,540 s`, `41% slower`; Studio MCP `2,096 s`, `4% slower`). Renium 0.7.8 was then changed to be faster, and all 8 prompts were run again with all three tools.
- **Improved on the same prompts.** Logs from the earlier games showed where Renium's agents lost time, mainly in two-player test starts, refused edits, and guide wording, and the changes targeted those issues. The other two tools had no equivalent tuning and stayed on the same versions, prompts, start places, model, effort, and machine.
- **Guide coverage overlaps these prompts.** Renium's updated guides now describe the check order for a trade between two players (full swap, refused actions, decline and cancel, phone layout, mid-trade leave, saves), how to time a respawning coin, and putting a second player who only views a pet last. They are written for general games and contain no benchmark code or answers, but the benchmark agents hit those exact subjects. These prompts cannot measure how much those guides help on unseen games.
- **Most of the gain over set 2 came from Trading.** Renium's Trading mean dropped from `1,174 s` to `295 s`. Set 2's mean included one `2,697 s` game in which a wait used the wrong unit; the other two Trading games in set 2 took `396 s` and `430 s`. Without Trading, the other seven prompts moved from `1,002 s` to `851 s`.
- **Changes added to Renium since `fe83d9aaa` (set 2):**
  - Faster test starts: players join once the server reads Roblox's default scripts rather than waiting for Studio's own launch, tests load less of the plugin, server and players are queried together, phone window sizing runs alongside waiting for players, and Linux starts no longer serialize on Roblox sign-in.
  - Fewer starts: Play stays open after a failed step, layout edits show in the running Play session, test saves can be read while the server is still saving, a single-player restart can follow a two-player test, clicks report when they opened and closed the same window, and guides tell agents to batch checks into one start and note what a start costs.
  - No long silent waits: a bare numeric wait above 60 is refused with a prompt for its unit (seconds had been mistaken for milliseconds), and calls over one minute return early explaining how to wait on or stop them.
  - `SEARCH`/`REPLACE` edit blocks are accepted, and later Play steps are held back once an earlier click, wait, or start failed.
  - Fixed a two-player test bug so both players load Roblox's default scripts. Version `0.7.7` did not have that bug.

### All sets of 0.7.8 side by side

Nothing from earlier 0.7.8 runs is hidden. The first 72 games (`2dd223285`) were set aside because of our own load on the machine. The second 72 (`fe83d9aaa`) and the Pet shop + Trading rerun (`1347037d9`) keep their results alongside `final-0.7.8` (`09e127992`).

| One run of all 8 prompts | Renium build | Time, Renium 0.7.8 | Time, Studio MCP | Time, robloxstudio-mcp | Lead vs Studio MCP | Lead vs robloxstudio-mcp | Tool tokens, Renium | Tool tokens, Studio MCP | Tool tokens, robloxstudio-mcp | Cost, Renium | Cost, Studio MCP | Cost, robloxstudio-mcp | Quality, Renium | Quality, Studio MCP | Quality, robloxstudio-mcp |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| First 72, set aside | `2dd223285` | 2,044 s | 2,330 s | 2,079 s | 14% faster | 2% faster | 78,386 | 184,273 | 110,513 | $4.76 | $8.97 | $6.62 | not scored | not scored | not scored |
| Second 72 | `fe83d9aaa` | 2,176 s | 2,096 s | 1,540 s | 4% slower | 41% slower | 78,350 | 170,595 | 103,096 | $4.73 | $8.33 | $6.13 | 94% | 94% | 93% |
| These 72 (`final-0.7.8`) | `09e127992` | 1,146 s | 2,159 s | 1,608 s | 88% faster | 40% faster | 71,314 | 180,039 | 95,945 | $4.60 | $8.96 | $6.12 | 95% | 95% | 94% |

| Prompt | Set | Renium build | Renium 0.7.8 | Studio MCP | robloxstudio-mcp |
|---|---|---|---:|---:|---:|
| Coin game | First 72, set aside | `2dd223285` | 116 s | 123 s | 113 s |
| Coin game | Second 72 | `fe83d9aaa` | 87 s, 94% | 108 s, 92% | 103 s, 93% |
| Coin game | These 72 | `09e127992` | 98 s, 94% | 100 s, 94% | 116 s, 93% |
| Obby | First 72, set aside | `2dd223285` | 344 s | 557 s | 398 s |
| Obby | Second 72 | `fe83d9aaa` | 233 s, 89% | 280 s, 94% | 331 s, 92% |
| Obby | These 72 | `09e127992` | 178 s, 92% | 524 s, 95% | 348 s, 92% |
| Sword | First 72, set aside | `2dd223285` | 188 s | 150 s | 168 s |
| Sword | Second 72 | `fe83d9aaa` | 122 s, 94% | 151 s, 93% | 135 s, 93% |
| Sword | These 72 | `09e127992` | 110 s, 95% | 120 s, 94% | 136 s, 93% |
| Lost coins | First 72, set aside | `2dd223285` | 70 s | 77 s | 71 s |
| Lost coins | Second 72 | `fe83d9aaa` | 36 s, 100% | 56 s, 100% | 60 s, 100% |
| Lost coins | These 72 | `09e127992` | 33 s, 100% | 61 s, 100% | 51 s, 100% |
| Lag after 10 min | First 72, set aside | `2dd223285` | 127 s | 311 s | 170 s |
| Lag after 10 min | Second 72 | `fe83d9aaa` | 121 s, 100% | 238 s, 100% | 126 s, 100% |
| Lag after 10 min | These 72 | `09e127992` | 88 s, 100% | 293 s, 100% | 171 s, 100% |
| Pet shop | First 72, set aside | `2dd223285` | 514 s | 342 s | 481 s |
| Pet shop | Second 72 | `fe83d9aaa` | 305 s, 96% | 288 s, 94% | 280 s, 91% |
| Pet shop | Pet shop & Trading rerun | `1347037d9` | 269 s, 99% | 270 s, 94% | 268 s, 95% |
| Pet shop | These 72 | `09e127992` | 266 s, 98% | 294 s, 96% | 261 s, 96% |
| Trading | First 72, set aside | `2dd223285` | 552 s | 540 s | 439 s |
| Trading | Second 72 | `fe83d9aaa` | 1,174 s, 95% | 796 s, 93% | 314 s, 92% |
| Trading | Pet shop & Trading rerun | `1347037d9` | 369 s, 94% | 560 s, 94% | 312 s, 94% |
| Trading | These 72 | `09e127992` | 295 s, 95% | 539 s, 96% | 363 s, 96% |
| Shop on phones | First 72, set aside | `2dd223285` | 132 s | 230 s | 239 s |
| Shop on phones | Second 72 | `fe83d9aaa` | 99 s, 86% | 179 s, 86% | 191 s, 85% |
| Shop on phones | These 72 | `09e127992` | 79 s, 86% | 229 s, 87% | 162 s, 86% |

(First 72 had no quality scoring; raw data for the earlier sets lives in [`results-0.7.8-first.json`](results-0.7.8-first.json), [`results-0.7.8-second.json`](results-0.7.8-second.json), and [`results-0.7.8-again.json`](results-0.7.8-again.json).)

### What happened in the earlier 0.7.8 sets

**First 72 games (`2dd223285`, set aside):** Ran on December 27, 2026, partly with nine agents at once and partly while our own compiling used most of the processors. Under that load, recorded phone calls took Renium `46 s` instead of `22 s` on a quiet machine. Two round 3 Trading games (Studio MCP and `robloxstudio-mcp`) were never checked. All 72 were rerun with `fe83d9aaa` before anyone knew how the new ones would come out. (Before the first 72, a 47-game run was also discarded because the test experiences were named `"Private test place"`, causing Studio MCP to mistake the open place for another one.)

**Second 72 games (`fe83d9aaa`, December 27, 2026, `09:08:58` to `12:51:56 UTC+1`):**

- **Pass rates:** Renium **23 / 24**, Studio MCP **24 / 24**, `robloxstudio-mcp` **24 / 24**. The one failure was **Renium's Obby round 1** (`every stage can be done with normal jumps`): stage 8 had a 7-stud gap with a 5-stud rise, above the check's fixed 6.5-stud geometric limit. The agent had walked and jumped a character to the finish in a test, and the game still counts as failed (including after a solo recheck).
- **Faults in Renium during set 2:**
  - **Missing scripts in two-player tests:** players could join before the server loaded `PlayerModule`, `PlayerScriptsLoader`, and `RbxCharacterSounds`, so walking keys moved nobody and the camera did not follow (single-player tests and `0.7.7` were unaffected; the first 72 had the same bug). Fixed afterward in `6bfa7c75c` (`+1.2` to `1.7 s` per two-player start on Linux). In Pet shop, Renium's agents held `W` and lost about `35 s` in round 2 and up to `78 s` in round 3 looking for the cause; that time stays in the numbers.
  - **3,500-second wait hitting the 45-minute cap:** in Trading round 1, Renium's agent sent `wait 3500` intending `3.5 s` (standalone `wait` takes seconds, while `inp`'s `wait` takes milliseconds). Claude Code dropped the call after 30 minutes, the agent sent a restart and click, and Renium had not answered when the 45-minute limit ended the game (`2,697 s`; `$1.08` taken from Claude Code's session log because timed-out agents omit summary usage). In that same round, one Studio MCP `get_studio_state` call timed out after `960 s` (`1,503 s` total). In a post-hoc view leaving out Trading round 1 for all three tools (not the published result), totals were `1,415 s` Renium, `1,743 s` Studio MCP (`23%` faster), and `1,535 s` `robloxstudio-mcp` (`8%` faster).
- **Skipped Trading checks and follow-up passes:** the original Trading check asked for the second trade (cancel) and third trade (leave mid-trade) once with short waits; when a trade did not open, the checks behind it were skipped and the game still passed. In the counted first pass, `leaving mid-trade loses nothing` did not run in Renium rounds 1 and 2 (every check ran in all other games). All 18 Pet shop and Trading games were then rechecked with `6bfa7c75c` (still with that gap: `without cancelling` or `without leaving` on several games, leaving Renium round 2 missing `leaving` across both passes). Later that day, all 9 Trading games passed the complete 18-check suite (`6bfa7c75c`), with every trade opening on the first try.
- **First-check retries:** besides Obby round 1 Renium (failed again alone), Trading round 2 Renium (request did not arrive) and Trading round 2 `robloxstudio-mcp` (saves not loaded yet) passed on their solo rechecks.
- **Three interruptions and 14 set-aside runs** (12 games kept from before `09:42`, 6 between `09:52` and `10:04`, and 54 after `10:13`; average background load was `27` of 61 processors, 0 frozen Wines):
  - **Interruption 1 (`09:42` to `09:52`):** another program on the agents' machine killed all three Pet shop round 3 agents (`209.9 s` Renium, `202.2 s` `robloxstudio-mcp`, `210.5 s` Studio MCP), followed by a restart there. At `09:50`, a rule was added to rerun externally killed prompts with all three tools and to wait until that machine is reachable with `2.5 GB` free RAM.
  - **Interruption 2 (`10:04` to `10:13`):** Roblox rejected the runner's DataStore list request before a Coin game turn, ending round 2 Renium (`81.5 s`) and interrupting round 3 Studio MCP (the third game did not begin). Investigation found a runner bug where cleared saves stayed listed as pre-existing (one turn began with 10 coins from an earlier game). Leftover benchmark saves were cleared, the list logic was fixed, and the turn was rerun (the earlier three coin games used fresh names and were unaffected).
  - **Interruption 3 (`12:25` to `12:36`):** the agents' machine restarted for updates `46 s` into a Coin game turn, cutting off all three at `136.7 s` (round 1 Renium, round 2 Studio MCP, round 3 `robloxstudio-mcp`). The turn was rerun at `12:37`.
  - **Load reruns (outside those interruptions):** Lag round 3 was rerun because the agents' machine hit `>= 95%` CPU for about `80 s` (`86.2 s` Renium, `127.7 s` `robloxstudio-mcp`, `267.9 s` Studio MCP); Shop on phones round 1 was rerun because that machine had `< 0.3 GB` free RAM for `12 s` (`89.8 s` Renium, `253.6 s` `robloxstudio-mcp`, `190.0 s` Studio MCP).

**Pet shop and Trading rerun (`1347037d9`, 18 games, December 27, 2026, `16:41` to `18:12 UTC+1`):**

- Chosen after set 2's results were known because those two prompts showed the measured build's faults most: Trading hit the 3,500 s wait and refused `SEARCH`/`REPLACE` edits (which affected 8 of 24 Renium games in set 2), and Pet shop hit the missing two-player scripts. The other six prompts were not rerun on this build.
- Used the same prompt, places, model, effort, machine, and load rules, plus the stricter 18-check Trading suite. An earlier `14:10` start was stopped after two minutes for internet drops, and one Trading round 1 attempt (`16:42`: `418 s` Renium, `423 s` `robloxstudio-mcp`, `645 s` Studio MCP) was set aside for a ~`50 s` internet drop.
- All 18 games passed every check (Studio MCP Trading round 3 swapped in `5.2 s` under load and `3.5 s` alone). In these 18 games, Renium was `0%` faster than Studio MCP and `1%` slower than `robloxstudio-mcp` on Pet shop (`269 s` vs `270 s` vs `268 s`), and `52%` faster than Studio MCP and `18%` slower than `robloxstudio-mcp` on Trading (`369 s` vs `560 s` vs `312 s`).

### How `final-0.7.8` was run

- **Measured commit `09e127992`.** Before the first game, the runner checked that both binaries and the plugin matched that build (hashes are stored in `results.json` under `about.build`).
- **Eight changes in released `0.7.8` came after `09e127992`** and are not in these games:
  - `1845f129b`: a test that waits for a mesh its game created now ends.
  - `0ee1fb68d`: test players start early also on the first start in another place and the first with a phone.
  - `2fd62f10f`: Studio keeps skipping waits after about five two-player tests following an ordinary Play.
  - `14bc628b5`: `rbx iu` upload manifests also accept `.glb`, `.gltf`, and `.fbx` model files.
  - `31f8334d3`: what a new model holds is looked up only where Studio has the model.
  - `50d2190e7`: two versions of a store are compared without a table of unchanged rows.
  - `a3bdaa2e7`: on Windows, captures find the 3D view in one request (does not affect these Linux games).
  - `c2d4128eb`: memory of old versions of large stores is freed in the background, and a rename compares only what it moved.
  (No Renium game in this set ran more than two two-player tests or used `rbx iu`.)
- **Environment and tool setup:**
  - Linux with Studio `0.751.0.7511605` running in Wine (Vinegar), 61 processors, 198 GB RAM, one RTX 4090, one virtual screen per game. One Wine server was built with a repair for a fault that freezes every Studio in a Wine.
  - Renium ran as its native Linux binary; Studio MCP ran as the Windows binary bundled with Studio `0.751.0.7511605` inside Wine; `robloxstudio-mcp` `3.7.0` ran with `--auto-install-plugin --compact --defer-tools` (its README's Claude Code setup). Because `robloxstudio-mcp` supports Linux window screenshots only outside Flatpak, two small helpers made screenshots work here. Its video capture does not work on Linux. Renium's plugin was loaded alongside it because every game is opened and graded with Renium.
  - Each MCP server was already running and Studio was open with the place before the prompt arrived. The timer runs from the prompt to the agent's final word; saving and checking run afterward, outside the timer.
  - Agents (Claude Code `2.1.358`, `claude-opus-5-6`, effort `high`, no memory, shell on the game's machine, one tool each) ran on another computer about `0.26 s` round-trip away. Time spent only in transit is subtracted from `seconds` for all tools; `raw_seconds` keeps the full time.
  - Rounds 1, 2, and 3 were named `MyGame1`, `MyGame2`, and `MyGame3` (both place file and test experience) across all tools and prompts.
- **One prompt at a time, three tools side by side.** One game of each tool ran simultaneously, each in its own Wine and virtual screen, with no checks or quality plays running during timed games. Because Coin game runs share a test experience per round, the three run together came from the three different rounds (one of each tool), and their checks finished before the next three started. Shorter expected durations for Pet shop, Obby, and Coin game reduced wait time between prompts compared with set 2, cutting sign-in renewals without changing any game's timer.
- **Sign-in renewals beside timed games.** Studio sign-ins last 15 minutes in Wine and renew between prompts via a temporary Studio window (20 to 30 s). Two prompts overlapped renewals after the other two tools had already finished:
  - Obby round 3: all three renewed from `21:53:20` to `21:53:52` (up to 3 extra Studios, processors at most `48%` busy) beside Studio MCP's `616 s` game (agent active for about `20 s` during that window).
  - Coin game, second turn: one renewed from `22:42:50` to `22:43:14` beside robloxstudio-mcp's `150.8 s` game (`8%` CPU wait, passed all 12 checks).
  No rule repeats a prompt for sign-in renewals, so both games count.
- **Recorded-game check (alone vs three tools at once):** before set 2, the same recorded games were replayed alone and in this exact three-tool layout:

| Recorded game, whole time | Alone | All three at once |
|---|---:|---:|
| Renium, phone | 106.9 s | 106.5 s |
| Renium, sword | 137.1 s | 138.5 s |
| Studio MCP, phone | 227.4 s and 224.9 s | 229.3 s |
| Studio MCP, sword | 129.1 s | 128.3 s |
| robloxstudio-mcp, phone | 162.7 s | 155.2 s |
| robloxstudio-mcp, sword | 147.0 s | 148.5 s |

- **Other load on the machine:** together **12 to 28** of the 61 processors (`19` avg for Renium and Studio MCP, `20` avg for robloxstudio-mcp): about `11` belonged to another project at lowest priority, and `0` to `16` (`6` avg) to other work of ours on a Linux engine (set 2 averaged `27`). CPU wait (`cpu.pressure`) was **6% to 14%** (`9%` avg Renium, `8%` Studio MCP, `8%` robloxstudio-mcp). Graphics card utilization was **36% to 63%**. Longest memory stall: `0.0 s`. Frozen Wines: `0`.
- **Repeat rules (same as set 2):** a prompt runs again with all three tools (up to 4 retries at the end of the queue) if `cpu.pressure` exceeds **15%** on average during any game, or if a Wine freezes, Studio loses its sign-in, the graphics driver drops a Studio, free memory falls below 4 GB or memory stalls for 10 s, a game's Wine server is busy for 10 s, the network or Claude service stalls for 10 s, or the agents' machine is full for 10 s. External kills always rerun the prompt with all three tools. A prompt starts only while other work uses at most **30** processors (excluding the lowest-priority project). **Nothing was repeated or set aside in `final-0.7.8`.**
- **First-check retries (`first_checks` in `results.json`):** several checks run in parallel after the timed part. Any game that fails a check is checked once more alone at the end regardless of tool, and that second look counts. Four of the 72 games hit this and all four passed alone:

| Failed at the first look | First look measured | Solo recheck (counts) |
|---|---|---|
| Trading round 1, all three tools: items swap about 3 s after both are ready (`2.3 to 5 s` passes) | `5.4 s` Renium, `5.5 s` Studio MCP, `5.4 s` robloxstudio-mcp | `4.1 s`, `4.0 s`, `3.8 s` |
| Lag round 1, Renium: coins still spin | no turn seen, all 50 coins present | coins turn |

  During Trading round 1's first parallel check, processors were up to `83%` busy with heavy waiting, stretching the 3-second swap timer past 5 s.
- **Stricter Trading check:** `final-0.7.8` replaces `checks.py`'s trading checks with `trading_full.py`, asking for each trade up to three times and failing a dedicated check if it never opens (`a second trade opens`, `a third trade opens`: **18 checks** instead of `0.7.7`'s 16). Across all 72 games, **990 / 990** checks passed and **0** checks were skipped.

---

## Repeat run with Renium 0.7.9 (Linux)

On December 29 and 30, 2026, all 8 prompts were run again with published Renium `0.7.9` (`4975a67b9`), Studio MCP (bundled with Studio `0.751.0.7511605` in Wine), and `robloxstudio-mcp` `3.7.0`, using Claude Code `2.1.358` and Claude Opus 5.6 at `high` effort (3 rounds, 72 games). **Cost, tokens, calls, and quality are published here; times are not** because the Linux machine was heavily loaded with other work and only one game per prompt was timed in replay, so the speed comparison and charts stay on `0.7.8`.

Numbers: [`results-0.7.9.json`](results-0.7.9.json), tables: [`results-0.7.9.md`](results-0.7.9.md).

### Summary (one run of all 8 prompts, sum of the means)

| One run of all 8 prompts (0.7.8 in brackets) | Renium 0.7.9 | Studio MCP | robloxstudio-mcp |
|---|---:|---:|---:|
| Games passing every check | 24 / 24 | 24 / 24 | 24 / 24 |
| of them only on second check | 8 | 3 | 6 |
| Tool calls | 53.0 (38.3) | 341.0 (342.3) | 364.7 (308.0) |
| Tokens of tool calls and answers (`o200k_base`) | 82,431 (71,314) | 180,240 (180,039) | 115,092 (95,945) |
| Tokens read for the first time and written | 440,528 (404,787) | 684,881 (706,292) | 501,770 (461,284) |
| Tokens reread from the cache | 1,804,804 (1,261,600) | 7,739,278 (6,899,407) | 6,369,872 (4,991,151) |
| Cost at API list prices | $5.12 ($4.60) | $8.97 ($8.96) | $6.92 ($6.12) |
| Quality score (blind, Opus 5.6 judges) | 95.7% (0.7.8: 94.7%) | 94.8% | 94.5% |

Calls that did not reach the tool under test (such as Claude Code's built-in tools) accounted for **5 of 159** calls in Renium 0.7.9 games, **41 of 1,023** in Studio MCP games, and **59 of 1,094** in `robloxstudio-mcp` games.

**Against the other two tools:**

- **Cost:** Studio MCP cost **1.75x** as much (95% range `1.64` to `1.87`; `1.95x` in `0.7.8`), `robloxstudio-mcp` **1.35x** (`1.28` to `1.43`; `1.33x` in `0.7.8`).
- **Tool tokens:** Studio MCP used **2.19x** as many (95% range `2.00` to `2.39`; `2.52x` in `0.7.8`), `robloxstudio-mcp` **1.40x** (`1.28` to `1.53`; `1.35x` in `0.7.8`).
- **Quality:** Renium `0.7.9` minus Studio MCP is **+0.9 points** (95% range `+0.4` to `+1.5`; `4.3%` of 20,000 random deals are as large). Minus `robloxstudio-mcp` is **+1.2** (`+0.5` to `+1.9`; `1.2%`). Studio MCP minus `robloxstudio-mcp` is **+0.3** (`53%`). Both Renium leads depend on one scoring-script correction (below); without it, they are **+0.1** (`-1.4` to `+1.3`) and **+0.4** (`-1.1` to `+1.7`), no clear difference.

**Against Renium 0.7.8:**

- **Cost, tokens, and calls rose:** cost **+11%** (95% range `+7%` to `+16%`; `$0.29` of the `$0.52` rise is Trading, `$1.17` to `$1.46`), tool tokens **+16%**, and tool calls **+38%**. `robloxstudio-mcp` stayed on `3.7.0` and rose about as much (cost **+13%**, tokens **+20%**), while Studio MCP stayed flat (`$8.96` to `$8.97`, `180,039` to `180,240`). How much of Renium's rise is `0.7.9` and how much is the slow, full machine is not known.
- **Time:** not published. Replaying the same recorded calls side by side on 13 games took `1.9%` less with `0.7.9` (`-5.2%` to `+1.4%`, no difference). Play starts took **2.1 to 2.4x** as long there as on the `0.7.8` machine for all three tools, shrinking Renium's lead because most of Renium's testing calls include a Play start; leads from the two sets cannot be compared directly.
- **Quality:** **+0.9 points** (`+0.3` to `+1.5`; `3.5%` of 20,000 random deals, below the `5%` threshold set beforehand). See the breakdown and limits below.

### Per-prompt breakdown (0.7.9, times omitted)

| Prompt | Tool | Passed | Calls | Tool tokens | First-read and written tokens | Reread tokens | Cost | Quality |
|---|---|---:|---:|---:|---:|---:|---:|---:|
| Coin game | Renium 0.7.9 | 3 / 3 | 6.7 | 5,705 | 37,973 | 177,469 | $0.43 | 95% |
| Coin game | Studio MCP | 3 / 3 | 20.7 | 11,153 | 46,066 | 431,720 | $0.57 | 92% |
| Coin game | robloxstudio-mcp | 3 / 3 | 25.0 | 4,511 | 29,840 | 416,686 | $0.41 | 94% |
| Obby | Renium 0.7.9 | 3 / 3 | 7.0 | 7,063 | 56,590 | 161,797 | $0.67 | 94% |
| Obby | Studio MCP | 3 / 3 | 25.0 | 17,832 | 78,988 | 475,711 | $0.98 | 95% |
| Obby | robloxstudio-mcp | 3 / 3 | 53.3 | 21,844 | 90,209 | 675,689 | $1.21 | 94% |
| Sword | Renium 0.7.9 | 3 / 3 | 5.3 | 7,792 | 43,664 | 159,263 | $0.50 | 95% |
| Sword | Studio MCP | 3 / 3 | 33.7 | 19,324 | 75,042 | 441,734 | $0.87 | 94% |
| Sword | robloxstudio-mcp | 3 / 3 | 42.0 | 9,741 | 52,694 | 693,736 | $0.72 | 94% |
| Lost coins | Renium 0.7.9 | 3 / 3 | 4.3 | 5,045 | 23,839 | 127,177 | $0.24 | 100% |
| Lost coins | Studio MCP | 3 / 3 | 25.3 | 11,420 | 39,577 | 477,385 | $0.48 | 100% |
| Lost coins | robloxstudio-mcp | 3 / 3 | 19.0 | 5,240 | 22,797 | 268,565 | $0.28 | 100% |
| Lag after 10 min | Renium 0.7.9 | 3 / 3 | 4.3 | 7,579 | 29,136 | 109,563 | $0.29 | 100% |
| Lag after 10 min | Studio MCP | 3 / 3 | 28.0 | 15,743 | 49,735 | 433,013 | $0.58 | 100% |
| Lag after 10 min | robloxstudio-mcp | 3 / 3 | 29.7 | 9,109 | 32,534 | 473,657 | $0.42 | 100% |
| Pet shop | Renium 0.7.9 | 3 / 3 | 6.3 | 18,023 | 91,156 | 296,655 | $1.08 | 99% |
| Pet shop | Studio MCP | 3 / 3 | 48.0 | 29,051 | 111,327 | 1,001,508 | $1.44 | 94% |
| Pet shop | robloxstudio-mcp | 3 / 3 | 69.0 | 25,976 | 100,075 | 1,295,535 | $1.40 | 94% |
| Trading | Renium 0.7.9 | 3 / 3 | 15.0 | 25,601 | 117,079 | 645,402 | $1.46 | 95% |
| Trading | Studio MCP | 3 / 3 | 104.7 | 46,262 | 184,870 | 3,410,436 | $2.78 | 96% |
| Trading | robloxstudio-mcp | 3 / 3 | 86.7 | 26,521 | 115,338 | 1,888,945 | $1.72 | 93% |
| Shop on phones | Renium 0.7.9 | 3 / 3 | 4.0 | 5,622 | 41,091 | 127,479 | $0.44 | 87% |
| Shop on phones | Studio MCP | 3 / 3 | 55.7 | 29,455 | 99,276 | 1,067,771 | $1.26 | 87% |
| Shop on phones | robloxstudio-mcp | 3 / 3 | 40.0 | 12,151 | 58,283 | 657,059 | $0.75 | 86% |

### Quality score (0.7.9, 96 games judged together)

Played, judged, and opened on December 29, 2026 (key opened at `16:07 UTC+1`, after all 96 games had results). The 24 games of Renium `0.7.8` from `final-0.7.8` were played and judged again alongside the 72 new games. Numbers: [`quality/0.7.9/quality.json`](quality/0.7.9/quality.json), table: [`quality/0.7.9/quality.md`](quality/0.7.9/quality.md), rules set before the first game and every later change with its time: [`quality/0.7.9/plan.md`](quality/0.7.9/plan.md), corrections: [`quality/corrected-0.7.9.json`](quality/corrected-0.7.9.json), scripts: `python quality/0.7.9/compare.py 0.7.9 final-0.7.8` and `python quality/0.7.9/depends.py`.

- **Renium 0.7.9: 95.7%, Studio MCP: 94.8%, robloxstudio-mcp: 94.5%, Renium 0.7.8: 94.7%.**
- Asked for (scripted play): `99.8%`, `99.9%`, `99.6%`, and `99.6%` (`85` of `96` games hit everything asked for).
- Made well (three blind Opus 5.6 judges): `88.7%`, `86.2%`, `85.8%`, and `86.5%`.

| Prompt | Renium 0.7.9 | Studio MCP | robloxstudio-mcp | Renium 0.7.8 | Asked for | Made well |
|---|---:|---:|---:|---:|---|---|
| All prompts | 96% | 95% | 94% | 95% | 100% vs 100% vs 100% vs 100% | 89% vs 86% vs 86% vs 87% |
| Coin game | 95% | 92% | 94% | 95% | 100% vs 100% vs 100% vs 100% | 91% vs 84% vs 89% vs 91% |
| Obby | 94% | 95% | 94% | 89% | 100% vs 100% vs 100% vs 100% | 88% vs 90% vs 88% vs 79% |
| Sword | 95% | 94% | 94% | 95% | 100% vs 100% vs 100% vs 100% | 91% vs 88% vs 88% vs 90% |
| Lost coins | 100% | 100% | 100% | 100% | 100% vs 100% vs 100% vs 100% | nothing to see was asked for |
| Lag after 10 min | 100% | 100% | 100% | 100% | 100% vs 100% vs 100% vs 100% | nothing to see was asked for |
| Pet shop | 99% | 94% | 94% | 98% | 100% vs 100% vs 100% vs 100% | 97% vs 88% vs 88% vs 95% |
| Trading | 95% | 96% | 93% | 95% | 99% vs 100% vs 100% vs 100% | 91% vs 92% vs 87% vs 90% |
| Shop on phones | 87% | 87% | 86% | 86% | 100% vs 99% vs 97% vs 97% | 75% vs 75% vs 75% vs 75% |

**Why the `0.7.9` lead over `0.7.8` is narrow ("slightly better, mainly in the obby", not "better everywhere"):**

- **Depends on one scoring-script correction.** One Renium `0.7.9` obby built each checkpoint from two slabs. The script treated both as separate stages, tested half the course, and failed six checks the game passes (`74.4%` instead of `94.2%`). It was corrected with the key closed, tested on an older obby, and the game was played and judged again. With the uncorrected result, `0.7.9` minus `0.7.8` is **+0.1** (`-1.4` to `+1.4`), no difference.
- **More than half comes from the obby** (`93.9%` vs `89.4%`). All three `0.7.8` obbies scored below or level with `0.7.9` in "made well" (`75` to `85%` vs `85` to `90%`); one `0.7.8` obby has a huge red slab under the whole course. Without the obby, the difference is **+0.4** (`-0.2` to `+1.0`), not clear.
- **Other prompts:** in Shop on phones, two of three `0.7.9` shops had every button at 44 points or more vs none of `0.7.8`'s (`87.4%` vs `85.9%`). Pet shop was `98.6%` vs `97.5%` (and vs `94%` for both other tools), Sword `95.5%` vs `94.8%`, while Coin game, Trading, and both bug fixes were about even. Leaving out any single game keeps `0.7.9` vs `0.7.8` between `+0.8` and `+1.1`.
- **Measurement drift:** the same 24 games of `0.7.8` scored `95.1%` on December 27 and `94.7%` here (`0.7` points apart per game on average, `5.8` at most). The unchanged tools moved by `-0.3` (Studio MCP) and `+0.1` (`robloxstudio-mcp`).
- With the first, spoiled coin-game films, `0.7.9` minus Studio MCP is **+0.5** (`-0.3` to `+1.3`), not clear. With three games per prompt and tool, single prompts show a direction, not a result.

### Full disclosure for the 0.7.9 repeat

- **Why times are not published:** nine or six agents ran at once on a Linux machine kept full by other work (load `90` to `200` on `122` processors). One-game-per-prompt replays run on December 30 (`06:37` to `07:00`) ran on a newer Studio build (`0.751.0.7511608` vs `0.751.0.7511605` during the games), and `55` `robloxstudio-mcp`, `32` Studio MCP, and `10` Renium calls ended differently than in the games (estimated from each tool's other calls).
- **Discarded first Renium run:** Renium's first 24 games of `0.7.9` were discarded and rerun because the benchmark setup had omitted the guide Renium installs (noticed from token counts before any game had a score).
- **Second checks (`17` of `72`):** 17 games failed their first check on the full machine and passed the second, run with no other benchmark game beside it (`8` Renium, `3` Studio MCP, `6` `robloxstudio-mcp`). One check correction applied to all tools alike (two slabs forming one obby checkpoint count as one) turned one Renium `0.7.9` obby from failed to passed; its first check is among Renium's `8`.
- **Studio freezes:** Studio's window stood still for `125` to `205 s` inside calls in four Renium games (all three Trading rounds and one Pet shop round); this also happens with the other tools and with `0.7.8`.
- **Scoring-script corrections applied to all tools before the key opened** (in addition to the five from earlier sets): (1) the coin pick-up film starts `6` studs away instead of `9`; (2) the sword swing film lasts `1.3 s` instead of `0.8 s`; (3) captions of both films note that a delay comes from the test machine; (4) two stacked slabs count as one obby checkpoint.
- **26 of 96 games re-played and re-judged from scratch** (chosen by random name): all 12 coin games (five of them twice because the first new film was spoiled too), 11 sword games, the two-slab obby above, and two trading games (one `robloxstudio-mcp` game where Studio did not answer for `40 s` leaving four checks empty, and one Renium `0.7.8` game where the request did not appear in its first play, `80.0%` then `92.5%`). With the first result wherever one existed: **Renium 0.7.9 `93.8%`, Studio MCP `94.5%`, robloxstudio-mcp `92.9%`, Renium 0.7.8 `93.2%`**, and no clear difference anywhere. Most replays happened because machine load (`0.4` to `2.0` per processor) and Roblox rate-limiting spoiled the first coin and sword films before the pickup or swing ended; an earlier play start (`12:15` to `12:26`) was stopped for the same reason and counts for no tool.
- **How blind it was:** 24 non-Renium games (obby, shop on phones, lost coins, lag) were played before Renium's were ready, so the operator running plays and corrections knew those were not Renium's and could recognize the two-slab obby as from one of the two Renium versions (though not which). The judges knew nothing of it.
- **Judges, extra, and harness:** the score comes from the makers of Renium, using three blind calls of Claude Opus 5.6 (the model that built the games; `2.2` points apart on average, `15.0` at most). One Renium `0.7.9` trading game showed an unasked-for message repeating what the player had just done (counted as one small extra). Published Renium `0.7.9` drove Studio for all tools (earlier builds did so in previous sets). Two-player default-script loading was not recorded per start this time; tested separately on an older game with the same build, `5` of `5` starts were complete. Quality scores are separate from run times.
- **Seven rounds were made again with all three tools (`21` games: three obby and trading rounds, four lag and phone rounds):** the line between the agents' computer and the Studios was down for `20` to `86 s`, or that computer's processors were full for about `20 s`, while at least one game of the round was being made. They were set aside before any check.
- **Published files:** [`results-0.7.9.json`](results-0.7.9.json) holds every counted game with its first and second checks, and in `set_aside` the `21` games above and Renium's first `24`. Seconds are taken out of it because they do not count. The quality files are in [`quality/0.7.9/`](quality/0.7.9/), first results of replayed games included; the screenshots (~260 MB per set) are not published.

---

## Previous Benchmark: Renium 0.7.7 vs Studio MCP (Windows, December 25, 2026)

This earlier two-tool benchmark ran on a **Windows PC** rather than Linux. Keep its raw seconds separate from 0.7.8. Its published numbers are in [`results-0.7.7.json`](results-0.7.7.json) and [`results-0.7.7.md`](results-0.7.7.md).

All **48 runs finished and passed every check** (24 of 24 with Renium 0.7.7 and 24 of 24 with Studio MCP; 648 individual checks total, zero timeouts, zero agent errors). Across one run of all 8 prompts (sum of each prompt's 3-run mean), Renium 0.7.7 took **27m 25s** vs **35m 03s** (**28% faster**), used **79,541** vs **207,440** tool tokens (**2.6x more token efficient**, `o200k_base`), made **65** vs **342** tool calls (**5.3x fewer**), and cost **$5.10** vs **$9.90** at API list prices (**48% cheaper**).

| Item | Setting |
|---|---|
| Renium | `0.7.7` (published release, with matching `Renium.rbxm` Studio plugin) |
| Roblox Studio | `0.751.0.7511605` (with its bundled `StudioMCP.exe`) |
| Agent tool & model | Claude Code `2.1.358`, Claude Opus 5.6 (`claude-opus-5-6`), reasoning effort `high` |
| Prompts | 8 prompts, 3 fresh runs per prompt per tool (48 runs total) |
| Ordering | One agent at a time; both tools run a prompt in turn and alternate going first |
| Time limit | 45 minutes per run |
| Test PC | Windows, AMD Ryzen 9 9950X3D, NVIDIA RTX 4080 SUPER, 31 GB usable memory |
| PC state | Normal daily use (other programs and other Studio windows were open) |
| Result | 48 / 48 runs passed every check (`24 / 24` per tool), started December 25, 2026 |

![Making and fixing games: Renium 0.7.7 vs Roblox Studio MCP](../../.github/assets/benchmarks/ai-tasks-speed.png)

![Tool tokens per prompt: Renium 0.7.7 vs Roblox Studio MCP](../../.github/assets/benchmarks/ai-tasks-tokens.png)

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

### Context behind specific 0.7.7 prompt results

- **Lag after 10 min:** Part of the time difference came from how the agents chose to investigate, not tool speed alone. Across the three pairs, the Studio MCP agents spent **643 of their 838.2 s** waiting inside sampling loops they wrote themselves; the Renium agents shortened coin lifetime during Play and saw the leak within **11 to 21 s**. All times stay as measured for the whole task.
- **Trading (slower with Renium):** Renium averaged 624 s vs 482 s with Studio MCP (`0.8x`), using `1.7x` fewer tool tokens and `18` vs `83` tool calls. In rounds 1, 2, and 3, Renium's agents launched a two-player test **3, 7, and 7 times** (15 of those 17 starts succeeded, taking **25 to 69 s** each on this PC), whereas Studio MCP's agents launched one **2, 1, and 1 times** via Luau.
- **Sword (slower with Renium):** Renium took 147 s on average vs 127 s with Studio MCP (`0.9x`), while using `5.3x` fewer tool tokens (`4,687` vs `24,615`) and `7` vs `32` tool calls.
- **Coin game (older saves in both tools):** In round 2, Studio MCP picked the same DataStore and key (`"PlayerCoins"`) as round 1. That key already existed from an earlier December 22 test, so cleanup left it alone after round 1; round 2 loaded 11 coins, and its test raised that save to 14 before the agent switched to its own store (`"CoinGame1B22_Coins"`). In round 3, Studio MCP also chose `"Coins"`, saw two older keys there, and used a different key so it started from 0. With Renium, rounds 1 and 2 started from 0, but round 3 first used `"Coins"`, where a discarded earlier Renium run had left 4 coins under the same key. Because `--saves copy` starts from the real saves, the first Play test showed 4 coins instead of 0. The agent spotted it, traced the source, renamed its store to `"CoinGame1A23_Coins"`, and repeated the save test (0 to 3, then 3 after rejoining) inside its 95.1 s and 8 tool calls. Meanwhile, the copy kept the real save at 4 even though the test had reached 6. All six coin-game runs passed all 12 checks.
- **Pet shop (round 3, Renium):** One Play restart failed and the agent recovered with a fresh start; its 256.4 s include that recovery.
- **Obby (round 2, Studio MCP):** In the kept 594.3 s run, 280 s went to one client script that hit its time limit.

### How the 0.7.7 runs were executed, and every rule change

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

### Every 0.7.7 run set aside

These 11 finished runs are recorded in `set_aside` in [`results-0.7.7.json`](results-0.7.7.json) and excluded from the 0.7.7 numbers:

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

---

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
- For the **coin game** prompt in 0.7.7, each agent named its own DataStore. Before launching the agent, `bench.py` snapshotted existing DataStore keys outside `CoinIsland_*`; after grading, it deleted by key, not by store: any key that already existed stayed, and any key the run added was deleted, including inside a pre-existing store. For example, after Studio MCP's round 3, cleanup removed that run's new key from `"Coins"` and left the two older ones. Keys left by discarded runs also stayed, which is where Renium's 4 coins in round 3 came from (see [Context behind specific 0.7.7 prompt results](#context-behind-specific-077-prompt-results)).

## Same and different across the tools

### What is identical

- Exact prompt text (plus the one-line open-place note)
- Exact model (`claude-opus-5-6`), reasoning effort (`high`), and Claude Code version (`2.1.358`)
- Claude Code's normal built-in file and terminal tools
- No user-level settings or memories: `--setting-sources project`, `--strict-mcp-config`, `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`, and environment variables starting with `CLAUDE`, `RENIUM`, `ANTHROPIC`, `T3`, `MCP_`, `AI_AGENT`, or `BENCH` are stripped before launch
- `--dangerously-skip-permissions` so no agent stalls waiting for a manual prompt
- Same disallowed tools (`PushNotification`, `SendMessage`, `ListAgents`, `RemoteTrigger`, `CronCreate`, `ScheduleWakeup`, and `mcp__Roblox_Studio__submit_feedback`)
- Same 45-minute wall-clock timeout and same already-open `.rbxl` start place in Studio
- Working folder outside this repository (`BENCH_WORK` defaults to `<system temp>/renium-ai-tasks`) so no agent sees repository instruction files
- Same grading script and same rules for retries and metrics

### What is different

| Aspect | Renium setup | Studio MCP / robloxstudio-mcp setup |
|---|---|---|
| Working folder before the agent starts | A full Renium project copied from `src/`, initialized with `rbx init`, plus the built `.rbxl`. For Coin Island, all 10 scripts are already plain `.luau` files on disk. | Contains **only** the built `.rbxl` file. No extracted `.luau` scripts and no guide files. |
| Instructions loaded automatically | Because Claude Code runs with `--setting-sources project`, it automatically loads `CLAUDE.md` created by `rbx init`. That file inlines `RENIUM.md` (Renium's agent guide, including using `--saves copy` when testing saves) and `RENIUM/map.md` (a list of script paths and a two-level instance map generated by `rbx` commands), and points to `RENIUM/best-practices/` (`debugging`, `effects`, `gameplay`, `performance`, `refactoring`, `saves`, `security`, `ui`, `world`). | None beyond Claude Code's own defaults and the MCP server's tool definitions. |
| Tool access | Only the `renium` MCP server, plus the tested Renium binary directory at the front of `PATH` with `RENIUM_DAEMON_NAME` and `RENIUM_PLACE` set, so the agent can use MCP or `rbx` in the terminal. | Studio MCP: only `Roblox_Studio` (`StudioMCP.exe`). robloxstudio-mcp (in 0.7.8): only `@chrrxs/robloxstudio-mcp` `3.7.0` with `--auto-install-plugin --compact --defer-tools`. Any `renium` entries are removed from `PATH`. |
| Grading harness | Checks drive Studio through Renium. | Checks also drive Studio through Renium. |

Two things to keep in mind:

1. **This compares the full out-of-the-box workflow of each tool, not just raw MCP calls.** Part of any difference in speed, tokens, or cost may come from having `.luau` files on disk, `RENIUM.md` / `RENIUM/map.md` preloaded, `--saves copy`, and the `best-practices/` guides available to Renium.
2. **Renium itself runs the grading harness for every tool.** No agent ever sees `checks.py` or `studio.py`, and every finished `.rbxl` file goes through the exact same automated Play tests.

## How finished games are judged

After the timer stops, any running Play session is stopped, Studio is saved and closed, `final.rbxl` is copied, and a fresh copy is opened in Studio to run [`checks.py`](checks.py) (with `trading_full.py` replacing its trading checks in `final-0.7.8`).

- **Pass/fail rule:** A run passes only when every single automated check passes. All **72 / 72** kept games in `final-0.7.8` (**990 / 990** checks) and all **48 / 48** kept games in `0.7.7` (**648 / 648** checks) passed.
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
| **Trading** (`trading`) | 16 (0.7.7) / 18 (0.7.8) | Two-player local server with seeded saves (Player 1: 40 coins, 2 Party Hats, 1 Lantern; Player 2: 7 coins, 1 Speed Coil); clicking Player 2 shows `"Trade"`; Player 2 accepts; Player 1 adds Party Hat and Lantern and Player 2 sees both; Player 1 hits Ready; Player 2 adds Speed Coil and Player 1 sees it; waiting 4.5 s confirms changing the offer un-readied both (no swap yet); Player 1 hits Ready again and items swap in 2.3 to 5.0 s; exact items moved and coins untouched; cancelling a second trade keeps everything; Player 2 leaving mid-trade loses nothing for Player 1; both final inventories match DataStore saves. In `final-0.7.8`, `trading_full.py` also adds `a second trade opens` and `a third trade opens` (retrying each request up to 3 times). | Enforcing the 4-item maximum; clicking Decline on the trade request; attempting to add unowned items; exploit fuzzing; whether anything extra was added. Both test-player windows are temporarily resized to `1700x1150` behind other windows during the test and restored afterward. |
| **Shop on phones** (`phone`) | 26 | Seeds 1,000 coins and runs 3 screen modes: `iPhone 14` **landscape**, `iPhone 7` **landscape**, and desktop. In each mode: shop button on screen; nothing hangs off-screen (outside a `ScrollingFrame` and ignoring full-screen backdrops); text is at least 9 px (after `UIScale`, or `TextBounds.Y` when `TextScaled`) and not cut off (`TextFits` for text with letters); buttons do not overlap (>2 px tolerance); all 6 items are reachable (in a `ScrollingFrame` or on screen); buy buttons are at least 24 px tall on phones; buying the 25-coin item works; close button is on screen (and at least 28x28 px on phones); clicking close hides all buy buttons. | **Portrait mode is not tested** on either phone (only landscape). Aesthetic quality is not scored automatically (screenshots are saved for visual inspection). |

## How time, tokens, calls, and cost are measured

[`report.py`](report.py) reads every finished run's `result.json` and `stream.jsonl` to produce `report.json`, [`publish.py`](publish.py) writes `results.json` and `results.md`, and [`chart.py`](chart.py) draws the PNG charts.

- **`seconds` (time):** Wall-clock seconds from starting Claude Code until it exits. Does **not** include preparing the start place, opening Studio, saving and closing Studio afterward, or running the checks. In `final-0.7.8`, time spent only in transit between the agents' machine and the game machine (`~0.26 s` round-trip) is subtracted for all tools (`raw_seconds` keeps it).
- **`calls` (tool calls):** Every `tool_use` entry Claude made during the run, including Claude Code's own built-in tools (such as `ToolSearch` or reading files).
- **`through` / `tool_tokens`:** Every tool call Claude wrote (name plus JSON arguments) plus every text result returned to it, counted with OpenAI's `o200k_base` tokenizer (`tiktoken`) so all tools use the same ruler. Images returned by tools are left out of this count and counted separately under `pictures`. Note that `o200k_base` is a neutral common tokenizer, not Claude's own internal tokenizer. Tool descriptions are counted in first-read tokens, not here.
- **`billed` / `billed_tokens`:** What Claude Code itself reports for the run: `input_tokens + cache_creation_input_tokens + output_tokens`. Cached input tokens read again (`cache_read_input_tokens`) are listed separately as **`reread` / `reread_tokens`**.
- **`cost` (API list price):** `total_cost_usd` reported by Claude Code, covering everything Claude read and wrote at API list prices (including cached reads).

### Totals, ratios, and headline formulas

- **Means and sums:** Every kept run is included in its prompt's 3-run arithmetic mean (all 72 kept runs in 0.7.8 and all 48 kept runs in 0.7.7 passed). The headline total ("one run of all 8 prompts") is the sum of those 8 prompt means.
- **Ratios:** `other_tool / Renium`. Above `1.0x` means the other tool took more time or tokens than Renium; below `1.0x` means Renium took more.
- **Headline percentages:**
  - `X% faster` is `round((total_other_seconds / total_renium_seconds - 1) * 100)`. In `final-0.7.8`: `2159.0 / 1146.4 - 1 = 88.3%` (`88% faster` vs Studio MCP, or `46.9%` less time) and `1608.0 / 1146.4 - 1 = 40.3%` (`40% faster` vs robloxstudio-mcp, or `28.7%` less time). In `0.7.7`: `2102.8 / 1644.6 - 1 = 27.9%` (`28% faster`, or `21.8%` less time).
  - `X.Xx` token ratio is `total_other_through / total_renium_through`. In `final-0.7.8`: `180,039 / 71,314 = 2.52` (shown as `2.5x`) vs Studio MCP and `95,945 / 71,314 = 1.345` (shown as `1.3x`) vs robloxstudio-mcp.
  - `X% cheaper` is `round((1 - total_renium_cost / total_other_cost) * 100)`. In `final-0.7.8`: `49% cheaper` vs Studio MCP (`$4.60` vs `$8.96`) and `25% cheaper` vs robloxstudio-mcp (`$4.60` vs `$6.12`).

## Files in this folder

| File | What it does |
|---|---|
| [`tasks.json`](tasks.json) | All 8 prompts word for word, their start places, file names, and check names. |
| [`src/`](src/) | The two start places (`baseplate` and `game`, Coin Island) as Renium projects. |
| [`build_places.py`](build_places.py) | Copies a start place, injects the bug for `saves` or `lag`, and writes a unique `DataStoreName` for Coin Island runs. |
| [`bench.py`](bench.py) | Windows runner for one prompt with one tool: builds the place, opens Studio, launches Claude Code, monitors system load, saves `final.rbxl`, and runs the checks. |
| [`rounds.py`](rounds.py) | Windows runner for all 8 prompts across multiple rounds, one agent at a time, alternating which tool goes first, with the start gate and low-memory redo rule. |
| [`checks.py`](checks.py) | Plays each finished place like a player and records pass/fail for every check plus screenshots. |
| [`trading_full.py`](trading_full.py) | Stricter 18-check Trading suite used in `final-0.7.8` and the Pet shop & Trading rerun. |
| [`checks79.py`](checks79.py) | The checks of the 0.7.9 repeat's second look: `trading_full.py` plus the correction that two stacked slabs are one obby checkpoint. |
| [`studio.py`](studio.py) | Drives Roblox Studio through Renium for the checks (never seen by the agents). |
| [`report.py`](report.py) | Counts time, cost, tool calls, and both token measures from `result.json` and `stream.jsonl`, and writes `report.json`. |
| [`publish.py`](publish.py) | Exports `results.json` (every kept and set-aside run's numbers and checks, no transcripts) and `results.md`. |
| [`results.json`](results.json) | Published numbers, telemetry, and per-check pass/fail booleans for **`final-0.7.8`** (72 kept runs). |
| [`results.md`](results.md) | Published summary and per-prompt tables for **`final-0.7.8`**. |
| [`results-0.7.9.json`](results-0.7.9.json) | Published numbers and per-check pass/fail booleans for the **0.7.9 repeat** (72 kept, 45 set aside), without times. |
| [`results-0.7.9.md`](results-0.7.9.md) | Published summary, per-prompt, and set-aside tables for the **0.7.9 repeat**, without times. |
| [`results-0.7.8-first.json`](results-0.7.8-first.json) | Published data for the first 0.7.8 set (`2dd223285`, set aside). |
| [`results-0.7.8-second.json`](results-0.7.8-second.json) | Published data for the second 0.7.8 set (`fe83d9aaa`). |
| [`results-0.7.8-again.json`](results-0.7.8-again.json) | Published data for the 18-game Pet shop & Trading rerun (`1347037d9`). |
| [`results-0.7.7.json`](results-0.7.7.json) | Published numbers, telemetry, and per-check pass/fail booleans for the **0.7.7 Windows** run (48 kept, 11 set aside). |
| [`results-0.7.7.md`](results-0.7.7.md) | Published summary, per-prompt, and set-aside tables for the **0.7.7 Windows** run. |
| [`quality/`](quality/) | Quality scoring rules, scripts, method, corrections, scores, keys, and all judgements (including `set-aside/`); the screenshots the judges saw (~260 MB per 72-game set) are not published. |
| [`chart.py`](chart.py) | Renders the speed and token PNG/HTML charts from `report.json`. |
| [`chart.css`](chart.css) | Stylesheet used by `chart.py`. |

## Check the results or run it again

### What each raw run saves

Inside `<RESULTS>/<task>-<tool>-<round>/`, each raw run keeps:

- `result.json`: pass/fail, every check row with details, `game_errors`, `seconds` (and `raw_seconds` in `final-0.7.8`), `tool_calls`, `turns`, `cost`, `usage`, `models`, `timed_out`, `error`, `lowest_free_gb`, `low_memory_seconds`, `own_test_studios`, `cpu_percent`, `build_share`, `store`, and exit code (`first_checks` too in `final-0.7.8` when rechecked).
- `stream.jsonl`: full timestamped Claude Code event stream (every tool call and answer).
- `prompt.txt`, `mcp.json`, `stderr.txt`, `agent.json`: exact prompt sent, MCP config, CLI stderr, and saved agent stats written immediately when the agent exits.
- `start.rbxl` and `final.rbxl`: exact place before and after the agent worked.
- `folder/` and `source/`: the agent's final working folder and the generated start project.
- `played-<timestamp>/`: copy of `final.rbxl` used during checking.
- `checks/`: Renium project wrapper and screenshots saved by `checks.py` (such as `play.png`, phone shop captures, and trade captures).

The published result files (`results.json`, `results-0.7.9.json`, `results-0.7.8-*.json`, and `results-0.7.7.json`) strip transcripts and private environment details while preserving `about`, every run's metrics and check outcomes, and `set_aside`. The [`quality/`](quality/) folder publishes the rules, scripts, method, corrections, scores, keys, and judgements, but not the pictures the judges saw (about 260 MB per 72-game set).

### Requirements to run the Windows scripts yourself

The checked-in runner scripts (`bench.py`, `rounds.py`, `studio.py`) are written for **Windows** (they use `GlobalMemoryStatusEx`, Win32 window sizing, `taskkill`, `cmd.exe`, and `%LOCALAPPDATA%\Roblox\mcp.bat`). You need:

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
