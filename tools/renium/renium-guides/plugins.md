# Plugins

A plugin adds commands of its own: `rbx PLUGIN COMMAND`.

## Use a plugin

```powershell
rbx plugin list
rbx plugin info NAME          # its guide, permissions and commands: read it first
rbx PLUGIN --help
```

- None of these runs plugin code. Options such as `--project`, `--place` and `--output-mode` go before the plugin's name.
- `rbx plugin install PATH` registers a plugin. Install only code the user trusts: it runs with all rights of their account, and the permissions it declares are a description, not a sandbox.
- `--session ID` names the task where a plugin asks for one; `RENIUM_SESSION_ID` or `CODEX_THREAD_ID` supplies it too.
- A command that fails says what to do next. Do not work around its leases or journals.

## Write a plugin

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
