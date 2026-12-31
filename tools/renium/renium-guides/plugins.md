# Plugins

`rbx sp` uses the plugins in Studio, and Studio's own menus, panels and dialogs. Plugins of `rbx` itself add commands: `rbx PLUGIN COMMAND`.

## Use Studio's plugins

```powershell
rbx sp                                                   # every button by plugin, every panel, the open menu or question
rbx sp "Tag Editor"                                      # press the button: the answer shows the panel it opened
rbx sp "Tag Editor" click Search text Lava click Create --shot
rbx sp "Import list" --file fruits.csv                   # the file to open or to save to; repeat --file for several
rbx sp view click Workspace.Wall drag 400,300 520,300    # the 3D view, for the tool a plugin has just taken up
```

- NAME is a text from the list. An answer to an open question comes first, then an item of the open menu, a button, a panel. Where several have the same text the error gives their IDs to use instead.
- `rbx sp PANEL look` reads a panel and presses nothing; it opens a closed one. `rbx sp PANEL close` closes it. `--all` adds what is scrolled out of view.
- An item of a panel goes by its name or its text there. ACTIONS are those of `rbx inp` for mouse and keyboard ([input](input.md)). `text` after a click on a box replaces what the box says, `wait-for NAME 20s` waits for a slow plugin. The answer names what changed in the open panels.
- A press can open a menu or a question, and the answer lists its items: `rbx sp "Eat all"`, `rbx sp Yes`. `rbx sp Cancel` closes a menu or a file dialog without choosing.
- `--shot` is a picture of the panel, or of the 3D view where there is none.
- Many plugins work on the selection: `rbx l --edit 'game.Selection:Set({workspace.Wall})'` first. What they print or get wrong is in `rbx co`, and `rbx pl` brings what they did to the place into the files.
- In Play `-p 1` is for the plugins in that client.

## Use Studio's own windows

What a person does in Studio's window, `rbx sp` does too: menus, ribbon, panels, settings, dialogs. The user sees nothing of it: their mouse and keyboard stay theirs, and what opens stays out of sight until they come to Studio.

```powershell
rbx sp --all                                             # adds Studio's own windows and all its commands
rbx sp "Show Welds"                                      # a command by its name in the menus or the ribbon
rbx sp File                                              # opens the menu: the answer lists it
rbx sp "Beta Features"                                   # an item of it: the answer shows the dialog
rbx sp Explorer                                          # what a panel shows, opened where it was closed; --shot adds a picture of it
rbx sp Properties click Name.Value text Wall key Return
```

- NAME is a window or panel, a command, or what a person reads on a button. After it come the same ACTIONS as for plugins, and `close`. `Studio` is the main window with menus, ribbon and command bar; its `--shot` shows only the 3D view.
- Things are called by their text. Where several say the same, what stands around them comes first: `Workspace.Expand`, `Part.ArrowButton`, `Party Simulator.checkbox`. In a table that is row and column: `Size.Value`.
- A button that has only a picture goes by its name; `move NAME wait 1s` brings up its tooltip as for a person. The same `click` twice in a row is a double click.
- Use the command of `rbx` where there is one: it is faster and tells more. Values go through `rbx l --edit` and the files, saving through `rbx save`, publishing through `rbx publish`, pictures of the place through `rbx sc`.

## Use a plugin of rbx

```powershell
rbx plugin list
rbx plugin info NAME          # its guide, permissions and commands: read it first
rbx PLUGIN --help
```

- None of these runs plugin code. Options such as `--project`, `--place` and `--output-mode` go before the plugin's name.
- `rbx plugin install PATH` registers a plugin. Install only code the user trusts: it runs with all rights of their account, and the permissions it declares are a description, not a sandbox.
- `--session ID` names the task where a plugin asks for one; `RENIUM_SESSION_ID` or `CODEX_THREAD_ID` supplies it too.
- A command that fails says what to do next. Do not work around its leases or journals.

## Write a plugin of rbx

```powershell
rbx plugin new my-plugin
cargo build --release                      # in the new folder; install builds nothing
rbx plugin check ./my-plugin
rbx plugin install ./my-plugin --dev
rbx plugin remove my-plugin                # keeps its source and state
```

- The starter holds a manifest, a Rust handler, a guide and the SDK. Declare commands and arguments once in `renium-plugin.json`: help and input checks come from it.
- `--dev` lets you rebuild without installing again. A normal install pins the manifest and the program, so install again after a change of either.
- `ctx.renium(...)` runs an `rbx` command and gives its result within 20 seconds; `ctx.renium_timeout(...)` takes a longer limit for pushes, launches and captures. `ctx.snapshot(path)` copies the project, flattened, into a folder of its own.
- A command returns JSON. Stdout belongs to the protocol, so write diagnostics to stderr.
- `timeoutSeconds` in the manifest limits a command (20 by default, 3600 at most). Split long work into steps that are saved and can go on, and start a step only if the time left covers it. Do not start detached helpers.
- A lease on a resource outlives an interruption. Release it only after the cleanup succeeded.
- `rbx plugin process PID` tells whether a process lives, whether it is Studio, its start time and why it could not open its place. Keep the start time of a Studio you launch: `rbx plugin process PID --terminate-studio --started-unix TIME` closes that one only.
