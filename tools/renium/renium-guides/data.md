# Saved data

These commands read project files, not Studio. Select the Roblox service that owns
the target. Scripts live under the configured source folders; instance stores live
in `instances/` beside `src`.

## Find and read

```powershell
rbx f Workspace -n Door --limit 5
rbx f ServerScriptService -c Script --limit 5
rbx f ReplicatedStorage --path Vehicles.Cars -c Model
rbx tr Workspace Door --depth 2 --limit 100
rbx in StarterGui.Main.HUD.Timer
rbx in ReplicatedStorage Cars.Deltor.Engine Cars.Deltor.Wheels
rbx bg Workspace Lobby.Door Anchored Transparency CanCollide
rbx bg Workspace Lobby.Door -S attribute
rbx bg Workspace Gravity
rbx ss DataStoreService UpdateAsync --limit 20
rbx sg RemoteEvent --limit 100
rbx sg -E 'Fire(Server|AllClients)' --in src/ServerScriptService --not Admin
rbx sg DataStoreService -c
rbx sg --requires DataHandler
rbx sg --unrequired --not Packages
rbx sr DataHandler:690-760 src/ReplicatedStorage/Config.luau
```

`f SERVICE QUERY` searches one service, `f A,B QUERY` two and `f QUERY` every saved one; `f PATH --where QUERY` (or `--path PATH`) searches one subtree, and so do a path beside any other condition (`f Lobby.Props -c Part`) and a name beside `-n` (`f Props -n Door`). Every command takes its target as `SERVICE PATH` or `SERVICE.PATH`, with dots or slashes, as a file or folder of the project (`src/ReplicatedStorage/Shared`, `Shop.server.luau`), or as a name or the end of a path (`rbx tr Shop`, `Ui.Shop`), in another letter case too where nothing has that one. Of instances that share a name a read takes the one nearest its service; an edit refuses and lists their paths. `tr` and `in` take several targets.
One query language serves `f`, `q`, `bb` and every `--where`. Conditions after one another must all hold; `or`, `not` and parentheses combine them.
- Names: a word is looked for in names (`Border`), a dotted path ends the instance's path (`Lobby.Door[2]`, `Map.**` for everything below), `*` stands for any text (`SM_*`), quotes hold spaces (`"Wood Crate"`).
- `is:Class` follows inheritance (`is:BasePart`, `is:GuiObject`), `tag:Name` is a whole tag.
- `Prop=value` compares the whole value and works for properties at their default: `Transparency=1`, `Material=Neon`, `Color=#ff0000`, `Color=255,0,0`, `BrickColor="Bright red"`, `Size=4,1,2`, `Text="Play now"`, `Text=*Buy*` for a part of a text. Also `!=`, `<`, `<=`, `>`, `>=`, parts of a value (`Size.Y>50`, `Position.Y<0`, `Size.X.Offset=20`) and attributes (`Owner=Ada`, `@Owner` for having one).
A class, enum item or value nothing could have is an error with the nearest one; `no matches` means there is none and names the nearest names. A last line `20 of 311 shown` says how many `f` and `q` left out, `20 shown, more match` that `f` stopped there (`--all`, `-l N`).
The options of `f` are the same conditions: `-c Part` is `is:Part`, `-p Anchored=true`, `-a Owner=Ada`, `-t Tag`, `-n Name` the exact name.
A `Property not found` error lists the nearest stored and class property names; `rbx in SERVICE TARGET -F props` lists the stored ones, as does `rbx bg SERVICE [TARGET]` without a property (`-S attribute` lists the attributes); what the engine computes (cached mesh and physics data, file-local ids) and binary payloads are left out unless named (`-F MeshSize`) or asked for whole (`-o full -F props`).
`tr` prints an indented tree of `Name Class` lines (` +N`: children not shown, `Crate[1-4]`: four alike siblings, `Wall1-8`: Wall1 to Wall8 alike) and `f` prints `path Class` lines, a shared parent once as `path:`.
Properties, attributes and tags asked for with `-F` follow on each line: `rbx tr StarterGui Main.Shop -F tree,Size,Visible` prints `Shop Frame Size={1,0},{1,0} Visible=false` (`f`: `-F Size`; `-F Position,Orientation` reads both from a part's CFrame, `-F Position.Y` one part of a value), and `in ... -F props` prints `path Class`, then a line per value and, where the instance has children, the command that shows them too.
`rbx ui StarterGui.Shop` prints a UI and everything below it in the form of `tr`, each line with the stored values for position, size, layout, text, font, images and color that are not the default (`Title TextLabel FontFace=GothamSSm,Bold Text="Buy pets" TextSize=20`); `Shop` alone is looked up in StarterGui, and `ReplicatedStorage.Card` or `Workspace.Board` work too.
It stops at 200 instances, the nearest levels first (`--limit N`, `--depth N`), and leaves the models of a ViewportFrame out. Values are short: three decimals, `x,y,z`, UDim2 `{xs,xo},{ys,yo}`, `#rrggbb`, CFrame `x,y,z;rx,ry,rz` (position, then Orientation), enum item names, fonts as `Family,Weight`, a gradient as `[#ff0000,#0000ff]` (with uneven times `[[0,#ff0000],[.3,#0000ff],[1,#00ff00]]`), a NumberSequence as `[0,1]`, a Rect as `[8,8,24,24]`, references as paths, `@Attribute=value`, `#tag`.
`--output-mode json` returns the records with their ids and exact values.
`ss` finds scripts containing every keyword, case-insensitively, and prints each as `path N lines`; where none holds them all, how many hold each.
`sg` finds lines by literal text, case-sensitive by default: `-E` reads a regular expression, `-i` ignores case, `-w` matches whole words, `-e TEXT` takes a text that reads like an option and repeats for any of several, `--in src/Folder` searches one folder or file, and several as `A,B` or repeated (a path after the text is the same; the name of a script or folder, an instance path such as `ReplicatedStorage.Shared`, a part of a script as `sr` takes it (`Shop:Buy`, `Shop:20-90`) or a file pattern such as `'*.server.luau'` names its scripts too),
`--not TEXT` leaves out matching lines that hold TEXT and scripts whose path holds it (repeatable), `-C N` adds N lines around each hit as `LINE- text`, `-o` prints only the matched parts, one `LINE: match` row each (`rbx sg -oE 'Remotes\.\w+'` lists the names used), `--offset N` skips the first N hits.
A query written as a pattern (`a|b`, `Data\.Set\(`, `^local`) that matches nothing as text runs again as a regular expression, and a text that stands nowhere in its letter case in any other; the first line says so. `sg` prints each script's path and then its `LINE: text` hits, 50 lines unless `--limit` says otherwise.
Over the limit every script gets its share of the lines: `path 5 of 98` shows 5 of its 98 matching lines, and `--offset 50` goes on where the first 50 ended. A word in more than 50 scripts prints only how many lines each has, by folder: `src/Server: Shop 12, Pets 3`.
The hits inside a function, or inside a callback given to a call outside every function (`58-104 Remotes.On("Shop:Buy")`), follow a `FIRST-LAST name` line, its lines and the name `--fn` takes (a hit on its own first line prints as `FIRST-LAST: text` instead), so the next read is `sr FILE --fn NAME` or `sr FILE:FIRST-LAST`; hits outside all of them print as they are, after a function under `top level`. `sg TEXT -c` prints `path COUNT/N lines` per script, `sg -c` alone every script with its length.
`sg --requires MODULE` prints the lines that require a module, given by its name, file or instance path, however they write the path (`script.Parent.Shop`, a local that holds a folder, `WaitForChild`, `"./Shop"`); an old name finds the scripts that still ask for it. `sg --unrequired` lists the modules no script requires, then the lines that require what a variable holds, which may load one of them.
Limits cap returned results, not totals.
A script file goes by its path or, where one script alone has it, by its name without folder, role suffix and extension (`DataHandler` for `src/ServerScriptService/DataHandler.server.luau`, an `init` file by its folder's name) in `sr`, `sg --in`, `sg --requires`, `se`, `ck` and `ps`, also with its last folders (`Ui.Shop`, `Ui/Shop`) and in any letter case; a name several scripts share is refused with their paths.
`sr` reads several targets in one call: each a file, a script's instance path (`ServerScriptService.Main`) or its name, with lines as `FILE:A-B`, `FILE:A-` (to the end), `FILE:A` or `FILE:A-B,C-D`; more than one read prints each under a `== path A-B` line. A folder prints the names and lengths of its scripts.
Without lines a script under 120 lines prints whole and a longer one as its outline, under a first line that says so; `--all` prints it whole, and each target of a call is decided on its own.
By name: `sr FILE --outline` prints `TOTAL lines`, then one `FIRST-LAST name(params)` line per function (nested ones indented; one in a table by its key path, `Items["Sword"].Use(player)`), per callback given to a call outside every function (`Remotes.On("Shop:Buy")`), and per big table, its keys and big types; rows that are alike share one line (`2-60 Config.Speed, Jump, … +40`). For `FILE:A-B` those lines follow the outline;
`sr FILE:NAME,NAME` or `sr FILE --fn NAME` (repeatable; any printed name or the end of it, a callback also by its text: `Shop:Buy`) prints those functions, callbacks and table keys under `FIRST-LAST/TOTAL name` lines, and `sr Data.Get` is `sr Data:Get`;
`sg TEXT --fn` prints each function or such callback that holds a hit once, as a `FIRST-LAST name` line and its source, up to 200 lines unless `--limit` says otherwise (a function longer than what is left prints its `LINE: text` hits instead, and one longer than 60 lines its hits with 3 lines around each, unless its own first line is a hit).
`--output-mode json` keeps the plain records: a script's whole source, hits without their functions, no line counts.

Several store edits are one `rbx ba [SERVICE] --batch -` run: pipe `{"ops":[{"op":"upsert","parent":"ServerScriptService.Battle","name":"Abilities","class":"Folder","ref":"abilities"},{"op":"upsert","parent":"#abilities","name":"CarMods","class":"ModuleScript","sourceFile":"src/ServerScriptService/Battle/Abilities/CarMods.luau"},{"op":"set","path":"ServerScriptService.Battle","props":{"@Version":2}}]}`.
Passing an optional `SERVICE` sets the default service for ops whose `parent`/`path` omits one.
An op is an `add` (default when `op` is omitted: `parent`, `name`, `class`, optional `ref`, `props`, `attrs`, `tags`, `source` or `sourceFile`), `upsert` (same fields as `add`, plus auto-creating missing intermediate `Folder`s along `parent` and updating an existing matching `(parent, name, class)` child in place), `set` (`path`, `props`, `attrs`, `tags`, `source` or `sourceFile`),
`clone` (`path`, `name`, optional `parent`, also in another service, `ref`, `props`, `attrs`, `tags`), `rename` (`path`, `name`), `move` (`path`, `parent` in the same service) or `remove` (`path`).
Ops apply in order, except that moves count by where an instance ends up: one moved away and back keeps its place, and instances moved under one parent follow its children in the order the store held them. `path` and `parent` take a dotted path from the service, the service name for its root, or `#ref` for an instance an earlier op created (`#ref.Child` for one below it).
A path means what it led to before the batch, so removing, renaming or moving `Part[1]` leaves `Part[2]` the same instance for the ops after it; where nothing was there, it means what the ops put there. The value of a reference property takes the same paths and the `#ref` of any op of the batch (`"props":{"Part0":"#wheel"}`), and a clone's references inside the copied instance point at the copies.
`props`, `attrs` and `tags` take every name and value that `bs -p` takes (`"Position.Y":9`, `"@Price":250`, `"Color":"#ff8800"`), and a `sourceFile` is syntax-checked as `ck` does. Every touched store and script file is written together; when an op is refused nothing is written, and the error names every refused op and value by op index.
A `parent` that only Studio has joins the project files whole first, with its class, properties, scripts and children, and nothing already in the files changes; the parent of `ba` and `bim` does the same. What Studio cannot give whole (a package, an instance that is not Archivable or that refers outside itself) is refused with the reason and the pull to run.
Missing-instance errors include `closest:` name suggestions. The result has a receipt per op in `ops`; ops that did the same to alike siblings share one, with their numbers in `path` and a `count` (`Map.Tree[1-40]`, `Map.Wall1-8`), and `applied` counts all ops. It lists 50 receipts at most and says `truncated` when there are more.
`bg` with several property names prints one object; `in` with several targets prints one array: one decode, one call. Several reads across instances are one `bb` batch, not a `bg` per value: `'{"ops":[{"type":"search","q":"Door","limit":5,"fields":"lookup,prop:Anchored"},{"type":"counts"}]}' | rbx bb Workspace -j -`; `in SERVICE TARGET -F attrs,props` reads every field of one instance.
Use one lookup on the relevant state: `f` for saved data, `q` for a closed place, `l` for unsaved Studio state. Refine ambiguous results instead of repeating the query through other tools.

## Edit

```powershell
rbx bs Workspace Lobby.Door -p Transparency --num 0.5
rbx bs Workspace -p Gravity --num 120
rbx bs Workspace Lobby.Door Lobby.Gate -p 'CanCollide=false' -p '@Price=250' --push   # several targets, a property and an attribute
rbx ba Workspace -n NewModel -c Model
rbx ba Workspace Lobby.Props -n NewPart -c Part -p 'Anchored=true' --push
rbx bs Workspace Lobby.Door -p 'Transparency=0.5' -p 'CanCollide=false' --push
rbx bs Workspace Lobby --where 'is:Part Transparency>0.5' -p 'CanCollide=false' --push   # every match under Lobby
rbx bss Workspace Lobby.Door.Script --str "return 1"
rbx se src/ServerScriptService/Main.server.luau 'local speed = 16' 'local speed = 24'   # replace, check, push
rbx se ServerScriptService.Main 'oldCall()' 'newCall()' -f src/ReplicatedStorage/Config.luau 'Rounds = 3' 'Rounds = 5'
rbx se src/ServerScriptService/Rounds.server.luau --new draft.luau   # new script with the text of draft.luau
rbx mv Workspace Lobby.Pad Lobby.Sign -I Props --push            # several targets in one call
rbx mv StarterGui Main.Card -I ReplicatedStorage.Templates --push   # into another service
rbx cp Workspace Lobby.Pad -n Pad2 --push                       # copy beside it, name the copy, push it
rbx cp Workspace Lobby.Pad -I ReplicatedStorage.Models          # copy into another service
rbx rn Workspace Lobby.Pad Goal --push
rbx br Workspace Lobby.OldPart Lobby.Kiosk.Sign --push          # several targets in one call
rbx br Workspace Lobby --where 'Trim or is:PointLight' --push   # every match under Lobby
rbx rn Workspace Lobby --where 'Glass' --replace Glass Window_ --push   # Glass3 becomes Window_3
```

Every store command takes the target the same way: `SERVICE PATH` or `SERVICE.PATH`, or after the service `-i ID|PATH`, `-x INDEX`, `-n NAME` or `-c CLASS`. In place of that a script goes by its file, with or without `src/` (`rbx br src/ServerScriptService/Main.server.luau`), and an instance by a name or the end of a path that no other has in any service (`rbx rn ShopHandler ShopServer`, `rbx mv Shop.Handler -I ServerStorage`).
Dots and slashes in a name are written as they are (`Map.Tyres.Meshes/Tyre.001`), and siblings that share a name take a number (`Borders.Border[4]`, the form output prints) or `--ords`. A target or parent that does not exist changes nothing; the error names the closest path.
`bs`, `mv`, `br` and `in` take several targets of one service. `ba` and `bim` take the parent as their target, `rn` and `cp` the new name after it or as `-n NEW`, `mv` the parent as the last word or with `-I`. `-I PARENT` takes a path in the same service, a path that starts with another service (`cp`, `mv`), an ID, or a name only one instance has; `cp` without it copies beside the original. A parent that does not exist is not made: the error gives the `ba` that makes it. A script given a file name (`Shop.server.luau`) is named without its ending.
`bg` takes the property after the target or as `-p`, and with a target and no property prints the instance's stored properties as `in -F props` does; `bs` takes `-p`. `bg`/`bs` with no target address the service itself.
Use a service name or `-f STORE`, not both.
Script files that any other tool made, renamed or deleted count at once: these commands and the reads take them in first, and moving or renaming a folder takes every file in it along.

Values: `-p NAME=VALUE`, repeated for several properties at once, or one `-p NAME` with `--str`, `--num`, `--bool`, `--null` or `-j VALUE` (`-j -` reads stdin). A VALUE is JSON, plain text (`Material=Neon`, `Text=Buy now`, with `\n` for a line break) or a Luau constructor with constant arguments (`Size=UDim2.fromScale(.5,.1)`), and each form that `tr`, `in` and `ui` print is taken back.
NAME is a property, `@NAME` an attribute, and `NAME.PART` one part of either, the rest staying as it is (`Position.Y=9`, `Size.X.Scale=.5`, `Color.R=1`, `MaterialColors.Grass=#6a7f3f` of Terrain, which also takes `MaterialColors={"Grass":"#6a7f3f"}`).
`NAME+=VALUE`, `-=`, `*=` and `/=` change the value each instance has: `Position.Y+=2`, `Position+=0,2,0`, `Orientation.Y+=90`, `Size*=1.5`, `@Price*=2`, `CFrame*=CFrame.new(0,0,-4)` along its own axes. With several matches each moves once, what a matched Model or Folder holds along with it. In a batch it is `"props":{"Position.Y+=":2}`, also on a `clone` for a copy beside its original.
A value of the wrong type is refused with an example that works and an unknown class, property, enum item or font with the nearest one, all of a call or batch in one reply. So is a value Roblox would not keep: a part's `Size` outside 0.001 to 2048, a reference to an instance of the wrong class, a `PrimaryPart` outside its Model.
Composite values take the property's type: `[x,y,z]` Vector3, `[x,y]` Vector2, `[r,g,b]` (bytes when any channel is above 1) `#ff8800` or `#f80` Color3, `Neon` for enums, `Bright red` for a BrickColor, `[scale,offset]` or a whole number of pixels (`CornerRadius=12`) UDim, `Spawn,Safe` for Tags (the whole list), `[xScale,xOffset,yScale,yOffset]` or `{.5,0},{.5,0}` UDim2, `[min,max]` NumberRange, `[minX,minY,maxX,maxY]` Rect (`SliceCenter`),
`[[255,0,0],[0,0,255]]` ColorSequence and `[0,1]` NumberSequence at even times, or each value with its time from 0 to 1 (`Color=[[0,#ff0000],[0.3,#00ff00],[1,#0000ff]]`, `Transparency=[[0,1],[0.3,0],[1,1]]`), `[density,friction,elasticity]` PhysicalProperties, `1818`, `rbxassetid://1818` or a store link for an image, sound or mesh (the id of a decal becomes that of its image), `Montserrat,Bold` or `GothamBold` for a font,
`x,y,z;rx,ry,rz` or `{"_type":"CFrame","position":[x,y,z],"orientation":[rx,ry,rz]}` CFrame with the orientation in degrees (`Position` and `Orientation` given as properties fold into the CFrame of a part, attachment or camera, since Studio saves only the CFrame; `Position`, `Orientation` or `CFrame` of a Model or a Folder moves all parts it holds together, so that its pivot, or the middle of the parts of one without a pivot, gets that place, and reads answer that place; `Scale` of a Model is refused with the `ScaleTo` line that Studio needs), and an instance path such as `"SoundService.SFX"` for a reference property (PrimaryPart, Attachment0/1, SoundGroup, Part0/Part1, an ObjectValue's Value), in any service, or without the service in the same one (`"Lobby.Pad"`): such a path is looked up from the instance itself outward, so `bs Workspace Map --where is:Model -p PrimaryPart=Body` gives each Model its own Body (`Body[1]` the first of several);
the path must name an instance of the stores (`Pad[2]` picks the second of two pads; a service without a store is not checked) and the reference then follows that instance through renames and moves and clears when it is removed; the stores keep the canonical form `rbx bg` shows. A binary value (Terrain's `SmoothGrid`, collision data) reads as its type and size and is changed in Studio only.
A new attribute gets its type from the text: `@At=1,2,3` is a Vector3, `@Tint=#ff8800` a Color3, `@Area={.5,0},{.5,0}` a UDim2, `@Spot=1,2,3;0,90,0` a CFrame, `@Mode=Hard` a string; JSON quotes keep any text a string (`@Code="#ff8800"`), and a constructor states any other type (`@Range=NumberRange.new(1,2)`).
A stored attribute keeps its type: `@At=4,5,6` stays a Vector3, and a value that does not fit is refused; `@At={"String":"near"}` gives it another type.
`--push` on `ba`, `bs`, `mv` and `rn` pushes that instance at once, no review; `mv --push` into another service moves the instance in the open place and pushes it there.
A `--push` edit finds an existing instance in Studio by its path and tells same-named siblings apart by position in the store's order, not by identity: after same-named siblings were added, removed or reordered in Studio, pull first (`rbx pl -s SERVICE`), and give siblings distinct names where an edit must not reach the wrong one.
A moved instance becomes the last child of its new parent, in the store as in Studio. When an edit renames, moves, copies or removes a script, `brokenRequires` lists every `FILE:LINE: text` whose `require` (or `pcall(require, PATH)`) no longer finds its module, also those by a computed name (`Modules[name]`), which may be it. Where a sibling had the new name already, `sameName` says so and `ambiguousRequires` lists the lines that may mean either. `ba --batch --push` renames, moves and removes the existing instances in the open place first, also into parents the same batch creates, then pushes each touched store once and reports one `verified`; if Studio lacks a new parent, nothing changes, in Studio or in the files.

`rbx bs SERVICE -p ...` with no target edits the service itself (Lighting, SoundService, StarterPlayer); `ClockTime` on Lighting is stored as `TimeOfDay`, the form Studio saves. A service with no store yet, or whose store file was deleted, is pulled with `rbx pl -s SERVICE`.
An older name that Studio takes and never saves sets the property that replaced it: `Font` sets `FontFace` (`"GothamBold"`, any Enum.Font item; `FontFace` takes one too), `FontSize` `TextSize`, `TextWrap` `TextWrapped`, `TextColor`, `BackgroundColor` and `BorderColor` the Color3 property of that name, a Sound's `Pitch` `PlaybackSpeed` and its `MaxDistance` and `MinDistance` the `RollOff` pair, `BrickColor` a part's `Color`, `Image` `ImageContent`, `CornerRadius` the four corner radii and `IgnoreGuiInset` `ScreenInsets`. Fields (`-F Image`) and searches (`Image=...`) by the older name read what replaced it.
`Position`, `Orientation` and a part's `Rotation` fold into `CFrame`, a Tool's `GripPos` into `Grip`. Other properties a push cannot set (hidden or engine-managed in Studio's API, such as a TextLabel's `Transparency`) are refused with the replacement named (`--null` still removes a stored one).
A `--push` result carries `studio`, the live read-back of the pushed instance (or the first 64 matches), and `verified`: `true` when every pushed property and attribute reads back equal and the instance sits at its path with its class, `false` when one differs or the instance is missing (the `studio` row shows which), absent when a live value's shape cannot be compared.
`rn SCOPE --where QUERY --replace FROM TO` renames every match under the scope whose name contains FROM, in one push with `renamed`, `studio` and `verified`.
`br` takes several targets after the first; `br --push` also destroys the removed instances in the open place (`studio.destroyed`, `studio.missing`; `verified` compares those counts, and with `-R` the kept descendants move to the parent there too); `br --where QUERY` removes every match under the target.
`bs --where QUERY` applies the assignments to every instance under the target (the whole service without one) that matches the query (the language of `rbx f`, above; `Text=Buy` is the whole text). `--push` pushes them together and `studio` reads each back (the first 64).
The result of a `--where` counts the matches in `matched` and lists them with alike siblings together (`Map.Tree[1-40,52].Leaves`), 50 lines at most.
`--null` removes an override; writing the default stores one.
Unknown properties are refused with the nearest names. `--scope property` explicitly selects a real property absent from the schema; `--scope attribute` reads every plain name of the call as an attribute.

References take a path (`-p 'PrimaryPart="Workspace.Lobby.Car.Body"'`) or `{"_type":"Ref","settingsId":"ID"}`; clear with `--null`.

Scripts: `rbx se FILE OLD NEW [OLD NEW ...] [-f FILE OLD NEW ...]` changes script text, checks it and pushes it in one call. FILE is a script file, with or without `src/`, its instance path (`ServerScriptService.Main`), or a name only one script has, as `sr` takes it.
Each OLD is replaced by its NEW in order and must occur exactly once in the file as the earlier pairs left it (`--all`: every occurrence, at least one); an empty NEW deletes; `-f FILE` goes on in another file. CRLF and LF match each other; an unchanged line keeps its ending and a new line takes that of the line before it.
Nothing is written unless every pair of every file applies and every changed file passes the `ck` check.
A refusal says what to fix, so no second read: an OLD that is not there names its pair and prints the closest place with its line numbers and the file's exact text (`closest is lines 120-122 (only indentation or trailing space differs). The file has:`), one that occurs several times lists the line numbers, a syntax error names the file and line.
The changed files are then pushed as `rbx ps FILES` pushes them.
Text output is one line per file with its edits and new lines, then one for the push: `src/A.luau: 2 edits, lines 120-134, 201`, then `pushed, verified` (Studio holds the new source), `not pushed: Live Sync delivers it`, or `not pushed: the place is not open in Studio` (the files are written; `rbx ps FILE` opens it and pushes them). `--no-push` only writes.
`--output-mode json` returns `files` (`file`, `edits`, `lines`) and `push` (`pushed` with `verified`, or `reason`). Options other than `-f`, `--all` and `--no-push` go before FILE; put `--` before a first OLD that starts with `-f`.
A new script: `rbx se src/ServerScriptService/Name.server.luau --new draft.luau`, or its source on stdin (the MCP tool's `stdin`) after a bare `--new`, writes the file with its store entry as `ba` creates one, checks it and pushes it. In Windows PowerShell name the file: its pipe can turn letters outside ASCII into `?`.
The class comes from the file name (`.server.luau` Script, `.client.luau` LocalScript, `.luau` ModuleScript) and a parent the store lacks comes from Studio as for `ba`, or becomes a new `Folder` that the result names when Studio lacks it too; a file that exists is refused. `bss --str` or `--source-file` writes source through the store.

Check changed scripts together with `rbx ck`, which takes the `.luau`/`.lua` files git reports as changed in the project (every script of a project that is not in git); name files, folders, scripts or instance paths (`rbx ck src/ServerScriptService HonkHandler ReplicatedStorage.Shared`) otherwise. It parses Luau offline without executing it; use `rbx ck -` for UTF-8 source on stdin.
Errors include the file and syntax location, and return a failing exit code. This is not type checking, lint, or a behavior test. `se` and `ps` run this check themselves on the script files they are given and stop on its error, so no `ck` step goes before them. `rbx ps FILE --no-check` pushes a script that holds text other than Luau.

`changedPaths` lists actual file changes; empty means no-op. A folder that changed whole is one entry with its number of files (`src/ReplicatedStorage/Shared/ (79 files)`; `--output-mode json` lists each file). Live Sync sends them automatically; without it, push returned paths, not an entire service. Results name instances by path; `--output-mode json` adds their settings IDs.

## UI from HTML, CSS or Figma

There is no HTML import. Read the page and write its elements as one `rbx ba --batch` (Frame, TextLabel, TextButton and ImageLabel under a ScreenGui, with UIListLayout, UIPadding, UICorner and UIStroke for the CSS), upload its pictures with `rbx iu`, and look at it with `rbx sc --preview StarterGui.NAME`.

## Bulk and protected properties

See [Bulk and protected properties](data-properties.md).

## Inspect saved files

See [Inspect saved files](data-inspect.md).

## Short forms

- Use the file path suggested for duplicate names by `ck` or `ps`. `f --contains text=Buy --count-by className` scans saved services. Field names ignore case and counts include defaults. Use `sg -i TEXT` for source. `bg SERVICE PATH A B -S attribute --partial` returns missing names.
- Values are JSON or plain text, shaped by the property's type: `1`, `true`, `Neon` enum item, `Buy now` text, `[x,y,z]` Vector3, `[x,y]` Vector2, `[r,g,b]` (0-255, or 0-1) or `#ff8800` Color3, `Bright red` BrickColor, `GothamBold` or `Montserrat,Bold` font, `[scale,offset]` or pixels UDim, `[xScale,xOffset,yScale,yOffset]` or `{.5,0},{.5,0}` UDim2, `[min,max]` NumberRange, `[minX,minY,maxX,maxY]` Rect,
  gradients `Color=[#ff0000,#0000ff]` and `Transparency=[0,1]`, or with times `[[0,#ff0000],[0.3,#00ff00],[1,#0000ff]]`, `1818` for an asset id, `x,y,z;rx,ry,rz` CFrame (degrees; or `Position=[x,y,z]` and `Orientation=[rx,ry,rz]` on anything with a CFrame, folded in), `Workspace.Lobby.Pad` for an instance reference (PrimaryPart, Attachment0, SoundGroup, an ObjectValue's Value), or a Luau constructor (`Color3.fromRGB(20,20,30)`);
  `rbx bg` shows any stored form.
- Change properties: `rbx bs Workspace Lobby.Pad -p 'Transparency=0.5' -p 'CanCollide=false' --push`; the service itself: `rbx bs Lighting -p 'Brightness=2.5' -p 'ClockTime=18.25' --push` (no target); attributes `-p @MaxSpeed=16`; one part `-p Position.Y=9`; from what it is `-p Position.Y+=2`, `-p 'Size*=1.5'`; tags `-p Tags=Breakable,Safe` (the whole list); several targets `rbx bs Workspace Lobby.Pad Lobby.Sign -p Anchored=true`.
  Every match: `rbx bs Workspace Lobby --where 'is:Part Transparency>0.5' -p CanCollide=false --push` (`is:Class`, `tag:Name`, `Prop=v`, `Text=*Buy*`, `Size.Y>50`, `not`, `or`). Copy: `rbx cp Workspace Lobby.Pad -I Props -n Pad2 --push`.
  Move or rename: `rbx mv Workspace Lobby.Pad Lobby.Sign -I Props --push`, `rbx rn Workspace Props.Pad Goal --push`; every match: `rbx rn Workspace Lobby --where 'Glass' --replace Glass Window_ --push`. Remove: `rbx br Workspace Lobby.OldPart Lobby.Sign --push` (several targets); every match: `rbx br Workspace Lobby --where 'Trim' --push`.
