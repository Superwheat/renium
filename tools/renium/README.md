# Renium CLI

`rbx` is the Renium command-line tool: two-way Roblox Studio sync, offline script and saved-data editing, background Studio and playtest automation, captures and profiling, Open Cloud, and a single-tool MCP server (`rbx mcp`) for AI agents.

Installation, benchmarks, and native helper details are in the [main README](../../README.md). The VS Code and Cursor extension is documented in the [extension README](../renium-vscode-extension/readme.md).

- `rbx` or `rbx --help` lists every command.
- `rbx COMMAND --help` (or `rbx help COMMAND`) shows a command's options and examples.
- `rbx docs` lists the topic guides, `rbx docs readme` prints this reference, and `rbx docs TOPIC` a guide or Roblox's current documentation of a class, member, enum or datatype (`rbx docs Humanoid.MoveTo`) or of a subject (`rbx docs data stores retry`) right in your terminal (`--serve` opens it over local HTTP). Words for a job (`rbx docs undo a change`) print the command that does it and what its guide says. The first Roblox lookup of a day downloads that documentation (26 MB).

## Global options

Any command accepts these options:

| Option | Purpose |
|---|---|
| `--place <NAME\|FILE\|ID\|GAME:PLACE>` | Target one Studio place (also via `RENIUM_PLACE`) |
| `--project <PATH>` | Use a specific `renium.project.jsonc` instead of nearest-project discovery |
| `-r <DIR>` | Leading root flag to run a command in another project folder |
| `--output-mode text\|json\|pretty` | Switch between compact text (default) and structured JSON |
| `--fields KEY,KEY` | Keep only selected keys in the result |
| `--yes` | Approve push review holds without prompting |
| `--daemon <NAME>` | Use a named Renium daemon |
| `--log-level <LEVEL>`, `-v`, `--color`, `--backtrace` | Control diagnostics and formatting |

## Setup, updates, and MCP

```powershell
rbx init                       # create a project here (or link an existing Rojo project)
rbx so Place.rbxl              # open the place in Studio (or open it yourself)
rbx lon                        # start two-way Live Sync (after rbx pi, run rbx pl once first)
rbx pi Place.rbxl              # optional: import a saved .rbxl/.rbxlx offline without Studio
rbx setup --status             # check plugin, macOS helper, agent notes, and MCP registration
rbx upd check                  # check for signed updates
```

- **Project initialization (`init`)**: creates `renium.project.jsonc`, `src/` (outside Rojo and multi-place folders), and, only where a coding agent runs or is installed, the agent guides (`AGENTS.md`, `CLAUDE.md`, `RENIUM.md`, and `RENIUM/`). `instances/` is created only with `--with baseplate`; otherwise the first pull creates it. In a Rojo folder, `rbx init` writes one short `renium.project.jsonc` that names `default.project.json`, so both tools share the same tree and teammates can stay on Rojo (until 0.7.8 it copied the Rojo file into a separate Renium project). Pass `--with baseplate` to start a new game from the floor, spawn, light and settings of a new place in Studio, `--with git,wally,selene,docs,roblox-ts` to scaffold extras, or `--preview` to inspect the plan first. No other command creates a project unasked.
- **Machine setup (`setup`)**: run by the installer. Installs the Studio plugin (`Renium.rbxm`), installs the macOS Studio launcher patch on macOS, writes the short `rbx` note to installed agents' global instructions (`~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md`, `~/.gemini/GEMINI.md`, `~/.config/opencode/AGENTS.md`, `~/.codeium/windsurf/memories/global_rules.md`; only the installed program writes it, not a copy run from another folder), and registers the `renium` MCP server. On Linux, Studio runs through Vinegar (`flatpak install flathub org.vinegarhq.Vinegar`), and the first `rbx so` downloads Wine and Studio and installs the plugin. Use `--status` to inspect, `--repair` to reinstall, `--uninstall` to remove all of the above (restoring the original macOS Studio binary), and `--dry-run` to preview.
- **MCP server (`mcp`)**: `rbx mcp` exposes `rbx` over stdio as one MCP tool: command lines in `run` with long text in here-documents, overlapping calls (in order for one place, side by side for different places), inline capture images (`images: "all"|"full"|"last"|"none"`), pagination (`more`), going on with a stopped batch from its corrected step (`resume`), keeping a batch as a check of the project (`keep`), and per-step `timing`. Run `rbx mcp --install` or `rbx mcp --uninstall` to add or remove the server entry across detected agents (Claude Code, Codex, Cursor, Windsurf, Gemini CLI, OpenCode); existing config files are preserved with a `<file>.renium.bak` backup.
- **Updates (`upd`)**: `rbx upd check`, `rbx upd apply`, and `rbx upd auto [on|off]`. Signed releases can also install automatically while no Studio is connected and nothing else of Renium is running (`rbx upd auto off` disables this). Project guides refresh automatically when Renium updates.

