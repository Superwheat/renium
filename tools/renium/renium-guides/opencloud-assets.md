# Open Cloud assets and analytics

See [opencloud](opencloud.md) for the main workflow.

## Analytics and media

```powershell
rbx oc analytics metrics --field metric=DailyActiveUsers --field granularity=OneDay --field startTime=2026-01-01T00:00:00Z --field endTime=2026-02-01T00:00:00Z
rbx oc analytics metrics-operation OPERATION
rbx oc event list --limit 10 -q fields=id,title,startTime,visibility
rbx oc event get EVENT -q fields=id,title,userRsvpStatus
rbx oc experiment list --limit 25 -q searchKey=BossHealth
rbx oc experiment stats EXPERIMENT
rbx oc experiment start EXPERIMENT
rbx oc thumbnail personalization --limit 10
rbx oc thumbnail personalization-create --field homepageThumbnailIds='["THUMBNAIL_1","THUMBNAIL_2"]'
rbx oc thumbnail upload first.png --file files=second.png
rbx oc thumbnail upload-status -q operationIds=OPERATION_1 -q operationIds=OPERATION_2
```

## Products, passes, and assets

For creator inventory reads that need Studio's existing login, use
`rbx access call HttpRbxApiService GetAsyncFullUrl '["https://apis.roblox.com/creator-inventory-api/v1/-/creator-inventory-items:search?maxPageSize=25&filter=assetTypes%3DModel%3Bsources%3DCreated"]'`,
then `rbx access approve REQUEST_ID` for that exact call. The response is in `value`;
pass each `nextPageToken` as `pageToken` until absent. Query asset types separately;
add `;groupIds=GROUP_ID` inside the URL-encoded filter for group uploads.
This does not change Roblox's owner permissions. Use `oc asset permissions` for
authorized sharing; its key needs `asset-permissions:write`.

```powershell
rbx oc product list
rbx oc product get PRODUCT_ID
rbx oc product create "Refresh Daily Rewards" --price 27 --for-sale --regional-pricing
rbx oc product update PRODUCT_ID --price 29 --regional-pricing=false
rbx oc pass create "VIP" --form price=99 --form isForSale=true --file imageFile=vip.png
rbx oc asset create Model "Street Lamp" "A lamp model" lamp.fbx --field creationContext.creator.userId=USER_ID
rbx oc asset create Model "Street Lamp" "A lamp model" lamp.fbx --field creationContext.creator.groupId=GROUP_ID
rbx oc asset create Model "Car" "Group car" car.glb --field creationContext.creator.groupId=GROUP_ID --content-type model/gltf-binary
rbx mep ReplicatedStorage Anims.Walk --output walk.rbxm
rbx oc asset create Animation "Walk" "Walk cycle" walk.rbxm --field creationContext.creator.groupId=GROUP_ID
rbx iu reference.png --user USER_ID --name Reference
rbx oc --anonymous asset search --limit 5 -q query=car -q searchCategoryType=Model
```

A published game plays only uploaded animations, and only those its owner owns: put the new id in the `AnimationId`. Pass images use `--file imageFile=PATH`. Asset creation takes metadata/file positionally and requires a creator owner.

`iu` uploads local images as assets. With an API key (`rbx oc key add NAME`, or `ROBLOX_API_KEY`) it goes through Open Cloud. Without a key it goes under the login of the open Studio (Windows); `--login` asks for that route when a key is stored too. Without `--user`/`--group` the creator is Studio's signed-in user. A refused upload names the creator and the route or key it went with.

Creator Store search and Studio insertion/generation:

```powershell
rbx as "wooden crate" --limit 5
rbx as "smoke flipbook" --type Decal --limit 12 --shot
rbx as "sword hit" 123456789 --type SoundEffect --creator ProSoundEffects --details --fields id,name,heard   # beside one you have
rbx ai ASSET_ID --parent Workspace --name Crate
rbx gm "small wooden crate" --parent Workspace --name GeneratedCrate --wait-job
rbx js JOB_ID --wait-seconds 30
```

