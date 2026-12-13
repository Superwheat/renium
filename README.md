<p align="right">
<a href="https://github.com/Superwheat/renium"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/icon-white.png"><source media="(prefers-color-scheme: light)" srcset="assets/icon-black.png"><img align="left" src="assets/icon-white.png" width="36" alt="Renium"></picture></a>
<a href="tools/renium/README.md"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/readme/link-docs-dark.svg"><img alt="CLI Docs" src="assets/readme/link-docs-light.svg"></picture></a>
<a href="https://discord.gg/wwTFHSSNn3"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/readme/link-discord-dark.svg"><img alt="Discord" src="assets/readme/link-discord-light.svg"></picture></a>
<a href="https://github.com/Superwheat/renium/releases/latest"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/readme/link-download-dark.svg"><img alt="Download" src="assets/readme/link-download-light.svg"></picture></a>
</p>

<div align="center">

# Full two-way sync and Studio automation.

_Sync entire Roblox places, run multiplayer tests in the background, and give your AI agent control of Studio._

**40% faster** and **2.2× more token efficient** than the default Roblox Studio MCP in [real game tasks](#built-for-ai-agents-and-efficient-playtests).

[![GitHub Release](https://github.com/Superwheat/renium/raw/badges/release.svg)](https://github.com/Superwheat/renium/releases/latest) [![Studio Canary](https://github.com/Superwheat/renium/raw/badges/canary.svg)](https://github.com/Superwheat/renium/actions/workflows/native-canary.yml) [![Discord](assets/readme/badge-discord.svg)](https://discord.gg/wwTFHSSNn3)

---

### Native speed at any scale

<img src="assets/benchmarks/tool-comparison-speed-memory.png" width="100%" alt="Median offline times for Renium 0.6.17 and 0.6.18 on the same 37.09 MB place. Import fell from 1.40 to 1.34 s and repacking from 0.68 to 0.63 s.">

</div>

Renium transfers a whole place in Studio’s binary format. In our **202,552-instance** benchmark, Renium 0.6.18 pulled the place in **2.27 s** and pushed it into an empty Studio window in **7.39 s**. A single script edit reached Studio in **0.19 s**.

<details>
<summary>All timings, peak memory, and comparisons with Argon, Rojo, and Azul</summary>

<br/>

![Renium 0.6.18 sync times and peak memory on a 202,552-instance place](assets/benchmarks/renium-202k-operations.png)

| Operation | Median time | Peak memory |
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

We ran the [speed suite](tools/renium/scenarios/speed.py) three times on Windows x64 with Studio 0.750.0.7502041 already open. The edit and pull tests added 500 parts and 200 scripts. Peak memory is the largest working set sampled every 20 ms for either the CLI or its daemon, excluding Studio.

The other tools’ results come from [earlier tests](https://github.com/Superwheat/renium/tree/v0.6.17/assets/benchmarks) on a previous copy of the game. Each tool exported a different subset of the place.

| Operation | Renium 0.6.18 | Argon 2.0.29 | Rojo 7.7.1 | Azul 2.5.0 |
|---|---|---|---|---|
| Studio → files | ✅ 2.27 s | ❌ Stopped after 55 s | ❌ No live pull | ⚠️ 16.1 s for scripts, 31.0 s with `azul pack` |
| Files → Studio | ✅ 7.39 s | ❌ Out of memory at 6.9 GB | ⚠️ Omits Terrain, mesh geometry, unions, and locked properties | ⚠️ About 129 instances/s |
| Import `.rbxl` | ✅ 1.34 s | ❌ | ⚠️ 9.9 s after renaming over 13,600 instances | ❌ |
| Build `.rbxl` | ✅ 1.30 s | ❌ Build failed | ⚠️ 4.0 s on the renamed copy, missing eight root objects | ❌ |

We alternated 0.6.17 and 0.6.18 for four imports, four repacks, and twelve builds per release. Each repack checked stores that were already up to date. Each release was faster in one of the two build batches. All 24 builds produced identical files, as did eight more builds with 0.6.18 reading older stores. The [chart generator](assets/benchmarks/render.py) includes the measured values.

</details>

---

<div align="center">

### Built for AI agents and efficient playtests

<img src="assets/benchmarks/ai-real-tasks-speed.png" width="100%" alt="Agents took 26.6 minutes with Renium and 44.4 minutes with Roblox Studio MCP across the 11 tasks both completed.">

<div align="left">

```bash
# Open a published place in the background and pull it into the project
rbx so 1234567890
rbx pl

# Push the edited shop script and change a locked mesh property
rbx ps src/ServerScriptService/ShopHandler.server.luau
rbx bs Workspace BossMesh -p 'MeshId="rbxassetid://1818"' --push

# Start two clients, buy an item as player one, then check for errors
rbx play -s --players 2
rbx inp -p 1 wait-for "Main.Shop.Open" click "Main.Shop.Open" click "Main.Shop.Buy" --shot shop.png
rbx play -x --errors
```

</div>

</div>

Renium gives agents **one MCP tool** to edit scripts, run playtests, click through menus, capture screenshots, and check errors in a single call.

In our November 2026 benchmark, agents using Renium completed all 12 tasks. Across the 11 tasks both tools finished, Renium took **26.6 minutes** and used **154k tokens**, compared with **44.4 minutes** and **340k tokens** for Studio MCP.

<details>
<summary>Token use across 30,000 identical calls per tool</summary>

<br/>

![Average tokens per call in a separate November 2026 test using the o200k_base tokenizer. Renium 0.6.6 used 493 and Studio MCP used 774.](assets/benchmarks/ai-tokens-comparison.png)

</details>

---

<div align="center">

### Sync everything Studio actually saves

<img src="assets/benchmarks/tool-comparison-disk-size.png" width="100%" alt="The same 37.09 MB place took 37.00 MB with Renium 0.6.17 and 27.45 MB with 0.6.18.">

</div>

Scripts stay in plain `.luau` files. Renium packs the rest of the place into compressed stores that you can diff and merge in Git. On our 37.09 MB place, 0.6.18 cut project size by **26%** to **27.45 MB** across **18 stores** and **684 unchanged scripts**.

| Capability | Renium | Rojo | Argon | Azul | Studio MCP |
|---|---|---|---|---|---|
| Sync direction | ✅ Two-way + merge | ⚠️ One-way | ✅ Two-way | ✅ Two-way | ❌ Direct edits only |
| Locked properties (`MeshId`, `CollisionFidelity`) | ✅ Read & write | ❌ | ❌ | ❌ | ❌ |
| Terrain voxels, collision hulls & unions | ✅ Full two-way | ❌ | ⚠️ Partial | ❌ | ❌ |
| Whole-place sync (202k instances) | ✅ 2.27 s pull, 7.39 s push | ⚠️ Offline `.rbxl` | ❌ Out of memory | ⚠️ ~129 instances/s | ❌ |
| Project size (202k instances) | ✅ 27.45 MB | ⚠️ 153 MB across 10,463 files | ❌ Export failed | ⚠️ 367 MB packed | ❌ |
| Multiplayer playtests & per-client Luau | ✅ | ❌ | ❌ | ⚠️ Console only | ⚠️ Single-session |
| Background input (drags, touch, gamepad) | ✅ Keeps focus on your work | ❌ | ❌ | ❌ | ⚠️ Basic |
| 60 FPS video with game audio while muted | ✅ Windows | ❌ | ❌ | ❌ | ❌ |
| Background Studio FPS unlock (up to 240 FPS) | ✅ Windows | ❌ | ❌ | ❌ | ❌ |
| Signed-in Roblox APIs & native `publish --as` | ✅ No API key | ❌ | ❌ | ❌ | ❌ |

---

## What Renium handles

- **Locked properties and geometry.** Edit `MeshPart.MeshId` and `CollisionFidelity`, and sync Terrain voxels, unions, and collision hulls.
- **Two-way merging.** Renium merges independent changes automatically. If Studio and your editor change the same value differently, you get a diff to resolve.
- **Studio windows.** Open, reopen, save, and close places in the background. Renium handles common startup dialogs without taking focus.
- **Multiplayer tests.** Start a local server and multiple clients. Run Luau on any client, inspect its console, and test mouse, touch, or gamepad input.
- **Recording on Windows.** Capture 60 FPS H.264 video with game audio while `rbx audio mute` keeps your speakers quiet. Use `rbx fps unlock` to run Studio at up to 240 FPS in the background.
- **Roblox account access.** Upload images with `rbx iu`, browse creator inventory, and publish with `rbx publish --as <PLACE_ID>` using your Studio session.
- **Luau watchdog.** Renium gives Studio time to respond during long Edit commands and stops runaway loops, including those in modules loaded with `require()`.
- **AI agent setup.** The installer detects Claude Code, Codex, Cursor, Windsurf, Gemini CLI, and OpenCode. `rbx init` adds a short `RENIUM.md` and topic guides to your project.

## Install

Download the [latest release](https://github.com/Superwheat/renium/releases/latest) for **Windows**, **macOS**, or **Linux**. The installer sets up `rbx`, registers MCP, and offers the VS Code or Cursor extension. On Windows and macOS it also installs the Studio plugin. Run `rbx init` in a new folder or an existing Rojo project to get started.

<details>
<summary>How the native helper works and what it can access</summary>

<br/>

Renium uses a native helper for operations outside the Studio plugin API, including access to locked properties, signed-in Roblox requests, and background input and capture.

- **Permissions.** Outside a small allowlist, Renium asks for approval before granting access. Run `rbx access mode read-only` to block protected writes.
- **Windows.** The helper loads into the running Studio process and leaves Studio’s files untouched.
- **macOS.** Renium backs up the original executable under `~/Library/Application Support/Renium` and installs a launcher in the Studio app bundle. Run `rbx setup --uninstall` to restore the original.
- **Studio updates.** If an update breaks a native operation, Renium falls back to the plugin where possible and reports anything it can’t transfer safely. See [native compatibility](tools/renium/renium-guides/native-compatibility.md).

</details>

## Links & License

- [CLI and sync reference](tools/renium/README.md) · [Editor extension](tools/renium-vscode-extension/readme.md) · [Contributing](AGENTS.md)
- [Discord](https://discord.gg/wwTFHSSNn3) · [GitHub Issues](https://github.com/Superwheat/renium/issues) · Run `rbx report -m "what went wrong"` to create a diagnostic ZIP for your report.
- [GNU Affero General Public License v3.0 with the Commons Clause condition](LICENSE)
