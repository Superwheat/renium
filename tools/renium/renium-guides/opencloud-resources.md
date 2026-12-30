# Live servers, bans, messages and publishing through Open Cloud

Keys and how to call are in [opencloud](opencloud.md).

## Live servers and their logs

```powershell
rbx oc server logs --severity error --grep DataStore       # the servers that run now
rbx oc server logs 2797                                    # all of one version, also ended ones (--active without them)
rbx oc server logs 2797 JOB_ID -l 1000
rbx oc server list                                         # running servers and players by version
rbx oc server find JOB_ID
```

Logs of several servers come grouped, with counts and the jobs concerned. One request covers 128 servers, so check what it says about coverage and jobs it could not read.

## Restart servers

Only with the user's authorization. Publishing never restarts servers.

```powershell
rbx oc universe migrate PLACE_ID --preview                 # what a restart would do
rbx oc universe migrate PLACE_ID --wait --wait-timeout 120 # restart outdated servers and watch
rbx oc server forecast                                     # check later
```

`migrate` takes several places. `rbx oc universe restart -f 'placeIds=[PLACE_ID]' -f closeAllVersions=false -f bleedOffServers=false` is the direct request.

## Is the new version live?

`rbx publish` and `rbx oc place publish` answer `live: true` once players get the version, so a restart after that lands on it. In `rbx oc place history` `publishStatus` 1 is the version players get, 2 an earlier published one and 0 a save; publishes from Studio show 0 too, and only Open Cloud uploads have `isPublished`. `updated` of `rbx oc universe` moves on saves as well and proves nothing.

## Bans, messages, users and groups

```powershell
rbx oc restriction ban 42 "Exploit abuse" --field gameJoinRestriction.duration=86400s
rbx oc restriction logs SomePlayer
rbx oc universe message updates refresh                    # MessagingService: topic, message
rbx oc user inventory 42 -l 25
rbx oc group role-assign GROUP MEMBERSHIP groups/GROUP/roles/ROLE
rbx oc localization product-name PRODUCT fr "Nom français"
rbx oc ai speech "Welcome back" --field speechStyle.voiceId=VOICE
```

`rbx oc team members` lists who is in the Team Create session now. `team remove-members` does not end a session: it takes away these people's access to the whole experience, so run it only when the user asks for exactly that.

## Publish while someone else is in the live place

An upload to a place that is open in Team Create fails with HTTP 409 and names the people in it and newer unpublished saves. Publish from inside the session:

```powershell
rbx oc fetch --version N -r ./live -o ./live/place.rbxl     # N is the newest save
rbx cmp ./live/place.rbxl dev.rbxl                         # against your build: what did their saves change?
rbx cfg set liveSync.initialSyncPriority verify            # in ./live, so that the first contact overwrites nothing
rbx so LIVE_PLACE_ID                                       # the place itself, which joins the session
rbx --place LIVE_PLACE_ID ps src/Path/Changed.luau         # after copying only the changed files there
rbx --place LIVE_PLACE_ID ps --verify
rbx --place LIVE_PLACE_ID publish
```
