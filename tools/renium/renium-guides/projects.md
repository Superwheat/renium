# Models, places, packages, and Git

## Files

```powershell
rbx bem Workspace Lobby.Car -o model.rbxm
rbx bim Workspace Lobby.Props --model model.rbxm
rbx bep -o place.rbxl
rbx pi Place.rbxl
rbx q Place.rbxl -n RewardHandler
rbx q Place.rbxl -c Workspace --props PlayerCharacterDestroyBehavior,Gravity
rbx cmp Before.rbxl After.rbxlx
```

`bem`/`bim` copy model trees; use `mv` or `cp` with `-I OTHERSERVICE.PATH` for an existing subtree. `bim` names what it made in `imported`, `NAME Copy` where the parent already had a `NAME`. `bim` and script cloning refuse to overwrite a different source file already at the destination; identical source is reused. A model leaves references to what it does not hold empty and names them in `warning`. One import while Live Sync runs is pushed as a native replacement when it is heavy; for a batch of imports run `rbx lof`, the imports, `rbx ps SERVICE`, then `rbx lon`.
`bep` builds a place without Studio; `--base ORIGINAL.rbxl` keeps its unsynced services and root fields (HttpService, AvatarSettings, PhysicsService, ...). `pi` records the imported place, and `bep`/`build` take what the project does not hold from it (`baseSource: import`), also after they wrote over it. That goes for a project of some services (`pi FILE -s SERVICE`) too. `bep -s SERVICE` builds those services alone from the files and leaves every other one as that place has it. `warning` names what the place lacks or still holds: a base that changed or is gone, empty references, Folders whose script files are gone, files no sync rule covers.
Model exports and native insertions also avoid mixed collision-hull columns. The base supplies engine geometry the files lack: MeshPart collision hulls, union meshes, Terrain.Materials. A class with any part whose hull is unknown (new or imported parts) is written without hulls so Studio rebuilds them on load; the build logs it, and `rbx q` marks such values `(class default)`.
Stores imported before 2026-10-11 lack this data; re-import their places with `pi` before `bem` moves parts elsewhere. `pi` imports a saved `.rbxl`/`.rbxlx` into the files, saved service fields the plugin cannot read included. Over a project it stops and lists the files that changed since the last import or sync; `--replace-local` goes on, and `rbx rev` brings the files back. Once Studio opens that place, run `pl` once before Live Sync or pushes so files adopt Studio's ids.
`q` searches a place or model file without Studio, by the query language of `rbx f` (RENIUM/data.md), name, class or source. `--props A,B` (or `all`) adds saved values, NotScriptable ones included; values print as `rbx f` prints them, binary ones as their size. One that is not in the file is marked `(class default)`; a last line names those a file never holds (BrickColor; Position and Orientation are read from the CFrame) and those that are no properties.
`-r DIR` names the project folder and never a project above it; `rbx -r DIR pi FILE` gives an empty folder a project file. `pi` without it in a folder below a project stops and names that project. Files you name (`-o`, `--model`, place and model files) are read from the folder you run in, whatever `-r` says. Create projects with `rbx init DIR`, never by writing `renium.project.jsonc` by hand.
`cmp` says what two places differ in: changed lines of scripts, instances and values. The first side is before, the project files (or the second side) after; a side is a place file, a project folder, the alias of a place of the project (`rbx cmp lobby arena`), a Git revision such as `HEAD`, or `studio`, the open place. See [comparison scope and output](data-inspect.md#inspect-files-without-importing).
`sm` writes the sourcemap and `sm --cached --stdout --filter GLOB` queries it; `bpack` upgrades old stores.

## Roblox packages

```powershell
rbx pd ReplicatedStorage.SharedPackage
rbx pp ReplicatedStorage.SharedPackage
rbx pu ReplicatedStorage.SharedPackage
rbx upl ReplicatedStorage.SharedPackage
```

Files → Studio edits mark affected linked packages **Changed** before editing descendants and list them in `autoDesyncedPackages`; report those paths. Failed edits also report packages already marked Changed. PackageLinks stay intact.

- `pd`: mark Changed without editing contents.
- `pp`: publish changes; requires user authorization.
- `pu`: discard changes and fetch the latest published version.
- `upl`: remove the PackageLink while keeping contents (unlinking, not desync). With the place open in Studio it unlinks there and Live Sync pulls the files; with Studio closed it edits the files only, and a later push of that edit is refused, so open the place first.

On Windows/macOS, `pd`/`pp`/`pu` target the package root without selection, dialogs, or focus and wait up to two minutes (`--timeout` up to 600 s); a finished wait does not prove publishing succeeded.
Use a JSON string array for names containing dots, `Name[2]` or `--ords` for duplicates, and `--pid PID` only when several processes match.

## Wally

```powershell
rbx wally --realms shared
```

The project must provide `wally`; Aftman projects must declare it. Where it is not installed, `rbx build` goes on with the packages that are there; `rbx wally --skip-install` imports a filled `Packages` folder, and `rbx build --wally never` leaves Wally alone. `--force` reinstalls current packages; `--details` adds full paths/IDs.
Packages go into `ReplicatedStorage.Packages`, `ServerStorage.ServerPackages` and `ReplicatedStorage.DevPackages`. `wally` refuses such a folder while it holds instances Wally did not put there: pick another with `--target-name WallyPackages` (`--server-target-name`, `--dev-target-name`, `--target-service`, ...), which later syncs and `rbx build` keep. Where the project maps `Packages` itself, as a converted Rojo project does, it installs and imports nothing.

## Links, version control, and collaboration

See [Links, version control, and collaboration](links.md).

## Compare two projects

`rbx cmp Testing Live --scripts src/ServerScriptService/Round.server.luau src/ReplicatedStorage/Shared.luau` reports each script as `same`, `changed` or `only in` one of the folders, with its hashes. A side can also be a revision: `rbx cmp HEAD --scripts FILE` compares with the project's files. Add `--copy` to copy and verify exactly those relative scripts from Testing to Live. Publication is separate.
`rbx cmp A B --path Workspace.Map --bounds` accepts project directories, revisions or saved places and adds how many parts each side has there and the box around them; `--json` also gives class counts and available identity data. For snapshots without version metadata, label them with `--source-version PLACE_ID:VERSION --target-version PLACE_ID:VERSION`. A target folder uses the same comparison as the bound project.
`--path` includes moves into and out of the selected subtree and fails if a requested path is missing on both sides. Use `Workspace.Map.Pad[2]` for a duplicate or `--path '["Workspace","Map.v1","Pad[2]"]'` for a literal dot. `--all` retains one row per added or removed subtree with a descendant count. `--values` keeps child properties and attributes in `descendantValues`.
Add `--rows` for individual descendants.
