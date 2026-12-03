<div align="right">
<a href="https://github.com/Superwheat/renium"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/icon-white.png"><source media="(prefers-color-scheme: light)" srcset="assets/icon-black.png"><img align="left" src="assets/icon-white.png" width="44" alt="Renium"></picture></a>
<a href="tools/renium/README.md"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/readme/link-docs-dark.svg"><img alt="CLI Docs" src="assets/readme/link-docs-light.svg"></picture></a>
<a href="https://discord.gg/wwTFHSSNn3"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/readme/link-discord-dark.svg"><img alt="Discord" src="assets/readme/link-discord-light.svg"></picture></a>
<a href="https://github.com/Superwheat/renium/releases/latest"><picture><source media="(prefers-color-scheme: dark)" srcset="assets/readme/link-download-dark.svg"><img alt="Download" src="assets/readme/link-download-light.svg"></picture></a>
</div>
<br/>

<div align="center">

# Sync everything. Automate Studio. Go fast.

_Renium is a native two-way sync and full automation toolkit for Roblox Studio — built for 200k-instance places and AI agents._

[![GitHub Release](https://img.shields.io/github/v/release/Superwheat/renium?style=for-the-badge)](https://github.com/Superwheat/renium/releases/latest) [![Verify](https://img.shields.io/github/actions/workflow/status/Superwheat/renium/verify.yml?style=for-the-badge&label=Verify)](https://github.com/Superwheat/renium/actions/workflows/verify.yml) [![Studio Canary](https://img.shields.io/github/actions/workflow/status/Superwheat/renium/native-canary.yml?style=for-the-badge&label=Studio%20Canary)](https://github.com/Superwheat/renium/actions/workflows/native-canary.yml) [![Discord](https://img.shields.io/badge/Discord-Join-5865F2?style=for-the-badge&logo=discord&logoColor=white)](https://discord.gg/wwTFHSSNn3)

---

<picture><source media="(prefers-color-scheme: dark)" srcset="assets/readme/h3-fast-dark.svg"><img alt="Go fast on 200k+ instances" src="assets/readme/h3-fast-light.svg"></picture>

<img src="assets/benchmarks/tool-comparison-speed-memory.png" width="100%" alt="Whole-place sync: Renium vs Argon, Rojo, and Azul on a 202,553-instance place">

</div>

Renium hands Studio its own binary format instead of scripting `Instance.new` one call at a time — syncing **202,553 instances** (37 MB `.rbxl`) in **3.2 s pull / 7.0 s push** under **1.3 GB** peak RAM, and pushing single script edits in **0.3 s**.

<details>
<summary>All 202k-place operation timings & raw benchmark tables</summary>

<br/>

![Renium on a 202,553-instance place](assets/benchmarks/renium-202k-operations.png)

| Action | Time | Peak memory |
|---|---|---|
| Check Studio and files when nothing changed | 0.2 s | 0.4 GB |
| Send one changed script to Studio | 0.3 s | 0.5 GB |
| Bring one Studio property change into files | 0.5 s | 0.5 GB |
| Start Live Sync when nothing changed | 0.5 s | 0.7 GB |
| Push a terrain edit (changed voxel chunks only) | 0.7 to 0.8 s | 0.8 GB |
| Send one changed property to Studio | 1.0 s | 0.9 GB |
| Save and close Studio (`rbx sx --save`) | 2.1 s | 1.2 GB |
| Pull the entire place into an empty project | 3.2 s | 0.8 GB |
| Push the entire project into an empty Studio place | 7.0 s | 1.3 GB |

| Operation | Renium | Argon 2.0.29 | Rojo 7.7 | Azul 2.5.0 |
|---|---|---|---|---|
| Live Studio → Files (202k instances) | ✅ 3.2 s (0.8 GB) | ❌ failed after 55 s (freezes Studio) | ❌ one-way only | ⚠️ 16.1 s scripts only; 31.0 s (3.3 GB) w/ `azul pack` |
| Live Files → Studio (202k instances) | ✅ 7.0 s (1.3 GB) | ❌ OOM at 6.9 GB | ⚠️ plugin-limited (no Terrain/meshes/unions/locked props) | ❌ `Instance.new` at ~129/s (~26 min projected) |
| Offline `.rbxl` import (202k) | ✅ 2.4 s cold / 1.2 s warm (0.8 GB) | ❌ none | ❌ failed on duplicate names (9.9 s after renaming 13.6k+) | ❌ none |
| Offline `.rbxl` build (202k) | ✅ 3.7 s cold / 1.8 s warm (0.9 GB) | ❌ failed | ⚠️ 4.0 s (1.7 GB) on renamed copy (drops 8 root objects) | ❌ none |

</details>

---

<div align="center">

<picture><source media="(prefers-color-scheme: dark)" srcset="assets/readme/h3-agents-dark.svg"><img alt="Automate Studio for humans and AI" src="assets/readme/h3-agents-light.svg"></picture>

<img src="assets/benchmarks/ai-real-tasks-speed.png" width="100%" alt="Real game tasks: Renium vs Roblox Studio MCP (40% less time, 2.2x fewer tokens, 12/12 tasks)">

<div align="left">

```bash
# Open a published place in the background and pull all 202k instances (~3s)
rbx ro 1234567890
rbx pl

# Edit a script, set a locked property plugins can't touch, and push live
rbx se ShopHandler "price = 500" "price = 250"
rbx bs Workspace BossMesh -p 'MeshId="rbxassetid://1818"' --push

# Launch a 2-client Playtest, click UI in the background, capture a frame, check errors, stop
rbx play -s -p 2 --at Workspace.Lobby.ShopPad --until 'return _G.ShopReady'
rbx inp -p 1 click "Main.Shop.Open" click "Main.Shop.Buy" --shot shop.png
rbx play -x --errors
```

</div>

</div>

Renium exposes **one compact MCP tool** (4.19× less upfront context than Roblox Studio MCP) that queues multi-step edits, playtests, background input, screenshots, and error checks — finishing real game tasks **40% faster** with **2.2× fewer tokens**.

<details>
<summary>Token cost breakdown across 30,000 live calls</summary>

<br/>

![AI agent token cost: Renium vs Roblox Studio MCP](assets/benchmarks/ai-tokens-comparison.png)

</details>

---

<div align="center">

<picture><source media="(prefers-color-scheme: dark)" srcset="assets/readme/h3-sync-dark.svg"><img alt="Sync everything plugins can't touch" src="assets/readme/h3-sync-light.svg"></picture>

<img src="assets/benchmarks/tool-comparison-disk-size.png" width="100%" alt="Full-place project size on disk: Renium 41 MB vs Rojo 153 MB vs Azul 367 MB">

</div>

Scripts stay plain `.luau` files. Non-script instances pack into **18 compressed binary stores** (41 MB total vs Rojo's 153 MB / 10,463 files or Azul's 367 MB JSON) that still diff and merge cleanly as text in Git.

| Capability | Renium | Rojo | Argon | Azul | Studio MCP |
|---|---|---|---|---|---|
| Sync direction | ✅ Two-way + merge | ⚠️ One-way | ✅ Two-way | ✅ Two-way | ❌ Direct edits only |
| Locked properties (`MeshId`, `CollisionFidelity`) | ✅ Read & write | ❌ | ❌ | ❌ | ❌ |
| Terrain voxels, collision hulls & unions | ✅ Full two-way | ❌ | ⚠️ Partial | ❌ | ❌ |
| Whole-place binary sync (200k+ instances) | ✅ 3–7 s, < 2 GB | ⚠️ Offline `.rbxl` | ❌ OOM / freeze | ❌ ~129/s | ❌ |
| Compact Git-friendly project (202k place) | ✅ 41 MB (18 stores) | ⚠️ 153 MB (10,463 files) | ❌ Failed | ⚠️ 367 MB packed | ❌ |
| Multiplayer Playtests & per-client Luau | ✅ | ❌ | ❌ | ⚠️ Console only | ⚠️ Single-session |
| Background input (drags, touch, gamepad) | ✅ No focus steal | ❌ | ❌ | ❌ | ⚠️ Basic |
| 60 FPS background video + muted game audio | ✅ Windows | ❌ | ❌ | ❌ | ❌ |
| Background Studio FPS unlock (up to 240 FPS) | ✅ Windows | ❌ | ❌ | ❌ | ❌ |
| Signed-in Roblox APIs & native `publish --as` | ✅ No API key | ❌ | ❌ | ❌ | ❌ |

---

## Batteries Included

- **Locked properties & raw geometry:** Read and write `MeshPart.MeshId`, `CollisionFidelity`, Terrain voxels, union geometry, and collision hulls.
- **Safe two-way merging:** Non-overlapping Studio and file edits merge automatically; same-value conflicts return structured diffs so nothing is silently overwritten.
- **Full Studio lifecycle:** Open, reopen, save, close, and auto-dismiss startup popups (auto-recovery, lighting migration, package notices, low-memory dialogs) without stealing focus.
- **Background multiplayer & real input:** Run local server + N Play clients with per-client Luau, console logs, mouse drags, touch emulation, virtual gamepad, and purchase-prompt click guards.
- **60 FPS video/audio & 240 FPS unlock (Windows):** Hardware H.264 capture + synchronized game audio while muted (`rbx audio mute`), plus `rbx fps unlock` for unfocused Studio windows.
- **Signed-in Roblox APIs:** Upload local images (`rbx iu`), query creator inventory, and run Studio-native `rbx publish --as <PLACE_ID>` without an Open Cloud API key.
- **Plugin hang watchdog & sandbox:** Edit-mode chunks and `require()`d `ModuleScript`s cooperatively yield and cleanly abort runaway loops/C-boundary stalls so Studio never freezes.
- **Auto-setup for AI agents:** Installer registers Renium for Claude Code, Codex, Cursor, Windsurf, Gemini CLI, and OpenCode with a compact on-demand `RENIUM.md` (~2,500 tokens).

## Install

Download the installer for **Windows**, **macOS**, or **Linux** from [Releases](https://github.com/Superwheat/renium/releases/latest). It installs the `rbx` CLI, Studio plugin, VS Code / Cursor extension, and MCP registration in one step. Existing Rojo projects convert directly.

<details>
<summary>How the native helper works & security model</summary>

<br/>

Roblox sandboxes Studio plugins from writing Terrain voxels, touching locked properties, calling signed-in web APIs, publishing packages without modals, unlocking unfocused FPS, or sending background input/captures. Renium's native helper bridges only those operations:

- **Approval by default:** Reading/writing locked properties or calling signed-in Roblox APIs waits for your approval first.
- **Windows:** Loads into the running Studio process without modifying any Studio files on disk.
- **macOS:** Moves the engine to `Contents/MacOS/RobloxStudio.bin`, installs an ad-hoc signed launcher at `Contents/MacOS/RobloxStudio` (backing up the original under `~/Library/Application Support/Renium`), and restores cleanly on `rbx setup --uninstall`.
- **Survives Studio updates:** Automatically re-discovers Studio internals after updates; if an update breaks discovery, only helper-backed commands pause with an error until updated.

</details>

## Links & License

- **Full CLI & sync reference:** [tools/renium/README.md](tools/renium/README.md) · **Editor extension:** [tools/renium-vscode-extension/readme.md](tools/renium-vscode-extension/readme.md) · **Contributing:** [AGENTS.md](AGENTS.md)
- **Community & support:** [Discord](https://discord.gg/wwTFHSSNn3) · [GitHub Issues](https://github.com/Superwheat/renium/issues) (`rbx report -m "what went wrong"` creates an attachable diagnostics zip)
- **License:** GNU Affero General Public License v3.0 with the Commons Clause condition. See [LICENSE](LICENSE).
