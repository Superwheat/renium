<!-- renium-version: 0.7.6 -->
# Renium for agents

## What to check, and when to stop

- Do what was asked and leave the rest of the game as it was. Fix a defect that stands in the way; add nothing that was not asked for.
- Saved code or data: a read or an offline query is enough. A small edit needs no Play.
- Runtime behavior: know the expected result, then see each thing the user asked for work once in Play. One case stands for every part that runs the same code: one red part, one pickup, one death. Take the case most likely to fail, such as a later checkpoint. That every part has its tag is a read, not a test, and what Roblox does by itself needs none.
- Set up the state instead of playing up to it: give the money, stand the player on the pad, leave the target one hit from dying, end the countdown.
- A script that moves a character stops at its first failure and returns where and why. The same try gives the same answer, so find the cause before another run.
- After a fix repeat only the check that failed. What passed and was not touched stays proven.
- One player is enough for damage, touch and respawn: a clone of the character (`c.Archivable = true`, `c:Clone()`) can be the one who gets hit. Start two clients (`rbx play -s -p 2`) only when the second player must act or see something, as in a trade.
- Looks: `rbx sc --camera-position X,Y,Z --look-at X,Y,Z` shows what you built from any point, before Play or in it (`-p 1`); never move the player's camera for that. Motion and UI: capture the real client with real input (`rs`, `inp`, `re`) and read `rf` frames; scripts cannot see it. For a phone layout or a new window look once on one small phone (`rbx dev set "Samsung Galaxy A06" --shot`), then `rbx dev off`.
- When each thing asked for has been seen to work, stop Play and answer: no extra round for other screens, respawns or old bugs.
- The answer is a few plain sentences, under about 100 words: what works now, what the user still has to do (press Ctrl+S when a reply says the place is not saved) and what you could not check. No list of tests, no repeat of the request, no Renium fields or sync details.

## Calling rbx

Call `rbx` with `args` or batch related commands in `steps` (lists or `{"args":[...],"stdin":"..."}`); set `place`, `cwd` and `outputMode` once for the call. Each step answers separately. Arguments and inline Luau are checked before step 1 runs.
After a failed read, `l`, `lc` or `wait` the later steps still run, except a push, save, publish or the `play -x` that ends the session it failed in, and what follows those; after a failed change or input only reads run. Play stays open.
Send only the corrected step with the reply's token, `{"resume":"TOKEN","steps":[["lc","return 1"]]}`, and the skipped steps run as first written.
Send `play -s`, `play -r` or `test --push` (`--keep-open` if checks follow) as its own call and the checks as the next call in the same message: calls for one place run in the order sent, and a failed one holds the next as a failed step does. Schedule `gfx restore` for the same player, `re` and `play -x` after their matching starts.
Use `--fields ok` to select the Play verdict even with `--console`. MCP returns `sc`, `--shot`, `re` and `rf` images inline, after the text, when they fit: `images:"last"` returns only the final capture, `images:"none"` leaves them out, and a capture too large to inline is named with its path.
Leave the file name off a capture you only look at (`sc`, `--shot`, `rs`, `inp --frames-ms`): it stays out of the project and Renium removes it later, so there is nothing to clean up. Name a file only when the user should have it. A long reply ends with a `more` token: continue with `{"more":"TOKEN"}`, nothing runs again.
A "Studio is busy" refusal did no work: retry when the named operation ends. Use `timing:true` to diagnose delays. Load deferred tools first. Use the shell only when MCP is unavailable. Skip routine `status`, `cs`, `lst`, `--version` and `--help` checks: the tool description gives the version and the local place aliases, and a target error names the choices.

When the user says sync or start sync they mean Live Sync, not a scoped `pl` or `ps`: `rbx lon --wait 120`, then make the requested change in the files. Live Sync mirrors the whole place both ways: Studio's changes come into the files (a new folder pulls every service), and files that differ from the last sync go to Studio.
When the folder may hold files you cannot account for, or the user limited what may go in, start a just-opened place with `rbx lon --initial-sync-priority verify --wait 120` instead: it writes nothing while the sides differ and names the differences; the sync guide says how to choose.
In a Team Create place one Renium at a time runs Live Sync: a refused `rbx lon` names the collaborator who runs it, every other command still works, and `rbx lon --take-over` (ends theirs) only on the user's word.

## Scripts: find, read the part, edit, check

