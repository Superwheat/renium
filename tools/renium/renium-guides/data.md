# Saved data

These commands read and write the project files, not Studio: instances live in `instances/`, scripts in `src/`. `rbx l --edit` reads what Studio has not saved, `rbx q` a closed place file ([data-inspect](data-inspect.md)).

## Name a target

- A target is `SERVICE PATH`, `SERVICE.PATH`, a file, or only a name or the end of a path (`Shop.Buy`), with dots or slashes and in any letter case. Of several that match, a read takes the one nearest its service; an edit refuses and lists them.
- `Border[4]` is the fourth sibling of that name. Dots, slashes and spaces inside a name are written as they are, in quotes for the shell (`Map.Meshes/Tyre.001`, `"Workspace.Mr. Smith.Head"`).
- A service without a path is the service itself. `-i ID` picks an instance by the ID that `--output-mode json` prints.
- `tr`, `in`, `bs`, `br` and `mv` take several targets, also in several services.
- Files that Git, an editor or another tool made, renamed or deleted count at once.

## Find, list and count instances

```powershell
rbx f 'is:BasePart Size.Y>50'                      # in every service
rbx f Workspace Door                               # names with Door in one service, or A,B
rbx f Workspace.Map --where is:Light -F Brightness # all lights below a path, with values
rbx f Workspace --count-by Material,Parent.Name    # how many parts of each material
```

The same query language serves `f`, `q`, `bb` and every `--where`. Conditions side by side must all hold; `or`, `not` and parentheses combine them.

| Query | Finds |
|---|---|
| `Door`, `SM_*`, `"Wood Crate"` | names that hold the text (also `name:Door`); `*` is any text |
| `Lobby.Door[2]`, `Map.**` | the end of a path; everything below |
| `is:GuiObject`, `is:Deprecated` | a class and what inherits from it; classes Roblox gave up |
| `tag:Lava` | instances with the tag |
| `Transparency=1`, `Color=#ff0000`, `Size=4,1,2` | the whole value, defaults included; also `!=` `<` `<=` `>` `>=` |
| `Text=*Buy*`, `Text="Play now"` | part of a text; a text with spaces |
| `Size.Y>50`, `Size.X.Offset=20` | one part of a value |
| `Owner=Ada`, `@Owner` | an attribute's value; having the attribute |
| `Parent.Name=Lobby`, `is:Weld Part0.Anchored=true` | what `Parent` or a reference leads to |
| `98579817733785` | whatever uses this asset ID |

`f` prints 20 matches; `-l N` or `--all` prints more. `-n NAME` asks for the exact name. `-c`, `-t`, `-p A=B` and `-a A=B` write class, tag, property and attribute as options; `-n`, `-c` and `-t` repeated match any of their values. `--contains text=buy` searches inside values and ignores case.

## Read instances

```powershell
rbx tr StarterGui.Shop --depth 2 -F Size,Visible   # tree with values
rbx in Workspace Lobby.Door Lobby.Gate -F props,attrs,tags
rbx bg Workspace.Lobby.Door Size,Anchored          # some values of one instance, as JSON
rbx ui StarterGui.Shop                             # a UI with every value that is not the default, but for colors that a transparent background or a border of 0 hides
```

- In a tree `+4` counts children not shown and `Crate[1-4]` or `Wall1-8` stands for alike siblings.
- Numbers are rounded to three decimals. `--output-mode json` prints exact values and IDs, with `-F path,props` also each path.
- `tr` and `f` with `-F props` leave out values that a new instance has (not for `Lighting`), `in -F props` what the engine computes. Name the property (`-F props,CanCollide`, `-F MeshSize`) or add `-o full`.
- `bg ... -S attribute` lists the attributes; `--partial` returns what exists and names the rest.
- `ui` stops at 200 instances (`--limit N`, `--depth N`) and also reads `ReplicatedStorage.Card` or `Workspace.Board`.
- To read many instances in one call see [data-properties](data-properties.md).

## Search scripts

```powershell
rbx sg 'Remotes.Buy' --fn                        # the functions that hold it, whole
rbx sg -E 'Fire(Server|AllClients)' --in ServerScriptService --not Admin
rbx sg -oE 'Remotes\.\w+'                        # only the matched text
rbx ss DataStoreService UpdateAsync              # scripts that hold every word
```

