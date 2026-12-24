# Bulk and protected properties

## Several queries in one call

For one query use `rbx f ... -F NAME,NAME` ([data](data.md)). `bb` answers several from one read of a service:

```powershell
rbx bb Workspace -j '{"ops":[{"type":"search","q":"is:Part Door","limit":0,"fields":"lookup,prop:Anchored,attr:Price"},{"type":"counts","path":"Lobby"}]}'
```

- `rs` holds one result per op. Of a search, `m` lists the IDs that match and `ns` the instances, their ancestors included; `tr` is true when the limit cut it.
- `q` is the query language of `rbx f`. Without it a search lists the subtree. `limit` is 20 by default and 0 means all.
- `path`, `id`, `name`, `className` or `index` picks the one instance to look below. A path is `"Lobby.Barrier"` or `["Workspace","Lobby","Barrier"]`.
- `fields` takes `prop:NAME`, `attr:NAME`, `tags`, `src` (the script's file), `prop:Source` (its text) and the presets `lookup` (ID, name, class, path), `brief` (also the number of children) and `tree`. A property that is not stored reads as its default.

## Protected Studio properties and functions

`rbx access` reaches engine properties of the open Edit window that Luau and the files cannot, on Windows and macOS. Try `bs` and `in` first.

```powershell
rbx access read ReplicatedStorage.Shared.PackageLink Status ServerStorage.Tools.PackageLink
rbx access write Workspace.Mesh CollisionFidelity Hull
rbx access approve REQUEST_ID
```

- `read TARGET PROPERTY [TARGET...]` reads up to 64 instances under one approval, so find them all first. Values are Studio's text form.
- An unlisted property answers `approval-required`. Check its target, property and value, then `approve REQUEST_ID` runs it, or `reject REQUEST_ID` drops it. An approval works once and only for that request. `CollisionFidelity` needs none.
- A write marks the packages it touches Changed; report `autoDesyncedPackages`. If a write times out, read the value before you repeat it, because it may still finish.
- `access mode read-only` refuses protected writes, `access mode ask` is the default. `access mode read-write --accept-risk` allows all writes in this Studio: only when the user asks for it, after a warning about scripts and plugins they do not know.
- `access call HttpRbxApiService FUNCTION '[ARGUMENTS]'` calls `GetAsync`, `GetAsyncFullUrl`, `PostAsync`, `PostAsyncFullUrl` or `GetDocumentationUrl` under the login of Studio. `access batch HttpRbxApiService FUNCTION '[[ARGUMENTS],[ARGUMENTS]]'` makes up to 32 calls under one approval and stops at the first failure; repeat only the calls it marks as not done. An example is the creator inventory in [opencloud-assets](opencloud-assets.md).
- After a Studio update an error may name a detector that needs an update of Renium. Repeating the call does not help.
