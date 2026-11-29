<h1 align="left">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/icon-white.png">
    <source media="(prefers-color-scheme: light)" srcset="assets/icon-black.png">
    <img alt="Renium" src="assets/icon-white.png" width="32" align="absmiddle">
  </picture>
  &nbsp;Renium
</h1>

Two-way sync and full automation for Roblox Studio, built for large places and AI agents.

## Why Renium

### Do what Roblox MCP and Studio plugins cannot

Rojo, Argon, and Roblox's built-in MCP server all work through a Studio plugin. Because Roblox sandboxes plugins, they are blocked from changing locked properties, touching raw terrain or mesh data, sending real player input, or using Studio's own APIs.

Renium pairs its Studio plugin with a native helper so you and your AI agent can work with the **entire** place:

- **Change locked properties.** Read and write properties scripts are normally blocked from touching, like `MeshPart.MeshId`, `CollisionFidelity`, and other engine-locked fields.
- **Sync everything Studio saves.** Terrain voxels, collision hulls, union geometry, mesh IDs, and every service live in your project, not just the subset plugins can see.
- **Push whole places at native speed.** Instead of creating instances one script call at a time, Renium hands Studio its own binary format so 200,000 instances arrive the same way Studio opens a place.
- **Use Roblox's web APIs without an API key.** Upload local images (`rbx iu`) or query creator inventory through your signed-in Studio session, with no Open Cloud API key setup required.

| Capability | Renium | Rojo | Argon | Azul | Roblox Studio MCP |
|---|---|---|---|---|---|
| Sync direction | ✅ Two-way + conflict merge | ⚠️ One-way (files to Studio) | ✅ Two-way | ✅ Two-way (Studio-first) | ❌ Direct Studio edits only |
| Locked properties (`MeshId`, `CollisionFidelity`, etc.) | ✅ Read & write | ❌ | ❌ | ❌ | ❌ |
| Terrain voxels, collision hulls & union geometry | ✅ Full two-way sync | ❌ | ⚠️ Partial (plugin limits) | ❌ | ❌ |
| Whole-place binary sync (200k+ instances) | ✅ 3 to 7 s, < 2 GB | ⚠️ Offline `.rbxl` build only | ❌ Memory / freeze limits | ❌ Luau `Instance.new` (~129/s) | ❌ |
| Compact Git-friendly binary stores | ✅ 41 MB (18 stores + scripts) | ⚠️ 153 MB / 10,463 files (`.rbxm` blobs) | ⚠️ Thousands of per-instance files | ⚠️ 367 MB (`364 MB` JSON when packed) | ❌ |
| Automated multiplayer Playtests & per-client Luau | ✅ | ❌ | ❌ | ⚠️ Console streaming only | ⚠️ Single-session Luau only |
| Background input (drags, touch, virtual gamepad) | ✅ Unfocused windows | ❌ | ❌ | ❌ | ⚠️ Basic, needs focus |
| 60 FPS background video + game audio recording | ✅ Windows (while muted) | ❌ | ❌ | ❌ | ❌ |
| Background Studio FPS unlock | ✅ Windows (up to 240 FPS) | ❌ | ❌ | ❌ | ❌ |
| Signed-in Roblox web APIs (image upload, inventory) | ✅ No API key needed | ❌ | ❌ | ❌ | ❌ |

### Let an AI agent build, playtest, and verify on its own

Most Studio MCP tools stop at editing scripts or running basic Luau. Renium removes the roadblocks where a human still had to step in:

- **Full Studio control.** Opens, reopens, saves, and closes places, including published places by place ID (`rbx ro PLACE_ID`), and automatically dismisses startup popups (auto-recovery, lighting migration, package notices, low-memory warnings).
- **Multiplayer playtests.** Launches a local server with as many Play clients as a test needs. Each client has its own Luau runner, console output, input stream, and screen capture.
- **Real background input without stealing focus.** Mouse clicks, holds, smooth drags (for sliders and cameras), keyboard typing, phone/tablet touch emulation, and a virtual gamepad (buttons, D-pad, thumbsticks, analog triggers) all go straight to background Play windows while you keep using your PC. Built-in safety checks stop agents from accidentally clicking purchase prompts.
- **60 FPS screenshots and video recordings with game audio (Windows).** Captures what each player sees, even behind other windows or under phone/tablet emulation, using hardware H.264 encoding and synchronized game and UI audio while keeping your speakers muted (`rbx audio auto` / `mute`).
- **No background FPS throttle (Windows).** Studio normally drops unfocused windows to 1 frame in 4. `rbx fps unlock` keeps background Edit and Play windows running at full frame rate (up to 240 FPS) so playtests and recordings stay smooth.
- **Verified results.** Every push reports what Studio actually accepted, and server and per-client errors come straight back to the agent. Packages also publish without blocking dialogs.
- **Survives Studio updates.** After Roblox updates Studio, Renium re-discovers what it needs automatically.

