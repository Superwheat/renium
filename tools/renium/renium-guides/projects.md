# Models, places and packages

Search or compare place and model files with `rbx q` and `rbx cmp` ([data-inspect](data-inspect.md)). An instance that is already in the project goes elsewhere with `rbx mv` or `rbx cp`, not through a model file.

## Import a place file

```powershell
rbx init MyGame
rbx -r MyGame pi Place.rbxl
```

- `pi` reads a `.rbxl` or `.rbxlx` into the files without Studio, `-s Workspace,Lighting` only some services. When Studio has opened the place, run `rbx pl` once before Live Sync or a push.
- Over an existing project it stops and lists the files changed since the last import or sync. `--replace-local` overwrites them and `rbx rev` brings them back.
- `leftOut` counts what stands in services Renium does not sync, such as the scripts of an old Chat. `instances/other-services.rbxl` keeps it for builds, also in a clone of the project, so leave that file in Git. `rbx v instances/other-services.rbxl Chat` shows it.
- `-r DIR` names the project folder. Files you name are read from the folder you run in. Create a project with `rbx init DIR`, never by writing `renium.project.jsonc`.
- A game made from nothing starts with `rbx init --with baseplate`. Without it a built place has no floor, no spawn, the old chat and darker light.

## Build a place file

```powershell
rbx bep -o place.rbxl
rbx bep --base Original.rbxl -o place.rbxl
rbx build -o game.rbxl
```

- Neither needs Studio. What the project does not hold (HttpService, PhysicsService, hulls of meshes, unions, terrain materials) comes from the place `pi` imported or from `--base`. `warning` names what the place lacks, so read it.
- `bep -s Workspace` builds that service from the files and takes the others from the base.
- `build` first installs the packages of `wally.toml` and compiles roblox-ts (`--wally never`, `--ts never` skip that), but not in a [Rojo project](rojo.md), whose team does it itself. An `-o` file ending in `.rbxm` holds one instance, `--target SERVICE.NAME`; `--plugin` builds a Studio plugin.
- `rbx sm` writes `sourcemap.json` for a language server. From then on it follows every change of the files by itself, as long as VS Code or a Studio is connected to the project; without them `rbx sm --watch` does that.

## Model files

```powershell
rbx mep Workspace Lobby.Car -o car.rbxm
rbx mip Workspace Lobby.Props --model car.rbxm --push
```

- `imported` names what `mip` made; it is `NAME Copy` where the parent already had that name. `bem` and `bim` do the same.
- A model leaves references to things outside it empty and lists them in `warning`.
- What a model holds of a linked Roblox package comes in without the link, and `warning` says so.
- An import does not overwrite another script file of the same name.
- For many imports while Live Sync runs: `rbx lof`, the imports, `rbx ps -s SERVICE`, `rbx lon`.

## Roblox packages

An edit inside a linked package marks it Changed and keeps the link. Tell the user which: they are in `autoDesyncedPackages`.

- `rbx pp ReplicatedStorage.SharedPackage` publishes the changes, only with the user's authorization.
- `rbx pu PATH` throws the changes away and gets the published version, also of a package somebody else owns.
- `rbx pd PATH` marks it Changed without an edit.
- `rbx upl PATH` removes the link and keeps the contents. Open the place first, because a push of an unlink made in the files alone is refused.

`pp`, `pu` and `pd` need the open place and wait up to two minutes (`--timeout 600`). A finished wait does not prove that publishing worked. A name with dots needs a JSON array, `Name[2]` picks a duplicate and `--pid PID` one of several Studios.

## Wally and roblox-ts

`rbx wally` installs the packages of `wally.toml` into `ReplicatedStorage.Packages`, `ServerStorage.ServerPackages` and `ReplicatedStorage.DevPackages`. `--realms shared` takes one realm, `--skip-install` imports a `Packages` folder that is filled already, `--force` installs again. Wally is downloaded when it is missing. Everything Rojo would read of a package arrives: scripts, JSON and text modules, models and the properties beside them. The answer names the packages that came, changed their version or went.

`rbx wally --update` takes the newest versions that `wally.toml` allows, `--update sleitnick/signal` those of one package. For a version beyond that, change `wally.toml` and run `rbx wally`.

If such a folder holds instances Wally did not put there, `wally` refuses: name another with `--target-name WallyPackages` (`--server-target-name`, `--dev-target-name`, `--target-service`), which later runs keep. The packages leave the place they had before. Packages of one realm find those of another by the paths under `[place]` in `wally.toml`, so a renamed folder is named there too, and `wally` says so where it matters. Where the project maps `Packages` itself, nothing is imported.

`rbx init --with roblox-ts` sets up a roblox-ts project that compiles. An existing one needs its `npm install`, `pnpm install` or `yarn` first, because `build` runs the project's own `rbxtsc`.