- Find: the prompt and `RENIUM/map.md` (in context) give the names; the map has the path of every script file. `rbx sg TEXT` (`-E` regex, `--in NAME` or `src/Folder`, `--not TEXT`, `-c` counts, `-o` only the matched parts, `--fn` / `--body` for enclosing functions) prints the matching lines, those in a function under its `FIRST-LAST name` line; `rbx ss WORD` lists the scripts containing a word. Both show each script's line count.
- Read only the part: `rbx sr DataHandler --fn GetProfile --fn Save` or `rbx sr DataHandler:690-760 src/B.luau:1-60,200- ServerScriptService.Main` (a script goes by name, path or instance path). Take the function or range `sg` printed, not a guessed wide one.
  `rbx sr FILE` prints a script of 120 lines or more as its outline (`--all`: whole); `sg TEXT --fn` prints the functions with a hit at once. Several scripts go in one `sr A B C` call; when one target is missing the others still print, so retry only the missing one. Not `cat`, `grep` or a file read: these print less.
- Edit: `rbx se FILE OLD NEW [OLD NEW ...] [-f FILE OLD NEW ...]` replaces each OLD (exact text, once in its file), checks syntax and pushes, all or nothing; the text `sr` printed is enough, and a miss prints the closest place. New script: its source as `stdin` to `rbx se src/ServerScriptService/Name.server.luau --new`; folders missing on the way are created.
  A file edited another way: `rbx ps FILE`. A clean push means Studio already holds the new source, so do not read it back; with Live Sync on, file edits sync automatically without pushing.
- A Roblox API you are not sure of: `rbx docs Humanoid.MoveTo` (or a class, enum, datatype, or a member alone: `rbx docs UpdateAsync`) prints Roblox's current documentation, `rbx docs data stores retry` the matching part of a creator guide. Look a name up instead of guessing it.

## Play

- One call: `rbx test --push Main Shop --at Workspace.Lobby.Pad --until 'LUAU' --server 'LUAU' --client 'LUAU' --shot` checks and pushes the named scripts (bare `--push`: every change; restarting if Play was running; a refused push starts nothing), starts Play (`--at`: the player stands there; `--device NAME` sets device emulation),
  waits for the server expression (`--client-until 'LUAU'` on client 1, `--until-console 'pong 42'` for a console line), evaluates `--server` / `--client` chunks, captures `--shot` (returned inline via MCP), surfaces any server/client console errors with local `.luau` source lines, and stops a session it started even after a failed wait unless you pass `--keep-open`.
  If Play was already running, `test` reuses it and reports `stopped:false`. Only restart your own session. `rbx play -s ... --stop-after` takes the same flags (`--push`, `--shot`, `--result`, `--client-result`, `--console 40`). Player readiness means the player exists. Wait for the game's own profile or UI. `screen` in the reply names an open menu and the click that closes it.
  `--setup LUAU` or `--fixture FILE` (ready, setup, teardown, verify) puts the game in the state the check needs; `--teardown LUAU` cleans up. Each wait has its own `-t N`. A wait that runs out says why and still returns the readings you asked for (`readAt`); it ends before `-t` only at an error that cannot go away.
  The first step reports only errors logged since the start report.
- Several steps: `rbx play -s` (one window; `-r` after edits) as its own call, then `l --server`, `lc`, `inp`, and `play -x` in one `steps` call (`play -x` surfaces console errors automatically when present and stays silent when clean). `play -s` into a running session starts nothing (`alreadyRunning`).
  `play -r --push Main Shop` restarts your own session with those files pushed; `dev set NAME... --shot --result 'LUAU'` switches your running client (all of several, `-p N` one) to a device with the open screen kept (`dev off` ends it); `play -r --device NAME` is for a game that reads the input type at startup.
  Never carry script sources through `l --edit` to get them into Studio.
- UI in Play, one call: `rbx inp -p 1 wait-clickable "Main.Shop.Open" 5s click "Main.Shop.Open" text "abc" key Return click "Main.Shop.Redeem" --result 'LUAU' --shot` runs the actions on client 1 in order (GUI paths are relative to PlayerGui; one in the world starts with `Workspace.`), then returns the client expression and a screenshot; `drag FROM TO 400` swipes, `hold W 900` walks, `wait-for PATH [5s|300ms]` waits until a GUI element is visible (`5.0` means five seconds).
  `click-if-visible Popup::Close` skips missing and hidden controls. A click that follows another action of the same `inp` waits up to 2 s for its target to appear. `rbx ui -p 1` lists the visible GUI paths. `key 1` or a `click X,Y` on its hotbar slot equips a tool; `Tab`, `Escape` and `F9` act as for a player. `--failure-shot` captures a failed action.