### Fast and lightweight on huge places

Measured on a 202,553-instance place (37 MB `.rbxl`) on a Windows desktop:

![Renium on a 202,000-instance place](assets/benchmarks/renium-202k-operations.png)

![Whole-place sync: Renium vs Argon, Rojo, and Azul](assets/benchmarks/tool-comparison-speed-memory.png)

<details>
<summary>View raw speed and memory numbers</summary>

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
| Push the entire project into an empty Studio place | 7 s | 1.3 GB |

| Operation | Renium | Argon 2.0.29 | Rojo 7.7 | Azul 2.5.0 |
|---|---|---|---|---|
| Live Studio to files (202,000 instances) | ✅ 3.2 s (0.8 GB) | ❌ failed after 55 s (plugin freezes Studio) | ❌ not supported (one-way) | ⚠️ 16.1 s (0.6 GB) scripts only; 31.0 s (3.3 GB) with `azul pack` |
| Live Files to Studio (202,000 instances) | ✅ 7 s (1.3 GB) | ❌ out of memory at 6.9 GB | ⚠️ `rojo serve` plugin-limited (no Terrain, meshes, unions, or locked props) | ❌ `azul build` creates instances via Luau at ~129/s (23,284 / 202,152 after 3 min; ~26 min projected) |
| Offline `.rbxl` import (202,000 instances) | ✅ 2.4 s (0.8 GB) cold CLI / 1.2 s warm daemon | ❌ no offline `.rbxl` import | ❌ failed in 3.2 s (1.3 GB, duplicate names); 9.9 s (1.6 GB) after renaming 13,600+ instances | ❌ no offline `.rbxl` import |
| Offline `.rbxl` build (202,000 instances) | ✅ 3.7 s (0.9 GB) cold CLI / 1.8 s warm daemon | ❌ failed to pull 202k project | ⚠️ 4.0 s (1.7 GB) on renamed copy only (drops 8 root objects/services) | ❌ no offline `.rbxl` builder |
| Live Studio to files (smaller subset) | ✅ 0.9 s (20k) / 1.4 s (68k) | ⚠️ 31 s (20k) | ❌ not supported | ⚠️ 5.6 s (0.3 GB) scripts only + 5.6 s (1.3 GB) `pack` (68k subset) |
| Live Files to Studio (smaller subset) | ✅ 2.4 s (20k) / 2.9 s (68k) | ⚠️ 27 s (20k) | ⚠️ plugin-limited | ❌ 240 s+ (only 21,166 / 68,140 landed after 4 min) |

</details>

### Compact project files that work with Git

Scripts stay plain `.luau` files. Non-script instances are packed into one compressed binary store per service (for example `instances/Workspace.renium`) instead of tens of thousands of tiny JSON files, duplicated `.rbxm` blobs, or a giant JSON dump:

![Project size on disk and file count](assets/benchmarks/tool-comparison-disk-size.png)

<details>
<summary>View raw disk size and file count numbers</summary>

