# Screenshots, recordings, and devices

Capture only when the task needs visual evidence. Use a screenshot for one state and a recording for motion or a transition. Record short-lived effects; don't time screenshots with sleeps: every picture of a running client first waits, up to 1.5 s, until its UI is still and its images are loaded, and `stillMoving` names what never came to rest (`--no-settle` captures at once). Capturing does not require starting Play; use `--studio` for Edit.

Leave the file name off a capture you only look at: `rbx sc -p 1`, `--shot`, `--failure-shot`, `rbx rs -p 1`. The answer names its path, later commands such as `rf` can read it, and nothing lands in the project, so do not clean up. Renium removes these captures after a week, or sooner once newer ones pass 1 GB.
Name a file (`rbx sc docs/menu.png`, `--shot menu.png`, `rs -o clips/jump.mp4`) only when the user should have it: it is written exactly there, relative to the folder the command runs in, and Renium never removes it.

## Check what the player sees

When the user describes something they saw, or you need to judge whether a change is visible, measuring state does not answer it: what a player sees is relative to their camera and their frame. Reproduce it the way the player does and look at the result:

```powershell
rbx rs -p 1 --max-seconds 6                         # record the client the player is in
rbx inp -p 1 key E                                  # the real input, not a function call
rbx re                                              # stop; rbx inp -p 1 key E --frames-ms 0,100,200,400 needs no recording
```

If the user says they cannot see it, record from their viewpoint before touching code again; do not re-measure internals. When a number is still needed, measure on screen (`Camera:WorldToViewportPoint`) or relative to `workspace.CurrentCamera.CFrame`, never world or chassis coordinates alone.

## Capture

```powershell
rbx sc --studio
rbx sc -p 1
rbx rs --studio
rbx re
```

Render quality decides what a capture shows. `rbx gfx` reports Studio's edit and play levels (1-21, `0` = automatic) plus the in-game slider (1-10, read only). When a capture looks blurred or misses shadows and effects, raise it: `rbx gfx max` for the Edit window, `rbx gfx max --player 1` for a client, or `rbx gfx set --play 21`.
These are Studio-wide settings that persist after Studio closes (on Windows, not when set for one `--player`), so run `rbx gfx restore` (with the same `--player`) once the capture is done; never leave an override behind. Leave quality alone when measuring performance unless the task asks for a specific level.

`rbx sc --look-at Workspace.Dummy` (in Edit, with `-p 1` in Play, and on `rs`) fills the picture with that part, model or folder, from the first side around its front where nothing stands in front of it; in a tight room it goes nearer with a wider lens. Its particles, beams and trails are in the picture too, as far as the thing itself stays large. The player's camera and controls stay as they are, so never move the camera yourself. A name that exists once needs no path. Meshes and textures get up to 5 s to load first. Of what is stored elsewhere (`ReplicatedStorage.Models.Axe`) a copy is shown for the moment of the picture, of a folder of models all of them side by side. `view` in the reply says where it looked from and, in a `note`, what hides a thing from every side, or that one so large that it is seen from far off is shown without the haze and fog of the place.
`--from X,Y,Z` and `--fov N` choose the place and the lens instead, `--look-at X,Y,Z` takes a point, X,Z alone is for both a player's eyes on the ground there (`--from 0,60 --look-at -300,-300`), `--from spawn` or `--from PATH` for those of a player who stands on it, without `--look-at` the way it faces, `--no-ui` hides the interface for the picture, as these do by themselves in Edit, and `--lit` lights a dark place for it and leaves the game's own light as it was. A recording follows a thing that moves until `re`.
`--size 1920x1080` writes a PNG of exactly that size, from the middle of the picture, for a thumbnail or (`512x512`) an icon, which `--look-at` alone fills with the thing: `rbx sc thumbnail.png --look-at Workspace.Scene --from 10,6,20 --fov 50 --no-ui --size 1920x1080`. `enlarged` in the reply says that the view had fewer pixels.
Whether something still looks the same (after an optimization, a refactoring, a replaced asset) is not for the eye: `rbx sc --look-at Workspace.Map --no-ui before.png`, the change, `rbx sc --same-as before.png`. It looks again from the same place and says `"same":true`, or names in `differs` what stands where the picture changed, with a picture of those places before and after. What moves by itself, such as fire or water, is left out; a difference of one distant prop is found. Take both pictures in one Studio at one render quality. A picture without `--look-at` is compared with what the camera shows now, for the interface. `"keep"` or `rbx do --keep` with the `--same-as` line proves the look again after every later change.
Inspect the image itself — through `rbx mcp`, screenshot steps (`sc`, `inp --shot`, `play --shot`, `test --shot`, `wait --shot`) return the captured image inline as an MCP image block after the text, so no separate file read is needed.
A capture larger than about 1,000 tokens (1391x560, 1148x646) is shown at that size, in which text of size 9 is still read; the file keeps every pixel. `--crop PATH` shows one element at full size, `images:"full"` the whole picture.
For a sequence, use `images:"last"` to see only the final capture or `images:"none"` to get only the paths. `--studio` captures the Studio window, including its play view during ordinary Play. `clickAs` shows how to write a point read off the picture (see the input guide).