- `sg` is case-sensitive (`-i` ignores case, `-w` matches whole words). `-e TEXT` repeats for any of several texts and takes one that looks like an option. `-C 3` adds lines around each hit.
- `--in` takes a file, folder, instance path, `Shop:Buy`, `Shop:20-90` or `'*.server.luau'`, several as `A,B`. `--not TEXT` drops lines and paths that hold TEXT.
- 50 lines are shown, the most telling first, shared among the scripts; `--offset 50` reads on, `-l N` raises the limit. `-c` counts lines per script; alone it lists every script with its length.
- `--fn` prints up to 200 lines, and only the hits of a function longer than 60; `--body` prints those whole.
- `sg --requires MODULE` finds who requires a module, also by its old name.
- `sg --unrequired` lists modules nobody requires, also one that only `require(Folder[name])` could reach while no script has its name, then the lines that load modules through a variable: check those before you delete one.
- `sg --remotes` prints each remote with its server handler, who fires it and what the handler calls.
- `sg --unkept` lists event connections made again and again that nothing ends.
- `sg --backdoors` lists what malicious free models are made of. A line is a reason to look, not proof, and no lines prove nothing. The IDs of things for sale and of teleports come apart: check that they are the user's own.
- `sg --untranslated` prints every text players see that no LocalizationTable has, as the `Source` its entry needs. See the CSV import below.

## Read scripts

```powershell
rbx sr Shop:Buy,Sell Config:20-60 Main.server      # functions, lines, a script
rbx sr Shop --outline
```

- A script goes by its file, instance path or name, with its last folders where several share it (`Ui/Shop`).
- From 120 lines on a script alone prints its outline; `--all` prints it whole. `FILE:A-` reads to the end, `FILE:A-B,C-D` two ranges, a folder lists its scripts.
- Every name in an outline can be read after `FILE:`, also a table key (`Config:Items.Sword`) and a callback (`Main:Shop:Buy` for `Remotes.On("Shop:Buy")`).

## Change scripts

```powershell
rbx se Main 'local speed = 16' 'local speed = 24' 'legacy()' '' -f Config 'Rounds = 3' 'Rounds = 5'
rbx se src/ServerScriptService -w -E 'Coins(\d)' 'Money$1' --all
rbx se Shop:Buy,Sell,120-310 --to Trade            # move code into another module
rbx se src/ServerScriptService/Rounds.server.luau --new draft.luau
```

- `se` replaces, checks the syntax and pushes in one call. Each OLD must occur exactly once (`--all`: at least once); an empty NEW deletes it. Nothing is written unless every pair fits and every file parses. `--no-push` only writes the files.
- FILE may be a folder or a pattern (`src/**/*Service.luau`). With `-E`, `$1` in NEW is the first group.
- `not pushed: Live Sync delivers it` needs no push. `not pushed: the place is not open in Studio` means only the files changed.
- A long edit can stand below the command (`se FILE <<'EOF'`): OLD, a line `=======`, NEW. Several in one file each go between the lines `<<<<<<< SEARCH` and `>>>>>>> REPLACE`. In a terminal write `se FILE - <<'EOF'`.
- `se --new` takes the source from a file or from below the command (`--new <<'EOF'`). The file name gives the class: `.server.luau` Script, `.client.luau` LocalScript, `.luau` ModuleScript. In Windows PowerShell name a file, because its pipe breaks letters outside ASCII.
- `se --to` takes along what only that code uses, and FILE keeps aliases for what others still call.
- `se --modernize src` replaces old Roblox names where the new one certainly does the same and lists the rest as `oldApi`: change those with `se` and run it again.
- `se --strict src` begins every script that has no type error with `--!strict`.
- `rbx bss SERVICE PATH --source-file FILE` writes a source through the store, for a script that has no file.

## Check scripts

`rbx ck` parses the scripts Git reports as changed, or the files, folders and names you give; `rbx ck -` reads stdin. It fails on a syntax error and lists `brokenRequires` (requires that lead to no module), `undefinedNames` and `brokenChecks` (kept checks that use what is gone). `se`, `ps` and `ba --batch` run the same check by themselves.

`rbx ck --types src` adds `typeErrors`, lint `warnings` and `oldApi`, as Studio's Script Analysis would; `--strict` reads every script as `--!strict`. While scripts are changed and not committed it lists only what the last commit does not have and counts the rest in `asBefore` (`--all` lists all). More than 40 errors are counted by message and script; name one script to see each of its own. The first run downloads the checker (6 MB). On Linux it needs Ubuntu 22.04, Debian 12, Fedora 34 or newer; `rbx ck` without `--types` runs on older ones too.

### Check a changed copy

```powershell
rbx ck --types --with ../new                    # a folder with some of the project's scripts, laid out like it
rbx ck --types --with Shop=../try/Shop.luau     # one script; the same words as in `rbx play --with`
```

