# Renium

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
| Whole-place binary sync (200k+ instances) | ✅ 3 to 7 s, < 2 GB | ⚠️ Build `.rbxl` only | ❌ Memory / timeout limits | ❌ Plugin-only | ❌ |
| Compact Git-friendly binary stores | ✅ 1 file/service, text diffs | ⚠️ Many JSON / `.rbxmx` files | ⚠️ Many JSON / `.rbxmx` files | ⚠️ 1:1 folder mirror + `sourcemap.json` | ❌ |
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

Measured on a 202,000-instance place on a Windows desktop (v0.6.5), along with peak memory used by Renium's background process:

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

Every pull and push stays under 2 GB of memory.

Compared side-by-side on the same place (time and peak process memory where measured):

| Operation | Renium | Argon 2.0.29 | Rojo 7.7.0-rc.1 | Azul 2.5.0 |
|---|---|---|---|---|
| Studio to files (202,000 instances) | ✅ 3.2 s (0.8 GB) | ❌ failed after 55 s | ❌ `syncback` failed in 3.2 s (1.3 GB, duplicate names); no live full-place pull | ⚠️ Studio-first plugin mirror (plugin API limits; not benchmarked) |
| Files to Studio (202,000 instances) | ✅ 7 s (1.3 GB) | ❌ out of memory at 6.9 GB | ⚠️ offline `.rbxl` build only (no live two-way sync) | ⚠️ `azul build` / `push` via plugin (not benchmarked) |
| Studio to files (20,000-instance subset) | ✅ 0.9 s | ⚠️ 31 s | ❌ no live full-place pull | ⚠️ plugin mirror (not benchmarked) |
| Files to Studio (20,000-instance subset) | ✅ 2.4 s | ⚠️ 27 s | ⚠️ offline `.rbxl` build only | ⚠️ `azul build` / `push` via plugin (not benchmarked) |

### Compact project files that work with Git

Scripts stay plain `.luau` files. Non-script instances are packed into one compressed binary store per service (for example `instances/Workspace.renium`) instead of tens of thousands of tiny JSON/folder trees:

| Format | Disk size |
|---|---|
| 202,000-instance place as `.rbxl` | 37 MB |
| Same place as a Renium project | 41 MB (37 MB of stores, 4 MB of scripts) |

That is 18 store files instead of a file or folder per instance. With Renium's Git setup, store files still diff and merge cleanly as text.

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

## Help

- **Questions & releases:** join the [Discord server](https://discord.gg/wwTFHSSNn3), where every release is announced.
- **Bug reports:** open an issue on [GitHub](https://github.com/Superwheat/renium/issues). Running `rbx report -m "what went wrong"` creates a diagnostics zip you can attach.
- **Full CLI & sync reference:** [tools/renium/README.md](tools/renium/README.md) covers project layout, Live Sync, saved data, playtests, publishing, and building from source.
- **Editor extension:** see the [extension README](tools/renium-vscode-extension/readme.md).
- **Contributing:** read [AGENTS.md](AGENTS.md).

## License

GNU Affero General Public License v3.0 with the Commons Clause condition, which does not grant the right to sell the software. See [LICENSE](LICENSE).