`--wait-job [SECONDS]` returns the result as soon as the job finishes (default and maximum 120 seconds). For parallel work omit the flag, then batch `js JOB_ID --wait-seconds 120` for running jobs. A failed or cancelled job reports a failure. If only the status check fails, the result keeps the job ID with `waitError`; continue with `js JOB_ID`. Never submit the same generation again just to check progress.

`as --type` takes Model, Decal (also image), Audio (sound), Music, SoundEffect (sfx), MeshPart (mesh), Plugin, Video and FontFamily. A result shows `hasScripts`, the `price` of one that costs money, the `textureId` of a picture and the `seconds` and `genre` of a sound; check them before inserting. `--shot` draws the results side by side on gray with their number and id, so that you choose a texture, decal or model by its look: a name says little, and a texture on black or white shows its ground. Ids instead of a search (`as 446111271,243660364 --shot`) tell and show what those are, alone or beside a search. `--details` gives everything the store says of each result, also for `--fields id,name,description`. `--creator NAME` shows only what that user made.
Sounds by name alone are mostly uploads of players, often taken from other games. `--creator ProSoundEffects` (effects) and `--creator APMOfficial` (music) search the licensed library, which every game may play, and with `--details` each result and each id you name has `heard`: length, loudness, the seconds of its hits, silence before it sets in and whether it loops evenly.

`ai` takes an ID, `rbxassetid://ID` or a store link, and finds the type itself. What `ai`, or `gm` once its job is done, made is in the project files too (`filesPulled`), so its path works in `bs`, `in` and `rm` at once; `filesError` says why not. Delete what you inserted only to look at.

An asset ID given to `bs`, `ba` or `cr` is checked with Roblox first. A decal ID becomes the ID of its image, which `assets` in the answer tells, as does the ID of a shirt, T-shirt or pants while the place is open in Studio, which alone can read those, and one that the property cannot load is refused with its type. `se` names the decals and unknown IDs among the `rbxassetid://` addresses you write, and like the others the sounds that play only in their owner's games.

## Review metrics and assets

Append `--wait --compact` to the analytics query above for labeled time series. A pending operation returns its poll command. Filter all-zero series with `--nonzero`, total by UTC day or hour with `--group-by day` or `--group-by hour`, or omit points with `--summary`.

`rbx iu --manifest assets.json` uploads a JSON array such as `[{"source":"assets/shop.png","assetType":"Image","name":"Shop","groupId":42}]`. Supply either `groupId` or `userId`, or use `--group ID` or `--user ID` as defaults. The source path is relative to the project. Types are Image, Audio and Model. Optional fields include `sha256` and `description`.
Use `rbx iu a.png b.png --group ID --journal .renium/uploads.json` for a file list. After authorization, rerun with the same journal (default `.renium/uploads.json`) to resume submitted operations. A file counts as uploaded by its bytes, asset type and creator, so a new name does not upload it twice.
A refused upload (bad key, missing permission, rate limit) is not journaled: fix the cause and rerun. An upload that got no answer may exist: check the creator's inventory, then give its id as `assetId` in the manifest or rerun with `--resubmit`. `--details` keeps operation responses. `--upload-wait-seconds 120` bounds the wait for the whole batch.
Pending `oc asset` operations support `--wait`.

`rbx iu --verify` checks journaled assets without uploading. A manifest can also supply `assetId` as a string. Inspect availability, creator, type, name and moderation. Add `--moderation-wait 60` to wait for review independently of upload completion.

On Windows, `rbx iu --stage --manifest assets.json` makes local `rbxasset://` URIs in the current Studio version's content folder. Keep `.renium/staged-assets.json`. Run `rbx iu --audit` to list the saved values that still use those files, which players do not have. After upload, `rbx iu --replace` replaces tracked URIs with matching journaled asset IDs in saved stores. Audit again before publishing. `rbx iu --clean` removes only unchanged owned files.