They are checked as if they stood in the project, which stays as it is, so a copy needs no project file and nothing else beside it. The answer says what the change does: `types` counts the new type errors in the changed scripts and in those that use them, `typeErrors` lists them, `gone` lists those that went, and `asBefore` counts what the project has anyway (`--all` lists it). A function that others still call and the change took away is among the new errors, also in scripts that are not strict. From another folder: `rbx -r PROJECT ck --types --with FOLDER`, where FOLDER is a whole path or starts at PROJECT.

What the checker found is kept in `.renium` until a script or something it uses changes, for every agent of the project, and checks take turns when little memory is free. So ask again as often as you like.

### Rehearse a command or a turn

```powershell
rbx ck -- l --server 'return Round.state()'     # any command, as you would send it
rbx ck --types --with ../new -- l -f probe.luau # also how it uses the modules, here with your changed copy
rbx ck -- bash turn.sh                          # a whole script
```

- For a command of `rbx` it checks the options and the Luau of `l`, `lc`, `wait`, `play` and `test`: names that are nil on the side where it runs, a module name that several modules have, requires that lead to no module (`brokenRequires`) and functions that no script has (`missingFunctions`). `--types` adds what a module does not have, and calls with too few or too many arguments.
- Any other program runs, and each `rbx` in it is only checked: commands that read the project's files answer as always, all others neither reach Studio nor change a file. One that ran before from a script with the same words, in the same folder, answers what it answered then (`answeredAsLastTime` counts them), any other `{"ok":true,"rehearsed":true}`. `sleep` in bash takes no time. **What else the script does, it really does.** At the end `wrong` lists the commands with a mistake.
- Where the script looks into an answer, give one: `--say 'Round.state={"ok":true,"results":["on"]}'` is what every command with the words `Round.state` answers. For `l` and `lc` with `-o FILE` it goes into the file, as the real answer would.

A script that holds text other than Luau goes to Studio with `rbx ps FILE --no-check`.

## Change instances: set properties, add, copy, move, rename, delete

```powershell
rbx bs Workspace Lobby.Door Lobby.Gate -p CanCollide=false -p @Price=250 --push
rbx bs Workspace Map --where 'is:Part Transparency>0.5' -p Position.Y+=2 --push
rbx ba Workspace Lobby.Props -n Pad -c Part -p Anchored=true --push
rbx cp Workspace Lobby.Pad -n Pad2 --push            # beside it; or: cp Lobby.Pad ReplicatedStorage.Models
rbx mv Workspace Lobby.Pad Lobby.Sign -I Props --push
rbx rn Workspace Lobby.Pad Goal --push
rbx rn Workspace Lobby --where Glass --replace Glass Window --push
rbx br Workspace Lobby.OldPart Lobby.Kiosk --push    # -R keeps what they hold
rbx bs Workspace Map.Props --ground --push           # set down what floats
```

- `bs --where QUERY` changes every match below the target, and `mv`, `rn` and `br` take `--where` too.
- `-I PARENT` is a path in the same service, one that starts with another service, or a name only one instance has. A parent that only Studio has is brought into the files first. A path that is nowhere is made; a lone name that nothing has is refused.
- The `require` lines of the scripts follow a rename, move or copy (`rewrittenRequires`). `brokenRequires` lead to no module now, and `ambiguousRequires` may mean either of two that share a name (`sameName`): fix those yourself. Other lines that name the instance (`workspace.Lobby.Pad`) stay as they are; `rbx sg -w Pad` finds them.
- `--push` sends only this change and needs no review. Without it, and without Live Sync, push the returned `changedPaths`.
- `verified: true` means that Studio read back every value. `studio` shows what differs, `unverified` names values Studio lets nobody read, `movedAlong` counts joined parts that moved too, `changedAlong` instances of which Studio changed another value with the one you set (a `MeshId` makes the `MeshType` of a `SpecialMesh` `FileMesh`). The files have both, except for those under `notInFiles`, whose files kept their own value.
- A push finds same-named siblings by their order. If someone added, removed or reordered such siblings in Studio, run `rbx pl -s SERVICE` first.
- `bs --ground` measures in Studio and moves only what floats unlike its kind; `left` says what stayed and why.
- `--null` removes a stored value. `--scope property` accepts a property the schema does not know, `--scope attribute` reads plain names as attributes.
- A service whose store file was deleted comes back with `rbx pl -s SERVICE`.

## Values