| Tool / Format (same 202,000-instance place) | Size on disk | Files | What is stored |
|---|---|---|---|
| Source `.rbxl` file | 37 MB | 1 file | Full place (202,553 instances, 742 scripts, meshes, unions, Terrain) |
| **Renium** | **41 MB** | **18 store files + 742 `.luau` scripts** | ✅ Full place: all properties, meshes, unions, Terrain, and plain `.luau` scripts |
| **Rojo 7.7** (`syncback`, after renaming 13,600+ instances) | **153 MB** (174 MB on disk clusters) | **10,463 files** in 564 folders (8,833 `.rbxm`, 417 `.luau`, 911 `.meta.json`) | ⚠️ 325 of 742 scripts trapped inside `.rbxm` blobs; shared data copied per blob (105 MB vs 31 MB) |
| **Azul 2.5.0** (live sync) | **42 MB** | **682 files** in 554 folders (681 `.luau` + 38 MB `sourcemap.json`) | ⚠️ Scripts and tree names only (no non-script properties, meshes, unions, or Terrain) |
| **Azul 2.5.0** (`azul pack`, with properties) | **367 MB** | **682 files** (single 364 MB `sourcemap.json` + scripts) | ⚠️ Drops ~5,900 instances; no Terrain voxels or binary mesh/union geometry |
| **Argon 2.0.29** | ❌ Failed on full 202k place | Wrote 9,952 tiny files before stalling | ⚠️ Plugin-accessible properties only (Rojo-style per-instance files/folders) |

</details>

That is 18 store files instead of thousands of scattered files or a 364 MB JSON blob. With Renium's Git setup, store files still diff and merge cleanly as text.

### Safe two-way merging

Both Studio and your local files can change between syncs:

- Edits to different instances, different properties, or different lines of the same script merge automatically.
- Edits to the exact same value or script lines return a structured conflict list with IDs, the last synced value, and both sides' changes (or diffs), so you or an agent can resolve each conflict individually without overwriting anything by mistake.

## Install

Download the installer for Windows, macOS, or Linux from
[Releases](https://github.com/Superwheat/renium/releases/latest). It sets up the
`rbx` CLI, the Studio plugin, the VS Code / Cursor extension, and MCP
registration. Existing Rojo projects can be converted directly.

## How the native helper works

The native helper handles the operations Studio denies to plugins:

- writing Terrain voxels from project files into Studio,
- reading and writing locked properties,
- calling Roblox web APIs as the signed-in Studio user,
- publishing packages without modal dialogs,
- keeping unfocused Studio windows at full FPS, muting/recording their audio, capturing background frames, and sending background input.

By default, reading or writing a locked property or calling a signed-in Roblox API waits for your approval first.

How it attaches to Studio:

- **Windows:** Renium loads the helper directly into the running Studio process without modifying any Studio files on disk.
- **macOS:** Renium patches the installed Studio app by moving the engine to `Contents/MacOS/RobloxStudio.bin` and placing its own ad-hoc signed launcher at `Contents/MacOS/RobloxStudio`. The original launcher and signature are backed up under `~/Library/Application Support/Renium`, and `rbx setup --uninstall` restores them cleanly. After a Studio update, Renium reapplies the patch when needed.

Because the helper interacts with Studio's internals, if a Studio update changes something Renium cannot automatically re-discover, only the helper-backed commands pause with an error until Renium is updated.

## Working with an AI agent

- **Zero schema bloat:** Renium exposes a single MCP tool that takes an argument list (or a batch of steps), so agents don't burn context loading dozens of tool schemas.
- **Automatic registration:** The installer registers Renium for Claude Code, Codex, Cursor, Windsurf, Gemini CLI, and OpenCode (keeping a `.renium.bak` backup of every config file it touches).
- **On-demand docs:** Each project gets a compact `RENIUM.md` (~2,500 tokens) and a folder of topic guides that the agent opens only when a task needs them.

![Real game tasks: Renium vs Roblox Studio MCP](assets/benchmarks/ai-real-tasks-speed.png)

![AI agent token cost: Renium vs Roblox Studio MCP](assets/benchmarks/ai-tokens-comparison.png)

## Help

- **Questions & releases:** join the [Discord server](https://discord.gg/wwTFHSSNn3), where every release is announced.
- **Bug reports:** open an issue on [GitHub](https://github.com/Superwheat/renium/issues). Running `rbx report -m "what went wrong"` creates a diagnostics zip you can attach.
- **Full CLI & sync reference:** [tools/renium/README.md](tools/renium/README.md) covers project layout, Live Sync, saved data, playtests, publishing, and building from source.
- **Editor extension:** see the [extension README](tools/renium-vscode-extension/readme.md).
- **Contributing:** read [AGENTS.md](AGENTS.md).

## License

GNU Affero General Public License v3.0 with the Commons Clause condition, which does not grant the right to sell the software. See [LICENSE](LICENSE).
