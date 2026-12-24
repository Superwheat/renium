# Save and publish

Players get changes only from a publish, and a publish needs the user's authorization. Offer it when they want the changes live, and say in the end whether you published.

## Is the work saved?

`rbx status` and every edit answer with `persistence`:

- `teamCreate`: Roblox has every edit already, and the collaborators see it. Never tell the user to save.
- `unsaved` (or `place not saved`): the edit is in the open Studio and the project files only, until the user saves (File > Save, or Save to Roblox) or publishes. Renium cannot see whether they did.

If a collaborator still sees the old behavior, suspect the code, not the sync; `rbx oc fetch` shows what the cloud holds. Team Create undoes a move out of `Workspace.Terrain`: clone to the new parent and destroy the original.

## Publish from Studio

```powershell
rbx publish --dry-run
rbx publish                                        # the open place, under the user's Studio login
rbx --place lobby publish
rbx publish --as 456 --universe 123                # to another place (not on a Mac); --saved only stores a version
```

- It publishes what Studio's Edit window holds, so push file edits first. It refuses while Live Sync has changes pending or a conflict (`--allow-pending` publishes Studio as it is) and during a Play (`rbx play -x` ends it, `--as` also takes `--allow-play`).
- In Team Create it ships everybody's work. A collaborator in the session is no reason to wait or to leave the publish to the user.
- `live: true` means that servers started from now on run the new version; `--wait-live SECONDS` limits how long it waits for that.
- An answer without confirmation is no success: look at `rbx oc place history` before you try again. Do not change place settings or credentials to get around a refusal without authorization.
- A publish creates no places, publishes no packages and restarts no servers ([opencloud-resources](opencloud-resources.md)).

## Publish without Studio

```powershell
rbx publish --open-cloud                           # builds the project
rbx publish --open-cloud --file build.rbxl --universe 123 --place-id 456
```

This needs an API key with Universe Places Write ([opencloud](opencloud.md)). Read [publishing-validation](publishing-validation.md) first: Open Cloud cannot update some instances. `--as PLACE_ID --open-cloud` uploads the open Edit place this way. HTTP 409 means that the place is open in Team Create: publish from inside that session ([opencloud-resources](opencloud-resources.md)).