## Project layout and configuration

```text
renium.project.jsonc
src/
  ServerScriptService/Main.server.luau
  ReplicatedStorage/Config.luau
instances/                       # created by the first pull or rbx init --with baseplate
  ServerScriptService.renium
  ReplicatedStorage.renium
RENIUM.md
RENIUM/
sourcemap.json
.renium/
```

- **Scripts (`src/`)**: the filename suffix sets the Roblox class: `.server.luau` is a `Script`, `.client.luau` a `LocalScript`, and `.luau` a `ModuleScript`.
- **Instance stores (`instances/*.renium`)**: compressed per-service stores holding non-script instances, properties, attributes, tags, references, Terrain, and geometry. Do not edit stores by hand; edit in Studio, in the editor extension, or with `rbx` commands. Inspect any store with `rbx vct FILE` or `rbx v FILE [--json]`.
- **What to commit**: commit `renium.project.jsonc`, `src/`, `instances/`, and `RENIUM.md` with `RENIUM/` (the guides and kept checks). Keep `sourcemap.json`, `RENIUM/map.md`, root `.rbxl`/`.rbxlx` files, and `.renium/` local (sync state, cache, and undo history).
- **Multi-place experiences**: place `renium.experience.json` at the root with one project per place under `places/<alias>/`. Work inside a place folder or pass `--place <alias|placeId>`. Manage places with `rbx pa` (add), `rbx pn` (alias), and `rbx po` (reorder).

### Configuration and Rojo projects

```powershell
rbx cfg list --origins
rbx cfg set liveSync.initialSyncPriority verify
rbx pv                         # validate project config and mappings offline
rbx fmt                        # format renium.project.jsonc
rbx xp src/Workspace/Door      # explain how a path maps to instances
rbx ir default.project.json --preview
rbx ad build --check
rbx sm -o sourcemap.json
```

