# Inspect and compare saved files

Everything here works without Studio and changes nothing. Only the side `studio` needs the open place.

## Search a place or model file

```powershell
rbx q Place.rbxl 'is:Light Brightness>2' --props Brightness,Range
rbx q Place.rbxl --source "reward granted"
rbx q Place.rbxl -c Workspace --props StreamingEnabled,Gravity
```

- `q` takes the query language and options of `rbx f` ([data](data.md)) on `.rbxl`, `.rbxlx`, `.rbxm` and `.rbxmx`. `-s TEXT` (`--source`) searches script sources; repeated, it matches any of the texts. Ask for everything in one call, because each call reads the whole file.
- `--props all` prints every saved value, also those scripts cannot read. `(class default)` marks one the file does not hold.
- `rbx v FILE [PATH]` prints a file, also a `.renium` store: over 200 instances as an outline with counts, `--all` whole, `--json` with sources and references. In the JSON of a store you can tell stored values from defaults.

## Compare: what changed

```powershell
rbx cmp studio                                  # the open place against the project files
rbx cmp Old.rbxl                                # a file against the project files
rbx cmp Before.rbxl After.rbxl                  # two files
rbx cmp HEAD Workspace.Map src/ServerScriptService/Main.server.luau
rbx cmp main...feature
rbx cmp HEAD Workspace.Map.Door --log           # who changed it, when and how
rbx cmp Car.rbxm --path Workspace.Cars.Car
```

One call says everything that differs, so read nothing again. `-` is the first side and `+` the second, which is the project files when you name one side. A side is a place or model file, a project folder, the alias of a place (`rbx cmp lobby arena`), a Git revision or `studio`. Two stored files of a service go together: `rbx cmp Before.renium instances/Workspace.renium` tells what differs but for the text of scripts. To compare the open place with an old file, run `rbx cmp Old.rbxl studio` and do not open or import the old one.

- `--path` limits it to an instance, a script's file or a name only one instance has, and repeats. After a model file it names the instance the model is compared with. A name with a dot needs an array: `--path '["Workspace","Map.v1","Pad[2]"]'`.
- `--class BasePart` and `--props Position,ClockTime` limit it to a class or to properties, also those the engine manages (`PhysicalConfigData`).
- 50 instances and 500 changed script lines are shown; the last line counts the rest, `--limit N` or `--all` prints it.
- `--rows` lists every added and removed descendant. `--bounds` adds the number of parts of each side and the box around them.
- `--output-mode json` lists scripts only; add `--full` for instances and `--values` for the values. Values and sources may hold secrets.

What is not reported: float noise, order of siblings and tags, defaults written out, line endings, cached physics and mesh data, `Archivable = false` instances and fields the project never stores. The JSON counts what was skipped. Without an identity both sides share, a rename or move can show as one removed and one added. `cmp` says nothing about published assets, DataStores or a running game.

## Compare or copy chosen scripts between projects

`rbx cmp Testing Live --scripts src/ServerScriptService/Round.server.luau src/ReplicatedStorage/Shared.luau` calls each script `same`, `changed` or `only in` one of the two folders. `--copy` then copies exactly these from the first to the second. `--source-version PLACE_ID:VERSION` and `--target-version` label files that do not say their version.
