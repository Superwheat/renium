# Creator Store, uploads, products and analytics

Keys and how to call `rbx oc` are in [opencloud](opencloud.md).

## Find and insert Creator Store assets

```powershell
rbx as "wooden crate" -l 5
rbx as "smoke flipbook" --type Decal -l 12 --shot                 # look at them side by side
rbx as "sword hit" --type SoundEffect --creator ProSoundEffects --details --fields id,name,heard
rbx ai ASSET_ID OTHER_ID --parent ServerStorage.Props --name Crate --name Barrel
```

- `--type` is Model, Decal, Audio, Music, SoundEffect, MeshPart, Plugin, Video or FontFamily. IDs instead of words (`as 446111271,243660364 --shot`) tell what those are.
- Choose pictures and models by `--shot`, because names say little. Look at `hasScripts` and `price` before you insert.
- Many sounds are players' uploads from other games. `--creator ProSoundEffects` (effects) and `--creator APMOfficial` (music) are licensed for every game. With `--details`, `heard` tells length, loudness, hits, the silence before it starts and whether it loops evenly.
- What `ai` inserts is in the project files too (`filesPulled`), so `bs`, `in` and `rm` work on it at once. Remove what you inserted only to look at.
- In a property, a decal's ID becomes the ID of its image. The ID of a shirt or pants becomes its image only while the place is open in Studio.

## Generate a model with AI

```powershell
rbx gm "small wooden crate" --parent Workspace --name Crate --size 4,4,4 --wait-job
rbx gm "treasure chest" --part Box --part Lid --max-triangles 4000 --name Chest --wait-job   # Box and Lid become parts of their own
rbx js JOB_ID --wait-seconds 120
```

`--wait-job` waits up to 120 seconds. For several at once leave it out and read each job with `js`. Never start the same generation again to see how far it is, not even after `waitError`.

## Upload images, sounds and models

```powershell
rbx iu icon.png shop.png hit.ogg crate.glb --group ID
rbx iu --manifest assets.json
```

- With an API key it goes through Open Cloud, without one (or with `--login`) under the login of the open Studio. The creator is `--user ID` or `--group ID`, else the signed-in user.
- A manifest is `[{"source":"assets/shop.png","name":"Shop","description":"Sign","groupId":42}]` with paths from the project folder; only `source` is needed. The file's ending tells whether it is an Image, an Audio (.ogg, .mp3, .wav, .flac) or a Model (.rbxm, .rbxmx, .glb, .gltf, .fbx).
- Run the same call again to go on after an interruption. `.renium/uploads.json` (`--journal FILE`) remembers each file by its bytes, type and creator, so nothing is uploaded twice.
- After a refusal fix the cause and repeat. An upload that got no answer may exist, and the command says so: look into the creator's inventory (below), then put its ID as `assetId` into the manifest, or repeat with `--resubmit`.
- `--upload-wait-seconds 120` waits longer for the whole batch. `--verify` checks uploaded assets, their type, creator and moderation; `--moderation-wait 60` waits for the review.
- To try images and sounds before uploading (Windows), `rbx iu --stage --manifest assets.json` puts them into Studio's content folder as `rbxasset://`. `play -s` puts them back when an update of Studio took them away, and `staged` in its reply names files that changed since. Players do not have those files: after the upload run `rbx iu --replace`, then `rbx iu --audit`, which must find none before you publish. `rbx iu --clean` removes them.

## Upload animations and models

```powershell
rbx mep ReplicatedStorage.Anims.Walk -o walk.rbxm
rbx oc asset create Animation "Walk" "Walk cycle" walk.rbxm --field creationContext.creator.groupId=GROUP_ID --wait
rbx oc asset create Model "Car" "Group car" car.glb --field creationContext.creator.userId=USER_ID --content-type model/gltf-binary
```

A published game plays only uploaded animations that its owner owns: the user or the group of the game. Put the new ID into `AnimationId`. `rbx oc asset permissions` shares an asset with another game; its key needs `asset-permissions:write`.

## Products and passes

```powershell
rbx oc product list
rbx oc product create "100 Coins" --price 27 --for-sale --regional-pricing
rbx oc product update PRODUCT_ID --price 29 --regional-pricing=false
rbx oc pass create "VIP" --form price=99 --form isForSale=true --file imageFile=vip.png
```

The experience's own icon and thumbnails have no API: the user sets them in Creator Hub.

## Analytics, experiments, events, thumbnails

```powershell
rbx oc analytics metrics --field metric=DailyActiveUsers --field granularity=OneDay --field startTime=2026-01-01T00:00:00Z --field endTime=2026-02-01T00:00:00Z --wait --compact
rbx oc experiment list -q searchKey=BossHealth
rbx oc experiment stats EXPERIMENT
rbx oc event list -l 10 -q fields=id,title,startTime,visibility
rbx oc thumbnail personalization-create --field homepageThumbnailIds='["THUMBNAIL_1","THUMBNAIL_2"]'
rbx oc thumbnail upload first.png --file files=second.png
rbx oc thumbnail upload-status -q operationIds=OPERATION_1
```

For metrics `--nonzero` drops series of zeros, `--group-by day` or `hour` adds them up (UTC) and `--summary` leaves out the points. A query that still runs returns the command that reads it.

## List a creator's uploads

This uses the login of the open Studio. `approve` the request it returns ([data-properties](data-properties.md)):

```powershell
rbx access call HttpRbxApiService GetAsyncFullUrl '["https://apis.roblox.com/creator-inventory-api/v1/-/creator-inventory-items:search?maxPageSize=25&filter=assetTypes%3DModel%3Bsources%3DCreated"]'
```

`value` holds the answer. Pass `nextPageToken` as `pageToken` until none comes. Ask for each asset type separately, and add `%3BgroupIds%3DGROUP_ID` to the filter for a group.
