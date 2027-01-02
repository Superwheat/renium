# Renium without Studio, in the place of Rojo, and for agents: situation matrix

Written 2026-12-29. Every row does what somebody does in a day's work and looks at the result with another command than the one that made it. The rows of A to C and the first three of D open no Studio, so they run on any computer: `python -I tools/renium/scenarios/run.py --area files --area rojo`.

Size small = baseplate fixture. All rows run on Windows, macOS and Linux.

## A. The project as files (areas/files.py)

| id | feature | action | must-hold |
|---|---|---|---|
| FILE-001 | look around | `tr`, `in`, `bg`; a name two instances have; a path that is not there | names and values; both paths offered; the missing part named |
| FILE-002 | read scripts | `sr` by name, path, lines, function, outline; `ss`; `sg` | exactly the asked lines; the files and lines that match |
| FILE-003 | edit scripts | `se` on two files, with a text that is missing, with `-w`, `-E`, `--all`, `--new`, with a syntax error | both or none written; whole words only; the new script stands in the tree; the error is told |
| FILE-004 | functions into a module | `se FILE:NAME --to MODULE` | the module holds the function, everything still parses |
| FILE-005 | edit instances | `ba`, `bs`, `cp`, `mv`, `rn`, `br` in a row | each result seen by the next command |
| FILE-006 | store batches | `bss`, `bb` | the script's file changed; counts |
| FILE-007 | model there and back | `bem`, `v --json`, `bim`, `bem`, as .rbxm and .rbxmx | the same names, classes, values and attributes each time |
| FILE-008 | place there and back | `bep`, `cmp --full`, `pi` into an empty project, one edit, `cmp` | no difference; script and value in the new project; only the edited instance named |
| FILE-009 | import scripts | `ip --dry-run`, `ip` of a folder and of a file | nothing written first; then both in the tree |
| FILE-010 | check | `pv`, `ck`, `fmt --check`, `fmt` with sound and broken files | file and line of what is broken; comments kept |
| FILE-011 | explain paths | `xp FILE` | the instance the file stands for |
| FILE-012 | tests without Studio | `test --offline` without, with a passing and with a failing spec | what to write; pass; the case that failed |
| FILE-013 | terrain | `terrain world.luau -o map.png`, `terrain` | a picture; the saved world judged |

## B. In Git (areas/files.py)

| id | feature | action | must-hold |
|---|---|---|---|
| GIT-001 | history | `vci`, commit, `bs`, `git diff`, `cmp HEAD`, `cmp --log`, `git blame`, checkout of the old commit and back | the one changed line in words; commit and author; the values of each commit on the disk |
| GIT-002 | merge | two branches change different values and add a part each | git merges by itself, both sides are there |
| GIT-003 | conflict | two branches change one value | git names the file; `vcm --staged` names both values and `--prefer` decides |
| GIT-004 | pull requests | `vci --github` | one workflow file and nothing else |

## C. In the place of `rojo` (areas/rojo.py)

| id | feature | action | must-hold |
|---|---|---|---|
| ROJO-001 | build | `build` to .rbxl, .rbxlx, .rbxm, .rbxmx with scripts, JSON, text, `.model.json` and `$properties` | the same tree and values in each; nothing else left in the project |
| ROJO-002 | sourcemap | printed, `-o`, `--absolute`, `--include-non-scripts` | scripts with their files; parts only when asked for |
| ROJO-003 | syncback | `--dry-run --list`, answers `n` and `y`, `rev` | nothing written before `y`; the place's script after it; the old one after `rev` |
| ROJO-004 | new projects | `init --kind place`, `model`, `plugin`, then `build` | each builds as it is |
| ROJO-005 | under the name rojo | a copy of the program called `rojo`: `--version`, `build`, `sourcemap`, a missing project | Rojo's command lines work; an error code for the last |
| ROJO-006 | upload | without a key | says what is missing; nothing is sent |
| ROJO-007 | sourcemap --watch | a script is added | the map has it, the command goes on |

## D. For agents (areas/agents.py)

