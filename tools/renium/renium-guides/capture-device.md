# Pictures, recordings, sound and devices

A picture shows one state, a recording shows motion. When the user says what they saw, or that a change is not visible, do the same input as they did and look at the client. Values read with Luau do not answer that.

## Capture a picture: `rbx sc`

```powershell
rbx sc -p 1                                   # what client 1 sees
rbx sc --studio                               # the Edit view, during ordinary Play the play view
rbx sc --look-at Workspace.Dummy              # one thing from a free side; with -p 1 in Play
rbx sc --look-at ReplicatedStorage.Props --around    # every side of each thing in it, and what is wrong with their shapes
rbx sc -p 1 --visit '@Kind=lab' tag:Shop      # several places of a running game, wherever they are in it
rbx sc -p 1 --crop Main.Shop                  # one GUI element, every pixel; its path as answers print it works too
rbx sc --from spawn                           # what a player sees who stands there; also --from PATH
rbx sc --from 0,60 --look-at -300,-300        # X,Z alone is a player's eyes on the ground there
rbx sc thumbnail.png --look-at Workspace.Scene --from 10,6,20 --fov 50 --no-ui --size 1920x1080
```

- `--look-at` takes a part, model, folder, rig, effect or point, also a stored one such as `ReplicatedStorage.Models.Axe`, and shows the models of a stored folder side by side. A name that exists once needs no path. The player's camera stays as it is, so never move the camera yourself. A map so large that it is seen from far off is shown without the haze and fog of the place and at the best graphics level, and `view` says so.
- After you build or change a thing, look at it with `--around`. The picture has it from the front, the right, behind, the left, twice from above and twice from below, in even light. Of a folder it has six things, a row for each, and `--around 7` shows the next six; `view.note` names the rows. `looksWrong` judges all things of the folder at the first call: see [below](#what-lookswrong-tells).
- `--no-ui` hides the interface, `--lit` lights a dark place for the picture, `--annotate PATH` draws a border around an element.
- `--level 1` draws the picture as a weak device does, 21 at best, and puts Studio's level back. `sc --levels 1,8,21` shows them side by side.
- `--look-at`, `--from`, `--fov`, `--no-ui`, `--lit` and `--level` also work on `rs`, and on `inp` with `--shot` or `--frames-ms`.
- When `view.note` says that something hides the thing or fills the picture, take the picture from elsewhere. A room that nobody sees from outside is shown from inside.
- A client has nothing of ServerStorage. Look at what is kept there in Edit.
- A picture of a client waits up to 1.5 s for a still screen (`--no-settle` does not), and `--wait-assets 5` waits longer for its images.
- Give a file name only when the user should have the file. Without one it stays outside the project, and Renium removes it later.
- Through MCP you see the picture in the reply. From a shell open the file at `path`: a path alone is not a look at it.

## Several places of a running game: `--visit`

```powershell
rbx sc -p 1 --visit '@Kind=lab' '@Kind=hall' Workspace.Tower -o places.png
rbx sc -p 1 --visit tag:Shop tag:Shop                 # the nearest one and the next
rbx sc -p 1 --visit "Workspace.House @Kind=lab @Floor=2" --levels 1,21
```

- Use it for a map that a script builds at random, that streams, or that shows only what is near. It brings the player to each place, waits until all of it is there, takes the picture and puts the player back. You need no script that finds the place, no `go` and no wait. In Edit it shows the places without moving anybody.
- Name a place by its path or by what it is: `@Kind=lab` is an attribute, `tag:Shop` a tag, `is:Seat` a class, `name:Lamp*` a name and `Transparency>0.5` a property. `=`, `!=`, `<`, `<=`, `>` and `>=` compare, and `*` stands for any text. In one pair of quotes all have to hold, below the path written first. `--look-at` and `go` take the same.
- A place that is not in this game is named in `missing`, with what there is in its stead: `nothing in Workspace has @Kind=attic; Kind is office (12), hall (3)`. The other places are shown all the same.
- `visited` tells by the number under each picture what it shows and from where. A room is seen from inside, from the spot that shows most of it.

## The same view in several states: `--states`

```powershell
rbx sc -p 1 --from 0,6,20 --look-at 0,4,0 --states 'all on=setLamps(true)' 'dark=setLamps(false)' --levels 3,21 -o lamps
rbx sc -p 1 --visit tag:Shop '@Kind=lab' --states 'day=game.Lighting.ClockTime = 14' 'night=game.Lighting.ClockTime = 0'
```

- Each state is a name and the Luau that makes it, which runs as `rbx l` runs it: `setLamps` stands for what your game has. Every picture is taken once nothing changes any more but what always moves. Let the Luau wait (`task.wait(1)`) for what fades slowly.
- The pictures stand side by side with state, number of the place and level under them, 12 on a sheet. Where `-o` names a folder, each is there too at full size as `STATE PLACE LEVEL.png`. So a test of many places, lamps and levels needs no film and no script.
- The last state stays: name the usual one last.

## Does it still look the same: `--same-as`

```powershell
rbx sc --look-at Workspace.Map --no-ui before.png
rbx sc --same-as before.png
```

After the change it looks again from the same place and says `"same":true`, or names in `differs` what stands where the picture changed. Take both in the same Studio at the same render quality. In Play Roblox changes the quality by itself, shadows included, so take the first one with `--level 3`; the second has the same. `--same-as before.png --level 1` names what only better devices show. What moves by itself is left out. A picture without `--look-at` compares the interface. Kept as a check (`rbx do`) it proves the look after every later change.

## Capture a closed window with `--preview`

```powershell
rbx sc --preview StarterGui.Shop --preview-set Panel.Title.Text=Demo
rbx dev set "Samsung Galaxy A06" "iPad 10th Generation" off --preview StarterGui.Shop
rbx sc --preview StarterGui.Shop --language de,ar
rbx sc -p 1 --like design/Shop.html
```

- It opens the window on a copy, for the picture alone. In Play (`-p 1 --preview Main.Shop`) it takes the player's own screens, those that scripts build too. When several windows are closed the reply names what opens each.
- `--language` shows it with the texts of the LocalizationTables and names what goes wrong in one language alone. The picture has the last one. `long` makes every text half as long again, for a window nobody has translated yet.
- `--like` compares the screen with its design, an HTML file or a picture ([data](data.md) tells how to build one from HTML).

## Record motion: `rs`, `re`, `rf`

```powershell
rbx rs -p 1 --max-seconds 6
rbx inp -p 1 hold W 700
rbx re                        # stops, and answers with the video, up to 12 frames of it and what jumps in it
rbx rf VIDEO.mp4 --page 1     # 12 frames in a row; --frame 15 is one at full size, --at-ms 0,100,250 these moments, up to 48
rbx rf VIDEO.mp4 --jumps 2    # what changes at once in it, 8 on a page: page 1 has the largest
rbx rf BEFORE.mp4 AFTER.mp4 --at-ms 0,200,400 --crop 0.25,0.25,0.5,0.5    # films side by side, this part of them
```

- For one input `rbx inp -p 1 key E --frames-ms 0,100,200,400` does it all in one call.
- `jumps` names each place where a picture does not fit the ones around it: something is gone or there all at once, looks different for a frame, or changes and stays so. It finds that among things that fly about too, such as a swarm of which a part vanishes. It follows small things and the view as well and names motion that does not run on: what jerks back for a moment, turns round at once, stands and goes by turns, or stood and starts all in the same frame. Each line has the frame, the second, the area in the picture (`X,Y,WIDTH,HEIGHT`) and what happens, and `jumpsPicture` shows it before, at and after. The largest 8 are told. Look at all pages (`rf VIDEO.mp4 --jumps 2`) before you say that nothing pops: that takes the place of a script and of reading the film picture by picture. `--crop` keeps it to a part.
- Motion that `jumps` names is not always a fault: things that bounce turn round at once, and a walk or a dance may stand and go. Look at the area with `--frames` of some pictures in a row and `--crop`. It does not find a jerk of fewer than five points, of less than about a pixel, or of something that has no points to follow, such as smoke.
- What `jumps` leaves out: what fades within some frames, a single thing smaller than about a twentieth of the picture's width, and what vanishes behind the edge of something that moves. A cut you meant is named, and so is a thing that flies past close to the camera within a frame. On a slow computer Roblox changes the detail of textures and shadows by itself, which is named as a change that stays: `--level 3` keeps that out.
- `re` takes the same `--page`, `--frame`, `--frames`, `--at-ms` and `--crop` as `rf`. Call it also after the time limit (60 s, `--max-seconds` up to 3600; more is refused at once). Of a film over 5 minutes `motion` judges the first 5 (`judged`). `re --no-review` saves the video alone, `re -o film.mp4` puts it at that path, `re -o sheet.png` the picture of it.
- `--crop` takes pixels of the film, pixels of a smaller copy (`240,135,480,270@960`) or shares of it, and shows that part larger. `jumps` gives the area to use.
- Up to four films stand side by side, each row one moment of all of them. Without `--at-ms` it takes four moments that all of them have.
- `--at-game 1766860000.25` takes moments by `workspace:GetServerTimeNow()`: print that in the game where something happens, and find it in the film. `gameTime` in the answer of `re` and `rf` is from when to when the film runs by that clock.
- `level` in the answers of `rs`, `re` and `rf` is the graphics level the film was drawn at when it began, or `automatic` where Studio chose it and changes it with the load. Compare the looks of two films only at the same one.
- A film of a client also says in `looksWrong` when the player walked on the spot, and against what.
- Recordings run at 60 FPS and quality 80 (`--fps 1..60`, `--quality 0..100`). With `throttled: true` do what `note` says and record again; do not hand over a choppy clip or lower `--fps` to hide it. `picturesPerSecond` is there when pictures repeat in the clip, and says how many a second were new.
- While a recording runs, the game draws in step with it, 60 pictures a second as on a 60 Hz screen (30 for `--fps 30` on a computer too slow for that). So motion in the film is as even as in the game, and no script has to hold the frame rate. Take no FPS of the game meanwhile. While the user is at that window the game keeps its own rate for them. `uneven` is there then, or when this computer could not keep up, and says how far apart the pictures are in the game: do what it says before you judge motion in such a film.
- Pictures and recordings show the game's view, never the rest of Studio's window. `viewHidden` says for how long another tab covered it: the clip stands still meanwhile.
- `gaps` says where the film has no new picture for longer than usual, though `achievedFps` may be fine. Take pictures of a film by their time (`--at-ms`), never by counting frames.
- A film of a client ends with its Play. `re` still gives it, also after the next Play began. The next `rs` needs no `re` before it: it names in `note` where a film is that nobody ended.
- Never minimize the window you record or test: it draws hardly any frames. Leave it behind the others.
- `rs --look-at PATH` follows a thing that moves.

## Start at an event: `rs --when`

```powershell
rbx rs -p 1 --when 'Round.State == "Playing"' --max-seconds 4
rbx l 'Round.start()'
rbx re
```

The film begins right before the condition holds, 0.05 to 0.1 s at 60 pictures a second, so nothing is too late or cut off. It takes what `rbx wait` takes, a path on the screen too (`--when Shop.Window`), and watches from `rs` on, for up to 120 s (`--timeout`). `re` waits for it and for `--max-seconds` after it (10 unless given), and says so when it never came. What sets it off runs between the two.

## A clip to show people

```powershell
rbx rs -p 1 --size 4k --no-ui --max-seconds 30    # also 1440p, 1080p, 1080x1920 for a phone held upright
rbx inp -p 1 hold W 4000
rbx re
```

- `--size` has the game drawn at that size while it is recorded, whatever size Studio's window has, and then puts it back. The graphics level is that of `--level`, or the one you set with `rbx gfx`, or else the best. It works for `--studio` and with a device too. An interface with sizes in pixels gets as small as on such a screen: record at 1080p when that shows.
- The clip has 60 different pictures a second at even times. Play the scene at full speed and use the clip as it is. A game slowed down and sped up again, or frames blended for smoothness or motion blur, get a second outline around everything that moves.
- For a cut, copy the video where you can (`ffmpeg -c copy`), and encode it once at most, at the same size and 60 FPS.
- `throttled` means that this computer does not draw the scene that fast at that size. Take the next smaller one.
- Look at the fast parts in single pictures before you hand it over: `rbx rf VIDEO.mp4 --at-ms 1200`.

## Animations, rigs and camera moves

```powershell
rbx sc --look-at R15 --play ReplicatedStorage.Anims.Walk     # eight poses side by side
rbx rs -p 1 --look-at Workspace.Pet --no-ui                  # how it really moves in Play, until re
rbx rs -p 1 --no-ui                                          # how the camera moves
```

- `--play` takes a KeyframeSequence or CurveAnimation that was never uploaded, an Animation or an asset id, on a rig in the place or on a plain `R15` or `R6`. Given twice, it blends both.
- `looksWrong` judges every frame: sliding or floating feet, a loop that jumps, joints that snap or bend the wrong way, a limb through the body. `motion` has the length, the markers and the `AdjustSpeed` that fits the walk speed. Weight and character are for you to judge.
- A camera is judged without `--look-at`: cuts, walls it goes through, starts without easing, stutter, and in `motion.follows` whom it follows.

## Effects and hits

```powershell
rbx sc --look-at ReplicatedStorage.VFX.Hit --frames-ms 0,60,120,250,500
rbx sc -p 1 --run 'VFX.hit(root().Position)' --frames-ms 0,60,120,250,500
```

The first plays an effect alone, in Edit too, by its `EmitCount`, `EmitDelay` and `EmitDuration` attributes (16 particles without them). The second shows what a script starts, from the player's camera or with `--look-at`; without Play it runs in Edit. `looksWrong` says why an effect draws nothing. `sounds` (in Play) and `motion.shake` count from the same moment.

## What `looksWrong` tells

Pictures of a client, `--preview`, `dev set` and `rbx ui PATH -p 1` name faults of the screen: text that is cut off, overlaps, touches the sides of its box, is too small or hard to read, controls off the screen or too small for a finger, a list that hides that it goes on, a window that leaves half a button of the HUD showing, a card that vanishes under the mouse, stretched pictures, uneven gaps. Text is judged for a phone with a touch device and for a player's PC with `dev set "HD 1080"`. Text of the screen without a background is measured in the picture itself, against the world behind it there. `--look-at` a thing or a map names what floats, is sunk, lies in another part, has no texture, faces in one plane that flicker, and joints that cannot work. Fix each line or know why it is meant.

- New faults come first. Those already told are only named for ten minutes, and `rbx ui PATH -p 1` tells them again.
- `--around` also judges every face, from all directions, as far as a camera fits there: a place where one looks through a mesh because its faces are missing, turned inward or drawn on one side only; faces in one plane that flicker, of meshes and unions too; a part or a piece of a mesh that touches nothing else of the thing. What stands against a wall or on the floor is not named for the side nobody sees, and the undersides of a stored thing are judged too, because nobody knows yet where it will stand. Sizes and places are in studs from the middle of the part.
- `looked` names the parts whose triangles Studio does not give out, mostly meshes of other creators. Judge those in the picture.
- In an ordinary picture a place that flickers is named only when nothing hides it from that camera.
- In Play a picture of the world also says when the light was still changing or the camera stood inside a part or right before one: such a picture proves nothing about light or place, so take it again.
- A thing looked at by its path is named when all of it is one plain color, and a picture when a third of it is one glaring color.
- Of the world it also names large things that look solid and let players through, and particles that fly through a wall or a roof. In Play it compares with the server: "CanCollide is on on the server and off on the client" is a script on the client.
- Of a recorded camera it says when the view stays turned after a shake: add the shake to where the camera belongs, not to where it was the frame before.
- `re` names the faults of the screen that was filmed.
- `looked` says what a look at a large map has not reached yet. The same call goes on there.
- `as told before` names, by the end of their paths, faults that still stand and that an earlier picture told in full.
- No `looksWrong` means none of these faults. Whether it looks good you must see yourself.

## Sound

```powershell
rbx rs -p 1
rbx inp -p 1 click Main.HUD.Shop
rbx re                                       # sounds, heard, soundsWrong
rbx rf SoundService                          # length, loudness, hits and faults of sounds, without Studio
rbx rf src/ReplicatedStorage/Sounds.luau 9120386436 step.ogg     # the sounds a script names, an asset, a file
```

- `sounds` lists what played in the clip, when, how often, how loud at the player's ear and from how far. `soundsWrong` names what did not load, played twice, was cut off or crackles.
- `heard` is measured from the sound itself: loudness in LUFS, `hits` (the seconds at which something sets in, to compare with the frames) and `silent`, the stretches without a sound. Only it has what `SoundService:PlayLocalSound` and `PlayOnRemove` play.
- **Sound:** a recording has the game's sound also while Renium mutes Studio and while other windows cover it. Never unmute it to record: the user would hear it. On a Mac only a Studio without a window (`--headless`) records sound; with a window there is no sound track and no `heard`. Read `audio` and `audioError` before you hand over a clip that needs sound. `--no-audio` leaves it out.
- You need no recording to hear of a fault. A client listens to its own sounds for the whole test, and the next command that touches the test tells it once, as `[sound]`: what plays twice at once, is cut off, reaches no listener, is hardly heard because something else is ten times louder all the while, or is heard far off through a wall because nobody set its `RollOffMaxDistance`. Several sounds with the same fault share a line.
- `rf` and the upload of a sound name files that begin or end in the middle of their wave: these click each time they play.
- `rf` names sounds far louder or quieter than the rest with the `Volume` that evens them, sounds without the SoundGroup they are kept in, and in `notPublic` those that play only in their owner's games.

## Phones, tablets and screen sizes: `rbx dev`

```powershell
rbx dev set "iPhone 7" "Samsung Galaxy A06" "iPad 10th Generation" --shot --read Main.Shop Main.Shop.AbsoluteSize
rbx play -s --device "iPhone 16 Pro"
rbx dev list
rbx dev off
```

- `dev set` switches your running test in place, with the open window kept. Several names run in turn, each with its picture, readings and `looksWrong`, `off` among them is Studio without a device, and the last one stays.
- Without Play it changes the Edit view until `dev off`. A device set for a test ends with it.
- When the game reads the input type as it starts, begin with `play -s --device NAME` (one player): a phone or tablet then has only touch from the first line on, a console only a gamepad. In a test with several clients the device comes a few seconds after they join.
- With several clients it changes all of them, `-p N` one.
- A picture or recording has the device's whole screen, also when Studio's window has no room for all of it.
- `--orientation portrait` works only where `StarterGui.ScreenOrientation` allows it. `--resolution 1280x720` sets a size of your own, and the game lays its interface out for it. `sc --size` only cuts the finished picture. To compare two Studios, give both the same size first: `dev set "Average Windows" --resolution 1280x720 --scaling fit`.
- `--device` does not make Studio slower: see `rbx play -s --pf NAME` in [performance-profiler](performance-profiler.md).
- For a preroll ad use Show Preroll Ad in Studio's Player Emulator (`rbx dev status --details` tells its state) and join again. That the game loaded does not prove that the ad played.

## Render quality: `rbx gfx`

```powershell
rbx gfx max -p 1        # a client; without -p the Edit window
rbx sc -p 1
rbx gfx restore -p 1
```

For one picture or film take `--level` instead, which puts the level back by itself. Raise it when pictures are blurred or have no shadows. `rbx gfx 1` shows what a weak device draws, levels go from 1 to 21, and `rbx gfx` alone reads them. A level set while a test runs ends with it. A player with a window of its own (`play -s -p 2`, `--mode play`) has its own level: give `-p`. The game itself reads Studio's level, not this one. Any other stays in Studio's settings after it closes, so always restore it; `rbx status` tells of one under `graphics`. A restore runs in a batch even after a failed step.

## Linux

Pictures and recordings come from Studio's window on the desktop, also while it stands behind others. When it is on another virtual desktop, `sc` has the game's interface but not Roblox's own.

- A minimized Studio draws nothing: `sc` and `rs` bring its window back behind the others, without the focus, also when it is minimized during a recording.
- Recordings hear Studio through the desktop's sound server (PipeWire or PulseAudio); speakers it need not have. Without one there is video only, and `audioError` says so.
- From ssh or a service set `DISPLAY` to that of the desktop (mostly `:0`) before the first command.

## Mac

Pictures and recordings come from Studio itself, so macOS asks for no Screen Recording permission. They show every client, also behind other windows. A minimized one draws nothing.
