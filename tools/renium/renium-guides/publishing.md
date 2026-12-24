# Save, publish, and troubleshoot

See [advanced](advanced.md) for the main workflow.

## Save and publish state

Synced work is in the project files and the open Studio session. `rbx status` reports `persistence` and, once published, `placeVersion` for the selected Edit place, and every connected Edit window in `status` and `cs` carries `teamCreate`.
A command that changes the Edit window (`ps`, `prop`, `del`, `me`, `ai`) and `lst` answer with `persistence` too; in text output the first edit since an unsaved place was opened or saved adds `place not saved`.
`persistence: teamCreate`: Team Create syncs every edit to Roblox by itself, scripts included, and other collaborators' Studios receive it; there is no manual save step, so never tell the user to save the place (publishing stays separate).
Every collaborator sees that draft, and `rbx publish` from Studio ships it with their work; a collaborator in the session, or their saves, is no reason to wait or hand the publish to the user: open the place (`rbx so`) and publish.
`persistence: unsaved`: the edit lives in the Studio session until the user saves (File > Save for a local file, Save to Roblox for a cloud place) or publishes, and Renium cannot see whether that happened.
Team Create reverts a reparent out of Workspace.Terrain within a second (a pull then shows the old parent); move such instances with Clone to the new parent plus Destroy of the original. Players get changes only from a publish. If a collaborator still sees old behavior, suspect the code, not the sync; `rbx oc fetch` shows the cloud copy. Report whether you published.
Offer `rbx publish` when the user wants the changes live.

## Publishing places

```powershell
rbx publish --dry-run
rbx --place lobby publish
rbx publish --open-cloud
rbx publish --open-cloud --file build.rbxl --universe 123 --place-id 456
rbx publish --as 456 --universe 123 --dry-run
```

Publishing requires user authorization. Default: publish the selected Studio Edit
state to its existing place with the Studio login, without pushing files first.
Both Studio routes first wait up to 20 s for Live Sync to settle and refuse while
file changes are pending or a conflict is open (`--allow-pending` publishes Studio
as it is) or while Play runs (`rbx play -x`; `--as` also takes `--allow-play`).
Results report `liveSync`, `previousVersion` and `versionNumber`. When the place
refuses `SavePlaceAsync` (Save Place API off, Team Create), Renium runs Studio's own
Publish command and reads the result from Studio's log (Windows and macOS). Don't
change place settings or credentials to work around a refusal without authorization.

`--as PLACE_ID` uses Studio's native Publish As on Windows. Add `--dry-run` to
check the service identity and prepare the call without uploading or checking
destination permissions. Use `--universe` for a different experience and
`--saved` to store a version without publishing it.

`--as PLACE_ID --open-cloud` uploads a snapshot of the open Edit place through
Open Cloud. Roblox refuses the upload with HTTP 409 while the destination place
is open in a Team Create session. The error lists session members and newer
unpublished saves when the key can read them.
`--open-cloud` builds the selected place project, or uploads `--file` unchanged.
Use `ROBLOX_API_KEY` / `--key-env ENV` with Universe Places Write. IDs come from the
experience or explicit flags. Before any Open Cloud upload verify that the
[instances the API cannot update](publishing-validation.md) are unchanged from the
destination; if they are not, or you cannot tell, use `rbx publish`. `--dry-run` validates without uploading (cloud mode still builds).
Neither mode creates places, publishes packages, or restarts servers. An unconfirmed
response is not success: inspect Version History before retrying.