| id | feature | action | must-hold |
|---|---|---|---|
| MCP-001 | the tool | initialize, tools/list, batches, a wrong command, a wrong folder, no `run`, the client leaves | one tool; answers in text and JSON; each mistake named; the server ends |
| MCP-002 | a failed step | text below a command; a wrong edit in the middle; `resume` | the text as it is; the reads still ran; the corrected step runs |
| MCP-003 | registration | `mcp --install`, `--uninstall` with Claude Code, Codex and Cursor there | only Renium's entry comes and goes |
| MCP-004 | pictures | edit, Luau and `sc` in one call; `images: none` | the picture inside the answer; only its path |
| TOOL-001 | kept checks | `do --keep`, `do NAME`, a changed game, `--accept` | the changed answer named with the old one; accepted afterwards; of a trial `--with` another script only its answer |
| TOOL-002 | a test in one call | `test --push --until --result`; an error in the game | the result; the session over; script and line of the error |
| TOOL-003 | straight into Studio | `se`, `cp --push`, `bim --push`, `br --push`, `cmp studio` | Studio has each at once; no difference left |
| TOOL-004 | save | `save` | the file has what only Studio had; Studio stays open |
| TOOL-005 | frame rate | `fps unlock`, `status`, `default` | the mode told; Studio's own afterwards |
| TOOL-006 | Studio's plugins | `sp`, a button that is not there | the plugins' buttons; the wrong name told |
| TOOL-007 | serve | an edit on each side, `lof` and `lon` beside it, Studio closed and opened again, then its end | both arrive; it says that Live Sync was turned off, and goes on once it is on; it goes on by itself in the next Studio; Live Sync ends with it |
| TOOL-611 | a Play in a turn | `play -s` in a turn, then `turn NAME -x`; a turn asked for while a Play of no turn runs | the Play ends with its turn; the other turn waits until that Play has ended |
| TOOL-612 | a turn in a copy | `turn NAME --copy`, a Play of it in the project's Studio, `--keep` | the Play runs the copy's scripts beside all the project's files have, which Edit does not get before `--keep` |
| TOOL-008 | Creator Store | `as`, `ai` with parent and name | results; the model in the place |
| TOOL-009 | saves of a test | `test --saves copy --rejoin`, `--saves fresh --seed` | the value of the first session in the second; the seeded save and nothing older |
| TOOL-010 | measuring | `perf --variant` twice, `perf --repeat` | variants by name over several turns; what every run left |
| TOOL-011 | ways | `go` in Edit past a gate, `--at`, `go --through` in Play | the gate named; the finish reached; the gate as before |
| TOOL-012 | terrain | a world file with props, `terrain --push` | ground and props in Studio |
| TOOL-013 | turns | `turn NAME MINUTES WHY` by three agents, a command without a turn, `turn`, `-x`, `turn … -- COMMAND` | the order of asking; whose turn it is and why; files stay readable; free at the end |
| TOOL-014 | checks that stay true | a number that is never the same; another base value; a function renamed or called with too few arguments | a range, then a failure; `brokenChecks` in `ck`, `ck --types`, `se` and `ps`; found by `sg` |
| TOOL-015 | Studio's own windows | `sp --all`, `sp Explorer --shot`, `sp Studio --shot`, a name typed into Properties and a click on a row further down, three texts in the Explorer's search box, a double click on three scripts right after the search for each, three menus of the ribbon, the menu of two panels' titles, `sp "Beta Features"`, `sp Cancel` | windows and commands listed; what a panel shows and its picture, of Studio itself only the 3D view; the part has the name and the value; each text takes the place of the last; each script opens; each menu lists its items, and Cancel closes nothing but menus; the dialog opens and closes |
| TOOL-101 | setup of a test | `play -s --setup` with a loop and a connection, `go` right after, `inp click Shop.Buy` past a Frame | both go on a second later; the walk arrives; the button is found |
| TOOL-102 | a Studio that ends | `l` for 100 s, `sx --terminate` meanwhile | an answer within 10 s that names `rbx ro` |
| TOOL-103 | checks and watchers | `ck --strict --all`, `se --modernize`, `sm --watch --interval-ms`, `ad watch --interval-ms`; no Studio | what may be nil; `task.wait`; each output follows its file within 3 s |
| TOOL-104 | a turn of its own | `turn NAME 5 --copy --own -- rbx l …` | the command ran in a second Studio; the first one is unchanged |
| TOOL-105 | an update beside an open place | `upd apply --component plugin --manifest FILE` with a place that is only a file open | a refusal that names the choices of `--local-places`; Studio and the plugin as they were |

## E. Pictures and films (areas/looks.py)

