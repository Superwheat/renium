# Renium in a Rojo project

Renium works in a Rojo project as it is: `default.project.json`, the scripts and `wally.toml` stay. What it reads of them, and what a pull writes back, is in [configuration](configuration.md).

## Rojo's commands

Every command line of Rojo works after `rbx` too, so scripts and tasks only need another program name, or none (next section).

| Rojo | Renium | What to know |
| --- | --- | --- |
| `rojo init --kind place` | `rbx init --kind place` | also `model` and `plugin`, `--skip-git`; plain `rbx init` takes over the project that is there, and so does `rojo init` in a folder that has one |
| `rojo serve [PROJECT]` | `rbx serve [PROJECT]` | runs until Ctrl+C, also while Studio is closed in between. It syncs both ways, and with the Studio that is open: open your place first, or name it in `servePlaceIds`. `rbx lon` does the same without a terminal, `rbx loff` ends it |
| `--port`, `--address` | not needed | Renium's Studio plugin connects by itself. The options are accepted and change nothing |
| `rojo build [PROJECT] -o FILE` | `rbx build [PROJECT] -o FILE` | `.rbxl`, `.rbxlx`, `.rbxm`, `.rbxmx`; `--watch` too |
| `rojo build --plugin NAME.rbxm` | `rbx build --plugin NAME.rbxm` | writes into Studio's Plugins folder |
| `rojo sourcemap [PROJECT] -o FILE` | `rbx sourcemap [PROJECT] -o FILE` | also `--watch`, `--include-non-scripts`, `--absolute`. After `rbx`, name the project file: without it `rbx sourcemap` is `rbx sm`, Renium's own form with all instances and `--filter` |
| `rojo syncback PROJECT --input FILE` | `rbx syncback PROJECT --input FILE` | asks first unless `-y` says yes; also `--list`, `--dry-run`. Place files only: `rbx bim` takes a model. `rbx pl` takes the open Studio instead of a file |
| `rojo upload --asset_id ID --universe_id ID --api_key KEY` | `rbx upload` with the same options | places and models. Without `--api_key` the key comes from `ROBLOX_API_KEY` or `rbx oc key` |
| `rojo upload --asset_id ID --cookie COOKIE` | `rbx upload` with the same options | publishes a place or model with that login. Renium takes a cookie only from the command line and does not look for the login of Studio: without `--cookie` it wants a key from https://create.roblox.com/dashboard/credentials |
| `rojo fmt-project` | `rbx fmt-project` | |
| `rojo plugin install`, `uninstall` | `rbx plugin install`, `uninstall` | Renium's Studio plugin and nothing else; `rbx setup` also tells coding agents of Renium |
| `rojo doc` | `rbx docs` | |

`build` in a Rojo project installs no packages and runs no compiler: run `wally install` or `rbxtsc` before it, as with Rojo, or pass `--wally always` or `--ts always`.

## Rokit, Aftman, Foreman, mise

Rokit, Aftman, and Foreman run Renium under Rojo's name, so scripts, tasks, CI and Rojo's editor extension go on calling `rojo`. In `rokit.toml` or `aftman.toml` change the one line:

```toml
[tools]
rojo = "Superwheat/renium@0.7.9"
```

In `foreman.toml` that line is `rojo = { github = "Superwheat/renium", version = "0.7.9" }`.

`renium = "Superwheat/renium@0.7.9"` beside Rojo's own line keeps both. Then run `rokit install`, and `rojo plugin install` once for the Studio plugin. A new version comes with a new number there, `rbx upd` leaves such a program alone.

mise installs it with `"github:Superwheat/renium" = "0.7.9"`, under its own name: call `renium` there where a script calls `rojo`.

## GitHub Actions

Nothing changes in a workflow that installs its tools from `rokit.toml` or `aftman.toml`:

```yaml
- uses: CompeyDev/setup-rokit@v0.1.2
- run: wally install
- run: rojo build -o game.rbxl
```

`rbx vci --github` adds a workflow that tells on each pull request what it changes in the game.

## Packages, sourcemap and editor

- **Wally:** `wally install`, `wally-package-types --sourcemap sourcemap.json Packages/` and the tree's `Packages` paths work unchanged. Renium never runs Wally in a Rojo project unasked.
- **Luau Language Server** goes on calling `rojo sourcemap --watch`. Without a `rojo` command set `"luau-lsp.sourcemap.generatorCommand": "rbx sourcemap default.project.json --watch -o sourcemap.json"`, or install Renium's extension, which keeps the sourcemap itself.
- A `sourcemap.json` that was made of another project file, such as `dev.project.json` for darklua, stays as it is, and so does the one of a library, which begins with the library itself. Any other `sourcemap.json` follows the files while Studio or VS Code is connected.
- **Rojo's editor extension** builds and serves with whatever `rojo` is. Renium's own extension takes a folder with only `default.project.json` too.
- **darklua, Selene, StyLua, Lune** read the same files and need no change.
