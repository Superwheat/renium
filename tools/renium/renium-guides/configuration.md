# Configuration

`renium.project.jsonc` says which files become which instances. After a change run `rbx pv`: it checks the file and names what is not built, with the text to add. `rbx xp PATH` explains one path: `owned` means mapped, `ignored` blocked, and `selectedSyncRule` is the rule that won. `rbx fmt` formats the file.

## A Rojo project

`rbx init` in the folder writes a `renium.project.jsonc` that names the Rojo file:

```jsonc
{ "schemaVersion": 1, "rojoProject": "default.project.json" }
```

`default.project.json` stays the one place for the tree, sync rules, `globIgnorePaths`, `servePlaceIds` and `blockedPlaceIds`, and Rojo goes on reading it, so teammates can use either program. Change the tree there. What only Renium knows (`settings`, `filters`, more `mounts`) goes into `renium.project.jsonc`. With several project files name one: `rbx init --rojo game.project.json`. `rbx init` and `rbx ir` name the fields Renium has no setting for.

- Rojo's own command lines, tool managers, Wally, CI and the Luau language server: [rojo](rojo.md).
- What a pull changes in `default.project.json`, `.meta.json` and `.model.json` files is written in Rojo's forms. A reference that Rojo could not read is not written there: the pull names it.
- A `.model.json`, `.rbxm`, `.rbxmx`, `.txt` or `.csv` file that the tree names by its own `$path` takes changed values back too. When its instance is renamed or deleted in Studio, the file stays and the pull names it: change the tree then.
- All other instances stay in `instances/`, which Rojo does not read. A teammate who syncs with Rojo needs the place itself for them, and Rojo deletes what the files do not have inside a folder mapped with `$path`: put such instances elsewhere, into a `.model.json` or `.rbxm` file, or set `"$ignoreUnknownInstances": true` on the node.
- A folder may stand in two places of the tree, or inside another mapped folder: its files are in both. A pull writes the place that changed. When both changed one file differently, the pull stops and names it: make the two alike in Studio.
- Only one of the two programs syncs into a place at a time. In Team Create, `rbx lon` is refused while a teammate's Rojo syncs there (`liveSyncHolder` names them), and Rojo is refused while Live Sync runs.
- When nobody uses Rojo any more, `rbx ir --apply` writes its whole project into `renium.project.jsonc`; then delete the Rojo file. `rbx ir --preview` only prints it. `rbx pv` tells when both files are there and differ.
- A library project becomes `ReplicatedStorage.NAME`, and `rbx build -o lib.rbxm` builds it alone.
- References by `Rojo_Id` and `Rojo_Target_NAME` attributes work as in Rojo, and `syncbackRules` hold for a pull (`ignoreTrees`, `ignoreProperties`).

- A Renium project is one place. Give each place of a repository its own folder with its own project file. In a project that Rojo reads too, the tree can map code they share, as in `"$path": "../../shared"`: builds, pulls and Live Sync of each place read and write it there. A project of Renium's own links it with `rbx lka --source ../../shared --path ReplicatedStorage.Shared` and `rbx lk` ([links](links.md)).
- Symlinks and Windows junctions, as pnpm makes them in `node_modules`, are followed within the repository or workspace: an edit goes to the file behind the link, and `rbx rm` takes only the link away. One that leads out of it is left alone and named by the sync. Give it a `$path` of its own in the project file to sync what is there, or list it in `globIgnorePaths`.
- A project can be somebody else's. Where a new one maps, links or caches a hidden folder of the user, one of the system, or `Documents` and the like as a whole, Renium stops and names it. Folders beside the project and in `Documents` work, and a workflow (`CI`) is never stopped. When the user knows the project, `rbx cfg set trustedProjects PATH` allows it for good; do not do that for them unasked.
- `emitLegacyScripts: false` counts as `"exportNaming": { "serverRunContext": "Server" }`: `.server` and `.client` files are then `Script`s with that RunContext.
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
- Scripts and folders of one name are numbered: `Main.luau`, `Main_2.luau`, `Main_3.luau`. In a project with `default.project.json` only those that would have the same file are. When one goes, the next sync gives those after it new numbers, so list the folder again before you edit them. A name that would be another script's file gets a number too, so a ModuleScript named `Shop.server` is `Shop.server_2.luau`.
- Commands name a mapped instance by its path in the place (`ReplicatedStorage.Shared`), not by its folder.
- Map a folder to another place, or no longer, while Live Sync is on, and Studio follows. With Live Sync off, rename or delete the instance in Studio too: `lon`, `ps` and `pl` stop while Studio has it where nothing maps it any more.
- Renamed or deleted in Studio alone, a mapped folder stays as the files have it, and what you change in it waits: rename it in the project file too, or put it back with `rbx ps FOLDER --replace-studio`.
- `mounts` add another folder of the project, such as a Git submodule. `ownership` is `exclusive` unless it says `overlay` or `read-only`; an `optional` source may be missing.
- `syncRules` say what other files become; the last match wins and `exclude` takes files out of a rule. `use` is `serverScript`, `clientScript`, `moduleScript`, `json`, `toml`, `yaml`, `csv` (a LocalizationTable), `txt`, `markdown`, `model-json`, `rbxm`, `rbxmx`, `nested-project` or `ignore`.