`-p NAME=VALUE` repeats. `@NAME` is an attribute, `NAME.PART` one part (`Position.Y=9`, `Size.X.Scale=.5`, `MaterialColors.Grass=#6a7f3f`). `bs -p Position.Y+=2` starts from what each instance has, and so do `-=`, `*=` and `/=` (`Size*=1.5`, `Tags+=Lava`, `CFrame*=CFrame.new(0,0,-4)` along its own axes). `--str`, `--num`, `--bool` or `-j JSON` (`-j -` for stdin) give the value of one `-p NAME`. Whatever `tr`, `in` and `ui` print is accepted, and so are JSON and Luau constructors.

| Type | Write |
|---|---|
| Vector3, Vector2 | `4,1,2` |
| CFrame | `x,y,z;rx,ry,rz` in degrees |
| UDim2 | `{.5,0},{.5,0}` or `[xScale,xOffset,yScale,yOffset]` |
| UDim | `12` pixels or `[scale,offset]` |
| Color3 | `#ff8800` or `255,136,0` |
| BrickColor, enum, text | `Bright red`, `Neon`, `Buy now` (`\n` breaks the line) |
| Font | `GothamBold` or `Montserrat,Bold` |
| ColorSequence | `[#ff0000,#0000ff]`, with times `[[0,#ff0000],[0.3,#00ff00],[1,#0000ff]]` |
| NumberSequence | `[0,1]`, with times `[[0,1],[0.3,0],[1,1]]` |
| NumberRange | `[min,max]` |
| Rect (`SliceCenter`) | `[minX,minY,maxX,maxY]` |
| PhysicalProperties | `[density,friction,elasticity]` |
| `DistanceAttenuation`, `AngleAttenuation` | `[[0,1],[20,0.5],[80,0]]`: studs or degrees, volume |
| image, sound, mesh | `1818`, `rbxassetid://1818` or a store link; a decal's ID becomes that of its image |
| no limit (`MaxTorque`) | `inf`, `inf,0,inf` |
| Tags | `Spawn,Safe` is the whole list |
| reference | a path in any service (`Workspace.Lobby.Pad`), or one looked up from the instance outward |

- With `--where is:Model -p PrimaryPart=Body` each Model gets its own Body. A reference follows its instance through renames and moves.
- `Position`, `Orientation` or `CFrame` of a Model or Folder moves all its parts together. An Attachment also takes `WorldPosition` and `WorldAxis`. A Model's `Scale` needs `ScaleTo` in Studio.
- A new attribute takes its type from the text: `@At=1,2,3` Vector3, `@Tint=#ff8800` Color3, `@Code=007` string. JSON quotes keep a text (`@Code="#ff8800"`), a constructor states the type (`@Range=NumberRange.new(1,2)`), and `attributeTypes` in the answer tells what it became. `@Plain=nil` takes an attribute away, in `bs -p` and `ba` alike.
- A stored attribute keeps its type; `@At={"String":"near"}` changes it.
- Old names set what replaced them, such as `Font`, `TextColor`, `BrickColor` or a Sound's `Pitch`.
- Terrain voxels come from `rbx terrain`, collision data only from Studio.

## Many edits in one batch

What `tr` and `ui` print is also how to write it:

```bash
rbx ba - --push <<'EOF'
Workspace.Props
 Lamp Model PrimaryPart=Pole #Night
  Pole Part Size=1,9,1 Position=0,4.5,0 Anchored=true Material=Metal @Watts=60
   Light PointLight Range=20
  "Old Sign" Transparency=0.5
StarterGui.Shop.Window
 Title TextLabel Text=Buy now Size={1,0},{0,50}
Workspace.Door Anchored=true Position.Y+=2
EOF
```

- A line without indent is a path. Alone it says where the lines below it go, with values it changes the instance, with a class it makes one.
- Each line below holds a name, a class and values, and stands in the instance above it. With a class it makes the instance, or changes the child of that name and class. Without one it changes a child that exists.
- A name with spaces stands in quotes, and so does a value that holds ` Name=`. `@Price=250` is an attribute, `#Night` a tag. Values are those of `bs -p`.
- Name nothing like a member of its parent (`Remove`, `Position`): in code `slot.Remove` is the method.
- Siblings of one name are separate instances, in their order; `Rung[2]` is the second of those that exist.
- An error names the line. Either all is written or nothing.

Copies, renames, moves, removals, sources and animations in the same batch take JSON:

```json
{"ops":[
 {"op":"upsert","parent":"ServerScriptService.Battle","name":"Abilities","class":"Folder","ref":"a"},
 {"parent":"#a","name":"Cars","class":"ModuleScript","source":"return {}"},
 {"op":"set","path":"Workspace.Door","props":{"Anchored":true,"@Price":250,"Position.Y+=":2}},
 {"op":"clone","path":"Workspace.Pad","name":"Pad2","parent":"Workspace.Pads"}]}
```

