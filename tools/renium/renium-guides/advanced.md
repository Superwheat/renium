# Studio lifecycle and place management

```powershell
rbx status
rbx ro
rbx ro fixtures/Place.rbxl
rbx sx --save
rbx sx --terminate
rbx sx --pid PID --terminate
rbx pa <PLACE_ID> "Place Name" --game-id <GAME_ID> --alias main
rbx pn <PLACE_ID> lobby
rbx po <PLACE_ID> <OTHER_PLACE_ID>
```

Use `sx --pid PID --save` for a connected local place. `sx --pid PID --terminate` also works if Studio stopped answering and discards unsaved work. Use it only when that is intended for this Studio.

`status` reads connection/play state. `ro` opens its FILE or `[UNIVERSE_ID:]PLACE_ID`, else the `--place` or remembered place; `--check` says which and starts no daemon. An open or starting matching place is reused.
Opening a place that is not the project's, by id or `--place`, records nothing; but in a project without a place of its own a later plain `ro`, `sx` or `lon` adopts the one open Studio and records it. `so` opens an id only when given one. Other open places belong to other work; never read or change them.
With several places open, bind a single-place project once: `rbx cfg set place GAME_ID:PLACE_ID`.

Open Studio (local `.rbxl` or published/Team Create place) ONLY with `rbx so <FILE|PLACE_ID|UNIVERSE_ID:PLACE_ID>` or `rbx --place <ID> ro`. Renium starts it behind your windows without activation and blocks Studio's own foreground and focus calls while it loads and later (dialogs, Play windows), until the user selects it.
A Studio started any other way (`Start-Process`, `roblox-studio:` URIs, `Popen`, a double-click) bypasses Renium's background launch guard and takes the foreground from the user; Renium cannot protect it. Keep the windows that matter restored, never minimized (capture guide).

`so` and `ro` return once the place is connected (120 s, or `-w` when larger; `--no-wait` returns after the launch), and a repeated `so FILE` reuses the Studio that has the place file open. On macOS a system prompt can hold the launch ("RobloxStudio would like to access files in your Documents folder", asked again after each Studio update).
Renium quotes the prompt, and `so` fails about 20 s after Studio asked for its place instead of waiting; a prompt it cannot read is only reported as being on screen. Only the user may answer it: tell them, never click it yourself.
On Linux Renium opens Studio through Vinegar, which runs it in Wine: `vinegar` on PATH, else the Flatpak `org.vinegarhq.Vinegar`. After Studio ran there once, the next `rbx` command installs the plugin. `sx --save` needs Windows or macOS; on Linux save in Studio, then `sx --terminate`.
Commands find their Studio by themselves: while one is starting they wait for it as long as `ro` does, and when none has the project's one known place open, a command that can do nothing without one (`l`, `wait`, `play -s`, `test`, `ps`, `pl`, `lon`, `sc`, `dev NAME`, direct edits) opens it in the background first and says so, with the pushed files it had to send again because the place was not saved. Edits of the files never do: the change is written and reported as not pushed. `status`, `co`, `cs`, `play -x`, and commands for a Play client or server answer at once which place is not open. With no known place, or several, they answer at once with the choices.
`l`, `co`, `sc` and `ui` wait 20 s for a busy Studio and then name the command that holds it, which `status` and `cs` show as `busy`. `-w SECONDS` above 8 waits for the turn instead; for `play -s`, `test` and direct edits that includes the end of a Play another session is running. A Studio that answers nothing, frozen or blocked by code that never yields, is reported as such: `rbx status -w 60` waits until it answers, `rbx sx --pid PID --terminate` closes it without saving.

`--place DTE` matches the Studio window name, not `game.Name` (often `Place1`). `--place ..\Place.rbxl` names a place file, read from the current folder. Use a place ID or configured alias if the window title is unavailable. A name that is no place of the project and no open window is refused with the ones there are. Duplicate window names require an unambiguous target. A project opened with `rbx so FILE` keeps selecting that Studio while others are open.

Renium dismisses Auto-Recovery with **Ignore** (preserving recovery files) and Lighting Technology Migration with **Continue**. On macOS, it also dismisses the known `BulkPluginAssetDetailsFetcher::sendRequest()` HTTP 500 startup alert with **OK**. Other dialogs still require their normal decision. On macOS, this and window-name targeting require Accessibility permission for the app launching Renium (for SSH, `sshd-keygen-wrapper`/Remote Login).

`sx` closes the target. Local files require `--save` or `--terminate`; termination discards unsaved work. A published place closes without saving; Studio edits not yet saved to Roblox then exist only in the project files.

Launch or close Studio only when needed. Don't call `PluginManager:ExportPlace`: it opens a modal save panel on macOS. Use Renium's pull/export commands.

The first `pa` of a project moves its files, with what they map and link, into `places/<alias>/` and lists them under `moved`; from then on name that place with `--place`. A path that holds the place needs none: `rbx sr places/lobby/src/ServerScriptService/Main.server.luau`.
That moved game has no id until `rbx pn PLACE_ID ALIAS` gives it one, unless its published place was open in Studio. `pn` also renames a place that has its id.
Place order uses published IDs. `pa`, `pn`, and `po` invalidate old bindings automatically.
Ambiguous targeting returns candidates. Transient reads retry automatically; after a lost mutation response, inspect the affected state before repeating it.

## Studio audio

`rbx audio mute` silences the selected Studio process; `unmute` explicitly unmutes
it. `rbx audio auto` mutes while another application or Studio window is focused
and always unmutes that window when you return, including a mute inherited from
an older session. `rbx audio off` releases Renium's suppression and stops
automatic control. `rbx audio status` reads the mode,
focus and output-session counts. Use `--player 1` for a separate test client or
`--pid PID` for an exact local Studio process. Other Studio processes are untouched.

Add `--global` for a persistent user-wide mode covering existing and newly opened
Studio windows, without a project or connection: `rbx audio auto --global`.
Read it with `rbx audio status --global`; `off --global` or `unmute --global`
disables it and releases Renium's suppression, preserving other manual mutes. Explicit
window commands override it until the next global change. The setting resumes
when Renium starts; it also keeps watching when all Studio windows are closed.
The same setting is **Renium: Studio Audio Mode** in editor User Settings, or
`rbx cfg set studioAudioMode auto --scope user` (`off`, `auto`, `mute`).
Settings and menu/CLI changes stay synchronized; project overrides are rejected.

Default: off. Without `--global`, control lasts until that Studio process closes,
including across daemon reconnects. No Sound objects or saved volume
levels are edited. Windows silences audio buffers inside the selected process;
it does not use the persistent Windows mixer mute for suppression. Focused Auto
and explicit `unmute` also clear an earlier Windows mute on that Studio session.
Suppression expires if its controller disappears. The editor offers **Renium: Studio Audio**. macOS requires
Studio opened with the matching Renium helper; global status lists any window
that needs reopening rather than reopening it automatically. Unsupported aggregate/virtual
output devices report an error instead of muting the system output.

## Updates

When Renium reports a newer version is available (or when asked), run `rbx upd apply` at the next point no Play session is running, then reread any updated guides. The same MCP connection runs the next command on the updated CLI. Renium also installs a new release by itself while no Studio is connected and nothing else of it runs (`rbx upd auto off` stops that), so reread the guides when the version at their top has changed.