| id | feature | action | must-hold |
|---|---|---|---|
| LOOK-001 | the same look | `sc --same-as` before and after one part changes color | `same`, then the part by name |
| LOOK-002 | graphics levels | `sc --levels 1,21` | one picture; Studio's own level afterwards |
| LOOK-003 | sizes | `sc --size`, `--crop` | exactly that size; that part |
| LOOK-004 | closed windows | `sc --preview --preview-set`, a wrong path | a picture; the screen still closed with its own text |
| LOOK-005 | moments | `sc --run --frames-ms` | one picture; the Luau ran |
| LOOK-006 | films from an event on | `rs --when`, `re`, `rf A B --at-ms`, a condition that never holds | two seconds from the event on; both side by side; the last one told |
| LOOK-007 | every side | `sc --look-at FOLDER --around` with a good thing, two faces in one plane, a loose part and a MeshPart without a mesh | one picture; the two faults by name, nothing of the good thing |
| LOOK-008 | places of a running game | `sc -p 1 --visit` with an attribute, a tag and a path that is not there; `go tag:Shop --tp` | both places in one picture; the third in `missing`; the player where it was before; at the shop after `go` |
| LOOK-101 | states | `sc --states` with two states, `--levels`, a folder for `-o`; a state without a name | each picture in its color and in a file of its own; the last state stays; the form that works |
| LOOK-102 | how much it shows | `sc --fov --level` at two widths | the same share of the height; camera and level as before |
| LOOK-103 | light and eyes | `sc --lit` in a closed dark room, `--from spawn` with one spawn and with two | much brighter; Lighting as before; eyes above the spawn, of two the one beside what it looks at |
| LOOK-104 | maps | `sc --look-at` a map with a table that floats, `bs --ground --push` | the table by name; table and cup lower in Studio; nothing floats |
| LOOK-601 | a plugin's panel | `sc --preview PluginGuiService.NAME` of a red panel | the picture is red; the panel stays, its copy does not |
| LOOK-105 | animations | `--look-at R15 --play` of two KeyframeSequences, one with markers | poses and `motion` with the markers in their order; with `--frames-ms` from its start; the loop that jumps; nothing left in Workspace |
| LOOK-106 | a player's screen | `sc -p 1 --crop` with two forms of a path, `--annotate`, `--no-ui --wait-assets`, `inp click X,Y@480` | the element alone; no interface and no wait for its pictures; the click lands |
| LOOK-107 | devices | `dev set` of phone, tablet, `1920x1200` and `4k`, `sc`, `dev set` of several with `--shot` | both lower corners of the screen in the picture; a picture of each; off at the end |
| LOOK-108 | levels in Play | `gfx auto`, `gfx set --play` to neighbors, `sc --level`, `--size`, `rs --size`, a far `--look-at` | the level set a second later and after each |
| LOOK-109 | designs and languages | `mip` from HTML, `sc --like` before and after a move, `--language de` | nothing, then the move in pixels; the text that German cuts off |
| LOOK-110 | a screen at rest | `sc` with and without `--no-settle` while a screen moves, `dev set --preview --orientation --details --result` | the end of the move; the screen as it is; the device turned |
| LOOK-111 | characters | `sc --look-at` an R15 built right, then with an anchored arm, a loose part and a wrong HipHeight | nothing; the three by name |
| FILM-101 | the game's clock | `re --at-ms`, `rf --at-game` right before and after a change, `--frames`, four films, five | the colors of before and after; length and `gameTime` of what passed |
| FILM-102 | jumps and gaps | films of a swarm that moves, one that vanishes piece by piece, a client that stands still, one still standing at `re` | nothing; 8 and the next page; `gaps` and the true length; ended at once |
| FILM-103 | films and their Play | `play -x` during a film, `re`; `rs` in the next Play without `re` | the film; where the last one is; no conflict |
| FILM-104 | two clients | `rs -p 1`, `rs -p 2`, two `sc` at once, `re` without and with an id | both ids; each its own client |
| FILM-105 | through a Play | `rs --studio`, `play -s`, `play -x`, `re`, `sc --studio` | one film of the 3D view from begin to end |
| FILM-106 | following | `rs --look-at` a runner `--size 1080x1920 --no-ui`, `--quality 1`, 50 and 95 | the runner in the middle; the player's camera as it was; each file larger than the one before |
| FILM-107 | inputs | `inp --frames-ms --crop`, `--profile`, `--failure-shot`, `wait --result --shot` | before and after the press; frame times and what was hit; a picture of the failure; value and picture |
| FILM-108 | sounds | three sounds in a film, two of them the same at once, `rs --no-audio` | each with its time; the two named; no sound track |
| FILM-109 | animations | `rs --studio --look-at R15 --play` a KeyframeSequence, `re` | other poses half a second later; `motion`; nothing left in Workspace |
| FILM-110 | where a film goes | `re -o clips/film.mp4` with and without `--no-review`, `re -o film.mov` | the film in a new folder, read by `rf` with its `gameTime`; refused, and the recording goes on |
| FILM-111 | even motion | a bar that crosses the picture once a second, filmed for 4 s at 30 FPS | 40 pictures in a row 33.3 ms of the game apart; `re` without `uneven` |
| PLAY-107 | film in the background | `rs --studio` in Edit and `rs -p 1` in a test at 30 FPS on Windows, Studio with a window that lost the focus and draws 15 frames a second since | 30 frames a second, at least 16 of 20 in a row different; no `throttled`, `captureFallback` or `resizedFrames`; focus and window as before |
| FILM-112 | motion that jerks | small things that cross the picture among others that stand, filmed once as they go on and once as they jerk back for three frames every 50 | `jumps` names the jerk with its area in the second film and no motion in the first |
| FILM-113 | the game sets the pace | a client filmed at 24 in a Studio with a window, its pictures a second counted before, in and after the film | three for each picture of the film in it, the rate of before after it |

