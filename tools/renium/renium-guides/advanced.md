# Studio windows and places

## Open Studio

```powershell
rbx so Place.rbxl                  # or PLACE_ID or UNIVERSE_ID:PLACE_ID
rbx ro                             # the place this project belongs to; --check only says which
```

- Commands that need Studio open the project's one known place by themselves, so you rarely need these. Commands that edit files never do: they report that nothing was pushed. With no known place, or several, name one.
- Open Studio only this way. Renium starts it in the background; a double-click, `Start-Process` or a `roblox-studio:` link takes the focus from the user. Keep windows restored, not minimized.
- Both return once the place is connected, after 120 s at most; `--no-wait` returns after the launch. They reuse a Studio that has the place open.
- Other open places belong to other work: do not read or change them. If the project has no place of its own, a plain `ro`, `sx` or `lon` takes the one open Studio and records it as the project's.
- On macOS a permission prompt can stop the launch. Renium quotes it. Only the user may answer it, so tell them. Finding a window by its title also needs the Accessibility permission for the app that runs Renium, over SSH `sshd-keygen-wrapper`.
- On Linux Studio runs through Vinegar. The first `rbx so` also downloads Wine and Studio and brings the plugin, which takes a minute or two. Then the user signs in to Studio.

## Renium Studio, with and without a window

Renium Studio is Studio's own engine with another window, on Windows and Linux. [Rodium](https://github.com/Superwheat/rodium), once called Headless Studio, is that engine without a window, on a Mac too. Neither comes with Renium. Commands work on both as on Roblox Studio.

```powershell
rbx cfg set studioProgram renium              # open places in Renium Studio; `roblox` for Roblox Studio
rbx so Place.rbxl --headless                  # in Rodium; also on ro, play -s and test
rbx cfg set studioHeadless true               # always for this project; --scope user for every place
rbx so Place.rbxl --headless=false            # with a window again
```

- Without `studioProgram` places open in Roblox Studio, or in Renium Studio where a double-click on a place file opens it there or no other Studio is installed. It also takes the path of Renium Studio's program where that is not installed in its usual folder.
- Its window opens behind the others and takes no focus. Pictures, input and recordings also work while it is covered or minimized. In a one-player test a picture shows the side that the window shows.

Without a window:

- It takes a fraction of the memory, shows nothing on the screen, and commands work on it as on Studio. Where no Studio is installed, Renium takes it by itself.
- A command that opens the place by itself opens it in the Studio it was open in last, with or without a window.
- It draws only for a picture and [while `perf` measures](performance.md). The first `sc` takes a few seconds, and a picture shows what the player sees, 1920x1080 without `--size`.
- Nobody hears it, and recordings have its sound all the same. `achievedFps` tells how many frames a second the computer drew for them: without a graphics card that can be fewer than 15.
- After 30 minutes without a command it closes. Changes that were not saved come back with the next `so --headless`; of a published place it names the copy they are in.
- It keeps no undo history, so `ChangeHistoryService:Undo()` takes nothing back. `rbx rev` takes back pushes as always, and `rbx ps -s SERVICE --replace-studio` puts a service in Studio back to what the files have.
- Commands of Studio's window (its menus, layout, its own MCP server, publishing with Studio's login) say that there is none.
- The further Studios of [`rbx turn --copy`](links.md) open without a window where the project's has none. `rbx cfg set studioHeadlessTurns true` opens them so beside a Studio with a window too, and more of them fit. `rbx perf` measures no frames there: `rbx turn NAME 5 WHY --copy --window` waits for one with a window.
- It installs without administrator rights, and `rbx` finds it there, beside `rbx`, in `renium-engine` or on the PATH; `rbx cfg set studioHeadlessProgram PATH` names another place.
- The user signs in once with `rodium --sign-in` in a terminal, best through the browser: a code can sign the account out on other computers. On Windows and Linux a sign-in of Renium Studio serves as well.
- Its first start fetches Roblox Studio where no installed one fits, which takes a few minutes.

## An agent in a container or on another computer

Renium drives Studio only from the computer and the account Studio runs in. Let the agent start its MCP server there over SSH, with a key that asks nothing. Commands and pictures come through as usual:

