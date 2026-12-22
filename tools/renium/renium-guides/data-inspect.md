# Inspect saved files

See [data](data.md) for the main workflow.

## Inspect files without importing

```powershell
rbx v model.rbxm --json
rbx v model.rbxmx --json
rbx v Place.rbxl --json
rbx v Place.rbxlx --json
rbx q Place.rbxl -n Door -n Gate -c Model
rbx q Place.rbxl --source "reward granted"
rbx q Place.rbxl -c Workspace --props StreamingEnabled
rbx cmp Place.rbxl
rbx cmp Before.rbxl --full
rbx cmp Before.rbxl After.rbxlx --full
rbx cmp live.rbxl build.rbxl --full --class MeshPart --props PhysicalConfigData,CollisionFidelity
```

`v` accepts `.rbxl`/`.rbxlx` places, `.rbxm`/`.rbxmx` models and `.renium` stores; `--json` includes source, properties, attributes and references. It inspects one file; it does not compare two states. For a few saved values, use `q ... --props NAME,NAME` instead of a whole `v --json` dump.
Repeated `-n`, `-c` or `-s` match any of their values in one decode of the file (the file is read on every call). `q` prints `matches` as `{path, className, props}` with a dotted path (`Workspace.Map.Pad[3]`); read it, don't re-parse it.
Use `v STORE.renium --json` to distinguish stored overrides from materialized defaults.
For a full saved-place diff, use `cmp BEFORE --full` from the target project. A project folder as the second argument uses the same comparison as running from that project. Add a second place file as `AFTER` (or `--against AFTER`) for two files; no project is required, and Studio session services such as `ConfigureServerService` are skipped.
Both place formats work in either position. The direction is BEFORE → project/AFTER. Without `--full`, `cmp` is script-only. Counts cover the whole place; request `--all` or `--values` only when needed. `--class C` compares only that class and `--props A,B` only those properties, engine-managed ones included, so a post-build collision check is one command.
Float noise in CFrames, empty blobs against none and same-named siblings that swapped places are not differences; a member without a known default that every instance of a class carries on one side and none on the other is counted under `oneSidedProperties` instead.

The full report prints one line per difference (`changed Script ServerScriptService.Main: Source, @Tag`, `added Part Workspace.New`), including references, packages and serialized Terrain data; `--output-mode json` keeps the records. `--values` includes before/after values and source; these may contain credentials, so redact them before sharing. `--limit` caps entries, not counts; `--all` returns every difference.

Comparison ignores file-local IDs/history, sibling and tag order, line endings, explicitly stored class defaults, engine-managed values (cached physics and mesh data, weld state, `RBX_` migration markers, and `Lighting.Technology` once a place is on Unified lighting) and, against a project, saved fields the project never captures and instances with `Archivable` off; `engineManagedProperties`, `notCapturedProjectProperties` and `unsavedProjectInstances` count what was skipped.
References compare by matched targets; duplicate subtrees use Renium's identity matcher. Without persistent identity, a rename, move or class replacement can appear as removal/addition. Only project services are compared against a project; two files compare their union of services.
`notSerializedProjectProperties` counts project properties Roblox does not save as standalone fields (such as CollisionFidelity); these cannot be checked directly, but their saved data is still compared. This compares decoded saved content, not published assets, DataStores or runtime state.

For current Studio versus an old file, use the synchronized project. If a known sync failure/pending edit makes it stale, resolve that and use one `lst --wait`; don't open the old file, import it, start Play or dump both trees just to assemble a diff.

## Search by saved value

`rbx f --contains text=buy` searches across services ignoring case in field names and text. `--count-by className` groups by class. Property counts include defaults, as in `rbx f Workspace -c Part --count-by Anchored`. Use `rbx sg -i buy` for script source. `rbx f StarterGui --contains Text=buy --count-by Text` groups matching labels. Prefix an attribute with `@`.
`rbx bg ReplicatedStorage "Assets.Cars.My Car" Price Tier -S attribute --partial` returns values and missing names. `rbx sr Handler --fn Save` can disambiguate a single matching definition. For duplicate names, use the full file paths suggested by `rbx ck NAME` and `rbx ps NAME`.
