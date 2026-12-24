# Check a place file before an Open Cloud upload

This is for `rbx publish --open-cloud`, also with `--as` or `--saved`, and for `rbx oc place publish FILE`.

## What Open Cloud cannot update

Roblox's API does not update `EditableImage`, `EditableMesh`, `PartOperation` (unions), `SurfaceAppearance` and `BaseWrap` (`WrapLayer`, `WrapTarget`). The upload succeeds all the same, and Renium does not check it for you. So before every upload make sure that the file changes, adds and removes none of them:

```powershell
rbx oc place history                               # of the destination
rbx oc fetch --version N -o before.rbxl
rbx cmp before.rbxl build.rbxl --class PartOperation     # and each other class
rbx cmp before.rbxl build.rbxl
```

`cmp` leaves out cached mesh data, so no difference there does not prove the same geometry. If one of them changed, or you cannot tell, publish from Studio with `rbx publish`.

## Check the file

`rbx publish --open-cloud --file build.rbxl --universe 123 --place-id 456 --dry-run` checks size (100 MiB at most), format and number types without a key or an upload. Every upload runs the same checks. They do not prove that Studio or a server can load the place, nor does an accepted upload with `live: true`: open the exact file in Studio, or use the next section.

## Test a version on Roblox's servers

This finds load errors without a local Studio. Each upload needs authorization.

1. Fetch the destination, import it with `rbx pi` and make the changes, so that a build keeps what the project does not hold (`baseSource: import`).
2. Build, compare as above and upload with `rbx publish --open-cloud --file FILE --saved --universe ID --place-id ID`. The answer says `published: false` and names the version.
3. `rbx oc luau run-version VERSION --field script='LUAU' --wait` runs code in that version. Assert scripts, hierarchy, settings and references, and read the result and the logs.
4. Look at the history again for changes by others. A task that runs in the checked version can then publish it: `AssetService:SavePlaceAsync({PlaceId = game.PlaceId, SaveWithoutPublish = false})`. Confirm the published version in the history.

Such a task runs no place scripts and no physics, so it says nothing about joining, teleports, rendering or gameplay.

Do not replace a place through `SerializationService:DeserializeInstancesAsync`: it takes `.rbxm` trees and loses services, Terrain and references between them.
