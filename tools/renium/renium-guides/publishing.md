# Save and publish

Players get changes only from a publish, and a publish needs the user's authorization. Offer it when they want the changes live, and say in the end whether you published.

## Is the work saved?

`rbx status` answers with `persistence`, and so do edits:

- `teamCreate`: Roblox has every edit already, and the collaborators see it. There is nothing to save.
- `saved`: nothing changed since the last save or publish, whoever made it.
- `unsaved` (or `place not saved`): the last edits are in the open Studio and the project files only.

`rbx save` has Studio save the place to its own file. Run it once, at the end of the work and before your last answer; never ask the user to save. It works in the background while they use that Studio, which stays open with its undo history, and in Play it saves the Edit place. A place opened from Roblox has no file: there `rbx save` makes a new version that players do not get until a publish, so say that it is not published yet. `--note "New shop"` gives that version a title in the version history, also in a place with Team Create.

If a collaborator still sees the old behavior, suspect the code, not the sync; `rbx oc fetch` shows what the cloud holds. Team Create undoes a move out of `Workspace.Terrain`: clone to the new parent and destroy the original.

## Publish a game

A game that is on Roblox is published from its own place: open that, push, publish. If it is open already, leave out the first line.

```powershell
rbx so 123                                         # the game's own place, by its ID
rbx ps                                             # what the files hold that Studio does not
rbx publish                                        # under the user's Studio login; --dry-run tells where to
rbx --place lobby publish                          # one of several places
```

- `rbx ps` sends what the files changed since the last sync. What others changed in the place stays, and what both sides changed comes back as a conflict to decide ([sync](sync.md)).
- Is 123 not the project's own place, but the real game after work in a test place, for example? Then name it in every command after the first: `rbx --place 123 ps`, `rbx --place 123 publish`. The files were never synced with it, so a script that others changed there comes back as a conflict: read both texts and decide each by its id. Where both sides hold work, write both into the file, run `rbx ps` again for the new id and take the files' side.
- `rbx publish` takes what Studio's Edit window holds, so push file edits first. It refuses while Live Sync has changes pending or a conflict (`--allow-pending` publishes Studio as it is) and during a Play (`rbx play -x` ends it, `--as` also takes `--allow-play`).
- If the answer has `answers`, Studio asks something before it publishes, such as whether the game may use the user's assets. Tell the user the question and let them choose, then `rbx publish --answer "TEXT"`, or `rbx publish --answer` after they clicked in Studio. A permission for an asset cannot be taken back. A `warning` names assets that Roblox did not let the game use: they do not load there.
- Do not publish a local copy over a game with `--as`: it replaces everything in it, also what others changed since the copy was made.
- In Team Create it ships everybody's work. A collaborator in the session is no reason to wait or to leave the publish to the user.
- An answer without confirmation is no success: look at `rbx oc place history` before you try again. Do not change place settings or credentials to get around a refusal without authorization.
- Apart from `--as new` a publish creates no places. It publishes no packages and restarts no servers ([opencloud-resources](opencloud-resources.md)).

## Publish a copy to another place

```powershell
rbx publish --as 456                               # --saved only stores a version
rbx publish --as new                               # to a new private experience of the same login
```

This is for a place file that is on Roblox nowhere yet, and for a target the user named, such as a test place. After the first time `rbx publish` alone takes that file there, and `--dry-run` tells where. Run `--as new` only when the user has no experience for it.

## Publish without Studio

```powershell
rbx publish --open-cloud                           # builds the project
rbx publish --open-cloud --file build.rbxl --universe 123 --place-id 456
```

This needs an API key with Universe Places Write ([opencloud](opencloud.md)). Read [publishing-validation](publishing-validation.md) first: Open Cloud cannot update some instances. `--as PLACE_ID --open-cloud` uploads the open Edit place this way. `live: true` in the answer means that servers started from now on run the new version; `--wait-live SECONDS` limits how long it waits for that. HTTP 409 means that the place is open in Team Create: publish from inside that session ([opencloud-resources](opencloud-resources.md)).
