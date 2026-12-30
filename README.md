<p align="right">
<a href="https://github.com/Superwheat/renium"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/icon-white.png"><source media="(prefers-color-scheme: light)" srcset=".github/assets/icon-black.png"><img align="left" src=".github/assets/icon-white.png" width="36" alt="Renium"></picture></a>
<a href="https://renium.wiki/"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/readme/link-website-dark.svg"><img alt="Website" src=".github/assets/readme/link-website-light.svg"></picture></a>
<a href="tools/renium/README.md"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/readme/link-docs-dark.svg"><img alt="CLI Docs" src=".github/assets/readme/link-docs-light.svg"></picture></a>
<a href="https://discord.gg/wwTFHSSNn3"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/readme/link-discord-dark.svg"><img alt="Discord" src=".github/assets/readme/link-discord-light.svg"></picture></a>
<a href="https://github.com/Superwheat/renium/releases/latest"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/readme/link-download-dark.svg"><img alt="Download" src=".github/assets/readme/link-download-light.svg"></picture></a>
</p>

<div align="center">

# Full two-way sync and Roblox Studio MCP automation.

_Your AI agent can do everything in Studio, even what Studio MCP can’t: protected properties/functions, offline edits, Git._

**88% faster** and **2.5× more token efficient** than the default Roblox Studio MCP, and **40% faster** and **1.3× more token efficient** than [robloxstudio-mcp](https://github.com/Chrrxs/robloxstudio-mcp) in [real game tasks](#built-for-ai-agents-and-efficient-playtests).

Already on Rojo? Keep `default.project.json` and [switch in one line](#switching-from-rojo).

[![GitHub Release](https://github.com/Superwheat/renium/raw/badges/release.svg)](https://github.com/Superwheat/renium/releases/latest) [![Studio Canary](https://github.com/Superwheat/renium/raw/badges/canary.svg)](https://github.com/Superwheat/renium/actions/workflows/native-canary.yml) [![Discord](.github/assets/readme/badge-discord.svg)](https://discord.gg/wwTFHSSNn3)

---

### Native speed at any scale

<img src=".github/assets/benchmarks/tool-comparison-speed-memory.png" width="100%" alt="Sync and build comparison. Live Studio sync on a 202,552-instance place (Windows, November 2026): Renium 0.6.18 pulled in 2.27 s and pushed in 7.39 s; Argon 2.0.29 stopped after 55 s and ran out of memory at 6.9 GB; Rojo 7.7.1 ran out of memory after 21 s. Offline .rbxl import and build on a 208,921-instance public place (MacBook Pro M1 Pro, December 2026): Renium 0.7.7 imported in 1.21 s and built in 0.80 s; Rojo 7.8.1 failed on the unmodified place in 2.46 s, imported in 3.59 s with 2,480 names changed, and built in 1.68 s; Argon 2.0.29 built Rojo's project in 3.23 s with references missing and has no import.">

</div>

Renium transfers a whole place in Studio’s binary format. In our November 2026 **202,552-instance** Windows test, Renium 0.6.18 pulled the place in **2.27 s** and pushed it into an empty Studio window in **7.39 s**, with a single script edit reaching Studio in **0.19 s**. In December 2026 offline tests on a **208,921-instance** public place (MacBook Pro M1 Pro), Renium 0.7.7 imported the `.rbxl` in **1.21 s** and built it in **0.80 s**.

<details>
<summary>All timings, peak memory, and comparisons with Argon and Rojo</summary>

<br/>

![Renium 0.6.18 sync times and peak memory on a 202,552-instance place](.github/assets/benchmarks/renium-202k-operations.png)

| Operation (Renium 0.6.18, Nov 2026) | Median time | Peak memory |
|---|---|---|
| Check for changes before a push | 0.11 s | 0.31 GiB |
| Push one script | 0.19 s | 0.36 GiB |
| Push one property | 0.25 s | 0.36 GiB |
| Push 500 changed parts | 0.27 s | 0.35 GiB |
| Pull one property | 0.42 s | 0.44 GiB |
| Start Live Sync | 0.47 s | 0.36 GiB |
| Push 200 scripts | 0.54 s | 0.34 GiB |
| Clear a 64-stud Terrain cube | 0.81 s | 0.51 GiB |
| Fill the same region with rock | 0.90 s | 0.63 GiB |
| Save and close Studio (`rbx sx --save`) | 2.15 s | 1.13 GiB |
| Pull into an empty project | 2.27 s | 0.93 GiB |
| Push into an empty place | 7.39 s | 1.21 GiB |
| Read the result back in the background | 3.20 s | 0.99 GiB |

Live sync numbers above are from November 2026 on Windows x64 with Studio 0.750.0.7502041 (medians of three runs; peak memory is the largest working set of either the CLI or its daemon, excluding Studio). Live sync has not yet been re-measured on Renium 0.7.7.

**Live Studio sync (November 2026, 202,552-instance place, Windows)**

| Operation | Renium 0.6.18 | Argon 2.0.29 | Rojo 7.7.1 |
|---|---|---|---|
| Studio → files | ✅ 2.27 s · 0.93 GiB | ❌ Stopped after 55 s | ❌ Two-way sync hit out of memory after 21 s, wrote nothing |
| Files → Studio | ✅ 7.39 s · 1.21 GiB | ❌ Out of memory at 6.9 GB | ❌ Out of memory after 21 s |

**Offline `.rbxl` import and build (December 2026, 208,921-instance public place, MacBook Pro M1 Pro)**

| Operation | Renium 0.7.7 | Argon 2.0.29 | Rojo 7.8.1 |
|---|---|---|---|
| Import `.rbxl` | ✅ 1.21 s · 0.68 GiB | ❌ No import | ⚠️ Failed in 2.46 s as is; 3.59 s · 2.47 GiB with 2,480 names changed |
| Build `.rbxl` | ✅ 0.80 s · 0.90 GiB | ⚠️ 3.23 s · 2.17 GiB from Rojo's project (part references missing) | ✅ 1.68 s · 2.18 GiB (from the renamed copy) |

A Renium build restores all 208,921 instances of the public place and every property value except 10 out of 7.1 million. Because `Chat`, `HttpService`, and `InsertService` are read from the original `.rbxl`, building without that file omits them. In a December 2026 Mac push of the 202,552-instance place, Renium 0.7.7 left 482 properties unwritten and flagged them in its output.

</details>

---

<div align="center">

### Built for AI agents and efficient playtests

<img src=".github/assets/benchmarks/ai-tasks-speed-0.7.8.png" width="100%" alt="Making and fixing games with Renium 0.7.8 vs Studio MCP and robloxstudio-mcp across 8 prompts, 3 runs each per tool with Claude Opus 5.6 at high effort. All 72 runs passed every check. Renium took 19.1 min vs 36.0 min (88% faster) and 26.8 min (40% faster), used 71.3k vs 180k (2.5x) and 95.9k (1.3x) tool tokens, and scored 95% quality vs 95% and 94% (no clear difference).">

| One run of all 8 prompts (sum of means, Dec 27, 2026, Linux) | Renium 0.7.8 | Studio MCP | [robloxstudio-mcp](https://github.com/Chrrxs/robloxstudio-mcp) |
|---|---:|---:|---:|
| Games passing every check | 24 / 24 | 24 / 24 | 24 / 24 |
| Time | 1,146 s (19.1 min) | 2,159 s (36.0 min, 88% slower) | 1,608 s (26.8 min, 40% slower) |
| Tool tokens (`o200k_base`) | 71,314 | 180,039 (2.5×) | 95,945 (1.3×) |
| Tool calls | 38 | 342 | 308 |
| Cost at API list prices | $4.60 | $8.96 | $6.12 |
| Quality score (blind, Opus 5.6 judges) | 95.1% | 95.1% | 94.4% |

<div align="left">

```bash
# Launch Studio in the background and pull a published place into local files
rbx so 1234567890
rbx pl

# Push an edited script and write a protected mesh property
rbx ps src/ServerScriptService/ShopHandler.server.luau
rbx bs Workspace BossMesh -p 'MeshId="rbxassetid://1818"' --push

# Start two clients, buy an item as player one, then check for errors
rbx play -s --players 2
rbx inp -p 1 wait-for "Main.Shop.Open" click "Main.Shop.Open" click "Main.Shop.Buy" --shot
rbx play -x --errors
```

</div>

</div>

Roblox’s Studio MCP (50 tools in Studio 0.751) works only inside an open Studio window. Renium gives agents **one MCP tool** for the whole job, from place files to playtests to publishing, including everything Studio MCP can’t do:

- **Keeps the whole place in Git**, including properties closed to plugins (`MeshId`), Terrain voxels, unions, and collision hulls.
- **Works with Studio closed.** Import, search, edit, and build a saved `.rbxl` with no Studio running.
- **Starts and closes Studio itself**, in the background, including the startup dialogs.
- **Runs multiplayer tests in one command**, with Luau and input on each client. Studio MCP has no tool for it.
- **Sends touch, gamepad, and drag input** without taking focus. Studio MCP sends mouse, one-finger drag, and keys (no gamepad).
- **Records Edit and Play at 60 FPS in up to 4K** with game audio while your speakers stay muted. Studio MCP records playtests only.
- **Stops runaway Luau.** Studio MCP’s `execute_luau` freezes Studio until the code yields.
- **Searches without caps.** Studio MCP stops at 50 grep matches, 10 script results, and 200 tree rows.

In December 2026, we ran Claude Opus 5.6 at high effort on the same 8 prompts three times per tool on Linux (Studio 0.751 in Wine); all 72 games passed every check. Renium 0.7.8 finished in **1,146 s** with **71,314 tool tokens**, ahead of Studio MCP (**2,159 s**, **180,039 tokens**) and robloxstudio-mcp 3.7.0 (**1,608 s**, **95,945 tokens**). Renium was slower than robloxstudio-mcp on one prompt (Pet shop: 266 s vs 261 s after subtracting network waits; 275.5 s vs 281.8 s by the clock). Blind quality scores from three Claude Opus 5.6 judges showed no clear difference (**95.1%**, **95.1%**, and **94.4%**), and with the first result of one re-judged Renium game they would be **94.5%**, **95.1%**, and **94.4%** (Studio MCP ahead). This is the third 0.7.8 set: after Renium trailed robloxstudio-mcp in the second set, Renium and its guides were improved on these prompts before rerunning, and Renium starts with local script files and guides while the other two start with the place alone. See [every prompt, earlier set, change, quality score, and full disclosure](benchmarks/ai-tasks/README.md).

**Repeat run with Renium 0.7.9 (December 29 and 30, 2026, Linux):** same 8 prompts, 3 rounds, Claude Opus 5.6 at high effort. Speed stays on the 0.7.8 set above because the Linux machine was heavily loaded with other work and only one game per prompt was timed.

| One run of all 8 prompts (sum of means; 0.7.8 in brackets) | Renium 0.7.9 | Studio MCP | [robloxstudio-mcp](https://github.com/Chrrxs/robloxstudio-mcp) |
|---|---:|---:|---:|
| Games passing every check | 24 / 24 | 24 / 24 | 24 / 24 |
| of them only on second check | 8 | 3 | 6 |
| Tool tokens (`o200k_base`) | 82,431 (71,314) | 180,240 (180,039) | 115,092 (95,945) |
| Tool calls | 53 (38) | 341 (342) | 365 (308) |
| Cost at API list prices | $5.12 ($4.60) | $8.97 ($8.96) | $6.92 ($6.12) |
| Quality score (blind, Opus 5.6 judges) | 95.7% (0.7.8: 94.7%) | 94.8% | 94.5% |

All 72 games passed, **17** of them only when checked a second time without other benchmark games running beside them (one check correction counting two slabs as one checkpoint turned one Renium obby from failed to passed). Renium 0.7.9 cost **$5.12** (+11% vs 0.7.8's `$4.60`; `$0.29` of the `$0.52` rise is Trading) and used **82,431** tool tokens (+16%) and **53** calls (+38%); Studio MCP stayed flat (`$8.97`, `180,240` tokens; 1.75× cost and 2.19× tokens vs Renium 0.7.9), while `robloxstudio-mcp` 3.7.0 rose about as much without a new version (`$6.92`, +13%; `115,092` tokens, +20%; 1.35× cost and 1.40× tokens), so how much of Renium's rise is 0.7.9 vs the loaded machine is not known. Re-judged together across 96 games (including the 24 games of 0.7.8), Renium 0.7.9 scored **95.7%** vs **94.7%** (0.7.8), **94.8%** (Studio MCP), and **94.5%** (robloxstudio-mcp). That small lead (**+0.9** vs 0.7.8, mainly the obby at **93.9%** vs **89.4%**; **+0.9** vs Studio MCP; **+1.2** vs robloxstudio-mcp) depends on one scoring-script correction for a Renium obby built with two-slab checkpoints (74.4% to 94.2%); without it, there is no clear difference (**+0.1** vs 0.7.8, **+0.1** vs Studio MCP, **+0.4** vs robloxstudio-mcp). Without the obby, 0.7.9 vs 0.7.8 is **+0.4** (-0.2 to +1.0, not clear). On the busy machine, 26 of the 96 games were re-played and re-judged (with first results wherever one existed: **93.8%**, **94.5%**, **92.9%**, and **93.2%** for 0.7.8, no clear difference anywhere); Renium's first 24 runs of 0.7.9 were discarded and rerun because the setup omitted Renium's guide; the judges were three blind calls of Claude Opus 5.6 (same model that built the games), while the operator running plays knew the first 24 non-Renium games were not Renium's; and Renium 0.7.9 drove Studio for all tools (where Studio froze for 125 to 205 s in four Renium games, also seen with other tools and 0.7.8).

<details>
<summary>Tool tokens, calls, cost, and quality per prompt (0.7.8)</summary>

<br/>

![Making and fixing games: tool tokens per prompt for Renium 0.7.8 vs Studio MCP and robloxstudio-mcp. Renium used 71.3k tokens vs 180k (2.5x) and 95.9k (1.3x), 38 tool calls vs 342 and 308, $4.60 vs $8.96 (49% cheaper) and $6.12 (25% cheaper), and scored 95% quality vs 95% and 94%.](.github/assets/benchmarks/ai-tasks-tokens-0.7.8.png)

</details>

<details>
<summary>Previous benchmark: Renium 0.7.7 vs Studio MCP (Windows, December 25, 2026)</summary>

<br/>

Ran on a Windows PC rather than Linux, so compare each tool's lead inside its own benchmark rather than raw seconds across the two. All 48 games passed every check: Renium 0.7.7 took **27.4 min** and **79.5k tool tokens** vs Studio MCP **35.0 min** and **207k tool tokens** (**28% faster**, **2.6× more token efficient**).

![Making and fixing games with Renium 0.7.7 vs Roblox Studio MCP across 8 prompts, 3 runs each per tool with Claude Opus 5.6 at high effort. All 48 runs passed every check. Renium took 27.4 min vs 35.0 min (28% faster) and used 79.5k vs 207k tool tokens (2.6x more token efficient).](.github/assets/benchmarks/ai-tasks-speed.png)

![Tool tokens per prompt for Renium 0.7.7 vs Roblox Studio MCP: 79.5k vs 207k tool tokens (2.6x more token efficient), 65 vs 342 tool calls, $5.10 vs $9.90 API list prices.](.github/assets/benchmarks/ai-tasks-tokens.png)

</details>

---

<div align="center">

### Sync everything Studio actually saves

<img src=".github/assets/benchmarks/tool-comparison-disk-size.png" width="100%" alt="Project size on disk for a 202,552-instance, 37.09 MB place with 742 scripts. Renium 0.7.7 took 27.45 MB (18 stores and 684 scripts, excluding its regenerated 9.67 MB editor sourcemap). Rojo 7.8.1 took 153 MB across 9,742 files after renaming 13,634 instances, with 325 of 742 scripts inside .rbxm files. In November 2026, Argon 2.0.29 stopped after 9,952 files.">

</div>

Scripts remain plain `.luau` files, while compressed stores hold the rest of the place for Git diffs and merges. Our 37.09 MB place drops to **27.45 MB** (**0.74×**) across **18 stores** and **684 scripts**, leaving out the regenerated 9.67 MB editor `sourcemap.json`. The remaining 58 scripts sit in `Chat` and `HttpService`, which stay inside the imported `.rbxl`.

| Capability | Renium | Rojo | Argon | Studio MCP | [robloxstudio-mcp](https://github.com/Chrrxs/robloxstudio-mcp) |
|---|---|---|---|---|---|
| Sync to local files & Git | ✅ Two-way + merge | ⚠️ Files → Studio; two-way only for existing script text (stops if Workspace is in project) | ✅ Two-way | ❌ Direct edits only | ❌ Direct edits only |
| Properties closed to plugins (`MeshId`) | ✅ Read & write | ⚠️ Files → Studio & offline only | ✅ Read & write | ⚠️ Read only | ⚠️ Read only |
| Terrain voxels, collision hulls & unions | ✅ Full two-way | ⚠️ Hulls & unions files → Studio; voxels offline only | ❌ `MaterialColors` only | ❌ | ⚠️ Unions & hulls via `.rbxm`; no Terrain |
| Whole-place sync (202k instances, Nov 2026) | ✅ 2.27 s pull, 7.39 s push (0.6.18) | ❌ Out of memory (7.7.1) | ❌ Stopped / out of memory | ❌ | ❌ `.rbxm` export & import only |
| Project size (202k instances) | ✅ 27.45 MB (37.12 MB with sourcemap) | ⚠️ 153 MB in 9,742 files (renamed copy) | ❌ Stopped at 9,952 files (November 2026) | ❌ | ❌ |
| Offline `.rbxl` import & build (209k public place, Dec 2026) | ✅ 1.21 s, 0.80 s (0.7.7) | ⚠️ 3.59 s, 1.68 s (2,480 names changed) | ⚠️ 3.23 s build of Rojo's project (references missing); no import | ❌ Needs Studio open | ❌ Needs Studio open |
| Touch, gamepad & drag input in the background | ✅ Keeps focus on your work | ❌ | ❌ | ⚠️ Mouse & one-finger drag, keys; no gamepad | ⚠️ Mouse drag, keys & taps; no gamepad |
| 60 FPS video with game audio while muted | ✅ Windows, Edit & Play | ❌ | ❌ | ⚠️ Playtest video only; no audio control | ⚠️ 60 FPS in front, 15 behind; no audio |
| Multiplayer playtests & per-client Luau | ✅ One command | ❌ | ⚠️ Starts playtest; Luau in Edit only | ⚠️ No tool; scripted through Luau | ✅ Own tool (up to 8 per docs) |

Live sync timings: November 2026 (Renium 0.6.18, Argon 2.0.29, Rojo 7.7.1). Size: 202,552-instance place (Renium 0.7.7, Rojo 7.8.1; Argon 2.0.29 in November 2026). Offline: December 2026, 208,921-instance public place on MacBook Pro M1 Pro. Studio MCP and robloxstudio-mcp 3.7.0: Studio 0.751 on Linux under Wine, December 2026 (Windows/macOS, Studio MCP video, and robloxstudio-mcp's 8-player limit from their docs; robloxstudio-mcp's multiplayer start finished in 1 of 3 tries under Wine, and adding/removing players was not proven).

---

## Switching from Rojo

From 0.7.9, Renium runs directly inside a Rojo project. Run `rbx init` in the folder to write one short `renium.project.jsonc` pointing at `default.project.json`, so both tools read the same tree and teammates can stay on Rojo (run `rbx ir --apply` when the team leaves Rojo for good). Or put one line in `rokit.toml`, `aftman.toml`, or `foreman.toml` so scripts, tasks, and GitHub workflows calling `rojo` run Renium instead:

```toml
[tools]
rojo = "Superwheat/renium@0.8.0"
```

- **Rojo's commands work:** `init --kind`, `serve`, `build`, `sourcemap`, `syncback`, `upload` (with an Open Cloud key or `--cookie`), `fmt-project`, and `plugin install`, with no port to enter (the plugin connects on its own). Tested with Rokit, Aftman, and Foreman on Linux; mise also installs Renium.
- **Two-way sync into Rojo's files:** edits in Studio write back to scripts, `.meta.json`, `.model.json`, `.rbxm`, `.rbxmx`, `.txt`, `.csv`, and project-file values in Rojo's own formats, so Rojo still builds the project afterwards. `.jsonc` data, model, metadata, and project files are read wherever Rojo reads them, sibling folders like `"$path": "../shared"` work (including pulls, Live Sync, and undo), and symbolic links and Windows junctions (as pnpm makes them) are followed without an `.npmrc` setting. Live Sync keeps running when Git switches to a commit from before Renium. What only Renium can hold stays in `instances/`, which Rojo ignores.
- **Checked against Rojo 7.6.1 (Linux) and 7.8.1 (Windows):** across 50 project files from 25 public projects, wherever Rojo builds, Renium builds the same instances (including linked package folders with pnpm, plus `Lighting` and `TextChatService`). On every place project Rojo builds, pulling back unchanged changes no file, editing every script pulls each into its own file (688 of 688 in the largest), and Rojo builds it again.
- **Speed vs Rojo 7.8.1 (release builds, measured alone):** Roblox's game template rebuilds in **52 ms** on Linux (Rojo **54 ms**; 0.7.8 **151 ms**), **30 ms** on Mac (**28 ms**; **162 ms**), and **113 ms** on Windows (**165 ms**; **979 ms**); sourcemap in **47 / 26 / 121 ms** (Rojo **53 / 29 / 172 ms**); first build in **58 / 39 / 169 ms** (Rojo **49 / 27 / 149 ms**). A 4,800-script project rebuilds in **144 ms** on Linux (Rojo **292 ms**), **105 ms** on Mac (**205 ms**), and **274 ms** on Windows (**1,556 ms**); first build in **199 / 127 / 297 ms** (Rojo **338 / 203 / 1,498 ms**); Linux sourcemap in **133 ms** (Rojo **290 ms**). Against **Rojo 7.6.1**, `NevermoreEngine` builds in **0.29 s** (Rojo **0.43 s**) with a **0.24 s** sourcemap (Rojo **0.40 s**).
- **Every changed value on GitHub and in Git:** after `rbx vci`, Git holds the whole place as text (one line per property) while project files stay small. A pull request on GitHub shows which value of which instance changed line by line, takes comments on that line, and merges with its own button, and `git blame` names who set each value. Services with more than 50,000 instances or files over 8 MB stay binary there, with changes shown in `git diff`, `git blame`, `rbx cmp`, VS Code, and the `rbx vci --github` PR comment. In VS Code, Source Control, the timeline, and the Git tab show store and model changes as lines, and Show History in the Explorer tells who changed an instance. Everyone on an existing Git project needs 0.7.9 before `rbx vci` is run again.
- **Safe in Team Create:** respects the lock Rojo's plugin holds and holds it too, so both do not sync into one place at once.
- **Quiet by default:** agent guides (`AGENTS.md`, `CLAUDE.md`, `RENIUM.md`) are written only where a coding agent runs or is installed.
- **Limits:** `rbx upload` does not look up Studio's login on the computer when given neither an Open Cloud key nor `--cookie`; modules Rojo builds from `.toml` and `.json` files do not take edits back on pull (the pull names them); Rojo 7.8.1 is still 10 to 20 ms quicker on the very first build of a small project, and level on macOS rebuild (**30 ms** vs **28 ms**).

See the [Rojo guide](tools/renium/renium-guides/rojo.md) for the full command map.

## What Renium handles

- **Properties closed to plugins and geometry.** Edit `MeshPart.MeshId` (along with plugin-writable properties like `CollisionFidelity`), and sync Terrain voxels, unions, and collision hulls.
- **Two-way merging.** Renium merges independent changes automatically. If Studio and your editor change the same value differently, you get a diff to resolve.
- **Offline `.rbxl` workflows.** Import, build, search, diff, and edit saved place data with Studio closed.
- **Studio lifecycle.** Launch, reopen, save, and close Studio windows in the background, with no window open beforehand. Renium handles common startup dialogs without taking focus.
- **Multiplayer tests and input.** Start a local server and multiple clients, run Luau on any client, inspect its console, and send mouse, drag, touch, or gamepad input without taking focus.
- **Recording and audio.** Capture 60 FPS H.264 video in Edit or Play, in up to 4K whatever size the window has. On Windows and Linux with game audio, while `rbx audio mute` keeps your speakers quiet. Use `rbx fps unlock` to keep unfocused Studio windows running up to 240 FPS.
- **Roblox account access.** Upload images with `rbx iu`, browse creator inventory, and publish with `rbx publish --as <PLACE_ID>` using your Studio session.
- **Luau watchdog.** Renium gives Studio time to respond during long Edit commands and stops runaway loops, including those in modules loaded with `require()`.
- **AI agent setup.** The installer detects Claude Code, Codex, Cursor, Windsurf, Gemini CLI, and OpenCode. `rbx init` adds a short `RENIUM.md` and topic guides to your project.

## Install

Download the [latest release](https://github.com/Superwheat/renium/releases/latest) for **Windows** ([Install-Renium.cmd](https://github.com/Superwheat/renium/releases/latest/download/Install-Renium.cmd)), **macOS** ([Install-Renium.pkg](https://github.com/Superwheat/renium/releases/latest/download/Install-Renium.pkg); if blocked, click **Open Anyway** in System Settings → Privacy & Security), or **Linux** (unpack the ZIP for your processor and run `./install.sh`, without `sudo`). The installer sets up `rbx`, registers MCP, offers the VS Code or Cursor extension, and installs the Studio plugin (on Linux, `rbx so` installs the plugin when it opens Studio through Vinegar for the first time).

- **Linux requirements:** glibc 2.28 or newer (as in Ubuntu 20.04, Debian 10, or Fedora 29) and Vinegar to run Studio: `flatpak install flathub org.vinegarhq.Vinegar`.
- **First sync:** restart your editor and Studio if they were open, then run `rbx init` in a new folder or an existing Rojo project. Open your place in Studio (or run `rbx so Place.rbxl` or `rbx so PLACE_ID`; on Linux, the first `rbx so` also downloads Wine and Studio and installs the plugin, after which you sign in to Studio), then run `rbx lon` to start Live Sync. If you imported a file offline with `rbx pi Place.rbxl`, run `rbx pl` once before `rbx lon`.

<details>
<summary>How the native helper works and what it can access</summary>

<br/>

Renium uses a native helper for operations outside the Studio plugin API, including access to protected properties, signed-in Roblox requests, and background input and capture.

- **Permissions.** Outside a small allowlist, Renium asks for approval before granting access. Run `rbx access mode read-only` to block protected writes.
- **Windows.** The helper loads into the running Studio process and leaves Studio’s files untouched.
- **macOS.** Renium backs up the original executable under `~/Library/Application Support/Renium` and installs a launcher in the Studio app bundle. Run `rbx setup --uninstall` to restore the original.
- **Studio updates.** If an update breaks a native operation, Renium falls back to the plugin where possible and reports anything it can’t transfer safely. See [native compatibility](tools/renium/renium-guides/native-compatibility.md).

</details>

## Is there a ban risk?

We’re confident nobody gets banned for using Renium. [Roblox itself says](https://devforum.roblox.com/t/an-update-on-automated-action-against-modified-clients/3640609/460) you can use a modified Roblox player in places you can edit, and Renium only modifies Roblox Studio, which can’t even join public servers. The developer has used it on their own account for months without a ban.

Renium isn’t affiliated with or endorsed by Roblox.

## Links & License

- [CLI and sync reference](tools/renium/README.md) · [Editor extension](tools/renium-vscode-extension/readme.md) · [Glama](https://glama.ai/mcp/servers/Superwheat/renium) · [Contributing](AGENTS.md)
- [Discord](https://discord.gg/wwTFHSSNn3) · [GitHub Issues](https://github.com/Superwheat/renium/issues) · Run `rbx report -m "what went wrong"` to create a diagnostic ZIP for your report.
- [GNU Affero General Public License v3.0](LICENSE) · Copyright © 2026 Superwheat