```json
{"mcpServers": {"renium": {"command": "ssh", "args": ["-T", "USER@HOST", "cd /path/to/game && ~/.local/share/renium/renium mcp"]}}}
```

- `rbx mcp --install` prints the path of the program on that computer as `command`.
- Out of Docker on Linux the computer is `host.docker.internal` when the container was started with `--add-host host.docker.internal:host-gateway`.
- Renium inside a container that has the project folder edits, checks and builds files. Start the container with `--user $(id -u):$(id -g) -e HOME=/tmp`, or what it writes belongs to root.

## Studio is busy, frozen or not connected

- `rbx status` shows connection, Play state, `busy` (the command that holds the window) and in `diagnosis.verdict` why nothing connects.
- `l`, `co`, `sc` and `ui` wait 20 s for their turn, `-w 60` longer. For `play -s`, `test` and direct edits `-w` also waits for the end of a Play that another session runs, in the order of asking. `rbx turn` shows whose turn it is when agents share this Studio ([links](links.md)).
- When Studio answers nothing, `rbx status -w 60` waits until it does. `rbx sx --terminate` closes a frozen or busy one at once, and its unsaved work is lost. Where Wine hangs (Linux, the answer says so), close every Studio with `rbx sx --pid PID --terminate`; `rbx so` then starts Wine anew.
- If a command that changes something loses its answer, look at the state before you repeat it.
- `rbx dm status` lists what the Renium daemon does and which requests wait.
- Renium answers the Auto-Recovery and Lighting Migration dialogs itself. Of any other window the command that waits tells in a line with `[window]`: what Studio asks, and the answers. `rbx sp ANSWER` gives one while that command still runs, over MCP in a call of its own; then go on with `more`. Permissions, publishing and saving are for the user to decide, and what only a person can answer you tell the user.

## Close Studio

`rbx sx --save` saves a local place file and closes it, `rbx sx --terminate` closes without saving; add `--pid PID` for one of several. A published place has no file: `rbx sx` closes it without saving, and `rbx sx --save` leaves it open while Roblox does not have all its edits. `rbx pl` first brings them into the project files. To save and go on working use `rbx save`.

Do not call `PluginManager:ExportPlace`, which opens a dialog. `rbx pl` and `rbx bep` write files.

## Several places in one project

```powershell
rbx pa 123456 "Lobby" --game-id 654321 --alias lobby     # 0 for a place that is not published yet
rbx pn 123456 lobby                                      # a place's id later, or its new alias
rbx po 123456 789012                                     # order, by published ids
rbx --place lobby ps
```

- The first `pa` moves the project's files into `places/ALIAS/` and lists them in `moved`. That place has no id until `pn` gives it one, unless it was open in Studio. A folder that exists at `places/ALIAS` is taken as it is.
- `--place` takes an alias, a place id, a place file or the title of the window (not `game.Name`). A path that holds the place, such as `places/lobby/src/Main.luau`, needs none.
- When several Studios are open, bind a project of one place once with `rbx cfg set place GAME_ID:PLACE_ID`.

## Mute Studio audio

```powershell
rbx audio auto --global     # mute every Studio window while it is in the background
rbx audio mute              # this Studio only: mute, unmute, auto, off, status
```

The user chose what is muted, so change it only when they ask. Recordings have the sound while Renium mutes Studio.

`off` ends Renium's control, `unmute` also lifts a mute from before. `--global` covers present and future windows until `rbx audio off --global`; without it the mode lasts until that Studio closes. `--player 1` is a separate test client, `--pid PID` a certain Studio. Sounds in the place and the system mixer stay as they are. On macOS `audio status --global` lists the windows that have to be reopened first. `rbx cfg set studioAudioMode auto --scope user` is the same setting.

## Update Renium

`rbx upd apply` installs a new version when no Play is running. It ends once the new version is in place, and commands given meanwhile wait for it. Renium also updates itself while it is idle (`rbx upd auto off` stops that). A Studio that stays open runs the old plugin until it is restarted; pull, push, Play and `rbx save` still work there. When a reply says to restart Studio, do it yourself once no Play is running: `rbx sx --save`, then `rbx ro`. Read the guides again when the version at their top has changed.