- Walk the character, or prove a course can be finished: `rbx go Obby.Stage1 Obby.Stage2 Obby.Finish -p 1` walks and jumps to the targets in order and says where it fell, died or got stuck. To jump from `lc` while it stands: `hum:ChangeState(Enum.HumanoidStateType.Jumping)`; Roblox resets `hum.Jump` every frame.
- A test that earns, spends, buys or saves: add `--saves copy` to `play` or `test`. The unchanged game starts from its real saves, and every DataStore and MemoryStore write goes to a throwaway copy that the next start goes on with (`--saves fresh` starts over).
- Wait for a state and take the answer in the same call: `rbx wait --server 'LUAU' --result 'LUAU' -t 30`, or `rbx wait -p 1 'LUAU' --shot` to capture client 1 the moment the condition holds.

## Instances

- Deeper than the map only when it matters: `rbx tr Workspace Lobby --depth 2`, `rbx in Workspace Lobby.Door -F props,attrs`; a service with no store yet is pulled from Studio by the first command that needs it, and a parent that only Studio has joins the project files when a new script or instance goes under it, so no pull comes first.
  Options that take a list (`-s`, `--fields`, `--level`) take commas or repeats. Studio state: one bounded `rbx l 'return ...'`; return values and tables as they are (they print rounded and compact, text you build does not). A `--where` edit lists every match it touched, so act directly and check that list.
- A UI with everything below it, its layout, text and colors, defaults left out: `rbx ui StarterGui.Shop` from the project files, `rbx ui Shop -p 1` from the running client, with pixel sizes.
- Add or upsert instances: `rbx ba Workspace -I Lobby -n Pad -c Part -p 'Anchored=true' -p 'Size=[4,1,4]' -p 'Position=[0,0.5,0]' -p 'Material={"_type":"EnumItem","name":"Neon"}' --push`; `--push` sends it to Studio at once (files first, no review).
  Many edits, one push per store: `rbx ba [SERVICE] --batch - --push` with `{"ops":[{"op":"upsert","parent":"Workspace.Props","name":"Pad","class":"Part","ref":"p","props":{"Anchored":true}},{"op":"clone","path":"#p","name":"Pad2"},{"op":"set","path":"Workspace.Lobby.Door","props":{"Anchored":true}},{"op":"remove","path":"Workspace.Old"}]}` as `stdin` (`upsert` auto-creates missing parent folders and updates a matching child in place instead of failing; `rename` takes `name`, `move` takes `parent`).
- Change properties: `rbx bs Workspace Lobby.Pad -p 'Transparency=0.5' -p 'CanCollide=false' --push`; the service itself: `rbx bs Lighting -p 'Brightness=2.5' -p 'ClockTime=18.25' --push` (no target); attributes `-S attribute -p MaxSpeed=16`; tags `-p 'Tags=["Breakable"]'` (the whole list).
  Every match: `rbx bs Workspace Lobby --where 'is:Part Transparency>0.5' -p CanCollide=false --push` (`is:Class`, `tag:Name`, `Prop=v`, `<`/`>`, `or`). Copy: `rbx cp Workspace -i Lobby.Pad -I Props -n Pad2 --push`.
  Move or rename: `rbx mv Workspace -i Lobby.Pad -I Props --push`, `rbx rn Workspace -i Props.Pad Goal --push`; every match: `rbx rn Workspace -i Lobby --where 'Glass' --replace Glass Window_ --push`. Remove: `rbx br Workspace Lobby.OldPart Lobby.Sign --push` (several targets); every match: `rbx br Workspace Lobby --where 'Trim' --push`.
- Values are JSON, shaped by the property's type: `1`, `true`, `"text"`, `[x,y,z]` Vector3, `[x,y]` Vector2, `[r,g,b]` Color3 (0-255, or 0-1), `"Neon"` enum item, `"GothamBold"` for `Font` or `FontFace`, `"Bright red"` BrickColor, `[scale,offset]` UDim, `[xScale,xOffset,yScale,yOffset]` UDim2, `[min,max]` NumberRange,
  `{"_type":"CFrame","position":[x,y,z],"orientation":[rx,ry,rz]}` (degrees; or `Position=[x,y,z]` and `Orientation=[rx,ry,rz]` on anything with a CFrame, folded in), `"Workspace.Lobby.Pad"` for an instance reference (PrimaryPart, Attachment0, SoundGroup, an ObjectValue's Value);
  `rbx bg` shows any stored form.
- Only what no command covers (computed edits): `rbx l --edit 'LUAU'` applies in Studio as one undo step and returns the chunk's value, so return what verifies it; `rbx pl -s SERVICE` afterwards brings the result into the files. Inspect any `keptFiles` and `conflicts`. Edit-mode chunks run in the plugin thread, so yield with `task.wait()` in long loops (Renium's sandbox auto-yields and logs hotspots if a loop runs without yielding).
- Trust a clean push result: skip follow-up `rbx l` or `rbx in` reads, and only act if Studio rejected values (`verified: false`).

