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

**50% faster** and **2.5× more token efficient** than the default Roblox Studio MCP in [real game tasks](#built-for-ai-agents-and-efficient-playtests).

[![GitHub Release](https://github.com/Superwheat/renium/raw/badges/release.svg)](https://github.com/Superwheat/renium/releases/latest) [![Studio Canary](https://github.com/Superwheat/renium/raw/badges/canary.svg)](https://github.com/Superwheat/renium/actions/workflows/native-canary.yml) [![Discord](.github/assets/readme/badge-discord.svg)](https://discord.gg/wwTFHSSNn3)

---

### Native speed at any scale

<img src=".github/assets/benchmarks/tool-comparison-speed-memory.png" width="100%" alt="Renium 0.6.18, Argon, Rojo, and Azul on a 202k-instance place. Renium pulled in 2.27 s, pushed in 7.39 s, imported in 1.34 s, and built in 1.30 s.">

</div>

Renium transfers a whole place in Studio’s binary format. In our **202,552-instance** benchmark, Renium 0.6.18 pulled the place in **2.27 s** and pushed it into an empty Studio window in **7.39 s**. A single script edit reached Studio in **0.19 s**.

<details>
<summary>All timings, peak memory, and comparisons with Argon, Rojo, and Azul</summary>

<br/>

![Renium 0.6.18 sync times and peak memory on a 202,552-instance place](.github/assets/benchmarks/renium-202k-operations.png)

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

The other tools and the smaller subsets were tested on an earlier copy of the game. Each tool exported a different subset of the place.

| Operation | Renium 0.6.18 | Argon 2.0.29 | Rojo 7.7.1 | Azul 2.5.0 |
|---|---|---|---|---|
| Studio → files | ✅ 2.27 s | ❌ Stopped after 55 s | ❌ No whole-place pull; with two-way sync on, the session ran out of memory after 21 s and wrote nothing back | ⚠️ 16.1 s for scripts, 31.0 s with `azul pack` |
| Files → Studio | ✅ 7.39 s | ❌ Out of memory at 6.9 GB | ❌ Out of memory after 21 s, Studio at 6.7 GB | ⚠️ About 129 instances/s |
| Import `.rbxl` | ✅ 1.34 s | ❌ | ⚠️ 9.9 s after renaming over 13,600 instances | ❌ |
| Build `.rbxl` | ✅ 1.30 s | ❌ Build failed | ⚠️ 4.0 s on the renamed copy, missing eight root objects | ❌ |

Offline times are medians of four imports and twelve builds with Renium 0.6.18. All twelve builds produced identical files.

</details>

---

<div align="center">

### Built for AI agents and efficient playtests

<img src=".github/assets/benchmarks/ai-real-tasks-speed.png" width="100%" alt="Agents took 26.6 minutes with Renium and 44.4 minutes with Roblox Studio MCP across the 11 tasks both completed.">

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

- **Keeps the whole place in Git**, down to protected data: `MeshId`, `CollisionFidelity`, Terrain voxels, unions, and collision hulls.
- **Works with Studio closed.** Import, search, edit, and build a saved `.rbxl` with no Studio running.
- **Starts and closes Studio itself**, in the background, including the startup dialogs.
- **Runs multiplayer tests in one command**, with Luau and input on each client. Studio MCP has no tool for it.
- **Sends touch, gamepad, and drag input** without taking focus. Studio MCP sends keyboard and mouse.
- **Records Edit and Play at 60 FPS in up to 4K** with game audio while your speakers stay muted. Studio MCP records playtests only.
- **Stops runaway Luau.** Studio MCP’s `execute_luau` freezes Studio until the code yields.
- **Searches without caps.** Studio MCP stops at 50 grep matches, 10 script results, and 200 tree rows.

In our November 2026 benchmark, agents using Renium completed all 12 tasks. Across the 11 tasks both tools finished, Renium took **26.6 minutes** and used **154k tokens**, compared with **44.4 minutes** and **340k tokens** for Studio MCP.

<details>
<summary>Token use across 30,000 identical calls per tool</summary>

<br/>

![Average tokens per call in a separate November 2026 test using the o200k_base tokenizer. Renium 0.6.6 used 493 and Studio MCP used 774.](.github/assets/benchmarks/ai-tokens-comparison.png)

</details>

---

<div align="center">

### Sync everything Studio actually saves

<img src=".github/assets/benchmarks/tool-comparison-disk-size.png" width="100%" alt="Project size for a 37.09 MB place. Renium 0.6.18 used 27.45 MB, Rojo used 153 MB on a renamed copy, and Azul used 367 MB. Argon failed to finish.">

</div>

Scripts stay in plain `.luau` files. Renium packs the rest of the place into compressed stores that you can diff and merge in Git. Our 37.09 MB place fits in **27.45 MB** across **18 stores** and **684 unchanged scripts**. That’s **0.74× the source size**.

| Capability | Renium | Rojo | Argon | Azul | Studio MCP |
|---|---|---|---|---|---|
| Sync to local files & Git | ✅ Two-way + merge | ⚠️ Files → Studio; experimental two-way for edits | ✅ Two-way | ✅ Two-way | ❌ Direct edits only |
| Protected properties (`MeshId`, `CollisionFidelity`) | ✅ Read & write | ❌ | ❌ | ❌ | ❌ |
| Terrain voxels, collision hulls & unions | ✅ Full two-way | ❌ | ⚠️ Partial | ❌ | ❌ |
| Whole-place sync (202k instances) | ✅ 2.27 s pull, 7.39 s push | ❌ Out of memory live; offline `.rbxl` only | ❌ Out of memory | ⚠️ ~129 instances/s | ❌ |
| Project size (202k instances) | ✅ 27.45 MB | ⚠️ 153 MB across 10,463 files | ❌ Export failed | ⚠️ 367 MB packed | ❌ |
| Offline `.rbxl` import & build | ✅ 1.34 s, 1.30 s | ⚠️ 9.9 s, 4.0 s on a renamed copy | ❌ Build failed | ❌ | ❌ Needs Studio open |
| Touch, gamepad & drag input in the background | ✅ Keeps focus on your work | ❌ | ❌ | ❌ | ⚠️ Keyboard, mouse & nav only |
| 60 FPS video with game audio while muted | ✅ Windows, Edit & Play | ❌ | ❌ | ❌ | ⚠️ Playtest video only; no audio control |
| Multiplayer playtests & per-client Luau | ✅ One command | ❌ | ❌ | ⚠️ Console only | ⚠️ No tool; scripted through Luau |

Studio MCP column: Studio 0.751, December 2026.

---

## What Renium handles

- **Protected properties and geometry.** Edit `MeshPart.MeshId` and `CollisionFidelity`, and sync Terrain voxels, unions, and collision hulls.
- **Two-way merging.** Renium merges independent changes automatically. If Studio and your editor change the same value differently, you get a diff to resolve.
- **Offline `.rbxl` workflows.** Import, build, search, diff, and edit saved place data with Studio closed.
- **Studio lifecycle.** Launch, reopen, save, and close Studio windows in the background, with no window open beforehand. Renium handles common startup dialogs without taking focus.
- **Multiplayer tests and input.** Start a local server and multiple clients, run Luau on any client, inspect its console, and send mouse, drag, touch, or gamepad input without taking focus.
- **Recording and audio.** Capture 60 FPS H.264 video in Edit or Play, in up to 4K whatever size the window has. On Windows and Linux with game audio, while `rbx audio mute` keeps your speakers quiet. Use `rbx fps unlock` to keep unfocused Studio windows running up to 240 FPS.
- **Roblox account access.** Upload images with `rbx iu`, browse creator inventory, and publish with `rbx publish --as <PLACE_ID>` using your Studio session.
- **Luau watchdog.** Renium gives Studio time to respond during long Edit commands and stops runaway loops, including those in modules loaded with `require()`.
- **AI agent setup.** The installer detects Claude Code, Codex, Cursor, Windsurf, Gemini CLI, and OpenCode. `rbx init` adds a short `RENIUM.md` and topic guides to your project.

## Install

Download the [latest release](https://github.com/Superwheat/renium/releases/latest) for **Windows**, **macOS**, or **Linux**. The installer sets up `rbx`, registers MCP, and offers the VS Code or Cursor extension. It also installs the Studio plugin (on Linux, `rbx so` does when it opens Studio through Vinegar for the first time). Linux needs glibc 2.28 or newer, as in Ubuntu 20.04, Debian 10 or Fedora 29. Run `rbx init` in a new folder or an existing Rojo project to get started.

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