### Animations, rigs and camera moves

`rbx sc --look-at Workspace.Dummy --play Walk` shows eight poses of an animation side by side on a copy of that rig, `--look-at R15` or `R6` on a plain character, also of one that was never uploaded: a KeyframeSequence or CurveAnimation by path or name, an Animation, an asset id. `--play Walk --play Slash` plays both at once, by their priorities, as the game blends them. `rs` with it records the animation as it runs.
`looksWrong` judges every frame at 60 a second: feet that slide or push backward, feet in the ground or above it, a loop that jumps, a joint that snaps, turns back at full speed or bends the wrong way, a limb through the body, poses for joints the rig lacks. `motion` gives length, markers and the speed the feet fit, with the `AdjustSpeed` for the rig's WalkSpeed. Whether it has weight and character is for you to see in the poses.
In Play `rs -p 1 --look-at Workspace.Pet`, the action and `re` judge how a rig really moved, scripts, IK and physics included, and `motion.played` lists its animations with their times and speed and when each marker came, among them one that did not load. `rs -p 1 --no-ui` without `--look-at` judges a camera a script moves: its shots and cuts, walls it goes through, starts and stops without easing, stutter, a tilt; and whom the player's camera follows (`motion.follows`), with a line when that is nothing or another player who was removed, died or falls. `--look-at` hides all of that.
`--look-at` a rig also names its anchored parts, parts joined to nothing and a wrong `HipHeight`.
The client of a running game has nothing of ServerStorage: look at animations kept there in Edit.

### Effects, light and hits

`--look-at` takes an effect too: a folder or part with emitters, one ParticleEmitter, Beam or Attachment, also a stored one, which is shown on a part of its own. `effect` in the reply says what runs by itself and how many particles there are at a time, and what waits for a script, with the `--frames-ms` that show it.
`rbx sc --look-at ReplicatedStorage.VFX.Hit --frames-ms 0,60,120,250,500` plays it and shows those moments side by side, in Edit without Play: it emits by its `EmitCount`, `EmitDelay` and `EmitDuration` attributes, 16 particles without them. Other values of a property: change them and ask again.
`rbx sc -p 1 --run 'VFX.hit(root().Position)' --frames-ms 0,60,120,250,500` shows what a script starts, counted from its start: a hit, or a change of the light with `0,500,1000,2000`. Without Play it runs in Edit. It films what the player sees, or with `--look-at` a side you choose. For real input use `inp -p 1 key E --frames-ms`.
These replies and `re` also tell what no picture shows: `sounds` in Play, counted from the same moment, and without `--look-at` in `motion.shake` when and how far the camera shook.
`looksWrong` names an effect that draws nothing and why, a texture that did not load, particles that vanish at once, a `Rate` above what Roblox emits, a SurfaceAppearance on something that is no MeshPart, a MaterialVariant that does not fit the part's Material, and a picture that is mostly pure white.
Low and high quality in one message: `gfx 1`, `sc`, `gfx max`, `sc`, `gfx restore`.