## F. Tests and what is read from them (areas/sessions.py)

| id | feature | action | must-hold |
|---|---|---|---|
| SESS-001 | conditions of a start | `--setup`, `--until`, `--client-until`, `--until-console`, both results, `--stop-after` | both results; the session over |
| SESS-002 | a start condition that stays | `--remember`, a later start | the later start waits for it |
| SESS-003 | fixtures | `play -s` and `-x --fixture`, `test` with a verify that fails | setup stays until the end; the failure told |
| SESS-004 | lag | `play -s --net high` | the ping rises; Studio's own values afterwards |
| SESS-005 | input | two touches, a drag, a gamepad's button and stick, `--sample`, `--read` | the game counts each |
| SESS-101 | a gamepad nobody remembers | a gamepad's button in a test, `dm stop`, `play -x`, the same in the next test | the game gets the button both times |
| SESS-006 | cost | `perf scene`, `assets`, `network` | the busy remote by name |
| SESS-007 | queries | classes, values, parts of values, parents, `or`; `--count-by` | exactly those instances |
| SESS-008 | input of a device | a phone, a tablet and a console, a key and a picture on each | touch or a gamepad alone from the game's first line on; the key arrives; the picture has the whole screen |
| SESS-009 | a place without a window | a second `so`, an undo, `fps`, `audio` | one Studio; no history; never held back or heard |
| SESS-010 | an engine that ends | the process ended after unsaved changes, then a command; ended while one runs in a test | the place open again, the answer, that it ended and what became of its changes; the running one says so at once |
| SESS-011 | many players without a window | `play -s -p 10`, `play -x` | each on a client of its own; all of them gone |
| SESS-012 | a place nobody uses | a program asked for 20 s instead of 30 minutes, a wait, `so --headless`; then 30 s under `l -t 3000` and under `l --detach`; 115 s of Live Sync with a program asked for 100 (not on Windows) | closed by itself; the unsaved change back, and told; open under all three |
| SESS-013 | a process of a test that ends | `play -s -p 2`, then a player and the server ended from outside | `play -x` ends the rest; the log names that process alone; the next test starts |
| SESS-014 | a place closed during its test | `sx --terminate` with a game that works in `BindToClose`, and with one that stands still | the game gets its time; the other one holds nothing up |
| SESS-015 | graphics levels that are lent | a picture, two films, a test and a phone beside Studio's own level | that level meanwhile, the own one after it |
| SESS-016 | a place saved during its test | `save` in each kind of test | the changes of Edit in the file, nothing of the test, which goes on |
| SESS-017 | a place another background process has | `--daemon NAME so` | it names the one that has it, and opens the place once that one is gone |
| SESS-018 | an opening cut short | `so` ended after 0.2 to 1.3 s, then the next command | an answer soon, one Studio |
| SESS-019 | trails of hundredths of a second | `rs` and `re` of such a game, twice | both films; the test lives on |
| SESS-020 | the first moment of a test | a click into a box, text, a click in the last corner, pictures | each arrives once; the picture as large as the view or as asked for |
| SESS-021 | an engine that ends at work | ended under Live Sync and in a push of 1,500 files | the files' changes of that time in Studio |
| SESS-022 | a chat that ends | `so` in a session of its own that is ended (not on Windows) | the same Studio answers |
| SESS-601 | a gamepad over several commands | `inp kd ButtonA`, a trigger and a stick beside a key, a list that fails, `--profile`, another Play | down until the list fails, then all up; times; nothing down in the next Play |
| SESS-602 | a minimized Studio on Linux | with a window: minimized before `sc --studio` and `rs --studio`, another window in front | both show the game; the other window keeps the focus |
| SESS-603 | a film as Studio's window grows | with a window on Windows and Linux: 1000x700, then 1700x1000 during `rs --studio` | it goes on, and shows the 3D view before and after |
| SESS-604 | an edit inside a package | a place with a package of Roblox in ServerStorage, `prop` of its part twice | both reach Studio; the first names the package as changed; its link stays |