`renium.project.jsonc` supports custom `tree` mappings (such as `src/server`, `src/client`, `src/shared`), `mounts`, `syncRules`, `globIgnorePaths`, and directional `filters`. `rbx cfg set` defaults to the active place; pass `--scope user`, `workspace`, or `experience` for wider settings. In a Rojo folder, keep `default.project.json` with `rbx init` (or run `rbx ir --apply` to turn the project into Renium's own for good when leaving Rojo). Put `rojo = "Superwheat/renium@0.7.9"` in `rokit.toml`, `aftman.toml`, or `foreman.toml` (tested on Linux; mise also installs Renium) so scripts, tasks, and GitHub workflows calling `rojo` run Renium instead. Rojo's command lines (`init --kind`, `serve`, `build`, `sourcemap`, `syncback`, `upload` with an Open Cloud key or `--cookie`, `fmt-project`, `plugin install`) work with no port to enter; `upload` does not look up Studio's login when given neither. `.jsonc` data, model, metadata, and project files are read wherever Rojo reads them, sibling folders like `"$path": "../shared"` work (including pulls, Live Sync, and undo), and symbolic links and Windows junctions (as pnpm makes them) are followed on all systems without an `.npmrc` setting. Live Sync keeps running when Git switches to a commit from before Renium. Studio edits pull back into scripts, `.meta.json`, `.model.json`, `.rbxm`, `.rbxmx`, `.txt`, `.csv`, and project-file values in Rojo's formats (modules made from `.toml` and `.json` files take nothing back, and the pull names them), while Renium-only data stays in `instances/`, which Rojo does not read. See [rojo.md](renium-guides/rojo.md). `rbx sm --cached --stdout --filter GLOB` queries the cached sourcemap.

## Live Sync, manual sync, and undo

### Live Sync

```powershell
rbx lon --wait 120             # start Live Sync and wait for the initial comparison to settle
rbx lst --details              # inspect Live Sync state, pending edits, or conflicts
rbx lof                        # stop Live Sync
rbx rp                         # retry failed/pending edits after fixing the cause
rbx dp                         # discard pending edits
```

Live Sync mirrors the whole place both ways. In a new folder it pulls every service; in an existing project it reconciles against the last common sync baseline. Unsaved editor buffers do not sync. File edits made during Play reach the Edit place at once; the running test keeps its scripts until `rbx play -r`.

- **First-connection conflicts**: independent edits merge automatically. If both sides changed the same value differently, Live Sync pauses without overwriting either side and lists each conflict on one line with its ID and what Studio, the files and the last sync hold. Decide individually with `rbx lon --resolve ID=studio|editor` (repeatable) or resolve all at once with `rbx lon --prefer studio|editor`.
- **Verify before applying**: start with `rbx lon --initial-sync-priority verify --wait 120` (or `rbx cfg set liveSync.initialSyncPriority verify`) to list differences in `rbx lst --details` without writing to either side until you choose.
- **Team Create**: every collaborator can stay connected and pull, push, run Luau, and playtest, while one Renium at a time runs Live Sync (`liveSyncHolder`). Renium also respects the lock held by Rojo's plugin and holds it too, so both do not sync into the same place at once. `rbx lon --take-over` moves Live Sync to your session and stops the other holder's.

### Manual pull and push

```powershell
rbx pl -s StarterGui --wait 30
rbx ps src/ServerScriptService/Main.server.luau
rbx ps --verify                # compare script sources against Studio without pushing
```

- **`pl` (pull)**: brings Studio changes into files and keeps every local file, edit, and deletion it has not synced (`keptFiles`, `conflicts`); files it removes because Studio no longer has them are listed in `removedPaths`. Use `rbx pl -s SERVICE --replace-local` to take Studio's copy of an entire service.
- **`ps` (push)**: pass specific scripts, folders, or stores (`-s SERVICE`, `-i ID` for scoped store edits, `-u` to upsert without deleting). Pushing with no paths sends every file edit and leaves Studio's own changes and content alone; if both changed the same thing differently, nothing is sent and the answer lists the `conflicts`. `--replace-studio` makes Studio hold exactly what the files hold. Every script push checks Luau syntax (`--no-check` to skip) and automatically verifies all pushed script sources against Studio.
- **Push review holds**: pushes above `liveSync.changesThreshold` (default `5`; `0` holds all) fail with `heldForReview` without applying; rerun with `--yes` or decide with `rbx rv apply|skip`. Script files named explicitly on `rbx ps` bypass the hold once they pass syntax checks.

### File-backed undo

```powershell
rbx rev --list --limit 50
rbx rev --sync latest
rbx rev --preview ID
rbx rev --through ID
rbx rev --path src/ServerScriptService/Main.server.luau --print
```

Commands keep what they change in scripts and instances under `.renium/editor-history`; `rbx rev --list` names it. `rbx rev --path FILE` brings one script back, and `rbx rev --sync latest` (or an ID) undoes a whole command and leaves later edits alone, or says which of them stand in its way. `--preview ID` and `--through ID` inspect and apply a multi-entry chain as one guarded local restore. Live Sync carries restored files to Studio automatically; without Live Sync, add `--apply-studio`.

## Scripts and saved data

### Scripts

```powershell
rbx sg -E 'Fire(Server|AllClients)' --in src/ServerScriptService --fn
rbx sg --requires DataHandler    # who requires a module; --unrequired lists those nobody does
rbx sg --remotes --in Shop       # each remote with its handler, what it calls and who fires it
rbx sg --unkept                  # event connections that pile up
rbx ss DataStoreService UpdateAsync
rbx sr DataHandler:GetProfile,Save
rbx sr ServerScriptService.Main:1-60 src/ReplicatedStorage/Config.luau --all
rbx se src/ServerScriptService/Main.server.luau 'local speed = 16' 'local speed = 24'
rbx se src/ServerScriptService/Rounds.server.luau --new draft.luau
rbx se Shop:Buy,Sell --to Trade   # move functions into another module with what they need
rbx ck                         # offline Luau syntax check (defaults to Git-changed scripts)
```

- **`sg` / `ss`**: `sg` greps script source with enclosing function ranges (`-E` regex, `-i` ignore case, `-w` whole words, `--in PATH|NAME|PATTERN`, `--not TEXT`, `-c` counts, `-o` matches only, `--fn` full matching functions and handlers); `ss` lists scripts containing all keywords.
- **`sr`**: reads one or more scripts by file path, unique script name, or instance path (`ServerScriptService.Main`), with line ranges (`FILE:1-60,200-`), functions, handlers, constants and table keys (`FILE:NAME,NAME`), `--outline` (automatic for scripts of 120+ lines), or `--all`; a folder lists its scripts.
- **`se`**: atomic search-and-replace across one or more scripts (`-f OTHER_FILE ...`), with automatic Luau syntax verification and push (`--all`, also over a folder, `--no-push`, `--new` from a file or stdin); `--to MODULE` moves functions or lines into another module.
- **`ck`**: checks Luau syntax offline without executing code (`rbx ck -` reads stdin) and names requires that lead to no module and names defined nowhere.

### Saved instances and stores

These commands edit project files directly so Studio can stay closed; Live Sync sends the changes to Studio, or add `--push` to push immediately without review.

```powershell
rbx f Workspace -n Door --limit 5
rbx tr Workspace Lobby --depth 2
rbx in Workspace Lobby.Door -F props,attrs
rbx ui StarterGui.Shop
rbx bg Workspace Lobby.Door Anchored Transparency
rbx bs Workspace Lobby.Door -p 'Transparency=0.5' -p 'CanCollide=false' --push
rbx bs Workspace Lobby --where 'is:Part Transparency>0.5' -p CanCollide=false --push
rbx ba Workspace Lobby -n Pad -c Part -p 'Anchored=true' -p 'Size=[4,1,4]' --push
rbx cp Workspace Lobby.Pad -I Props -n Pad2 --push
rbx mv Workspace Lobby.Pad Lobby.Sign -I ReplicatedStorage.Props --push
rbx rn Workspace Lobby --where 'Glass' --replace Glass Window_ --push
rbx br Workspace Lobby.OldPart Lobby.Sign --push
```

- **Targets**: `Workspace Lobby.Door` or `Workspace.Lobby.Door` on every command, `-i ID|PATH`, `-x INDEX`, `-n NAME`, `-c CLASS`, and inline ordinals (`Border[2]`) for same-named siblings. Omit the target on `bg`/`bs` to address the service itself (`rbx bs Lighting -p 'ClockTime=18.25'`).
- **UI**: `rbx ui TARGET` prints a UI and everything below it with its layout, text, and color values that are not the default, from the project files or, with `-p 1`, from a running client.
- **Values**: JSON, plain text (`Material=Neon`), or a Luau constructor (`Size=UDim2.fromScale(.5,.1)`). `-p @Price=250` sets an attribute, `-p Position.Y=9` one part of a value, `-p Position.Y+=2` changes what each instance has, and `-p Tags=Breakable,Safe` the tags.
- **Batches**: pipe a tree of instances as `rbx tr` prints it, or JSON ops (`add`, `upsert`, `set`, `clone`, `rename`, `move`, `remove`), to `rbx ba - --push` for atomic multi-instance edits, or query stores in bulk with `rbx bb Workspace -j '{"ops":[{"type":"counts"}]}'`.

### Offline place and model files

```powershell
rbx v Place.rbxl --json
rbx q Place.rbxl -n Door -c Model --props StreamingEnabled
rbx cmp Before.rbxl After.rbxlx --full
rbx cmp Before.rbxl --full --path Workspace.Map --bounds
rbx bep -o place.rbxl          # build a place file offline from the stores
rbx build -o place.rbxl        # full project build (also supports --watch, --plugin, --sourcemap, Wally, roblox-ts)
rbx pi Place.rbxl              # import a place file into the project offline
rbx bem Workspace Lobby.Car -o model.rbxm
rbx bim Workspace Lobby.Props --model model.rbxm
```

`q` searches `.rbxl`/`.rbxlx` files without Studio, including `NotScriptable` saved fields. `cmp` compares scripts by default, or all instances, properties, attributes, references, and serialized Terrain with `--full` (and compares selected scripts between two project folders with `--scripts`). `bep` builds directly from stores and preserves unsynced services and engine geometry from `--base ORIGINAL.rbxl` (or automatically from the place imported by `pi`); `build` adds optional Wally, `roblox-ts`, sourcemap, and watch orchestration.

## Protected properties and functions

```powershell
rbx access read Workspace StreamingEnabled
rbx access write Workspace.Mesh CollisionFidelity Hull
rbx access call HttpRbxApiService GetAsyncFullUrl '["https://users.roblox.com/v1/users/1"]'
rbx access approve REQUEST_ID
rbx access mode read-only
rbx native-probe --pid PID
```

`access` reads and writes engine properties blocked by Studio's scripting API in Edit mode via the native helper on Windows and macOS, and calls supported `HttpRbxApiService` functions (`GetAsyncFullUrl`, `PostAsyncFullUrl`).

- `access read` accepts up to 64 targets for the same property under one approval; `access batch` groups up to 32 ordered function calls under one approval.
- Default mode (`ask`) returns an `approval-required` request for unlisted operations; approvals expire and are single-use (`access approve ID` / `access reject ID`). `rbx access mode read-only` refuses protected writes and calls; `read-write` requires `--accept-risk`.
- `rbx native-probe --pid PID [--require-native]` runs read-only structural checks per native operation (`--studio PATH_TO_STUDIO_EXECUTABLE` does so without starting that Studio), and `rbx native-patch status|list|update|clear` manages signed per-Studio-version native hotfix patches.

See [data-properties.md](renium-guides/data-properties.md) and [native-compatibility.md](renium-guides/native-compatibility.md) for details.

## Studio lifecycle, playtests, and live Luau

### Studio lifecycle

```powershell
rbx so Place.rbxl              # open a local file or [UNIVERSE_ID:]PLACE_ID in the background
rbx ro --check                 # report the remembered place and connection state
rbx status                     # connection, persistence (teamCreate/saved/unsaved), play state, diagnosis
rbx cs --wait 30               # list connected Studio windows and orphan test processes
rbx save                       # save a local place to its file; Studio stays open
rbx sx --save                  # save and close a local place (--terminate discards unsaved work)
```

`so` and `ro` launch Studio behind your windows without taking focus and dismiss common startup dialogs (Auto-Recovery with Ignore, Lighting Technology Migration with Continue, and the macOS plugin HTTP 500 alert).

### One-shot checks, Play sessions, and live Luau

```powershell
rbx test --push Main Shop --at Workspace.Lobby.Pad --until 'shared.Ready' --server 'return shared.State' --shot
rbx do shop                        # run a kept check again: "same as before", or what changed
rbx test --saves copy --server 'return shared.Buy("Sword")'   # real saves are read, never written
rbx play -s --players 2
rbx l --server "return #game.Players:GetPlayers()"
rbx lc "return game.Players.LocalPlayer.Name" 1
rbx wait -p 1 "game.Players.LocalPlayer.PlayerGui.Main.Visible" --shot
rbx co --server --level error -n 20
rbx play -x
```

- **`test`**: checks and pushes named scripts (bare `--push` pushes all changes), starts or restarts Play, stands the player at `--at`, waits on `--until` / `--client-until` / `--until-console`, evaluates `--server` / `--client` chunks, captures `--shot`, surfaces server and client console errors with local `.luau` source lines, and stops any session it started unless `--keep-open`. Supports `--setup`, `--teardown`, and reusable `--fixture FILE` JSON files.
- **`play`**: `-s` starts solo Play; `--players N` starts a local server and `N` clients (`--add-players N` and `--leave -p N` test join/leave churn); `-r` restarts your session with `--push` or `--device NAME` in one step; `-x` stops Play and automatically surfaces any console errors (`--kill-orphans` closes orphaned test windows).
- **`l` / `lc`**: `l` runs Luau in Edit when stopped or on the server during Play (`--edit` and `--server` pin the target; `-f FILE -a ARG` runs a script file with arguments). `lc CODE PLAYER` targets a play client (`--detach NAME` / `--collect NAME` for long-lived samplers). Edit-mode chunks run in Renium's sandbox with auto-yielding to stop runaway loops; a loop runs up to 0.2 s before it yields, in Play too.
- **`co` / `wait`**: `co` reads server or client consoles (`--level`, `--grep`, `-F`, `--since-seq`); `wait` polls a Luau condition (`--result`, `--shot`, `-t SECONDS`) or waits a fixed duration (`rbx wait 30s`).

## Input, captures, audio, and performance

### UI and background input

```powershell
rbx ui Shop -p 1 --depth 3 --include layout,overlaps
rbx inp -p 1 wait-clickable "Shop.Open" 5s click "Shop.Open" text "code" key Return --result 'return true' --shot
rbx inp -p 1 drag "Settings.Volume.Knob" 315,430
rbx inp -p 1 stick L 0,1 wait 500 stick L 0,0 key ButtonA
rbx go "Workspace.Shop.Door" -p 1
```

All input runs through the game's input pipeline without touching your cursor or window focus. `inp` chains keyboard (`key`, `kd`, `ku`, `hold`, `text`; on Windows also the keys Roblox binds itself, such as `1`, `Tab` and `Escape`), mouse/UI (`click`, `right`, `move`, `down`, `up`, `drag`, `su`, `sd`), Windows Play gamepad (`ButtonA`..`DPadRight`, `stick L|R X,Y`, `trigger L2|R2 VALUE`), the fingers of a phone (`touch`, `touch-move`, `touch-up`, `pinch`), waits (`wait`, `wait-for`, `wait-any`, `wait-clickable`, `click-if-visible`), and Roblox prompt handling (`dismiss`, `press LABEL`), with optional `--result`, `--shot`, `--failure-shot`, `--profile`, and `--frames-ms`. Single-action shortcuts: `pr` (press), `ty` (type), `go` (walk and jump the character to paths or positions `X,Y,Z` in order).

### Screenshots, recordings, quality, and devices

```powershell
rbx sc --studio
rbx sc --preview StarterGui.Menu --preview-set Panel.Visible=true -o menu.png
rbx rs -p 1 -o clips/jump.mp4 --max-seconds 10
rbx re --at-ms 0,250,500,750
rbx rf clips/jump.mp4 --page 1
rbx gfx max --player 1         # raise quality for visual checks; run `rbx gfx restore --player 1` after
rbx dev set "iPhone 16 Pro" "iPad 10th Generation" --shot ui.png   # in Edit or your running test
```

- A capture gets a file in your project only when you name one (`sc menu.png`, `--shot menu.png`, `rs -o jump.mp4`). Without a name it goes to Renium's own data folder, the answer says where, and Renium removes it after a week or once newer captures pass 1 GB. Review images follow the same rule.
- `sc` captures Edit (`--studio`) or a play client (`-p 1`), supporting `--look-at PATH` from a free side or with `--around` from all sides, also of stored models and effects (`--from`, `--fov`, `--no-ui`, `--lit`), `--frames-ms 0,100,250` for the moments after an effect plays or `--run LUAU` starts, `--crop`, `--annotate`, `--wait-assets`, and Edit-only `--preview` clones.
- `rs` records up to 60 FPS H.264 MP4 (`--fps 1..60`, `--max-seconds 1..300`). On Windows it also captures synced AAC game audio even while `rbx audio mute` or `rbx audio auto` keeps your speakers silent (`--no-audio` for video only). `re` finalizes the clip and renders a review contact sheet or selected frames (`--at-ms`, `--frames`, `--page`, `--frame`, `--no-review`); `rf` reviews any saved MP4 offline.
- `re` also lists the sounds that played (when, how loud at the player's ear, how far away) and, with an audio track, the loudness over time; `soundsWrong` names clicks, sounds that never loaded, play twice or are cut off. `rf SoundService`, `rf SCRIPT.luau`, `rf ID` and `rf FILE.ogg` tell what sounds are like without Studio.

### Audio, unfocused FPS, network, and profiling

```powershell
rbx audio auto --global        # mute unfocused Studio windows automatically (mute|unmute|auto|off|status)
rbx fps unlock --global        # Windows: keep unfocused Studio at full FPS (unlock|default|status)
rbx net set --player 1 --preset mid
rbx perf --player 1 --seconds 5   # what limits the frame, slowest frames, scopes and scripts, memory
rbx perf --player 1 --seconds 20 --a 'LUAU' --b 'LUAU'   # is B faster than A
rbx perf scene --player 1         # what of the view costs drawing (assets, network), --all: every single thing
rbx perf changing --player 1      # what changes by itself, and which lamps redraw their shadows for it
rbx perf heap --server
rbx perf analyze FILE.gprx --worst game   # the worst frames by the game's own work (--scope, --each frame, --during 2..4.5)
rbx perf means updatePerform      # what a scope of the engine does
rbx net watch --player 1          # what the player received each second since the join
rbx pf use galaxy-a14 --player 1  # one player of a test on a weak phone, on every system
rbx pf use iphone-11           # Windows: constrain Studio CPU/cores/memory (ls|cal|use|show|off|adv)
```

- `audio` and `fps` accept `-p N`, `--pid PID`, or `--global` (synced with user settings `studioAudioMode` and `studioFpsMode`).
- `net` applies per-client latency, jitter, packet loss, and bandwidth (`normal`, `mid`, `high`, `poor`, `mobile`, `slow`, or custom `--in-delay`/`--out-loss`/etc.) without restarting Play (`rbx net restore --player 1` reverts).
- `perf --seconds N` (or `start` and `stop` while you act) records every frame with the MicroProfiler and says what limits it, with the time of scripts, physics, rendering and GPU, the slowest frames and what made them long. `--a`/`--b` and `compare` tell whether a change is faster, `scene`, `changing`, `assets` and `network` name what costs drawing, shadows, memory and traffic, `heap` finds what Luau keeps, and `analyze` reads a saved `.gprx` offline: its worst frames with their contents, a scope frame by frame, or one moment beside the rest.

## Packages, publishing, Open Cloud, and Git

### Packages, links, and Wally

```powershell
rbx pd ReplicatedStorage.SharedPackage   # mark Changed
rbx pp ReplicatedStorage.SharedPackage   # publish without dialogs (needs authorization)
rbx pu ReplicatedStorage.SharedPackage   # revert to published version
rbx upl ReplicatedStorage.SharedPackage  # unlink PackageLink while keeping contents
rbx lkp --share --path ReplicatedStorage.Public
rbx lk --experience                      # sync local, Git, and cross-place shared links
rbx wally                                # install Wally packages from wally.toml
rbx wally --update                       # the newest versions wally.toml allows
```

Edits inside an owned Roblox package automatically mark it Changed while keeping its `PackageLink`. Local, Git, and cross-place shared links are managed with `lka`, `lk`, `lks`, `lkb`, `lkp`, and `lkd`.

### Publishing places

```powershell
rbx publish --dry-run
rbx --place lobby publish
rbx publish --as 456 --universe 123 --dry-run
rbx publish --open-cloud --file build.rbxl --universe 123 --place-id 456
```

- **Default (`rbx publish`)**: publishes the open Edit session to its existing place with your Studio login once Live Sync settles; refuses during Play or while file changes/conflicts are pending (`--allow-pending` overrides).
- **Publish As (`--as PLACE_ID`)**: uses Studio's native Publish As on Windows and Linux (`--saved` to save without publishing, `--allow-play` during Play). `--as new` makes a private experience first. A place opened from a file needs `--as` once; after that `rbx publish` alone takes that file to the same place. Combine `--as PLACE_ID --open-cloud` to snapshot the open Edit place and upload via Open Cloud.
- **Open Cloud (`--open-cloud`)**: builds the project (or uploads `--file`) with an API key. Before using Open Cloud, read [publishing-validation.md](renium-guides/publishing-validation.md): Roblox's Open Cloud place API cannot update `EditableImage`, `EditableMesh`, `PartOperation`/`UnionOperation`, `SurfaceAppearance`, or `BaseWrap`. Sync and Git pushes never publish; if a publish is unconfirmed, check Version History before retrying.

### Open Cloud, image uploads, and Creator Store

```powershell
rbx oc key add studio          # store an API key from a hidden prompt (DPAPI / Keychain)
rbx oc games "My Game"
rbx oc fetch "My Game" -r ./MyGame
rbx oc place history
rbx oc data get PlayerData 'user-{00..15}' --sum coins
rbx oc server logs --severity error
rbx iu icon.png --group 42     # upload via Open Cloud key, or open Studio login (--login on Windows)
rbx as "wooden crate" --limit 5
rbx ai ASSET_ID --parent Workspace
rbx gm "small wooden crate" --parent Workspace --name Crate --wait-job
```

`rbx oc` runs without Studio using stored keys (`--key NAME`), `ROBLOX_API_KEY`, `--key-env`, or `--oauth-env` (and `--anonymous` for public reads). Run `rbx oc routes` or `rbx oc CATEGORY --help` to inspect actions across `data`, `ordered`, `memory`, `universe`, `place`, `restriction`, `secret`, `notification`, `advertising`, `analytics`, `avatar`, `badge`, `experiment`, `event`, `ai`, `matchmaking`, `thumbnail`, `user`, `group`, `localization`, `interaction`, `team`, `asset`, `creator-store`, `pass`, `config`, `luau`, `server`, `product`, `request`, and `batch`. `rbx iu` also supports batch `--manifest`, `--verify`, and Windows local staging (`--stage`, `--audit`, `--replace`, `--clean`). Creator jobs (`ai`, `gm`) accept `--wait-job` or can be polled with `rbx js JOB_ID`.

### Git and live collaboration

```powershell
rbx vci                                                  # hold the stores as text in Git, for diffs, blame and reviews (once per project)
rbx vci --github                                         # add a PR workflow showing game changes (scripts, instances, values)
rbx cmp HEAD                                             # what is not committed yet, in words
rbx cmp HEAD Workspace.Map.Door --log                    # who changed it, when and how
rbx vcm --staged instances/Lighting.renium --prefer theirs
rbx collab start --relay                                 # share the project live with other editors
rbx collab join wss://host.trycloudflare.com/?token=abc -r ./proj
```

`vci` installs `.gitignore` and `.gitattributes` and sets up the repository so that Git holds each `.renium` store as text, one line per property, while the file in the project stays the compact one. Pull requests on GitHub show which value of which instance changed line by line, take comments on that line, and merge with GitHub's own button; `git blame` names who set a value, and branches merge per instance and property (`vcm`). Services with more than 50,000 instances or files over 8 MB stay binary there; their changes show in `git diff`, `git blame`, `rbx cmp`, VS Code, and the comment of `rbx vci --github` (which sums up changed scripts, instances, and values on each pull request). In a project that already uses Git, everyone needs 0.7.9 before `rbx vci` is run again; new clones set themselves up with their first `rbx` command. When a Git merge reports a store conflict, resolve it with `rbx vcm --staged FILE --prefer ours|theirs` and `git add FILE`. For real-time multi-editor file sync, `collab` supports `start`, `join`, `status`, `invite`, `stop`, and `relay deploy|set|clear|show`.

## Plugins

```powershell
rbx plugin new my-plugin
rbx plugin check ./my-plugin
rbx plugin install ./my-plugin --dev
rbx plugin list
rbx plugin info my-plugin
rbx my-plugin hello --name World
```

Plugins extend `rbx` with custom commands without modifying Renium. `plugin new` scaffolds a Rust starter with the local SDK; put global flags (`--project`, `--place`, `--output-mode`) before the plugin name. Plugins run as native executables with your account's filesystem and network access, so install only ones you trust. See [plugins.md](renium-guides/plugins.md).

## Guides

Agents and humans share the same topic guides, starting from the [agent guide](renium-agents.md). Print any guide in the terminal with `rbx docs <name>` (for example, `rbx docs sync`).

| Topic | Guide |
|---|---|
| Best practices for performance, UI, worlds, gameplay, saves, security, debugging, refactoring and effects | [best-practices](renium-guides/best-practices) |
| Pull, push, Live Sync, Team Create, conflicts, undo | [sync.md](renium-guides/sync.md) |
| Saved instances, scripts (`sg`, `ss`, `sr`, `se`, `ck`), store edits | [data.md](renium-guides/data.md) |
| Bulk store queries (`bb`), protected properties and functions (`access`) | [data-properties.md](renium-guides/data-properties.md) |
| Inspecting, searching, and comparing `.rbxl`/`.rbxm`/`.renium` files | [data-inspect.md](renium-guides/data-inspect.md) |
| Layout, settings, mappings, mounts, adapters, filters, Rojo import | [configuration.md](renium-guides/configuration.md) |
| Rojo's commands in Renium, Rokit, Wally, GitHub Actions, Luau LSP | [rojo.md](renium-guides/rojo.md) |
| Models, place builds/imports, Roblox packages, Wally, roblox-ts | [projects.md](renium-guides/projects.md) |
| Local/Git/shared links, Git merges, multiple agents, live collaboration | [links.md](renium-guides/links.md) |
| Play sessions, `rbx test`, multiplayer, fixtures | [playtest.md](renium-guides/playtest.md) |
| Live Luau (`l`, `lc`), several servers in Edit, detached runners, consoles (`co`), `wait` | [runtime.md](renium-guides/runtime.md) |
| Per-client network latency, jitter, and packet loss (`net`) | [network.md](renium-guides/network.md) |
| Visible UI inspection (`ui`), background keyboard/mouse/gamepad input (`inp`) | [input.md](renium-guides/input.md) |
| Screenshots, 60 FPS video/audio recordings, render quality, device simulator | [capture-device.md](renium-guides/capture-device.md) |
| What limits the frame, comparing variants, cost of drawing, assets and traffic, Luau heap snapshots, unfocused Studio FPS (`fps`) | [performance.md](renium-guides/performance.md) |
| Reading saved MicroProfiler recordings (`perf analyze`), resource limits (`pf`) | [performance-profiler.md](renium-guides/performance-profiler.md) |
| Open Cloud keys, finding and fetching experiences, bulk DataStore reads | [opencloud.md](renium-guides/opencloud.md) |
| Open Cloud resources, live server logs, migrations, Team Create publishing | [opencloud-resources.md](renium-guides/opencloud-resources.md) |
| Open Cloud analytics, products, passes, assets, image uploads (`iu`), Creator Store | [opencloud-assets.md](renium-guides/opencloud-assets.md) |
| Studio lifecycle (`so`, `ro`, `sx`), place management, Studio audio (`audio`) | [advanced.md](renium-guides/advanced.md) |
| Save/persistence state and publishing (`publish`, `--as`, `--open-cloud`) | [publishing.md](renium-guides/publishing.md) |
| Place-file validation, Open Cloud API limits, server-side Luau checks | [publishing-validation.md](renium-guides/publishing-validation.md) |
| Using Studio's plugins (`sp`), using and authoring native CLI plugins | [plugins.md](renium-guides/plugins.md) |
| Native helper probes (`native-probe`), fallbacks, Studio update compatibility | [native-compatibility.md](renium-guides/native-compatibility.md) |
| Writing, reviewing, and uploading Renium bug reports | [bug-reports.md](renium-guides/bug-reports.md) |

## Troubleshooting

- **`rbx status`**: reports why Studio is not connected (Studio closed, open failure, signed out, startup hang, plugin missing or waiting for a Studio restart, panel disconnected or port mismatch, only Play clients connected, or another place open).
- **`rbx cs`**: lists all connected Studio runtimes and orphan test windows; pass `--place` to select one.
- **`rbx dr [--json] [--bundle PATH]`**: checks the installation, Studio plugin, and project configuration.
- **`rbx dm list|status|stop|clean`**: inspects active/queued daemon work or stops background daemons (`rbx dm stop --all`).
- **`rbx native-probe --pid PID`**: checks per-operation native helper compatibility after a Studio update.

When something in Renium itself breaks, run `rbx report -m "what went wrong"`. It writes `.renium/reports/<ID>/` and `<ID>.zip` with diagnostics, the daemon log, crash reports, and recent `rbx` commands from Codex or Claude Code transcripts (pattern-masking secrets and home paths). Review the folder to remove any remaining private data, then upload with `rbx report --upload <ID>` or attach the zip to a [GitHub issue](https://github.com/Superwheat/renium/issues). Questions go to the [Discord server](https://discord.gg/wwTFHSSNn3).

## Build from source

Run Cargo from `tools/renium` so it picks up the pinned Rust toolchain (`1.95.0` in [rust-toolchain.toml](rust-toolchain.toml)):

```powershell
cd tools/renium
cargo build --locked --release
cargo test --locked
cd ../..
./tools/build-release.ps1 -LocalBuild
```

The release script bundles the CLI, VS Code extension, and Studio plugin under `dist/`. To replace an installed executable that is in use, stop Renium with `rbx dm stop --all` rather than closing Studio.

[License](../../LICENSE)