### What looks wrong

A picture of a running client, `sc --preview`, `dev set` during Play and `rbx ui PATH -p 1` check what is on the screen, and `looksWrong` in the reply names each fault with its path and number, worst first, six lines at most: text cut off, wider than its box or broken inside a word; something off the screen, cut by its parent or, windows too, under Roblox's own buttons and player list; controls or texts on top of each other; a button too small to tap on a touch device or hidden under a box; letters in the color of what is behind them or too small to read; a picture stretched or not loaded; something a few pixels beside its middle, row or column; an uneven gap; letters or an icon drawn beside the middle of their button.
`--look-at PATH`, and any picture after parts or models were added or moved in Edit, say what floats above the ground, is sunk into it, is inside another part, is all black, has no texture, did not load, shows its back to the spawn or has particles that show as black squares, and which joints of a machine cannot work: a constraint without its second attachment, on an anchored part or between parts that a weld holds already, points or axes that differ, a motor too weak for the weight it lifts, a wheel that rubs inside the body, a part joined to nothing. `--look-at` a folder, a map, also a stored one, or `Workspace` looks at every model and part in it. What floats unlike its kind or what is around it comes first, by its path and studs, then the usual gaps by kind. `looked` says how the rest stands, what only touches something beside it and what 2 seconds were not enough for; the same look again goes on with that. "Fix the floating props" means those that stand out: rough ground leaves many a little above it. `rbx bs PATH --ground --push` sets them down.
Fix each line or, when it is meant that way, leave it. New lines come first; for ten minutes one that was told is only named under `as told before`; `rbx ui PATH -p 1` tells it again. A reply without `looksWrong` found none of these; whether it looks good is still for you to see in the picture.

Captures target one window, not the desktop. Where the system lets Renium copy no window (Linux, a Mac without Screen Recording permission), `sc` takes the 3D view from Studio itself, in Edit and in `play -s`, with the game's interface but without Roblox's own (top bar, chat, backpack, prompts). A test client in a window of its own (`play -s --players N`) is not available there, and recordings have no video: take a picture after each action (`rbx inp click PATH shot a.png`). `rs` and `re` still tell what is wrong with the motion of what `--look-at` names and of a scripted camera.
A viewport resized mid-recording is fitted into the original canvas; `resizedFrames` reports it.
Recordings default to 60 FPS (`--fps 1..60`), 60 seconds (`--max-seconds 1..300`), quality 80 (`--quality 0..100`). Windows recordings above the background rate try to lift the frame cap and restore the prior mode on exit. If the helper fails, `frameCapWarning` accompanies the recording or input sheet. The video and review remain available. Check `achievedFps` from `re`.
With `throttled: true`, `note` says what was slow: fix it and record again. Never hand over a choppy clip or lower `--fps` to hide it.
On Windows `rs` also records the sound of the recorded Studio or Play client process: game and UI sound at the game's own mix, as an AAC track (48 kHz stereo) in the same MP4, in sync with the picture. Recordings on macOS have no audio track yet. `--no-audio` records video only and lists no sounds.
Sound is recorded while Renium's audio control keeps Studio silent (`rbx audio auto` in an unfocused Studio, or `rbx audio mute`): the speakers stay silent, the clip has the sound, and the audio mode is not changed.
Studio's own setting Only Play Audio from Window in Focus does not silence the clip either: while a recording with sound runs, an unfocused Studio is told it is the active application (the real foreground window does not change), so with `rbx audio off` its sound also plays on the speakers until the recording ends. The Windows volume mixer does not change the recorded level.
`re` returns `audio` (true when a track with captured sound was written) and, when sound was asked for and not captured cleanly, `audioError` saying why (it started late, packets were dropped, the encoder kept video only); the video is saved either way. Read both before handing over a clip that is meant to have sound.

