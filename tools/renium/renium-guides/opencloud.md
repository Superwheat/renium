# Open Cloud

`rbx oc` calls Roblox's web APIs, with an API key or through the open Studio. This guide holds keys, calls, downloading a game and data stores; bans, messages, servers and logs are in [opencloud-resources](opencloud-resources.md), products, uploads and analytics in [opencloud-assets](opencloud-assets.md). Run writes only when the user asked for them: there is no dry run.

## API key

- The user runs `rbx oc key add NAME` in a terminal, which reads the key from a hidden prompt; through MCP it goes below the command, as `oc key add NAME <<'EOF'`. Never put a key into arguments, project files or the chat.
- `rbx oc key` shows what the key may do. `--key NAME` takes another stored one, `rbx oc key list` names them, `rbx oc key use NAME` changes the default. `ROBLOX_API_KEY`, `--key-env ENV` and `--oauth-env ENV` take it from the environment.
- Without a key the open Studio sends the request, with what the user allows an agent there for this game; `rbx oc key` then shows that. Most reads are allowed from the start, most writes are not. What is missing only the user can allow, in Studio under MCP at the bottom right, MCP Permissions: tell them which one the command needs. Data stores, `fetch` and requests with headers of their own take a key.
- `badge list`, `badge get` and `place list` need no key, nor does any other public address: `rbx oc request get https://games.roblox.com/v1/games?universeIds=ID`. Only `apis.roblox.com` gets the key, and nothing with `--anonymous`.

## Calls

```powershell
rbx oc --help                                # the categories
rbx oc CATEGORY --help                       # its actions, their values and filters
rbx oc universe                              # name, playing, visits, votes
rbx oc place update --field "description=New text"   # also displayName and serverSize; the start place's name and text are the game's
rbx oc --universe 123 --place-id 456 place update --field displayName=Lobby
```

- The project gives universe and place. `--universe ID` and `--place-id ID` name others and go before the category.
- `--field a.b=value` sets JSON fields, `-q NAME=VALUE` query parameters, `--form` and `--file` form fields. USER is an ID or a username.
- Lists take `-l N`, `--pages N`, `--all`, `--filter EXPRESSION` and `--cursor TOKEN`; `"more": true` means there is more.
- Over Roblox's rate limit (30 analytics queries a minute) a call waits as long as Roblox says, up to a minute at a time, and goes on by itself. Do not add pauses or repeat it.
- `--wait` waits for an operation that runs on. `rbx oc request METHOD PATH` calls an endpoint without a command of its own, with a large body from stdin; `rbx oc batch --json FILE` sends several in one go, and its `--help` shows the file.

## Find and download a game

```powershell
rbx oc games "Brainrot Town"                         # or none: everything the key reaches, without a key what the account of the open Studio works on
rbx oc fetch "Brainrot Town" -r ./BrainrotTown       # download and import as a project
rbx oc fetch 1234567890 -o other.rbxl                # by place or universe id
rbx oc place history                                 # versions of this project's place, with author and time
rbx oc fetch --version 940 -o old.rbxl
```

- `fetch` takes the newest published version. `-r DIR` over a project stops and lists changed files, as `rbx pi` does.
- A private experience that the key was not made for needs `--universe ID` or `--place-id ID`.
- Compare an old version with `rbx cmp old.rbxl` ([data-inspect](data-inspect.md)). Place files lying around on the disk are not versions of the project unless the user says so.
- If Roblox refuses a download, check which key and identity the answer names.

## Data stores

```powershell
rbx oc data stores
rbx oc data entries PlayerData --filter 'id.startsWith("global/12")' --all
rbx oc data get PlayerData user-42
rbx oc data upsert PlayerData user-42 '{"coins":100}'      # update needs an existing entry, upsert does not
rbx oc data increment Counters visits 1
rbx oc data get Counters 'day{00..15}' total --select profile.score --sum e,l --group-by 1,2
```

- One `get` reads up to 4096 keys, ranges included. `--select` returns only these fields, `--sum` adds up numbers below each named field (`'*'` for the whole value), `--group-by` groups keys such as `a|b|c` by their parts, and `--raw` keeps the entries beside the totals. Check `missing`, `errors` and `notInAnyEntry` in the answer.
- The scope is `global` unless `--scope` names another. IDs in filters start with the scope.
- What did a player have before? `rbx oc data revisions STORE KEY` lists the versions of an entry, `rbx oc data get STORE KEY@REVISION` reads one of them, and `KEY@latest:2026-12-01T06:00:00Z` the one of that moment. `upsert` with that value brings it back. Do it only when the user asks for it and while the player is offline: a server they are in saves over it.
- `rbx oc ordered list Wins -l 20` reads ordered stores, `rbx oc memory queue-add Matchmaking '{"userId":42}' --field ttl=60s` memory stores.
