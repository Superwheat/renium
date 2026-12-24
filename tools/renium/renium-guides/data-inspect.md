# Inspect saved files

See [data](data.md) for the main workflow.

## Inspect files without importing

```powershell
rbx v Place.rbxl
rbx v Place.rbxl Workspace.Map
rbx v model.rbxm --json
rbx v Place.rbxl Workspace.Map --json
rbx q Place.rbxl -n Door -n Gate -c Model
rbx q Place.rbxl --source "reward granted"
rbx q Place.rbxl -c Workspace --props StreamingEnabled
rbx q Model.rbxm 'Car.Body or is:Light Brightness>2'
rbx cmp Live.rbxl
rbx cmp studio
rbx cmp Before.rbxl After.rbxlx
rbx cmp HEAD
rbx cmp Car.rbxm --path Workspace.Cars.Car
rbx cmp live.rbxl build.rbxl --class MeshPart --props PhysicalConfigData,CollisionFidelity
```

`v` accepts `.rbxl`/`.rbxlx` places, `.rbxm`/`.rbxmx` models and `.renium` stores. A file or path of more than 200 instances gives an outline with counts; add a path to see one part, or `--all`. `--json` prints everything asked for, source, properties, attributes and references included. It inspects one file; it does not compare two states. For a few saved values, use `q ... --props NAME,NAME` instead of a whole `v --json` dump.
Repeated `-n`, `-c` or `-s` match any of their values in one decode of the file (the file is read on every call). `q` takes the conditions and options of `rbx f`, with `-s TEXT` for script source, and prints its lines: `Workspace.Map.Pad[3] Part`, then the values of `--props`. The path works as it is in every other command.
Use `v STORE.renium --json` to distinguish stored overrides from materialized defaults.
`cmp A` compares A with the project files, `cmp A B` two sides. A side is a place or model file (`rbxl`, `rbxlx`, `rbxm`, `rbxmx`), a project folder, the alias of a place of the project (`rbx cmp lobby arena`), a Git revision of this project (`HEAD`, `main~2`) or `studio`, the open place as it is now; `main..feature` and `main...feature` name two revisions as in Git. `cmp HEAD src/ServerScriptService/Main.server.luau` or `cmp HEAD Workspace.Map` compares that script or subtree alone, several in one call too; with `--log` it lists the commits that changed them, with author, date and change. Nothing changes on either side. One call says everything that differs: the changed lines of each script (`-` is A, `+` is B or the project), a script only one side has as one line (`--all` prints its text), `Lighting: TimeOfDay 03:00:00 -> 14:00:00`, what moved together and by how much, a renamed or moved instance as `was OLD.PATH`, a script of another class as `was a ModuleScript`, and a model only one side has with what is inside. Three or more instances with the same change share a line, and same-named siblings carry the number `--path` takes: `Part[3]`. Nothing has to be read again to answer "what changed".

A model says nothing of where its instance stands: against a project or place, `--path` names the instance it is compared with. `--path Workspace.Map` looks at one subtree and also takes a script's file or a name only one instance has, `--class BasePart` at a class and those derived from it and `--props Position,ClockTime` at those properties, engine-managed ones included. 50 changed scripts share 500 lines and instances get 50 (`--limit`), what is gone or renamed first; the last line counts what is left out and `--all` prints it. `--output-mode json` keeps the records: scripts only unless `--full` or one of these options is given, with values under `--values`. Values and source may hold credentials.
Float noise in CFrames, empty values against none and same-named siblings that swapped places are not differences; a member without a known default that every instance of a class carries on one side and none on the other is only named at the end.

Comparison ignores file-local IDs/history, sibling and tag order, line endings, explicitly stored class defaults, engine-managed values (cached physics and mesh data, weld state, `RBX_` migration markers, and `Lighting.Technology` once a place is on Unified lighting) and, against a project, saved fields the project never captures and instances with `Archivable` off; `engineManagedProperties`, `notCapturedProjectProperties` and `unsavedProjectInstances` count what was skipped.
References compare by matched targets; duplicate subtrees use Renium's identity matcher. Without persistent identity, a rename, move or class replacement can appear as removal/addition; a script file renamed, moved or given another class is recognized by its text. Only project services are compared against a project; two files compare their union of services.
`notSerializedProjectProperties` counts project properties Roblox does not save as standalone fields (such as CollisionFidelity); these cannot be checked directly, but their saved data is still compared. This compares decoded saved content, not published assets, DataStores or runtime state.

For the open place against an old file, `rbx cmp Old.rbxl studio`; don't open the old file, import it or dump both trees.

`rbx cmp Testing Live --scripts src/ServerScriptService/Round.server.luau src/ReplicatedStorage/Shared.luau` reports each of these scripts as `same`, `changed` or `only in` one of two project folders, with its hashes; `--copy` copies and verifies exactly those from the first to the second. `rbx cmp HEAD --scripts FILE` compares with the last commit. Publication is separate.
`--path` includes moves into and out of the subtree, fails if neither side has it, and takes a JSON array for a name with a dot (`--path '["Workspace","Map.v1","Pad[2]"]'`). `--bounds` adds how many parts each side has there and the box around them and `--rows` every added or removed descendant. `--source-version PLACE_ID:VERSION` and `--target-version PLACE_ID:VERSION` label snapshots that do not say which version they are.

## Search by saved value

`rbx f --contains text=buy` searches across services ignoring case in field names and text. `--count-by className` groups by class. Property counts include defaults, as in `rbx f Workspace -c Part --count-by Anchored`. Use `rbx sg -i buy` for script source. `rbx f StarterGui --contains Text=buy --count-by Text` groups matching labels. Prefix an attribute with `@`.
`rbx bg ReplicatedStorage "Assets.Cars.My Car" Price Tier -S attribute --partial` returns values and missing names. `rbx sr Handler --fn Save` can disambiguate a single matching definition. For duplicate names, use the full file paths suggested by `rbx ck NAME` and `rbx ps NAME`.