### What was to be heard

`re` of a Play client answers `sounds`, on every system: a line for each sound with the seconds of the clip at which it played (the same clock as the frames), how often, its length, the volume at the player's ear and how far away it was. That volume counts the SoundGroups above it, the roll-off, and for an AudioPlayer the AudioFaders and AudioEmitters on its Wires; one that changes is listed over time, so a crossfade reads as one falling and one rising row.
With an audio track it answers `heard` too, measured from the sound itself: `lufs` (loudness of the whole), `peakDb`, `levels` (LUFS every `everySeconds`), `rightOverLeftDb` when it leans to a side, `hits` (the seconds at which something sets in) and `silent` (gaps). Compare `hits` with the frame at that time for the timing against the picture.
`soundsWrong` names what a player hears wrong or not at all: a sound that never loaded or set in late because it was still loading, an AudioPlayer whose Wires reach no output, the same sound twice at once, one cut off in the middle, clicks, crackling at full scale. Roblox shows nobody what `SoundService:PlayLocalSound` and `PlayOnRemove` play: those are in `heard` alone, here and after an input.

`rbx rf` tells the same of sounds without Studio, one line each: files (OGG, MP3, WAV, FLAC), asset IDs, the Sounds saved at a path at the volume they play with (`rbx rf SoundService`), and those a script names (`rbx rf src/PATH/Sounds.luau`). It names those far louder or quieter than the rest with the volume that evens them, those outside the SoundGroup they are kept in (`SoundGroup` has to be set, the parent does nothing), those no asset stands behind, and under `notPublic` those that play only in their owner's games. A saved recording (`rbx rf VIDEO.mp4`) has `heard` as well.
Never minimize a window whose behavior matters: the one you record, test or read from. Windows and Roblox throttle a minimized or fully covered window; only filler clients may be minimized. Leave the windows that matter behind your other windows (`rbx so` opens it that way; `rs` restores a minimized one without focus).

For an already running client:

```powershell
rbx rs -p 1
rbx inp -p 1 hold W 700
rbx re
```

`re` finalizes the recording; call it even after the duration limit. A recording ID stops only that one.

## Review what was recorded

`re` returns the video and a timestamped overview PNG in `review.path`.
Open that image with your image-viewing tool. A path in JSON does not mean you have seen it.
`sampled: true` means the overview omits frames; it cannot prove a brief glitch never occurred.

```powershell
rbx rf VIDEO.mp4              # the path re returned
rbx rf VIDEO.mp4 --page 1
rbx rf VIDEO.mp4 --page 2
rbx rf VIDEO.mp4 --frame 15
```

- Default: up to 12 frames spread across the clip, including its first and last frames.
- `--page N`: 12 consecutive frames, in order, with no gaps between pages. Read `nextPage`/`totalPages` to cover every captured frame.
- `--frame N`: one frame at full resolution, without labels obscuring it.

Frame/page numbers start at 1. PNG labels show frame number and elapsed time; JSON lists exact `timestampMs`, dimensions, and total captured frames.
Inspect full-size frames for small UI details; use every page when the whole recording matters.

Review images stay out of the project too, also for a video you named; `-o IMAGE.png` names one to keep.
`re` takes the same `--frame`, `--frames`, `--page`, `--at-ms` and `-o` options as `rf`. Select the moment you need when stopping; `--at-ms` counts from the start of the video, and `inp --frames-ms` from the input. For later review pass the returned MP4 path to `rf`. `re --no-review` saves only the video. If overview generation fails, `reviewError` explains why and the saved MP4 remains usable with `rf`.

## Device simulation

```powershell
rbx dev list
rbx dev set "iPhone 16 Pro"
rbx dev set "iPhone 7" "Samsung Galaxy A06" "iPad 10th Generation" --shot shop.png --read Shop.Panel Shop.Panel.AbsoluteSize
rbx dev off
```