| `op` | Fields |
|---|---|
| `add` (the default), `upsert` | `parent`, `name`, `class`; optional `ref`, `props`, `attrs`, `tags`, `source` or `sourceFile`. `upsert`, which a line of a tree is, updates a child of that name and class; a part or UI element of another class, or a folder that stands for a Model or a screen, becomes the new class |
| `set` | `path`, then `props`, `attrs`, `tags`, `source`, `sourceFile` or `class` |
| `clone` | `path`, `name`; optional `parent`, `ref`, `props`, `attrs`, `tags` |
| `rename`, `move`, `remove` | `path` and `name`, `path` and `parent`, `path` |

- Every path means the place before the batch, so removing `Part[1]` leaves `Part[2]` the same instance. `#ref` is what another op makes, `#ref.Child` something below it; reference properties take it too.
- Props take every form of `bs -p`. A service after `ba` is the default for paths without one.
- Either all ops are written or none, and the error lists every op that is wrong.
- A Motor6D or Weld without `C0` and `C1` leaves its parts where they stand.

## Animations

An animation is one op of a batch:

```json
{"op":"upsert","parent":"ReplicatedStorage.Anims","name":"Walk","class":"KeyframeSequence","rig":"R15",
 "props":{"Loop":true,"Priority":"Movement"},"mirror":1,"keyframes":{
  "0":{"LeftFoot":{"at":[0,0,-0.75,8,0,0]},"RightFoot":{"at":[0,0,0.75,-12,0,0]},
       "LowerTorso":[0,-0.2,0,0,-8,0],"RightUpperArm":[26,0,5],"markers":{"Step":"Left"}},
  "0.25":{"RightFoot":{"at":[0,0.45,0.1]}}}}
```

- Keys are seconds. A joint goes by the part it moves and takes `[rx,ry,rz]` in degrees, `[x,y,z,rx,ry,rz]` in studs and degrees, or `{"CFrame":[-40,0,0],"EasingStyle":"Bounce"}`. Positive X lifts an arm or upper leg forward and bends an elbow; negative X bends a knee.
- `{"at":[x,y,z]}`, also with `rx,ry,rz`, puts a hand or foot that many studs from where it rests, -Z ahead and Y up, and the elbow or knee follows. Use it for feet, so that walks do not slide. `outOfReach` names a limb that is too short.
- `"mirror":LENGTH` makes the second half of a stride of LENGTH seconds from the first, with left and right swapped, and closes the loop.
- `rig` is a path, a `#ref`, `R15` or `R6`. An `upsert` changes only the times and joints it names.
- Look at the result with `rbx sc --look-at R15 --play Walk`.
- In Studio a script plays it without an upload: `animation.AnimationId = game:GetService("KeyframeSequenceProvider"):RegisterKeyframeSequence(sequence)`, then `animator:LoadAnimation(animation):Play()`. A published game needs the ID of the [uploaded animation](opencloud-assets.md#upload-animations-and-models).

## UI from HTML, CSS or Figma

```powershell
rbx mip StarterGui -m design/Shop.html --push
rbx sc -p 1 --like design/Shop.html
```

- `mip` builds the page as the ScreenGui `Shop`, laid out at 1280x720 or the size of its body, in Scale, each instance named after its id or class. It needs Chrome, Edge or Chromium. `notes` names what Roblox has no form for, such as pictures to upload with `rbx iu`. A `<button>`, a link and what has `cursor: pointer` become buttons; `rbx bs StarterGui Shop.Close -p ClassName=TextButton` makes another one.
- Scripts find all of it under `Shop.Stage`, which keeps the shape of the page on every screen. The words of a button are in its `Label`, and an id that is also a property gets an ending (`Name` becomes `NameLabel`): `rbx tr StarterGui.Shop --depth 9` shows the names. Give a text that a script changes a `width` in the CSS, or it has room only for the words of the page.
- `sc --like` compares the screen with the page or a picture of it, a closed window in Edit with `--preview StarterGui.Shop`. `design.off` names what is more than 2 px off, too large or of another color.
- From Figma export HTML or a picture, or write the elements as one batch.

## Translations from CSV

`rbx mip LocalizationService -m Texts.csv --push` puts the rows into the LocalizationTable `Texts`. The first line is `Source,de,pt-br`, and `Key`, `Context` and `Example` are columns too. `{names}` stay as they are in each language. Rows that exist are changed, the others stay. Roblox translates the texts it shows by itself, so scripts need no change. `rbx mep LocalizationService.Texts -o Texts.csv` writes the table for a translator.