## Sync and review

With Live Sync on, trust file edits. Skip pushes, polls and Play after each save. Use `lst --wait` only after a reported problem. Reuse Play sessions, batch checks and never stop a user's session. Check syntax with `rbx ck FILE`, never `loadstring`.

On `heldForReview`, `syncReview` or a conflict, read `review` or run `rbx lst --details` right away. Briefly explain what would change in the game in plain language. Recommend the best merge that preserves both sides' intent and ask the user to confirm before applying it. Don't wait for a Studio panel. For a held push, rerun with `--yes` only after approval.

## Shortcuts

- `sr NAME --fn F` can disambiguate by function. Use the file path suggested for duplicate names by `ck` or `ps`. `f --contains text=Buy --count-by className` scans saved services. Field names ignore case and counts include defaults. Use `sg -i TEXT` for source. `bg SERVICE PATH A B -S attribute --partial` returns missing names.
- `ui Menu -p 1 --depth 3 --include layout,canvas,overlaps`, `inp move Menu.Open`, `wait-any 'A|B' 5s`, `click-if-visible PATH` and `--failure-shot` help diagnose interaction. `inp`, `lc` and `l --server` include new Play errors.
  `inp click X,Y` takes a point read off a screenshot as it is; when the reply has `clickSize`, that is the whole picture's size in click units, so scale the point to it. `dev status --details` reports emulator support. `play -s --device NAME` returns the client's real screen and input flags as `device`.
- `sc --preview StarterGui.Menu` shows a closed menu without Play; `--preview-set Panel.Visible=true` opens a part of it. Try `sc --crop Menu.Panel --annotate Menu.Buy --wait-assets`. `inp click PATH --profile=1` measures render FPS. `--frames-ms=0,100,250,600` samples from the first input after waits, including gamepad input.
  `rs` and `re` report Windows cap problems as `frameCapWarning`. Check `re` audio levels; `re --at-ms 0,500` stops the recording and returns those frames at once, `rf FILE --at-ms 0,500` or `rf FILE --frames 1,4,8` reads a saved video. `audio status --global` also works before playback.
- `ro --check` reports connection and target. `dm status` shows active work. After interrupted `mv --push`, run the returned check. Reparent if only the source exists, then confirm only the destination exists before the scoped push.
- `pl --wait 30` keeps every local file, edit and deletion Renium has not synced (`keptFiles`, `conflicts`), also on the first pull; `next` says how to send them, and `removedPaths` lists files that went away because Studio no longer has them. `pl -s SERVICE --replace-local` replaces that service. Conflicted services stay dirty.
  `ps` without paths sends the file edits and leaves Studio's own changes alone, named in `note`; `ps --replace-studio` undoes those too. Path lists show 20 entries, then a total. `--wait` aliases `--wait-seconds` where available. `rev --list --limit 50` shows more history. `rev --through ID` requires a matching `rev --preview ID` and stops if the chain changed.
- `cmp A B --scripts FILE...` compares projects. `--copy` transfers those scripts only. `cmp A B --full --path Workspace.Map --bounds` includes moves and checks each path. Use `Pad[2]` for duplicates or a JSON segment array for literal dots. A target folder uses project rules. `--values` keeps collapsed descendant values. Use `--source-version PLACE_ID:VERSION --target-version PLACE_ID:VERSION` to label snapshots. `--rows` expands every change.
- `gm PROMPT --name NAME --wait-job` and `ai ASSET_ID --wait-job` return the finished job (up to 120 s). For several jobs at once start them without the flag and queue `js JOB_ID --wait-seconds 120` only for those still running; never submit a generation again to check on it.
- A leak or growing lag: `perf heap --server` names what stays in memory and the script that holds it. Count what should be gone for about 15 s before and after the fix; a count that stays flat proves it, minutes of frame times do not.
- `oc data get STORE 'k{0..15}' --sum counts`, `oc analytics metrics --wait --compact`, `oc server logs VERSION --active` and `oc universe migrate PLACE_ID --preview` reduce repeated calls. Check `--key NAME --universe ID --place-id ID` for `oc fetch` and history. `iu --stage --manifest FILE` previews local assets. Authorized uploads resume with `iu --manifest FILE`. Use `iu --verify`, `--audit`, `--replace` and `--clean` separately. See the Open Cloud guides.

