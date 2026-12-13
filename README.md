<p align="center">
  <picture>
    <source media="(prefers-color-scheme: light)" srcset="assets/icon-black.png">
    <img src="assets/icon-white.png" alt="" width="68">
  </picture>
</p>

<h1 align="center">Renium</h1>
<p align="center"><strong>Two-way sync and playtesting for Roblox Studio</strong></p>
<p align="center">
  <a href="https://github.com/Superwheat/renium/releases/latest"><img alt="Download the latest release" src="https://github.com/Superwheat/renium/raw/badges/release.svg"></a>
  <a href="https://github.com/Superwheat/renium/actions/workflows/native-canary.yml"><img alt="Studio compatibility checks" src="https://github.com/Superwheat/renium/raw/badges/canary.svg"></a>
  <a href="https://discord.gg/wwTFHSSNn3"><img alt="Discord" src="assets/readme/badge-discord.svg"></a>
</p>

Move a door in Studio and the change lands in your project folder. Save its controller in your editor and Studio picks up the new code. Renium keeps both sides in sync, including the references between them.

Use `rbx` from your terminal, editor, or AI agent to build a place offline and run multiplayer tests in the background. **Syncing never publishes your game.**

On our [202k-instance benchmark](#benchmarks), Renium 0.6.18 pushed one script in **0.19 seconds** and stored a **37.09 MB** place in **27.45 MB** of project files.

[Install](#install) · [First sync](#first-sync) · [Playtests](#playtests) · [Benchmarks](#benchmarks) · [CLI reference](tools/renium/README.md) · [VS Code and Cursor](tools/renium-vscode-extension/readme.md)

## Install

Get the [latest release](https://github.com/Superwheat/renium/releases/latest) for your machine.

| Platform | What to run |
| --- | --- |
| Windows | [Install-Renium.cmd](https://github.com/Superwheat/renium/releases/latest/download/Install-Renium.cmd) selects x64 or ARM64 automatically. |
| macOS | Extract the ZIP for your Mac and open **Install Renium.command**. |
| Linux | Extract the ZIP and run `./install.sh`. You can work on saved places without Studio. |

The installer adds `rbx` to your path and offers the editor extension. On Windows and macOS it also installs the Studio plugin. Restart Studio and your editor, then run `rbx dr` in a new terminal to check the installation.

> [!IMPORTANT]
> **Upgrading a shared project?** Update teammates and CI to 0.6.18 or later before editing stores. Renium 0.6.18 reads v10–v14 and writes v14 on the next edit or `rbx bpack`. Earlier releases can’t open v14. You can leave existing stores in place.

## First sync

Open a terminal in a fresh folder with your `.rbxl` file. Replace `MyGame.rbxl` below with its name. For a published place, start in an empty folder and use the place ID instead.

```sh
rbx init
rbx so MyGame.rbxl
rbx lon --wait 120
```

Renium opens Studio in the background, pulls the place into the new project, and watches both sides. Save a script or move a part in Studio to try it. Run `rbx lst` to check sync and `rbx lof` to stop it.

**Already have files?** Use `rbx lon --initial-sync-priority verify --wait 120` to review differences before applying changes. Renium merges independent edits and asks you to resolve competing changes. When several places are open, target one explicitly, for example `rbx --place 123456789 lst`.

<details>
<summary>Project layout, Git, and existing Rojo projects</summary>

```text
renium.project.jsonc
src/
  ServerScriptService/DoorController.server.luau
  ReplicatedStorage/DoorConfig.luau
instances/
  ServerScriptService.renium
  ReplicatedStorage.renium
  Workspace.renium
```

Commit the project config, `src/`, and `instances/`. Scripts remain ordinary Luau files. Binary stores hold the instance tree, properties, attributes, references, Terrain, and geometry. `.renium/` contains local cache and undo data.

- Run `rbx vci` to configure Git for text diffs and Renium's merge driver. Use `rbx vct instances/Workspace.renium` to inspect one store.
- In a Rojo project, `rbx ir --preview` shows the proposed configuration. `rbx init` writes it alongside the Rojo project.
- A [multi-place experience](tools/renium/renium-guides/projects.md) can share packages across places while each place keeps its own folder.

</details>

### Work on one change at a time

With Live Sync off, you choose what moves between the project and Studio.

| Goal | Command |
| --- | --- |
| Pull the open place into the folder | `rbx pl` |
| Push one script and verify its source | `rbx ps src/ServerScriptService/DoorController.server.luau` |
| Find every saved instance named Door | `rbx f Workspace -n Door` |
| Change a saved property without opening Studio | `rbx bs Workspace Lobby.Door -p Transparency --num 0.5` |
| Import a place file offline | `rbx pi MyGame.rbxl` |
| Build a new place file from the project | `rbx bep -o Build.rbxl` |

A full pull replaces local files. A push without paths can remove objects that exist only in Studio. See [sync, review, and undo](tools/renium/renium-guides/sync.md) before reconciling a project with changes on both sides.

## Playtests

For a quick check, run `rbx test --shot client.png`. Renium starts Play, captures the client, reports console errors, and stops Play. Add `--push` to send pending changes first.

For a multiplayer check, keep the session open between commands. This example starts two clients and has player one open a shop. Substitute the path to a button in your game.

```sh
rbx play -s --players 2
rbx inp -p 1 wait-for "Main.Shop.Open" click "Main.Shop.Open" --shot shop.png
rbx play -x --errors
```

Run Luau on the [server or a specific client](tools/renium/renium-guides/runtime.md), [simulate a device](tools/renium/renium-guides/capture-device.md), or [profile a slow frame](tools/renium/renium-guides/performance-profiler.md). On Windows you can record video with game audio even while `rbx audio mute` keeps your speakers quiet.

### Save and publish

Run `rbx status` to see how Studio saves the place. In Team Create, collaborators can see synced edits immediately. Save local places in Studio to keep the changes in the original file.

When you’re ready to ship, `rbx publish --dry-run` checks the target without uploading. The [publishing guide](tools/renium/renium-guides/publishing.md) covers publishing from a signed-in Studio session and from CI.

## AI agents

Run `rbx mcp --install` to register Renium with detected agents. For a manual MCP setup, use `renium mcp` as the server command. The server exposes one tool, `rbx`. It accepts a single command or a sequence of steps and returns screenshots inline.

An agent can search for `OpenDoor` and read its definition in `DoorController` in one call.

```json
{
  "steps": [
    ["sg", "OpenDoor", "--fn"],
    ["sr", "DoorController", "--fn", "OpenDoor"]
  ]
}
```

`rbx init` writes a short `RENIUM.md` and topic guides into your project. They explain which checks can run against files and when to use a live test.

## Benchmarks

On our Windows x64 test machine, Renium 0.6.18 pulled the place into an empty project in **2.27 s**. Pushing everything into an empty place took **7.39 s**. Renium then spent another **3.20 s** reading the result back in the background.

![Renium 0.6.18 sync times and peak working sets. One property took 0.25 s to push, a 200-script push took 0.54 s, and a full push peaked at 1.21 GiB.](assets/benchmarks/renium-202k-operations.png)

### What changed in 0.6.18

We imported the same 37.09 MB place with both releases. The new format reduced the stores from **33.07 MB to 23.51 MB**. All 684 Luau files were byte-for-byte identical. Together, scripts and stores came to **27.45 MB**, or **0.74×** the source file size.

![A 37.09 MB place produced 37.00 MB of project files on 0.6.17 and 27.45 MB on 0.6.18.](assets/benchmarks/tool-comparison-disk-size.png)

Store v14 packs collision meshes more tightly. The savings depend on your place. Older stores that compress an entire service in one block can grow when split into smaller blocks for editing.

Import and repack times improved slightly. Build times varied enough that each release was faster in one batch.

![Median offline import fell from 1.40 to 1.34 seconds, repacking from 0.68 to 0.63 seconds, and building from 1.47 to 1.30 seconds.](assets/benchmarks/tool-comparison-speed-memory.png)

<details>
<summary>How we measured speed, memory, and file size</summary>

- **Live sync.** We ran the [speed suite](tools/renium/scenarios/speed.py) on private copies of a 202,552-instance place in Studio 0.750.0.7502041. Times are medians of three runs. The edit and pull tests add 500 parts and 200 scripts. The Terrain test fills and clears a 64-stud cube and reads the voxels back. Opening the place took another 13.74 s, excluded from the sync times.
- **Memory.** We sampled the CLI and its daemon every 20 ms. Each figure is the largest working set observed for either process across the three runs. It excludes Studio.
- **Offline.** We alternated the published Windows x64 binaries for four fresh imports (`pi`) and four repacks (`bpack`) per version. Each repack checked stores already in that version’s format and rewrote zero files. For builds (`bep --base`), the first four favored 0.6.17 and the next eight favored 0.6.18. The graph shows the combined medians. We also built eight times with 0.6.18 reading v12 stores. All 32 builds produced the same file hash, and a full comparison found no differences from the original place.
- **Size.** We counted bytes in `src/` and `instances/` after import, using 1 MB = 1,000,000 bytes. Cache, filesystem padding, the original place, and generated files are excluded.

The [chart source](assets/benchmarks/render.py) contains the plotted values. Run it with Python, Playwright, and Chrome to regenerate the PNGs.

</details>

<details>
<summary>Earlier comparisons with Rojo, Argon, and Azul</summary>

The [earlier comparisons](https://github.com/Superwheat/renium/tree/v0.6.17/assets/benchmarks) used an earlier copy of the place. The tools exported different subsets of the data.

| Tool | Result on that fixture |
| --- | --- |
| Rojo 7.7.1 | Syncback stopped on duplicate and invalid names. After renaming over 13,600 instances on a copy, export took 9.9 s and produced 153 MB. The 4.0 s rebuild omitted eight root objects. |
| Argon 2.0.29 | The Studio export stopped after 55 s. The push ran out of memory at 6.9 GB. |
| Azul 2.5.0 | Live sync exported scripts in 16.1 s. Including `azul pack` took 31.0 s and produced 367 MB. That snapshot omitted Terrain, mesh geometry, and about 5,900 instances. |

</details>

<details>
<summary>Earlier AI benchmarks with Roblox Studio MCP</summary>

In November 2026 we gave agents 12 tasks and checked the results in Studio. Across the 11 tasks both tools completed, agents using Renium took **40% less time** in total. Studio MCP was faster on the What’s New panel. Only Renium finished the Skid Pad map.

![Earlier agent trial with four Renium attempts per task and one Studio MCP attempt. Renium passed 46 of 48 runs and Studio MCP passed 11 of 12.](assets/benchmarks/ai-real-tasks-speed.png)

A separate trial measured token use across 30,000 calls per tool. It used Renium 0.6.6 and the `o200k_base` tokenizer.

![Mean tokens per call were 493 for Renium 0.6.6 and 774 for Studio MCP.](assets/benchmarks/ai-tokens-comparison.png)

</details>

## The native helper

Some Studio operations need access beyond the plugin API. Renium uses a native helper for tasks such as reading protected properties and transferring large places. Outside a small allowlist, `rbx access` asks you to approve each operation. Use `rbx access mode read-only` to block protected writes.

On Windows the helper loads into the running Studio process. On macOS, Renium installs a launcher in the Studio app bundle and backs up the original executable. Use `rbx setup --uninstall` to remove the integration. If a Studio update breaks a native operation, Renium uses the plugin where possible and reports anything it can’t transfer safely. [Native compatibility](tools/renium/renium-guides/native-compatibility.md) explains how to check your build.

## Help and development

- [CLI guide](tools/renium/README.md) · [Editor extension](tools/renium-vscode-extension/readme.md) · [Release notes](tools/renium-vscode-extension/changelog.md)
- [Ask on Discord](https://discord.gg/wwTFHSSNn3) or [report an issue](https://github.com/Superwheat/renium/issues). Include your Renium version, Studio version, and steps to reproduce.
- [Build from source](tools/renium/README.md#build-from-source) · [Contributor guidelines](AGENTS.md) · [GNU AGPLv3 with Commons Clause](LICENSE)