Use this for mobile layout, resolution, or safe areas. In your own running test `dev set` switches the client in place: the open screen and the game state stay. `dev list` groups the names it takes by form; `dev status --details` adds scaling, density and the Player Emulator state. Without Play it changes the Edit view until `dev off`. A session someone started in Studio keeps its device.

Add `--orientation portrait` only when `StarterGui.ScreenOrientation` allows portrait. Several names run in turn. `--read`, `--result` and `--shot` read and capture each one once its screen is still (`shop-iphone-7.png`), `off` in the list is Studio without a device, and the last one stays. `--preview StarterGui.Shop` takes the pictures of a closed window, in Edit too: `rbx dev set "Samsung Galaxy A06" "iPad 10th Generation" off --preview StarterGui.Shop`. One entry per device comes back in `devices`, during Play with `looksWrong` for what is wrong on that one.

`--language de,ar` beside `--preview` (also on `sc`) shows the window in these languages with the texts of the place's LocalizationTables. `languages` in the reply names what is wrong in one of them alone (a text cut off, or grown over something else) and the texts no table has. The one picture has the last language, so name a right-to-left one last. `long` instead of a code is every text half as long again: it checks a window before anyone translated it.

The reply has the client's real `viewport` and `orientation`, and `inputCapabilities` (`touch` with several devices). `orientationNote` says that the game locks the orientation, `deviceNote` which device stands in for a known one this Studio lacks. `--details` on one device adds native dimensions and density.

With several clients `dev set`, `dev off` and `dev status` cover all of them, one entry each in `clients` (`shop-iphone-7-player2.png`); `-p N` picks one. `--device` reaches them a few seconds after they join, so a game that reads the input type at startup needs ordinary Play for it.

`play -s --device NAME` and `test --device NAME` start on a device. Restart with `play -r --device NAME` only when the game reads the input type at startup; a plain `play -r` keeps the session's device. Studio's own device setting returns when Play ends.

Resource limits are separate: see the performance guide.

## Capture a specific GUI

`rbx sc --preview StarterGui.Menu --preview-set Panel.Visible=true --preview-set Panel.Title.Text=Demo` (`Enabled=true` sets the screen itself) shows a clone without its scripts, captures and removes it. In Play (`rbx sc -p 1 --preview Shop.Window`) it takes the player's own screens, so those that scripts build too, as they are now. Overrides apply to the clone. A closed window in the path, or the only one of a screen, is shown open (`gui.opened`); where several are closed, the answer names what opens each. The answer reports whether persistent instances were touched.
`rbx sc -p 1 --like design/Menu.html` (or a picture) measures the screen against its design and names what is off; the data guide has more on designs.
`rbx sc -p 1 --crop Menu.Panel --annotate Menu.Panel.Play --wait-assets 5` reports viewport, inset, capture dimensions, scale, GUI bounds, click points and visible image readiness. `--wait-assets` waits longer for images than every capture does, up to five seconds without a number. A bounded wait still captures if images fail or remain pending. A verified viewport can be reused while its owner and layout match.

MCP includes the `re` overview and `rf FILE --frames 1,4,8` or `rf FILE --at-ms 0,100,250` image. Up to 12 frames fit a sheet. A large image returns a size notice and its file path. `audio status --global` before playback is a successful empty status. `re` answers `heard`, `sounds` and `soundsWrong` alongside track status.

`play -s --device NAME` answers with the `device`, the client's `viewport` and its `device.inputCapabilities`. Touch and keyboard may both be enabled. Label any test override as a fixture. For preroll support check `rbx dev status --details`, use Show Preroll Ad in Studio's Player Emulator when needed, then run `rbx test --client-until 'game:IsLoaded()'` to repeat the join. A loaded game alone does not establish that an ad played.

In MCP batches schedule `gfx restore` with the same place and player after the capture. An ordinary `gfx restore` restores the original settings across calls. `gfx restore` and `re` still run after a failed step. A recording without its `re` stays active; cancelling the call ends it. `re ID` always targets the ID you specify.
