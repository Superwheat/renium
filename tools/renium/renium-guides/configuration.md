# Configuration

`renium.project.jsonc` says which files become which instances. After a change run `rbx pv`: it checks the file and names what is not built, with the text to add. `rbx xp PATH` explains one path: `owned` means mapped, `ignored` blocked, and `selectedSyncRule` is the rule that won. `rbx fmt` formats the file.

## Convert a Rojo project

`rbx init` in the folder converts `default.project.json` and adds the agent guides. `rbx ir --preview` only prints the result. With several project files name one: `rbx ir game.project.json --apply` (`--force` replaces a file that differs). Both name the fields Renium has no setting for, such as `servePort`. A library project becomes `ReplicatedStorage.NAME`, and `rbx build -o lib.rbxm` builds it alone.

- A Renium project is one place. Give each place of a repository its own folder with its own project file. Code they share stays outside: a path such as `../../shared` cannot be mapped, so link it with `rbx lka --source ../../shared --path ReplicatedStorage.Shared` and `rbx lk` ([links](links.md)).
- A symlink in a mapped folder is not followed: replace it with such a link, or list it in `globIgnorePaths`. pnpm writes real folders with `node-linker=hoisted` in `.npmrc`.
- `emitLegacyScripts: false` becomes `"exportNaming": { "serverRunContext": "Server" }`: `.server` and `.client` files are then `Script`s with that RunContext.
- Where the tree maps `src` itself to an instance, scripts of the other services go into `services/SERVICE` (`sourceRoot`).

## Map folders to instances

Without a mapping, folders in `src/` are named like services (`sourceRoot` names another folder than `src`). `client`, `server` and `shared` folders need a `tree`; `rbx init` writes it when the folders exist before.

```jsonc
{
  "schemaVersion": 1,
  "tree": {
    "ServerScriptService": { "$path": "src/server" },
    "StarterPlayer": { "StarterPlayerScripts": { "$className": "StarterPlayerScripts", "$path": "src/client" } },
    "ReplicatedStorage": { "Shared": { "$path": "src/shared" } }
  },
  "mounts": [{ "source": "vendor/common", "target": "ReplicatedStorage.Common", "ownership": "read-only", "optional": true }],
  "syncRules": [
    { "pattern": "**/*.model.json", "use": "model-json", "suffix": ".model.json" },
    { "pattern": "**/*.csv", "use": "csv", "suffix": ".csv" },
    { "pattern": "**/draft/**", "use": "ignore" }
  ]
}
```

- `.server.luau`, `.client.luau` and `.luau` choose the script class. All other instances stay in `instances/<Service>.renium`.
- Scripts and folders of one name are numbered: `Main.luau`, `Main_2.luau`, `Main_3.luau`. When one goes, the next sync gives those after it new numbers, so list the folder again before you edit them. A name that would be another script's file gets a number too, so a ModuleScript named `Shop.server` is `Shop.server_2.luau`.
- Commands name a mapped instance by its path in the place (`ReplicatedStorage.Shared`), not by its folder.
- Map a folder to another place, or no longer, while Live Sync is on, and Studio follows. With Live Sync off, rename or delete the instance in Studio too: `lon`, `ps` and `pl` stop while Studio has it where nothing maps it any more.
- Renamed or deleted in Studio alone, a mapped folder stays as the files have it, and what you change in it waits: rename it in the project file too, or put it back with `rbx ps FOLDER --replace-studio`.
- `mounts` add another folder of the project, such as a Git submodule. `ownership` is `exclusive` unless it says `overlay` or `read-only`; an `optional` source may be missing.
- `syncRules` say what other files become; the last match wins and `exclude` takes files out of a rule. `use` is `serverScript`, `clientScript`, `moduleScript`, `json`, `toml`, `yaml`, `csv` (a LocalizationTable), `txt`, `markdown`, `model-json`, `rbxm`, `rbxmx`, `nested-project` or `ignore`.

## Leave something out of the sync

```jsonc
"globIgnorePaths": ["src/generated/**"],
"filters": [
  { "action": "ignore", "direction": "files-to-studio", "class": "ModuleScript" },
  { "action": "include", "direction": "files-to-studio", "name": "Shared" },
  { "action": "ignore", "glob": "Workspace/Generated/**", "property": "Source" }
]
```

`globIgnorePaths` blocks files. `filters` select instances by `glob`, `name`, `class`, `tag`, `attribute`, `property` or `id`; the last match wins. One with `property` or `attribute` concerns that field only. `direction` is `files-to-studio`, `studio-to-files` or `both` (the default).

## Properties and models as JSON files

```jsonc
// src/Lighting/init.meta.json: the service itself. Main.meta.json is for Main.server.luau
{ "properties": { "ClockTime": 18, "Brightness": 3 } }
// src/StarterGui/Menu/init.meta.json: the folder becomes this instance
{ "className": "ScreenGui", "properties": { "ResetOnSpawn": false }, "attributes": { "Page": 1 }, "tags": ["Menu"] }
// src/Workspace/Gate.model.json, with the sync rule above
{ "className": "Model", "properties": { "PrimaryPart": "Door" }, "children": [
  { "name": "Door", "className": "Part", "properties": { "Size": [1, 10, 10], "Position": [0, 5, 0], "Color": "#ffaa00" } } ] }
```

Values take the forms of `rbx bs -p` ([data](data.md)). These files and the `tree` win over the stores: `bs` and `ba` refuse to change what they define and name the file to edit. A pull writes Studio's changes into them. A value or file you delete leaves Studio with the next push.

A `.meta.json` goes by the name of its instance, and by the first where several have it. `rbx rn`, `mv`, `cp` and `rm` take it along; when you rename a script by hand, rename its `.meta.json` too.

## Settings

```powershell
rbx cfg list                                   # every setting, its value and what it allows
rbx cfg set liveSync.changesThreshold 10
rbx cfg unset liveSync.changesThreshold
```

A setting goes to the place you stand in or name with `--place`; `--scope user`, `workspace` or `experience` reaches further. A list is written `services Workspace,Lighting`. `studioAudioMode`, `studioFpsMode`, `studioProgram` and `studioHeadlessProgram` hold for every place without `--scope` ([advanced](advanced.md), [performance](performance.md)).

## Import files, build adapters

- `rbx ip ./Shared.server.luau --path-json ServerScriptService.Shared` brings a script from elsewhere into the project, `rbx ip ./Folder --destination src/ReplicatedStorage/Folder` a folder. `--dry-run` shows it first. Place and model files go through `pi` and `mip` ([projects](projects.md)).
- `rbx ad build` generates the output of `adapters` in the project file and `--check` tells whether it is stale. `rbx ad syncback` writes instance edits back into their sources; look at `--preview` first.
