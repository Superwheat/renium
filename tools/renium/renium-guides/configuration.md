# Configuration and adapters

## Project layout

Scripts live in `src/` by default. Instance data lives in project-level
`instances/<Service>.renium`; commit both. Renium automatically migrates old
stores from source folders, preserving their bytes and refusing conflicting
copies. Each place owns its stores independently of its configured `sourceRoot`.

Optional client/server mappings in `renium.project.jsonc`:

```jsonc
{
  "schemaVersion": 1,
  "tree": {
    "ServerScriptService": { "$path": "src/server" },
    "StarterPlayer": {
      "StarterPlayerScripts": {
        "$className": "StarterPlayerScripts",
        "$path": "src/client"
      }
    },
    "ReplicatedStorage": { "$path": "src/shared" }
  }
}
```

Mappings choose parents; `.server.luau`, `.client.luau` and `.luau` choose script
types. Mapped stores remain under `instances/` at their Roblox target path, and
commands name what they hold by its path in the place
(`rbx ba ServerScriptService.Server -n Kit -c Folder`).
These folders are opt-in; the default service-based script layout still works.
A folder directly in `src/` must be named as a service or be mapped. `rbx init` in a folder that holds scripts already maps them itself and prints where each goes: `client`, `server` and `shared` folders, service folders beside `src/`, loose `*.server.luau` files, with `syncRules` for the data and model files among them. What you add later and nothing covers is named by builds and `pv`, with the `tree` or `syncRules` text to put into the project file.

## Metadata and model files

```jsonc
// src/Lighting/init.meta.json: the service itself; Main.meta.json is for Main.server.luau
{ "properties": { "ClockTime": 18, "Brightness": 3 } }
// src/StarterGui/Menu/init.meta.json: the folder becomes this instance
{ "className": "ScreenGui", "properties": { "ResetOnSpawn": false }, "attributes": { "Page": 1 }, "tags": ["Menu"] }
// src/Workspace/Gate.model.json, once a sync rule covers **/*.model.json
{ "className": "Model", "properties": { "PrimaryPart": "Door" }, "children": [
  { "name": "Door", "className": "Part", "properties": { "Size": [1, 10, 10], "Position": [0, 5, 0], "Anchored": true, "Color": "#ffaa00" } }
] }
```

Values take the forms `rbx bs -p` takes (RENIUM/data.md), a reference the path of its instance, below a service or from the instance itself outward. These files and the `tree` win over the stores: `bs` and `ba` on what they define are refused and name the file to change.
They sync like every other file. A pull writes what Studio changed of such an instance into the file that gives it, its comments and layout kept, and `changedPaths` names it. A value taken out of one, or the whole file deleted, leaves Studio with the next push. What a file cannot say (an edit of the script a `.json` file makes, a mapped folder renamed in Studio) stays in Studio, and `note` names the file and the command that settles it; everything else goes through.

## Settings and validation

```powershell
rbx cfg list
rbx cfg get liveSync.initialSyncPriority
rbx cfg set liveSync.initialSyncPriority reconcile
rbx fmt --check
rbx fmt
rbx pv
rbx xp data/config.json
```

`cfg list` includes current and allowed values. `cfg set` takes `KEY VALUE` or a `KEY=VALUE` from that list, a list as `services Workspace,Lighting`; `cfg unset KEY` removes one. Writes affect the place you stand in or name with `--place`; use `--scope user`, `workspace`, or `experience` only for wider changes.
`studioAudioMode` is user-only: `rbx cfg set studioAudioMode auto --scope user`
enables background muting for every Studio window; `off` restores prior audio.
`studioFpsMode` is user-only: `rbx cfg set studioFpsMode unlock --scope user`
removes the frame-rate hold on unfocused Studio windows; `default` restores it (performance guide).
`pv` validates project configuration, mappings and metadata files offline, not script syntax; use `ck` for Luau syntax. `xp` explains how a path maps to instances, including nested projects.

## Adapters and imports

```powershell
rbx ad build --check
rbx ad build
rbx ad syncback --preview
rbx ad syncback
rbx ir --preview
rbx ir default.project.json --apply
rbx ip ./Shared.server.luau --path-json ServerScriptService.Shared --dry-run
rbx ip ./Shared.server.luau --path-json ServerScriptService.Shared
rbx ip ./SharedFolder --destination src/ReplicatedStorage/Shared --dry-run
```

`ad build` maps source files to instances; `syncback` writes supported instance edits to adapter sources. Use checks/previews for validation, not a persistent watcher.
`ir` converts one Rojo project to `renium.project.jsonc`: give it the file or the folder, `--preview` prints the result, `--apply` writes it beside the Rojo file together with the agent guides, and `--force` replaces a differing file. `rbx init` in a folder that holds a Rojo project performs the same conversion. With several `*.project.json` files and no `default.project.json`, name one: `rbx ir game.project.json --apply`. Both name the fields Renium has no setting for, such as `gameId`, `servePlaceIds` and `servePort`, with their values.
A converted project builds the instances Rojo builds: a folder with its own `default.project.json` is the instance that project describes, and files Rojo does not map (Markdown) stay out. A library project (a `tree` that is no DataModel) becomes `ReplicatedStorage.<name>` with a `buildTarget`, so `rbx build -o lib.rbxm` gives the library alone.
`ip` imports a script file (`--path-json` Roblox path) or a directory (`--destination` project path) into the project. It does not take `.rbxl`/`.rbxm` files: `pi` imports a place into the project, `bim`/`mip` import a model into the project files, with `--push` into Studio as well, `so` opens a place in Studio. Preview with `--dry-run`; drop it to apply.

## Mounts and rules

Mount example: `{"source":"shared","target":"ReplicatedStorage.Shared","ownership":"read-only","optional":true}`.
Ownership defaults to `exclusive`; optional missing sources project nothing. Reads include mounts; `bss` supports writable mounted scripts.

```jsonc
{
  "syncRules": [
    { "pattern": "**/*.server.txt", "use": "serverScript", "suffix": ".server.txt" },
    { "pattern": "**/draft/**", "use": "ignore" }
  ],
  "globIgnorePaths": ["src/generated/**"],
  "filters": [
    { "action": "ignore", "direction": "files-to-studio", "class": "ModuleScript" },
    { "action": "include", "direction": "files-to-studio", "name": "Shared" },
    { "action": "ignore", "direction": "both", "glob": "Workspace/Generated/**", "property": "Source" }
  ]
}
```

`syncRules` map extra file types: last match wins, `suffix` strips a suffix, `exclude` rejects a rule, `use: "ignore"` suppresses a file. `globIgnorePaths` blocks paths before projection.

Filters apply `include`/`ignore` in `files-to-studio`, `studio-to-files`, or `both`.
Selectors: `glob`, `name`, `class`, `tag`, `attribute`, `property`, `id`.
Last match wins; field selectors affect only that field.
In `xp`, `owned` means mapped, `ignored` means blocked, and `selectedSyncRule` identifies the winning rule.