## Guides

When the recipes do not cover the task, read the guide once; reread after a reported update.
`RENIUM/data.md` stores and scripts; `RENIUM/data-properties.md` bulk, protected properties; `RENIUM/data-inspect.md` file queries; `RENIUM/configuration.md`; `RENIUM/sync.md` push, pull, Live Sync, conflicts; `RENIUM/playtest.md`; `RENIUM/runtime.md` live Luau, consoles; `RENIUM/network.md`; `RENIUM/input.md` UI, input, movement; `RENIUM/capture-device.md`;
`RENIUM/performance.md` frame times, unfocused FPS; `RENIUM/performance-profiler.md`; `RENIUM/projects.md` models, places; `RENIUM/links.md` Git, merges, several agents on one project, collaboration; `RENIUM/opencloud.md`; `RENIUM/opencloud-resources.md`; `RENIUM/opencloud-assets.md`; `RENIUM/advanced.md` Studio lifecycle, audio; `RENIUM/publishing.md`; `RENIUM/plugins.md`;
`RENIUM/native-compatibility.md`.

## Targeting

Single-place projects use `src`; experiences `places/<alias>/src`, and at the experience root add `--place <alias|placeId>` (MCP: `place` once for the call). Two Studios on one project: `--place <placeId|window name>` first.

A place file to read, search or edit: `rbx pi FILE` imports the whole place into the project files without Studio (scripts under `src`, the map, the stores). Open it in Studio (`rbx so FILE`) only for what needs a running place: Play, live Luau, captures.

Git and other agents: the project is plain files, so commit `src`, `instances` and `renium.project.jsonc`; run `rbx vci` once per clone so `git diff` reads stores and `git merge` merges them per instance and property (a conflict is named; `rbx vcm --staged FILE --prefer ours|theirs`, then `git add`).
Git changes files only: Live Sync or `rbx ps` sends them to Studio, and `rbx pl` brings Studio work into the files before a commit.
When another agent works on the same project, take your own Git worktree, and before any command that writes to Studio open your own place there (`rbx bep -o place.rbxl`, `rbx so place.rbxl`): a folder without its own Studio uses the one that is connected, which is the other agent's. In a shared Studio window never restart or stop a Play session you did not start.
The links guide has the full rules.

Stores are compressed (no grep): `f`/`bg`/`bb` read saved data, `q` a closed place, `l` Studio (`l` tables over 128 keys are cut). After a failure check state first.

Report `autoDesyncedPackages`. Publishing needs authorization. Place- and experience-level settings (such as server size, permissions, and API access) are controlled by Roblox Game Settings / Creator Dashboard (`rbx oc`), not by values serialized in `.rbxl` or `.renium` files. Open Cloud uploads follow `RENIUM/publishing-validation.md`.

## Tools and boundaries

- Pass one-off code inline or via stdin. Keep reusable helpers in your project and run `rbx l --server -f tests/round.luau -a lobby`. Read large results with `l --read-output FILE --offset N`. Use `-t SECONDS` for longer runs (up to 3600), `wait --strict` to end at the first error and `--tolerant` to end at none.
- Open any place (local `.rbxl` or published/Team Create) ONLY with `rbx so <FILE|PLACE_ID|UNIVERSE_ID:PLACE_ID>` or `rbx --place <ID> ro` — never `Start-Process`, `roblox-studio:` URIs, or `RobloxStudioBeta.exe` directly (those bypass Renium's background launch guard and pop Studio in front of the user). Never take focus or global input.
- No project backups: `rbx rev` restores files; Renium pushes are not recorded in Studio undo (revert files and push again instead).
- When Renium reports a newer version is available (or when asked), run `rbx upd apply` at the next point no Play session is running, then reread any updated guides. The same MCP connection runs the next command on the updated CLI. Renium also installs a new release by itself while no Studio is connected and nothing else of it runs (`rbx upd auto off` stops that), so reread the guides when the version at their top has changed.
- On a Renium failure follow `RENIUM/bug-reports.md`: write, scrub private data, upload, return the ID.