## Leave something out of the sync, exclude a folder

```jsonc
"globIgnorePaths": ["src/generated/**"],
"filters": [
  { "action": "ignore", "direction": "files-to-studio", "class": "ModuleScript" },
  { "action": "include", "direction": "files-to-studio", "name": "Shared" },
  { "action": "ignore", "glob": "Workspace/Generated/**", "property": "Source" }
]
```

`globIgnorePaths` blocks files. `filters` select instances by `glob`, `name`, `class`, `isA` (a class with all that inherit from it), `tag`, `attribute`, `property` or `id`; the last match wins. One with `property` or `attribute` concerns that field only. `direction` is `files-to-studio`, `studio-to-files` or `both` (the default).

`"servePlaceIds": [123]` keeps a project out of every other published place, `"blockedPlaceIds": [456]` out of the places it names. Commands then refuse a Studio with such a place.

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

A `.meta.json` goes by the name of its instance, and by the first where several have it. In a project with `default.project.json` it goes by the files of its name, all of them, as in Rojo. `rbx rn`, `mv`, `cp` and `rm` take it along; when you rename a script by hand, rename its `.meta.json` too.

## Settings

```powershell
rbx cfg list                                   # every setting, its value and what it allows
rbx cfg set liveSync.changesThreshold 10
rbx cfg unset liveSync.changesThreshold
```

A setting goes to the place you stand in or name with `--place`; `--scope user`, `workspace` or `experience` reaches further. A list is written `services Workspace,Lighting`. `studioAudioMode`, `studioFpsMode`, `studioProgram`, `studioHeadlessProgram` and `trustedProjects` hold for every place without `--scope` ([advanced](advanced.md), [performance](performance.md)).

`agentGuides` says whether Renium keeps `AGENTS.md`, `CLAUDE.md`, `RENIUM.md` and `RENIUM/` in a project: `auto` (where a coding agent runs `rbx` or is installed), `always` or `never`.

## Import files, build adapters

- `rbx ip ./Shared.server.luau --path-json ServerScriptService.Shared` brings a script from elsewhere into the project, `rbx ip ./Folder --destination src/ReplicatedStorage/Folder` a folder. `--dry-run` shows it first. Place and model files go through `pi` and `mip` ([projects](projects.md)).
- `adapters` in `renium.project.jsonc` make instances of data files, so that prices or texts live in a file that a spreadsheet or another tool can write:

```jsonc
"adapters": [
  { "source": "data/prices.json", "target": "ReplicatedStorage.Prices", "generated": true },
  { "source": "data/texts.csv", "target": "LocalizationService.Texts", "direction": "two-way" }
]
```

- JSON, TOML, YAML and MessagePack become a ModuleScript that returns the table, Markdown one that returns RichText. They need `"generated": true`: edit the source, never the script. CSV becomes a LocalizationTable, `.txt` a StringValue, and `.model.json`, `.rbxm` and `.rbxmx` what they hold.
- A push, Live Sync and `rbx build` read the source itself, so an edit of it reaches Studio without another command. `rbx ad build` (or `rbx ad watch`, which stays running) also brings what lies under `src/` and in the stores up to date, for `sg`, `sr` and Git; `--check` fails when that is behind. With `"direction": "two-way"` (CSV, `.txt`, `.model.json`) a pull writes Studio's edits into the source, and so does `rbx ad syncback`; look at `--preview` first.
