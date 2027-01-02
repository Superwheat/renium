# Changelog

## Unreleased

### New

- **`rbx play -s --fail-on-errors`.** Once the game's scripts raise an error, the start and every later command in that session still answer but exit with 1, so a script that filters or discards replies no longer measures a broken version.
- **A phone that is slow from its join on.** `rbx play -s --pf galaxy-a14` (or `--pf 4x`) starts a test whose players work that slowly from the first packet of their join, so loading screens and the first scripts of the game run as slowly too. `play -r` and `play --add-players` keep it, and `rbx test` takes it as well.
- **A fixed frame rate.** `rbx fps 30 -p 1` draws no more frames a second than that (5 to 500), as on a slower display or device, on Windows, Mac and Linux. Keys and the mouse answer as fast as so few pictures let them. The server of a player with a process of its own keeps its rate. It ends with the test.
- **Compare two versions of an event.** `rbx perf -p 1 --since LUAU --a LUAU --b LUAU` (or `--variant`) compares them over something that comes once in a while, such as a wave every 20 s: each run of it belongs to one of them, in turns. The answer tells the FPS of both with the noise of their difference, or says `no difference shown`.

### Fixes

- **Values that Studio does not keep stay in the files when Live Sync starts.** Where the files hold a value that Studio caps or rounds, and Studio had changed something else in that service, a start of Live Sync wrote Studio's value over it. It now leaves it as it is, as every push does.
- **A rename in letter case alone that was stopped halfway.** Where Renium or the computer was ended while it renamed `Door.luau` to `door.luau` beside other files, the next command could delete the script on Windows and Mac as it took the edit back. Now the script has its old name and text again. An edit that had come to its end stays.
- **`rbx ps FILE` for a script of a mapped folder whose service lost its store file.** It failed with "No such file or directory" since 0.7.8.
- **Edits while a moved script waits for its store.** Scripts moved on disk into a service whose store file is away lost their place in the old store with the next edit by command there. A script that Studio had deleted since then came back once the store did. Such an edit now waits and names the store, as `rbx ps` and `rbx pl` do.
- **A script that left a service whose store file was gone.** Where Studio then had it in both services and lost the new one, `rbx pl` wrote the old one into the store without its file, and the next push could delete it.
- **A script that you moved in front of one of its name in another service.** Where Studio had changed something too, the merge kept both scripts but lost the text of the second one.
- **Something you deleted or moved while a store file was missing could come back in the wrong service.** Where Git had taken one service's store file away, `rbx pl` puts back what the files have no more, as nothing tells where it went. What had stood right in a service could come back in another one. It comes back where it was now.
- **References to a script that left a service whose store file is gone.** When a script was moved to another service in the files and the old service's `instances/SERVICE.renium` was missing as Live Sync started, references to that script kept its old place in the files, also after the next push. They now name where it stands. In a place opened from its file, such a script could also take a number that another instance has in its new service, and the store could not be read any more.
- **`rbx test --offline` on a busy computer:** a run ends once it has worked for 120 s itself, whatever else the computer does meanwhile. What came until then is kept: results, prints, the test it was in and the line it was at. Before, all of it was lost.
- **Waits that never end in `rbx test --offline`:** the error names the line that waits, and says whether frames came meanwhile.
- **More members in `rbx test --offline`:** `Bone.TransformedCFrame` and `TransformedWorldCFrame`, the counts and times of `Stats` (0, with a note that nothing is drawn), base material overrides, persistent players, `GetAssetFetchStatus` and `CreateSurfaceAppearanceAsync`.
- **`rbx test --offline` takes a folder of a project's files without a project file**, such as a copy to try things in. `fake(module, value)` stands in for a module that others require, and `fps(120)` sets how many frames come in a second.
- **Test with players that ended as it started.** A start right after the last test could end after about 10 s with "The window of a player ended while it started". It now waits for a test server that is still closing, and a player window that Studio replaces no longer counts as a crash.
- **Working in another agent's trial.** Commands in a Play that another agent started with `--with` keep saying so. The note came once and counted as told even where a script had discarded it. A start that is refused because of another agent's Play now names the command that started it.
- **`rbx ck -- bash turn.sh` checks `--with`.** It refuses the folder or script that `rbx play --with` would refuse, and checks the syntax of the scripts it names.
- **"updated 18 agent guides" in copies of a project.** `rbx test --offline` leaves the guides alone.
- **A player whose window was minimized from its start.** `rbx inp click PATH` waited and refused with "is not drawn yet", a click on a position answered `ok` though nothing was pressed, and `rbx ui` left out what scales with the screen. Now the window comes back behind the one you work in, and they answer as usual. Applies on Windows.
- **Your mouse stays yours when you look at a test.** In a test that an agent started, a first-person game took the mouse to the middle of its view as soon as you switched to Studio. Now it takes the mouse only once you click into the game, and lets go when you leave. A game that leaves the mouse alone has your keys at once and plays as always. A test you start in Studio yourself behaves as before. Since 0.8.1 this happened more often, because tests with `--with` and `--random` run in the Studio you have open. Applies on Windows, macOS and Linux.
- **Frozen frames in `rbx play -s --join`.** Where one of Roblox's own scripts worked longer than yours in a frame that froze, the frame named no script. It names the busiest script of your game now.
- **Sound in time in films that start at an event.** In a film of `rbx rs --when`, the sound could come up to a quarter of a second late, where something had begun to sound just before the film.
- **A Play you started is yours.** `rbx play -x`, `play -r` and `test --push` of an agent ended it. They leave it running now and say so; `--users-play` ends it where you asked for that.
- **Studio goes on showing your view while an agent takes pictures.** `rbx sc` with `--look-at`, `--around`, `--size` or another view of its own showed that view in your window for some frames, and a part you dragged jumped with it. Applies on Windows, macOS and Linux.
- **Pictures add nothing to your undo.** What `rbx sc` and previews change in Studio for a moment could stand among the steps of Ctrl+Z, above your own last one.
- **Studio does not ask to save a place in which an agent only looked.** After `rbx sc` of something else than your view, closing Studio asked "Save changes?" though nothing was changed.
- **What you type arrives while an agent uses Studio's menus and panels.** Letters typed into a script at that moment could go to the menu.
- **A push leaves your place in an open script.** The cursor stays in its line when lines above it change, and a push, `rbx l` and the start of a test wait until you let go of a part you are dragging (8 s at most), so the drag is one step to undo.
- **After a test your script is in front again.** When an agent's test ended, Studio showed the 3D view instead of the script you were in. If you are playing in that test as it ends, the 3D view stays, so that no key you still hold goes into the script.
- **Questions in a Studio you opened wait for you.** Renium pressed buttons in some of Studio's windows by itself, also in a Studio it had not opened. And when `rbx so` puts aside work that Studio had kept after a crash, it says where that is.
- **No box about a plugin stays behind when its Studio is gone.** Renium removed Studio's "is not responding" box only when it named Renium. Now every one goes that the closed Studio had opened, whatever plugin it names. Applies on Windows and macOS.
- **Even motion in films:** while a recording runs, the game draws in step with it, so its pictures are equally far apart in the game. With a game at 100 to 170 FPS they were 10 to 24 ms apart instead of 16.7, and a film looked as if it had a low frame rate. In a Studio without a window, films at `--fps 30` were uneven too, 14 to 54 ms instead of 33. The mouse and the keys are answered as quickly as without a film. Where the computer draws too slowly for that, `uneven` in the answer of `rbx re` says so. While someone plays in that window themselves, their game keeps its own rate.
- **`jumps` names motion that does not run on.** `rbx re` and `rbx rf` follow small things and the view through the film and say, with second and area, where something jerks back for a moment, turns round at once, stands and goes by turns, or where many things that stood start in the same frame. Before, `jumps` named only what appears, vanishes or changes at once, so a swarm that jerked back and forth passed as good. It also names a flash of a single frame over a larger part of the picture while smoke rolls through it, which it missed.
- **The graphics level of a player with a window of its own.** After `rbx gfx set --play 3 -p 1` the level was gone as soon as anything asked the Edit window or another Studio on the same computer, for example `rbx play`, while `rbx gfx -p 1` still said 3. Lamps then drew their shadows again, and measurements of a weak phone were wrong. It now stays until the test ends.
- **`rbx gfx auto` in Edit holds.** Studio went back to the level it had saved within two seconds. In a Studio without a window it still does, and the answer says so.
- **A test that starts right after `rbx gfx`** draws at the new level. Within the first half second it could take the one that Studio had saved before.
- **A graphics level set in Edit while a test runs** ends with the test. It stayed in Studio's settings for good. `rbx status` now tells of a level that `rbx gfx` set and nobody put back.
- **Automatic graphics after a test whose player has a window of its own** come back. Where a Studio without a window keeps the level that it saved, `rbx status` and `rbx gfx restore` say so; `restore` only said `restored`.
- **A player slowed by `rbx pf` on a busy Mac** stays as slow as asked. Beside other Studios it was hardly slower than usual, 1.0 to 1.8 times in place of 4.
- **`rbx gfx` without `-p`, or Luau in Edit that sets a graphics level,** now says when the running player has a process of its own and keeps its level.
- **`rbx perf` says when the FPS are not those of a player.** In an ordinary Play the server and the editor work in the same frames; `ordinaryPlay` names the command that gives the player a process of its own.
- **Renium's own share of a measurement with many sounds.** It looked at every playing sound ten times a second, also while it measured and in players slowed by `rbx pf`, where that took a part of almost every frame.
- **A player slowed by `rbx pf` stays on one group of processors** on computers whose processors fall into groups with a cache each. The system moved it between them, and the same scene measured differently.
- **Film of a moment in which Studio stood still:** it is as long as what it shows. The pictures drawn right after it were spread out, so the film could come out a second too long.
- **Changes that Studio tells nobody of now come into the files.** The keys of a curve or a haptic effect, the entries of a `LocalizationTable`, the emotes of a `HumanoidDescription`, the attenuation of an `AudioEmitter` or `AudioListener`, the points of a `Path2D`, the values of a `StyleRule` or `StyleQuery`, and the materials of `MaterialService` were left out by `rbx pl` and Live Sync where nothing else of the instance had changed, and a push could write over them without a conflict. A push now also sets them in an instance that Studio has already; it used to say that nothing had changed.
- **A push turns a `WeldConstraint` on again** that somebody turned off in Studio, and `rbx cmp` tells of one that is off on one side.
- **Filters hold for pulls in every project.** In a project that maps no folders, a pull brought what `filters` in `renium.project.jsonc` keeps out of the files.
- **Rigs stay as the files have them when a push changes their joints.** Parts that a `Motor6D` or `Weld` holds could end up moved, or the joint's `C0` and `C1` other than in the files, when one push changed both. A push that Studio takes back leaves the rig where it was, too, and one that moves a single part of a rig no longer stops with "Studio changed Workspace while the filesystem transaction was staged", which told of the parts it moved along.
- **Examples of a `LocalizationTable` stay** when a push, `rbx bep` or `rbx ex` makes the table. Studio reads them under another name than it saves them with, so they arrived empty, and the next pull took them out of the files.
- **What you delete in the files goes in Studio.** A library with its own `default.project.json`, a folder described by an `init.meta.json`, and one with only data or model files stayed in Studio after `rbx ps`, and the next pull could bring them back. They go as well when their files go one after the other, as Live Sync sees them. What somebody put into such a folder in Studio stays, with the folder around it; a push deleted it along.
- **A new folder beside a README arrives.** `rbx ps` stopped with "Could not identify the previous instance" where a folder that had held only a README got data, a model or an `init.meta.json`, or a new folder held nothing but a library.
- **Scripts of a library whose project file goes or comes:** they keep their text in Studio. Where the instances of a library changed with its `default.project.json`, `rbx ps` made its scripts anew without their text and reported them as verified.
- **What you delete in the files right after an edit in Studio, under Live Sync,** goes in Studio too. About one time in five a script came back as `NAME.luau`, or a library stayed in Studio and came back into the files later.
- **First push of a folder that a project maps:** it goes through where Renium had made the store of that folder itself. Studio got the changes, but the command ended with "Refusing to remove root instance", and the next one did not know what was sent.
- **Values in stores of an older format stay.** Where Live Sync or a pull took in only what had come, gone or moved, values could be lost in a store that no newer version had written yet.
- **Part colors arrive as the nearest color Studio can hold.** A color value of 0.3 became 76 of 255 in Studio where a push changed it, and is now 77 as everywhere else.
- **A death told by `rbx inp`:** it is told also where the game destroys the character as soon as it dies. On a Mac without a window, about one in three was missed.
- **Pictures and films of a Studio window on Linux:** they show its view to the last row and column. In a maximized Studio they lay 4 pixels too far up and left, with a strip of Studio's frame at their edge, and `rbx sc --like` called everything in a design moved.
- **Waits in a test on a Mac without a window:** the time in which Studio does nothing is left out there too. `rbx wait 20s` took 20 s.
- **A test window that stands still while it opens, without a window:** `rbx play -s` closes it and starts the test again there too. On Linux it said that a session with 0 clients was running.
- **Values in `rbx test --offline`:** they now match Studio to the last digit where they were slightly off: seeded `Random` (`NextNumber` with limits, `NextUnitVector`), `Color3` (`ToHSV`, `fromHSV`, `Lerp`), `Vector2`, `UDim2:Lerp`, `BrickColor.new` of a color right between two, and, on a Mac, `math.noise`. `NextInteger` over more than 4 billion numbers was often one too high.
- **`HttpService:UrlEncode` in `rbx test --offline`:** it encodes `-`, `_`, `.`, and `~` as well, as Studio does.
- **Two gamepad buttons in one `rbx inp`:** in `down ButtonB key ButtonX up ButtonB` the game heard X before B, and the next button of `key DPadUp key DPadLeft` before the first was let go. Each now arrives in the order asked.
- **A saved place after a test:** it stays saved. For each test Renium wrote notes on the place itself, and taking them off again counted as a change, so `rbx play -x` and `rbx status` called the place unsaved in Rodium.
- **Long runs in a Studio without a window:** the place stays open for them. After 30 minutes without another command it closed in the middle of a longer `rbx l -t SECONDS`, or of a run that `--detach` had started.
- **A place whose Studio without a window ended:** it opens without a window again also where a command from another project folder opens it. There it came back in an ordinary Studio.
- **`rbx turn --copy --own` in a project open without a window:** the Studio of the turn opens without one too. It opened an ordinary Studio on the screen unless `studioHeadlessTurns` was set; `--window` still asks for one.
- **A folder with the id of another service's script**, as projects from older versions have them: `rbx ps` and Live Sync leave it a folder. After a Studio that ended by itself, they could stop with "has different classes for ReplicatedStorage/Shared".
- **`rbx tool` in a Studio without a window:** it says that Studio's own MCP program needs a window and how to open the place in one. On a Mac it looked for ten seconds and then told the user to press a button that is not there.
- **`rbx dev set` with a size that Studio does not show:** it says which size is shown instead. It reported success, for example for `4k` on a Mac without a window, where the screen stayed at 1920x1080.
- **`rbx lon --stop`** no longer adds that Terrain edits will not sync live and that it tries again, when live sync was stopped while it was still reading the Terrain.
- **3D thumbnails in `rbx oc`:** `asset thumbnail-3d`, `avatar avatar-3d` and `avatar outfit-3d` answer again; they asked an address where Roblox has none. `group status` and `matchmaking shutdown-all`, which Roblox no longer offers, are gone.
- **`rbx rs --quality` of 6 or less on an NVIDIA card:** it makes the smallest file. The card took the number for none at all, and the film came out larger than one at 95.
- **`jumps` of a film:** the edge of something that moves slowly is no longer named as a change all at once. At low graphics levels Studio draws it in steps of two pixels.
- **Keeping an instance whose contents the other side deleted.** When a decision (`rbx lon --resolve`, `rbx vcm --prefer`) keeps an instance that the other side deleted, it now keeps everything inside it, and references between those instances no longer ask again. It could come back empty.
- **A service that two branches added and one of them renamed:** a merge keeps it once, with what both put into it. The store held it twice, and each branch's instances stood in their own.
- **Instance deleted in the files and moved elsewhere in Studio.** `rbx pl` and `rbx ps` now report it as one conflict and both decisions work. A pull could undo the deletion or lose the moved instance after the decision.
- **Folder deleted below one of two instances of the same name.** In a Rojo project that maps folders, two instances stood side by side with one name, such as a Model and a Configuration, and the files had one of them, with its class in `init.meta.json`. When a folder in it was deleted on disk, `rbx ps` and Live Sync could delete the folder of that name in the other instance. Now it goes from the one that the files describe.
- **Script deleted with its folder after another script moved out of it.** Somebody moved a script out of a folder and deleted that folder together with the script above it: `rbx ps` and Live Sync kept the deleted script and its folder in Studio. Both are deleted now.
- **Script deleted in the files and moved in Studio.** `rbx pl` brought it back without a word where Studio had moved it into another service, or where another service needed merging in the same pull. It stays deleted now, and `rbx ps` asks about one that is in another service. The same holds for any instance where you first pulled only the service it was in, such as with `rbx pl ReplicatedStorage`.
- **`git stash pop` and `git checkout` after Git brought an instance back.** Studio gives such an instance a new id, and the next pull wrote it into the store, which Git then took for a change and refused to touch. New ids alone are no longer a change to Git.
- **Pull after older files went back to Studio.** Where a push sent values alone of files from before, such as those of an earlier commit, `rbx pl` left the `UniqueId`s of these files in the stores. They changed only with a later pull of something else in the same service.
- **Several cameras in `Workspace`, and another one than before is the `CurrentCamera` in Studio.** `rbx pl` wrote the values of the camera that the files had as the `CurrentCamera` over those of the new one. Each keeps its own now.
- **New instances in one of two alike folders.** With two empty folders of the same name and another instance of that name between them, a push after Studio was opened again could put what was new in the first folder into the second.
- **`rbx init --with git` when Git refuses.** It no longer leaves a `.gitattributes` in the folder.
- **VS Code warning about `studioHeadlessTurns`.** After `rbx cfg set studioHeadlessTurns true`, the extension no longer calls it an unknown setting.
- **Scripts with `const`**, which Roblox takes as a word of Luau now. `rbx ck`, edits, `rbx l` and `rbx test --offline` called them invalid. Renium's own Luau is 0.728 now, it was 0.709.
- **Single pictures of a film made on a Mac:** `rbx rf --frame`, `--at-ms` and the sheets show the one that was asked for. About every fifth time it was the one after it.
- **`rbx re -o film.mp4`** puts the film there. It ended the recording and wrote nothing at that path. With an ending that is neither `.mp4` nor `.png` it now refuses and the recording goes on.
- **`stand` for somebody who has just sat down:** they get up and the seat stays where it is. They stayed in it and took it along to the new place.
- **`getfenv()` and `setfenv(1, ...)` in `rbx l --edit`** mean the chunk that calls them, as in any script. What a chunk set that way was gone for it.
- **`rbx pl --export-all-properties`** is gone. It had no effect any more: a pull wrote the same files with and without it.
- **Settings of older versions in the editor.** The extension no longer refuses a settings file that still holds one that is gone, such as `playTeleportNative`.
- **Commit & Push in the editor works in a project without an `instances` folder.** It ended with "pathspec 'instances' did not match any files".
- **What the saved camera refers to**, such as its `CameraSubject`, stays the same instance in `rbx pl` and Live Sync. When Studio had added or removed instances before that one, another was saved in its place. In services with 4,096 instances or more, a BrickColor attribute of the camera also became a plain number.
- **Instances from a mapped model file, in a project file of Rojo's form.** Changing one offline names the file it comes from. It said that the instance was missing and that `rbx pl` would bring it.
- **Git in the editor for a project opened by another path.** Under a short Windows name (`C:\Users\SOMEBO~1\...`) or through a link to a folder above it, every Git action ended with "Configured projectRoot is outside the Git repository".
- **New modules with children in `rbx play --with`.** A module and the scripts below it, new or taken into a folder of its own, stand as in the project. The children could land in a folder of the same name beside it, so `require` found nothing in the module.
- **`rbx test --offline --with`** runs the tests with the scripts tried. It left the option out and answered for the project's. Options that only a Play has, such as `--setup` or `--net`, are refused instead of ignored.
- **Chunks that begin with a bracket**, such as `(require(me.Kit) :: any).SPEED = 2`, run in Play. They ended with "Expected identifier when parsing expression".
- **A kept check no longer fails over an error of Roblox's own scripts**, such as the chat or the player list.
- **`rbx play -r` after a start with `--with`** keeps the process of its own that `-p 1 --mode play` asked for, and with it the slowness of `rbx pf use` and the connection of `rbx net set`. It came back as an ordinary Play at full speed.
- **`rbx ck -- rbx perf ...` finds options that do not go together.** It called them right, and the command was refused afterwards.
- **A script in a folder of its own stays there.** Adding, renaming or removing something elsewhere turned `Touch/init.luau` into `Touch.luau` when nothing lay below it.
- **`rbx bb SERVICE --project-root FOLDER` is taken**, and a read with `--src` of a folder in another project finds that project.
- **Reference to a script whose `init.luau` is deleted while its folder stays:** when the folder holds a new script, `rbx ps` and `rbx lon` keep the reference on the folder. They emptied it in the files and in Studio without a word.
- **Model file with properties in a nested Rojo project:** a `$path` to a `.rbxm` or `.rbxmx` file beside `$properties` or `$attributes` made an empty folder of that name too, and a reference inside the model failed `rbx build` and `rbx wally` ("Reference selectors do not identify the same instance"). It is one instance now, as in Rojo.
- **New instances with a value that Studio clamps** (such as a new part 5,000 studs long): the push that brings them names the value, as a push of an edit does. It said nothing, and the next push or Live Sync start took it for a change of Studio and stopped with a conflict.
- **A value that Studio does not take holds up no push.** Studio never turns `Workspace.TouchesUseCollisionGroups` off again once it is on, and every push waited 30 seconds for it. The push now ends after a second and says what Studio holds.
- **Another value in a file for one that Studio clamps:** a push or Live Sync sends it when a project, model or metadata file gives the value, as when a store gives it. They stopped with a conflict between it and the clamped value.
- **Folder moved to another service in Studio at the moment a file is edited:** when the edit was in one of the two services, Live Sync could write only the other one. The files then had the folder twice or not at all, and every further sync could stop with "By the moves of both sides an instance would stand twice". It now takes both services together. Where only the text of a script in the folder was edited, `rbx lon` and `rbx pl` asked about a removal that never was. Now the script keeps your text and moves along.
- **Project file edited twice in a row under Live Sync:** Live Sync compares again when the project changes while it notes what it sent. It stopped with "Project file ... changed while Studio changes were being applied" until the next start. A folder that one edit takes out and the next maps again comes back to Studio.
- **Redo after an undo in Studio:** `rbx l` and other commands that only read no longer take away the steps you can redo. They did whenever one of Studio's own panels changed meanwhile, as Renium's does after each sync.
- **"Open scripts externally" after no editor opened a script:** the script goes to the editor again once it was closed in Studio, also when no other script was open there.
- **References inside a `.model.json`.** One to an instance that was added in Studio is still set after the next build: the file now gives that instance an `id`. Before, the reference came back empty. In a copy of such a file the references lead to the instances of the copy.
- **Projects in a temporary folder of a Mac:** one that is not trusted can no longer use folders of the system, such as `/etc`. Renium asked about that everywhere else.
- **Pull filters in model, metadata, script and project files:** what `filters` or a Rojo project's `syncbackRules` leave in Studio no longer goes into a `.model.json`, `.meta.json` or project file, and a script among it keeps its file and text. They held for the stores alone.
- **Markdown files mapped with an adapter:** a text that begins with a heading or a list no longer starts with an empty line, and a quote or a list item whose text is a paragraph stands behind its mark instead of on the line below.
- **Pull in a Rojo project with `syncbackRules`, or one with `filters`:** the next pull goes on with the copy of the project that the last one worked in. On Windows each copied every script three times, about 5 seconds with 3,000 of them.
- **A pull where Studio moved a new script's folder to where another new script of its name stands:** `rbx pl` keeps both files and names them. Before, the one that moved lost its text if an `rbx` command had put it into the store before.
- **A folder moved to another service in the files, where a new item in it goes before one of its name:** a script below the new one reaches Studio with its text. If Studio had changed something else meanwhile, a push could leave an empty copy of that script in Studio, and Live Sync gave its file another name.
- **References whose target came back under another name:** a push told of one that Studio could not take, as its target was missing there. Once Live Sync wrote the target's service again, the next pull emptied that reference in the files. It stays now, and the next push gives it to Studio.
- **`rbx lst --wait` on a Mac right after a file was saved:** it waits until macOS has told of that file. Before, it could say everything was in Studio while the file was not yet, and `rbx l` could run without it.
- **Pulls and pushes on Windows while a virus scan or another program reads their files:** every step waits for it for up to a second, and the error of one that stays held names the file. A file that such a program has mapped into memory is replaced at once, which Windows refused for as long as that lasted. Before, one could end with "Access is denied" and name no file. And when such a program held the note of a finished edit while you put one of its files back, the next command could take back the rest of that edit.
- **Files saved while `rbx ad watch` or the first build of `rbx build --watch` runs:** they are built right after it. Such an edit was missed until the next one.
- **Ctrl+C on `rbx build --watch` in a roblox-ts project:** the compiler it started ends too. It stayed running and went on writing `out` until its next message.
- **`rbx lkm` for a target that still stands at its old path:** the next `rbx lk` moves the script there. It went back to the old path, and the command did nothing. The copy of a package goes elsewhere with `rbx mv`, which `lkm` now says, and where none stands any more `lk` writes one at the new path.
- **New reference in Studio to an instance that `filters` or `syncbackRules` leave there:** `rbx pl` and Live Sync keep it, and it leads to that instance again. The pull failed with "no safe baseline value exists", or `rbx build` and `rbx cmp` failed after it with "Reference selectors do not identify the same instance".
- **Filter with `isA` alone:** `renium.project.jsonc` refused it with "has no matching condition". It matches the class and every class that inherits from it.
- **Time of day beside new instances in one push:** `rbx ps` no longer sends a new time of day and then says that nothing was sent because Studio changed it. It takes Lighting's two names of the time for one value again.
- **Removing what Studio did not take whole:** when Studio had not taken a value of an instance, for example one that the project's `filters` hold back, removing or renaming that instance in the files no longer ends in "Studio changed it and the files removed it".
- **Attributes and tags on a text file's instance:** in a Rojo project, an attribute or a tag set in Studio on what a `.txt` or `.csv` file makes went with the next edit of that file, and nothing said so. `rbx lst` and a pull now name it and the `.meta.json` to write it into.
- **Renaming a folder that holds a script and a data file:** in a Rojo project, `rbx ps` refused the new name of a folder with a script and a `.txt`, `.csv`, `.json` or `.model.json` file in it with "Could not identify the previous instance", and Live Sync could end over it. The folder is now renamed in Studio with everything in it.
- **`filters` that keep one value from Studio:** `rbx ps` named that value under `unsupportedProperties` and answered `verified: false`, each time anew. It is as the project says, so the push no longer names it. A push also no longer fails with "Editor deletedAttributes must not contain duplicates" where it takes an attribute away beside a filter.
- **`filters` that keep whole instances from Studio:** `rbx ps` failed with "was not deleted from Studio" or its like when the files removed, added or changed what such a filter names. It now leaves that in Studio as it is and in the files as they have it, and sends the rest.
- **Files that Git takes back while Live Sync is off:** after a push that named its files, such as `rbx ps src/ReplicatedStorage`, the next Live Sync start could put the pushed version back into the files without a word. It sends the files as they are now.
- **Live Sync beside such `filters`:** Live Sync took what a filter keeps from Studio for sent. After the next change in Studio it could bring an instance back into the files that they had removed. The files now keep their version, also over a restart of Live Sync.
- **A class that Roblox does not have:** `rbx ps` said "Native reader class is absent from reflection metadata". It now names the instance and its class, and the class too where Studio knows it but cannot make one.
- **Filters and `rbx ps --replace-studio`:** an instance that a filter keeps out of the sync also stays when it stands in a folder only Studio has. Before, that folder was deleted with everything in it.
- **Instance brought back for a reference:** the files removed an `ObjectValue`, Studio referred to it anew, and the decision kept that reference. It came back pointing at nothing when the files and Studio had each renamed or moved something on the way to its own target, or when `rbx pl` had brought such a change before the decision. It now points at the target where that stands.
- **Folders twice after both sides moved them:** with Live Sync off, the files renamed a folder or put something into it while Studio moved that folder to another service. `rbx ps` and `rbx lon` asked about a removal that never was, and the files' answer left the folder at both places. Now both edits arrive without a question. Where both sides moved folders into each other, Renium asks which one goes back, together with what else is open. The answer also goes through where both sides had moved something into the same folder of another service. Decisions that cannot be applied together are told as such, not as conflicts that "changed since" they were listed.
- **New script in place of one that Studio had deleted:** when Studio closed without saving that and its place was opened again, `rbx lon` and `rbx ps` could leave the old script beside the new one, with its text in no file and without a word. This happened where a folder of its name had become the new script. The new one takes its place now.
- **Folders twice or gone after both sides moved things between services:** with Live Sync off, the files and Studio each moved folders to another service, and one side also took something out of them, put something in or removed the folder it came into. `rbx lon --resolve` could then leave a folder at two places or drop what both sides still had. Now each instance stands once, and what goes back goes to where its folder is now. Where the decisions cannot all be carried out, Renium says so and changes nothing.
- **Windows installer without anybody to answer:** `install.ps1 -Interactive` ends with "Installation cancelled." once its input is over. It asked for the editor forever.
- **`rbx oc` and image uploads with `--project` on an experience of several places** use that experience. They took the project of the folder they were started in, and with it its universe.
- **`rbx fps unlock --global` with several Studios:** it could say that some windows could not apply it, where two of them needed Renium's helper at the same moment or one was just closing.
- **`rbx native-probe --studio` on a Mac:** it called every operation degraded, for it read Renium's small launcher in front of Studio. Now it reads Studio itself.
- **Clicks under Roblox's top bar:** `rbx inp click X,Y` and the other pointer inputs at a point there reach the game, and `throughSystemUi` in the answer names what was hidden for it. They failed with "The engine reserves this point", or hid a part of Roblox's interface that stood lower on the screen.
- **A link in a project on Windows that leads nowhere:** a pull copies it like any other. It ended with an error.
- **Values Studio limits, under Live Sync:** Live Sync did not say that Studio took a smaller value than the files have, such as a `Sound.Volume` of 50, where it came with a new instance, and a later pull could put Studio's value into the files. After the files renamed an instance with such a value, the next `rbx ps` stopped with a conflict that nobody had caused, and so did Live Sync when the files changed the value again while something changed in Studio. Live Sync now names the value with `rbx lst`, and it stays known when its instance is renamed or moved.
- **A call that an agent's client gave up:** asking Renium's MCP server for its rest answers at once; it waited for good. The server also goes back to its small size after such a call.
- **Players that join a running test on Linux:** while the sign-in was about to be renewed they start one after the other, and another Studio that opened at that moment counted as the player. The next one then started too early, which could sign you out.
- **Trying other scripts in an ordinary Play on Windows.** Once in a while `rbx play -s --with` and `--random` said that the scripts were in the test while the Play ran with the old ones.
- **Closing a place of another project.** When a command in one project's folder had worked in a place of another one with `--place`, and that place was then closed, every later command there without a place looked for the closed one. Now the project keeps its own.
- **`rbx rs --when` with `--place`.** It waited for the event in the project's own Studio, not in the one that it films. Now it waits in the one it films.
- **Links to folders on Windows.** Where a link to a folder had to go or was made anew, Renium stopped with "Access is denied". The link goes now, and what it leads to stays.

## 0.8.2 - 2027-01-01

This release opens all of Studio's own UI to `rbx sp`, updates Renium to Studio 0.751 with automatic API fetches, speeds up `rbx test --offline` (up to 20×) and Live Sync in Rojo projects, cuts macOS Studio memory by up to 1 GB, renames Headless Studio to Rodium, and adds event shadow tracking, screen-size measurements, offline timing, and `--with` testing for kept checks. It also fixes CPU-pinning, NixOS, dialog, recording, and sync/reference edge cases.

### New

**Studio UI, screenshots, and kept checks**

- **Full access to Studio's own interface.** `rbx sp` now works in Studio's menus, ribbon, panels, settings, and dialogs on Windows, macOS, and Linux: `rbx sp File` opens a menu and lists it, `rbx sp Explorer --shot` describes a panel and captures it, `rbx sp Properties click Name.Value text Wall key Return` edits a field, and `rbx sp --all` lists every window and command. Your mouse, keyboard, and focus stay untouched, windows opened this way stay out of sight until you switch to Studio, and Studio-drawn prompts (previously human-only) now show their text and answers.
- **Up-to-date Studio 0.751 API, updated automatically.** Pushes, pulls, builds, `rbx ba`, `rbx ck`, and `rbx test --offline` now know the classes, properties, methods, and enums of Studio 0.751 (including 48 new classes and 277 new properties). When a newer Studio comes out, Renium fetches what it added within the hour, or immediately when a file names something Renium does not know yet. Numbers in previously unknown properties are no longer left out of built places. The first `rbx pl` after the update adds the new properties to the store files where your place has them. The Properties view and insertable object list in the editor extension are updated too, though those two update only with a Renium release.
- **Capture multiple states in one call.** `rbx sc --states 'dark=LUAU' 'bright=LUAU'` captures the same view across states (including with `--visit` and `--levels`), waiting for each to settle. Passing a folder to `-o` writes each image as its own file.
- **Try changes on kept checks without touching the project.** `rbx do shop trade --with FOLDER` runs kept checks against changed scripts while leaving the project, Studio, and stored check expectations unchanged.

**Performance and offline tests**

- **Track lamp shadow redraws during an event.** `rbx perf changing -p 1 --since LUAU` follows a moment of the running game, reporting per half second how many lamp sides are redrawn and what caused them, plus what to stop and in which order (including when multiple objects reach the same lamps).
- **Measure at player screen sizes.** `rbx perf -p 1 --seconds 5 --size 1440p` draws the view at that size while measuring. `rbx dev set` and `play --device` accept `1440p`, `4k`, and `1920x1200` too.
- **Time code without Studio.** `took(f)` and `took({ old = f, new = g })` in `rbx test --offline` measure wall-clock time, alternate between versions, and print milliseconds with their noise.
- **Editable meshes, images, and messaging in offline tests.** `EditableMesh` and `EditableImage` work in `rbx test --offline` (scripts can draw, read back, and build parts from them), and `MessagingService` reaches scripts inside the test.
- **Roblox-only methods fail in `rbx test --offline` as in a game.** Methods that only Roblox's own scripts may call now fail as they do in-game, such as `EditableImage:DrawTriangle()` with `lacking capability RobloxScript`.

### Improvements

**Rodium, speed, and memory**

- **Headless Studio is now called Rodium.** `--headless` opens it under both the new name and the old one so existing installs keep working, and settings stay as they are. Rodium lives at [github.com/Superwheat/rodium](https://github.com/Superwheat/rodium).
- **Up to 20× faster `rbx test --offline`.** Long-running code (such as pixel-by-pixel lighting) compiles to machine code while running: a 97 s test finishes in 5 s and an 8 s test in 1 s, while short tests finish as quickly as before. With `took`, only scripts marked `--!native` compile to machine code, matching Roblox.
- **Live Sync brings edits to Studio in up to half the time (Windows, small Rojo project).** A new script reaches Studio in 75 ms (was 130), a renamed one in 110 ms (was 210), a deleted one in 90 ms (was 145), a `.meta.json` value change in 80 ms (was 210), and 60 scripts at once in 340 ms (was 500). A single script edit stays at about 55 ms.
- **Up to 20× faster Live Sync on large Rojo projects.** With 900 scripts, a new, renamed, or deleted script now takes 0.1 to 0.25 s (was 1 to 4 s). The first edit after starting Live Sync no longer waits for a service copy because Live Sync prepares it while idle.
- **No full recopy after a pull in mapped Rojo projects.** In Rojo projects that map folders, every push and live edit previously copied all files again once a pull had run in the project. On Linux with 3,000 scripts, a Live Sync script edit now reaches Studio in 0.08 s (was 0.12 s), a new script in 0.14 s (was 0.22 s), a rename in 0.26 s (was 0.32 s), a deletion in 0.17 s (was 0.32 s), and 60 scripts at once in 0.15 s (was 0.19 s). Windows gains the most, and pushes with `rbx ps` gain too.
- **Faster Live Sync edits alternating between services.** In a project with 3,000 scripts in one service and a `.meta.json` file (median save-to-Studio): on macOS, alternating edits take 0.32 s in the large service (was 1.39 s) and 0.22 s in the small one (was 0.82 s), and the first edit in the large service after `rbx lon` takes 0.31 s (was 0.61 s). On Linux, alternating edits take 0.4 s (was 0.7 s) and 0.26 s (was 0.43 s), and the first edit takes 0.41 s (was 0.53 s). Windows gains the most.
- **Up to 1 GB less Studio memory on macOS.** On a large game, Studio uses 2.5 GB right after opening (was 3.2 GB) and 3.2 GB after 16 consecutive tests (was 4.3 GB), with the same test start speed and smoothness. Applies to each Studio started after updating.
- **Shared-machine protection during measurements.** While a Studio is being measured, type checks, offline tests, `rbx cmp`, `rbx rf`, and `rbx perf analyze` use at most an eighth of the processors so agents sharing a machine do not skew each other's timings. With 16 such tests running alongside, a 6.5 ms CPU frame measures 6.6 ms (was 7.8 ms).

**CLI output, scripts, and performance tools**

- **Result on the last line of `rbx l` and `rbx lc`.** `note:` and `hint:` lines now print earlier on stderr so `| tail -1` and scripts get the value; errors with a stack trace repeat their message as the last line.
- **Single format for `rbx l -o FILE`.** Strings write verbatim, everything else writes as one line of JSON, `--output-mode json` works with `-o` for exact numbers, and printed lines stay out of the file.
- **Run commands beside a slow shell chunk.** From a shell, commands to a player or the server proceed alongside a chunk running longer than 1 s instead of waiting for it to finish, and `wait` checks its condition meanwhile. MCP steps keep their order.
- **Clearer `rbx test --offline` errors.** Reports the nil expression (`lamp.on` is nil), and failed module loads name the requiring script, line, and intermediate modules.
- **Real cached answers in `rbx ck -- bash turn.sh`.** Commands previously run from a script return their earlier answers, and `--say` also writes `-o` files.
- **`rbx ps A B C` sends existing files.** Missing files are listed in `notFound` instead of aborting the push.
- **`rbx pl` notes when Live Sync beat it.** When a pull finds nothing new, `note` names the files Live Sync just wrote.
- **Function scopes, longer lists, and `--each second` in `rbx perf analyze --scope`.** `--scope Pets.step` measures a script function, and Renium's own chunks no longer appear beside game scopes. `--scope` now accepts lists up to 4,096 characters (was 256, with longer ones refused), and `--each second` prints one line per second (previously only a number of seconds was accepted).
- **`rbx perf stop` refuses to answer twice.** When no recording started since the last stop, it is an error instead of the old numbers; `--capture ID` reads that recording again.
- **Report unreachable Roblox assets during tests.** When Roblox cannot be reached, the next answer reports how many meshes, pictures, and sounds are missing (previously only console warnings).
- **Richer `jumps` and `gaps` in film reviews.** `jumps` now detects disappearing or appearing items inside moving groups (such as swarms) and color-only changes, even at low FPS on slow machines. Lists the largest 8 first (was 4 total), and `rbx rf FILM --jumps 2` pages to the next ones. `rbx re` and `rbx rf` report unusual picture pauses under `gaps`.

### Bug fixes

**Studio, performance, captures, and Linux**

- **Longer test start wait under heavy load.** `rbx play -s` and `rbx test` wait up to 4 minutes (was 60 to 90 s) when the computer is overloaded and Studio is still loading the test.
- **Untitled Studio windows no longer block other projects.** With one open (such as Roblox's own windowless Studio), commands in other local-place projects no longer fail with "Could not read Studio's window name"; such a Studio counts only where it could hold that project's place.
- **`rbx perf` no longer pins Studio to a sleeping CPU half.** On two-half processors, Windows can put one half to sleep (including the larger-cache half). In 0.8.0 and 0.8.1, `perf` and timed chunks pinned Studio to the larger-cache half regardless; when it slept, rounds of frame work took four times as long and FPS read too low. They now pick an awake half and note if it falls asleep mid-measurement.
- **Consistent CPU half across measurements.** Ended test player windows no longer stay counted on a processor half and push the next measurement onto the other half. Timed chunks with a long `--lifetime` also release the processors as soon as the test stops.
- **Accurate lamp list in `rbx perf changing`.** Names lamps using the engine's own rule instead of listing all lamps within 130 studs.
- **Test windows stay lightweight on hover.** Moving the mouse over a test window behind another one no longer loads Studio's own panels (which could stall the game for half a second mid-measurement).
- **`rbx sc --no-ui` skips UI image waits.** Stops waiting for interface images it does not capture.
- **Client recordings end cleanly with Play.** `rbx rs` can start a new recording without calling `rbx re` first (was refused with "Recording conflict").
- **NixOS and read-only Linux installs.** Renium's Windows helper copies into Studio's Wine prefix again instead of failing with "renium.exe cannot be written: Permission denied" (which left Studio on the plugin alone and prevented `rbx play -s --saves copy` from starting). `rbx so --headless` also finds Rodium (or an older Headless Studio install) when it is only on `PATH`.
- **Longer `rbx ai` wait on slow connections.** Waits up to 13 s for Roblox (was 6 s) and says plainly when no answer arrives.
- **Cleaner daemon stall and timeout messages.** Unresponsive-daemon messages no longer blame the waiting command itself, and daemon stall logs (>1 s) list only commands actively running (`open=`) instead of blaming the idle change-waiter during game or test-start stalls.
- **Killed pushes recover immediately.** After Renium is killed mid-push, the next command rolls it back immediately instead of failing for 2 minutes with "Another editor transaction is already active".
- **`rbx status` while opening a place without a window.** Stops advising `rbx setup` for a place that is still opening headless while Studio has another project open.

**Studio's Renium panel**

- **"Syncback properties" and "Only code mode" hold back everywhere.** With either switch set in Studio's Renium panel, held-back Studio edits no longer slip into the files during the next script edit in Live Sync, at Live Sync startup, or with `rbx pl`. They stay in Studio until the switch changes, then arrive at once. Under "Only code mode", an instance without a script moved in Studio to another service stays at its old place in the files, and once something with a script is placed below it, the files take it over at its new place and only there. `rbx pl` reports where edits were held back, `--replace-local` takes all, and edits where files changed the same thing ask.

**Rojo projects and files that share a name**

- **Files that share a name work in Rojo projects.** `Shop.luau` beside a `Shop` folder, `Shop.client.luau`, or `Shop.json` stays its own instance (matching Rojo) in Live Sync, `rbx ps`, `rbx pl`, and sourcemaps, instead of stopping the push or replacing one another. Limit: two scripts of the same name and kind with no children inside them (such as `Shop.luau` beside `Shop/init.luau`, or beside a nested-project library that is a single script) are not sent when one is new and Studio already has the other, because Studio cannot tell them apart; Renium names both files, and renaming or deleting one sends the rest.
- **Deleting a module's folder from files.** `rbx ps` removes the whole folder from Studio instead of leaving an empty `Folder` behind.
- **Deleting `.model.json` or `.meta.json` in a Rojo project mapping a whole service.** `rbx ps` removes what that file added from Studio instead of reporting a Studio change and leaving it there.
- **Deleted script values cleaned from `instances` in Rojo projects.** After `rbx ps`, the script's attributes and other values are also removed from `instances` files, so a new data file with the same name no longer inherits them and fails with "Could not identify the previous instance".
- **Empty folders in Rojo projects.** `rbx ps` creates new empty folders in Studio and removes deleted ones instead of returning "unchanged".
- **File saved beside a new folder.** Live Sync sends both instead of missing a `.txt`, `.csv`, or other data file saved at the same moment until the next edit.
- **New script after deleting a data file.** In projects mapping whole services, Live Sync sends new scripts right away instead of skipping them until restarted.
- **Script file with a changed extension.** When a script has attributes or other values of its own, `rbx build` and `rbx tr` follow a rename from `Shop.server.luau` to `Shop.client.luau` or `Shop.luau` immediately instead of keeping it as a server script.
- **Folder with its own `default.project.json` beside a same-named script or data file.** Both appear in builds and in Studio (matching Rojo) instead of failing the whole service build.
- **Attributes on such folders or folders gaining an `init` file.** Builds keep the module its files define instead of `rbx build` writing a plain `Folder` after `rbx tr` (breaking `require`). A project-assigned name like `Client` for a `client` folder also stays `Client`.
- **New `Shop.lua` beside `Shop.luau`.** `Shop.luau` keeps its attributes instead of transferring them to the new file.
- **`rbx bs` turning nested Rojo libraries into plain Folders.** In a Rojo-format project, when a mapped folder held a library with its own `default.project.json`, editing anything in that folder with `rbx bs` (even one attribute on another script there) turned the library into a plain `Folder` and broke `require` on it. The library now stays a module, and its files and the rest of the folder stay unchanged.

**Sync, scripts, references, and older saves**

- **Script files read by another program mid-replace on Windows.** When another program read a script file at the exact moment Renium replaced it, that pull failed and every later Studio script edit took 0.6 s instead of 0.16 s to reach the files (7 s in a 3,000-script project) until Live Sync restarted. Renium now waits for the other program.
- **Deleted or moved folder with an `init` file.** Deleting or moving the whole folder no longer leaves an empty `Folder` of that name in Studio (unless it holds Studio-only instances).
- **Folder with only an `init` file moved into another folder.** Live Sync no longer nests the file repeatedly (`Kept/Shop/Shop/Shop/init.luau`) and now sends the move to Studio.
- **Folder renamed on disk and in Studio with a missing store file.** `rbx pl` keeps one folder instead of duplicating it, and the next push or Live Sync asks which name to keep, including when other `instances` files were edited or are missing.
- **Single-file push or post-reopen push rebuilding an instance.** Rebuilding a union with another shape or an instance with another class updates cross-service references to the new instance instead of leaving them broken.
- **Script moved out of a service whose store file is missing.** Stays the same instance with its attributes and updated references instead of `rbx ps` and `rbx lon` creating a duplicate and removing the original once the store returns.
- **Deleted in Studio, edited in files, with renamed reference target.** `rbx pl` keeps the instance pointing at the target's new name instead of the old one (which failed to resolve in builds).
- **Pulled edit reverted by Git, then older save.** A Studio edit that was saved and pulled no longer overwrites files after Git reverts it and Studio reopens that save (previously happened when another instance in the service had been deleted or moved in Studio before the pull).
- **`.renium` deleted while Studio is open (e.g. `git clean -fdx`).** The next `rbx ps` still knows the last sync and sends all edits instead of refusing with "no sync of these yet".
- **Reference to a target Studio lacks yet.** `rbx ps -s` and single-file pushes keep Studio's existing target instead of emptying it (for example when Studio renamed the target and Git restored the old name), and no longer stop with a conflict claiming Studio removed the target when it is new in the files of another service; the push goes through, Studio keeps the old target, and the answer names the value and the `rbx ps` command that sends the rest.
- **Reference added in Studio during cross-service folder swap.** `rbx lon` writes the target's new path instead of the pre-move path.
- **Reference to a target that moved into the same service.** The file no longer keeps the old path after a start (which the next pull then rewrote).
- **Folder with copied and edited scripts moved on disk, then older save.** Reopening a save from before the copies no longer makes `rbx ps` confuse neighboring scripts and delete one's file.
- **Same-named scripts under a renamed folder.** When Studio had a same-named script left alone by `rbx ps` beside a file script and the folder was renamed in files, `rbx ps` no longer swaps their texts in Studio.
- **Reverted `rbx pl -s` after a cross-service Studio move.** After pulling only the old service and reverting files via Git or `rbx rev`, the next `rbx ps`, `rbx lon`, or `rbx pl` keeps one instance where Studio has it (with Studio edits) instead of leaving it in both services.
- **Duplicate entries in push review for Workspace or Terrain.** When a push changed several values in Workspace or Terrain, the push review listed and counted some of them twice and could ask for approval too early. Each now counts once.
- **Unknown enum values stored as numbers.** An enum value that an earlier Renium did not know and stored as a number is now written to properties closed to scripts again instead of being refused by Studio during a push.
- **Pull of a folder renamed in Studio while files have unsent moves.** `rbx pl` also updates references to that folder in services it does not pull, instead of leaving the old path.
- **Script deleted in both files and Studio (mapped Rojo projects).** In Rojo projects mapping folders such as `src/shared`, `rbx lon` and `rbx ps` no longer stop at a conflict over a script deleted on both sides since the last sync, and `rbx lon --prefer editor` no longer fails with "Failed to read external source".
- **Attribute or child added in Studio to a deleted script (mapped Rojo projects).** In Rojo projects mapping folders such as `src/shared`, `rbx lon` now asks which side stays (as in other projects) instead of silently deleting the script with its new attribute or leaving a `Folder` in its place; `rbx ps` no longer drops the attribute silently either.
- **Studio edit of a file-moved script reverted by Git, then older save.** After `rbx lon` pulled the edit, Git reverted it, and Studio reopened the save, the edit no longer overwrites files; `rbx ps` also no longer leaves it in Studio silently.
- **Script in a folder whose place a script takes on another Git branch.** After switching between two such branches, `rbx ps` and `rbx lon` put the script inside the script holding that place now instead of creating a second folder of that name in Studio.
- **Reference in unsent files to an instance renamed or moved in Studio.** When Studio renames or moves something, `rbx pl` now writes the new path into references in the files that were not sent to Studio yet (such as one just set with `rbx ba`), and when both sides changed something else in the service holding the reference. Before, the files kept the old path, leaving the reference empty in a place built from the files.
- **New script in the folder of a removed one.** When files removed a script or folder in which Studio added something new, and files added a new script in a folder of that name, deciding for Studio's side keeps one instance holding what both sides created instead of leaving two of the same name or failing the push.
- **Reference to a file-moved instance whose old place another takes.** When Studio also renamed a folder above it, `rbx ps` and `rbx lon` keep the Studio reference pointing at the moved instance instead of retargeting it to the new one.
- **`rbx ps` and `rbx lon` hanging on a deleted script.** When Git restored the `instances` file a script had moved out of (leaving it in two stores) and the script's file was then deleted, those commands no longer run forever; the script is removed from both stores.
- **Edit below a script moved to another service, then older save.** When files moved the script and a Studio edit below it was pulled and sent after the last save, `rbx ps` sends that edit again after Studio reopens the save instead of letting the next `rbx pl` remove it from the files.
- **Two references to a removed instance decided differently.** When one decision kept its reference (bringing the instance back), `rbx ps` and `rbx lon` now keep the other reference's target too instead of emptying it.
- **Reference to something Studio renamed while its `instances` file was missing.** `rbx pl -s` on that service now updates references in other services to the new path instead of keeping the old one (which could point at a different instance Studio placed there).
- **Reference to a script moved into a service whose `instances` file is missing.** After Studio reopens an older save lacking the script, `rbx pl` no longer clears the reference's target (letting the next `rbx pl` overwrite it with Studio's old one).
- **Copied script in a folder renamed on disk, then older save.** When the original script had moved too and Studio reopened a save from before the copy, `rbx ps` and `rbx lon` keep each script with its own file instead of mistaking the copy's file for the original's and deleting it.
- **Reference in an older `instances` file restored by Git.** When Studio had renamed the target since and the files had something new under the old name, `rbx lon` now updates the reference in the files to the target's new name instead of leaving it on the new instance.
- **Script copied on a Git branch lacking a service.** When that service holds a script with the same text in Studio, `rbx ps` and `rbx lon` now create the copy as a new script and leave the service's own script in place instead of moving it over.
- **Same-text scripts moved on disk before an older save.** When Studio reopens an older save, `rbx ps` and `rbx lon` now track each script by the text it last held instead of mistaking a script sent after that save for another and losing its attributes.
- **Item deleted in Studio after reopening a save of a file-moved folder.** When an item was added in Studio to a folder and saved, files then moved that folder to another service and `rbx lon` synced both, and Studio later reopened that save and deleted the item there, the next `rbx lon` no longer puts it back in Studio; it stays deleted.
- **`rbx pl` picks up plugin-unreadable properties after `rbx prop`.** Properties such as `Workspace.PhysicsSteppingMethod` and `FluidForces` now arrive in the files after `rbx prop` sets them instead of keeping the old value until the place reopens.
- **`rbx prop` on `Lighting.LightingStyle`, `Workspace.ModelStreamingBehavior`, and similar properties.** Setting these now works without `-o` and accepts value names alone (such as `-j '"Realistic"'`), instead of failing with "Invalid native root writes".
- **Saved additions in an unpulled service deleted after a single-service pull.** When `rbx pl ReplicatedStorage` (or another single-service pull) also wrote a changed reference into the file of a service no pull had read yet, items saved in Studio inside that other service could be deleted silently as soon as Studio reopened the place without saving. Those items now stay.
- **New nested Rojo library skipped after a push conflict and `rbx bs`.** In a Rojo project, a new library (nested project) in the files stopped being sent to Studio once a push had ended in a conflict and `rbx bs` had run afterward. It is now sent.
- **First command failing on history snapshot.** Rarely, the first command in a project stopped without changing anything with "No file was changed: the history could not keep what the files hold". It now goes through.
- **`rbx lst --wait` reporting synced before a just-saved script reached Studio.** A script saved right after starting Live Sync could still be missing when `rbx lst --wait` reported everything was in Studio (6 of 240 starts in 0.8.1 with four Studios open at once; none of 240 now).
- **Deciding for Studio after a cross-service move into a folder Studio deleted.** When a folder (or script) was moved to another service in the files while Studio deleted the folder it went into, choosing Studio (`rbx lon --resolve ID=studio`) deleted it on both sides whenever its old folder had held nothing else and was gone from the files too. It now returns to its old place with everything in it, and the conflict message says so.
- **Deleting one of two same-text scripts and renaming their folder.** When files deleted one of two scripts sharing the same text and renamed their folder, `rbx ps` and `rbx lon` could delete the surviving script (along with its attributes) in Studio and leave the old folder behind. The deleted script is now removed and the folder is renamed.
- **Folder moved inside its own descendant via another service.** When a folder ended up inside something it held by way of another service (the child moved to another service first and the folder followed into it), `rbx pl`, `rbx ps`, and `rbx lon` stopped with "Cannot set Parent to the instance itself or one of its descendants". The folder now returns to its own service with what it holds; no folder is lost.
- **Opposite folder moves stopping `rbx pl` with a parent cycle.** When files took a folder out of its parent while Studio moved it elsewhere and put that parent inside it, `rbx pl` stopped with "Settings bytecode hierarchy contains a parent cycle" and kept failing on every later pull. The pull now goes through.
- **Script edited on both sides in a folder renamed in Studio, then older save.** When Studio saved the edit and the rename, had other unsaved changes at the next `rbx pl`, and then reopened that save, `rbx ps` and `rbx lon` overwrote Studio's edit without asking, also when the script had moved to another service in the files. They now merge both edits or list the script as a conflict.
- **Script in a renamed folder that looks like another missing one.** When the folder was renamed on disk while another script's file was gone, and the script inside had the same or a similar text as that one, `rbx lon` and `rbx ps` deleted its file and removed it from Studio. It now stays with its folder.
- **New script under the old name of a renamed one.** After renaming a script or a folder with an `init` file on disk and running `rbx pl`, a new script written under the old name was deleted by the next `rbx pl` if Studio had changed anything in that service. It now stays and `rbx ps` sends it.

## 0.8.1 - 2026-12-31

The two biggest additions are parallel project copies for agents sharing a game (`rbx turn --copy`) and support for Headless Studio. This release also lets `rbx test --offline` run most game code, adds pre-flight command checks and keyless `rbx oc`, speeds up `rbx collab join` and `rbx ck --types`, and fixes Studio dialog, graphics, and sync edge cases.

### New

**Parallel agent work, offline tests, and checks**

- **Agents sharing one project try their work side by side.** `rbx turn NAME --copy` gives an agent its own project copy to edit, and `rbx turn NAME 5 "test the locks" --copy -- bash locks.sh` runs the test in the project's Studio when free or opens an extra Studio from the copy when memory allows, closing it afterward. The turn brings in work finished by others meanwhile so a test prepared an hour ago still fits. `rbx turn NAME --keep` merges changes back line by line and stops on conflicts. In a trial at ten times the speed of a real day with 11 agents and the free memory of a 31 GB computer, tests waited over 40% less for Studio, 18 ran instead of 11 in the same time, and no work was lost.
- **Headless Studio support.** Headless Studio is Studio's own engine without a window, available as a free separate download from [github.com/Superwheat/headless-studio](https://github.com/Superwheat/headless-studio) on Windows, Linux, and macOS (it does not come with Renium; `rbx` finds it where it installs itself).
  - Pass `--headless` to `rbx so`, `rbx ro`, `rbx play -s`, or `rbx test`, set `rbx cfg set studioHeadless true` as a project default, or set `rbx cfg set studioHeadlessTurns true` to open extra `rbx turn --copy` Studios that way.
  - Sync, Luau, tests, clicks and keys, pictures, recordings, saves, and Studio plugins all work. `rbx perf` measures no frames, and there is no undo history.
  - Tests take up to 50 players (windowed Studio tests take 8) using a fraction of the memory of Studio with a window. Sign in once with `renium-headless --sign-in`.
  - A place unused for 30 minutes closes and comes back with its unsaved changes on the next `rbx so --headless`.
- **`rbx test --offline` runs most game code without Studio.** Tests create and move instances (`Instance.new`, `Clone`, `PivotTo`, tags, attributes), fire events in Studio's order, and cast rays, spheres, and boxes against the place's real part shapes. Frames, tweens, remotes, players with characters, client cameras, health, in-memory data stores, `RaycastParams`, `Content`, `Font`, `BrickColor`, `EncodingService`, and more work too (checked value by value against Studio). `fire` triggers events, `fake` stands in for Roblox-only APIs, and `NAME.client.spec.luau` runs as the client. Physics and terrain still need Studio.
- **Export a map from a running test.** `rbx mep Workspace.Map -o map.rbxm --server` saves an instance as built during Play (including script-created parts), and `model("map.rbxm")` loads it in an offline test.
- **Type-check a copy of changed scripts.** `rbx ck --types --with FOLDER` (laid out like the project; `Shop=try/Shop.luau` names one file) reports type errors added or removed by the change, including in callers, while only counting pre-existing errors. No Git needed, and the project stays untouched.
- **Check commands before Studio is open.** `rbx ck -- COMMAND` checks options and Luau for `rbx l`, `lc`, `wait`, `play`, and `test`: nil names where it runs, ambiguous module names, broken requires, missing functions, and (with `--types`) module usage. `rbx ck -- bash turn.sh` checks every `rbx` command in a script and lists the ones with mistakes.

**Open Cloud, generation, Studio MCP tools, and saving**

- **`rbx oc` works without an API key.** Routes requests through the open Studio using the permissions you granted for that game. `rbx oc key` shows allowed permissions, refusals explain where to allow more, and Renium never asks Roblox for extra access itself. Data stores still require a key. Without a key, `rbx oc games` lists games for the signed-in Studio account.
- **More asset kinds in `rbx gm`.** `--kind parts` builds a model from simple parts whose attributes adjust its shape; `animation`, `avatar`, and `texture` generate those kinds; and `--image FILE` provides a visual reference.
- **Run Studio's remaining MCP tools.** `rbx tool` lists and runs every other tool in Studio's built-in MCP server (such as scene creation, mesh splitting, and avatar rigging). An agent calling one of Roblox's tools by name is pointed to the matching Renium command.
- **Save titles and cloud saves without publishing.** `rbx save --note "New shop"` titles the entry in version history, and `rbx save` now saves places opened from Roblox without publishing them.

### Improvements

**Tests, offline checks, and input**

- **Console, phone, and tablet tests start with matching input.** `rbx play -s --device "Xbox One"` provides a gamepad from the game's first line, and on all three device types keyboard and mouse stay off even after sending a key (which still arrives). Previously, games choosing UI by input showed keyboard UI until a button press and switched back on any key.
- **Gamepad selection and virtual cursor reporting.** `changed` in `rbx inp` now tracks the full path of gamepad selection, and with a gamepad active reports whether the virtual cursor is on, when it switched, and what it is over.
- **Longer `rbx turn` queue holds.** A place in line now lasts 2 hours instead of 5 minutes when an agent's app ends the waiting command. Re-running the same command keeps your spot; passing new minutes or a reason updates it.
- **`rbx play --with` and `--random` run in ordinary Play.** Single-player runs no longer start a separate server and two extra Studios: they run in the open Studio, start as fast as any Play, and keep your account's saves (`--saves copy` leaves them untouched). The project and Edit window stay unchanged.
- **`rbx play --with` verifies overrides.** Checks that the server actually received the substituted scripts; if not, restarts once and reports if that still fails.
- **Faster cached `rbx ck --types`.** Reuses prior results until a script or dependency changes, cutting repeat checks on large games to a fraction of a second and reading only affected scripts after edits. Concurrent agent checks share results and take turns under low memory.
- **Pre-flight ambiguity check in batches.** In multi-command calls, a command whose Luau uses an ambiguous module name is refused before the first command executes.
- **Offline test parity and speed.** Seeded `Random` and `JSONEncode` match Studio in `rbx test --offline`, `CFrame`-heavy tests run in less than half the time, and long answers name the file holding full output like `rbx l`.
- **Kept checks (`rbx do`).** Transient sounds and objects disappearing beside input no longer fail a check: `rbx do` notes them and reports once if something normally present did not appear. Checks from the prior version continue unchanged after an update (previously uncompared values are named once with their current value), and `rbx do` prints its verdict on the first line and again on the last when sound or memory notes follow.
- **Shorter sound and `looksWrong` replies.** Sounds list loudest first, omit ones too far to hear, and group shared faults onto one line; repeated `looksWrong` faults take only a few words each.
- **Clearer `rbx wait`, `--until`, and `rbx co -e`.** Unmet waits show how the value changed (such as "`State` was Idle, from 12 s on Waiting") and report after 60 s if nothing changed yet. `rbx co -e` lists errors from the server and all clients.

**Performance and recordings**

- **CPU group pinning in `rbx perf`.** On multi-cache CPUs (such as many Ryzens), Windows and Linux no longer migrate Studio between cache groups during measurements: `rbx perf` and frame-timing chunks pin Studio to one group and report `processors` and `others` (other programs' load on that group). On macOS, `efficiencyCores` warns when significant Studio work ran on slow cores.
- **Cleaner `slowestFrames` ranking.** `rbx perf` ranks `slowestFrames` by the game's share; frames prolonged by Renium or Studio (such as command loads) move to `notTheGames`, and `recorder` notes when starting, stopping, or reading a recording held the game up.
- **Film metadata and 1-hour limit.** `rs`, `re`, and `rf` report graphics `level`, and `re` and `rf` report `gameTime` bounds (`workspace:GetServerTimeNow()`) for `--at-game`. Recordings can last up to an hour (`--max-seconds 3600`, previously 5 minutes); longer durations are refused before starting.

**Studio dialogs, publishing, sync, and collaboration**

- **Every command reports open Studio dialogs.** When a dialog blocks a push, save, Play start, `rbx l`, or any other command, it reports the question and choices within about 1.5 s (and `rbx so`, `rbx ro`, and startup waits do so after 10 s). Queued commands report it too, `rbx status` lists it under `window`, agent calls return right away instead of after a minute, and `rbx sp ANSWER` responds even while the blocked command is still waiting.
- **`rbx publish` prompts, progress, and speed.** Reports Studio questions (such as asset permissions) within seconds instead of waiting 10 minutes silently, never agrees automatically, and lets `rbx publish --answer "TEXT"` answer and finish (or bare `--answer` continue after answering in Studio). Asset denials name the asset. Progress prints every 30 s, `rbx status` tracks active or waiting publishes, and `rbx publish --as` finishes about 2 s sooner.
- **First sync with an unseen place.** Running `rbx ps` or Live Sync against a place the files have never synced with (such as the live game after work in a test place) uses Git history or the last sync with the other place so file-only script edits do not prompt conflicts. Scripts modified in that place still conflict with instructions to keep both sides.
- **Faster `rbx collab join`.** 3,300 files arrive in 0.5 s on Linux (was 5 s) and 11 s on a slow Windows PC (was 26 s). On Linux, hundreds of simultaneous saves from another participant also arrive in less than half the time.
- **Clearer `rbx cmp`, `rbx so`, and publish guidance.** `rbx cmp studio` names the compared place and adds `--scripts-only`; `rbx cmp Before.renium After.renium` compares two stored service files standalone. `rbx so PLACE_ID` for a non-project place prints `rbx --place PLACE_ID ps`. Agent guides now instruct publishing from a game's own place (open, push, publish), reserving `rbx publish --as` for unlinked or explicitly named places.
- **Longer agent call waits and `rbx docs` option queries.** Agent calls wait up to 3 minutes (was 1 minute) for commands with their own timeout such as `rbx go` and `rbx wait`. `rbx docs` accepts option questions like `rbx docs play --saves copy`.
- **Graceful updates, faster Windows startup, and exit codes.** Updates let running commands finish for up to a minute and say what they wait for instead of cutting them off. On Windows, a new agent chat's first command takes about half as long (the daemon no longer exits with the prior chat) and uses up to 10 MB less memory. Unexpected Studio exits now report exit code meaning (killed externally, crashed, or out of memory) across commands, `rbx status`, and logs, and name the crash report on macOS.

### Bug fixes

**Studio, dialogs, captures, and publishing**

- **Studio survives ending agent chats on Windows.** Studio and Renium's daemon now start detached as if opened directly, preventing agent apps that kill child processes on chat end or restart from closing Studio silently without a crash report.
- **Windows output files unlocked immediately.** Programs behind `rbx audio` and `rbx fps` no longer keep redirected command output files open.
- **macOS Documents permission persists across updates.** macOS keeps your Documents permission when Studio updates instead of re-prompting and blocking launch every time (prompts one last time after the next update).
- **`rbx gfx` keeps adjacent levels.** Setting `8` after `9`, `4` after `3`, or `21` after `20` no longer reverts to the prior level within half a second (including in tests and films).
- **`rbx rs --size` keeps the set graphics level.** After `rbx gfx set --play 8`, recordings no longer jump silently to level 21 (automatic graphics still uses the best level, and far-off shots still use the best level and say so).
- **Full device screenshots and `--fov` with `--size`.** `rbx sc` now captures the entire console, tablet, or phone screen even when Studio's window is smaller (no longer clipped to top-left on Windows or shrunk on Linux). `rbx sc --fov` preserves field of view when `--size` is wider than the Studio window instead of cropping top and bottom.
- **`rbx dev set` and `off` right after opening a place.** No longer revert a few seconds later to the place's previous device.
- **Dialog and publish edge cases.** `rbx publish` fails immediately if Studio or its dialog closes without an answer instead of waiting 10 minutes. `rbx sp` identifies Studio-drawn dialogs (like save-on-close) as human-only instead of showing an empty prompt and letting `rbx sp cancel` hide them while Studio stays blocked, and `rbx sp cancel` closes prompts lacking a Cancel button. Errors when Studio stalls or fails to save now show the open dialog instead of naming a command that cannot display it.
- **`rbx so`, `rbx status`, and `rbx perf analyze` fixes.** `rbx so FILE` reports within seconds if another named daemon holds the place (instead of waiting 2 minutes). `rbx so PLACE_ID` opens places added with `rbx pa` to a local-file project instead of asking for a universe ID. `rbx status` no longer reports `unsaved` right after a save following a test that ran faster than the clock. `rbx perf analyze --scope NAME` explains when a capture contains a scope that never ran instead of suggesting the same name.
- **Running daemons losing their key file on Windows.** When programs made thousands of short connections and Windows briefly ran out of free ports, refusing new connections with "address in use", Renium mistook that for a daemon or Headless Studio that had exited and removed the running daemon's key file, causing its commands to fail with "Privileged authentication unavailable; restart the Renium daemon" (seen with 24 daemons and more than 50 Studio engines running at once). Renium now retries for up to 5 s in that case.
- **Linux stability, recordings, audio, and playtests.** Fixed a rare Linux Studio crash right after opening a place, a Linux post-update "Could not start the Renium daemon" failure, and Windows post-update daemons running from a temp copy after updating from 0.7.9 or older. `rbx rs --look-at` no longer ends on the player camera. `rbx go` stops reporting "missed dropping" while a character is still falling. `rbx play -s --mode run` stops counting a nonexistent client. `--saves copy` saves no longer wait several seconds or fail while Edit is busy. Studio's "Failed to load installed plugins from cloud" is no longer reported as a game error. Per-Studio audio files clear a day after Studio closes instead of remaining forever.

**Offline tests, checks, input, and commands**

- **`rbx test --offline` fixes.** `vector[axis]` with the axis in a variable no longer causes "C stack overflow", and a syntax error in one test script no longer stops others from running.
- **Kept check (`rbx do`) fixes.** Edit changes involving only attributes, tags, or terrain now undo after every run (not just the first). `rbx do` stops treating "place not saved" as a change, stops claiming undone changes were not undone, and checks whose earlier answer was only `<varies>` no longer fail every run.
- **`rbx inp`, `rbx sc --crop`, `rbx ck`, and search fixes.** `rbx inp` detects death even when the game removes the character immediately. `rbx sc --crop` accepts `Players.NAME.PlayerGui...` paths as printed in replies. Outside a project, `rbx ck --types FOLDER` names the right command and shows where `-r DIR` goes. `rbx f Lighting` names the command to inspect the service; `rbx f Place.rbxl QUERY` searches the file like `rbx q` instead of the project; `rbx tr` and `rbx in` accept `--where` on sub-service paths (`rbx tr Workspace Map --where is:Light`). `rbx bs StarterPlayer .` and `--null` on `Position`, `Orientation`, or `ClockTime` work again.

**Deleted scripts and conflicts**

- **After `rbx bep` without a store file:** the first `rbx lon` no longer brings back a script whose file you deleted.
- **After deleting a script `rbx pl` pulled beside a conflict:** reopening the save that held it no longer brings it back.
- **Deleted in files and Studio, then older save:** the script stays deleted even after `rbx pl -s`.
- **Deleted in files, moved or renamed in Studio:** `rbx pl` no longer brings it back; it lists the deletion under `keptFiles` and asks if Studio also edited it.
- **Deleted instance that Studio moved, changed, and deleted with its folder:** still asks after `rbx pl` instead of `rbx lon` bringing it back silently.
- **Deleted script that Studio moved into a folder you moved across services:** still asks after `rbx pl -s` instead of coming back on the next sync.
- **Folder disappearing beside a conflict:** when Studio moved a deleted script into a folder, `rbx pl` beside a conflict no longer removes that folder from both Studio and the files.
- **Folder moved across services while Studio moved a script into something you deleted:** deciding for the files keeps the script where the files have it instead of deleting it on both sides.
- **Conflict decisions for the files:** stay decided when Studio reopens an older save (removed items stay removed, kept items stay in files).

**Moved scripts, copies, and missing stores**

- **First child script under a script with no store file:** `rbx ps` no longer removes the parent script from Studio.
- **Older store restored by Git beside a new script file:** `rbx lon` and `rbx ps` no longer remove that script from Studio.
- **Cross-service move after Studio deleted the old folder:** after `rbx pl -s` and reopening an older save, the script no longer comes back at its old path too.
- **Folder copied and moved out of a script with its store removed by Git:** `rbx pl` keeps the script's text instead of leaving it empty and letting the next `rbx ps` remove it from Studio.
- **Script moved away and back while the destination store is missing:** preserves its Studio attributes and stops giving a new script file there the moved script's ID.
- **Deleting a script file:** no longer moves its child scripts into a copy standing elsewhere.
- **Script copy beside a deleted original:** after renaming their folder and reopening an older save, the copy keeps its file instead of being mistaken for the original.
- **Two same-named folders:** renaming or deleting the first and renaming or adding a script in the second no longer makes `rbx lon` or `rbx ps` create a third folder with a duplicate script.

**Script layout switches (`Name.luau` / `Name/init.luau`)**

- **Older save from before a script was pulled, after a file/folder switch:** `rbx pl` keeps one file instead of creating both and stopping Live Sync with "Studio did not retain pushed project changes".
- **Folder moved across services, children removed from a script, old store missing:** deciding for Studio keeps Studio's text instead of losing it and leaving two files.
- **Older store from before a newly pushed script that now holds a child:** it stays a script instead of `rbx lon` calling it a folder and `rbx pl` removing its file.

**References**

- **Script holding a target moved to where Studio copied it:** Studio references no longer clear.
- **Script moved across services with a copy in its old place, then older save:** a Studio reference added after `rbx pl` points to the moved script, not the copy.
- **Git brings back a store with old target paths (or drops a store while a target was renamed):** `rbx lon` and `rbx pl` update the references to the target's new path instead of keeping old ones or emptying them after reopen.
- **Holder moved into the target's service and target renamed in files:** a Studio reference added there points to the new name instead of keeping the old one.

**Multi-place commands, `rbx ba`, `rbx ps`, and push checks**

- **Children of a union whose shape a push changes:** `rbx ps` and `rbx lon` no longer lose what stands inside a union, negation, or intersection when its shape differs between the files and Studio (after a branch switch, a revert, or when Studio opens an older save). Scripts inside keep their text.
- **`rbx prop` and `rbx del` with several places open:** with Live Sync on (or after an earlier Studio ended externally), edits now reach the files instead of returning `filesPulled: false`.
- **Two new script files pushed with `rbx ba` in turn:** the second now arrives with its text and only once (no longer empty plus a duplicate on the next `rbx ps`).
- **`rbx ps` on files mid-save:** no longer stops on a `.meta.json`, `.model.json`, or JSON data file another program is currently saving.
- **Changed attributes in `rbx ps`:** counted under `attributes` instead of `properties`.
- **Post-push check for identical same-named instances:** now catches a value Studio refused on one of several instances sharing the same name and content.
- **Studio change pulled, then undone in Git or undo:** when `rbx ps` left a Studio change alone, Live Sync or `rbx pl -s` pulled it, and Git or undo removed it, the next push removes it in Studio instead of leaving it there.

## 0.8.0 - 2026-12-30

This release adds new commands for test runs, multi-angle and multi-location pictures, and performance analysis, plus queued turns for multiple agents sharing one Studio (`rbx turn`). It also strengthens live collaboration (`rbx collab`) and Wally packages, cuts startup and first-sync times, brings Screen Recording-free screenshots and full background input to macOS, improves `rbx cmp` and GitHub pull request diffs, protects project files from interrupted commands and full disks, and fixes stability issues across sync, Rojo projects, VS Code, playtests, installers, and updates.

### New

**Test runs, network, and performance**

- **Try scripts in one test without touching the project.** `rbx play -s --with Shop=../try/Shop.luau` substitutes that file for the project's script, and `--with ../old` swaps a whole folder or older project copy (including added scripts and omitting removed ones). Project files, the Edit window, and collaborators stay untouched, and the next start uses the project again. `--random 7` seeds the game's scripts for repeatable comparisons (naming lines it cannot reach). Both work with `rbx test` and multiplayer; such tests use a dedicated server even with one player.
- **Simulate a slow connection.** `rbx play -s -p 1 --net slow` (or `mobile`, or `rbx net set -p 2 --in-rate 2 --out-rate 0.5` in megabits per second during a test) caps packets between the server and that player from the moment they join. Previously only delay and loss could be simulated.
- **Watch what a player received, second by second.** `rbx net watch -p 1` reports KB, ping, instances, and frames for each second since joining, without a custom counting script.
- **Slow one player down on any OS.** `rbx pf use galaxy-a14 -p 1`, or `4x`, slows one test player by that factor while the server, other players, and Studio keep full speed (Windows, macOS, and Linux). `rbx perf` marks it beside its numbers so it is not mistaken for the game's own speed. Previously `rbx pf` slowed all of Studio, and only on Windows.
- **Measure what every single thing costs.** `rbx perf scene -p 1 --all` measures every model, look, light, effect, interface, and script in a client's view with a margin of error per number. Pass paths or `-` (stdin) to measure a subset. Results save as they grow, `--resume FILE` continues after an interruption, and no recording is needed (whose own overhead used to count toward results).
- **Measure what moving and changing things add.** `rbx perf changing -p 1` lists what changes on its own, how often, and what each adds to a frame, including lamp shadows redrawn because of it.
- **Rank the worst frames in one call.** `rbx perf analyze FILE.gprx --worst game` ranks frames by the game's own work (excluding Studio windows and Renium) and shows what took longer, with scopes and scripts. `--worst` also accepts `scripts`, `gpu`, any other split category, or a scope name.
- **Inspect a scope over time.** `--scope NAME --each frame` prints what an engine step or label took in every frame, `--each 0.5` in every half second, and `--each 'MARK_*'` for each script label; `--out` writes the same numbers as JSON. Previously this took one call per frame.
- **Focus on one moment of a recording.** `--during boom`, `boom..+2`, `boom..boomOver`, or `2..4.5` inspects only frames from one label or time to another and reports what took longer than in the rest. `--frame` accepts ranges such as `84-120`.
- **Explain scope names.** `rbx perf means updatePerform` explains scope names from Roblox's own list, and filtered `perf analyze` replies explain the scopes they name.
- **Separate Studio and Renium overhead in `perf`.** Counts Renium plugin work as `renium` instead of `scripts`, marks Studio scopes, reports how many frames exceed budget without both, and excludes Studio panel draw calls from the game's list.
- **One limit for long `perf` lists.** `rbx perf` accepts `--top` up to 100000 on every list (`assets --top 3000` was previously refused twice with two different limits).
- **Run any script with `rbx test --offline`.** Accepts files outside `src` and `-` on stdin and prints their output and return values, so pure-computation modules can be tested in a second without Studio.
- **More Roblox values in offline tests.** Added missing functions on `CFrame` (`fromOrientation`, `fromEulerAnglesYXZ`, `fromAxisAngle`, `lookAlong`, `Lerp`, `ToOrientation`, `ToAxisAngle`, and others), `Vector2`, `Vector3`, `Random:NextUnitVector`, `Rect`, and `Ray`. Missing functions are named in the error instead of "attempt to call a nil value".

**Pictures and inspection**

- **See a thing from every side in one picture.** `rbx sc --look-at PATH --around` renders a prop, model, or each item in a folder from eight angles (four around, two above, two below) in even light. `looksWrong` then also flags missing or inward-turned mesh faces you can see through, flickering coplanar faces (including on meshes and unions), and floating parts or mesh pieces touching nothing else, without flagging sides against a wall or floor.
- **Visit several places in a running game in one call.** `rbx sc -p 1 --visit '@Kind=lab' tag:Shop Workspace.Tower` takes the player to each location, waits until it loads, puts the pictures side by side, and returns the player afterward (rooms are shown from inside). `missing` lists requested places absent from the game and what exists instead, useful for random maps. `rbx go` and `--look-at` also accept attribute, tag, class, `*` name, or property selectors in place of paths.
- **Posters facing the wall are flagged.** `looksWrong` now flags backward `Decal` and `Texture` instances alongside `SurfaceGui`.

**Turns, memory warnings, checks, and guides**

- **Several agents take turns in one Studio.** `rbx turn doors 10 "fit the new doors"` gets in line and returns when it is your turn. Until `rbx turn doors -x` gives Studio back, only commands with `--turn doors` (or `RENIUM_TURN=doors` in a script) work there; those of other agents wait or say at once whose turn it is and for how long. `rbx turn doors 5 "test the locks" -- bash locks.sh` waits, runs the script, and gives Studio back by itself.
  - The order is that in which they asked, and `rbx turn` shows who has Studio, for how long, and who is next. `-w` on `play -s`, `test`, and edits takes a place in the same line; before, whoever asked at the right moment came first.
  - Nobody is cut off in the middle: a turn goes on past its time while its agent works or nobody else waits. An agent that is gone does not block the line, and closing Studio does not end it.
  - Editing, searching, checking, and building files goes on in everybody's turn, and what you do in Studio yourself never waits.
  - Agents of one chat share an MCP server. With `turn doors` as the first line of a call, their calls run side by side and no longer end each other.
- **Warn before memory runs out.** When free memory runs low, Renium warns beside the next command's reply (including during long commands and before starting Play or Studio), naming Studio's usage, the biggest consumers, and the fastest-growing process (for example `[memory] Only 1.4 of 32 GB of memory are free`). `rbx status` and `rbx perf` show the numbers anytime. If a Studio Renium did not close disappears, the next command reports free memory just before.
- **Report broken kept checks right away.** `rbx ps`, `rbx se`, and `rbx ck` list kept checks referencing a missing function or module (`brokenChecks`), including script files outside `src` run by checks. `rbx ck --types` also catches mismatched call arguments, and `rbx sg` searches those files too.
- **`rbx docs` searches Renium's own guides and more jobs.** Questions in plain words now jump to the matching guide section (`rbx docs which model costs the most gpu time` names `rbx perf scene` and shows its guide section instead of an unrelated Roblox page). `rbx docs GUIDE WORDS` (such as `rbx docs capture-device sound`) prints one section. Queries such as `ban a player`, `restart servers`, and `make a game pass` now name the `rbx oc` command instead of only Roblox website instructions, and everyday queries such as `undo my last push` and `simulate slow internet` match too.
- **Point agents to built-in tools.** When a Luau chunk toggles things off to measure cost, counts memory by hand, or leaves listeners running, the reply names the ready command once per agent. The performance guide now opens with a table of questions and commands.
- **Service class hints in `rbx f` and `rbx q`.** Searching with `-c ServerStorage` and getting no matches now explains how to search below that service.

### Improvements

**Speed and macOS captures and input**

- **Faster project startup.** Renium's background process is ready in about 0.2 s on Windows (was 0.3 to 0.7 s). When agents open 16 projects at the same moment, all of them are ready within 0.6 s; in 0.7.8 they started one after the other, and the last one took 6 to 18 s.
- **Commands start sooner on Windows.** Every `rbx` command now begins about 7 ms earlier, because three more Windows libraries are loaded only when a command needs them. What is left takes hardly longer than starting an empty program.
- **First pull or push in half the time in small places.** With a freshly started background process, `rbx pl` and `rbx ps` take about 0.45 s on macOS (was 0.9 s) and save 0.4 to 0.7 s on Windows by asking Studio for all small services' values in one request instead of one per each of the 18 services.
- **Faster edits while the place is closed.** `rbx se`, `rbx ps`, and `rbx l` check running programs 3 times instead of 7 to confirm no Studio has the place open. On a Linux machine with 2,650 processes, that accounted for most of the 0.5 s of `rbx se`.
- **Screenshots on macOS without Screen Recording permission.** `rbx sc` and `rbx inp` screenshots now capture directly from Studio, like recordings. They no longer ask for permission, cover every client of a multiplayer test, include Roblox's menu, chat, and player list, and take about a quarter of a second (was 0.7 to 1.0 s).
- **Gamepad, hotbar keys, and Escape in windowed Studio on macOS.** `rbx inp` now sends gamepad input, Roblox-bound keys (`key 1`, Tab, Escape, F9), and hotbar clicks without taking focus in windowed Studio as well, not only in headless Studio.

**Live collaboration (`rbx collab`) and Wally**

- **Live collaboration continues on its own.** After an update, restart, sleep, or network change, `rbx collab` resumes as soon as Renium runs again on that computer (for Studio, VS Code, or `rbx collab status`) and merges changes made in the meantime. Previously, only `rbx collab status` inside the folder resumed a session, and the returning user lost changes made while away. A silent connection is replaced within about 40 s instead of staying listed as connected for up to 15 minutes.
- **Rejoining keeps your work.** Running `rbx collab join` in a folder that was already in the session merges changes made since. It also accepts the host's new invite while the old session is still waiting, without running `rbx collab stop` first.
- **Two people in one store.** Changes to different instances or properties of the same service are both kept in `rbx collab` (previously one side's whole file won). When both set the same property, the value already in the room stays, `rbx collab status` names it, and `rbx rev` keeps the other.
- **`rbx collab status` reports what is happening.** Lists files still holding both versions between conflict markers, changes that gave way, and files that cannot be written along with the reason. Tells guests when the host ended the session, and `join` rejects an invalid invite immediately. The VS Code panel shows the same information and opens those files.
- **Update Wally packages.** `rbx wally --update` updates to the newest versions allowed by `wally.toml`, and `rbx wally --update sleitnick/signal` updates one package (Wally's own `wally update` does not work in its current version).
- **`rbx wally` names every package change.** Lists what was added, removed, and updated (such as `evaera/promise 3.2.1 -> 4.0.0`) instead of only counts.

**Sync, Rojo, Git, and comparisons**

- **Quicker edits in Rojo projects.** Under Live Sync or `rbx serve`, changes to `default.project.json`, `.model.json`, and `.meta.json` values, new scripts, and edits alternating between scripts reach Studio sooner.
- **Renames, moves, and regrouping in `rbx cmp`.** Between two commits or files, renamed or reparented instances now show where they came from (`Workspace.Map.Castle (Model): was Workspace.Map.House`) along with value changes inside them, instead of appearing as a removal and addition with changes inside renamed folders omitted. `rbx vci --github` and Show History in the VS Code Explorer report them the same way.
- **Joint moves on one line in `rbx cmp`.** 400 trees raised by 2 studs with a material change now print `Workspace.Map.Trees.Tree0, … and 394 more moved by 0,2,0` plus one line for the material, instead of 80 lines listed by old positions.
- **Pull request comments name only changed games.** In repositories with several projects, unchanged ones are left out, and a pull request touching no game says so in one line. Re-run `rbx vci --github` to get the updated workflow. This workflow has now run on GitHub itself across new, changed, and removed instances, multi-project repositories, a Rojo project, a store too large for text, follow-up pushes, and all three merge buttons.
- **Repeated words added across scripts.** Now printed with the word itself (`door -> door here: 7 times in 7 scripts`) instead of `, ->  here,`.
- **Conflict-free merges for links and experiences.** `renium-link.json`, its lock, and `renium.experience.json` now merge by entry in `git merge`, `git pull`, and `git rebase`. Use `rbx vcm --staged renium-link.json --prefer ours|theirs` when both sides changed the same link. An unresolved conflict is reported clearly instead of `key must be a string at line 43 column 1`.
- **Teammates on different Renium versions.** Renium now leaves agent guides written by a newer version untouched, so teammates on different versions no longer rewrite `RENIUM.md` and `RENIUM/` back and forth in Git.
- **Trust prompt for external folders in new projects.** When a project new to your computer maps, links, or caches a hidden or system folder, or all of `Documents`, Renium asks you to allow it once with `rbx cfg set trustedProjects PATH`. Sibling folders such as `"$path": "../shared"`, workflows, and existing projects work as before.

**CLI output, help, uploads, and Open Cloud**

- **Shorter property listings.** `rbx tr` and `rbx f` with `-F props` omit default values for each class so rows show what was set. Name a property (`-F props,CanCollide`) or pass `-o full` to show defaults; `Lighting` stays full and JSON output is unchanged.
- **Shorter edit answers.** Confirmed Studio edits no longer repeat written values, truncated lists end in `+12 more` instead of `"truncated":true`, and long batches put differences first.
- **More accepted spellings.** Queries accept `name:Door` and `class:Part` alongside `Door` and `is:Part`; `rbx tr` and `rbx in` accept `--where` like `rbx f`; `rbx se FILE -f -` reads blocks from below; `===` divides old and new text like `=======`; and MCP `se FILE 'OLD' - <<'EOF'` reads the new text from below. In `rbx ba` trees, a new direct child of `StarterGui` with only `ScreenGui` properties becomes a `ScreenGui`, and any other new line without a class explains how to name it.
- **Clearer wait and error messages.** Commands for a player or server that has not connected yet say so plainly, and errors for off-screen objects name both options: look at it or go there.
- **Direct sound and model uploads.** `rbx iu hit.ogg crate.glb icon.png` works without a manifest. An entry with no creator uploads to the account signed in to Studio, and `assetId` in a manifest marks an upload that already exists.
- **Open Cloud waits out rate limits.** Calls hitting a rate limit wait as long as Roblox requests and continue, instead of giving up after 15 s. Refusals include Roblox's own sentence.
- **Clearer `rbx oc batch` failures.** Reports the failing request by 1-based number, method, and path and prints replies from earlier requests that succeeded, instead of counting from 0 and dropping them.
- **Complete `--help` and adapter docs.** Filled empty `--help` descriptions on about 80 commands and options (including `rbx cfg`, `rbx dm`, `rbx upd`, and `rbx oc request`), documented the JSON shape in `rbx oc batch --help`, explained `adapters` for JSON prices and CSV texts in the configuration guide, and filled in `rbx ad --help`.

**Updates and VS Code**

- **Keep working through updates.** `rbx upd apply` now finishes once the new version is in place, including on Windows, where it previously kept running in the background while commands failed with "Another Renium install, update, or uninstall is running". Renium keeps working during download and preparation, pauses briefly to move files, then updates editors; commands, installers, and a second update run in between wait and continue automatically.
- **Editor extension failures do not undo updates.** The new CLI version stays installed, and the reply names the editor and the command to retry.
- **Tool paths from User settings.** The VS Code extension now reads `renium.cliPath` and the Git and Wally paths from User settings rather than workspace settings.
- **Complete History tab in the VS Code Explorer.** Previously showed only property edits and pushes; now shows every Renium file change, including added, moved, copied, and deleted instances, script edits, pulls, and Live Sync. Each can be compared with current files or undone, and reverted entries say so.
- **Keyboard navigation in the VS Code Explorer.** Arrow keys move through, open, and close the tree, and Delete removes on macOS. In search, Enter moves to the next match, Shift+Enter to the previous, Escape clears, and Down moves into the tree.

### Bug fixes

**Live collaboration (`rbx collab`) and Wally**

- **Deleting a participant's folder no longer empties everyone's.** Deleting or moving the project folder during `rbx collab` previously deleted all files for the host and other guests too; the session now pauses and says so.
- **Work lost in `rbx collab`.** Fixed cases that kept only one version or applied both back to back silently: multiple saves while offline, two people creating a new file with the same name, one deleting a file while another edited it, and simultaneous saves.
- **Large projects in `rbx collab`.** Projects over 16 MB no longer leave joining guests waiting forever, and relays no longer drop rooms over 2 MB when Cloudflare puts them away. Run `rbx collab relay deploy` once to update an existing relay; rooms and invites stay.
- **One unwritable file no longer blocks `rbx collab`.** The file is named and retried until the error clears, instead of losing all other changes delivered alongside it.
- **Case-only renames in `rbx collab`.** Renaming a file or folder in upper and lower case alone no longer deletes it on Windows and macOS.
- **`rbx collab start` tunnels.** Reopens the tunnel when Cloudflare drops it, works alongside your own tunnel settings, and explains why a tunnel could not open. An interrupted `cloudflared` download is no longer treated as a working binary.
- **Whole Wally packages.** `rbx wally` previously synced only scripts, silently dropping JSON and text modules, models, sounds, UI, and accompanying properties, causing packages that need them to fail in-game. Everything now arrives as Rojo builds it; run `rbx wally` once to fetch what was missing.
- **`rbx wally` and a push name the same files.** `rbx wally` wrote a script without children as `NAME/init.luau`, and the next push made it `NAME.luau`. The two renamed these files back and forth, and each push led to a full import at the next `rbx wally`. It now writes `NAME.luau` at once. The first run renames the files that are left in the old form.
- **One Wally package no longer stops the rest.** Packages whose project file names a model, license, or tags no longer fail the import.
- **`Attributes` in `meta.json` and `model.json`.** Files setting `Attributes` under `properties` (as Satchel and some other Wally packages do) no longer break builds and pushes; they are now read as in Rojo.
- **`RunContext` in Wally packages.** Package scripts configured in `meta.json` to run on clients, the server, or as a plugin keep their context instead of becoming `Legacy`. In Rojo projects, pulls also keep such a script in its own folder.
- **Copied `.model.json` files.** Two files sharing the same `id` (such as a copied file) no longer break builds and pushes; both are accepted, matching Rojo.
- **Concurrent `rbx wally` runs.** Renium now waits when another install holds Wally's package index instead of failing.
- **React in roblox-ts projects.** With npm and yarn, `rbx build` no longer omits `ReactLua` (required by `@rbxts/react`) because its project file names a model.
- **Working `rbx init --with roblox-ts` and `--with wally`.** The roblox-ts template now compiles, and the generated `wally.toml` includes the registry Wally requires.
- **Wally packages in VS Code.** `Sync Wally Packages` now follows the project's mapped `Packages` folder and last sync instead of always writing to `ReplicatedStorage.Packages` (unless a target is set in settings).
- **TypeScript compiler errors shown.** A failed compile now prints the compiler's actual output instead of always saying "Install roblox-ts or add it to PATH".
- **Models containing a linked Roblox package.** `rbx mip` and VS Code imports now bring the whole model in without the link (and say so) instead of refusing it.
- **`rbx wally --target-name NAME`.** Moves previously synced packages instead of leaving a second copy behind, and warns when `[place]` in `wally.toml` points to a folder where the packages are missing.

**Rojo compatibility and project files**

- **`rbx build` and `rbx sourcemap` match Rojo.** Checked across 1,757 project files from 959 public repositories:
  - Same-name entries such as `Shop.lua` beside `Shop.client.lua` or a `Shop` folder each produce an instance instead of dropping one or failing.
  - `RunContext` set in the project file or `.meta.json` is preserved instead of lost.
  - Names containing a dot (such as `"Shop.story"`) and scripts defined by `$className` alone now produce their scripts instead of being skipped silently.
  - Instances in `.model.json` whose name is set inside `properties` use that name.
  - The tree can give a service a model file as `$path`, set tags as a property, and nest extra instances beneath a library, script, or text node.
  - `.meta.json` files beside individually mapped files are read, not only those inside mapped folders.
  - Sourcemap paths no longer contain `./`.
  - Fields Rojo ignores in `.meta.json`, `.model.json`, and `syncRules` no longer halt builds, and unmapped folders in `src` stay out.
- **Empty folders in Rojo projects reach Studio.** `$path` folders that are empty or hold only files like `.gitkeep` are now created in Studio; inside a `$className` node, they no longer stop the first `rbx ps` or `rbx lon` with `Could not identify the previous instance`. Live Sync and `rbx serve` create new empty folders immediately and remove deleted ones.
- **New scripts and files with `.meta.json` in Rojo projects.** Saving both together (such as on a branch switch) no longer stops Live Sync or `rbx serve` with `Could not identify the previous instance`. The same applies to new data or model files in folders with other files.
- **Changed folder mappings in Rojo projects.** Renaming, moving, or removing a folder entry in `default.project.json` no longer turns Live Sync off complaining Studio still holds the old folder; Studio follows unless something there changed since the last sync.
- **Values taken out of `default.project.json`.** `rbx ps` now follows when the project file no longer sets a value, giving Studio the service store's value or the default. Before, it could treat the old value as a Studio change, leave it in place, and report a conflict when the file set another value later.
- **Clearer `rbx serve` blocking and save-in-progress handling.** Project issues like two files for one instance now name your files instead of saying `Waiting for Studio` with paths inside Renium's folder. Reading a project file mid-save waits a few milliseconds instead of pausing sync for about 2.6 s; if the file cannot be read, `rbx serve` names the error instead of saying `Waiting for Studio`.
- **Undo in Rojo projects.** `rbx rev --sync` now works on pushes that also changed project-file values (such as `$properties` in `default.project.json`), restoring old values while keeping later edits and remaining undoable itself.
- **`rbx syncback` preserves unchanged project files.** Stops removing part `Position` from `.rbxlx` places written by Rojo, stops rewriting colors such as `[64, 64, 74]` into a format Rojo cannot read, and writes new instances under `$ignoreUnknownInstances` nodes instead of dropping them silently.
- **`rbx fmt-project` matches `rojo fmt-project`.** Uses the same field order and number formatting.
- **Library builds include `init.lua`.** Rojo library projects built to `.rbxm` or `.rbxmx` no longer produce an empty module silently when its folder holds only `init.lua`.
- **Place hour (`ClockTime`) from pre-0.7.9 Rojo imports.** Projects imported before 0.7.9 that hold only `ClockTime` no longer report Studio changes in `Lighting` on every push and `rbx cmp`, and `--replace-studio` updates Studio's hour.

**Sync, scripts, references, and crash safety**

- **`rbx me` on a script open in Studio.** When a script open in a Studio tab had previously been given shorter text by code, replacing text with `rbx me` left the end of the older, longer text in place without an error (for example `print(1) a a` became `print(2) b b)`). Edits now update the open tab too, and Renium checks the resulting script text afterward.
- **Pushing a script whose open Studio tab already matches.** When a script open in a Studio tab still showed the exact text being pushed while code had changed the script to different text in the meantime, `rbx ps` and Live Sync failed with `Studio rolled the transaction back` and left the tab with a garbled end. The script now receives the pushed text and the push succeeds.
- **First `rbx ps -u` after an import doubled instances.** In a project just imported with `rbx pi` from a place Studio still had open since saving it, `rbx ps FILE -u` could add the instances a second time beside the existing ones. Each is sent once now, and differing values are reported as conflicts. Places doubled before keep their extra copies; delete them in Studio.
- **`rbx ps --replace-studio` persists across reopen.** After moving a script to another service in the files, closing the place without saving brought back the Studio values the push had replaced, and the next sync pulled them into the files. Renium now sends the file values again.
- **Scripts whose text is only in `instances/`.** When another tool or a merge had put the text of a new script into an `instances/` store instead of a file, `rbx ps` and `rbx lon` removed the script from the project without a word, and Studio never got it. It gets its file now and reaches Studio.
- **Two scripts of one name, and Studio takes the first away.** When a folder held two scripts of the same name, the first with instances inside it, and Studio moved, renamed, or deleted that one, the next `rbx ps`, `rbx pl`, or `rbx lon` could give the second script the text of the first without a word. Each script now keeps its own text and gets its own file's edits.
- **An edited script beside a deleted one of the same name.** When the files had renamed a folder holding two scripts of the same name and edited the second, and Studio deleted both, `rbx pl` kept the file with the text of the first and removed the edit. The edited text now stays.
- **`rbx ps --replace-studio` while a store is missing.** When a file in `instances/` was missing and Studio had renamed or moved a folder or script of that service, this push created its scripts a second time under the old name, and the next sync brought the copies into the files, too. It now sends their text to the scripts Studio has.
- **Moving a script that an unsaved place lacks.** When Studio opened a place again that was not saved after the last sync, and the file of a script missing there was then moved or renamed, the script came to Studio without its attributes and other properties, which were gone from the project, too. It keeps them now.
- **Interrupted commands leave no half edits.** If `rbx` is killed, the terminal closes, or power cuts out during a move, rename, copy, or remove, the next command rolls back what the stopped one wrote (keeping edits you made in between) instead of creating duplicates like `Box_2` on retry. Covers `rbx pl`, `rbx pi` (no leftover hidden folders), `rbx rev`, and `rbx init --with baseplate`.
- **A full disk leaves the project unchanged.** All files are written before replacing the first project file, so running out of space cannot leave a partial edit.
- **`rbx lon` while Live Sync already runs.** Something changed in Studio at the same moment no longer stays out of the files without a word. Before, `rbx lon` made Studio forget changes that Live Sync had not pulled yet, and they reached the files only after Renium's background process restarted.
- **Damaged files after a power cut.** Unreadable `instances/` stores name the damaged file and how to recover it, and damaged Renium metadata no longer stops `rbx pi` or `rbx bep`.
- **Two agents in one project.** `rbx pl` retries automatically when another agent edits a file mid-export (was "Project files changed while Studio export was running"). Under Live Sync, `rbx l --edit`, `wait`, and `sc` queued behind another command see files saved before them in Studio instead of stale scripts right after a test starts. Concurrent metadata writes (such as two `rbx bep` runs) no longer delete each other's `.renium` files ("No such file or directory"). Edits with `--push` succeed even if another agent updates the same service between the edit and its push (was "The history does not hold the store from before the command"), and wait like `rbx ps` while another agent's test takes long to start (was giving up after 20 s with "Studio is busy").
- **Switching between two place files in one project.** When a project folder had two place files and `rbx so` opened the second after the first was closed with `rbx sx` or reopened with `rbx ro`, commands without `--place` still went to the first place or said that no connected Studio matched the project. They now target the place `rbx so` opened last.
- **"No connected Studio found" with Studio connected.** `rbx lon` and other commands needing Studio's process could intermittently report this while several commands ran at once.
- **Moving numbered duplicate folders or scripts (`Name_2`).** Moving `Name_2` into another folder or service no longer duplicates it or renames it to `Name_2` in Studio; it keeps its Studio name and takes the appropriate filename at its destination.
- **Removing a folder Studio just moved something into.** Plain `rbx ps` now sends nothing and asks which side counts instead of silently deleting both, matching `rbx ps FILE`.
- **Returning to an older commit after Studio renames or moves.** When Git goes back to a commit before a script was first synced and Studio has renamed or moved it since, `rbx pl` now follows the script instead of deleting its file and letting the next push remove it from Studio.
- **Restoring a moved folder in Git.** Bringing back old script files of a folder moved to another service no longer makes `rbx ps` or `rbx lon` duplicate the folder at its old path.
- **Renaming a script and rewriting all of it.** Renaming a script with children in files while also changing its text and its children's text no longer treats it as new and loses non-script children like values and folders.
- **`rbx pl -s SERVICE` and references.** Stops writing references into another service under names the files lack yet, and out-of-date stored reference paths no longer stop pulls with `Ref selectors mix local and nonlocal targets`.
- **References to a renamed script deleted in files.** When both sides renamed a script, files then deleted it, and you choose Studio, references to the script stay instead of being cleared.
- **Syncs failing with `Settings bytecode must contain exactly one root`.** Fixed after files moved an instance into a parent later removed in Studio.
- **`rbx ps -s SERVICE` and references.** Renaming or moving a target in an unsent service no longer clears Studio references to it from the sent service.
- **Switching between `Name.luau` and `Name/init.luau`.** Switching Git commits between flat and folder script forms no longer makes `rbx pl` delete the old file or silently drop a Studio edit for the next push to overwrite.
- **Script vs folder conflict.** When Git restores a script where Studio holds a folder, `rbx pl` keeps the script's file instead of keeping both and deleting the file, and `rbx lon` asks which of the two you want instead of asking about the parent of its children.
- **One script with two files.** When Studio closes unsaved after something is placed below a script, `rbx lon` keeps the script's existing file instead of writing an older `Name.luau` beside `Name/init.luau`.
- **macOS companion files (`._*`).** Files such as `._Main.server.luau` and `._default.project.json` on exFAT, network drives, and Mac archives are ignored, including by Live Sync.
- **First sync with a deleted script file.** `rbx lon` and `rbx status` no longer fail with "Failed to read external source" on never-synced projects (clones, copies, or fresh `rbx pi`) when a listed script file is missing; treated as deleted, matching `rbx ps` and `rbx build`.
- **Case-colliding filenames on pull.** A pull that stops because two scripts would share one filename on disk explains why and what to do.
- **`rbx me` with a misspelled script.** Reports that the script was not found (or lists matching names) instead of `Creating a script takes its className`.

**Links, Git, and worktrees**

- **Renamed or moved linked scripts stay linked.** After `rbx rn`, `rbx mv`, or a manual move, `rbx lk` keeps tracking the link instead of treating the copy as deleted and disabling it, matching `.renium` packages.
- **Shared folders between places after a rename.** When a folder shared with `rbx lkp --share` is renamed in its own place, `rbx lk --experience` names the command to point the link at the new name instead of only failing.
- **`rbx rm` right after moving a script file by hand.** No longer fails once claiming an id like `editor:1b01...` is not in the service before succeeding on retry.
- **Clearer link replies.** Unfetchable Git sources print one line instead of full Git output, `rbx lks` shows project paths, `rbx lka` notes that `rbx lk` comes next, `rbx lkd` on a script link names the unlink command, and packages in `Documents/Renium/Packages` show as `~global/NAME.renium` even when given a full path.
- **`sourcemap.json` ignored in new Git projects.** `rbx init` in a Git repository adds `sourcemap.json` to `.gitignore`, matching `rbx vci`.
- **Sourcemaps of extra projects stay out of Git.** `rbx vci` now ignores `sourcemap.json` in all projects in the repository, not only the root folder and `places/`.
- **Several agents in Git worktrees.** `rbx vci` and the first command in a new clone or worktree wait their turn when configuring Git for stores instead of failing with "could not lock config file".
- **Rebasing branches from before text stores.** On older Git such as 2.34 on Ubuntu 22.04, `git rebase main` no longer stops at its first commit claiming phantom local changes. Clones pick this up on their next `rbx` command.
- **`rbx vci` lists every binary store.** `storesKeptBinary` now reports every store kept binary regardless of size, instead of only those already tracked by Git (which left it empty in new repositories).

**VS Code extension**

- **VS Code actions hitting the wrong project after a daemon restart.** When Renium's background process was replaced while two projects were open in VS Code (after an update, `rbx dm stop`, or a crash), an action in one project's editor (such as adding a place) could modify the other project's files. The editor now reconnects to its own project first.
- **Properties view filter and undo/redo.** The filter now filters, undo works right after clicking a checkbox or list, and redo works with Ctrl+Shift+Z.
- **Store diffs in older VS Code and editors built on it.** Source Control, the timeline, and the Git tab now show lines instead of an empty page, fixing `Cannot read properties of undefined (reading 'uri')` on changes.
- **VS Code Explorer reliability.** Failed actions no longer replace the whole tree with their error; moving, pasting, and importing work into empty services; context menus stay inside the view; and edits during reload are no longer refused or lost.
- **Idle VS Code CPU usage.** Stops polling several times a second after an Explorer edit with no Studio open, dropping from a quarter of a core or more to about 1%.
- **Pull and push without Studio open.** Report immediately that no Studio is open instead of waiting up to 20 s, and failed menu commands appear as normal messages instead of error dialogs.
- **Curves and typed attributes in Properties.** The `NumberSequence` editor no longer clamps values above 1 to 1, draws them outside the graph, or strips envelopes. `NumberSequence`, `ColorSequence`, and enum attributes open properly instead of empty text fields that turn values into text.
- **Attributes in Properties.** Adding or renaming an attribute no longer replaces another with the same name, and the save button stays reachable in short views.
- **Attributes with "Syncback properties" off.** With that switch turned off in Studio's Renium panel, Live Sync now holds back attribute edits too, like other property edits, instead of writing them into the files immediately.
- **Open scripts follow Studio.** When Live Sync or a pull replaces all files in a folder (such as a service's only script), open tabs in VS Code no longer keep stale text.
- **"Open scripts externally" with other scripts open in Studio.** Opening one script no longer sends all other open Studio scripts to your editor and brings the last one to the front; only the script you opened is sent.
- **Properties undo, refused values, and `BrickColor`.** Undo no longer fails with `missing field value` on properties that previously held their default; refused values no longer stay in inputs; and `BrickColor` shows the part's color instead of always `194`.
- **Linked instances in the Explorer.** Now show their link marks and the Break Link, Save New Package Version, and Relink menu items (none of these showed before).
- **Duplicate right after rename.** In big projects, no longer fails with `The selected instance no longer belongs to the active Renium project`.
- **Open store viewer keeps its place.** File changes no longer collapse folders, clear search, or clear the Properties selection for an instance selected in the Explorer.
- **Folders without a Renium project.** Opening another folder no longer pops up `Failed to refresh Explorer. No Renium project in ...`; only the Renium Explorer explains there is no project yet and how to make one.
- **Live Sync from a new folder in VS Code.** Waits for the real reason on bind failures (such as another Renium holding the port) instead of timing out after 2 s with `Renium could not bind this project.`. With Studio already open, waits until it connects instead of failing after 1 s with `No Studio is open for this project.`. Retrying after `Not now` prompts to initialize again, and without Studio open explains what to do.

**Playtests, input, captures, and Open Cloud**

- **Opening the same place several times at once.** When several `rbx so` or `rbx ro` calls target one place simultaneously, the first starts Studio and the others attach to it instead of launching duplicates.
- **Windows that never finish opening.** When a test server or player window stalls while opening, `rbx play` and `rbx test` close it after 20 s and retry once automatically, instead of failing after about 95 s with `Timed out waiting`.
- **Studio crashes reported immediately.** `rbx play -x` now reports a crash at once instead of waiting 40 s for the test to end.
- **`rbx status -w` waits as long as asked.** It waited 8 s or less when Renium's background process was already running, so an agent that asked right after an update heard that Studio had not connected while the place was still opening.
- **Tests beside other Studios.** One Studio's test ending no longer marks another's as ended, fixing `Renium did not start this Play session` from `rbx dev set`, `stopped` in `rbx status`, and forgotten devices in `rbx play -r`.
- **Stopping a test names `rbx play -x`.** Concurrent commands no longer report the test `ended by itself` while `rbx play -x` is stopping it.
- **`--setup` stays alive for the test.** Connections and loops started in `--setup` or a fixture's `setup` now keep running for the duration of the test.
- **Starts and waits when Roblox is slow to send the first character.** `rbx play -s` now waits up to 30 s for a player's first character instead of returning after 5 s with "has no character" and missing setup UI or tools (games that spawn nobody by themselves are still not waited for). Waits right after start also no longer give up within 2 s regardless of `-t` while waiting for that character.
- **Kept checks (`rbx do NAME`).** Stop counting appended metadata (such as Luau hold times or `[sound]` lines) as part of the game's answer, while keeping sound faults listed beneath the result. When only one run printed extra text, it is now named after `Not compared, these vary from run to run:`.
- **Kept checks stay strict.** When a value differed once, `rbx do` previously saved it as `<varies>` and stopped checking it, even for the value the check targeted. Now a difference in one of two runs is reported and stays checked, slightly varying numbers get a checked range, and other changes fail with old and new values until accepted. For values earlier versions left open, `rbx do` shows current values and how to check them again.
- **Updating Renium does not break kept checks.** Fields added to a command's reply by a newer version are added to the check instead of failing it.
- **Slow stops and non-game errors.** Stops blaming slow test ends on `BindToClose` when Studio or machine load caused the delay. Roblox's own chat error (`CoreGuiChatConnections`) no longer appears at test start, and the kick from `rbx play --leave` is no longer reported as an error.
- **`look` and `click` on phones and tablets.** Touch camera no longer turns back immediately causing `is not on screen`; if a look ends somewhere else, the following click refusal says where.
- **Cancelled looks.** An interrupted `look` no longer keeps turning the player's view.
- **Clicks on elements still appearing.** Waits for elements not yet drawn and reports if they never appear, instead of blaming another element for covering them.
- **`rbx go` on death, long routes, and edges.** Dying and respawning during a walk no longer errors inside Renium; planned courses skip paths from spawn to a first target more than 150 studs away; and at low frame rates, characters stop at unjumpable gaps instead of walking off the edge.
- **`rbx go ROOM --tp` puts the player inside the room.** Previously, it placed them on the roof or outside a wall.
- **Studio's device bar closes on every system.** Closes above the view on macOS and Linux too after `rbx dev stop` or `--size`, staying open only when a graphics level or simulated network is set so Studio does not reset them.
- **Automatic graphics stay automatic.** Studios on automatic graphics return to automatic after tests using `rbx gfx N -p 1`, `--level`, or `--size`.
- **Far `rbx sc --look-at` captures.** Large subjects (such as a 600-stud obby) are drawn at max graphics for that one picture without changing Studio's setting.
- **Single-frame analysis compares against the rest of the recording.** `--frame N` now compares the frame with frames from across the recording instead of with itself.
- **No background-focus frame stalls on Linux.** Renium checks 20 times a second whether Studio's window is in front so background tests can skip waits; on Linux, that check could stall a frame for 14 to 64 ms and now runs beside the frames.
- **False flicker and `looksWrong` notes.** Thin bobbing edges (such as pet heads or running arms at low FPS) count as `flips between two looks with every frame` only when they keep flipping, and fast camera turns stop reporting `looks different for 2 frames`. Flickering faces are reported only when visible to the camera, not behind a wall. `looksWrong` ignores intentionally airborne or `CanQuery`-off objects like pets, players facing away from spawn, and custom-build characters whose shoes rest on the floor, and names each flickering part distinctly.
- **Camera turns and spawn footsteps.** Dragging the view back and forth no longer triggers `the view stays turned by 70 degrees after the shake`, and landing footsteps at spawn no longer trigger `plays twice at once`.
- **Saved data with `--seed` and `--saves copy`.** `--seed` saves appear in `saved(me)` immediately before the game reads them. On busy machines, `--saves copy` waits 5 s for Studio to report what a save replaced instead of hanging or failing the first save. The first `--saves copy` test in a Studio window also no longer marks the place `unsaved` or adds an undo step when nothing changed.
- **Delayed Luau output in Play.** Text printed after a Play Luau chunk answers (such as from a loop it started) now appears in the console (`rbx lc` and `rbx l` with `-p` or `--server`), like script output.
- **`rbx lc` right after `rbx l --server`.** Calls to a client window now wait until changes from the last server chunk have arrived, instead of running before a newly set value is there.
- **Spaces in background chunk names.** `rbx lc --detach "with 30, walk 2"` is no longer refused.
- **Uploads under Studio login during Play.** `rbx iu --login` works while a test runs (was "Live DataModel reference is unavailable" followed by "may exist" on retry), and uploads that never left the computer can be retried directly.
- **Public Open Cloud requests.** `rbx oc request get https://games.roblox.com/v1/games?universeIds=ID` works without a key and with `?`.
- **Interrupted place downloads.** `rbx oc fetch` retries when Roblox's file server is busy, leaves no partial file, and stops printing the signed address or blaming the key.
- **Refused publishes.** `rbx publish --open-cloud` no longer tells you to close an empty Team Create session when Roblox is busy with an earlier upload, and refusals like missing permissions no longer add `Publish was not confirmed`.
- **Two guide commands fixed.** The UI guide now shows `lc` followed by `sc -p 1` instead of nonexistent `lc ... --shot`, and the audio section includes `audio` in `audio status --global`.

**Installer, updater, setup, and daemons**

- **Faster Windows installer.** `Install-Renium.cmd` downloads Renium in 1 s (was about 100 s on the same connection) by skipping Windows PowerShell's progress bar.
- **Install without an editor or with a broken one.** Installers offer to skip the editor extension; editors that fail to start or are too old warn and continue instead of aborting installation; VSCodium is now detected on Windows too.
- **`rbx upd apply` finding VSCodium on Windows.** When VSCodium was installed without `codium` on `PATH`, updates left its Renium extension on the old version. `rbx upd apply` now finds VSCodium on its own, matching the installer.
- **Windows PATH entries preserved.** Keeps unexpanded entries like `%USERPROFILE%\tools` instead of expanding them.
- **Uninstalling on Windows and with broken editors.** No longer rolls back on Windows when an editor lacks the Renium extension, and broken editors no longer block uninstall on any system.
- **`rbx setup` before Studio has run.** On Linux, coding agents receive both MCP registration and Renium notes even before Studio runs or if one agent's notes file cannot be written; the plugin arrives on first `rbx so`, and `rbx setup --status` lists which agents know Renium. On macOS without Studio, setup installs the plugin and tells you to run it again once Studio is installed.
- **First macOS setup permission message.** Names the missing App Management permission instead of showing a failed rollback for a Studio that was never changed.
- **Updating on Windows while files are in use.** Older running agent copies, terminals standing in Renium's folder, and open guides no longer cause updates or installers to fail; locked leftovers are removed after the old process exits.
- **Interrupted updates.** Power loss or killing the process mid-update leaves a complete old or new version; `rbx upd apply` finishes the rest.
- **Pictures and films on Linux survive updates.** `rbx upd apply` and the installer no longer replace all of `~/.local/share/renium`, keeping unnamed captures.
- **Daemon ending during startup.** Reports it after 1 s instead of waiting 12 s and advising to stop a missing process.
- **Background processes of deleted projects.** Named daemons (`--daemon NAME` or `RENIUM_DAEMON_NAME`, about 74 MB each) no longer keep running indefinitely after their project or worktree is deleted; they exit within two minutes once their projects are gone and no Studio is connected.
- **Renium in your Windows profile folder.** Commands started in `C:\Users\NAME` no longer fail with `studioAudioMode is global; set it without --scope` after saving a global Studio setting, and those settings can be saved there again.

## 0.7.9 - 2026-12-29

This release lets Renium work natively inside Rojo projects without replacing them (and even stand in for `rojo` in Rokit, Aftman, or Foreman), keeps the whole place as readable text in Git and on GitHub pull requests, adds Studio plugin automation (`rbx sp`), Apple Silicon `--saves copy`, and macOS packages, reports every test error and audible sound fault automatically, and delivers large speedups across pulls, pushes, mapped folders, and multi-agent setups.

### New

**Rojo and GitHub**

- **One project for Rojo and Renium.** Running `rbx init` in a Rojo folder no longer replaces `default.project.json` with a separate copy. It writes a `renium.project.jsonc` that points to the Rojo file so both tools share one tree and teammates can use either. Pulls write changes to the project file, `.meta.json`, and `.model.json` in the format Rojo expects (previously, a single changed color could make Rojo reject the entire project), and model, text, and CSV files referenced directly by `$path` receive changes back too. Use `rbx ir --apply` to convert permanently to a Renium-only project, or `rbx init --rojo game.project.json` when a folder has several project files.
- **Deeper Rojo project support.** Renium now understands `Rojo_Id` and `Rojo_Target_` reference attributes, `servePlaceIds` and `blockedPlaceIds`, `syncbackRules` (`ignoreTrees` and `ignoreProperties`), and sync rules that name a folder. Missing optional `$path` entries no longer leave empty folders behind, a folder can appear in two places in the tree, `$path` can be omitted when the class is known without it, and children in `.model.json` files need no explicit name. Libraries build only what their tree names, and a `Packages` folder in `src` is no longer mistaken for a Roblox service of that name.
- **Coexist safely with teammates using Rojo.** In Team Create places, Live Sync honors the lock held by Rojo's plugin, names the teammate syncing with Rojo, and holds the lock itself so Rojo will not sync at the same time. Modules generated from `.json`, `.toml`, and `.yaml` match Rojo's output exactly so neither tool undoes the other, comments inside `.json` files no longer stop a sync, and Live Sync and pulls now accept mapped folders whose class comes from `init.meta.json`. A half-written data file holds back only the services it belongs to, not every other edit. Scripts checked out by Git with Windows line endings always reach Studio with plain LF line endings, as Rojo sends them.
- **Switching to branches without Renium.** Live Sync keeps running when Git moves the project to a commit from before Renium: scripts and everything else Rojo reads stay synced, scripts absent from that commit leave Studio, and Studio-only instances stay until the stores return.
- **Faster Live Sync in Rojo projects.** Changing a property, attribute, or tag in `default.project.json` sends only that change instead of re-reading the whole place: **0.9 s** with other edits beside it on Windows (was **4.6 s**), and about **1 s** when switching between Git branches that differ there (was **4.7 s**).
- **Preserve `ClockTime` from Rojo-built places.** `rbx pi` no longer strips `ClockTime` out of the project file.
- **Support for `.jsonc` files and sibling folders.** `.jsonc` data, model, metadata, and project files are read wherever Rojo reads them (previously skipped silently). Rojo projects can map folders beside themselves such as `"$path": "../shared"` (with pulls, Live Sync, and undo writing there too), and `rbx sr` and `rbx ss` search every mapped folder.
- **Open scripts in your own editor.** Turning on "Open scripts externally" in the Renium panel settings opens scripts from Studio in your editor, just like Rojo's plugin. If no editor opens the script, it stays open in Studio and the panel says so. Both that and Reveal Script also work without the VS Code extension by opening the file in your system's default program.
- **Rojo-compatible command lines.** `rbx serve`, `build PROJECT`, `sourcemap PROJECT`, `syncback`, `upload`, `fmt-project PROJECT`, `init --kind`, and `plugin install` accept Rojo's options so existing scripts and tasks work unchanged. `rbx upload` takes an Open Cloud key or, like Rojo, `--cookie`. `rbx serve` keeps Live Sync running across Studio restarts and project-file edits, and shuts down cleanly even when an editor terminates it forcefully. `rbx sourcemap` without a project file behaves like `rbx sm`.
- **Drop-in replacement for Rojo in `rokit.toml`, `aftman.toml`, or `foreman.toml`.** Adding `rojo = "Superwheat/renium@0.7.9"` routes every `rojo` call through Renium: tasks, GitHub workflows, `wally-package-types`, darklua setups, the Luau language server, and Rojo's own editor extension. Renium's updater leaves tool-manager-installed binaries alone and names the config file holding the version.
- **Fast builds in small and large Rojo projects.** On Windows, the first two builds in a fresh folder no longer wait for Windows to scan a copy of every script. Against Rojo 7.8.1 (release builds, measured alone), Roblox's game template rebuilds in **113 ms** on Windows (0.7.8 **979 ms**; Rojo **165 ms**), **30 ms** on macOS (**162 ms**; **28 ms**), and **52 ms** on Linux (**151 ms**; **54 ms**); first build is **169 / 39 / 58 ms** (0.7.8 **956 / 167 / 153 ms**; Rojo **149 / 27 / 49 ms**); sourcemap is **121 / 26 / 47 ms** (0.7.8 **750 / 103 / 152 ms**; Rojo **172 / 29 / 53 ms**). On a 4,800-script project, rebuilds take **274 / 105 / 144 ms** (0.7.8 **4,831 / 682 / 285 ms**; Rojo **1,556 / 205 / 292 ms**) and first builds take **297 / 127 / 199 ms** (0.7.8 **5,558 / 755 / 319 ms**; Rojo **1,498 / 203 / 338 ms**).
- **Respect Rojo project tooling.** `rbx build` no longer runs `wally install` or `rbxtsc` unasked in a Rojo project (which previously undid `wally-package-types` and rewrote `wally.lock`). Renium leaves a `sourcemap.json` belonging to another project file alone, and the VS Code extension leaves Luau language server settings untouched when `rojo` generates the sourcemap.
- **Rojo migration guide.** `rbx docs rojo` shows each Rojo command beside its Renium equivalent, along with Rokit, Wally, GitHub Actions, and editor setups.
- **Game-change summaries on GitHub.** `rbx vci --github` adds a workflow that comments on each pull request with what changed in the game: scripts, instances, and property values, summing up in words what the changed lines show one by one.
- **Linked packages.** Renium follows symbolic links and Windows junctions (as pnpm creates them in `node_modules`), so roblox-ts projects using pnpm and workspaces build, push, pull, and live-sync without an `.npmrc` setting. Edits go to the target file while the link stays. Links anywhere inside the same repository or workspace are followed; links pointing outside it are followed only when given their own `$path` in the project file, and otherwise named and left alone.
- **Libraries keep their files.** In a Rojo project, edits such as `rbx cr` or `rbx rm` no longer move the `init.luau` of a library with no other scripts beside its folder (where the library's own project file could no longer find it).
- **Agent guides only where an agent is present.** `rbx init` writes `AGENTS.md`, `CLAUDE.md`, `RENIUM.md`, and `RENIUM/` only when invoked by a coding agent or when one is installed. Override with `rbx init --guides always|never` or `rbx cfg set agentGuides never`; running commands in a Rojo folder no longer adds them.
- **The whole place as text in Git and on GitHub.** After `rbx vci`, Git stores each `.renium` store as text with one line per property while project files stay small, keeping pulls and pushes fast. Pull requests on GitHub show which value of which instance changed line by line, accept comments on that line, and merge with GitHub's own button, and `git blame` names who set each value. Diffing a 200,000-instance place takes about half as long as in 0.7.8 on Linux (**3.5 s**, was **6.6 s**; `rbx cmp HEAD` **1.5 s**, was **1.8 s**). In an ordinary project, most Git steps take up to **0.4 s** longer than in 0.7.8 (the first command in a new clone up to **0.8 s** once). New clones set themselves up on their first `rbx` command. In existing Git projects, run `rbx vci` again once everyone has 0.7.9 (0.7.8 cannot read the text) and commit what it stages. Until then the stores stay binary, and a new clone needs no `rbx vci` for `git diff` and `git merge`. Services with more than 50,000 instances or files larger than 8 MB stay binary there to keep Git fast; their changes appear in `git diff`, `git blame`, `rbx cmp`, VS Code, and the `rbx vci --github` PR comment.
- **Diffs of stores and models in VS Code.** Source Control, the timeline, and the Git tab show changed values in `.renium` and `.rbxm` files as lines of text.
- **Show History in the Explorer.** Right-click an instance to see who changed it or anything inside it, when, and from which value to which, with uncommitted changes at the top.
- **`rbx init` in a Git repository.** Sets up store diffs right away.
- **`rbx cmp HEAD PATH --log`.** Reports when no commit contains the path instead of claiming it is unchanged.
- **Place allowlists and inheritance filters.** `servePlaceIds` and `blockedPlaceIds` now work in `renium.project.jsonc`, and `isA` in `filters` matches a class along with every subclass inheriting from it.

**Studio plugins, captures, profiling, and macOS parity**

- **Drive Studio plugins from the CLI.** `rbx sp` lists the buttons, menus, and panels of every installed plugin. `rbx sp "Tag Editor"` clicks a button, `rbx sp "Tag Editor" click Search text Lava --shot` interacts with a panel and captures it, and `rbx sp view click Workspace.Wall` uses a plugin tool in the 3D view. It also answers prompts and supplies files to plugin file dialogs (`--file`).
- **Compare multiple variants in one recording.** `rbx perf --variant NAME LUAU` (repeated per variant) cycles any number of variants in the running game and reports each variant's CPU time, GPU time, slow frames, and draw calls beside the first, along with the scopes and scripts behind the difference.
- **Measure post-trigger effect peaks.** `rbx perf --since LUAU --every 5` repeatedly triggers an action and reports frame times for each half second afterward, catching spikes that whole-recording averages hide.
- **Analyze several MicroProfiler files at once.** `rbx perf analyze A.gprx B.gprx --scope pets` prints one summary line per recording.
- **Start recordings when an event happens.** `rbx rs --when 'Round.State == "Playing"'` begins recording just before the condition becomes true; `rbx re` waits for it and says if it never occurred.
- **Compare recordings side by side.** `rbx rf A.mp4 B.mp4` renders up to four recordings at matching timestamps in one image. Adds `--crop` to zoom into a region, up to 48 timestamps for `--at-ms` (was 12), and `--at-game` to jump to a `workspace:GetServerTimeNow()` time. `rbx sc` and `rbx inp` also accept `--crop` (including with `--frames-ms`) and validate timestamps before running earlier steps.
- **Separate saves on Apple Silicon Macs.** `--saves copy`, `--saves fresh`, `--seed`, and `--block-http` on `rbx play` and `rbx test` now work on Apple Silicon Macs too: the game reads real saves and writes to a throwaway copy (previously refused on macOS).
- **Packages on macOS.** `rbx pd`, `rbx pp`, and `rbx pu` now work on macOS, and pushes can update instances inside a linked package.
- **Studio-login requests and publishing on macOS.** Image uploads work without an API key, `rbx publish` supports `--as new` (and `--as ID` in a windowed Studio), and `rbx access call HttpRbxApiService` sends requests under Studio's login on macOS.

### Improvements

**Testing, errors, audio, and agents**

- **Every test error reported automatically.** After each command that touches a running test, Renium reports every unseen error from the server and all clients with its source line, including errors from your own Luau, between commands, right before the test ended, and from the opening moments of a test (even after Studio trims them past 512 lines). Repeating errors are reported again each time they occur ten times as often. Previously, only some commands reported new errors, only to the first of several agents, and discarded output still counted as reported. In JSON output, `stepErrors` is removed and `earlierErrors` lists errors instead of just counting them.
- **Player damage, falls, and deaths reported.** Those same test summaries note when the character was hurt, fell, or died, and where, so a check on a dead player cannot look like a pass.
- **Audible sound faults reported automatically.** Those summaries also flag sound problems players actually hear, once each and without recording: doubled playback, cut-off sounds, unreachable listeners, sounds drowned out by much louder ones, and missing range causing audio to carry through walls. `rbx rf`, `rbx as --details`, and sound uploads flag files that click because they start or end mid-wave; uploads also warn when loudness shifts sharply from the previous version.
- **Staged trial assets survive Studio updates.** Files from `rbx iu --stage` live in Studio's folder, so Studio updates wiped them and silenced the game. `rbx play -s` now restores them (including into another Studio installation), and `staged` in the reply lists any files modified since staging.
- **More world and screen faults caught.** `looksWrong` now flags large parts that look solid but let players pass through, parts solid on the server but not on the client, particles passing through walls or roofs, views left tilted after camera shake, low-contrast text, marks or text behind other text, controls hidden under Roblox's tool slots, and close buttons whose × is off-center by even one pixel.
- **First-draft polish checks and stronger guides.** Updated guides explain what makes builds, windows, and pickups look finished, what sizes touch and desktop players need, and why actions must give immediate feedback. `looksWrong` flags buttons under 44 px and small print (on phones and with `rbx dev set "HD 1080"`), lists that look abruptly cut off at their edge, windows leaving half a game button peeking out, dark cards that blend in on hover, text touching both edges of its box, flat single-color objects, and images where one glaring color fills a third of the frame.
- **`rbx go` navigates like a player.** Walks around NPCs and players, yields to oncoming characters, jumps over blockers standing in the only path, and turns the camera along the route. Stops in front of characters and prompts facing them (so custom prompts appear), handles prompts recessed inside a model, and lists the keys usable there. Works in games with custom character movement scripts, and `--tp` places the character in front of the target instead of inside it.
- **`rbx go` explains blockers.** Identifies closed doors (with the key that opens them), impassable characters, walls, and gaps with the gap width versus the character's reach instead of walking into them until timeout. Adds `--through Workspace.Guard`, `--through characters`, and `stoodStill` reporting what a walk waited for and for how long.
- **Walk and look inside `rbx inp`.** `rbx inp -p 1 go Workspace.Counter key E look Workspace.Sign --shot` chains walking and looking with other actions. `look` aims the camera like the mouse at a part, model, world GUI, or point and reports what sits at screen center.
- **`rbx wait 1500` waits 1.5 seconds.** Bare numbers from `1000` upward are now read as milliseconds, matching `rbx inp` (previously refused).
- **Stop useless steps after failed test actions.** After a failed `wait`, `go`, or start, later actions and measurements in that test are held back while screenshots, console reads, and `play -x` still run. Tests sent alongside a failed edit are held back more reliably instead of running for half a minute against unchanged scripts.
- **Kept checks catch new errors and name changed scripts.** `rbx do` compares the whole run's errors against those recorded when the check was kept, and on failure lists the scripts changed since it last passed.
- **Kept checks replay Edit changes.** `rbx do` now reapplies `rbx l --edit` steps before running the test and undoes them afterward (previously omitted).
- **Complete `rbx perf` captures and richer context.** `rbx perf` now records every frame of a busy server (previously Studio dropped most or all frames of slow games), lets `--a --b` produce verdicts there and in Edit, and names game errors plus other programs consuming heavy CPU or GPU during capture.
- **Menu-start games start immediately.** `rbx play -s` no longer mistakes a game sitting behind its own menu for a loading screen and waits up to 30 s.
- **One-line Roblox chat error.** The error Roblox's own chat logs at the start of some tests now collapses to one line noting it does not come from the game.
- **Update third-party packages.** `rbx pu` now updates packages owned by other creators (such as Creator Store packages) instead of refusing them.

**Captures and recordings**

- **Recordings flag visual jumps and glitches.** `rbx re` and `rbx rf` identify frames that clash with their neighbors (single-frame flashes, flipping parts, abruptly vanishing effects) with the frame number, timestamp, region, and before/at/after crops, instead of requiring manual review of every page.
- **Capture at any graphics level.** `--level 1` captures as a weak device draws and restores Studio's setting, `rbx sc --levels 1,8,21` places multiple levels side by side, and `--same-as before.png --level 1` highlights what differs.
- **Flag uninformative captures and extra visual faults.** `looksWrong` warns when lighting was still settling, when the camera sat inside or right against a part, and on client recordings flags screen faults and walking in place; `--from` names what occludes the subject from that viewpoint. Also flags z-fighting faces and screen text with poor contrast against the 3D world behind it.

**Speed, scale, and memory**

- **Faster pulls with little or nothing new.** `rbx pl` reads only what changed right after your own edits, alongside unpushed edits, and after more than five idle minutes. In a 209,000-instance place on a busy Linux machine: 0.2 s after pushing one of several scripts (was 4–5 s), 0.3 s when nothing is new (was 0.7 s), and 1.3 s after one Studio value change (was 2 s). `rbx pl -s SERVICE` reads only what changed too: 0.1 s when that service has nothing new (was 4 s) and 0.4 s after one value change there (was 3.7 s).
- **Faster small edits in big places.** In that same 209,000-instance place on Linux: `rbx ps` of one script takes 0.3 s (was 0.7 s), `rbx ps` after editing one or twelve scripts takes 0.6 s (was 2.2 s), `rbx se --push` takes 0.2 s (was 0.45 s), `rbx bs`/`ba`/`mv` with `--push` take 1.7–2.6 s (was 2.3–3.5 s), adding, renaming, or deleting a script takes 1.2–1.4 s (was 3.2–3.4 s), and the `rbx ps` and `rbx pl` after a new script take 0.3 to 0.4 s each (was 5 to 6 s).
- **Faster Studio structural pulls.** In that same 209,000-instance place on a busy Linux machine, `rbx pl` after creating, renaming, moving, or removing instances in Studio takes 1.2–1.9 s (was 2.7–4.1 s), and an `rbx ps` that finds something removed takes 2.3 s (was 6 s).
- **No full re-read after pushes by name, tests, or opened tabs.** Pushing a new script, a folder with only some edits, an unchanged file, `--replace-studio`, or a rewritten `sourcemap.json` no longer forces the next `rbx ps` or `rbx pl` to re-read the whole place (also when other files wait unsent or a named script was renamed). In a 209,000-instance place, the first `rbx pl` or `rbx ps` after a Play test or opening an unedited script tab no longer re-reads the whole place (was 5–6 s); only tabs with unsaved edits count, and reordered Studio sibling lists no longer trigger full reads.
- **Faster undo and comparisons in big places.** In a 205,000-instance place, undoing a pushed script edit takes 0.2 s on Linux (was 3.9 s) and 0.1 s on macOS (was 1.5 s). On macOS there, `rbx cmp studio` takes 0.2 s (was 1.8 s), `rbx pl` of one change takes 0.2 s (was 1.5 s), and `rbx ps` of a script edit takes 0.05 s (was 0.2 s).
- **Much faster mapped-folder projects on big places.** With `mounts` or `$path` folders inside changed services in a 198,000-instance place on Windows: `rbx ps` after editing a mapped script takes 0.6–1.2 s (was 7–7.5 s), a new script takes 2 s (was 19–27 s), `rbx pl` after such a push takes 0.4–1.1 s (was 10–28 s), `rbx pl` after one Studio value edit takes 0.6–0.75 s (was 1.3–1.6 s), and the first push into a place takes 13 s (was 27 s).
- **Faster non-mapped scripts and stores beside mapped folders.** In that same 198,000-instance place on Windows, `rbx ps` takes 0.8 s after an edit (4.7 s in 0.7.7), 1.5 s for a new script (14 s in 0.7.7), and 1.7 s after a deletion (17 s in 0.7.7); `rbx pl` after a new, renamed, or deleted script takes 0.5–1.1 s (7.8–17.7 s in 0.7.7).
- **Faster projects with many mapped folders (including converted Rojo projects).** Studio changes pull incrementally there too, including libraries with `default.project.json` and alongside `.model.json`, `.txt`, and `.meta.json` files, without copying unchanged scripts. With 40 `$path` folders: `rbx pl` takes 0.07 s after a push (was 1.7 s) and 0.08 s after a Studio value or attribute edit (was 1.8 s); `rbx bs` and `rbx rn` with `--push` take 0.15 s (was 0.7 s); `rbx cmp studio` takes 0.14 s (was 0.5 s); and after an edit, `rbx tr`, `rbx bg`, and `rbx rn` take 0.09 s (was 0.4 s) and `rbx bep` takes 0.14 s (was 0.4 s).
- **Incremental pushes after read-only link edits.** Changing a read-only linked file no longer forces `rbx ps` to re-read the whole place.
- **Faster browsing in mapped-folder projects.** Commands now assemble only the needed services and cache them for the agent's session. With 70 mapped scripts: `rbx tr`, `rbx bg`, `rbx in`, and `rbx sr` take about 0.015 s (was 0.03–0.04 s) and `rbx f` takes 0.03 s (was 0.3 s). With 100,000 parts beside mapped folders: `rbx tr`, `rbx bg`, and `rbx in` take 0.09 s (was 0.25 s), `rbx sr` takes 0.04 s (was 0.4 s), `rbx f` takes 0.2 s (was 2.3 s), and `rbx cp`, `rbx mv`, and `rbx mep` take 0.15–0.4 s (was 0.35–0.7 s).
- **Faster offline commands in big places.** With 100,000 parts: `rbx bs` and `rbx ba` take 0.08–0.15 s (was 0.11–0.22 s), `rbx f` takes 0.08 s (was 0.11 s), `rbx vct` takes 0.3 s (was 0.5 s), and `rbx pi` takes 3 s (was 3.8 s).
- **Faster script, package, and partial-build commands.** In a place with 100,000 parts and 3,000 scripts: `rbx sr` by instance path takes 0.09 s (was 0.33 s), `rbx sg --requires` takes 0.24 s (was 0.46 s), renaming a module and all its `require` lines takes 0.9 s (was 1.2 s), `rbx ck src` takes 0.27 s (was 0.63 s), `rbx lk` takes 1.5 s (was 4 s), `rbx lks` takes 0.75 s (was 1.4 s, now printing one line per link saying whether and where it differs), `rbx lk --check` takes 1.3 s (was 2.4 s), single-target `rbx build` takes 0.45 s (was 0.8 s), and `rbx bb`, `rbx bem`, and `rbx bss` take 0.1–0.2 s (was 0.25–0.45 s).
- **Faster edits, pushes, and pulls in small places.** Renium waits on fewer Studio frames per request. In a 540-instance place on Linux: `rbx bs`/`ba`/`mv`/`br` with `--push` take 0.07–0.09 s (was 0.11–0.15 s), `rbx ps` after editing one or twelve scripts takes 0.1 s (was 0.14–0.16 s), and `rbx pl` after Studio changes takes 0.08–0.14 s (was 0.11–0.22 s).
- **Faster first push, first pull, and daemon cold start.** In a 198,000-instance place on Windows, a first `rbx ps` of 70 new scripts plus the following `rbx pl` take 3.3 s combined (was 21 s); 70 new scripts without mapped folders take 3.6 s (6.2 s in 0.7.7); `rbx ps STORE` or `rbx ps -s SERVICE` beside unsent work takes 0.8 s and the following `rbx pl` takes 1.9 s. After an update or daemon restart, the `rbx pl` after the first push takes 0.5–2 s (was 4.5–8.5 s), and just-opened places with Studio-filled or omitted defaults benefit too. Cold-starting a daemon with a small place open on Windows answers in 1.2–3 s (was 2.5–5.5 s).
- **Faster commands while Live Sync runs.** `rbx ps` and `rbx pl` stop rescanning every project folder to keep watching, and after a new daemon takes over Live Sync (such as after an update), commands after `rbx lof` no longer re-read the whole place. In a 209,000-instance place on Linux under Live Sync: `rbx ps` of a script takes 0.5 s (was 0.8 s), the following `rbx pl` takes 0.9 s (was 6 s), and the next `rbx ps` takes 0.3 s (was 9 s). On a Windows machine without a graphics card, `rbx lon` starts in about 0.5 s (was 1.1 s); on Linux with one changed file in a small place, it starts in 0.45 s (was 0.6 s), and in a 209,000-instance place in 0.8 s (was 1.3 s).
- **Fast `rbx dev stop` on Windows.** Ending device emulation on Windows computers without a graphics card takes 1–1.6 s (was over a minute) and also closes Studio's new device bar above the viewport.
- **Faster console reads and test stops on big games.** In a game with 1,174 scripts and about 500 errors on Windows, `rbx co --all --limit 2000` takes about 1 s (was about 20 s) and `rbx play -x` takes 3 to 5 s (was 10 to 17 s).
- **Lower daemon memory and automatic restart.** On Linux, the background process releases memory left behind by graphics drivers and system libraries after recordings, holding about 40 MB after a series of them (was 120 to 200 MB). If an idle daemon ever exceeds 2 GB for any reason, a fresh one replaces it automatically while commands wait and Studio and Live Sync stay connected.
- **Linux multiplayer tests start simultaneously.** During the two-minute sign-in renewal window every 15 minutes, `rbx play -s -p N` no longer waits up to a minute and starts windows sequentially. Studios now coordinate automatically; only an unguarded Studio (`signIn` in `rbx dr`) still starts one by one.
- **Lighter tests on macOS.** Renium-started tests on macOS now also defer Studio's own panels until someone interacts with the window, matching Windows and Linux.
- **High concurrency for many agents.** The background process accepts up to 512 simultaneous commands (was 16). One agent's commands no longer probe every other agent's Studio, and pushes and pulls across different Studios no longer wait for each other. Commands that run at the same moment have threads of their own, so agents that push into large places at once no longer hold each other up; the background process may use up to 1.5 GB for some seconds while sixteen do that.
- **Lower CPU and memory when opening Studio.** Renium caches what it discovers in Studio's binary once per computer and Studio version instead of per background process. On Windows, Renium's share of opening Studio uses 1 s of CPU time (was 3.4 s), and eight agents with separate daemons use 320 MB total (was 610 MB).
- **Less background polling on Windows.** Discovering running Studios no longer enumerates every thread on the system: with 760 programs open it takes 0.1 ms instead of 15 ms (run twice a second with audio control on and ~30 times a second during test starts). Studio with `rbx fps unlock` no longer rewrites a file five times a second.
- **`rbx ck --types` shows only new issues.** With uncommitted script changes, `rbx ck --types` prints only type errors and warnings not present in the last commit and counts the rest. Pass `--all` to list everything.

### Bug fixes

**Sync, stores, and mapped folders**

- **Attributes changed in Studio after a push.** When a following `rbx pl` read an entire service (common with `mounts` or `$path`), it could read the pre-change state, report nothing new or pull an older value, and let a later folder push overwrite the Studio attribute.
- **Values pushed alongside a move.** Changing a value while moving, adding, or renaming in the same service (when Studio had unpulled edits) could send only the structural edit in a push or `rbx rev --apply-studio` while reporting everything verified. Studio now receives the value too.
- **Mixed line endings in scripts.** After adding Unix (LF) lines to a Windows (CRLF) script, a second edit could fail with "Studio changed the same thing since the last sync" even though nobody edited it in Studio.
- **Stale reference names in older store commits.** When a store referenced an instance by an old name, `rbx ps` sent the old name, reported Studio didn't take it, and left the stale name in the file. The next pull or Live Sync now updates it to the current name.
- **Single undo for commands that rewrite scripts.** After `rbx rn`, `rbx mv`, or `rbx se` with `--push` also rewrote scripts (such as `require` lines), `rbx rev --sync latest` reverted only the scripts and left the rename. It now reverts the whole command.
- **No phantom changes on just-opened places.** Opening a place no longer causes the first `rbx ps` (and subsequent pushes) to list up to seven services with Studio-generated changes (default values, chat settings, terrain, camera, script IDs). Only services with real changes appear, and `rbx cmp studio` skips those too.
- **`rbx cmp studio` in script-only projects.** Previously reported both sides equal even when `Gravity`, lighting, or whole models differed in Studio. It now compares every synced service.
- **Clamped values in project and metadata files.** When Studio clamps a value (such as a 5,000-stud part in `renium.project.jsonc`), the second push no longer forgets it and lets `rbx pl` overwrite the file with Studio's value. The file keeps its value and every push names it.
- **`rbx ps -s SERVICE` on fully mapped services.** No longer fails with "is not there, nor was it at the last sync" when all scripts in the service come from `mounts` or `$path`.
- **Deleted or renamed mapped folders in Studio.** `rbx ps --replace-studio` now restores the full folder (including parts and attributes) instead of only scripts, reporting `unchanged`, or failing with "Could not identify the previous instance". Folders renamed in Studio no longer remain beside the file copy, and any remaining copy is named.
- **Re-added mapped folders.** A folder removed from the project file, deleted in Studio, and mapped again later (such as on another branch) no longer counts as deleted in Studio and gets skipped by `rbx ps`.
- **Libraries containing their own `default.project.json`.** Commands targeting something inside a mapped library no longer treat the library as the project root (which previously broke `rn`/`bs --push`, wrote Renium guides and `.renium/` inside the library, triggered "Store migration conflict", and let `ps --replace-studio` drop the library's parts and attributes). The outer project stays in charge, and the library's non-script instance data moves automatically into the outer project's `instances` folder.
- **Reference changes in Studio.** `rbx ps` now reports Studio changes to `ObjectValue`, `PrimaryPart`, and other references.
- **Deleting mapped folders containing `.meta.json` scripts.** No longer prompts for conflict resolution when nobody edited Studio.
- **`PrioritizeLightingQuality` on older places.** When Studio fills in `PrioritizeLightingQuality` on an older place, `rbx pl` now writes it instead of treating the omission as identical so offline builds match Studio visually.
- **Empty `StyleRule` diffs.** `rbx cmp` no longer reports an empty `StyleRule` as changed.
- **Property edits after an unpushed class swap.** After `rbx bs ... -p ClassName=ScrollingFrame` without `--push`, pushing a property unique to the new class no longer fails with "is not a property of Frame", answers `ok` without sending it, or gets omitted by the next `rbx ps`.
- **Unsent moves under a newly added instance after conflict.** When a pull ended with a conflict in the same service, the next pull no longer reverts a move made beneath a new instance on both sides; it stays and goes out with the next `rbx ps`.
- **Duplicate `Use2022Materials` in place files.** Building or saving after `rbx pi` could write both the old and edited `Use2022Materials` values, causing the next `rbx pl` or `rbx pi` to fail with "Settings bytecode gives one instance two values of a property". New files write it once, and existing files read Studio's effective value.
- **Unmapped files in packages with `default.project.json`.** Pulling a script beside such a package no longer deletes scripts excluded by the package's project file (such as its tests), and the package gets no store of its own unless something inside needs one.
- **Model files referenced directly by `$path`.** `rbx pi` no longer fails with "Projected model no longer contains its canonical root" for `.rbxm`/`.rbxmx` files named by `$path`, models with references build cleanly even when renamed in the tree, and unchanged model files stay byte-for-byte identical.
- **`--project` ignored beside `default.project.json`.** `rbx bep --project test.project.json` previously built `default.project.json` silently; every command now uses the file you pass.
- **Settings changed in Renium's panel without VS Code open.** Live Sync kept running, but its wait for Studio changes returned immediately on repeat (even after closing and reopening Studio), leaving `rbx lst --wait` waiting until timeout and claiming Studio changes were still being pulled.
- **Data files deleted in a place closed without saving.** A `.json`, `.toml`, `.txt`, `.meta.json`, or `.model.json` file in a Rojo project deleted or changed after the last save no longer returns as a script or conflict when the place reopens. That includes files whose line endings Git has changed since.
- **"Not saved" without a change.** In large places, Studio logs internal changes soon after opening or first rendering. Read-only `rbx l` calls no longer claim them as their own, so `rbx status` and `rbx play -x` stop calling an unmodified place `unsaved`.
- **`git clean` beside a running Renium.** After deleting `.renium` while Renium ran, `rbx ps --yes` reported nothing changed and a subsequent `rbx pl` refused after a Studio edit because no baseline existed. Pushing now writes that baseline again.
- **Pushing a new read-only link copy.** After `rbx lka` and `rbx lk`, `rbx ps` with a path or `-u` no longer refuses the new copy of a package with "Cannot edit read-only link" when it contains scripts.
- **First build of a new project.** `rbx build` creates the `build` folder when it is missing instead of failing with "Failed to write".
- **Data files in `adapters`.** A push after `rbx ad build` no longer fails with "was not created in Studio" for text, CSV, and model files, and later changes to them no longer turn into conflicts.
- **Pushing one script with what it holds.** `rbx ps ... -i ID` on a script now also sends folders, values, and other instances stored below it. Previously it sent only the script and the scripts below it, and still reported the push as verified.
- **Scripts open in a Studio tab.** After Luau (such as `rbx l`) changed the `Source` of a script that was open in a tab, sending the text the tab still showed, as an undo does, no longer fails with "Source verification failed" until the tab is closed.
- **Scripts in writable link copies.** `rbx lk` now writes the scripts of a writable copy as files, as it already did for read-only ones. Previously `rbx ps` created the copy in Studio without its scripts and reported it verified, the next `rbx pl` removed them from the project too, and `rbx lk --force-targets` could delete the original's script files.

**References, scripts, and moves**

- **Cross-service references after Studio moves.** When Studio renamed or moved the target of an `ObjectValue`, `SoundGroup`, or other cross-service reference, Live Sync (and `rbx pl` when the referring file had local edits) kept the old path, causing phantom `rbx cmp studio` diffs after reopen and empty references when pushing new instances. The path now updates.
- **References into a service whose store file disappeared.** When Git removed `instances/SERVICE.renium` and Live Sync or `rbx pl` rebuilt it from Studio, cross-service references now update to moved targets' current paths (including file-only references to instances Studio moved before Live Sync started). `rbx ps --replace-studio` without that file no longer empties references on the next Live Sync, and stale paths from restored older commits update to the current location.
- **References to an instance recreated by push.** When Studio deleted an instance and a push recreated it, cross-service references now repoint to the new instance instead of staying on the deleted one and disappearing on the next pull after save/reopen.
- **References to a script kept by conflict resolution.** Keeping a script deleted on one side and edited on the other now preserves references to it in the files instead of emptying them.
- **Same-named instances moved from two parents.** Moving same-named instances from two different parents into a third in one push now preserves their exact file order in Studio so follow-up pushes cannot mix them up.
- **New script beside a cross-service move with a missing store.** While the target service's `instances/SERVICE.renium` is gone, file-editing commands (`rbx se`, `rbx mv`, etc.) no longer mistake a new script in the old folder for the moved one and lose its text.
- **Service whose files were all removed.** When Git removes a service's store and script folder, pushing unrelated changes no longer empties that service's scripts in Studio.
- **Studio additions inside a folder moved in files.** Moving a folder in files while a script is added to it in Studio no longer duplicates the folder and script at the old location.
- **Edits saved in Studio on a file-moved instance.** After changing an instance's value in Studio and saving (while files had moved it to another service), `rbx pl -s SERVICE` no longer makes Renium re-send the old value after reopen.
- **Cross-service Studio moves after partial pull and unsaved reopen.** After moving an instance to another service in Studio, running `rbx pl -s` on only the old service, and reopening without saving, the next push or Live Sync keeps the instance instead of deleting it; it reports Studio holds it and the next `rbx pl` pulls it in.
- **Studio-only script when files are gone.** When Git removed a service's files and moved surrounding items, `rbx pl` now writes the file for a Studio-only script instead of treating it as deleted.
- **Renamed scripts held during conflict decisions.** Reopening without unsaved work when both sides changed a service no longer pushes renamed or moved scripts immediately (creating duplicates in Studio); they wait for the decision and are listed in the reply.
- **Deletions after a missing store returned.** Instances added in Studio while `instances/SERVICE.renium` was missing, then deleted and synced, no longer reappear after reopening without saving.
- **New Studio reference to a file-moved instance.** `rbx pl -s` of the old service no longer drops the target of such an `ObjectValue`, and deleting it in Studio no longer makes the next push or Live Sync recreate it empty.
- **Script moved beneath its own descendant.** Renaming or moving a folder while moving `Tool/init.luau` to `Tool/Kid/Main.luau` in one step no longer fails on the first try with "Cannot set Parent to the instance itself or one of its descendants".
- **Imports to dotted paths.** `rbx ip --path-json A.B` now adds both the script file and its instance (instead of failing after writing the file) and reports created, overwritten, and unchanged items.
- **Last instance of a project file renamed in Studio.** Renaming the last instance under its parent in a project file's `tree` (or replacing it with another) could crash `rbx pl` and Live Sync while writing the file; they now update it while leaving the rest intact.
- **Studio edits to a refused value.** When Live Sync sent a value Studio replaces (such as a sound's `Volume` of 50) and someone later set a different value in Studio, the next `rbx pl` mistook it for the replacement and skipped it. It now pulls into the files.
- **Project-file values after Live Sync.** Live Sync did not record values it pulled into the project file's `tree`, so after `rbx lof`, if Studio held the old value again, `rbx pl` kept the newer one as local work. Pulls now update it.
- **One file per script.** Reopening a place not saved since a script gained its first child no longer leaves `rbx lon` writing both `Name.luau` and `Name/init.luau`.
- **New scripts beside a missing store file.** After `rbx ps --replace-studio` sent a new script into a service with a missing store file, later pushes no longer delete it in Studio or fail with "Studio did not retain pushed project changes".
- **References when both sides moved.** When Studio renamed an instance and files renamed or moved an ancestor folder, `rbx ps` and `rbx lon` no longer ask which reference to keep when both point to the same instance. Cross-service file moves also no longer leave references empty after an unsaved reopen or written with the old path during `rbx lon`.
- **Script beside a deleted twin.** Deleting one of two scripts with the same text and moving the other's folder to the deleted one's service no longer makes the next `rbx ps` or `rbx lon` delete the remaining script's file.
- **Moved script with an addition from Studio.** Moving a script that `rbx lon` had brought from Studio to another service, while Studio put something into it, no longer leaves the old script in Studio beside the new one.
- **Two moves that put instances into each other.** When files moved a folder into one that Studio had moved somewhere inside that folder, `rbx ps` failed with "Settings bytecode hierarchy contains a parent cycle". It now lists the two moves as a conflict to decide.
- **New scripts keep their ID.** When Git or another tool rewrote a `.renium` store during a push in a mapped-file project, a later push could send the new script with another ID. The same push now adds the script to the store with the ID Studio got and leaves the rest of the store intact.
- **Case-only renames.** On Windows and macOS, renaming a script or folder in case alone (such as `config` to `Config`) now arrives under its new name in both Live Sync and builds. Previously, renaming back could leave the old name in Studio.

**Studio, tests, and multi-agent workflows**

- **Faster agent churn on Windows.** Starting a new daemon no longer slows by 0.4 s per previously exited daemon (5 s extra after 12 agents) or waits 2 s on other agents' Studios.
- **Strict Studio isolation with `RENIUM_DAEMON_NAME`.** Commands using a named daemon no longer wait half a minute on another agent's Studio, report that agent's file, share one Studio for two agents opening the same published place, or close the wrong window with `rbx sx --terminate`. Unowned Studios are ignored immediately.
- **New daemon started during a Play test.** On Windows and Linux, a fresh daemon no longer mistakes a Play client's copy for the Edit place (causing "retry the sync", "Native import target differs from the editor transaction", and failed Live Sync restarts). If Live Sync cannot restart for another reason, the message notes it is off and points to `rbx lon`.
- **Port reuse after daemon exit on Linux.** In big places, ports stayed briefly busy after `rbx dm stop`, updates, or daemon replacement, causing the next command to report a port conflict or move to ports the open Studio never connected to.
- **Comparing or publishing during Studio changes.** `rbx cmp studio` and `rbx publish` retry reading the place instead of failing with "retry the sync".
- **No-op `rbx lk` writes.** `rbx lk` no longer reports or rewrites stores that are already up to date.
- **Plugin startup stays responsive under heavy load.** Renium's plugin no longer loads all class metadata during test startup and yields regularly so Studio does not kill it as unresponsive. On a heavily loaded Linux machine, startup per test window drops to about 0.65 s (was 1.0 s).
- **Stop unreachable tests.** `rbx play -x`, `rbx play -r`, `rbx play -s`, and `rbx test` fall back to Studio's own Stop when the test has no reachable plugin (for example after Studio terminated it), instead of failing until stopped manually.
- **Lost sign-in caught immediately.** When multiplayer test windows show the Roblox sign-in screen, `rbx play -s` fails right away on the first request instead of waiting 100 s and suggesting a retry.
- **No more "user_Renium.rbxm is not responding" popups.** Commands may now run up to 90 s without pausing (previously Studio prompted after 10 s, such as when `rbx l` added 200,000 instances under Live Sync or the system stalled). If a chunk still blocks Studio past its limit, Renium dismisses the dialog automatically so Studio keeps running, and `rbx` names the dialog instead of blaming machine load.
- **Stuck "not responding" dialog cleaned up.** On Windows, macOS, and Linux, closing or crashing Studio while that dialog is open now removes the dialog instead of leaving it on screen until clicked.
- **Failed saves return immediately.** When a folder is read-only, the disk is full, or another app holds the file, `rbx save` and other save commands immediately return Studio's error with free disk space and close the "Save File Failure" dialog instead of waiting 120 s.
- **Tests no longer stall waiting for account settings.** When many Studios start at once and Roblox is slow to deliver account settings, tests now start without waiting instead of timing out `rbx play -s` after 40 s and `rbx play -x` after another 40 s (Windows, macOS, and Linux).
- **Windows PID reuse across Studios.** With multiple Studios open, closing another Studio's test window could make `rbx play -s -p 2` fail with "The window of a player ended while it started" if Windows reused its PID.
- **No leaked shell file descriptors.** On Linux and macOS, Studios and daemons started by Renium no longer keep files and locks open from the launching shell.
- **Slow `--saves copy` connections.** Startup waits up to 60 s (was 25 s) for Studio to reach stores while a large place loads, and names what is holding them up.
- **Windows `"belongs to multiple processes"`.** Pushes no longer fail with this error when another program or recently exited process shares a local port number.
- **Post-update `"Access is denied"` on Windows.** Several commands hitting Studio simultaneously right after an update no longer fail with "Access is denied".
- **Studio beside another background process.** A Studio no longer accidentally connects to another daemon running with its own data folder (leaving `rbx so` timing out after two minutes with "has not connected").
- **Games drawn on the interface and falling first characters.** `rbx play -s` and `rbx test` no longer treat full-screen UI games or menus split across `ScreenGui`s as a loading screen (saving up to 30 s), or wait 10 s when a custom-character game lets the first character fall out of the map.
- **Published places after a crash.** In a folder without a local place file, `rbx ro` reopens the published place after a crash instead of opening a local place built from files.
- **Escape closing the Roblox menu.** `rbx inp key Escape` no longer reports nothing changed when it closes the Roblox menu before checking.
- **Studio 0.752 compatibility on Windows.** Early Studio 0.752 builds hit `0xE413` on Studio-login `rbx access call HttpRbxApiService` and uploads, loaded all Studio panels on test start, and could hang when stopping a test mid-mesh creation. Renium now locates what it needs in 0.752 as well.
- **Agents on copies of the same game.** Since 0.7.8, several agents pushing simultaneously through one background process (or a single push recreating several hundred instances, such as replacing a service) could hang until terminated. A late-answering import in one Studio also no longer stalls pushes and pulls in others.
- **Pushes right after Studio opened on Linux.** Two threads in Renium's Studio-side component could deadlock while Studio opened, causing pushes and pulls to fail with "Only 1/2 persistent main plugin bridge channels are ready" and `rbx cmp studio` / `rbx save` to hang until Studio reopened.

**Instances, properties, and builds**

- **`rbx ps -i ID` with textures or empty `MeshPart`s.** Pushing a part containing a `Texture` or `Decal` no longer reports `"verified": false` without a reason (or triggers a full re-read next push), and `MeshPart`s without a mesh no longer fail with "Mesh geometry requires numeric values". Both push and verify cleanly (including clearing a mesh), and anything unverifiable is named.
- **Removed attributes when moving into a newly added instance.** Combining an add, a move into it, and an edit in one command now removes attributes on the moved instance that the files dropped, instead of leaving them in Studio silently.
- **Engine-only transient instances skipped.** `WorkspaceAnnotation`, `DataStoreOptions`, `AudioSearchParams`, and similar instances Studio never saves no longer cause `rbx pl` to fail with "Studio changed the place during native export; retry the sync".
- **`rbx ps -i ID` overwrites Studio-only defaults, tags, and attributes.** Now restores defaults, and removes tags and attributes only Studio holds (0.7.8 left them while reporting `"verified": true`). Any value Studio refuses is named without blocking the rest.
- **Live Sync catches `SoundId`, `AudioPlayer.Asset`, `SurfaceAppearance` maps, and `ApplyMesh`.** These changes now pull immediately under Live Sync (0.7.8 waited for `rbx pl`), and `rbx ps -i ID` detects mismatches on them.
- **`DragStyle` and `Motor.DesiredAngle`.** First push of `DragDetector.DragStyle` and undo of `Motor.DesiredAngle` no longer fail with "Studio rolled the transaction back instead of committing it".
- **Coupled Studio properties (`changedAlong`).** Writing properties Studio updates in pairs (such as Studio setting `SpecialMesh.MeshType` to `FileMesh` when given a `MeshId`, plus seats, input bindings, and certain constraints) now sends both when specified, syncs the partner back under `changedAlong` when sending only one, and reverts both on undo (fixing 0.7.8 false verified states, follow-up conflicts, and leftover `MeshType` values).
- **Joined parts beside Studio changes.** When moving a part alongside unrelated Studio edits in the same service, parts moved along with it now also update in the project files.
- **`BodyVelocity.Velocity`.** Now pulled and verified instead of being skipped as a moving part's runtime velocity.
- **Tags in the review window.** Displays actual tag names instead of "Structured value".
- **Removing tags and values verified cleanly.** Pushing removed tags or cleared values (like `MeshId`) now verifies properly instead of returning `"verified": false` with no reason and slowing undo by several seconds.
- **Axis properties on `DragDetector`, `AlignOrientation`, and attachments.** Changes to `Axis`, `PrimaryAxis`, or `LookAtPosition` in Studio now pull as the saved `Orientation` or `CFrame`, preventing a later push from turning the instance back.
- **Clearing `Decal` or `Texture` images.** Pushing an empty image over a populated one no longer stops with "Studio changed Workspace while the filesystem transaction was staged".
- **`LinearVelocity.LineDirection` relative to an attachment.** Pushes and undos now apply it cleanly instead of Studio refusing the value.
- **Properties Studio saves under alternate names.** `Humanoid.Health`, `IntConstrainedValue`/`DoubleConstrainedValue.Value`, `TrussPart.Style`, `MeshPart`/union `FluidFidelity`, and `BallSocketConstraint.MaxFrictionTorque` now push, pull, and compare properly instead of reporting `"unchanged": true`, pulling nothing, or claiming equality in `rbx cmp studio`.
- **Newer text properties.** `PlayerRole.Text` and `ProximityPrompt.CollisionGroup` compare as their current text values instead of failing verification in `rbx ps -i ID` or flagging undo conflicts.
- **Empty-named ancestors.** Instances under an empty-named parent can now be read and edited, and a mesh there no longer blocks loading all other meshes in the place.

**Captures, packages, and platform fixes**

- **Fewer false alarms in `looksWrong` and `soundsWrong`.** Icon-font glyphs are no longer judged as words, full-screen click-catcher buttons no longer count as hidden under Roblox's top bar, and sounds no longer count as late starting at 0.1 s.
- **Expired and active recordings.** Expired recordings no longer block the next `rbx rs` in the same Studio (and the reply names the expired file). Active recording refusals state which project holds it, since when, and how to stop it.
- **`--size` and `rbx gfx` restore automatic graphics.** After `rbx rs --size`, or after `rbx gfx restore` / test end following `rbx gfx N -p 1`, Studios on automatic graphics return to automatic instead of staying pinned at a raised level.
- **Accurate recording duration without a window.** Films recorded from a Studio without a window no longer deliver frames almost two seconds late and run longer than what happened.
- **Ending films on Windows.** With Windows' own encoder, finalizing a film could take up to a minute when Studio had drawn nothing for a while before stopping (in 0.7.8 too): a test that took 91 s now finishes in 0.2 s. Films also stop reporting frames or time as lost when that gap came only from finalizing the file, and the thin edge of a turning object is no longer flagged as a glitch.
- **Roblox packages on Windows.** `rbx pu` and `rbx pp` work again after Studio's October change broke them inside Studio; when Roblox refuses, both report the reason, and `rbx pd` stops marking untouched packages as changed.
- **Slow `rbx access` requests.** No longer times out after 5 s while Studio finishes a web request. Also removes `HttpRbxApiService` methods Studio no longer answers (`GetAsync`, `PostAsync`, and `GetDocumentationUrl`).
- **Symlinked macOS paths (`/tmp` and `/var`).** `--place` and `rbx so` now match open places whose paths go through symlinks like `/tmp` and `/var`.

## 0.7.8 - 2026-12-28

This release cuts token use and test times, runs commands for different Studios in parallel, scales sync and builds to 2.4 million instances and 182 MB of Terrain, and fixes dozens of rare edge cases in Live Sync, partial pushes, same-named instances, and multi-Studio workflows.

### Improvements

**AI agents, CLI, and testing**

- **AI agents write and read less for the same work.** The MCP tool now accepts commands as plain lines, with scripts, Luau, and instance trees directly below them instead of quoted arrays. In a project with hundreds of scripts, `RENIUM/map.md` is about 40% shorter while still naming every script. Answers no longer repeat the batch you just sent or the file path of an image you can already see. In the published Studio MCP comparison tasks, this format uses 16% fewer tokens to write. Callers sending `args` and `steps` still work.
- **No agent gets stuck behind a long call.** When an MCP call runs longer than a minute, Renium now reports what is running and lets the agent wait for the rest, inspect the game alongside it, or simply send the next command (which stops the long one in about 0.1 s). Previously, every later call for that place waited with no answer, so one mistyped wait could stall an agent for an hour.
- **Heredocs and `$'…'` escapes in MCP `run` edits.** In the MCP tool's `run` field, `rbx se FILE` now accepts `OLD` and `NEW` as two blocks below the command with their own end marks (`se FILE <<'OLD' <<'NEW'`, or starting the second block right after the first one's end mark), and arguments can use Bash-style `$'…'` strings with `\n` and `\t`. In 0.7.7, the first form failed with "has no OLD NEW pair" and the second treated `$` as literal text, forcing agents to rewrite the edit.
- **SEARCH/REPLACE blocks in `rbx se`.** `rbx se` now accepts edits written as SEARCH/REPLACE blocks (`<<<<<<< SEARCH`, old lines, `=======`, new lines, `>>>>>>> REPLACE`), as well as edit text with a single `=======` line between the old and new text, either as a value or on stdin, with several blocks at once. An empty replacement removes the matched lines. 0.7.7 refused them.
- **Write instances as an indented tree.** `rbx ba - --push` accepts the same format that `rbx tr` and `rbx ui` print: one line per instance with its name, class, and values, indented beneath its parent. Errors point to the exact line. JSON batches continue to work as before.
- **Player paths and nearest same-named targets.** `rbx go`, `rbx sc --look-at`, and world clicks accept `Workspace.me`, `Workspace.p2`, or `Workspace.Player2` for a player's character. When several instances share a name (such as `Workspace.Coins.Coin`), commands pick the nearest one instead of asking for an index and report which one they chose. Chaining `rbx go Coins.Coin Coins.Coin Coins.Coin` walks to three different coins.
- **Shorter UI paths.** A path can leave out frames in between: `Shop.Buy` finds the button inside `Shop.Window.Buy`.
- **More compact inputs.** `rbx sc --device "iPhone SE"` captures on that device directly, and colors can be written as `rgb(255, 136, 0)`.
- **Tests skip idle frame waits.** While a command waits inside a running test, Renium skips the idle portion of each frame where Studio only waits for the next frame. The game still receives the same frames and sees the same elapsed seconds on its clocks, while `rbx go` over four platforms drops to 7 s on Linux and 12 s on macOS (was 22 s), and three clicks with pauses and damage checks drop to 3 s and 6 s (was 7 s). Actual savings depend on how quickly your computer processes each frame. Time stays real during `rbx perf` and recordings, inside chunks that count frames, while you interact with Studio's window, and while the game waits on the web, asset loads, or sound playback.
- **Shorter test replies.** Clicks, waits, walks, captures, and device switches report what they observed without repeating what you just asked for. Inside a batch, a step failing for the same reason as an earlier one simply references that step.
- **Skip dependent steps after a failed click, walk, or wait.** After a click, walk, or wait fails, Renium holds back later clicks, walks, waits, recordings, and `perf` calls in that test, both in the same call and in calls sent together with it. In 72 benchmark games, no click behind a refused one ever went through; each only waited two seconds. After a failed step, `play -x`, `play -r`, and `play --leave` in the same message are held back too. Luau, screenshots, and reads still run.
- **Live `StarterGui` edits in a running test.** Values given to `StarterGui` elements with `--push`, and elements added there, now appear right away on every client in the running test, including inside cards and rows that the game's scripts cloned from a template (previously, seeing them took a new start). This only happens in a test started by the same agent; in one started by the user or another agent, the reply notes that it was left alone. Two rounds of layout edits with a picture each took 1.5 s this way, vs. 67.3 s with a new start for each (measured on Linux, phone layout, two edits).
- **`saved` reads players who left and waits for open saves.** `saved("Player2")` now also reads a player who has already left the test, and `saved` waits for a save that the game still has open (0.7.7 answered that nothing was saved).
- **Solo rejoin after multiplayer save tests.** After a test with several players, `rbx play -r -p 1` with `--saves copy` loads what Player1 saved in an ordinary test (5.8 s in Studio vs. 27 s for the two-player start). A restart with fewer players drops any start condition that names a missing player and says so, and in ordinary Play a wait for `p2` ends right away instead of timing out.
- **Richer `rbx inp` and `stand` feedback.** `rbx inp` now reports when one press opened a window and a later one in the same command closed it again (previously it answered that nothing changed). When a chunk with `stand` does not return its result, a note still says with the time that the character died, was moved, or that the target was removed.
- **Updated agent guides for fewer restarts.** The guides now tell agents to put all checks into one start and name what needs no new one.
- **Faster wrong-name feedback in `rbx pr`.** `rbx pr` now reports after 2 seconds (was 8) when a Play client shows no matching UI element.
- **Shorter answers after opening and restarting.** `rbx ro` reports the open place in one line, matching `rbx so`, and `rbx play -r` on a multiplayer test no longer repeats the player count.

**Speed, scale, and memory**

- **Faster recovery after opening a place with large unsaved work.** When Studio opens without work it previously received, re-sending 28,000 values under one folder takes under a minute instead of two, and `rbx ps -i ID` on that folder takes 18 s (was two minutes).
- **Incremental `rbx ps -u` and `-t PROPERTY`.** Whole-service `rbx ps -u` and `-t PROPERTY` now send only what changed in the files. In a 205,000-instance place on Linux, pushing one changed value takes 0.7 s, and a no-op takes 0.1 s (was about two minutes).
- **Parallel work across multiple Studios.** Commands targeting different projects no longer block one another: pushes, pulls, Play starts, and Live Sync starts run concurrently, including across multiple agents. Two pushes of 1,500 scripts each sent simultaneously to two Studios on Linux both finish in 3 s (was 7.5 s). Commands for the same Studio or project still run in order.
- **Fast sync in tag-heavy places.** Renium no longer loses track of Studio's changes in places packed with tags, which previously forced full re-reads on every command. In a 212,000-instance place with 216,000 tags on Linux, no-op `rbx ps` and `rbx pl` take about 0.2 s (was 13–14 s), and setting a value on 55,800 parts takes 2.2 s (was 15 s).
- **Incremental pulls after pushing instances.** After pushing added, removed, renamed, or moved instances, the next `rbx pl` reads only what changed: 0.6–0.9 s in a 200,000-instance place on macOS (3.2–3.7 s in 0.7.6). `rbx lon` and `rbx cmp studio` do the same.
- **Lighter searches in huge place files.** `rbx q` now reads only the fields your query asks for. In a 603,000-instance file on macOS, it finishes in about 1 s using 0.5 GB of memory (was 2 s and 3.5 GB), and listing properties of every instance takes 4.6 s (was 13.3 s).
- **Instant wrong-path errors and huge trees.** Nonexistent paths fail right away: 0.5 s with 300,000 parts directly under Workspace on macOS (was 6.5 s). `rbx tr` displays that same parent in 0.3 s (previously minutes).
- **Unretained properties no longer slow every sync.** Projects containing a value Studio does not keep no longer force every push and pull to re-read the whole place.
- **Faster Live Sync in big places.** `rbx lon` picks up from the last sync and reads individual Studio edits instead of whole services. In a 211,000-instance place on Linux, a value edited in Studio lands in files in about 0.7 s (was about 4 s), and a script edit lands in about 0.3 s (was about 1.2 s). Twenty values changed in files settle in Studio in 0.5–0.7 s, and starting Live Sync after new instances or scripts on both sides takes about 5 s.
- **Faster mapped-folder projects on big places.** When a project uses `mounts` or `$path`, pulls and Live Sync now re-read whole services only for the services those mappings touch instead of every changed service. With 60,000 parts in another service on Linux, a script edited in Studio lands in files in about 0.4 s (was 1.4 s), and a part value edit lands in about 0.5 s (was 1.5 s).
- **Complete, faster `SurfaceAppearance` pushes on macOS.** `rbx ps` now writes and verifies every `SurfaceAppearance`. In a 209,000-instance place with 13,854 of them, it completes in 16.5 s (was 50 s, with 3,765 left for the next push).
- **Faster first sync on big places.** When a project and its open place have never synced and one side has new content, the first `rbx pl` or `rbx ps` reads only what differs. In a 222,000-instance place on Linux, the first pull takes 4.7 s (was 10.5 s) and the first push takes 5.6 s (was 12 s).
- **Faster edits and undo in big unpulled places.** In a 222,000-instance place on Linux, renaming, moving, or removing an instance together with its `rbx ps` takes 0.9–1.2 s (was 1.3–1.7 s). In a project that was never pulled, undoing a move, copy, or removal there takes 3–5 s (was 11–13 s).
- **Faster first `rbx rm` in large projects.** With 2,000 folders, the first `rbx rm` takes 0.4 s (was 2.6 s).
- **Faster bulk script pushes and deletes.** Pushing 4,000 new scripts takes 4 s (was 8 s), and deleting 4,000 scripts reaches the approval prompt in about 1 s (was 13 s). Under Live Sync, a new folder of 2,000 scripts arrives in Studio in about 2.5 s, and 2,000 edited scripts arrive in about 2.3 s.
- **Faster, lighter pushes of huge instance batches.** Pushing very large numbers of new instances is about a quarter faster and uses about a third less memory: 603,000 new parts take about 45 s (was 60 s). With 300,000 instances directly under one folder, plugin-routed pushes no longer pay an extra half-minute delay.
- **Faster large model imports.** `rbx mip --push` on a 300,000-part model takes 20 s and under 1 GB of memory on Linux (was 33 s and 1.9 GB). A model with 20,000 direct top-level parts imports in 6 s on Linux (was 22 s) and 3 s on macOS (was 20 s).
- **Faster pulls after moving welded parts or whole models.** `rbx pl` reads only the parts that moved along instead of the whole service: 1.1 s in a 211,000-instance place on Linux (was 4.1 s).
- **Faster startup after `rbx so`.** Renium prepares Studio access while Studio is still launching, bringing Linux `rbx so` from 17.5 s down to 16.7 s (and the first two `rbx pl` calls after it from 3.2 s down to 2.4 s combined) and macOS `rbx so` from 13.5 s down to 11 s.
- **Faster multiplayer test starts.** Test players now start together with the server and wait in it until it is ready for them, instead of starting one after another, and `rbx play -r` no longer waits for the previous test's windows to close. On a quiet Windows Server (both versions run in turns), a two-player test starts in 13.5 s instead of 30.4 s (medians; 0.7.7 took 27.2 to 40.1 s, 0.7.8 took 12.8 to 13.6 s). On an otherwise idle Linux machine, a two-player test starts in 16.6 s instead of 33.5 s and restarts in 16.5 s instead of 41.9 s (medians against 0.7.7). On macOS, they take 13 s and 14 s (were 15.5 s and 18 s). The first start in another place is just as fast on Windows and Linux (15.0 s instead of about 36 s on Linux), since both players begin together with the server; this was not measured on macOS. The first such test on a computer, and the first after a Studio update, still start the old way.
- **Tests start faster on Windows and Linux.** Studio normally loads its own panels (Explorer, ribbon, Assistant, and 15 more) into every test's server and player before anything runs. In tests started through Renium, those panels now stay out until someone uses that window with the mouse or keyboard, then Studio loads them within seconds. Tests a person starts in Studio still load all panels right away. On Linux, a one-player test starts about 1 s sooner.
- **Faster `--device` starts and Linux multiplayer sign-in.** A test with `--device` no longer waits four fixed seconds. On Linux, a multiplayer test no longer waits up to a minute for sign-in when several Studios are open.
- **Faster screenshots on Windows without a graphics card.** On Windows computers without a graphics card, the first `rbx sc` picture of a window now takes 1 to 4 s (was 36 to 52 s), and `rbx dev set --shot` takes 3 s (was 25 s).
- **Parallel `rbx co --all` console reads.** `rbx co --all` now reads the server and player consoles at the same time instead of one after the other (34 ms on a Mac with one player, was 41 ms).
- **Faster Windows Studio starts with NVIDIA GPUs.** NVIDIA's driver loads its entire saved shader cache for Studio before drawing; on one PC it grew to 16 GB in two days, slowing Edit launches by up to a minute, adding 10–15 s to every multiplayer test client's launch, and adding up to 10 s to exit. Renium now deletes cache files larger than 256 MB once no Studio is using them so the driver starts fresh. The first launch after updating can still be slow.

**Studio, publishing, and conflicts**

- **Lift Studio's window-count limit on macOS and Linux.** Studio warns about low system resources and eventually refuses new windows (starting at the eighth window on a 16 GB Mac, counting multiplayer test servers and players). Renium now lifts that limit on macOS and Linux too, matching Windows, including windows you open yourself. On Linux this adds its flags to Vinegar's configuration while preserving your own settings.
- **No deprecation noise in Studio Output.** Renium no longer logs "GetCollisionGroups is deprecated, please use GetRegisteredCollisionGroups instead" once per session.
- **Clearer conflict reports.** Conflicts now identify which same-named instance is affected, note where Studio holds it if it moved, and show what references point to on each side. `rbx vcm` prints reference targets by path instead of raw ID.
- **Publishing a place opened from a file.** `rbx publish` no longer sends you to Studio for it. `rbx publish --as PLACE_ID` finds the experience automatically and remembers the place for that file, so from then on `rbx publish` alone and the Publish button in the editor publish that file there. `rbx publish --as new` creates a private experience for a game that is not on Roblox yet. Works on Windows and Linux.
- **3D model formats in `rbx iu` manifests.** A manifest for `rbx iu` now also accepts `.glb`, `.gltf`, and `.fbx` files as models (0.7.7 accepted only `.rbxm` and `.rbxmx`).

### Bug fixes

**Studio, windows, and tests**

- **`rbx perf` recovers after an interrupted recording.** After an earlier `rbx perf --seconds` or `rbx perf scene` is cut off, the next `rbx perf` starts its own recording instead of failing with "already recording".
- **`rbx perf` answers for every recording.** In very slow games, `rbx perf` could fail with "The capture holds no whole frame" or "A table of this capture is damaged". Frames missing under a tenth of their log now still count, and when no usable frame exists, the answer comes from the server's heartbeat and the script profile.
- **Failed edits stop queued test starts.** A test start sent together with a failed edit no longer runs; previously it often went ahead and ran with the old scripts.
- **Intermittent "Save File Failure" during `rbx save` on Windows.** In about one in a hundred saves on Windows, `rbx save` waited two minutes and reported that Studio had not written the file while Studio showed a blank "Save File Failure" dialog until someone closed it. While waiting for the save, Renium opened the place file a hundred times a second to check whether it had changed, and Windows does not let Studio replace a file another process has open. Renium now checks the timestamp from the folder and leaves the file closed until it has been replaced. No work was lost, since Studio keeps the new data in its `AutoSaves` folder and the next save succeeded.
- **Device emulation no longer leaks across Studios.** A device set with `rbx dev` in one Studio no longer carries over into the next Studio you open for another place.
- **Server errors come from the right Studio.** With several Studios open, server errors printed beneath a test or input result now come from that step's Studio instead of whichever Studio was selected last.
- **Multi-Studio sign-in protection on macOS now actually works.** Renium 0.7.7 claimed this for macOS, but did not recognize how Studio stores sign-in data there, leaving it unprotected. Opening several Studios together now protects sign-in for every Studio running Renium's helper, including multiplayer test clients.
- **NVIDIA recording memory leak on Windows.** Renium's background process retained about 50 MB per 1080p recording (and four times that in 4K) until restarted. It now releases that memory cleanly.
- **Captures of player windows on Windows.** Pictures and recordings of the player windows in a multiplayer test no longer fail on Windows.
- **Studio freeze when stopping a test during mesh creation.** Stopping a test while the game built a `MeshPart` from its own mesh (`CreateEditableMesh`, then `CreateDataModelContentAsync`, then `CreateMeshPartAsync`), most often in the first seconds of a test, could freeze Studio permanently. This is a Studio fault that also hits tests stopped with Studio's own button. With 0.7.8, the test ends cleanly and that `CreateMeshPartAsync` call fails with an ordinary error. Covers Windows, Linux, and macOS.
- **Accurate `--place` matching across projects.** `--place game` no longer matches every open place inside a folder named `game` ("More than one Studio runtime matches"), and an unpublished place's alias matches even if its file has a different name. Inside a multi-place project, opening a place file selects that place, and `rbx sx --pid PID` no longer needs `--place`.
- **Same place open in two Studios.** Commands stay attached to the Studio opened by `rbx so` even if you open the same place in a second Studio window, instead of failing with "More than one Studio runtime matches".
- **Save As in Studio keeps the session alive.** After using Save As, commands, sync baselines, and Live Sync continue with the new file instead of failing with "No Studio runtime connected to this project" or leaving `rbx lof` stuck.
- **Games that stop tests with `EndTest`.** `rbx play -s`, `rbx test`, and follow-up commands now report right away that the test ended and with which value, instead of waiting 8–90 seconds and claiming no Play session was running or started. Calling `rbx play -s` at the tail end of such a test starts a fresh one instead of returning "already running".
- **Starting right after stopping in Studio.** `rbx play -s` starts immediately after you stop a test manually in Studio instead of waiting 60 seconds or saying a test is already running. If a Run session you started in Studio is active, it reports that right away instead of waiting 70 seconds for a player.
- **Paused tests detected immediately.** `rbx l --server`, `rbx inp`, `rbx play -s --until`, and `rbx test` now report right away when a test is paused in Studio and how to resume it, instead of reporting it as stopping/restarting or timing out after 60 seconds.
- **Muting before any sound plays.** On Windows, `rbx audio mute` no longer fails when Studio hasn't played audio yet.
- **Play graphics level persists across `--size` captures.** A graphics level set with `rbx gfx set --play` stays active after taking a screenshot or recording with `--size`.
- **`rbx go` stops on loose objects.** Walking to a loose figure or crate that slides when pushed now completes as soon as you touch it, instead of pushing it across the map until timeout or off the edge.
- **Slow-frame key detection in `rbx inp`.** `rbx inp` no longer reports a key press as unobserved when the game processes it a slow frame later.
- **Bare `rbx wait` numbers over 60 refused.** `rbx wait` counts a bare number in seconds while `rbx inp` counts it in milliseconds, so `rbx wait 3500` waited 58 minutes (0.7.7 had this fault too). A bare number over 60 is now refused right away with both spellings: `3500ms` or `3500s`.
- **Ending a recording while a script runs.** `rbx re` now answers right away even while a long `rbx l --edit` is running, instead of waiting for the script to finish.
- **Faster cleanup after a test server crash.** In a multiplayer test whose server crashed, `rbx play -x` and the next `rbx play -s` close the leftover player windows right away instead of waiting 40 to 50 seconds for them first.
- **Multiplayer tests on very busy computers.** `rbx play -s -p 2` no longer gives up while players are still loading: when the server takes longer, the players get longer too. Renium's settings for Studio also give each window 10 seconds instead of 4 seconds to learn what it has to run so loaded windows still connect. After a failed start, follow-up commands report that failure instead of naming the stop before it.
- **Test starts no longer time out while the server is still loading.** On a busy computer, Renium gave up starting a test after 40 s even while its server was still coming up (0.7.7 had this fault too). Renium now waits as long as that server shows it needs.
- **Test starts survive temporary Studio stalls.** If Studio stood still for a while during a test start, Renium treated the start as failed and gave up. It now counts only the time in which Studio answers and shows nothing of the test; in a trial where Studio stood still for 35 s, the test still came up.
- **False player-window exit errors on macOS.** `rbx play -s -p 2` no longer intermittently stops with "The window of a player ended while it started" while every window is still present.
- **Input freezes on macOS after background input tests.** When sending clicks or keys to a background Studio on macOS, ending an input event filter while it was still starting could leave it behind. macOS waits over a second for each leftover filter, so after many tests a click or key press could hang while cycling through all of them (62 on one Mac took over a minute). This affected 0.7.7 and earlier releases with these filters; Renium now removes them cleanly.
- **macOS Studio crash while opening.** On macOS, Studio could crash during startup with "Roblox Studio quit unexpectedly". When Renium changed one instruction in Studio's running code, the code around it briefly could not run, so a Studio thread passing through it ended the program. That change now happens in a single step and Studio keeps running. This affected 0.7.7 and earlier versions on macOS.
- **Linux Studio closed right as it started.** On Linux, a Studio that had just begun starting could very rarely look like one whose main thread had crashed, causing Renium to close it right away and leaving `rbx so` waiting two minutes before reporting that Vinegar had not started Studio. This affected 0.7.7 as well; Renium now leaves such a Studio alone.
- **False test-server exit errors on Linux.** Starting or restarting a multiplayer test on Linux could occasionally end with "The window of the test server ended while it started" even though the server and all players were fine (2 of 48 tests in our runs). Briefly, Studio creates a short-lived copy of its process with the same command line when starting another program, and Renium could mistake that copy for the server; Renium now ignores such copies. 0.7.7 has the same check, though this was not seen in its roughly 70 tests.
- **Scripts sent during a test.** The agent guides no longer say that file edits wait until a test ends. `rbx ps` and Live Sync bring them into the open place while it runs, and `rbx play -r` restarts the test with the new code.

**Large places, Terrain, and files**

- **Damaged `.rbxl` and `.rbxm` files.** Small corrupted place or model files no longer allocate gigabytes or crash Renium ("Renium crashed"); they are refused with an error naming the file.
- **No instance-count ceiling on huge places.** `rbx pl` on a service with over 500,000 instances (such as ServerStorage with 50 long saved animations) no longer writes files that fail with "instance count exceeds safe collection limit". Existing files written that way can now be read again without a new pull. `rbx ps` also no longer stops above roughly 340,000 new instances. Both now handle arbitrarily large places (tested up to 2.4 million instances).
- **Large Terrain up to 1 GB.** `rbx ps` on Terrain larger than about 12 MB no longer fails with "Bridge response exceeds safe size limit" or leaves follow-up commands stuck on "Another editor transaction is already active". Terrain now supports up to 1 GB (182 MB tested).
- **Faster commands over large Terrain.** Studio hashes Terrain only after it changes instead of on every `rbx pl` and `rbx ps`. No-op calls now take 0.13 s over 17 MB of Terrain on Linux (was 0.8 s) and 0.4 s over 182 MB.
- **Terrain `MaterialColors` fixes.** `rbx ps --replace-studio` now actually restores material colors changed in Studio (previously it reported success while leaving them unchanged and invisible to pulls). Pushing files with default colors no longer fails with "MaterialColors requires decoded material colors".
- **Undo of huge pushes.** `rbx rev` on a push that added around 100,000 instances no longer hits Studio's script timeout.
- **Moving thousands of instances out of removed parents.** Such pushes no longer fail with "Could not uniquely identify".
- **Imported places preserve hidden and rollout properties.** `rbx pi` and `rbx bep` no longer drop properties Studio saves but hides from scripts, including `TerrainRegion` bounds, `CustomEventReceiver` events, StarterGui's default style sheet, StarterPlayer's avatar rules, and Workspace/service settings Roblox is rolling out. `rbx pl` preserves them too, and `rbx ps` now writes the first two back to Studio.
- **Unsynced services work in fresh clones.** `rbx pi` now saves content from services Renium does not sync (such as scripts inside `Chat` or `HttpService`) to `instances/other-services.rbxl`. Commit that file so `rbx bep` builds the complete place in any clone instead of only on the machine that imported it. For projects imported earlier, rerun `rbx pi` with the place file once, and rerun `rbx vci` if `.gitignore` ignores all `.rbxl` files.
- **Welded models outside Workspace keep their shape.** `rbx bep` and `rbx ps` no longer alter weld offsets for models stored in ReplicatedStorage, ServerStorage, or elsewhere outside Workspace so they assemble cleanly when cloned in. New welds to a part at `0, 0, 0` keep parts where they stand. Previously imported projects pick this up on the next import or pull that changes the service.
- **Missing joined-part changes on pull.** `rbx pl` now picks up a `WeldConstraint` that was only disabled, parts moved together before their weld was deleted, and a `Position` written via `rbx l` to a part held by a `Weld` or `Motor6D`.

**Scripts, `init` files, and mapped folders**

- **Scripts named `init.*`.** `Kit/init.spec.luau`, `init.storybook.luau`, and similar files keep their paths. In 0.7.7, they could be moved beside their folder as `Kit.spec.luau` in both project and Studio, or overwrite an existing script there. Moved files kept their contents (move them back and run `rbx ps`); overwritten text can be recovered with `rbx rev --path FILE`.
- **New files added beside a new `init.luau`.** Pushing `Kit/init.luau` together with other new files in `Kit/` now delivers all of them to Studio. In 0.7.7, the sibling files were skipped despite a verified push, and Live Sync then removed them from disk.
- **Mass script renames under Live Sync.** Renaming hundreds of scripts or a parent folder no longer leaves stale copies in Studio or drops scripts; 2,000 scripts renamed together arrive in about 4 s. In 0.7.7, a subsequent `rbx pl` could delete those files (`rbx rev --list` and `rbx rev --sync ID` recover them).
- **Scripts edited while temporarily moved.** If a script or its folder was moved or renamed in Studio, edited, and returned before the next `rbx pl`, the pull now brings the updated source instead of leaving old text while reporting both sides equal.
- **Renames and deletes after pushing by name.** In a built, never-pulled project, pushing a single script by name or via Live Sync no longer strands other renamed or deleted scripts under their old names in Studio while calling both sides equal, or triggers conflicts when deleting their folder.
- **Module converted to a folder.** `rbx ps FILE` now reports `verified:true` once Studio has the resulting folder.
- **First push of a properties-only folder.** A folder given properties but no `$path` in `renium.project.jsonc` that Studio has never had now arrives on the next `rbx ps` or `rbx lon`.
- **Correct recovery command for mapped folders.** When a mapped folder is deleted, renamed, or modified against `read-only` in Studio, errors now point to `rbx ps FOLDER --replace-studio` (which restores that folder alone) instead of a command that just repeated the error.
- **Edits inside mapped folders renamed or deleted in Studio.** Files edited or added there now reach Studio once the folder returns or the mapping updates, instead of being overwritten or deleted by Studio's old scripts. They also stop creating partial copies in Studio, and `rbx ps` / `rbx lst` keep flagging the issue until resolved.
- **Duplicated mapped folders in Studio.** Live Sync keeps running when Studio holds two copies of a mapped folder and notes that the copy needs its own name to pull, instead of refusing every sync.
- **Bulk folder removals.** Live Sync re-reads the project once when many folders are removed together instead of once per folder.
- **Scripts gaining or losing their first child script.** After such a change, `rbx pl` could write a second file for the same script or delete one you had just added there. If a folder above it moved in the same step, Studio could end up with the script twice.
- **Old script files left after a missing store.** When Git removed a store holding scripts beneath another script whose parent folder had a new name in Studio, `rbx pl` wrote the script under the new name, left the old file behind as local work, and pushing it created a duplicate. The old file is now removed, and any edits in it carry over to the new one.
- **Script moved without its child scripts.** Moving a script's `init.luau` to another service while leaving its child scripts in place, and also renaming a script above them before the next sync, no longer leaves those scripts in Studio twice; they stay under the renamed parent alone.
- **Scripts inside a script that moved or was deleted.** Moving `Shop/init.luau` to another folder while deleting `Shop/Sub.luau` no longer leaves `Sub` stuck in Studio (or causes later sync conflicts). Deleting a script's folder along with its scripts no longer leaves an empty Folder of that name in Studio when `rbx ps` runs.
- **Copy placed at a renamed script's old path.** After renaming or moving a script and placing a file with the same text at its old path, Studio no longer keeps an empty script there while the push reports verified. The script now receives its text.
- **Edited script beside a copy of its old text in a renamed folder.** When a script was edited while a copy of its old text sat beside it and the folder above them was renamed, `rbx ps` and `rbx lon` no longer overwrite the copy or delete the edited script's file (0.7.7 had this fault too).
- **Script moved into a folder named after another moved script.** When several scripts moved in the files at once and one went into a folder named after another script that also moved (for example, `Tool.luau` became `Tool/Main.luau` and `Sword.luau` moved to `Tool/Sword.luau`), the next push or Live Sync could place `Sword` in both `Tool` and below `Main`, or only below `Main`, where no file exists. No text was lost. It now appears once in Studio, matching its file (0.7.7 had this fault too).

**Live Sync, pushes, pulls, and conflicts**

- **Pushing back after massive Studio moves or replacements.** After Studio moves or replaces most of a large service, pushing the earlier files no longer reports thousands of false conflicts when only one side changed.
- **Rollback of non-writable service properties.** On a failed or interrupted push, properties plugins cannot write (`ChatVersion`, `Use2022Materials`, streaming settings, and similar) now revert to Studio's prior values along with everything else instead of keeping the file values.
- **Interrupted whole-service pushes recover immediately.** Cutting off a push while Studio reads a whole service now rolls it back right away so the next push works, instead of requiring a Studio restart on Windows and Linux.
- **No false `0 exact service roots` after opening Studio.** On Windows and Linux, `rbx ps` and `rbx pl` no longer fail with "0 exact service roots" or "has 0 matches" until Studio restarts after reading a still-loading place.
- **Conflict protection persists across Studio restarts.** If `rbx ps` stops on a conflict in a never-synced project and Studio is restarted, the next `rbx ps` stops at the conflict again instead of silently overwriting Studio.
- **Same-named instances in unsynced clones.** After a fresh clone, `rbx ps`, `rbx pl`, Live Sync, and `--push` edits now distinguish same-named siblings by their contents instead of targeting the wrong one when Studio orders them differently.
- **Pulling when both sides changed the same service.** Beside Live Sync, `rbx pl` kept local edits in that service, but neither Live Sync nor `rbx ps` sent them afterward and later pulls could drop them. Live Sync now sends them, and conflicts stay listed until decided.
- **No phantom local edits on reopen.** `rbx pl` after reopening an unsaved place no longer lists identical files as having unsynced local work.
- **No false approval hold beside Live Sync.** `rbx ps` no longer reports changes as waiting for approval when running Live Sync is already sending them.
- **Studio-only internal attributes ignored.** Attributes Studio adds itself on load (such as `RBX_OriginalTechnologyOnFileLoad`) no longer appear as conflicts in `rbx ps`, `rbx pl`, Live Sync, or merges.
- **No bogus rename/move conflicts on `--replace`.** `rbx ps --replace-studio` and `rbx pl --replace-local` no longer count a script as a resolved conflict when one side only renamed or moved it.
- **Undoing a move or rename preserves identity.** Reverting a synced move or rename in the files causes the next `rbx ps` to move the instance back instead of recreating it, preserving `ObjectValue` and weld references from other services.
- **Collision group sync and diffs.** `rbx pl`, `rbx ps`, `rbx cmp`, and Live Sync now track added, removed, and changed collision groups (previously ignored until something else in Workspace changed, and skipped by `rbx cmp`). Pushing after removing a group no longer fails with "Failed to encode bridge response".
- **`rbx cmp` detects switched same-named references.** When an `ObjectValue`, weld, or other reference switches to a different identical same-named instance, `rbx cmp HEAD` and folder comparisons now report it.
- **Runtime-only `Content` values.** Places containing results from `AssetService:CreateDataModelContentAsync` (such as plugin-created images or meshes) no longer break Live Sync, `rbx pl`, `rbx ps`, or `rbx cmp studio` with "'Content' type 3 is not implemented"; files store the address, valid while that Studio runs.
- **Conflicts on scripts generated by `.json` files.** After editing and pushing a script created by a `.json` file in the project, a later edit to that same script in Studio was silently overwritten on the next push. Renium now reports that both sides changed it, matching every other script.
- **`rbx lon stop` works and unknown flags fail.** `rbx lon stop`, `rbx lon off`, and `rbx lon --stop` now stop Live Sync instead of starting it, and `rbx lon` rejects unsupported flags such as `-s`.
- **Studio closed during Live Sync startup.** Follow-up `rbx ps` calls no longer fail with "Live sync watcher stopped before refreshing its project state".
- **Live Sync clears stale hang messages immediately.** After a temporary Studio stall (such as a slow test launch), `rbx lon` and `rbx lst` clear the message as soon as Studio responds instead of repeating it for up to 25 seconds.
- **Exponential backoff on repeated pull failures.** Failing pulls now back off up to 5 seconds between retries instead of hammering Studio four times per second.
- **Moves involving a service whose store file is gone.** After moving an instance to another service, losing the old service's `instances/SERVICE.renium` on a Git branch switch no longer makes `rbx pl` write the instance there again (which let `rbx ps` create a duplicate in Studio). If the new service's store is gone, `rbx pl` restores the instance where it was and names it instead of removing it from files and Studio; because this cannot be distinguished from a deletion, an instance deleted before such a pull must be deleted once more. Children below an instance moved out of the lost store that the files name nowhere else stay in Studio instead of being deleted.
- **Script moved across services when Git removes the old store.** When a script had been moved to another service with a push and Git then removed the old service's saved file, the script is no longer deleted from Studio and from the files (0.7.7 had this fault too).
- **References after reopening without saving.** When Studio reopens a place whose last changes were not saved and a reference target in another service had been renamed or moved since, later syncs keep the target instead of emptying the reference in the files and in Studio.
- **Local deletion vs. Studio cross-service move.** Deleting an instance in the files after Studio moved it to another service no longer silently brings it back at the next sync; it is now reported as a conflict, matching same-service moves.
- **Starting Live Sync with an older store missing a script.** If Git restored an older `instances/SERVICE.renium` missing a script you had pushed since, and that script has children in Studio, `rbx lon` no longer duplicates it and fails repeatedly with "Studio did not retain pushed project changes". It stays a single script with edits from both sides.
- **Unsaved `--replace-studio` work restored on reopen.** Changes written back to Studio by `rbx ps --replace-studio` are sent again if the place reopens without them, including in a script renamed since the save, instead of risking loss in the files on the next sync.
- **Folders deleted and copied back during Live Sync.** After deleting and copying back a source folder (for example with `rm -rf` and `cp -r`) while Live Sync runs, copied script files are no longer deleted again and no scripts go missing in Studio, including when `Shop.luau` had just become `Shop/init.luau` or when `rbx ps` ran at that moment.
- **New scripts pushed by name beside Live Sync.** Pushing new scripts by name with `rbx ps` while Live Sync runs no longer leaves a second, empty script beside each one in Studio (which caused `require` to fail with "Module code did not return exactly one value"). Each script is there once now, and it is also removed from Studio when its file is deleted later.
- **One bad file no longer stalls Live Sync.** A script file that is not UTF-8 text, or two files for one script (`Shop.luau` and `Shop/init.luau`), no longer stops Live Sync for every file saved with it (or saved later in a new folder). Only that file waits until it is fixed; all others go to Studio, and `rbx lst` names it.
- **Cleared Live Sync errors and pending-file lists.** `rbx status`, `rbx lst --details`, and other replies no longer show `lastError` once a sync goes through again, and a push that works no longer hides the error of a pull that still fails. While an error or conflict holds Live Sync back, `rbx status` lists up to five files with unsent edits in `notInStudio`, and `rbx lst` lists the first eight pending files even when there are more.
- **Unsent work under an instance added on both sides.** When a pull ended with a conflict in the same service, 0.7.7 treated such a new script or instance as already present in Studio, so the next pull could remove it from the files. It now stays in the files and goes out with the next `rbx ps`.
- **Two-sided script edits inside a folder moved across services.** A script changed on both sides no longer loses one side's changes when it lies in a folder that was moved from another service (0.7.7 had this fault too).
- **Deleted script edited in Studio under a parent renamed on both sides.** When the files deleted a script that someone had edited in Studio and both sides renamed something above it, the next `rbx lon` no longer deletes that edit (0.7.7 had this fault too).
- **Two-sided script edits after a cross-service folder move and reopen.** When a script was changed on both sides, the files moved its folder to another service, and the place was opened again, the next push no longer deletes the edit made in Studio (0.7.7 had this fault too).
- **New Studio script under a script moved across services.** When Studio got a new script below one that the files moved to another service, and the place closed without saving after `rbx pl`, the next opening no longer deletes the new script (0.7.7 had this fault too).
- **In-place overwrites of files under `instances`.** When a file under `instances` was overwritten in place (for example with `cp` or `git show COMMIT:FILE > FILE`), the next sync no longer puts an old value over what was changed in Studio (0.7.7 had this fault too).
- **Pushing one script after a folder reappears.** If a source folder disappears briefly, a new file with the same code as one of its scripts is pushed by name, and the folder comes back, that push no longer deletes the folder's other scripts from Studio or leaves `rbx ps` reporting `unchanged` (0.7.7 could lose them too). Those scripts now stay in Studio.

**Same-named instances, partial pushes, edits, and undo**

- **Editing an instance moved elsewhere on the other side.** When the other side renamed, moved, or removed an instance without syncing yet, `rbx bs`, `rn`, `mv`, `cp`, `ba`, and `br` with `--push` now edit the intended instance, note where Studio holds it, and leave the rename/move unsent or report the conflict, instead of duplicating it, stranding the old copy, or failing with "Target instance was not found".
- **Undo of a Studio-only edit.** When the files already had the value and a command only pushed it to Studio, `rbx rev --sync latest --apply-studio` now reverts that command instead of an older one.
- **Exact undo and redo of scoped pushes.** Undoing `rbx ps FILE` or `rbx ps -i ID` reverts exactly what that push sent, and redoing re-sends it. In 0.7.7 it could report "unchanged" while leaving pushed changes in Studio, send unrelated pending scripts or renames, or undo an older entry because `ps -i` was unrecorded.
- **Partial pushes respect Studio edits.** `rbx ps STORE -u` and `-t PROPERTY` preserve Studio-only changes and report conflicts where both sides edited the same field. `-i ID` still replaces the instance, but lists the replaced values and lets undo restore them (0.7.7 replaced them silently).
- **`rbx ps -i ID` with same-named siblings.** Finds the intended instance even when Studio deleted or reordered siblings, and restores it if deleted in Studio (0.7.7 could overwrite another sibling or fail with "Could not uniquely identify").
- **`rbx pl` after `rbx pi` with same-named siblings.** If Studio deleted some siblings while the files had an unsent edit, `rbx pl` keeps that edit on the exact instance it targeted (0.7.7 could apply it to another sibling).
- **`rbx rm`, `rn`, and `mv` with `--push` on same-named instances.** These commands, along with `rbx ps` and Live Sync after them, now always change the exact instance you named. When an instance leaves a parent with more than 20 children, Studio moves the last child into its place; after that, or after someone deleted one in Studio without pulling, 0.7.7 could remove, rename, or move a different instance of that name (and Live Sync could apply the change twice, hitting a second one).
- **Edits to scripts and values in same-named models.** `rbx se` and `rbx bs --push` reach the intended model even after someone renamed, moved, or deleted another model of the same name in Studio without pulling. In 0.7.7, the edit could land on the script or value of a neighboring model while the push still reported verified.
- **Scripts in same-named models beside unsent edits.** Renaming one same-named model without `--push` and then pushing another no longer removes a third model's script in Studio or leaves an extra folder there. Reordering them in Studio while a script edit waits for Live Sync no longer writes one script's text into another model's file. Each script now stays with its model.
- **`rbx ps -i ID` for file-only moves and renames.** Moves or renames Studio's existing instance (including repeated `rbx mv`/`rn --push`). Moving an instance to another service removes the old copy in Studio on that push, and on a `--push` of any other edit to it. In 0.7.7, Studio could get a second one at the new place, which the next pull brought into the files.
- **`rbx ps -i ID` after editing a child script in Studio.** Sends only that instance instead of sweeping along unrelated unsent edits from the same service as 0.7.7 did.
- **`rbx ps FILE` under a missing parent.** Creates missing ancestor scripts or screens with their class and properties (and nothing else), instead of failing with "Script was not found" or creating a plain Folder as in 0.7.7.
- **New children inside a class-changed instance.** No longer left out of Studio when Studio has its own edits in the same service (0.7.7 reported verified without them).
- **Adding under a script not listed in a store.** `rbx ba` adds inside that script instead of creating a duplicate sibling.
- **Empty `-i ""` refused.** `rbx ps -i ""` fails cleanly instead of pushing the entire store.

**Windows, Linux, macOS, updates, and CLI**

- **Lower local port usage on Windows.** Each command uses one local connection instead of three, and waiting for Studio no longer polls 17 times per second, preventing port exhaustion when many agents run together.
- **No dropped responses on Windows cancel.** Stopping a wait for Studio, a collaboration room, or a command just as data arrives no longer drops the data and breaks the connection.
- **Don't report a live daemon as stopped.** A broken connection to the Renium daemon no longer claims the daemon stopped or crashed when it is still running.
- **Accurate overloaded-machine messages.** When the daemon is running but slow to answer under heavy load, errors say so instead of advising a force-stop.
- **Replaced source folders on Windows.** Deleting or renaming and recreating a source folder while running no longer breaks watching until the next `rbx lon`; Live Sync, `rbx sm --watch`, and `rbx bep --watch` now track the new folder.
- **Transient file locks on Windows.** `rbx ps` no longer fails with "Access is denied" when antivirus or indexing tools briefly lock an edit-history file.
- **Windows updates stopping with "Failed to publish update helper ownership".** On Windows, an update could occasionally stop halfway because the updater replaced a small file at the same moment the helper it had started was reading it, leaving an automatic update unfinished until someone ran `rbx upd apply`. Updates now complete cleanly. Releases up to 0.7.7 have this fault, so updating from 0.7.7 to 0.7.8 can still hit it; running the update once more finishes it.
- **Windows antivirus "Access is denied" during updates.** Updates no longer fail and back off for six hours when another program briefly reads the newly unpacked files.
- **Busy daemon shutdown timeout.** `rbx dm stop` waits 5 seconds for a reply so it stops failing on loaded machines.
- **Updates when the editor isn't on PATH.** On macOS and Windows, auto-updates and `rbx upd apply` now locate VS Code, Cursor, Windsurf, and VSCodium in standard installer paths instead of failing with "No editor command was found". To move off an affected version, update once via `Renium: Check for Updates` or the installer.
- **Linux updates reopening Studio.** Updating 0.7.8 or later with `--local-places save-and-close` preserves full native access to the reopened Studio instead of warning that `renium.exe` is missing or unreachable.
- **Concurrent Linux player capture right after update.** `rbx sc` and `rbx rs` on one player no longer fail with "renium.exe cannot be written" while another player window is queried at the same moment.
- **Transient file disappearance on busy Windows disks.** When Windows has no room to record a disk change, a replaced file can be missing for up to 0.4 s. Renium now rechecks before treating it as deleted (preventing lost scripts, store/Studio deletions, deleted files in shared sessions, or reset services, API keys, and settings). Saves refused momentarily by Windows now retry for 5 s instead of 1 s.
- **Non-UTF-8 agent instruction files.** `rbx setup` leaves any non-UTF-8 `CLAUDE.md` or `AGENTS.md` untouched instead of replacing it with Renium's note.
- **Empty vs. absent values in `rbx cmp`.** A property that is empty on one side and absent on the other counts as equal and stops showing up sporadically under "not compared".
- **Accurate references in `rbx cmp` of folders or commits.** Changed references are always reported, including from heavily rewritten services and when same-named target ordering changed.
- **About 10× faster approval review for huge additions.** `rbx ps` waiting for approval lists each new top-level instance once with its child count. Reviewing 300,000 new parts directly under one service takes about 14 s with half the memory instead of failing with "Editor push review is unavailable".
- **30% less memory for large mixed pushes.** Pushing very large numbers of new instances alongside other edits uses about 30% less memory.
- **Deterministic typo suggestions.** Suggested replacements for missing names are now consistent across runs instead of picking randomly between case variants.

## 0.7.7 - 2026-12-25

This is Renium's biggest release yet. Its more than 1,900 commits since 0.7.6 bring Studio to Linux, safe testing on a copy of your real saves, 4K 60 FPS recording across Windows, Linux, and macOS, frame-bottleneck profiling, major VS Code extension polish, and sweeping speed, memory, and data-safety gains.

### New

**Testing**

- **Test saving without touching real saves.** `rbx play --saves copy` and `rbx test --saves copy` load your game's real DataStore and MemoryStore data while sending every write to a throwaway copy and blocking real badge awards. Follow-up runs keep using that copy until `--saves fresh`. Start from custom data with `--seed 'Main/Player_{id}={"Coins":5}'`, rejoin to verify persistence with `--rejoin LUAU`, and use `--block-http` to block non-GET HTTP calls during tests. Available on Windows and Linux (not macOS).
- **Inspect and repair real saves.** `saved("NAME")` in Edit lists a player's real saves under every spelling of the key, current and historical, and only applies repairs if the game hasn't saved in between.
- **Named regression checks.** Add `"keep": "shop: buying takes the price"` to working MCP steps, then rerun them anytime with `rbx do shop`. Renium answers `same as before` or only what changed.
- **Built-in Play helpers.** Luau chunks in Play automatically include `me`, `p1`–`p8`, `char`, `root`, `hum`, and every ModuleScript by name, so no `require`, `GetPlayers`, or `WaitForChild` is needed, plus `stand`, `dummy`, `change`, `till`, `rec`, and `saved`.
- **Track what happened over time.** `rec` reports which NPCs got stuck, fell, walked into walls, or jittered; how vehicles, lifts, and ragdolls accelerated, stopped, tilted, or carried riders; when animation markers actually fired (and which markers nothing listens to); whom the camera follows; when one press fired a handler twice; and how any custom value changed.
- **Several servers without Play.** `rbx l "local a, b = server(), server() ..."` loads your modules separately per simulated server in Edit, sharing in-memory DataStores, MemoryStores, messaging, receipts, badges, and teleports for that run. Test parties, matchmaking, session locks, failed teleports, lost write responses, server crashes, and time jumps with `skip(seconds)`.
- **Lag, load, and exploit testing.** `fuzz(REMOTE, GOOD_ARGS)` hammers a remote with bad arguments and bursts, `rbx lc --times 5` runs concurrent calls, `rbx play -s --net high` plays an entire test under simulated lag, `crowd(39)` gives the server the work of up to 100 extra players, and `restream(thing)` tests streaming out and back in.
- **Tests without Studio.** `rbx test --offline` runs `NAME.spec.luau` and `NAME.test.luau` with `describe`, `it`, and `expect` as in TestEZ or Jest, so they run in CI with nothing but `rbx`.
- **Walk and plan courses.** `rbx go A B C` walks and jumps through targets in Play and reports where the character fell, died, or got stuck. Without Play, it plans the route in Edit and flags the tightest jumps.
- **Rich input feedback and multi-touch.** `rbx inp` reports what each action changed: windows, Roblox prompts, text, stats, health, position, tool, camera, and played sounds. `--read PATH` reads values without Luau, `--sample LUAU` samples a value every frame (compared against the previous run), and `touch`, `touch-move`, `touch-up`, and `pinch` simulate multi-finger input.

**Visuals, animation, and sound**

- **Automatic visual fault checks.** Captures flag cut-off or overlapping text, controls that are off screen or too small to tap, stretched images, joints that cannot work, and parts that float or sink into the ground. `rbx sc --look-at Workspace.Map` audits a whole map, and `rbx bs TARGET --ground --push` sets floating parts down along with anything resting on them.
- **Screenshots of a single subject.** `rbx sc --look-at` frames any part, stored model, or folder without moving the player's camera. `--from spawn` shows what a player sees there, `--lit` lights a dark place, `--size 1920x1080` produces an exact thumbnail size, and `--same-as before.png` checks whether a view changed.
- **4K 60 FPS showcase recordings.** `rbx rs -p 1 --size 4k` records at max graphics quality and 60 FPS regardless of window size on Windows, Linux, and macOS. Renium captures frames straight from the engine, and NVIDIA GPUs or the Mac's video chip encode H.264 in hardware (with software fallback) so motion stays even and files stay small. On macOS, recordings no longer need the Screen Recording permission (video only, no sound track yet).
- **Effects and animation review.** `--frames-ms 0,60,120,250,500` plays an effect or action and lays those moments out side by side. Agents can author `KeyframeSequence` poses in degrees or hand/foot positions (with `"mirror"` support), and `rbx sc --look-at R15 --play Walk` shows eight poses while flagging sliding feet, loop jumps, and joints that bend the wrong way.
- **Sound inspection and review.** `rbx rf` inspects sound length, loudness, loops, silence, and faults without Studio. `rbx re` lists the sounds that played during a recording, when, how loud at the player's ear, measured loudness, and any faults (`soundsWrong`); long recordings summarize silences as a count and the longest gap.
- **Turn designs into Roblox UI.** `rbx mip StarterGui -m Shop.html --push` converts an HTML/CSS page into a `ScreenGui`, and `rbx sc -p 1 --like Shop.html` lists every box and text element that drifts from the HTML or a reference image.
- **Localization tools.** `rbx sg --untranslated` lists player-facing strings missing from `LocalizationTable`s, `rbx mip` and `rbx mep` import and export tables as CSV, and `rbx sc --preview PATH --language de,ar,long` previews translated and pseudo-expanded screens.
- **Instant UI and device views.** `rbx ui StarterGui.Shop` prints a full UI tree with layout, text, and colors; `rbx sc --preview` opens closed windows on a temporary copy; and `rbx dev set NAME... --shot` captures the screen across several devices in one run.

**Performance**

- **Find what limits the frame rate.** `rbx perf -p 1 --seconds 5` states whether the CPU, GPU, or a frame cap sets the limit, gives each script's time and allocations, shows Parallel Luau usage and CPU/GPU memory, and explains what stretched the slowest frames. `--a LUAU --b LUAU` alternates two variants in one recording and reports which is faster (or that no difference is measurable).
- **Scene, asset, and network breakdowns.** `rbx perf scene` estimates the GPU and CPU ms of visible models, lighting, and effects; `rbx perf assets` shows texture, mesh, and sound memory along with what uses them; and `rbx perf network` highlights the remotes and replicated changes sending the most traffic.
- **Server load, join time, and memory leaks.** `rbx perf --server` measures heartbeat work time, `rbx play -s --join` breaks down what a joining player waits for, and `rbx perf --repeat 300 LUAU` reports what every run of an action leaves behind in memory.
- **Captures from phones and live servers.** `rbx perf analyze` and `rbx perf compare` read the `.x.html` MicroProfiler files saved from mobile devices and the Developer Console.
- **Unfocused frame rates.** `rbx fps` now works on macOS too, and on Windows and Linux Renium automatically lifts Studio's unfocused frame-rate cap while measuring. Elsewhere, replies warn if Studio throttled the window.

**Code and docs**

- **Move code without breaking `require`.** Renaming, moving, or copying scripts and folders automatically rewrites the `require` lines that point to them (and their own) and reports any it cannot follow. `rbx se Shop:Buy,Sell,120-310 --to Trade` extracts functions and line ranges into another module along with helpers only they use.
- **Project-wide code audits.** `rbx sg --remotes` lists what clients can call with each remote's handler and callers; `--unkept` spots accumulating event connections; `--requires` and `--unrequired` trace module usage; and `--backdoors` scans for common free-model backdoor patterns.
- **Offline type checking and API modernization.** `rbx ck --types` finds type errors without Studio and lists deprecated Roblox APIs (on Linux, `--types` requires Ubuntu 22.04, Debian 12, Fedora 34, or newer). `rbx se FOLDER --modernize` applies safe API upgrades, and `--strict` adds `--!strict` to scripts with no type errors.
- **Regex search-and-replace.** `rbx se` now supports `-E` for regular expressions, `-w` for whole words, and `--all` across every script in a folder.
- **Built-in Roblox and Renium docs.** `rbx docs Humanoid.MoveTo` prints Roblox's current documentation for any class, member, enum, or datatype, and `rbx docs undo a change` finds the matching Renium command.

**Places, files, and platforms**

- **Studio saves your layout right away.** Window, panel, and toolbar changes save within a second, surviving crashes, updates, and other Studios (Windows and Linux; not macOS yet).
- **Save open places without closing Studio.** `rbx save` saves an open local place to disk in the background, even during Play, while keeping Studio open and its undo history intact. `rbx status` now distinguishes `saved` from `unsaved`, including after your own Ctrl+S or publish.
- **Update with a place open.** The new version saves, pulls, and pushes in a Studio still running the older plugin and prints the two commands to restart it. Updates and `rbx sx --save` never close an unpublished place over unsaved edits.
- **See what changed between versions.** `rbx cmp studio` compares the open place with your files, and `rbx cmp Old.rbxl` or `rbx cmp main..feature` compares two versions, showing changed script lines, changed values, Terrain differences, and what moved, was added, or was removed. `rbx cmp HEAD Workspace.Map.Door --log` lists who changed one instance and when.
- **Undo the last command.** `rbx rev --sync latest` reverts the newest command in full while keeping later edits, in Studio too. Values someone had set in Studio before that command return there, and edits you had not pushed yet stay unpushed. Every command that overwrites, moves, or deletes a script backs up its text first so `rbx rev --path FILE` can restore it.
- **One search language everywhere.** `rbx f`, `rbx q`, every `--where`, and the Explorer search accept queries such as `is:BasePart Size.Y>50 not tag:Keep` and `Text=*Buy*` across properties, attributes, and tags. Misspelled names fail with the nearest valid suggestion.
- **Large worlds from one file.** `rbx terrain world.luau --push` builds terrain from a height function or PNG heightmap, adds water, caves, roads, and scattered props (skipping steep slopes that would bury them), draws a map, and flags holes, unreachable areas, and floating props.
- **Default Baseplate starter.** `rbx init --with baseplate` initializes a new game in an empty folder with the floor, spawn, sky, lighting, modern chat, and settings of a new Studio Baseplate.
- **Studio on Linux.** Your first `rbx so FILE` sets everything up automatically: Vinegar downloads Wine and Studio, the plugin is installed, and Studio opens. After that, commands launch Studio on demand and diagnose Vinegar, sign-in, or plugin problems clearly. Clicks and keys, multiplayer tests, multiple Studios at once, and `rbx sc` all work on Linux. `rbx sc` also works on macOS without Screen Recording permission.
- **Native features on Linux.** The Linux package bundles the Windows `renium.exe` helper to run inside each Studio's Wine environment, enabling fast large-place sync, protected properties, `--saves copy`, `rbx fps`, `rbx audio`, gamepad input, Studio-login publishing, preserved layout and sign-in, and pushes that stay out of Studio's undo stack. Run `rbx native-probe` to see what works.

**Open Cloud**

- **Live server error grouping.** `rbx oc server logs --severity error` groups errors across the servers running right now.
- **Keyless public lookups and usernames.** `rbx oc place list` and `rbx oc badge list` no longer require an API key, and user arguments accept usernames.

### Improvements

**Speed and memory**

- **Faster Play and bulk edits.** Play starts in about 2 seconds in an empty place and stops in half a second. Small pushes into a big place take about half a second, and giving 125,000 parts a value takes about 5 seconds instead of minutes, including through Live Sync.
- **Non-blocking `rbx se` under Live Sync.** Editing a script with `rbx se` while Live Sync is on no longer waits for the previous edit to finish sending.
- **Faster file reads, searches, and edits.** In a 200,000-instance place on macOS, `rbx sr` answers in 14 ms (was 41), `rbx sg` in 22 ms (was 48), `rbx tr` in 50 ms (was 116), and `rbx mv` in 0.5 s (was 1 s).
- **2–10× faster `--push` edits on macOS.** In that 200,000-instance place, a property edit takes 0.3 s (was 0.8), a rename 0.25 s (was 1.6), a move 0.3–0.7 s (was 3.3), a new part 0.3 s (was 0.9), and a removal 0.25 s (was 0.5). A busy Studio no longer delays finding the window holding your place.
- **Faster single-script push and device list.** In that same place, `rbx ps` after editing one script takes 2.8 s (was 6.2 s), and `rbx dev list` takes 0.1 s (was 0.8 s).
- **Incremental pulls and pushes on macOS.** `rbx pl` and `rbx ps` now read only what changed in Studio, matching Windows. After 40 parts change in that 200,000-instance place, a pull takes 0.4 s (was 2.9 s) and a single-value push takes 0.8 s (was 2.9 s).
- **Incremental structural pulls on every OS.** Adds, removes, renames, and moves in Studio are read incrementally too, even alongside changed scripts and services. In that 200,000-instance place on macOS, `rbx pl` after structural edits takes 0.6–0.9 s (was 3.3 s), and `rbx ps` takes 2 s (was 4 s).
- **Incremental pulls after your own push.** A pull right after you push a changed value reads only what changed as well: 0.4 s on macOS in that place (was 3.2 s).
- **Non-`Archivable` instances stop slowing pulls.** One instance with `Archivable` off no longer makes every pull slow on Windows and Linux, and renamed or added instances keep their IDs there.
- **Faster Live Sync startup.** In that 200,000-instance place, `rbx lon` right after a pull starts in 0.5 s when nothing changed (was 3 s), and in 0.6–0.9 s after changes in Studio on macOS (was 12–13 s).
- **Faster folder comparisons.** `rbx cmp` of two project folders takes 0.15 s in that 200,000-instance place and reports every changed value (was 0.8 s for scripts alone). Comparing two folders of 6,000 scripts takes 0.1 s on Linux (was 0.3 s).
- **Much lower memory on large places.** Pulls and pushes of what changed in a 200,000-instance place stay under 1.5 GB of memory (was 9 GB with changes on both sides and 6 GB under Live Sync).
- **NVIDIA shader cache released on Windows.** Studio no longer holds several gigabytes of NVIDIA's driver shader cache in RAM. `rbx native-probe --pid PID` reports how much Renium released under `shaderCache`.
- **Tiny idle footprint for agent chats.** An open chat keeps one idle process at ~1.4 MB on Linux and ~2 MB on Windows, instead of 40 MB across two processes or 25 MB across three. The worker starts on the first command and exits after five idle minutes.
- **Over 2.5× faster agent project commands.** Across 200 scripts, `rbx sr`, `sg`, `ck`, and `f` average 65 ms on Windows (was 179) and 6 ms on Linux (was 17).
- **Zero Live Sync overhead during Play.** Renium's change watcher pauses in Play, where it previously cost big games up to 0.8 ms per frame.
- **Fast atomic bulk batches.** A batch of 3,600 changes finishes in about a second, resolves paths against the pre-batch place, reports every mistake together, and writes nothing if any op fails.

**For AI agents**

- **Shorter guides and nine best-practice guides.** The agent guide is half as long and states what to check and when to stop. `RENIUM/best-practices/` adds nine focused guides: performance, UI, world, gameplay, saves, security, debugging, refactoring, and effects.
- **Half the token cost for captures.** Captures stay readable at roughly half the tokens, and coordinates read off a picture can be clicked directly with `click X,Y@WIDTH`.
- **Compact tabular outputs.** Long lists in `rbx as`, `rbx ui -p 1`, `rbx perf`, and table returns from Luau print their keys once as a header row, which cuts sound searches by 40%.
- **Ordered, resilient MCP batches.** Overlapping MCP calls execute in the order sent. A failed lookup or read no longer cancels the rest of a batch (only dependent pushes, saves, and publishes wait), and agents can resume with just the corrected step.
- **Shared Play sessions.** Multiple agents can use one Play session without a `wait` blocking the others, and if another command replaces or stops the session, callers are told when and by which command.
- **Forgiving aliases and clear refusals.** Common spellings like `co --tail`, `play stop`, and `sr FILE:NAME` work, and refused calls tell you in one line what to run instead.
- **Oversized Luau results and console safety.** Long Luau outputs can be inspected cleanly with `rbx l --read-output`, and MCP refuses unending console-follow streams instead of hanging.

**Play, Luau, and input**

- **Ready-to-test Play starts.** Play returns once every player is spawned with stats, tools, and UI and the loading screen is gone. `rbx play -r` repeats the last start's options, and `--remember` saves a default `--until` condition in `RENIUM/start.luau`.
- **Plain-English wait conditions.** `rbx wait` and `--until` accept conditions like `'Main.Shop and me@Coins>=50'`. `me@Coins` checks attributes first and falls back to leaderstats. Impossible waits (such as a misspelled module) fail in about a second.
- **Honest verdicts and fail-fast pushes.** `ok` on `rbx play` and `rbx test` is `false` whenever a wait, check, or capture fails, with `error` explaining why. `rbx test --push` stops waiting as soon as a pushed script throws and prints its line.
- **Longer, clearer Luau runs.** Runs honor `-t` up to an hour, support `...` in Play as in Edit, return everything returned and printed, and report your own line number, what was `nil`, and the nearest name that exists.
- **Consistent player numbers.** Each player in a multi-client test keeps its number for the session, and `-p` accepts `2`, `p2`, and `Player2` everywhere.
- **Smarter `rbx inp`.** Finds controls by name or text label alone, scrolls them into view, hovers before clicking, waits for UI to settle and for typed text to land, ignores Roblox's fading chat and internal `_ReniumFacing` attributes in change summaries, names blocking windows, reports which ProximityPrompt triggered (or was released early), types in Roblox chat, and presses Roblox-bound keys (`1`, `Tab`, `Escape`).
- **Clear stall diagnostics.** Slow or frozen Studios report what they are waiting on, including, on Windows, which script's `BindToClose` held up Play's exit.

**Editing and search**

- **Flexible target lookup.** Every command finds an instance by full path, partial path, file path, or unique name. Edits refuse ambiguous names and list every match.
- **Expressive property values.** Write values as Renium prints them or as Luau constructors: `Size={.5,0},{.5,0}`, `Color=#ff8800`, `Position.Y+=2`, `Size*=1.5`, `Tags+=Lava`, `@Price=250`. Values Roblox won't retain are refused with a working example.
- **Multi-target edits and class swaps.** `bs`, `mv`, `br`, and `rn` accept several targets or `--where`; `bs PATH -p ClassName=ScrollingFrame` changes a class while keeping values and children; and `Position` or `Orientation` on a Model or Folder moves all of its parts together.
- **Asset ID validation.** Setting an image, sound, mesh, or animation ID checks it with Roblox first and converts decal IDs into image IDs.
- **Friendlier Creator Store search.** `rbx as` accepts everyday terms such as `sound` and `mesh`, types `Music` and `SoundEffect`, `--creator NAME`, and `--shot` to render results side by side.
- **Context-rich script search.** `rbx sg` shows hits across the whole project under the enclosing function or remote handler.

**Projects and Git**

- **Edits in Studio reach `.meta.json`, `.model.json`, and text files.** A change in Studio is written back into the file that sets the value, including `renium.project.jsonc`, with its comments kept, and a change in that file reaches Studio.
- **Better migration from Rojo.** `rbx init` also converts `default.project.jsonc`, carries over `emitLegacyScripts`, keeps the instances nested projects add, and the converted project builds the same instances Rojo did.
- **Fast mapped-folder projects.** Projects that map folders one by one now push and pull as fast as standard projects: one changed script takes under a second instead of up to two minutes. Their stores move to match their game path (for example, `instances/ServerScriptService/Server.renium`) the first time such a project loads. Commit that move.
- **External moves keep instance identity.** Renaming or moving scripts and folders in your editor, shell, or Git preserves attributes, tags, children, and references, including `X.server.luau` renamed to `X.client.luau` and moves inside mapped folders.
- **Smooth multi-place workflows.** Commands name the place they need, paths like `places/lobby/src/Main.luau` infer `--place`, and `rbx cfg --place` scopes settings to one place. Editing files never opens or waits for Studio.
- **Cleaner Git store diffs and merges.** Merge conflicts print concisely with short IDs resolved individually via `rbx vcm --staged FILE --resolve ID=ours` (showing class defaults when one side omits a value), and `git diff` names the instance above each hunk. **Run `rbx vci` again in existing clones** to pick up the new drivers.
- **Git-ready initialization and 0.7.6 undo.** `rbx init --with git` creates a repository ready to merge stores, and `rbx rev` can undo changes made by Renium 0.7.6.
- **Sourcemap stays current offline.** `sourcemap.json` stays up to date during offline edits and while only VS Code is open, without overwriting a newer sourcemap written by a pull.
- **Actionable diagnostics for links and configs.** Broken JSON, CSV, and `.meta.json` errors name the file; symlinks skipped by Live Sync point to `rbx lka`; and open Studios running an older plugin or helper show restart instructions.
- **More resilient Studio updates.** Renium finds Studio internals by behavior instead of fragile byte patterns, so Studio updates break far less often. `rbx native-probe --studio FILE` checks a Studio binary without launching it.

**VS Code and Cursor extension**

- **Tabs follow renames and moves.** Open script tabs update automatically when a script is renamed or moved inside the Explorer or outside the editor.
- **More responsive Explorer and Properties.** Tree edits appear immediately while syncing, instances can be copied and moved between services, edits made in Properties survive concurrent tree refreshes, and Properties displays Roblox default values.
- **Visual and sidebar cleanup.** Fixed arrows and light-theme class icons, added a refresh icon, collapsed Packages and Collaboration by default, and stopped VS Code from auto-forwarding Renium's daemon port.
- **Better error handling and remote updates.** Missing link sources, missing Git, malformed project files, and Studio review holds show clear reasons; updating now works cleanly in VSCodium, code-server, and Remote-SSH; and path settings accept `~`.
- **Unused setting removed.** `renium.liveSync.changesThreshold` was removed from the VS Code settings UI because the extension never read it. Configure it with `rbx cfg set liveSync.changesThreshold`, which Studio reviews follow for VS Code pushes too.

**Compatibility, removals, and license**

- **Removed CLI options.** `rbx cfg set --string` (the setting's type decides now) and `rbx perf read`, `export`, `micro`, `micro-start`, and `micro-stop` (`perf start` and `stop` record everything).
- **Plain AGPL-3.0 license.** The Commons Clause (which banned commercial sale) has been removed.

### Bug fixes

**Studio, windows, and tests**

- **Undo and redo track Renium's writes.** Studio's undo and redo now work on everything Renium brought or changed, without adding separate undo steps of its own. Previously, a part brought by a push or Live Sync stayed where you moved it.
- **Bulk Live Sync adds preserve undo history.** Importing many items at once (such as 40 mesh parts or 3,000 parts) no longer wipes every undo step you made in that service.
- **Opening several Studios no longer signs you out.** On Windows this covers Studios Renium starts and any you open while Renium runs in the background. On macOS it had no effect in this version; the next one fixes that.
- **Windows Studio stays maximized.** Opening Studio again preserves its maximized state instead of saving it as a normal window of that size.
- **Unfocused first-person games leave your mouse alone.** On Windows, a first-person game in a background Studio no longer grabs, moves, or hides your cursor. Switch to Studio to give it the mouse (or click into a background test client window first); `rbx inp move` and `drag` still turn its camera.
- **No stolen focus.** Background Studio launches and test client windows never take focus, and Studios you opened yourself keep their place in the window stack when a test starts.
- **`BindToClose` finishes when Play stops.** `rbx play -x` no longer destroys scripts before `BindToClose` runs, preventing lost leave-saves.
- **Project isolation.** Commands that name no place no longer close, read, or edit another project's open Studio when it is the only one open. Git worktrees of the same project still find theirs.
- **Tests connect even when another Studio hangs.** A test client no longer stalls at `0 of 1 players` while an unrelated Studio is frozen.
- **Orphaned test windows close cleanly.** Closing or crashing an Edit Studio running a multi-client test also closes its server and player windows; `rbx sx` and `rbx play -x` clean up leftovers from earlier tests.
- **`rbx sx --terminate` acts immediately.** Force-closing a busy or frozen Studio (including one stuck at the sign-in window) no longer waits for the running command to finish.
- **Fixes Windows `GetExtendedTcpTable` status 122 flakes.** `rbx sc` and other commands no longer fail intermittently when another program opens a socket at the same moment.
- **Faster missing-plugin detection.** Places opened without Renium's plugin fail clearly in about 20 seconds instead of two minutes.
- **Closed unsaved places no longer break lookup.** After closing an unsaved new place, commands find the next Studio of the project again.
- **Consecutive Linux launches.** Opening a place right after closing another Studio on Linux no longer crashes or hangs during startup.
- **Linux `vm.max_map_count` crashes.** On Ubuntu 22.04, Debian 12, and other systems with default memory-area limits, Studio no longer crashes after long work in large places.
- **Isolated multiplayer test lifetimes.** A multi-client test keeps running when another Studio ends its own test. If a test's server hangs, commands report it in 2 seconds instead of 30, and `rbx play -x` closes the test.
- **False server-exit errors on Linux.** Multi-client tests no longer intermittently fail with "The window of the test server ended while it started" while actually running.
- **Clean device and lag teardown.** Devices and network lag set for a test no longer remain active afterward, and `rbx dev set` / `dev off` no longer stall for up to 22 seconds.
- **No silent Edit fallback after Play closes.** Screenshots and Luau stop answering from the Edit window without warning when Studio closed during Play.
- **Fast crash and close errors.** If Studio closes or crashes mid-command, Renium reports it within seconds with next steps (a save used to wait two minutes, and a pull claimed no bridge was found).
- **Faster Linux startup-crash detection.** If Studio crashes while opening a place on Linux, `rbx so` reports it in about 6 seconds instead of over a minute with a dead window left behind.
- **Suspended Studios detected clearly.** On Linux and macOS, suspended Studios report that `kill -CONT <PID>` resumes them instead of appearing frozen or still starting.
- **Linux recovery-file status.** `rbx status` no longer intermittently reports a place as closed while Studio writes its recovery file.
- **`rbx lst` says why Live Sync went off.** Where it could not go on after a change of the project file or a restart, `rbx lst` keeps naming the reason until `rbx lon`.
- **`rbx lof` works while Studio is closed.** Live Sync can now be switched off without Studio open instead of turning back on with the place.
- **Linux Wine hang detection and reset.** When Wine itself hangs, commands say so instead of calling Studio frozen, and once its Studios are closed `rbx so` restarts Wine automatically.
- **Port-reuse safety.** Another program using the same port number for an outbound connection no longer stops Renium from recognizing Studio.

**Data safety and Live Sync**

- **Atomic file writes.** Every file Renium writes stays complete even if Renium is killed mid-write, so there are no empty agent notes, MCP configs, or `.gitignore` files.
- **Clean Git state during sync.** Renium's temporary and lock files now live in `.renium/` (gitignored), stopping `git add` failures ("unable to stat") and accidental staging of temp/lock files or files being replaced by a pull or `rbx pi` (leaving at most a brief instant on Windows).
- **Concurrent edits are preserved.** Changes made in Studio, in your files, and by several agents at once are all kept, even while a push or pull runs. `rbx pl` preserves unsynced local files, and `rbx ps` leaves Studio-only changes alone.
- **No dropped saves during active sync.** Files saved or deleted just as Live Sync or `rbx pl` writes Studio's changes, or while `rbx ps` runs alongside Live Sync, still reach Studio instead of being silently overwritten.
- **Scoped pushes keep untouched edits pending.** Pushing single files, instances, or values (`-s`, `-i`, `--target-property`) no longer marks the rest as sent, and values excluded by a filter are no longer deleted or reset in Studio.
- **Crash recovery keeps deletions and new work right.** Synced work that Studio hadn't saved before crashing or closing comes back when the place reopens, while deletions, moves, and renames made by then stay deleted, moved, or renamed.
- **Automatic recovery after full disk.** Live Sync resumes on its own once disk space clears, and disk-full or read-only errors name the affected file.
- **Same-named sibling scripts and folders.** With siblings like `Main.luau`, `Main_2.luau`, and `Main_3.luau`, deleting or renaming one under Live Sync no longer routes later edits or deletes to the wrong script.
- **ModuleScripts named `*.server` or `*.client`.** A ModuleScript named `Shop.server` or `Shop.client` now gets its own file (`Shop.server_2.luau`) instead of colliding with a Script named `Shop`.
- **Live Sync pauses for Git operations.** Waiting through Git file moves and halted merges, rebases, cherry-picks, or reverts prevents conflict markers from ever reaching Studio and protects `git stash -u` and branch switches on both sides.
- **User files, symlinks, and empty folders stay safe.** Pulls and Live Sync no longer delete unrelated notes, images, symlinks, or empty folders inside source directories.
- **Windows bulk file-change bursts.** Live Sync no longer misses edits when many files change at once, such as checking out a large branch.
- **Linux file-watch reliability.** Live Sync catches files written into newly created folders and events dropped by the kernel. When the system watch limit is hit, `rbx lst` reports it with the command to raise it.
- **Case-only renames on Linux.** Changing only the capitalization of a script or folder renames the instance and preserves its attributes and children; names that differ only in case are refused.
- **Stale buffers after script-to-folder conversion.** Saving a script in an editor tab still pointing at its old file after it became a folder with `init` writes into the new file instead of creating a duplicate script.
- **Correct targeting among reordered siblings.** Editing or deleting one of several same-named instances hits the right one even if Studio lists them in a different order.
- **`.meta.json` follows file commands.** `rbx rn`, `mv`, `cp`, `rm`, and `rbx ba --batch` now carry `.meta.json` files along instead of failing or stranding their values.
- **Duplicating `.meta.json` scripts in Studio.** Creating a duplicate of a script with a `.meta.json` no longer halts Live Sync and every project command.
- **`rbx pi` overwrite guard.** Importing over an existing project stops and lists files changed since the last import or sync instead of overwriting them.
- **`rbx rev --path FILE` restores files.** Actually puts the single script back to its pre-sync text instead of only printing it.
- **`rbx rev --settings-id ID` restores the latest prior state.** Stops restoring an older snapshot and calling it done.
- **`rbx br` and `rbx ba --push` guard Studio edits.** They no longer delete what someone changed in Studio since the last sync. They name it and ask, like `rbx ps`.
- **Cleaner Git reverts and merges.** `git revert` and `git merge` stop confusing removed instances with later-added ones, stop flagging default-only values as conflicts, and merge a service added on both branches into one.
- **Preserved engine-computed properties.** Merging pulls and pushes no longer drop engine-computed values such as `UnscaledVolume` from untouched instances.

**Pushes and pulls**

- **Moved references in Live Sync.** Renaming or moving a reference's target in the files while also editing the referring instance no longer causes a false mismatch error.
- **One rejected property won't stall syncing.** A value Studio refuses or cannot set is named once and kept in the files without blocking the rest of a push or subsequent pushes.
- **Missing store files stay safe.** A missing store no longer holds back or empties its service. Remaining script files still push (even moved or renamed ones), the missing store is named, and pushes that would delete instances belonging to it are blocked until it returns.
- **Interrupted `rbx ps` recovers cleanly.** Ending `rbx ps` mid-run rolls back or finishes and records cleanly instead of leaving a half-applied place that refuses future pushes until Studio restarts.
- **Held pushes fail honestly and read cleanly.** A push waiting for approval no longer reports success; it lists concise before/after diffs (one line per added or removed model) instead of every inspected instance.
- **`rbx pl` exit code on conflicts.** Pulls that leave conflicts to resolve now exit with code 1.
- **In-place class changes.** Changing an instance's class in the files swaps it in place in Studio, including among same-named siblings and after reopening Studio, and keeps a model's `PrimaryPart`.
- **Renaming many same-named models.** Stops swapping `PrimaryPart` references between models, and sends only what actually changed on renamed or moved instances.
- **Deleting `X.luau` beside folder `X`.** Keeps child scripts inside `X` under a Folder.
- **No leftover empty Folders.** Deleting a folder of scripts or moving it before a build no longer leaves an empty Folder in Studio or the built place (unless it has attributes, tags, or other instances).
- **Deleted mapped folders.** Deleting a mapped folder removes it from Studio too, unless it holds something created in Studio.
- **First push of a mapped folder.** A folder that `renium.project.jsonc` maps and that Studio never had now arrives with the next `rbx ps` or `rbx lon` instead of being refused.
- **Mapped folders renamed or deleted in Studio.** `rbx lon`, `rbx pl`, and `rbx ps` go on instead of failing, keep what both sides hold, and name the entry of the project file to change.
- **Mappings changed while Live Sync is off.** After you rename a mapping or take it out of the project file, `rbx lon`, `rbx pl`, and `rbx ps` name the instance Studio still has there and how to go on.
- **References in mapped folders.** No longer break the next build, pull, or push.
- **`.meta.json` pushes and `Disabled`.** `rbx ps` sends every edited `.meta.json`, and `"Disabled": false` re-enables its script.
- **Missing `rbx ps PATH` reported.** Passing a path that doesn't exist (and never did) now reports it instead of silently sending nothing.
- **macOS Studio 0.751 Terrain edits.** Live Sync detects Terrain edits on macOS Studio 0.751 again.
- **Big-place decode limit after pulls.** Pushing new instances right after a pull in a large place no longer triggers "Settings bytecode decodes to more memory than a file of its size may take" and forces a full re-pull.

**Building places**

- **`Shop.luau` beside `Shop/init.luau`.** No longer gives the folder its own code in a place or model built from a project without stores.
- **Fresh script lists in builds and publishes.** `rbx build`, `rbx bep`, and file-based publishing include newly added scripts and omit deleted ones.
- **Complete StarterPlayer and modern chat.** Projects with `StarterPlayerScripts` that never pulled `StarterPlayer` no longer build places with dead scripts or missing camera/controls, and projects without `TextChatService` get modern chat instead of the removed legacy chat.
- **No spurious surface joints.** Built places no longer pick up hundreds of extra joints when Studio opens them from touching stud or `Weld` surfaces.
- **Exact Lighting, welds, and base services.** Built Lighting matches project values exactly, welded parts stay in place, and building onto an imported place preserves its other services and settings.
- **Empty `wally.toml` builds.** Projects whose `wally.toml` lists no packages build without failing.

**Installing and updating**

- **Critical macOS Studio-engine fix.** Releases 0.3.2–0.7.6 could delete Studio's engine after a Studio update when another macOS account (or a run with a different home folder) had already set up that version. Fixed; `rbx so` now detects the damage and tells you to reinstall Studio.
- **macOS updates replace the native helper.** Updating on macOS no longer leaves the old native helper behind.
- **No Visual C++ Redistributable needed on Windows.** Windows builds now link the C runtime statically so Renium runs on fresh PCs with only Roblox Studio installed.
- **Broader Linux glibc compatibility.** Linux builds now target glibc 2.28 (Ubuntu 20.04/22.04, Debian 10–12, Mint 21) instead of 2.39, and the installer verifies the new binary starts before replacing the old one (and keeps the old binary if the disk is full).
- **Linux upgrade warning.** `rbx upd apply` in 0.7.6 still deletes saved Open Cloud keys and collaboration settings. Run the new `install.sh` over it instead, or re-add keys with `rbx oc key add`.
- **Global agent notes updated only by installed `rbx`.** Running an unpacked archive or dev build from another folder no longer rewrites the installed version line in global agent instructions.
- **MCP starts despite bad configs.** A mistake in a project file or Renium settings no longer prevents an agent from connecting; commands report what is wrong instead.
- **MCP survives Linux and macOS updates.** Agent connections keep working after an update instead of failing to launch the daemon, and running commands exit cleanly with their MCP server.
- **Idle Live Sync CPU spins.** Fixed a Linux spin where reading a project file counted as a change, and a cross-platform spin while waiting on an unreadable file.
- **Non-UTF-8 script names on Linux.** Refused by name before anything is sent, instead of creating sibling scripts without their source text.

**Captures, audio, and input**

- **Viewport-only captures and recordings.** Screenshots and recordings show only the game view, never the rest of Studio or panels that open, close, or resize, and stay locked to the view when Play starts or stops.
- **No false 17 FPS fallback in Windows Edit recordings.** Fixed Windows Edit recordings dropping to 17 FPS with a bogus `captureFallback`.
- **Scoped `rbx re`.** Running `rbx re` without an ID ends only the current project's recording instead of failing while another project is also recording.
- **Audio survives focus changes.** Recordings keep their sound when you switch windows, and `rbx rs` / `rbx re` report the reason in `audioError` when no audio was captured.
- **First click after `rbx dev set off`.** The first `rbx inp click` after `rbx dev set off` now works even when a finger tapped inside a scrolling list beforehand (previously Roblox withheld that press from a button behind the list).
- **`StarterGui` paths and swallowed keys.** `rbx inp` and `rbx wait` accept paths such as `StarterGui.Shop.Buy` for the player's own copy, and report when a text box captures a key from the game.
- **`rbx inp dismiss` truly closes the Roblox menu.** Previously it only hid the menu, leaving it holding the keyboard.
- **Full Linux device views.** Screenshots of a player under device emulation on Linux show the entire phone or tablet view.

**CLI and smaller fixes**

- **Folder moves on Windows.** `rbx pn`, `rbx pa` and script moves no longer stop with "Access is denied" when a virus scanner holds a new folder for a moment.
- **Strict target validation.** Unknown places, paths, and services are refused instead of falling back to a similar match.
- **Accurate property validation.** `BrickColor` sets a part's color in project files, while ineffective fields (`Friction`, `Density`, `Mass`, and `Model.Scale`) are refused with the form that works.
- **PowerShell piping and line endings.** Script text piped from Windows PowerShell keeps accents and emoji, and unchanged lines keep their line endings.
- **No 15 s `--daemon NAME` startup stall.** Two commands sent together no longer wait 15 seconds for a named daemon to start.
- **Bare `rbx ck`.** Checks Git-changed scripts, or every script in the project when nothing changed or outside Git, instead of reporting zero checked.
- **`rbx cmp` accuracy.** `rbx cmp FILE` reports changed values without `--full`, and comparing two project folders stops listing values that neither holds.
- **`rbx wally` safety.** Refuses to overwrite folders it did not install, and keeps Wally's own files out of project checks.
- **Preserved CSV formatting and LocalizationTable diffs.** Rewriting a CSV keeps its layout, and `LocalizationTable` comparisons match entries instead of raw text.

## 0.7.6 - 2026-12-21

### New

- **Install-Renium.pkg for Mac.** One installer for Apple Silicon and Intel Macs. Double-click it, and it downloads the right build, sets up `rbx` and the Studio plugin, and connects supported AI tools.

### Improvements

- The agent guide tells agents to test in solo Play by default, start a server with separate clients only for multiplayer checks, and use fixtures to keep test data apart.

### Bug fixes

- Renium keeps the place name it knows for a Studio up to date during a session, so native pushes after Play still find the right Studio.
- On macOS, Renium no longer opens another Studio while macOS is still asking for Documents access. The prompt can stall the new window before plugins load. `rbx so`, `rbx ro` and `rbx status` now name the prompt instead, including when Studio stalls partway through opening its place.

## 0.7.5 - 2026-12-20

### Improvements

- Renium connects before Studio finishes opening its panels. Play sessions skip the editor panels entirely.
- If Studio runs out of WebSocket connections, a warning appears in the viewport even when the Renium panel is closed. Dismiss it once or free up connections and it clears automatically.
- Agents can see a pending push while the panel is still loading. The updated guide asks them to explain what changes in the game, recommend a merge and get your approval.

### Bug fixes

- Live Sync can start in a new project before the first pull creates the `instances` folder.
- A command that waits for a large push to finish can now run as soon as the files are ready, without a false “Studio is busy” error.
- On Windows, Studio muting still works when another app has exclusive use of a different audio output.
- On Windows, closing an MCP session no longer takes down Studio and the shared Renium daemon with it.
- Play and Run give a slow-loading place up to 40 seconds to connect once Studio starts the session. A fast launch still returns as soon as it is ready.

## 0.7.4 - 2026-12-19

### Improvements

- A failed frame review after `rbx inp --frames-ms` no longer fails the input. The result carries `framesReviewError` and the `video` path, as `rbx re` already does.
- `rbx rf` names the real cause when it refuses a video: an unsupported pixel format, an `avc3` track, or a video that does not start with a keyframe.

### Bug fixes

- **Frames from recordings on AMD graphics.** `rbx rf`, the review image of `rbx re` and `rbx inp --frames-ms` failed with "Could not decode recording frame 7" when Windows encoded the recording with AMD's hardware encoder.
- `rbx rf` failed on a video whose keyframes are not all points a decoder can start from.
- `rbx rf` showed frames from before the cut of an MP4 that another tool had trimmed or shifted. Such a file is now refused with a message that says why.
- Frame times at frame rates such as 29.97 were reported up to 1 ms early, so `--at-ms` could pick a frame that was not on screen yet.

## 0.7.3 - 2026-12-18

### New

- **Push named scripts into a test.** `rbx test --push Main Shop --until EXPR` and `rbx play -r --push FILE...` send only those scripts to Studio, check that Studio holds them, and then start Play. A script with a syntax error is refused before Play starts.
- `rbx wait EXPR --result LUAU --shot FILE` returns a value and a screenshot the moment the condition holds, so a wait, a read and a capture are one call.
- `rbx gm PROMPT --wait-job` and `rbx ai ASSET_ID --wait-job` return the finished job instead of a job ID to poll. If only the status check fails, the result keeps the job ID.
- `rbx re --frames 3,40,90` and `rbx re --at-ms 200,900` choose the frames of the review image while stopping a recording.
- `rbx vcm --staged FILE --prefer ours|theirs` settles a Git merge conflict in a `.renium` store in one call: it redoes the merge from the three versions Git holds, takes that side for the conflicts and keeps every other change of both sides.

### Improvements

- **MCP replies are never cut.** A reply longer than 60 KiB comes in pages with a `more` token for the next one, text always comes before images, and a client with a small reply limit gets the saved image path instead of a broken image. Calls take `images: "last"` or `"none"`, and `place`, `cwd` and `outputMode` once for all steps.
- `rbx upd` through MCP keeps the connection on Windows: the running MCP host finishes the update and stays usable.
- `rbx sr A B C` prints the scripts it found and names the ones it did not, instead of failing the whole read.
- `rbx play --add-players N` reports the clients as they join, and a timeout names who joined and who did not.
- `rbx play -r --device NAME` keeps the client count of a multi-client test, and `--device off` restarts a Run session as Run.
- A Play start that times out says what Studio reached and how to recover, starting with `rbx play -x`.
- A request made to look at the Edit window (`l --edit`, `co`, `sc`, `ui`) behind an operation that has already run for 5 seconds is refused at once with that operation's name.
- `--help` through MCP is shorter, and the tool description lists the batch shortcuts.
- `rbx publish --as --dry-run` now runs through the identity read, so it fails where a real publish would. `rbx native-probe` has a Publish As row.
- A push of named paths while Live Sync has not finished its first comparison says how to settle it.
- **Git and several agents.** The guides now explain what to commit, how a checkout or merge reaches Studio, how stores merge and how to settle a conflict, and how several agents share one Studio window or take one each in their own Git worktree.
- `rbx vci` ignores `RENIUM/map.md`. The map is rewritten from the stores and conflicted on merges.

### Bug fixes

- A bare `rbx ps` after a script edit rewrote that service's store with only the edited script, and the next push deleted the other scripts of the service from Studio. A push that names its files and Live Sync were not affected.
- `rbx publish --as` failed before any upload on every current Studio. The identity read asked for more time than a read is allowed.
- `rbx sx --pid PID` failed when the project had no connected Studio, and could wait on an import in another Studio window.
- `rbx play -r` of a Run session waited 60 seconds for players that never join.
- `rbx js JOB_ID` waited behind a busy Studio although it never uses one.
- Live Sync on Windows could stop a folder watch and then block: the file watcher read from a handle it had closed.
- A property value of negative zero in a place file was read as positive zero.

## 0.7.2 - 2026-12-16

### Improvements

- **A pull keeps local work.** `rbx pl` now takes Studio's changes and leaves files you edited, added or deleted since the last sync as they are. Paths that changed on both sides are reported as conflicts and stay yours; `rbx pl --replace-local` takes Studio's copy for the selected services. A first pull with no sync history takes Studio's copy and says so once. A deleted store file is written again. Before, a pull overwrote local edits without a word.
- `rbx rev --list` shows the project's sync history with times, `--preview ID` checks every undo from the latest entry through ID without applying it, and `--through ID` restores that chain as one change.
- **Play fixtures.** `rbx play` and `rbx test` take `--setup LUAU`, `--teardown LUAU` and `--fixture FILE` (JSON with `ready`, `setup`, `teardown` and `verify`). Setup runs on the Play server before the checks and teardown runs after them, also on failure. With `play -s --fixture` the setup stays while the session runs and `play -x --fixture` runs teardown and verify before the stop.
- **Waiting for UI.** Input scripts gain `wait-for PATH [5s|300ms]`, `wait-any 'A|B'`, `wait-clickable PATH` and `click-if-visible PATH`. A bare number up to 60 is seconds. A click on a button that is still sliding in waits until it rests.
- `rbx inp --profile SECONDS` reports frame times before and after the first input, `--frames-ms 0,100,250` returns a contact sheet of the client at those offsets, and `--failure-shot PATH` captures the client when the input fails. A coordinate click reports the GUI objects under the point as `hits`.
- `rbx wait` stops early when the expression keeps raising the same error instead of running to the timeout; `--strict` fails on the first error and `--tolerant` keeps retrying. `inp`, `lc` and `l --server` list the console errors raised while they ran as `stepErrors`.
- **Screenshots.** `rbx sc --preview SCREEN` captures a StarterGui screen in Edit mode without Play, `--preview-set PATH.Visible=true` sets values on that copy, `--crop PATH` cuts the PNG to one GUI object, `--annotate PATH` draws a border around one and `--wait-assets` waits for visible images to load.
- Over MCP, `sc`, `re` and `rf` return their images inline, and a step that only reads still runs after an earlier step failed. A batch that fails stops the Play it started, ends its recording and restores the graphics level it changed.
- `rbx ui --path PATH` inspects one PlayerGui subtree, with `--depth`, `--hierarchy` for hidden and non-interactive objects and `--include visibility,layout,canvas,overlaps,label`. A GUI path that does not resolve names the deepest parent that exists and the names near the missing one.
- A recording runs at full frame rate without `rbx fps unlock` first and reports `audioSignal`, so a silent sound track is visible in the result.
- `rbx dev` reports the `inputCapabilities` of the device it started and `dev status` the player emulator's state. Device screenshots reuse the viewport and take under a second.
- **Finding and reading saved data.** `rbx f --contains FIELD=TEXT` matches text inside a property or attribute, `--all-services` searches every service, and `--count-by FIELD` groups the matches. `rbx bg --partial` returns the fields that exist and lists the missing names. `rbx sr NAME --fn FUNCTION` asks which script is meant when several share the name. Asking saved data for a derived property such as `Position` says to read it live.
- `rbx cmp --scripts FILE... A B` compares chosen scripts between two project folders and `--copy` copies them over. `--full --path` compares one subtree and reports moves, a project folder works as the second argument, and large added or removed subtrees collapse to one row (`--rows` lists every descendant).
- **Open Cloud data.** `rbx oc data get` reads several keys or a key range in one call, with `--select` for value fields, `--sum` and `--group-by` for counters, `--raw` for whole entries, and a `missing` list for keys that do not exist. `--all` follows page tokens through empty pages.
- `rbx oc analytics` waits for its query by itself and shapes the answer with `--compact`, `--nonzero`, `--summary` and `--group-by day|hour`. `rbx oc server logs` reads several servers or every active one and groups repeated errors. `rbx oc universe migrate --preview` forecasts a migration without restarting servers.
- **Batch uploads.** `rbx iu --manifest FILE` uploads a list of assets with a journal that resumes by file hash, `--verify` checks uploaded metadata, `--moderation-wait SECONDS` waits for moderation, `--resubmit` repeats uploads that got no answer, and `--stage`, `--clean`, `--audit` and `--replace` handle temporary `rbxasset://` references. An upload retries after HTTP 429.
- `rbx dm status` lists the work the daemon is running and the work queued for Studio, and MCP results carry timings with `timing: true`. The MCP update notice names the host, the worker and the installed version.
- A Luau file that fails reports the file, the line and the source around it. A Luau timeout names `-t`. A mistyped command gets a hint with the nearest valid form. `rbx ro --check` says whether the place is open and connected, and a Studio that exited, crashed or left Team Create is named as the reason a command failed.
- `rbx gfx N` sets a graphics level directly, `rbx con` is an alias for the console, `rbx sg --max N` caps the matches, and values set on `_G` in Edit mode stay between `rbx l --edit` calls.

### Bug fixes

- `rbx mv --push` whose answer was lost says that the move may have applied and how to check and repair it, instead of reporting a plain failure.
- An Open Cloud wait that runs out returns what it has with the command to poll again instead of failing, and a request answered with HTTP 429 is retried for every method.
- `rbx audio status --global` works before a stream exists.

## 0.7.1 - 2026-12-15

### Improvements

- **Team Create.** Every collaborator's Renium now stays connected to a Team Create place and can pull, push, run code and play at the same time. Only Live Sync runs in one Renium at a time, and the others see its edits through Team Create. `rbx lon` where a collaborator's Live Sync runs names them (display name, user name and id), how long it has run and their Renium version; `rbx lon --take-over` moves Live Sync to your session and ends theirs, and `rbx lst` shows the holder as `liveSyncHolder`. The session that lost Live Sync stays connected, and its `rbx lst` and panel say who took it. The panel's session action now shows who runs Live Sync for the place.
- A Studio that its own Renium panel keeps disconnected is explained to the agent. `rbx status` and the "Studio has not connected" error now say that Disconnect was pressed in that Studio's panel (with the place and the time), that Auto connect or Auto reconnect is off, or that the panel's ports differ from the daemon's.

### Bug fixes

- A second collaborator's Studio is no longer locked out of a Team Create place. Before, the first Renium to connect held the place even with its Live Sync off, the other Studio stayed on "Another Renium session is active" in its panel, and commands there only reported that no plugin had connected.
- A Studio no longer drops its connection with "Renium session ownership was lost" after a quick Disconnect and Connect.

## 0.7.0 - 2026-12-14

### Improvements

- `rbx sg -o` (`--only-matching`) prints only the parts of each line that match, one `LINE: match` row each, as `grep -o` does. `rbx sg -oE 'Remotes\.\w+'` lists every remote name in use without the lines around them.

### Bug fixes

- The installer no longer needs an editor. Without Cursor, Visual Studio Code or Windsurf it installs `rbx`, the Studio plugin and the agent setup, and says that the editor extension was left out. Before, the Windows and macOS installers stopped at "No supported editors were found", and the Windows script failed outright when run without the menu. With an editor present nothing changes: the installer asks which one gets the extension. Run it again after installing an editor to add the extension.

## 0.6.19 - 2026-12-14

### Bug fixes

- On Windows, a recording of a background Studio has its sound again. Studio mutes all sound once its window loses focus, so `rbx rs` could write a silent audio track while `re` reported `audio: true`. While a recording with sound runs, Renium now tells that Studio it is the active application. The real foreground window does not change, and `rbx audio auto` or `mute` keeps the speakers silent.
- A pull can no longer hang the daemon. A read of several services could deadlock inside Renium, after which every command timed out with "the daemon is busy".
- When a command restores Live Sync first, the busy message names that operation instead of saying the daemon "did not say which operation it is serving".
- Routine watchdog pauses of a long Edit-mode Luau run no longer print warnings to Studio's Output.

## 0.6.18 - 2026-12-13

### Before opening a shared project

Upgrade everyone who edits the project, including CI, before saving changes. Renium reads stores from v10 through v14 and writes v14 when you edit a store or run `rbx bpack`. Earlier public releases cannot read v14. No manual migration is required.

### Improvements

- **Game data storage** packs collision meshes more efficiently and speeds up repacking. Script files stay unchanged. Some older single-block stores can grow when converted for faster edits.
- **Automatic updates** can install a new release when Renium is idle and Studio is disconnected. Use `rbx upd auto off` to opt out.

### Bug fixes

- On Windows, Alt+Tab and taskbar clicks can bring Studio forward again. Background launches restore maximized windows.
- Edit-mode Luau commands clean up signal listeners when they finish, preventing repeated watchdog errors from callbacks in required modules.
- Heap reports with deeply nested graphs load successfully. MicroProfiler explains when a dump contains no complete frames.
- On Linux, `rbx inp` can identify the correct Studio process under Wine when the Wine server shares its socket.

## 0.6.17 - 2026-12-10

### Improvements

- **Live Sync starts without reading Studio again after a push:** `rbx lon` after a script push, or after a Live Sync session that edited scripts, read every service again before it started: 2.8 s on a 202,553-instance place. A script Studio holds under other line endings than its file no longer makes Renium drop what it knows, and a session that stops leaves that knowledge for the next start, which now takes 0.5 s.
- **A whole project pushed into an empty place returns in half the time:** 7.0 s instead of 14 s on the 202,553-instance place. Renium no longer sends Workspace's unchanged values that Studio's plugin cannot read, which made every such push wait for a full readback; the readback now runs after the push answers and takes 3.5 s.
- **Terrain edits push faster:** 0.7 to 0.8 s instead of 1.2 to 1.7 s on the same place. A store whose only changes are values like a Terrain grid is no longer decoded row by row.
- **Smaller pushes and pulls:** one changed property reaches Studio in 0.3 s and a whole-place pull takes 2.4 s on the 202,553-instance place.
- **No limit on open Studio windows:** Studio 0.750 refuses a new window with "You have opened the maximum allowed Studio windows" once the open ones pass a count it derives from the machine's memory, which a test with several clients beside other open places reaches. Renium now sets Studio's two local flags for that limit when it launches Studio and when a Studio connects; a value you set yourself in `ClientSettings\ClientAppSettings.json` stays, and `RENIUM_NO_STUDIO_PATCHES=1` turns it off (Windows).

### Bug fixes

- **Pushing Terrain back to air:** A push whose Terrain grid lists a chunk of air alone, as a store holds it after terrain was cleared in Studio, failed with "Studio did not accept the complete Terrain voxel grid" and left the old terrain in place. Studio drops such chunks when it loads a grid; Renium now compares grids without them and clears the chunks the files hold as air.
- **Pushes and pulls when a Studio build has no native support yet:** When Renium cannot find Studio's native entry points on Windows, pulls, pushes and script edits now take the plugin route, as `rbx dr` already said they would, instead of stopping with "Native DescriptorBinding unavailable".

## 0.6.16 - 2026-12-10

### Improvements

- **Faster small pushes:** A push of a few changed properties now takes the column route that mass edits use, about 0.3 s instead of 1.0 s on a 200,000-instance place, and a mass edit pushed beside a created or removed instance no longer serializes its whole service for rollback.
- **Renium's writes stay out of Studio's undo history:** A push no longer adds undo steps of its own, and your own edits keep theirs (Windows and macOS).
- **Update checks that do not count as downloads:** A check reads where the latest release page redirects and fetches the release manifest once per new version, not on every check.
- **One route per operation in the store code:** The mass property diff, the comparison of a pull, the verification of a push by rows, the block-store writer and the settlement of added instances were each rewritten around a single route, at the same measured speed.

### Bug fixes

- **Studio 0.750 on Windows:** Renium finds Studio's native entry points and calls its serializer correctly again on Studio 0.750, so snapshots, captures, history and Terrain use the native routes instead of failing or falling back to the plugin.
- **Studio 0.750 on macOS:** Renium recognizes the reflection method types and the package notice flag of Studio 0.750, so a pull no longer fails with "Studio GetDebugId signature is unsupported" and the native routes work again; a busy Studio window can no longer hang a native request.
- **Stopping Play during a wait:** `rbx play -x` no longer waits for a running `rbx wait --server` to time out before it stops Play.
- **Pushes of scaled models:** A push that changes a model's scale no longer fails once 64 or more of its parts differ, and a push that touches a scaled or pivoted model is no longer rejected over the `SlimNormalizationData` field only Studio can write.
- **Studio's mute during audio capture:** The mute inside Studio now lasts exactly as long as the audio worker runs, where it used to expire 3 seconds after the worker last renewed it (Windows).

## 0.6.15 - 2026-12-06

### Improvements

- **Reliable agent update notices & `rbx upd check --json`:** MCP `rbx` tool calls now append a separate update-notice block (respecting the hourly cooldown and `RENIUM_NO_ADVICE=1`) whenever a freshly verified newer release is available, `rbx upd check --json` emits machine-readable JSON directly, and `RENIUM.md` states explicitly to run `rbx upd apply` when no Play session is running and reread updated guides.
- **Team Create `rbx publish` version readback:** Studio Publish command confirmation now waits briefly after `PublishSuccessful` for Studio's trailing `Add publish notes to vN` log line and falls back to Open Cloud Place Version History inside the daemon so both `rbx publish` (`versionNumber`) and subsequent `rbx status` (`placeVersion`) reflect the newly published version.

### Bug fixes

- **Stop reporting or applying stale update versions:** Update checks no longer surface stale or error-cached manifest versions before refreshing, long-running daemons refresh available update status every 15 minutes instead of freezing it at startup, and `rbx upd apply` discards superseded `"prepared"` update plans when a newer release (or the current build) supersedes them.
- **Pure JSON non-TTY `stderr` in agent shells:** Guarded startup advice lines (including the MCP shell hint) behind `!RENIUM_NO_ADVICE && !global_json_output() && stderr.is_terminal()` so scripts capturing `rbx` output inside Claude Code or other agent shells always receive pure JSON error output on `stderr`.
- **Background Studio launch docs & diagnostics:** Clarified `RENIUM.md`, `RENIUM/advanced.md`, CLI examples, and Studio diagnosis messages to open published/Team Create places with `rbx so <ID>` / `rbx --place <ID> ro` rather than `roblox-studio:` URIs or `Start-Process`.

## 0.6.14 - 2026-12-04

### Improvements

- **Persistent warm `rbx mcp` worker pool (~30x faster MCP dispatch):** `rbx mcp` now pre-warms and reuses long-lived `mcp-worker` children across steps and tool calls instead of spawning a fresh `rbx` process per step (cutting 10-step MCP batches on Windows from ~548 ms to ~18 ms while preserving full stdout/stderr, cwd, stdin, cancel, timeout, and crash isolation).
- **Inline MCP screenshot images & per-step `stdin`:** MCP `sc` / `shot` / `--shot` steps return captured PNG/JPEG images directly as inline MCP image blocks, and `steps` now accept `{"args": [...], "stdin": "..."}` objects so individual queued steps can carry their own stdin payloads.
- **One-shot `rbx test` + `play --push` / `--shot`:** Added `rbx test` (`--push`, `--at`, `--until`, `--client-until`, `--until-console`, `--server`, `--client`, `--shot`) to push, start/restart Play, wait, run assertions, capture a screenshot, check console errors, and always stop Play (even on wait failure) in one command.
- **Automatic Play console errors with local source-line hints:** `rbx play -x`, `rbx play --stop-after`, and `rbx test` automatically check and attach Play console errors before stopping, and console error frames now resolve to local project files (`-> <file>:<line> | <code>`), including `Players.*.PlayerScripts.*` -> `StarterPlayer.StarterPlayerScripts.*`.
- **Always verify pushed script sources:** Removed the 25-script cap on automatic source verification so every `rbx ps` / `rbx se` script push verifies all pushed scripts automatically without needing `--verify-sources`.
- **Idempotent `ba --batch` `"op": "upsert"` & fuzzy instance hints:** `ba --batch` now supports `"op": "upsert"` and allows `ba SERVICE --batch -`, and `"No matching instance"` errors suggest `closest:` sibling/descendant names.

### Bug fixes

- **Open Cloud key BOM stripping & secret redaction:** `rbx oc` now strips leading UTF-8 BOMs (`\u{feff}`) from keys piped via Windows PowerShell, redacts `x-api-key` / `Authorization` header values from `BadHeader` error messages, and skips pointless retries on invalid-header failures.
- **Accurate Play state on startup timeout & wedged stop:** Fixed Play startup timeout and stop handling so Studio Play state no longer reports `stopped` while a previous test is still tearing down or wedged.

## 0.6.13 - 2026-12-03

### Improvements

- **Studio plugin watchdog, Luau sandbox, and hang diagnostics (`BridgeWatchdog`):** Edit-mode `rbx l` chunks and `require()`d `ModuleScript`s are now cooperatively yield-sliced (`0.20s`), cleanly aborted on `-t` timeouts or `3.0s` non-yieldable C-boundary stalls (`table.sort`/metamethods) before Roblox Studio's hang monitor freezes or kills `user_Renium.rbxm`, and report exact caller hotspots (`src:line`) plus structured warnings. Plugin event callbacks are wrapped with `xpcall`, slow-slice warnings, and circuit breakers, a `Heartbeat` stall monitor attributes long frame stalls, incidents are logged to `%LOCALAPPDATA%\Renium\logs\plugin-watchdog.jsonl`, and bridge disconnects now detect and surface when Studio's `PluginHangMonitorLog` stopped `user_Renium.rbxm`.

### Bug fixes

- **Stricter Windows background launch guard:** Eliminated false-positive user activation triggers in `renium-launch.dll` (`GetLastInputInfo` taskbar-hover typing, `Windows.UI.Core.CoreWindow` Start/notification focus, un-cleared Alt-Tab handoff between other apps, non-digit `Win+...` shortcuts, and pre-visibility startup shows) so background Studio launches stay behind your active window unless you intentionally select Studio.
- **Cooperative Luau C-boundary safety:** Guarded `cooperative_luau` loop checkpoints with `coroutine.isyieldable()` so loops inside `table.sort` and metamethods no longer fail with yield-across-C-boundary errors.
- **Studio native `packageNotices` memory-scan resilience:** Handled mid-scan decommit and page-protection transitions (`ERROR_PARTIAL_COPY`) cleanly when scanning Studio memory ranges.

## 0.6.12 - 2026-12-02

### Improvements

- **Studio-native `rbx publish --as`:** `rbx publish --as <PLACE_ID>` now defaults to Roblox Studio's native `StudioPublishService:PublishAs` API (with `allowOpeningNewPlace = false`), preserving `UnionOperation`, `SurfaceAppearance`, `EditableImage`, `EditableMesh`, and `BaseWrap` instances and automatically granting cross-experience asset permissions without an Open Cloud API key. Pass `--open-cloud` (`rbx publish --as <PLACE_ID> --open-cloud`) to opt into the Open Cloud snapshot + upload fallback.

### Bug fixes

- **Windows background launch guard allows user activation:** Fixed the pure-hook Windows Studio launch guard so Studio stays strictly in the background during startup, dialogs, and Play launches, while Alt-Tab, taskbar clicks, taskbar thumbnail clicks, tray clicks, Win+Number, minimized restores, and direct window clicks bring Studio to the front immediately (including Windows 11 `XamlExplorerHostIslandWindow_WASDK`).
- **Studio native patch helper safety:** Resolved helper DLL export RVAs directly from the loaded helper DLL bytes (`LoadedHelper::export`) so patched helpers can never jump to mismatched offsets, and skipped stale cached `studio-patches` helper DLLs when the running `renium` binary is newer than the patch.

## 0.6.11 - 2026-12-02

### Improvements

- **`rbx lc` player flag:** `rbx lc` now accepts `-p` / `--player` alongside positional player index (for example `rbx lc -p 1 "CODE"` or `rbx lc "CODE" -p 1`), matching `rbx l`, `rbx co`, `rbx sc`, and `rbx inp`.
- **Target a specific Studio process with `rbx sx --pid`:** Close a specific Studio window safely when several Studios are open, or terminate an unconnected start-page Studio process with `rbx sx --terminate --pid <PID>` (verified against running Roblox Studio processes).
- **Friendlier `rbx inp` syntax & hints:** Added `hover` as an alias for `move`, space-separated integer `X Y` coordinates for `click`, `move`, `down`, and `up`, valid-action and token-splitting hints on parse errors, and a keyboard-action hint when `down`/`up` is passed a key name instead of a GUI path.
- **MCP batching ergonomics:** `steps` accepts both argument lists (`[["cmd", ...]]`) and `{"args": [...]}` objects, with clearer batching guidance and a periodic single-step streak hint.
- **Clearer CLI & Open Cloud error guidance:** `rbx rs` hints `rbx sc` when given an image path (`.png`/`.jpg`/`.webp`/`.bmp`), unknown short aliases (`cap`, `ex`, `e`, `x`) suggest the matching Renium command, `rbx oc config` help documents `UniverseConfig`, and `rbx iu` / `rbx oc fetch` surface alternative stored API keys on authorization refusals (including Asset Delivery's HTTP 200 unauthorized response).

### Bug fixes

- **Leading `-r` / `--root` with `--place`:** Rewrote leading-root handling across CLI startup, MCP command detection, and queue read classification so `-r` / `--root` / `--project-root` works consistently when `--place` or other global flags precede it.

## 0.6.10 - 2026-12-02

### Fixes & Improvements

- **Roblox Studio 0.749 support:** Replaced the hardcoded struct-offset byte in the DataModel task submitter locator with structural `iced-x86` discovery anchored on Studio's task-submission log strings, restoring native capture and inspection on Studio `0.749+` while preserving `0.748` compatibility.
- **Automatic per-Studio native hotfix patching:** Future Roblox Studio updates now publish Ed25519-signed locator rules and Windows helper DLLs automatically without requiring a new Renium release. Renium automatically downloads and verifies patches in the background per exact Studio version, keeping previous Studio versions' patches cached if you roll back Studio.

## 0.6.9 - 2026-12-01

### Fixes & Improvements

- **Simplified Windows background-launch guard (fixes Defender false positive):** Renium uses a small Windows helper DLL (`renium-launch.dll`) so opening Roblox Studio or starting Play sessions does not steal keyboard and window focus while you are working in another app. Previously, that guard launched Studio suspended, injected itself via `CreateRemoteThread`, patched Studio's import tables, and intercepted child `CreateProcessW` calls, a pattern that could trigger Microsoft Defender's `Behavior:Win32/DefenseEvasion.A!ml` behavioral alert on some machines. It now launches Studio normally, uses only standard thread-scoped Win32 window hooks (`SetWindowsHookExW` + `SetWindowSubclass`) with an external watcher for multi-client Play windows, lives at a stable `renium-launch.dll` path under `%LOCALAPPDATA%\Renium\native` instead of `%TEMP%`, and embeds standard Windows `VERSIONINFO` metadata into `renium.exe` and all Windows helper DLLs.
- **Refuse externally managed Game Settings fields in `rbx bs` and `rbx ba --batch`:** Writing properties managed on the Roblox Creator Dashboard (such as `Players.MaxPlayers` and `PreferredPlayers`) is now refused consistently across live and offline store edits, with guidance pointing to Open Cloud (`rbx oc patch-place`).
- **Cleaner agent summaries:** Updated agent guidance so tool output reports do not echo raw internal Renium JSON fields like `verified: true` to users.

## 0.6.8 - 2026-11-29

### Improvements

- `rbx cmp --values` decodes structured binary properties instead of printing base64: `Terrain.SmoothGrid` reports chunk counts, stud bounds and added/removed/changed chunk diffs; `Terrain.MaterialColors` lists custom colors and only changed materials; `PhysicsService.CollisionGroups` lists group names, non-collidable pairs and pair diffs; other `BinaryString` and `SharedString` values decode printable UTF-8 text or report byte size, magic format and short SHA-256.
- `rbx inp` adds `wait-for <GuiPath> [timeoutMs]` (alias `wf`, default 5 s, up to 60 s) to proceed the moment a GUI element becomes visible instead of padding UI sequences with fixed waits.
- `rbx sg --body` prints full enclosing Luau functions past the 60-line `--fn` excerpt cutoff (up to `--limit` lines, default 200).
- `rbx oc --wait` (`--wait-timeout`) polls async Open Cloud operations (`oc asset create`/`update`, `oc luau run`/`run-version`/`task` with logs, and v2 long-running operations) until completion.
- `rbx co --all` reads the play server and every connected play client console in one call, and `rbx play -x --errors` (or `--stop-after --errors`) captures server and client console errors right before stopping Play.
- `rbx play -s` and `rbx play -r` accept `--device <NAME>` (plus `--orientation` and `--scaling`, or `--device off` to clear) to configure Studio device simulation before starting Play in one command.

## 0.6.7 - 2026-11-29

### Improvements

- `rbx init` registers the `rbx` MCP server for Antigravity and T3 Code in addition to Claude Code, Cursor, Codex and OpenCode.
- `rbx` MCP batches accept a top-level `place` field that applies to every step, and when a batch fails mid-way after starting Play or a screen recording it stops the session or recording automatically.
- `rbx inp` and `rbx se` lift trailing `--place`, `-w`, `-P` and `--project` flags instead of treating them as input actions or replacement text, `rbx sg` accepts `-B`/`-A` context lines and multiple `--in` matches, `rbx sc` accepts an optional positional output path, and `rbx play -s`/`-r` allows `--result` or `--client-result` without `--until`.
- Studio commands wait up to 30 seconds automatically when Studio is already starting, `rbx l --collect` falls back to the client when the server runner is unavailable, `rbx q` suggests `rbx f`, `rbx tr` and `rbx in` for `.renium` files or service names, and screenshot output creates missing parent directories.

### Bug fixes

- Live Sync skips the plugin acknowledgment call when every pulled service is preserved by a blocked local edit, instead of calling `getStudioChangeState` with an empty service list.
- `rbx cmp --values` caps large `BinaryString` and string payloads so diffs stay readable instead of dumping raw blobs.
- Multi-place experience roots resolve `try_resolve_project_path` cleanly when `--place` is passed without breaking ambiguity handling when it is omitted.

## 0.6.6 - 2026-11-29

### Bug fixes

- On Windows ARM64, Studio callback site verification unwinds frames through `.pdata` metadata instead of frame-pointer backtraces, which skipped optimized leaf callers.
- On Windows, the audio capture helper compiles with asynchronous SEH (`/EHa`), guards stream-format probing and ring buffer copies against faults, and rejects execute-only pages when probing memory.
- Single-store script updates stay on the caller thread instead of dispatching one-element parallel batches, keeping store read accounting deterministic.

## 0.6.5 - 2026-11-28

### Improvements

- A push of one small change is faster on a large place: `rbx ps` after one imported script, a batch of two edits, or one moved or removed instance no longer compares the whole service. On the 202,000-instance place it takes 0.4 to 0.5 s for one imported script where it took 2.2 to 2.4 s, 1.4 to 1.6 s for a batch of two where it took 2.6 to 3.0 s, 1.2 to 1.3 s for one moved instance where it took 2.6 to 2.8 s, 1.7 s for one moved to another service where it took 3.1 to 3.7 s, and 1.3 to 1.4 s for one removed where it took 2.5 to 2.9 s.
- A mass push that Studio does not take in full, the push that corrects it and its rollback are faster and lighter. On that place a push whose check finds a mismatch, the push after the value is put right and the rollback take 2.8 to 3.1 s where they took 5.1 to 7.2 s, and hold 0.9 GB where they held up to 1.6 GB.
- Projects with linked files stay under 2 GB and answer faster on a large place. On the 202,000-instance place `rbx lk` answers in 0.1 to 0.2 s where it took 2.7 to 2.9 s and 3.7 GB, a push of an edited linked file takes 0.3 s at 0.5 GB where it took 6.1 s at 2.7 GB, and `rbx lon` with a link starts in 2.9 s at 1.1 GB where it took 7.5 s at 2.7 GB. When the file and Studio both changed while Live Sync was off it starts in 4.5 to 4.7 s at 1.2 GB where it took 19 s at 3.4 GB.
- A push of a terrain edit writes only the voxel chunks that changed and no longer clears and rewrites the whole terrain. On the 202,000-instance place a painted, filled or cleared region pushes in 0.7 to 0.8 s where it took 3.3 to 3.7 s, a terrain edit beside a mass edit in 1.6 to 1.7 s where it took 3.9 to 4.2 s, and the pull right after takes 0.1 s where it took 1.2 to 1.9 s.
- On a large place Renium's background process stays under 2 GB of memory in every pull and push. Measured on a place of 202,000 instances: a push of the whole project used 2.7 GB and the check that follows it 3.8 GB, and they now use 1.7 GB and 1.8 GB; a pull of one changed property used 1.7 GB and now uses 1.5 GB; the first pull of the place used 1.5 GB and now uses 1.3 GB. A pull or a push reads the instances that differ instead of every instance of a store, and a store pushed whole goes to Studio from its file and is checked a few thousand instances at a time.
- `rbx fps unlock` keeps a Studio window at its focused frame rate while it is unfocused or covered (Windows). Studio renders one frame in four in a window that is not the active one. With that hold removed, a Studio that never had focus went from 60 FPS to 202 in Edit, 237 in Play solo and 190 in the player window of a local server test, which is what its frame times of 4.2 to 5.3 ms allow under Studio's cap of 240. `rbx fps default` puts the hold back, `--global` keeps the mode for every Studio window and Play process as the user setting `studioFpsMode` (**Renium: Studio FPS Mode** in the editor), and no Studio file is changed.
- `rbx inp` holds a mouse button and drags. A press and its release sent in one frame held nothing in the game, and of several moves only the last arrived, so a slider never moved. Pointer events now reach the game a frame apart: `down` holds the button until `up`, in a later call too (the result lists `heldButtons`), and every `move` between them arrives as its own event. `drag FROM TO [MS]` presses at a GUI path or point, moves every frame for the duration (300 ms by default) and releases at the end; `right-drag` uses the right button. Under phone emulation the same actions arrive as touches. A button that a person holds in the window is named in the error, where the engine said "duplicate button state".
- `rbx iu FILE` uploads a local image as an asset without an API key. When no key is set or stored, the upload goes under the login of the open Studio (Windows), through Studio's own request path; `--login` asks for that route when a key is stored too. A request that names a key, a token or `--open-cloud` never goes under the login.
- `rbx ro` and `rbx so` open a published place by its id: `rbx ro PLACE_ID`, or `rbx ro UNIVERSE_ID:PLACE_ID`. A Studio that has the place open, or is still starting on it, is reused. `rbx ro --check` names what would open without opening it, and a place another task holds is refused. When a place's universe is not yet known locally, Renium asks Roblox for it and remembers the answer for later calls.
- A recording of a Studio window that stands behind other windows keeps its frame rate on Windows: a recording asked for at 60 FPS came out at 55 to 58 FPS in Edit and in Play with the window unfocused. The window's own rendering is captured on one thread and encoded on another. A capture that returns a blank or frozen picture falls back to the earlier route and says so (`captureFallback`).
- A recording carries the sound of the window it records (Windows). `rbx rs` writes the game and UI sound of the recorded Studio or Play client into the same MP4 (AAC, 48 kHz stereo), in sync with the picture and at the game's own level, whatever the Windows volume mixer says. It does so while `rbx audio auto` or `rbx audio mute` keeps Studio silent: the speakers stay silent and the clip has the sound. `--no-audio` records the picture only. `rbx re` returns `audio`, and `audioError` when sound was asked for and was not captured cleanly; the video is saved either way.
- `rbx inp` plays a gamepad on a Play client (Windows). Gamepad buttons go through the key actions (`key ButtonA`, `kd DPadUp`, `hold ButtonR1 500`), `stick L|R X,Y` sets a thumbstick and `trigger L2|R2 VALUE` an analog trigger. A virtual controller connects on the first gamepad action, in the first free slot (Gamepad1 unless a real controller holds it), and the game sees it as a real one: `UserInputService:GetGamepadState`, the last input type, and menu navigation with the D-pad, the stick and A. The result names the slot and what is held; the controller disconnects when Play ends.
- `rbx inp` does not buy by accident. A mouse press where a Roblox prompt button stands fails and names the press that takes it. A button that buys is pressed only in Studio, on a dialog that says the purchase is a test, and `dismiss` answers a dialog by its own close button.
- `rbx cmp --full` holds one place at a time: it reads the first place for a digest of each instance, lets it go before it reads the second, and reads again only the instances that differ. It lists differences with the services in name order and pairs same-named instances by exact content.
- Pulls are faster on a large place. On that place a pull that finds nothing changed takes 2.0 s where it took 2.6 s, a pull of one changed property 3.3 s where it took 4.0 s, and the pull after a push of the whole project 3.4 s where it took 4.7 s.
- A push of a whole project into an empty place is faster. On the 202,000-instance place it answers in 7.0 s where it took 8.1 to 8.4 s. A 20,000-instance cut of that place answers in 1.5 to 1.6 s and its files are settled 0.8 to 0.9 s later, where the two took 1.9 s and 1.5 s. The background process peaks at 1.3 GB during the big push, as before.
- A pull after Studio added, removed, renamed or moved an instance is faster, and so are saving and the settle after a push. On the 202,000-instance place such a pull takes 1.3 to 2.0 s where it took 2.3 s, `rbx sx --save` saves in 2.1 s where it took 5.7 s, and the files are settled 2.7 to 3.3 s after a push of the whole project, where the first settle of a session took 7 to 8 s.
- A push that changes one value on many instances and also adds, removes, renames or moves a few no longer imports the whole service again. On the 202,000-instance place it takes 3.4 to 3.9 s where it took 11.0 to 11.8 s. `rbx lon` starts in 2.4 s where it took 3.6 s, and a pull right after `rbx ba` or a move to another service takes 2.8 s where it took 3.0 to 3.2 s.
- The background process gives a command's memory back to the system when the command ends. It held that memory for two seconds, so commands sent one after another stacked their memory on each other.
- When the files and Studio both edited one script while Live Sync was off, the two are merged line by line: edits to different lines are both kept. Where both changed the same lines the script is a conflict, or the lines of the preferred side stand when a side is preferred and the rest still merges.
- Every sync conflict has an id and carries the last synced value and the values of both sides, or both diffs for a script. `rbx lon --resolve ID=studio|editor` decides one conflict and `--prefer` decides all of them, so an agent can settle each conflict from what it reads.
- Store files are about a sixth smaller: they are compressed harder in the same time. Older versions read them.
- A push answers once Studio holds the change and Renium has checked it; the files are brought up to date right after the answer. A command sent in that moment waits for it, and a step that was interrupted is finished by the next command.
- A push that would fall back to writing protected fields one at a time stops before it changes Studio and says how many fields, which ones and how long they would take; the same `rbx ps` with `--slow-import` allows it for that push.
- With the trace log on, the background process prints where the time of each command went as a tree of its timed steps, and with a memory-counting build how much memory each step held.
- A queue of commands in one `rbx` tool call (`steps`) goes on after a failed search or read (`sg`, `ss`, `sr`, `tr`, `in`, `f`, `bg`, `q`, `co`, `ui` and the like), which leaves nothing behind for the steps after it; in measured agent runs most steps lost behind a failure were other reads behind a mistyped name. Any other failed step still stops the queue, and the answer now ends with `step N failed; the K after it did not run`. The agent guide tells agents to queue an edit with its whole test in one call.
- A click in `rbx inp` that follows another action waits up to 2 seconds for its target to exist, show and be uncovered, asking again every 150 ms, so a panel that the click before it opens needs no `wait` in between. A target that does not appear fails as before, with what can be clicked instead. The first action of a call does not wait, and neither does a click while a key or button is held.
- `rbx inp -p 1 --shot FILE` and `rbx inp -p 1 --result 'LUAU'` work without actions, to look at a client without touching it. They failed with "required arguments were not provided".
- A path that ends in `Spawn3` is read as the third of several siblings named `Spawn` when nothing is named `Spawn3` itself, and says so; the tree prints such siblings as `Spawn[1-10]`, which agents read as ten names. `rbx in` on a name that several siblings share shows the first and names the others (`Spawn[2]` to `Spawn[10]`) where it failed as ambiguous.
- `rbx sg --in WORD` with a word that is no path and no script's name searches every script whose path holds the word (`--in Honk`: HonkHandler, HonkClient, HonkConfig). `rbx sr` finds a script given by the end of its path (`DataHandler.server.luau`, `Touch/init.luau`) when one script path ends that way.
- `rbx in`, `rbx tr`, `rbx f` and `rbx bg` leave out of a text read what nobody reads by default: values the engine computes on load (`MeshSize`, `VertexCount`, the `Unscaled...` mass numbers, `UniqueId`, `HistoryId`) and values that are only a binary payload. A MeshPart that printed 14 lines with `-F props` prints 6. A field still shows when it is named (`-F MeshSize`, `rbx bg TARGET MeshSize`) or with `-o full -F props`; JSON output is unchanged.
- A read that cannot give what was asked gives the next best thing and says so. `rbx sr FILE --fn NAME` with a name no function has prints the script's outline under the line that names the nearest functions. `rbx in TARGET --depth N` runs `rbx tr` with that depth. A Luau error "X is not a valid member of Y" from `rbx l` or `rbx lc` comes with the nearest names the saved place has at Y, or says that X is in the saved place and missing only in this session. Commands that change something still refuse and name the closest match.
- A wait that runs out (`rbx wait`, `rbx play --until`, `--client-until`) says which part of its condition does not hold and on what value: "`h.Map.Name == 'Skid Pad'` does not hold: `h.Map.Name` is Baseplate". The condition is taken apart at its `and`s, and the first part that is false, nil or an error is named, with the left side of a comparison read out. The read that used to follow a timed-out wait comes with it.
- The default time limit of `rbx l` and `rbx lc` also covers `WaitForChild(name, N)` timeouts and loops bounded by a clock (`os.clock() - started < 40`), as it did `task.wait(N)`. A chunk that runs out of time inside an event's `:Wait()` is told that an event fired before the chunk ran is missed, and to connect first.
- `rbx l` and `rbx lc` print returned values in fewer tokens in text mode: numbers to 3 decimals (3 significant digits below 1; a value just off a whole number keeps the difference, so `5.0001` does not print as `5`), `Vector3(1.235, 2, 3.5)`, `CFrame(x, y, z, rot rx, ry, rz)`, `RGB(163, 162, 165)`, `Enum.Material.Wood` and `Workspace.Lobby.Door (Part)` in place of `_type` objects. A run that returns one value prints a list of records as one header line and a row per record, a list of strings as lines, and a JSON table returned inside a string as the table. A 40-part listing that took 3,300 tokens takes 1,000, less than text formatted by hand. Text the code builds prints as it is. `play --result`, `wait --result` and `--collect` print the same short values; `--output-mode json` keeps exact values.
- `rbx l -a VALUE` and `rbx lc -a VALUE` pass values to the code as `...` (JSON, or any other text as a string; repeat for more), so a probe kept in a file runs with new values without being sent again: `rbx l -f probe.luau -a "Car 2" -a 5`.
- A Luau result longer than 12,000 characters is cut on a line end and kept whole in a file under `.renium/cache/` that the cut line names (the newest eight are kept); notes and hints follow the cut. The limit was 100,000 characters with nothing kept. `-o FILE` writes a result to a file and prints one line about it. A collected runner past the limit prints its state in lines.
- The Play recipe in the agent guide waits on the state the check reads instead of on elapsed game time. In measured agent runs a copied `workspace.DistributedGameTime > 10` added 3 to 25 seconds to a Play start that was ready after 5.
- The agent guide says that a user who asks to sync or start sync means Live Sync (`rbx lon`), what Live Sync moves in each direction, and to start in verify mode on a just-opened place whose files the agent cannot account for. The sync guide says what `rbx lon` does in a new or partly pulled folder and that a preference does not hold back a file-side difference.
- A `hint:` line now and then tells a caller what costs it tokens: a chunk sent whole for the third time with only its strings and numbers changed (keep it in a file, send the values), and runs whose own text is full of unrounded numbers (return the values). In measured agent sessions half of all Luau tokens were such resent chunks.
- The update check, the installers, the bug report link, the project schema URLs and the documentation point at `Superwheat/renium`, where the repository is again.
- Recordings on Windows are encoded by the system's H.264 encoder (the graphics card's when it has one), and hold the frame rate asked for at full window size: a 2560x1350 Studio window recorded at 60 FPS came out at 60.1 FPS with 59 to 61 frames in every second, where the built-in encoder reached 19 to 40. The built-in encoder remains the fallback and the answer names the one used (`encoder`). When the recorded Studio was in the background and not unlocked, the answer says so and names `rbx fps unlock`, because such a window renders one frame in four. A recording's colors are now tagged as BT.601, which is what they are; they were tagged BT.709 full range, so players showed them slightly off.
- A pull right after a push that added an instance at a service root or moved one to another service takes 1.7 to 1.9 seconds on a 202,000-instance place, where it took 2.6 to 3.0, and peaks at 1.3 to 1.4 GB instead of 1.5: the push now reads back and verifies only what it added.
- Starting Live Sync is faster and keeps its change observation ready across stop and restart. On the 202,000-instance place `rbx lon` starts in 0.5 s where it took 1.1 s when nothing changed, 0.9 s where it took 1.4 s after a Studio edit, 1.2 to 1.3 s where it took 1.7 s after a file edit, and 0.5 to 0.6 s at 0.7 GB where it took 3.1 s at 1.1 GB on a project with read-only links. Stopping Live Sync (`rbx lof`) takes 0.1 s where it took 0.2 s, and a pull right after it takes 0.1 s at 0.4 GB where it took 1.7 to 2.1 s at 0.9 GB.
- On Windows, Studio opened in the background maximizes immediately when Studio requests a maximized window instead of waiting for the place title to settle, still without taking focus.

### Bug fixes

- A pull after `rbx lkp` or `rbx lk` on a package changes nothing. The two commands kept the text of a read-only package script inside the store where a pull keeps it in a read-only `.luau` file, and `rbx lk` gave an updated package copy new ids, so the next pull rewrote the store and the script files.
- A push of a linked file that was edited, renamed, moved or removed reaches Studio, and the pull after it changes nothing. The push of an edited linked file ended with an error, a renamed or removed linked file was not renamed or removed in Studio, and the next pull rewrote the store of the service.
- A push that puts painted or filled terrain back to what it was restores it in Studio, and a push after an undo in Studio leaves the terrain exactly as the files have it. Both left the terrain differing from the files.
- A pull no longer rewrites a script only to change its line endings. A linked script kept with CRLF line endings was written back with LF by the pull after a Live Sync start, which showed as a changed file.
- On Windows a file can be saved while Renium copies the project in the background during a pull or after a push. The save failed with "The process cannot access the file because it is being used by another process" when it landed on the file being copied.
- A push of a whole project into an empty place leaves the files as a pull of that place writes them. The settle after the push added `TexturePackContent` to every SurfaceAppearance and Decal in the files (9,926 instances of a 202,000-instance place) and dropped the `MaxPlayers` and `PreferredPlayers` the files stated; in about four of ten such pushes it failed instead, and the next push and pull took 2 s each to repair it.
- The `.renium/.gitignore` that Renium writes also lists `reconcile/`, `import-settlement/`, `store-migration/`, `reports/`, `import-base.json`, `map-cache.json` and `studio-target.json`. They are one machine's own sync state, and `git add -A` in a project committed them. An existing project gets the lines the next time `rbx so`, `ro` or `sx` opens or closes its place, or Live Sync starts; files Git already tracks stay tracked until `git rm --cached` removes them.
- On Windows the user-wide settings (`rbx cfg --scope user`, the mode of `rbx audio --global`) are kept in `.renium\config.json` under the user profile and no longer under AppData. A packaged app can give its processes a private copy of AppData, and a setting an agent saved from inside one never reached Studio audio: every `--global` audio command answered "did not acknowledge the setting". The first save moves the old file; reading the settings moves nothing. An older Renium still in use reads its defaults after that, and one `--global` audio command can time out once right after the update.
- `-w SECONDS` waits for a Studio connection as long as asked, up to ten minutes. The wait was cut to 30 seconds whatever `-w` said, so a Studio still opening a large place could not be waited for.
- A place that did not open because the PC was offline is reported as that. Studio asks for the place once, logs no failure and stays at its start page; the answer said the Studio had not connected yet.
- A push no longer treats a store as changed when it differs from Studio only in the player capacity, which Roblox takes from Game Settings and no push writes. Such a push answers `unchanged`.
- A push runs as usual, with a notice, when an earlier push's result could no longer be written to the files because Studio had moved on. It failed until the next pull.
- A script both sides edited no longer comes out with a line written twice or a repeated line missing when each side moved the same line to another place. Such a script is a conflict.
- A pull right after a push no longer rewrites a store that holds a value that is not a number (NaN) inside a vector or a CFrame. Studio's capture and the files wrote that value in two forms.
- In a project whose `tree` maps folders (`"$path": "src/shared"`), `rbx ps FILE` no longer takes instances out of a store that a pull had just written. The push reused a copy of the project made before the pull and wrote that copy's store back over `instances/SERVICE.renium`, so a folder built in Studio and pulled was gone from the files after a push of one unchanged script, with no message. The copy now notices every source that changed on disk since it was made.
- In such a project, `rbx ps FOLDER` pushes the instance the folder maps to and what it holds. It pushed the whole service around it, which removed instances that existed only in Studio anywhere in that service.
- `rbx ps PATH` with a path that does not exist and that no script goes by fails with "is not a file or a folder, and no script goes by that name; nothing was pushed". In a project that maps folders, a mistyped path pushed the whole service it pointed into and removed instances that existed only in Studio; elsewhere it answered `unchanged`. A deleted script is still pushed by its file name.
- In a project that maps folders, `rbx ps FILE` with a `.meta.json` pushes the instance that file describes and nothing around it, and a file that makes no instance (a text file, an ignored file) pushes nothing. The source of a sync rule (a `.model.json` and the like) pushes the instance it makes in full: what Studio holds below that instance and the file no longer makes is removed, and nothing outside it is touched. All three pushed the whole service.
- The Renium note in an agent's global instruction file (`~/.claude/CLAUDE.md`, `~/.codex/AGENTS.md` and the like) names the installed version again after an update. Only `rbx setup` wrote it, so after `rbx update` it kept the old number ("Renium 0.6.2 is installed" on 0.6.4) and agents quoted that in their reports. The next `rbx` command now brings an older note up to the running version.
- Studio no longer shows "user_Renium.rbxm is not responding" while a push is prepared for review. Building the review listed a parent's children twice for every row, so a model with hundreds of same-named children (a rig's 850 welds) kept the plugin busy for half a minute. Each parent's children are now listed once per review, and the review pauses regularly while it is built. A store pulled in an earlier Studio session also no longer costs a pass over the whole service for every id Studio does not know. Measured on a 20,000-instance Workspace with 852 welds under one model: 29 seconds before, 0.7 after.
- A push that sent only values Studio already held answers `unchanged` in place of `verified: false` with nothing to explain it.
- The rows of a held push no longer print the service twice (`Workspace.Workspace.Lobby`), and an instance sent whole reads `upsert PATH Class` in place of `+ PATH Class`, which looked like an instance Studio did not have.
- A push no longer fails with "Studio did not retain pushed project changes ... (WeldConstraint.State was not retained (expected 1, Studio has <absent>))" after it applied in full. The check after a push now leaves out the values the engine owns, such as a weld's `State` and a collision group's numeric id, which a store can carry (a link package, an imported place) and no read-back from Studio returns.
- `rbx setup` and `rbx setup --repair` no longer fail with "The Studio plugin version X does not match Renium Y" when the `Renium.rbxm` beside the executable is from another release. That file is skipped and the plugin of the running release is downloaded; a setup into the default Plugins folder also replaces the file beside the executable with the download.
- `rbx pi` into a project that already holds the place keeps the id of every instance that is still there, also one that was only renamed. When the place had changed in more than one spot, the import numbered the store anew, and whatever stored an id (a link's lock, a reference by id) then named another instance. An instance that is new in the place file gets a number above every number the store holds.
- `rbx lk` no longer writes a package over the wrong instance when the id its lock holds for a target stands on another instance. Before, such a lock made `rbx lk` replace an unrelated instance without an error, or fail with "targets ... overlap". It now follows the id to a renamed or moved target only when that instance is of the package's root class, has one of the package root's children and is not part of another target; while something still stands at the manifest path, the target is whichever of the two holds the package's content, and when neither does `rbx lk` warns and writes nothing for that target. `rbx lk --force-target` applies to the instance at the named path whatever the lock's id says. A target detached with `rbx lkb` is no longer attached again when its instance is renamed, a deleted target's id is dropped from the lock, and `rbx lkb --remove` removes the target's lock state also when its link keeps other targets.
- When both sides changed while Live Sync was off, a script that one side renamed or moved while the other edited its text keeps both changes: the edited text at the new place. The same holds when the move came from above (a renamed or moved folder) or from a first or last child, which turns `Name.luau` into `Name/init.luau` and back. Before, the sync stopped on a conflict at the old path, `rbx lon --prefer studio` or `--prefer editor` then dropped the text edit without a word, and some combinations of moves left the script with no source file and no conflict. A new script under the name the renamed one had keeps its own text. When both sides did edit the text, the conflict names the path the files hold the script at.
- A sync that stopped after it wrote one side (the files but not Studio, or Studio but not the files) picks up where it left off. Its next run reported the scripts it had already moved as changed on both sides.
- A push that changes Lighting's time of day while it imports instances no longer fails with "Studio changed Lighting while native import was staged: Lighting (ClockTime; live)". Studio keeps `ClockTime` and `TimeOfDay` as one value and reports the one as changed when the other is written, which the push took for an edit made in Studio.
- `rbx ps` of a service whose store `rbx pi` made no longer fails with "Studio did not retain pushed project changes: instances\Lighting.renium (Lighting.Outlines was not retained (expected false, Studio has <absent>))". A saved place carries deprecated and hidden service fields (`Lighting.Outlines`, `StarterGui.ResetPlayerGuiOnSpawn`, `Workspace.Wind`) that a push leaves alone and Studio's record of the service never holds; the check after the push asked for them anyway.
- Live Sync no longer stops with "Studio did not retain reconciled paths: FILE" after a script file gained only a final line break. A push left that edit out as no change, and the next full sync (after Studio reopened, or `rbx lon`) found the file and Studio different.
- On Windows, `rbx so` and `rbx ro` no longer wait until they time out behind Studio's "Low System Resources" notice. Studio holds a window back with it when memory is short; Renium now answers it with Continue, as it answers the Auto-Recovery notice.
- On Windows, Studio's "Lighting Technology Migration" and other startup notices are still closed when Studio is busy loading a large place or connected to a named daemon: the watcher now waits up to 5 seconds per button press with retries instead of giving up after 1 second, and watches each launched or connected Studio process directly.
- On Windows, the background process and every Studio that Renium starts now run on the visible desktop (`WinSta0\Default`) even when `rbx` is called from a hidden desktop.
- On Windows, `rbx rs -p N` and `rbx inp` work on a Play client while device emulation is on, under both fit-to-window and actual-size scaling on desktop and phone presets. When an actual-size emulated viewport is larger than Studio's scroll pane, the recording and screenshot clip to the visible game pane instead of overflowing into surrounding Studio panels.
- `rbx ps` of a whole project into an empty place passes. It failed one error behind the other: "Studio did not retain native supplemental properties: Workspace.WorldPivot" (Studio computes the pivot from what Workspace holds), then "Terrain changed outside this sync transaction" (Studio rebuilds Terrain's collision cache after the voxels load). After such a push the files take the identities Studio gave the imported instances, so a second `rbx ps` answers `unchanged` and `rbx pl` changes no file. A file saved while Studio is read back stays as saved.
- A texture pack, a union's mesh, a shirt or pants template stored under its old property name and the same link under the new `...Content` name are one value. The check after a push took the two spellings for a difference.
- A store keeps its bytes when nothing in it changed. A font, a color sequence or a number sequence was written in one layout by a pull or an import and in another by an edit of the same store, so a store flipped between the two; both now write the one an edit wrote. A store an older version wrote reads as before and takes the new layout the next time it is written.
- A reference written with `referent` or `ref` in place of an id no longer makes every command that writes its store fail with "Missing binary string id".
- `rbx ba` with an add that carries `Name` or `Parent` among its `props` fails with an error that names the instance and the field. The value was stored and then dropped by the next read without a word; the name and the parent of an added instance are its own fields.
- While a Studio is open on Windows, the background process no longer receives every window move and cursor move on the desktop. Its watcher for Studio's auto-recovery dialog listened to a range of window events that included them; it now listens for shown and renamed windows only.
- The shield that keeps the real mouse and keyboard out of Studio during `rbx inp` handles each input event when it arrives. Its thread slept 10 ms between rounds, which delayed every mouse and keyboard event on the PC by up to that long while a shield was up.
- With `rbx audio --global` on, the background worker writes its status file when something changes, when a command asks, and every five seconds. It rewrote the file twice a second for as long as it ran.
- `rbx co --level warning` lists warnings. The level was compared with `warn` exactly, so `warning` matched nothing and the answer was an empty console. A level that does not exist is refused.
- A push of the whole project no longer fails its check on a Shirt or Pants whose template is stored under the older property name alone; the template is written under both names.
- `rbx iu` with several local images checks every file before the first upload, tries every file, and reports each uploaded asset and each refusal with its reason. Under Studio login (`--login`, Windows), uploads now send uncompressed multipart bodies so compressible PNGs are no longer refused with HTTP 400, and refusals return Roblox's full error response body instead of only the HTTP status line.
- A push of the whole project no longer writes each script it holds in memory to disk and reads it straight back.
- `rbx inp` refuses a click or press on a disabled button (`Interactable` false) at once and says the button is disabled, as a purchase sheet's Buy button is while it fills. Such a press failed after a second with "Expected one Activated and MouseButton1Click event, got 0 and 0".

## 0.6.4 - 2026-11-15

### Bug fixes

- A crafted `.renium` file of a few kilobytes could make any command that reads it (`rbx tr`, a push, `git diff` through the text view, the extension) reserve tens of gigabytes of memory, or decode into gigabytes of values and string copies. A count in a store now reserves only what the file can hold, a property group holds one value per instance, and a store may decode into about 1 GB of memory plus 256 bytes per byte of its file; real stores of 8 MB decode to a few hundred megabytes.
- A store that carried `Parent` as a property could move an instance out of the synced services when that property was pushed, into CoreGui for example, where it draws over Studio and no pull sees it. A store's `Name`, `ClassName` and `Parent` properties are ignored (the instance record holds its name, class and parent), `rbx bs --scope property` refuses those three names, and the plugin refuses a pushed `Parent` value.
- Control characters and text-direction overrides in project data no longer reach the terminal: `rbx v` and `rbx vct` (the text view Git uses for `.renium` diffs) always print them escaped (`\u{1b}`, `\u{a}`), and every other command escapes them when its output goes to a terminal; output to a pipe or a file keeps its bytes. They were printed raw, so an instance name could send escape sequences to the terminal or forge lines of a diff.
- A file in `instances` whose name is no instance name, such as `...renium`, is not read as a store. Its stem `..` was taken as a service, which pointed that service's scripts at the folder above the sources and crashed `rbx xp`.
- Package tooltips in the extension show package and instance names as text; Markdown in a name was rendered.

## 0.6.3 - 2026-11-14

### Improvements

- `rbx lc -f FILE [PLAYER]` runs a Luau file on a play client, as `rbx l -f FILE` does for the server and Edit. `lc` used to take `--file` for the code itself and then refuse the player.
- `rbx ck` with no paths checks every script of the project (its source folder, the paths its tree names and its mounts) when the project is not in a git repository, and says so in `note`. It used to stop with "is not in a git repository".
- `rbx so` with no file opens the place file that `--place` or `RENIUM_PLACE` names.

### Bug fixes

- `--place` (and `RENIUM_PLACE`) given as a relative path to a place file, such as `--place ..\Place.rbxl`, selects the Studio that has that file open. Only a full path or a bare file name matched before, so `rbx so ..\Place.rbxl --place ..\Place.rbxl` opened the place and the next command answered "no connected Studio matches this project". `rbx cfg set place` stores such a path in full, so it means the same file in every folder.
- `rbx so FILE` and `rbx ro FILE` open, report and remember the place by its full path without `.`, `..` or Windows short names (`SUPERW~1`). `rbx ro .\Place.rbxl` read the file from the project folder instead of the current one and remembered a path that later commands could not match.
- `rbx docs --serve` keeps serving when a visitor drops its connection or sends nothing; one reset connection used to end the server.
- The first command on a service without a store (`rbx ba`, `bs`, `tr`, `in`, a batch) pulls that service from Studio. That pull now keeps the script files under the service that Studio has no script for. It used to delete them, so a script file written before its `rbx ba ... --push` was lost and the new script arrived in Studio with an empty Source while the command reported `verified: true`. The command says how many files it kept. A file Studio does have a script for is replaced by Studio's copy as before, and so is every file in an explicit `rbx pl`.

## 0.6.2 - 2026-11-12

### Improvements

- On macOS, `rbx so`, `rbx ro`, `rbx status` and every command that finds no Studio name the system prompt that keeps Studio from opening its place: macOS asks whether RobloxStudio may access the Documents folder, and asks again after each Studio update. `rbx so` stops waiting about 20 seconds after Studio asked for its place and says that only the user can answer the prompt, where it used to wait two minutes and report a Studio that "has not connected yet"; `rbx status` says so at once.

### Bug fixes

- A place or model written as `.rbxlx` or `.rbxmx` (`rbx bep --format rbxlx`, `rbx bem -o model.rbxmx`) opens in Studio with its meshes, textures, images and sounds. Their asset ids were written under `<url>`, which Studio reads as empty for properties such as `MeshContent`, so every MeshPart showed as a block and every image was blank; they are written under `<uri>` now. Files in the binary formats (`.rbxl`, `.rbxm`) were not affected, and Renium reads the files it wrote before.

## 0.6.1 - 2026-11-11

### New

- `rbx se FILE OLD NEW [OLD NEW ...] [-f FILE OLD NEW ...]` replaces text in script files, checks their syntax and pushes them in one call. Nothing is written unless every replacement applies and every file parses; `--all` replaces every occurrence, `--no-push` only writes. A replacement that does not apply says which pair and file and prints the closest place with its line numbers and the file's exact text; one that matches several places lists their lines. With Live Sync running `se` leaves delivery to it and says so; with no Studio connected it writes the files and reports that they were not pushed.
- `rbx se FILE --new` creates a script from source on stdin with its store entry, checks it and pushes it.
- `rbx play --client-until 'LUAU'` waits until an expression is true on client 1 (after `--until` when both are given), bounded by `-t`, and reports `clientUntil` and `clientUntilSeconds`. `--result` and `--client-result` accept it as their wait.
- A script goes by its name alone where one script has it: `rbx sr DataHandler:690-760`, `rbx sg X --in DataHandler`, `rbx se HonkHandler OLD NEW`, `rbx ck HonkHandler`, `rbx ps HonkHandler` (an `init` file by its folder's name). A name several scripts share is refused with their paths.

### Improvements

- During Play, what an `rbx l` or `rbx lc` chunk connects or schedules (`:Connect`, `task.delay`, `task.spawn`) stays alive for 120 s after the chunk returns, so one call can arm a listener and a later call read what it counted. Edit runs and failed runs still end with the chunk; `--detach` remains for samplers. A Studio that still runs an older plugin reports `listeners: ended with the chunk` until it is restarted.
- `rbx inp` verifies every click on a GUI path, also in a list with `text`, `key`, scroll or coordinates: the element is scrolled into view when its turn comes, a hidden or covered one is refused, a button must fire `Activated` once and a text box must take focus. Before, one other action in the list sent every click as a coordinate resolved up front, so a scrolled-out target was missed and the call still reported ok with `verifiedClicks: 0`.
- An `rbx inp` list stops at the first click that fails and says where: `Action 3 of 5 (click Main.Shop.Redeem) failed; actions 1-2 ran, actions 4-5 did not: ...`.
- A click or press on a hidden or covered element lists what takes a click now, nearest first: `... Main.HUD has Visible=false. Clickable now: Main.DailyRewards.Header.Exit, ...` (up to 12 paths), so the retry needs no `rbx ui` call.
- `rbx inp click` on a text box or a plain GUI element works on its own; it used to fail with "The expected GuiButton is no longer available". `textObserved: false` reports text typed after a click on a text box that did not arrive. In a list that holds other actions too, a button that fires no event on the press (it opens a prompt or replaces itself) is counted in `unconfirmedClicks` and the list goes on.
- A move, press, release or scroll in an `rbx inp` list that names a GUI path reads its point when its turn comes, so a target that an earlier click of the list opened is found.
- `rbx play --result` and `--client-result`, and `rbx wait --result`, may run for what the waits left of `-t` (at least 10 s, at most 120) instead of stopping at 10 s; a timeout names `-t` on the play command.
- `rbx play -s` while a session is running says so: `alreadyRunning: true` and a `startNote` that earlier state remains and `rbx play -r` starts fresh. A wait that fails under `--stop-after` reports `stopped: false`: the session stays up for a look.
- Two Luau hints: an Edit `rbx l` that requires a `:Clone()` of a module and then indexes nil is told the clone has no Parent; a failed `--result` or `--client-result` chunk says the session is still running and which command reruns it.
- `rbx ss` prints each script as `path N lines` and `rbx sg -c` as `path COUNT/N lines`, so deciding whether a script is short enough to read whole needs no `wc -l`.
- `rbx sg` prints the hits inside a function under a `FIRST-LAST name` line (a hit on the function's own first line as `FIRST-LAST: text`), so the next read is `rbx sr FILE --fn NAME` or exactly that range.
- `rbx sr FILE` without lines prints a script of 120 lines or more as its outline, with a first line that says how to read a part; `--all` prints it whole. Shorter scripts and explicit ranges print as before, and each target of a call is decided on its own. `rbx sr FILE:A-B --outline` prints the outline and then the lines.
- `rbx sg TEXT --fn` prints a function longer than 60 lines as its matching lines with 3 lines around each, unless the function's own first line matches.
- `rbx sg` takes paths after the text (`rbx sg TEXT src/Folder`), `--not TEXT` (repeatable) to leave out matching lines and scripts whose path holds the text, and `--offset N` to read on after a limit. An `--in` word that is neither a path nor a script's name is an error, not `no matches`; a path that is not there still matches nothing. A literal query that holds `|` and matches nothing runs again as a regular expression, and the first line says so.
- `rbx bg SERVICE TARGET` without a property prints the instance's stored properties as `rbx in SERVICE TARGET -F props` does, and `rbx in ... --depth N` answers that `rbx tr` takes `--depth`.
- `rbx ps` checks the syntax of the script files named on its command line, by path or by name, before pushing, so no `rbx ck` step is needed first; `--no-check` pushes a script that holds text other than Luau.
- The `rbx` MCP tool marks itself to load with the session in clients that defer MCP tools behind a search, so an agent's first command needs no lookup turn; its folder argument is described as only for another project.
- The agent guide is ordered by the usual path of a script task: find, read the part, edit with `rbx se`, check in Play in one call.
- A wait that times out says to read the state its condition depends on before waiting again, instead of only to raise `-t`, and the agent guide says what `-t` to give a Play wait.
- `rbx status` answers at once when every running Studio is connected and none of them has the project's place open; it used to wait 8 s for a Studio that could not come. A wait that runs past its limit writes the step that held it to the daemon log.

## 0.6.0 - 2026-11-10

### New

- `rbx mcp` serves Renium to agents as one MCP tool, `rbx`, whose input is the argument list (or `steps`, several lists run in order until one fails, plus optional `stdin` and `cwd`), so a call needs no shell, quoting or Bash-or-PowerShell choice and returns the command's own output. `rbx mcp --install` registers it with the installed agents (Claude Code, Codex, Cursor, Windsurf, Gemini CLI, OpenCode), keeping a backup and every other setting of each config and skipping one that already has a `renium` entry; `--uninstall` removes it, and the Codex entry carries a 15-minute tool timeout so long play checks are not cut off. `rbx setup` registers it too and `rbx setup --uninstall` removes the registrations, and the agents' Renium note says the tool takes the same arguments as a list. The server answers a JSON-RPC batch with one array, exits when its client closes stdin even while a command runs, and on Windows a command does not outlive a killed server.
- Every `rbx` command refreshes `RENIUM/map.md`, a compact map of the project's stores (each service's instances two levels deep, sibling runs folded, the services without a store), and the agent guide points agents at it instead of an opening `rbx tr`. An experience gets one section per place, mapped stores included, for the project a command names with `-r`.
- `rbx init` writes a CLAUDE.md that imports the guide and the project map (`@RENIUM.md`, `@RENIUM/map.md`), so Claude Code has both in context before its first command instead of reading them each session; an existing CLAUDE.md with the read-me pointer is migrated on the next command, and the editor extension writes the same pointer.
- Scripts read by function: `rbx sr FILE --outline` lists a script's functions as `FIRST-LAST name(params)` lines, `rbx sr FILE --fn NAME` prints only the named functions, and `rbx sg TEXT --fn` prints each function that holds a match once instead of single lines, so understanding one function no longer means printing its whole script.
- `rbx sr` reads several targets in one call: each a script file or a script's instance path (`ServerScriptService.Main`), with lines as `FILE:A-B`, `FILE:A-` (to the end), `FILE:A` or `FILE:A-B,C-D`; more than one read prints each under a `== path A-B` line. An instance path used to fail with "cannot find the file".
- `rbx sg -E` reads the query as a regular expression, `rbx sg --in PATH` searches one folder or file under the project (repeat it for several) and `rbx sg -C N` adds N lines around each hit as `LINE- text`; `sg` prints 50 lines unless `--limit` says otherwise, `rbx ss` prints the script paths, and `rbx sr` prints `FIRST-LAST/TOTAL` before the source instead of repeating the path.
- `rbx sg -c` prints each script's path and its number of matching lines instead of the lines.
- `rbx ba` and `rbx bs` take `--push`, which sends the edited instance to the open Studio place right after the file write, scoped to that instance and without a review; `rbx bs` sets several properties in one call with repeated `-p NAME=JSON`. A property or attribute set pushes that instance alone, not its subtree; `bs -p Parent --push` moves the instance in the open place before the push, and `studioApplied` counts what was renamed and moved there. A `--push` reaches the named sibling among same-named ones when the store holds them in Studio's order; a pull restores that order.
- `rbx mv` and `rbx rn` take `--push` too, and `rbx ba --batch --push` pushes every created instance once per store. A pushed move reparents the same instance in the open place (reported as `reparented`) before the scoped push, instead of leaving a copy under the old parent. `mv --to-service --push` moves the instance in the open place and pushes it in its new service.
- `rbx cp -n NAME --push` names the copy and pushes it in the same call, with `studio` and `verified` in the result; a copy used to need `cp`, then `rn`, then a push.
- `rbx br --push` destroys the removed instances in the open place as one undo step, and `rbx br SERVICE [TARGET] --where QUERY` removes every instance under the target that matches a bulk-read query, up to 500 per call. `rbx br SERVICE TARGET [TARGET...]` removes several named instances in one call, `--push` reports `verified` when Studio destroyed every one of them, and `br -R --push` keeps the descendants in Studio, in the store's order.
- `rbx bs SERVICE [TARGET] --where QUERY -p NAME=JSON` sets properties on every instance under the target that matches a bulk-read query (`is:Class`, `tag:Name`, `Prop>0.5`, `or`), up to 500 per call; `--push` pushes the matches together and reads them back. All assignments apply together to the instances selected at the start, and nothing is written unless every one succeeds.
- `rbx rn SERVICE -i SCOPE --where QUERY --replace FROM TO` renames every instance under the scope that matches the query and has FROM in its name, as one store edit and one push, with `renamed`, `studio` and `verified` in the result. A call with a match inside a read-only link package is refused as a whole unless `--override-packages` is given.
- `rbx ps -s SERVICE` pushes a service's store file.
- A `--push` result carries `studio`: the live read-back of the edited instance (path, class, the properties and attributes just set), so an add, set, move or rename needs no separate read to confirm it.
- `rbx ba`, `rbx bs`, `rbx mv` and `rbx rn` with `--push` report `verified`: `true` when the live read-back in `studio` holds every pushed value at the instance's path and class, `false` when Studio kept a different value or has no such instance, and nothing when a value's live shape cannot be compared.
- A `--push` on `ba`, `bs`, `mv` or `rn` sends the pushed scripts' files with the store, so a new script created under a folder or under StarterPlayerScripts arrives in Studio with its text instead of an empty Source.
- `--push` on `rbx ba` and `rbx bs` verifies pushed script sources, so its `verified` field covers a script adopted from a written file.
- `rbx play -s --console N` returns the last N server console entries with the start result, after `--until` when given; `--stop-after` then stops the session, so one call runs a play check. In ordinary Play it also returns the client's console as `clientConsole`, so a client-side check needs no second session.
- `rbx play -s --at PATH` stands the first player's character on an instance (or at a position `x,y,z`) once it spawns, before `--until` runs, so a touch check needs no hand-written move.
- `rbx play -s --until-console TEXT` returns as soon as a server or client console line contains the text, instead of waiting a fixed game time; the result's `untilConsole` names the side, the seconds and the matching entry, or `timedOut`.
- `rbx play --result` works with `--until-console`, and `--client-result 'LUAU'` evaluates once on the first client after either wait holds (`clientResult`), so a play check that needs state after a console line is one call instead of a second session.
- `rbx inp ... --result LUAU` evaluates an expression on the same client after the actions and `--shot PATH` screenshots it, so acting and checking is one call.
- `rbx cs --wait SECONDS` blocks until a Studio is connected instead of needing a shell loop.

### Improvements

- A Play start in one Studio no longer holds up the other Studios on the same daemon. The start kept a daemon-wide gate for the 5 to 7 s Studio takes to launch a test, so a push, a stop or another start in a second Studio waited that long (a 150 ms push took 6 s); it now gives the gate back while it waits, and two Studios start Play at the same time. Requests to the starting Studio itself still wait for its start.
- A push that would create an instance whose name is longer than the 100 bytes Studio keeps is refused, rolled back and says so with the name's length. Studio used to cut such a name silently, which left the open place and the files with different names.
- A click or press on a GUI element the player cannot see says why: the nearest ancestor with `Visible=false` (`Main.HUD has Visible=false`), a ScreenGui with `Enabled=false`, a zero `AbsoluteSize`, or a center outside the screen or outside an ancestor that clips it. The error used to say only "is not visible".
- The agent guide tells agents to call the `rbx` MCP tool when they have one, a deferred one included, to read scripts by range or by function with several parts in one call, and to search scripts with `rbx sg`; it carries one-call recipes for a Play restart and for UI input in Play.
- A command on a service that has no store yet (`rbx bs Lighting`, `rbx tr Teams`, `rbx in`, a batch op) pulls that service from Studio first, when a daemon is running, instead of stopping at "pull from Studio".
- `rbx ba --batch` carries every kind of store edit: besides adds, an op may be `set` (`path`, `props`, `attrs`, `tags`), `clone` (`path`, `name`, optional `parent`), `rename` (`path`, `name`), `move` (`path`, `parent`) or `remove` (`path`), and an add or set takes a script's text from `sourceFile`, syntax-checked as `rbx ck` does. Ops apply in order and may name instances earlier ops created by `#ref`, values behave as in `rbx bs`, every touched store and script file is written together, and a failing op names its index and writes nothing. The result lists one receipt per op under `ops` (formerly `created`); with `--push`, renames, moves and removals reach the open place first, each touched store is pushed once, and the result reports one `verified`.
- One call reads several saved values: `rbx bg SERVICE TARGET A B C` prints one object, `rbx in SERVICE T1 T2` one array, and `rbx q FILE -n A -n B -c Class -s TEXT` matches any of the repeated selectors in one decode of the place file.
- `rbx play -s` waits up to 60 s until the session's players exist and reports `playersReady`; `--no-ready` returns at once. `rbx play -r` stops, lets Live Sync apply the file edits it deferred during Play (`appliedPending`), then restarts, and takes the same `--at`, `--until`, `--until-console`, `--result`, `--client-result`, `--console` and `--stop-after` as a start.
- A Play-targeted call (`rbx lc`, `-p N`, `--server`) fails at once when no Play session is running or the index is above the session's client count, instead of waiting out the bridge wait twice (16 s).
- `rbx play -x` returns as soon as the test has ended instead of also waiting out the controller's 2 s restart settle; the next start still waits for the settle.
- Stopping a Play session asks the server and client runtimes to stop at the same time with a short wait, instead of one after the other with 1.1 s each; a stop used to take a constant 2 s before Studio's own teardown was even checked.
- `rbx play --until` returns a table value as JSON instead of `table: 0x...`, and the compact start result's `clients` counts players, not bridges.
- `Position` and `Orientation` fold into the CFrame of any instance that has one (parts, attachments, cameras), and a CFrame value takes `"orientation": [rx, ry, rz]` in degrees next to its position. An attachment's Position used to be stored as a property Studio never applies, and a rotation needed the nine matrix numbers.
- A BrickColor property takes a palette name such as `"Bright red"` in `rbx ba` and `rbx bs`, stored in the canonical numbered form.
- A reference property (PrimaryPart, Attachment0, SoundGroup, Part0, an ObjectValue's Value) takes an instance path such as `"SoundService.SFX"` in `rbx ba` and `rbx bs`; the store keeps the target's id with its path, so the reference follows renames and moves, and a push sends the target's current path. Agents used to need the full Ref object with store ids and sibling ordinals.
- A reference property written as a path into another service (`-p 'Value="ReplicatedStorage.Shared.Util"'`) stays on its target: it follows renames and moves (`rbx rn`, `rbx mv`, `rbx bs -p Name`, batch ops), is cleared when the target is removed, and `rbx bep` no longer fails on it or points it at a same-numbered instance of another service.
- A reference path that names no instance in the stores is refused, and `Pad[2]` picks the second of two same-named instances.
- `rbx ba` accepts a reference to the instance being added, and one `rbx ba --batch` accepts a reference to an instance a later op adds; a path that names nothing says to create the target first or add both in one batch.
- `rbx bs Lighting -p ClockTime=18.25` stores the value as `TimeOfDay` (`18:15:00`), the property Studio saves; a stored `ClockTime` used to make every push of the Lighting store fail with "did not retain". The agent guide shows service-level edits without a target and the one-time pull of a service that has no store yet.
- A push read-back reports `Tags` through `GetTags`, so `rbx bs -p 'Tags=[...]' --push` verifies like any property, and the agent guide sets tags with `bs` instead of a Luau edit.
- A push no longer fails with "Roblox did not retain Color" on a part whose stored color is not an exact byte value: the engine keeps part colors as bytes and truncates (0.3 becomes 76/255), so the plugin's retention check now allows one byte per channel.
- The agent guide says a `--where` edit lists every match it touched, so agents act directly instead of listing first.
- `rbx rn --push` and `rbx bs -p Name=... --push` rename the instance in the open place before the push pairs it. A renamed instance that had never been pushed used to be created again under its new name while the old one stayed; a Lobby of 32 parts had 40 after eight renames.
- `rbx ba` and `rbx bs` refuse a property that a push skips (hidden or engine-managed in Studio's API, such as a TextLabel's `Font`) and name the replacement, instead of storing a value Studio never receives; `--null` still removes such a value from a store that holds one.
- A Studio opened for a named daemon is passed to that daemon's bridge ports only while its launch ticket is under fifteen minutes old and a daemon still listens there; stale tickets are swept at the next launch. A Studio whose process id matched an old ticket used to be sent to ports nobody listened on and never connected.
- `rbx play --stop-after` and `rbx play -r` stop a session started with `-p N`; the stop request used to be refused because it still named the players.
- `rbx ps` with up to 25 changed scripts reads their sources back after the push, so `verified: true` answers without a separate read; `--verify-sources` still forces it for larger pushes.
- Property values take compact shapes by the property's type: `[scale,offset]` for a UDim, `[xScale,xOffset,yScale,yOffset]` for a UDim2, `[min,max]` for a NumberRange, `[r,g,b]` bytes for a Color3 when a channel is above 1, and a plain item name such as `"Neon"` for an enum, stored in the canonical form.
- A play start's `--console` entries fold Studio's stack-trace framing into a `where` field on the error it belongs to and collapse consecutive repeats, and the compact result reports `untilSeconds`, how long `--until` took to hold.
- A new instance pushed with its properties counts as one change toward the review threshold, in the daemon and in the Studio plugin, so a single new part no longer opens a review.
- The root agent guide carries recipes for the common edits, so a task that adds or changes instances, writes a script or runs a play check needs no further guide.
- A CFrame value may be given as `{"_type":"CFrame","position":[x,y,z]}` with an optional 3x3 `orientation`, not only as twelve components.
- The root agent guide carries recipes for moving and renaming, for editing existing scripts, for many instances at once and for the JSON value shapes, and routes the guides in a compact list.
- `rbx ps`, `rbx prop` and `rbx del` above the review threshold no longer wait 90 s for a Studio review panel nobody answers: they apply nothing and return `heldForReview` with the change list (`review`: path, class and changed names per instance), so the caller reads it and reruns with `--yes`. Pushes from the editor extension and Live Sync keep the Studio panel.
- A bare instance name resolves to the instance nearest the service when it is the only one of that name at that depth, so `rbx ba ReplicatedStorage -I Misc` and `rbx tr StarterGui Main` pick the top-level folder and screen even when a frame deep inside shares the name; several at the same depth stay ambiguous.
- `rbx inp` takes `--result`, `--shot` and `-p` after the actions as well as before them.
- `rbx ps` with script files named on the command line applies them at once; the large-push hold (`heldForReview`) stays for whole-project pushes and store files.
- `rbx wait 30s` (also `500ms`, `2m`) waits that long and nothing else, for a sampler's window, instead of a condition that never holds.
- `rbx l` and `rbx lc` grow the default 10 s run limit to cover the `task.wait(N)` sleeps written into the code, and to 30 s for code that waits inside a loop, and report `timeoutSeconds` in `--output-mode json`; `-t` still sets it.
- `rbx tr` prints an indented tree in text mode: one `Name Class` line per instance, one space of indent per level, ` +N` for children not shown, `Name[2]` for a later sibling of the same name and `Name[1-4]` for a run of alike siblings; a name that holds a bracket is quoted. `rbx f` prints `path Class` lines, a shared parent once as `path:`, and says when the limit cut the list. Properties, attributes and tags asked for with `-F` (`rbx tr ... -F tree,Size,Visible`, `rbx f ... -F lookup,Anchored`, `rbx in ... -F props`) print in the same text: `Name=value`, `@Attribute=value` and `#tag` after each line, or one per line under `path Class` for `rbx in`. Values are short: numbers to three decimals, `x,y,z`, a UDim2 as `{xs,xo},{ys,yo}`, a color as `#rrggbb`, a CFrame as `x,y,z;rx,ry,rz` (position, then Orientation in degrees), an enum by its item name, a reference as its path and a binary value as its type and size; alike siblings fold only when these fields match too. `--output-mode json`, an explicit `-o`, or a `-F` that names other record fields (ids, indexes, source paths) returns the records as before.
- `rbx sg` prints each script's path once and then its hits as `LINE: text` without the indentation, a line over 240 characters cut short, and a last line when the limit left hits out.
- A held push prints at most 20 review rows in text mode, one short line each: `+ PATH Class` for an added instance, `- PATH Class` for a removed one and `PATH: Property, Property` for changed values; `moreReviewRows` counts the rest.
- Store edits that report `changedPaths` (`ba`, `bs`, `cp`, `mv`, `rn`, `br` and the rest) leave out of their text result what it repeats: the store file `changedPaths` already names, the store index and the split path (one dotted `path` instead), the push summary's own `ok` and `persistence`, and the read-back's path and class once `verified` is true.
- `rbx l` and `rbx lc` print the returned values as text, one per line (a string as it is, or quoted when it would read as another value; `nil`; anything else as compact JSON; `ok` when nothing was returned), after any captured `print`/`warn` lines, and a failure prints `error: MESSAGE` with its traceback; `--output-mode json`, `--detach` and `--collect` keep their JSON.
- `rbx play` prints the server and client consoles a result carries as `[level] message` lines after the result line, collapsing identical messages into ` (xN)` and messages that differ only in an id of six or more digits into ` (+N similar)`; `rbx co` prints its entries the same way, 50 unless `-n` says otherwise.
- `rbx wait` prints its seconds with one decimal and leaves out the echoed condition, also when it times out; `rbx inp` leaves `action`, `ok: true`, a `virtual` `inputMethod` and the echoed screenshot path (`shot: true`) out of its text result; `rbx co` leaves `ok` and `folded` out of its header line.
- `rbx status` leaves out the top-level `teamCreate`, a zero `placeVersion` and a zero Live Sync `pending` in text mode, and `rbx status --all` prints the same listing as `rbx cs`.
- `rbx status` and `rbx cs` list the runtimes of one Studio without their runtime and launch ids in text mode, and `status` prints the native verdict counts only; a play start leaves out `mode: play` and a `serverReady` that `playersReady` implies, a stop its teardown wait, and `rbx me` on an existing script answers with the edit count.
- A plain `rbx l` or `rbx lc` run prints at most 100,000 characters in text mode, followed by a line that says how many there were.
- The sync guide tells agents which side to keep when Live Sync waits in verify mode: `studio` after merely opening the place, `editor` when the files carry the agent's work, and a question to the user only when both sides hold edits the agent did not make.
- In `--output-mode json`, a held push's review row for an added instance reads `+instance (upsert: existing ancestors stay)`, so the parent folders a scoped push lists are not taken for duplicates.
- `rbx docs` prints a shorter CLI README: day-to-day use and the table of guides. The READMEs describe the macOS Studio patch as it works: Renium patches the installed Studio app the first time a native operation needs it, keeps the original launcher and code signature for `rbx setup --uninstall`, and reapplies the patch after a Studio update.
- The update check, the installers, the bug report link, the project schema URLs and the documentation point at the repository's new address, `renium-rbx/renium`.

### Bug fixes

- `rbx l` and `rbx lc` no longer fail with "Invalid Renium authorization" when a request carries a number that needs all seventeen digits, such as a run limit grown by several `task.wait` sleeps (2.2 + 0.4 + 2.2 + 0.4). The daemon read such a number back one digit off, so the request no longer matched its signature; a request is now signed in the form the daemon reads.
- `rbx play -r` with no session running reports `restarted: false`; it said `true` because the stop request itself had succeeded.
- With two Studios on one daemon, a command interrupted while a request of the other Studio ran could send its cancellation to that other Studio's window, so the interrupted operation ran on. The cancellation now goes to the window that was working for the command.
- `rbx --daemon NAME so FILE` (or `RENIUM_DAEMON_NAME`) no longer starts the default daemon. The Studio's plugin still connects to the default ports first; when no daemon listens there, the named daemon answers on them until that Studio has moved over, turns every other Studio away, and gives the ports to a default daemon that starts meanwhile. A running default daemon passes the window on as before. A published place opened or reopened under a named daemon takes the same path.
- A service whose Name was changed in Studio (ServerStorage shown as "Vault") takes pushes and Live Sync edits again. Every push into it failed with `Instance path root does not match service`, and a reference from another service into it was stored under the changed name, so pushing that other service failed with `Unsupported service`. Live Sync dropped a single property or attribute edit made inside it. `rbx pi` stored the same references under the changed name, and reading or patching a saved place by path could land in a root Folder named after the service. A store pulled before this holds such references under the changed name; pull that service again.
- A store move (`rbx mv`, `bs -p Parent`, a batch `move`, a removal that keeps the descendants) puts the instance last among its new parent's children, where Studio puts it. The store kept the old position, so the ordinals of same-named siblings differed from Studio's until the next pull.
- `rbx ip DIR` lists a folder's files in name order; the order used to follow the file system.
- A Content property the reflection database does not know yet (`Folder.ExplorerIconContent` in Studio 0.747) keeps its type through a pull. It was stored as a string, and the next push of that instance failed in Studio. Pull a store written before this fix again.
- `rbx dev set` no longer reports a 1.5 s timeout for a device Studio did switch to: when the setters outlive the plugin's reply window, the status read afterwards stands in for the result and carries `settledAfterTimeout`.
- A push that creates a text object with `TextScaled` on no longer fails its read-back on `TextWrapped`, which Studio keeps on with scaling; the push had applied nothing and reported "did not retain native supplemental properties". A store written with `TextWrapped` off next to `TextScaled` on now carries the value Studio keeps, so the next push of that store no longer rewrites the label and trips the transaction's change check.
- Live Sync no longer reports a conflict on a part color nobody changed: colors Studio keeps in bytes (a part's `Color`) compare by their byte values, so 0.3 in the files and 77/255 in the open place are one color.
- A build from source reports the commit it was built from in `rbx dr`, bug reports and the daemon log; the hash stayed on an earlier commit until one of a few watched files changed.
- The extension no longer damages non-ASCII names and text: it decoded each chunk of a command's output on its own, so a multi-byte character split between two chunks turned into replacement characters in the Explorer, in command results and in git output.
- Setting an enum property to a number that is no item of the enum (`-p Material=99999`), or to an item of another enum, was stored and built into the place; both are now refused like an unknown item name.
- `rbx bss`, `rbx br`, `rbx ba` and batch adds could change a read-only link package and leave it drifted; they are now refused like `rbx bs`, and `--override-packages` allows them on purpose.
- `rbx fmt` put a stray space before a leading comment and before the value after a block comment, and `fmt --check` accepted that; both now use the plain indent.
- A `renium.project.jsonc` saved with a UTF-8 byte order mark, as Windows PowerShell's `Set-Content -Encoding utf8` writes it, failed in the CLI with "Invalid JSONC ... expected value at line 1 column 1" and in the extension; both read it now, and `rbx fmt` removes the mark.
- `rbx pi` and `rbx rev --sync` left `.renium-trash-...` copies of the project beside it; the command now finishes deleting them before it exits.
- `rbx ir` and `rbx init` refused the project `rojo init` creates ("Invalid property 'Ambient' ..."); service properties without `$className` are now converted.
- `rbx build` turned a folder with `init.luau` into a plain Folder (dropping its source) or failed with "already exists as ModuleScript, expected Folder" when the folder was a tree node with attributes or properties, a mounted directory, a nested project's source root, or held a model, `.txt` or `.json` file; it is now built as the script, and an explicit `$className` still decides.
- `rbx build` ignored `Position` and `Orientation` set in a project tree node or `.meta.json` and left the part at the origin; both now place the part.
- `rbx cmp PLACE --full` reported changes on a place just built from the project for properties Roblox renamed (SoundId/AudioContent, BrickColor/Color, Image/ImageContent); they now compare equal.
- A merge with a preference (`rbx vcm --prefer ours|theirs`, and the same merge when a sync resolves toward one side) silently dropped an instance and everything under it when the other side had removed its parent. The instance now follows the preferred side: the parent comes back when that side still has it, and otherwise the instance stays where that side has it.
- Luau code and text that start with `-` or `--`, such as a comment, `--!strict` or `-5`, are taken as values by `l`, `lc`, `wait`, `play`, `inp`, `sg`, `ty`, `co --grep`, `q`, `prop -j` and `report -m`, and as the first keyword of `ss` and the first OLD/NEW pair of `me`, instead of being rejected as unknown options; later `ss` keywords and `me` pairs still need `--` before such a value.
- `rbx dm list`, `dm clean` and `dm stop` no longer treat a leftover daemon record as running when its process ID now belongs to another program, and `dm stop --force` removes the record instead of ending that program.
- `rbx dm stop` no longer prints taskkill's "SUCCESS" line, so its JSON output is valid.
- `RENIUM_DAEMON_NAME` takes precedence over a stored `daemon` setting, as `--daemon` already did.
- `rbx l -f FILE` runs a file saved with a UTF-8 byte order mark instead of rejecting it.
- A named daemon that has run for more than seven days is still found; commands used to start a second daemon beside it.
- When the daemon already has 16 open connections, the next command is told so and asked to retry, instead of failing with a socket error.
- `rbx -r DIR COMMAND` no longer creates DIR for commands that work in an existing project; it reports that the folder does not exist, and only `rbx -r DIR init` creates it.
- A merge no longer keeps a reference to an instance the other side removed, which left a store that failed to build into a place. Without a preference `rbx vcm` reports it as a conflict; with one the instance comes back when the preferred side still has it, and the reference is cleared otherwise.
- Store edits (`rbx bs`, `rbx ba`, batch props) check bool, number and string values against the property's type: a number given to a string property is stored as text, a numeric string given to a number property as the number, and anything else is refused with an example instead of failing later in `rbx bep` or a push.
- Setting or adding an attribute whose name Roblox refuses (empty, over 100 characters, starting with `RBX`, or with characters other than letters, digits, `_`, `.`, `-`, `/`) is refused.
- Removing, renaming or moving an instance that holds a read-only link package (`rbx br`, `rbx bs -p Name` or `-p Parent`, batch ops, `rbx rm`, `rbx rn`, `rbx mv`) went through and left the link drifted; it is refused unless `--override-packages` is given.
- A Live Sync merge that keeps or brings back a script one side removed (for a reference or a child the preferred side added, or for its changed properties) also brings back its source file from the side that still has the script.
- The extension's property panel refuses renaming or moving an instance that holds a read-only link, as `rbx rn` and `rbx mv` do, unless packages are overridden, and stores a value in the form of its property, as `rbx bs` does (a numeric string becomes a number, an enum name its item); a value the property cannot take is refused instead of written to a store that fails the place build.
- A reference into another service whose id also exists in another store could be treated as unchanged by Live Sync, renumbered by `rbx vcm`, or pointed at the local copy by a link or Wally update; each now reads the id as one of the path's service.
- `rbx bep -s SERVICE` pointed a reference into a service it left out at a same-numbered instance of an exported service; it now refuses and names the instance, the property and the path.
- A reference whose stored path is out of date is found by its id: the place build and a push reach the renamed instance, a push sends its current path, and a pull of one service updates the paths other stores hold.
- In Live Sync, a reference in one service to an instance the other side removed from another service is a conflict; a preference restores the instance or clears the reference.
- On macOS and Linux the reservation of an update check could outlive the check while another thread was starting a child process, so the next check skipped its refresh; the reservation is now released when the check ends.
- Aligning a store's ids in a pull, merge, first pairing, model JSON adapter or service projection no longer rewrites the id of a reference into another service that shares it, and a reference retargeted from an instance of its own store to one of another service with the same id is seen as a change.
- A merge no longer lets a reference bind to an instance the other side put at its removed target's path: it is a conflict without a preference, and restored or cleared with one; when a merge restores an instance for a reference, it also restores what that instance refers to, with script sources.
- A pull keeps an instance's store id on the instance Studio reports it for after a rename, instead of giving it to a new instance that took the old name.
- A pull keeps the store id of every instance a push created, after Studio renames or moves it: the import now carries the ids of a pushed subtree's descendants as well as its roots, and Studio reports those instances under them. A new instance that takes the old name gets its own id, so a reference from another service still names the renamed instance. An instance Studio moved into another service is no longer reported under its old store's id.
- The native Windows paths work on Studio 0.747 again. The binary reader's wrapper, the attribute signal's new argument order and the ObjectValue relay are found by their structure, so a push imports natively and keeps its native verification instead of falling back to the plugin transport; Studio 0.746 still matches.
- macOS: native snapshots and captures work on Studio 0.746 again; the local-save serializer is found by its function boundaries, callers and ownership instead of an exact prologue and allocation size. `rbx native-probe` now reports Studio actions as native, accepts the `RobloxStudio.bin` layout for viewport capture and names a missing Screen Recording permission without opening a prompt, and says which operations macOS has no native implementation for (service import, attribute observation, package actions, PID-scoped input).
- A store-file push that the review holds or skips returns that result; it used to go on to read Studio back, report "did not retain pushed project changes" for instances nothing had created, and record a sync history entry for a push that applied nothing.
- The packaged extension carries the class icons committed to the repository instead of the icons of the Studio installed on the build machine.
- A build that cannot resolve a reference names the instance, the property and the path.
- A merge with a preference (`rbx vcm --prefer ours|theirs`) no longer drops instances when the two sides moved them under each other and one side also removed the old parent; the instances stay where the preferred side has them.

### Removed

- `rbx bcl` (`bytecode-clone-instance`) is removed: `rbx cp SERVICE -i SOURCE -I PARENT` makes the same copy, with `-n NAME` and `--push`.
- `rbx clk` (`click`) is removed: `rbx inp -p N click X,Y` clicks a viewport point, `right X,Y` uses the right button and `down X,Y wait MS up X,Y` holds it.
- `rbx ky` (`key`) is removed: `rbx inp -p N key KEY` presses a key and `rbx inp -p N hold KEY MS` holds it.

## 0.5.9 - 2026-11-06

### New

- On macOS, Studio's native queue serves live Terrain observation and saved-field edits without reopening the place. Saved-field writes require a fresh matching read before reporting success, and pulls refresh `Lighting.Technology` from the native getter.

### Improvements

- On macOS, native operations give a busy Studio queue the operation's remaining time instead of a fixed short budget.
- Installing or removing a macOS plugin in an explicit folder leaves Studio installations alone. Setup recognizes complete Renium patches whose rollback backup belongs to another installation.
- Errors for invalid mesh geometry values identify the instance and property that need correction.

### Bug fixes

- The macOS and Linux installer no longer stops with "The inherited Renium lifecycle lock owner is no longer running" on the first nine days of a month: the process start time it hands to the CLI is compared with the spacing `ps` adds to single-digit days collapsed on both sides.
- On macOS, cold pushes no longer wait ten seconds for a busy Studio UI to prepare native access. Preparation uses the UI run loop and falls back to the plugin within one second if it cannot finish, with the reason shown in `rbx status`.
- On macOS, push, pull and Live Sync no longer wait for an empty native task before checking saved fields or capturing identities. Identity captures also use plugin identities if Studio closes its response at the deadline, with the reason shown in `rbx status`.
- On macOS, native reads keep the complete response when Studio closes the connection after sending it, avoiding "Invalid argument (os error 22)" during sync and saved-field edits.
- Live Sync, push and pull can use plugin identities when Studio has nil or reused UniqueIds. On macOS, identity reads also fall back when their time budget expires. `rbx status` shows the reason.
- `rbx so` and `rbx ro` open an Edit window when only orphaned test server or client windows have the place open. On macOS they close those orphaned windows first (`closedOrphans` in the result), because Studio there opens a new window beside a running test server as a client of that test, and the launch no longer mistakes an orphan for the Studio it just started.
- `rbx pi` recognizes a place's format from its contents, including XML saved with an `.rbxl` extension. Imports and stores preserve binary engine data and animation rig tables, including the lowercase `name` and `parent` tables, so rebuilt places keep them.
- `rbx pi` keeps supported saved service settings such as `Lighting.PrioritizeLightingQuality`, and stores `Lighting.TimeOfDay` within one day, as Studio does.
- Live Sync's initial pairing and pushes recognize Studio's loading rewrites of lighting times, animation rig tables, emote and accessory ordering, font caches and reconstructed CFrames. Push verification also accepts equivalent asset URLs for both modern Content values and legacy asset properties.
- Initial pairing keeps Studio's migration from `AccessoryWeld` to `AccessoryRigidConstraint`. Duplicate accessory names no longer cause the wrong saved weld to be removed.
- Pushes leave omitted, default and engine-managed fields alone instead of attempting unsupported resets or reporting false retention failures. Optional fields that a capture does return must still match the requested value.
- Initial pairing recognizes older collision hull formats and ignores reissued texture-pack IDs and recounted union triangles consistently when comparing individual fields or whole instances.
- `rbx cmp` avoids differences caused by class defaults, equivalent asset URLs, generated rig tables and service state a project cannot carry. Authored text, attributes and rig tags still report real changes.
- On Windows, saving retries a brief file-sharing lock instead of immediately failing with "Access is denied".

## 0.5.8 - 2026-11-02

### Bug fixes

- On macOS, reading a Studio window's title gives up after one second when that Studio is still starting: `rbx status` no longer waits several seconds per loading window.

- `rbx audio` commands issued right behind one another wait up to three seconds for the previous command's lock instead of failing with "Another audio command is in progress".
- A failed play-target Luau run waits up to half a second for the engine's error lines, so `consoleErrors` carries a failed module's own message on a loaded Studio too.

- `rbx pr PATH -p N` and `rbx ty TEXT --path PATH -p N` right after a client joins wait up to eight seconds for the GUI path to exist instead of failing with "matched nothing": the client builds its PlayerGui a moment after it connects.
- A reviewed saved-field edit that reopens the place (`rbx prop` on a field with no plugin API) waits up to 90 s for the reopened Studio to connect instead of 20 s; a loaded machine needed longer.

- A Studio that opened the Roblox sign-in dialog instead of its place is reported as signed out: `rbx so`, `status` and the Studio commands stop waiting for it at once with that verdict instead of waiting out the connection timeout.
- `rbx status` reads only the startup part of each Studio log when it diagnoses an unconnected Studio; a long session's log of tens of megabytes made the daemon answer status in seconds.
- A project's own Studio is recognized on macOS when its document path resolves through the data volume (`/System/Volumes/Data/Users/...`): the project root is compared in the same canonical form.

- A command that starts a daemon waits up to 15 s for it to answer instead of 5 s: on a loaded machine the daemon came up after the command had already given up with "did not become ready".
- `rbx go` waits up to ten seconds for the character's Humanoid when the character has just spawned, instead of failing at once with "no humanoid".

- A daemon no longer inherits the place pin of the command that started it: the pull after a `prop`, `del` or `cr` under Live Sync filtered Studios by that stale place and skipped the project's own Studio.

- A Studio that another daemon launched keeps its play server and the clients of a multiplayer test on that daemon's bridge ports: the Edit window records the ports it is on when a test starts, and the play runtimes connect to them instead of the saved ports.
- A leading `-r NEW` after `--daemon NAME` still creates the folder and reports that it holds no project, instead of failing on an unexpected argument.
- `rbx pl` answers with the `historyId` of the sync history entry it records, so `rbx rev --sync ID` can undo that pull by id instead of guessing `latest`.
- Recordings are tracked per Studio window: two Studios can record at once, `rbx re` without an id ends the only active one and names the active ids when there are several, and one caller's `re` no longer ends another Studio's recording.
- A command run from a project whose place is open in several Studio windows of the same name binds the window whose document lives in that project instead of refusing as ambiguous.
- Same-named Studio windows whose documents live in other Renium projects no longer make a project's commands ambiguous: `rbx pa`, `rbx pn` and `rbx po` run without a Studio of their own while those windows stay open.
- `rbx l --server`, `rbx lc` and the other play-target commands of one project no longer reach another project's play server or clients while that project tests: a play request keeps its own Edit window bound on its thread, so `l --server` without a running test of its own refuses with "No play server is connected".
- A failed Luau run on a play server or client keeps its `consoleErrors` in the JSON answer; the runtime label in front of the message no longer drops them.
- `rbx perf analyze` finds Roblox's MicroProfiler parser by name under the libmp `latest` release and accepts its October 2026 build; the previous fixed asset link answered 404.
- `rbx play -x` during a server or client `rbx wait` stops the test in normal time and the wait fails at once with "This Play runtime is stopping or restarting"; the wait polled its condition in one run as long as its timeout, which kept the stop from reaching that runtime for up to 40 s.
- `rbx pr PATH --world` lets the pointer rest on the part before it clicks, so a `ClickDetector` counts the press right after `rbx go` instead of only once the camera has settled.
- `rbx rev --path STORE --print` prints a saved store in its text form instead of its compressed bytes.
- Studio windows Renium opens start at least eight seconds apart, counted across every Renium daemon on the machine: two windows starting within the same seconds both refreshed the Roblox session, one with the cookie the other had just replaced, and Studio then signed every window out.
- A scoped push that deletes a script open in the Studio script editor closes that document; before, the commit failed with "Could not restore open script document" and rolled the push back.
- The macOS input shield that `rbx ky`, `inp` and the other input commands start gets five seconds to come up instead of one; a loaded Mac answered "startup timed out".
- A Studio opened through a named daemon (`rbx --daemon NAME so FILE`) reaches that daemon: the launch is noted by process, and the default daemon, where the plugin connects first, sends the window on to the named daemon's bridge ports for the session.
- The plugin's change tracker no longer freezes Studio when thousands of same-named siblings are removed or inserted at once (a destroyed 6000-part folder made Studio show "Renium.rbxm is not responding"): sibling ordinals are rebuilt at most once per frame instead of once per change.
- `rbx dm stop` on macOS and Linux no longer reports a killed daemon as still running while it waits to be reaped.
- `rbx l`, `co`, `sc`, `ui` and `wait` in the Edit window queue on their own Studio's gate: a long Luau call or wait in one open Studio no longer makes the same commands on another open Studio answer "Studio is busy" after 5 s. Requests to one Studio still run one after another, pushes, pulls and the other Edit operations still run one at a time across Studios, and the busy answer names the request holding that Studio.
- `rbx ps` and a Live Sync push read `liveSync.changesThreshold` from the project they push: the private copy a push stages its files in carries no place configuration, so a threshold set with `rbx cfg set liveSync.changesThreshold 0` was lost there and the plugin's own setting decided the review.
- A review of more than 1 MiB of changes, which reaches Studio in chunks, applies the project's `liveSync.changesThreshold` like a smaller one; before, the chunked upload dropped the threshold and the plugin's own setting decided whether the push was held.
- `rbx prop` on a saved field with no plugin API (`Workspace.StreamingMinRadius`, `Lighting.Technology`) opens the Studio review when the change count is above the threshold, and `rbx rv skip` answers `skippedByReview: true` and leaves the field; `--yes` writes it at once. Before, the native write skipped the review.
- `rbx prop --yes -o ORDS` on a saved field of one of several same-named siblings reaches that sibling: the ordinals are handed to the native property writer. Before, the write was refused as ambiguous and asked for the ordinals the command already carried.
- A reviewed `rbx prop`, `del` or `ps` asks for its hold notice on each daemon request itself, so the operation's stored parameters carry no transport flag and a reviewed `rbx del` is never parsed with an unknown `--notices` option.
- A play request submitted before its client or server connects waits for that runtime and then runs behind the runtime's own gate, the same gate every later request to it takes, so two requests to one client never run at the same time; a bare client request with several clients takes the gate of the client it runs on. A project whose Studio is not connected never queues a play request on another project's runtime.
- A push, pull or Live Sync comparison whose link manifest names a read-only package that is missing or cannot be read stops with the package error instead of comparing as if nothing were packed; before, the packed scripts' files and stripped PackageLinks read as differences, and a store build could demote a packed script to a Folder.
- `rbx pl` and a Live Sync pull keep the store's values for the viewport camera when the store was written before `Workspace.CurrentCamera` was saved: the camera Studio's reference names is matched to its saved row by identity, never by name, and the pulled store records the reference.
- Two `rbx --daemon NAME` daemons started at the same moment take different port blocks, and the one that lost a block waits for its own daemon's discovery record instead of taking the winner's answer on that port for its own: before, the loser's command talked to the other daemon and timed out while `dm status NAME` found no daemon.
- A push, pull or comparison in a project with many read-only link packages decodes each package once per operation instead of once per capture and per store.
- An additive store push (`rbx ps STORE -u`) sends the store's values for every instance it lists, so an edit to an imported or pulled instance reaches Studio instead of only matching it by path.
- `rbx dm stop` waits up to five seconds for a daemon that is finishing a Studio request.
- `rbx plugin process PID --terminate-studio` waits for the process to exit and answers with its final state.
- The MicroProfiler controls accept Studio's newer control protocol minor version instead of refusing every capture.
- `rbx ad syncback --preview` prints its result on one line in JSON output mode like every other command; before, it was always pretty-printed.
- A renamed directory of scripts under Live Sync (`ren src\ReplicatedStorage\Shared Shared2`) no longer hands the deleted scripts' identities to the created ones: fresh identities are numbered from the store's size, so the row a push removed earlier in the same collection was reused by the next addition, and Studio resolved the new folder to the script it had just deleted. The identities a collection retires stay out of reach of its additions.
- The first comparison of a consumer place (`rbx lon` after `lkp --share`) no longer pulls Studio's PackageLink into the store: a link at the root of a read-only link whose package holds no PackageLink there is dropped from Studio's capture before the merge, as the baselined comparisons already treated it, so the store stays without it until `upl` removes it from Studio.
- `rbx pl` and a Live Sync pull keep the store's values for the viewport camera (the Camera the Workspace root's `CurrentCamera` names): the comparisons hide that camera and `rbx bs` refuses to edit it, so a Studio edit of its `FieldOfView` no longer reaches `rbx bg Workspace Camera FieldOfView`.
- A request to a play server or client no longer holds up the Edit window or another Studio: the gate a play request queues on is resolved among the runtimes its own Edit window launched, so a `wait --server` or a long `lc` beside requests of other Studios no longer falls back to the Edit gate (`l --edit` answered "Studio is busy" after 5 s, and `play -x` waited for the wait's whole timeout). A server or client selector that resolves to nothing yet queues on its own gate instead of the Edit gate.
- `rbx wait` in the Edit window runs as two-second slices and lets queued requests through between them, so `rbx l --edit` can set what the wait is waiting for; before, the wait held the Edit gate for its whole timeout and every other command answered busy.
- `rbx ky --hold-ms` over 30 s and `rbx inp hold KEY MS` or `inp wait MS` over 10 s hold for the time asked (up to 60 s): long waits are split into the plugin's ten-second waits and sent to the client as consecutive calls, with the key held across them. Before, `ky` failed on the bridge's 30 s response timeout and `inp` cut each action at 10 s.
- `rbx go -t` over about 115 s walks for its whole timeout (up to 300 s) as slices the character resumes from, instead of dying with Studio's 120 s runner limit.
- `rbx wait -t` and `play -s --until-timeout` above 1800 s are answered with `timedOut` at their own timeout, up to the hour the guide promises; before, the command gave up at the daemon transport's 30-minute limit without it.
- `rbx play --kill-orphans` with `RENIUM_PLACE` (or `--place`) set to a place path closes the orphans of that file: an orphan knows its place by file name only, and the path's file name now matches it.
- `rbx l -f FILE`, `rbx rs -o FILE` and a default-named `rbx rs` recording resolve against the directory the command runs in, like `sc -o` and `perf --out`; before, `l -f` and `rs` resolved against the project root and a default recording landed in the project.
- A Luau run that fails because a module did not load answers `consoleErrors` with the lines Studio logged, as runtime.md says, beside the `error` text that still carries them; the JSON error of a failed command now carries the daemon's structured detail fields.
- `rbx re` ends a recording at once: it makes no Studio call and no longer queues behind an `l --edit` or push holding the Edit gate, so a recording stopped during one is not longer than asked.
- `rbx inp -p 1 click Workspace.Props.Crate[1]` on its own clicks the part: a world path takes the viewport-point route whether or not another action precedes it; before, a lone world click was sent as a GUI click and failed with "matched no GuiObject".
- `rbx perf micro-start` names what Studio's MicroProfiler control probe answered (size and words) when the protocol is not the one Renium knows, instead of only "protocol changed".
- `rbx perf heap` summarizes `unparentedInstanceReferences` from the Instances Studio's version 2 reference report lists under `Refs.Roots`, where the leaked Part now appears; before, the summary read the empty legacy list. The result always carries `target`.
- `rbx ty TEXT --path BOX` waits a frame after the box takes focus before sending the text, checks that the text arrived and re-focuses and sends once more when it did not; the result carries `textObserved`. Before, text sent in the frame the focus landed was dropped now and then while `chars` and `enter` reported success.
- `rbx prop` and `rbx del` under Live Sync now reach the files: after Studio applies the edit the daemon pulls the touched service into its store and advances the shared baseline, and the answer carries `filesPulled: true` (`filesError` names a pull that failed). Before, the edit changed Studio only, `rbx lst` reported itself settled with `pulls: 0`, and `rbx bg` kept the old value until the next full comparison.
- `liveSync.changesThreshold` is a real setting: `rbx cfg list` shows it, and a push or direct edit with more changes than the project's threshold opens the Studio review (0 reviews every change) whatever the plugin's own setting says. `rbx prop` without `--yes` can open that review again; before, the CLI's approval flag disabled the review outright, so the threshold was never consulted and `--yes` changed nothing.
- `rbx prop --yes` on a saved field with no plugin API (`Lighting.Technology`, `Workspace.StreamingMinRadius`) writes it through the native property writer and answers `savedFieldsApplied: 1`; when that writer is unavailable the error names the property and the way to set it. Before, the plugin reported a protected write it could not apply and the command answered `changed: false, ok: true`.
- `rbx prop` and `rbx del` while Studio is in Play are refused up front ("Studio is in Play ... stop the session (`rbx play -x`)"); before, the edit was held for a review that Play hides and skipped unanswered after 90 s.
- `rbx prop` and `rbx del` answer with the fields a push prints: `persistence`, `skippedByReview` when the review declined the edit, `savedFieldsApplied`, `protectedApplied`, `unsupportedProperties` and `packageModified`. `rbx del` takes `--yes` and `--no-review`, and the global `rbx --yes` pre-approves both commands; before, `rbx --yes del` was still held for the review. A `del` above the review threshold is held for the Studio review exactly as a push is (`rbx rv apply|skip` decides); before, the daemon never treated a delete as reviewable.
- A `prop`, `del` or `ps` held for the Studio review prints the hold notice on the caller's own stderr ("held for review in Studio (id=..., changes=...); `rbx rv apply` or `rbx rv skip` decides ..."); before, the daemon logged it and the caller saw nothing while it waited.
- `rbx prop -i ID -p '[]'` resolves the settings id again; before, the daemon read the resolved path as text (`Workspace.Props.Sign`) and failed with "invalid type: string, expected a sequence".
- A json adapter builds valid Luau: object keys are written as quoted strings (`return {["k"] = 1}`); before, a long-bracket key right after `[` opened a long string (`return {[[[k]]] = 1}`) and `rbx ck` and `require` both failed.
- Replacing a built adapter in renium.project.jsonc no longer breaks every later `rbx ad build` with "The filename, directory name, or volume label syntax is incorrect (os error 123)": the stale baseline entry's target is read back in the form the baseline writes.
- A two-way `txt` adapter whose StringValue has not been pulled into its store yet no longer fails `rbx ps` of that store and `rbx ad syncback` with "Projection target 'ReplicatedStorage.Note' does not exist"; the file stays the source until a pull records Studio's copy, and a `from-project` adapter whose target is missing says so and names `rbx pl`.
- `rbx pa` moves the `instances/` stores into the new place root with the project files; before, they stayed at the experience root and `rbx f`, `rbx tr` and the pushes of the converted place saw an empty project.
- `rbx pa` on an unpublished place gives the same answer whether or not the daemon had seen the project's Studio: the current place keeps an entry of its own (place id 0, the start place), the named place is added beside it, and `--game-id` is recorded. Before, a never-opened project became the named place and an opened one dropped the game id.
- `rbx so FILE` records the opened place in `.renium/studio-target.json` like `rbx ro` and `rbx sx` do, so an unpinned command selects that window when several Studios are open, and `rbx ro` on a place that is already open names its `runtimeId`.
- `rbx --daemon NAME` starts a daemon of its own on the first free control port from 8790 up (bridge ports beside it) instead of fighting the default daemon for 8780, and `rbx dm status` / `rbx dm stop` without a name address the `--daemon NAME` in effect; before, the auto-start failed with "did not become ready within 5s on control port 8780" and `--daemon other dm status` answered for the default daemon.
- `RENIUM_PLACE` beats a `place` stored with `rbx cfg set place ... --scope user`, as `--place` does; before, the stored pin won. The undocumented `PLACE` environment variable no longer pins anything.
- `rbx status -w N` keeps waiting for a Studio that is still connecting (right after `rbx so --no-wait`, or after `rbx dm stop` restarted the daemon) and binds it when it connects; before, it answered "no connected Studio matches this project" while the next `rbx status` a moment later listed the client.
- `rbx report -m MESSAGE` masks secrets in the GitHub issue link too; before, `token=...` was masked in report.md and report.json but copied unmasked into `issueUrl`.
- `rbx dr --bundle out.zip` writes the zip it promises; any other path still gets a folder. Before, the extension was stripped and `out/` was written.
- `rbx setup --repair` says what it does: it reinstalls the Studio plugin and the agent hints and leaves PATH as the installer set it; the help had promised PATH entries it never wrote.
- Deleting a store file (`instances/Lighting.renium`) under Live Sync no longer empties that service in Studio. The push of a store the baseline holds and the files lack is refused, and `rbx lst` names the file and the way back: `rbx pl` writes it from Studio, a restored file is pushed again with `rbx ps instances/Lighting.renium -u`. A `rbx lon` that finds such a store missing records a conflict instead of a deletion (`--prefer studio` rewrites the store from Studio). Before, every instance of the service was removed from Studio, and only a store restored from version control plus a push brought them back.
- `rbx lon --prefer editor` after a delete-vs-edit conflict (a script edited in the files and destroyed in Studio) no longer fails with "Studio did not retain the reconciled project state: src\ReplicatedStorage\Shared": the merge keeps the folder a kept script lives in even when Studio's capture, having lost that folder's last script, carries no entry for it.
- Live Sync's first comparison no longer reports `property Source: absent vs "..."` for a script `rbx lkp` packed into its store: Studio's capture is compared with the packed text folded into its store row, so a project with a packed link starts Live Sync without a preference. A Studio edit of the packed text still shows as a difference.
- A push that queued changes Studio did not apply answers `verified: false`. Before, `rbx ps instances/Workspace.renium -u --yes` from a never-pulled `rbx pi` project answered `ok: true, verified: true` while changing nothing in Studio.
- `rbx bs` refuses to set properties on the Workspace viewport camera (`Workspace.Camera`), which Studio owns and Renium never syncs; before, the edit was stored and every push reported it as unchanged.
- Commands run from a folder inside the project find the project above it again (`cd src; rbx ps ServerScriptService/Main.server.luau`, `rbx lks`, `rbx f`, `rbx bg`). Before, the upward search started from a relative `.`, ran out of path at once and answered "No renium.project.jsonc was found from the current directory upward".
- A case-only rename of a script file (`Main.server.luau` to `main.server.luau`) maps to the existing script instead of creating a second one: file stems are matched the way the projection names them, without regard to letter case.
- A new `DIR/init.luau` and its sibling files push in one `rbx ps DIR` and in one Live Sync cycle. Before, the sibling was collected first and created the directory's instance as a Folder, and the init file then failed with "Could not identify the previous instance at ...". Init files are now collected before their siblings.
- A store that cannot be decoded blocks its push with an error that names the file (`Could not read the store instances\Lighting.renium: Invalid settings bytecode magic`); before, `rbx lst` showed only "Invalid settings bytecode magic".
- `rbx rev --sync ID` with an unknown id answers "No sync history entry ID" and points at `latest`; before, it printed an operating-system path error.
- macOS upsert pushes now preserve Studio-only instances and imported metadata by using plugin writes or a saved-place reopen when the native structural locator is unavailable.
- Live Sync and project pulls on macOS now use the plugin's serialized identities when native identity capture is unavailable.
- A push after Studio reopened a place older than the files no longer fails with "Studio did not retain pushed project changes" for scripts whose editor tabs Studio restored: the plugin verifies a written script against its Source property when the restored tab still shows the older text. Before, the push had landed but was reported as failed, and `ps --verify` disagreed with itself for a moment.
- Recorded reconcile conflicts no longer block a scoped push or the status that follows it with "Reconciliation state has unresolved changes" (the message itself recommended that push): a push of a conflicting path resolves it toward the files and drops it from the list, and the remaining conflicts wait for the next `rbx lon`.
- `rbx ba` and `rbx ba --batch` refuse a class Studio cannot instantiate (`Player`, `Terrain`, a service) instead of storing it; before, the push of that store failed for good, and an imported `Player` left the Studio window unusable until Studio was closed.
- `rbx me src/ServerScriptService/Main.server.luau OLD NEW` (the guide's form) edits the Studio script the file maps to and writes the same replacement into the file; before, a file path was taken for a new script and refused with "className must be Script, LocalScript, or ModuleScript".
- `rbx del` no longer needs `-c CLASS`: the instance is matched by its path; before, the plugin answered "Editor instance entry className must be a non-empty string".
- A script whose source is stored inline in its store (what `rbx lkp` leaves behind after packing a subtree) is no longer treated as deleted by the projection: `rbx sm`, `rbx bep`, `rbx in` and a push keep it. Before, pushing the packed service deleted the script in Studio.
- `rbx plugin info` prints the plugin directory as a plain path.
- A full push (`rbx ps --yes`) that both recreates an instance from the store and rewrites a script Studio had edited now writes the script too; before, the planner's targeted instances narrowed the push to those instances, the script was skipped and the push failed with "Studio did not retain pushed project changes" after applying the instance half. Live Sync's reset after a Studio-side edit hit the same path.
- A Live Sync push that Studio answered with protected writes it cannot apply through the plugin (on macOS, a large batch replaces the service through the plugin import and reports the service root's streaming settings) now compares those writes with the saved place before giving up: writes whose values are already current no longer roll the push back, and the error names the properties that remain (`Studio could not apply 5 protected write(s) (Workspace.StreamingTargetRadius, ...)`). Before, a 6,000-instance batch under Live Sync on macOS was rolled back for five unchanged Workspace settings and stayed pending.
- Saved-data commands take a positional target after `-f STORE` or `-s SERVICE` (`rbx bg -f STORE Lobby.Door Anchored`, `rbx bs -s Workspace Lobby.Door -p Anchored --bool true`); before, the target landed in the service slot and the command asked for a property, refused "not both" or dropped the target.
- `rbx bs -p anchored` matches the property name case-insensitively like `rbx bg` does, and `rbx ba -f STORE` / `rbx bim -f STORE` on a store that does not exist yet seed it with its service root instead of writing a root-less file that broke every later `rbx bep`.
- `rbx rn` and `rbx bs -p Name` refuse to rename a service root, and a renamed `Terrain` keeps its protection; `rbx mep -i Lobby.Door` accepts a dotted target like the other commands.
- `rbx bep -s A,B` builds only the named services; `rbx bb search` prints `visibleIds` in a stable order and `rbx bb --project-root` reports the real `instances/` store path; a `globIgnorePaths` pattern such as `src/generated/**` also hides the folder itself from the projection, sourcemap and builds; `rbx bep` prints the import base as a plain path; `rbx mv --to-service X` into a service without a store names the missing store; `rbx ip --path-json -r DIR` prints project-relative paths.
- `rbx ps` without `--yes` opens the Studio review again when a push exceeds the plugin's change threshold, as the guide and `ps --help` say; the review had been skipped for every daemon push since the automation API arrived. Live Sync and startup reconciles keep applying without a review.
- `rbx rv apply` and `rbx rv skip` answer a held push at once: the decision no longer queues behind the push that is waiting for it (before, `rv` timed out after 30 s and the review expired after 90 s).
- A push skipped at the Studio review fails with "The push was skipped at the Studio review ... nothing was applied" and names `rbx rv apply` and `--yes`; before, the message was "Reconciled changes require review before Studio can be updated".
- `rbx dp` discards only the pending file edits, as documented: Studio edits made before the discard are still pulled afterwards. Before, the discard also cleared the plugin's record of Studio changes, which then stayed unsynced until the next full comparison.
- Studio changes to a service whose store push is blocked are no longer acknowledged by the pull that set them aside: the plugin keeps them pending and Live Sync looks again every five seconds, so they land once the blocked edit is pushed again or discarded with `rbx dp` (which now records the discarded files as the shared baseline). Before, they stayed unsynced until the next full comparison.
- Live Sync pushes a file that `rbx rev --sync latest` restored (and any file a directory rename brought into the project): the watcher now walks a directory it sees created, renamed or removed instead of trusting one event for the directory itself. Before, the restore landed in the files, status showed nothing pending, and Studio kept the pulled content until an explicit `rbx ps`.
- A script tab open in the Studio editor no longer makes every command fail with "no connected Studio matches this project": the window title then reads `<place> - <Script> - Roblox Studio`, and the place path and the `--place` name are read from it in that form too.
- `rbx collab` merges concurrent edits of different lines of one file when one side saves it with CRLF line endings (as many Windows tools do) or saves an older copy moments after the other side's edit arrived; a save that only switches LF/CRLF keeps the room's line endings, and lines both sides changed keep both versions between `<<<<<<< NAME` and `>>>>>>> room` markers. Before, the host's edit was silently lost and both folders kept only the guest's version.
- `rbx collab` keeps a save that restores exactly the text another participant's edit had just replaced: the restore stands as the user's choice and reaches the room. Before, a save made within five seconds of the remote write was read as an unchanged older copy, and the remote edit was written back over it.
- `rbx collab` marks lines both sides changed even when both saves were made before either reached the other: each save records the shared text it was folded into, and the side whose lines the room put first writes both versions between `<<<<<<< NAME` and `>>>>>>> room` markers; a line saved identically on both sides is kept once. Before, the room kept both versions one after the other without markers, so for code the second assignment silently overrode the first.
- `rbx collab` shares a link added while the session runs together with its existing local source (a file, a folder or a package): a saved `renium-link.json` refreshes the shared inputs before the save is filtered, the files it adds are published at once, and the manifest is watched before it exists. Before, the first save of a new manifest published nothing, a second save published only the manifest, and a source that already existed never reached the other participants.
- `rbx bs` refuses to edit an instance inside a read-only link, as `rbx rm` and `rbx upl` do ("Cannot edit read-only link ... Use --override-packages to replace it intentionally."), and takes `--override-packages` for an intentional edit. Before, it rewrote the read-only copy without a word and the next `rbx lk` undid the edit.
- A file added inside a read-only package copy (a new script under the linked folder) is drift: `rbx lk --check` counts it and names it (`"drift": "stray file ..."`), `rbx lks` marks the target `drift`, and `rbx lk` refuses until the file moves out. Before, all three ignored it until the package itself changed, while the projection already treated the script as part of the read-only copy.
- On Windows, `rbx wally --wally-path NAME` (and `--git-path NAME`) for a tool that does not exist reports `Failed to launch wally install using command "NAME"`. Before, Renium handed `NAME.cmd` to cmd and reported a failed install with cmd's "'NAME.cmd' is not recognized" text.
- `rbx plugin check` and `rbx plugin install` refuse a plugin guide over 64 KiB or one that is not UTF-8 text ("The plugin guide AGENTS.md is 71680 bytes; a guide can be at most 65536 bytes (64 KiB)"), the limit `rbx plugin info` reads with. Before, install accepted such a guide and `info` then failed with "AGENTS.md exceeds its size limit".
- `rbx collab` shares the project's links: `renium-link.json` and the link sources it names inside the project (`links/*.renium` packages, linked files and folders) reach every participant, and a link added later starts syncing too. Before, guests received neither, so their `rbx lks` showed no links and their read-only copies had no protection.
- `rbx upl` with Studio open while Live Sync waits for a decision unlinks the files too, then has Live Sync compare again; the answer's `liveSync` says whether the review cleared. Before, it answered that Live Sync would pull the unlinked package although Live Sync was paused, and `rbx lst --wait` kept the old review after both sides had dropped the link.
- `rbx upl` at the root of a shared link copy works in the places that use it, as `rbx lkp --share` tells them to: the Roblox PackageLink left out of the shared package is no longer protected as part of the read-only copy. Edits inside the copy are still refused.
- A pull or push verification that goes through the plugin's serialization (macOS, where the native capture is unavailable) keeps the script files the project already has: an existing `Packages/_Index/evaera_promise@4.0.0/promise/init.lua` stays a directory with an `init.lua`, and `Promise.lua` keeps its extension, as the native capture already did. Before, a module without children was written as `promise.luau` next to its directory, and `rbx ps instances/ReplicatedStorage.renium --yes` after `rbx wally` failed with "Studio did not retain pushed project changes: src/ReplicatedStorage/Packages/Promise.lua ... (src/ReplicatedStorage/Packages/Promise.lua differs from the requested value)" although Studio held the right instances, because the readback was named from an empty stage instead of the project's files.

## 0.5.7 - 2026-11-01

### Bug fixes

- `rbx wait` accepts a chunk with its own `return` (`local p = ...; return p ~= nil`) as well as an expression, and a timeout prints `{"ok":false,"timedOut":true,"value":...}` with the hint instead of a bare error. Before, a statement failed with a Luau parse error.
- `rbx rev --path FILE --print` falls back to the newest sync-history entry that holds the file when the editor history has none, `rbx rev --sync ID --path FILE --print` reads one file at a given sync entry, and the error with both stores empty names them and `rbx rev --sync latest`. Restoring from a sync entry stays whole-entry (`rbx rev --sync ID`), since only the whole entry carries the newer-edit guard. Before, a file with 81 sync entries got "No editor revert history found".
- `rbx tr StarterGui.Main.HUD.Timer` (one dotted argument) takes the first segment as the service when it names one. Before, the argument split at the last dot and failed with "No synced Renium store for service 'StarterGui.Main.HUD'".
- `rbx lon --wait N` waits for the first comparison and the watched file changes to settle, as `rbx lst --wait` does, and reports the settled daemon status; before, the flag was accepted and ignored.
- `rbx lst --prefer`, `rbx lst --clear-pending` and the other `lon`-only flags are rejected on `lst`, `lof`, `rp` and `dp`, whose `--help` now lists only their own flags. Before, `lst --prefer studio` was silently ignored and `lst --clear-pending` discarded pending edits.
- A command whose daemon response deadline passes reports the daemon as busy with the operation it is serving and how long that has run, and says that Studio operations run one at a time; a connection the daemon closed mid-request says so and asks for a retry. Before, both were raw socket errors ("Waiting for daemon response to operation 54 (43s limit) ... os error 10060"). `rbx status` already reported busy daemons; every command does now.
- `rbx ck` names a file it cannot read and a source that starts with a byte order mark, instead of "os error 123" or "got Unicode character U+feff".

### Improvements

- A request that only looks at Studio (`rbx l`, `rbx lc`, `rbx co`, `rbx sc`, `rbx ui`) waits at most 5 s for the Edit window's request gate and then answers that Studio is busy, naming the longest-running operation and how long it has run, with `retryAfterMs` in the error detail. Before, a second agent's `rbx l` queued behind a push or sync until its own 43 s socket deadline. Pushes, syncs and `rbx wait` keep queuing as before.
- Native replacement captures and Studio change-journal records in the plugin reuse one sibling-ordinal snapshot per traversal, so a push into a folder with thousands of same-named siblings no longer rescans the parent for every instance (1,500 siblings: 3 scans instead of 3,001).
- `rbx wait COND --result LUAU` and `rbx play -s --until COND --result LUAU` evaluate the result expression once after the condition holds and return it as `result` with tables intact (the serialization `rbx l` uses), so the state an agent waited for no longer needs a separate `rbx l --server` read; a failing result expression reports `ok:false` with `conditionMet:true`. The Play form evaluates on the play server only (`rbx wait --server` does the same) and refuses when the bound Studio changed after the launch or no server runs.
- `rbx ba --batch -` creates several saved instances in one run from `{"ops":[...]}` on stdin (or a file, or inline with `-J`): each op names `parent` (a dotted path from the service, a settings id with `service`, or `#ref` for an earlier op), `name`, `class`, and optionally `ref`, `source`, `props` and `attrs`; every affected store is read and written once; a validation failure writes nothing, a failed file write rolls back that store and the error names any store already written; the receipt lists each created id, path and source file. Property references in a batch must point at instances that already exist or at ones in the same store. An agent that scaffolded a feature with 13 separate `ba` launches needs one.
- `rbx help CMD` prints a command's help (`rbx help oc key` works for nested commands), `rbx log` and `rbx loff` resolve to `co` and `lof`, and an unknown command names the closest commands plus `rbx --help`, `rbx docs <guide>` and `rbx plugin list`.
- "Property not found" lists up to five nearest names from the instance's stored properties and its class, and names the listing command. "No matching instance" and the model export's "not found" name `rbx f`, `rbx tr` and `rbx pl`; a Studio that could not open its place names `rbx sx --terminate`; the play-client selector error names `rbx play --add-players`; the editor-transaction error names `rbx lst` and `rbx lof`; an unsupported key says which names work; `cfg` names `rbx cfg list`; Luau errors about `Source` or "is not a valid member" carry the commands that read scripts and list children.
- Text-mode results drop fields agents never read: `status` loses `availableDataModels`, zero `gameId`/`placeId`, `selected` for a single Studio and the diagnosis details behind its verdict, and lists a non-native operation as its name and fallback only; `cs` drops the bridge build, launch and port plumbing; `lst` and `lon` drop `role`, default `onlyCodeMode` and `twoWaySyncEnabled`, and the daemon members at their quiet values (`paused:false`, `syncing:false`, `settled:true`, zero counts); `play -x` answers `stopped:true` without the engine flag blob, `method` and `attempts`; `co` drops `epoch`; `q` drops `searched`; `cmp` drops the echoed `services` and the instance totals; `inp` drops the request echo and a null click count. Json mode (`--output-mode json`) keeps every field.
- The Windows release bundle no longer carries the POSIX `rbx` launcher script (the installers already dropped it in 0.5.6).

## 0.5.6 - 2026-10-31

### Bug fixes

- `rbx in` printed `{}` for every instance, and `rbx bb -F a,b` dropped its results: the global `--fields` option shares its name with the per-command `-F` of `in`, `tr`, `f` and `bb`, so clap handed those commands' field lists (presets included) to the global projection, which kept no key. A command with its own `-F` now renders its own fields.
- `rbx docs TOPIC` printed the README from the first line containing the word instead of the guide: `rbx docs sync` now prints `RENIUM/sync.md`; a README section still prints when its heading matches, and the error lists the guide names.
- `rbx ck` with no changed files reports `ok: true, checked: 0` instead of failing.
- The "RENIUM.md was updated" notice fired after every checkout on Windows, because the comparison counted line endings; it now ignores them and names the guide files whose text changed.
- `rbx lst --details` printed the placeholder "paths" instead of the counts, and `rbx lst --wait 240` failed instead of waiting the 120 s maximum.
- Store commands run outside a project (`rbx f`, `rbx tr`, `rbx in`) said the service had no store at a `src/<Service>` path; they now say there is no Renium project here and how to point at one.

### Improvements

- `rbx so FILE` and `rbx ro` wait until the place is connected (120 s, or `-w` when larger) before returning, report `connected` and `connectSeconds`, and fail with the diagnosis when the process exits or cannot open the place; `--no-wait` returns after the launch. A second `rbx so FILE` reuses the Studio that already has the place file open instead of opening a duplicate, and waits for its connection the same way.
- A Studio command with no Studio process running fails within a second with the diagnosis instead of after its connection wait, both in the CLI and in the daemon; a launch in progress keeps the wait.
- Windows installs no longer keep the POSIX `rbx` launcher script: Git Bash resolves `rbx` to `rbx.exe` by itself, and the script doubled the cost of every call (about 100 ms instead of 55 ms). `rbx setup`, `rbx upd` and `install.ps1` leave it out; `rbx.cmd` stays for cmd.exe. A caller that ran the script by path uses `rbx.exe` or `renium.exe` instead.
- The CLI's connection wait rebinds with backoff (50 ms to 400 ms) instead of every 50 ms, and the daemon logs binds at level 4; a wait used to add up to 500 bind lines and could hold the daemon's connection limit.
- The daemon keeps its decoded store cache (bounded by its own entry, instance and byte limits) across idle periods and drops only payload and projection caches after 5 minutes, so the first export after a pause stays warm.
- A push held for review in Studio says so on stderr, names `rbx rv apply`, `rbx rv skip` and `--yes`, says that an unanswered review is skipped after 90 s, and the `ps --help` text explains `--yes` against `--no-review`, which also disables protected writes.
- Rejected push entries log the first three at the normal level and the rest at level 5.
- The guides state the first-connection rule (pull once for a new or imported project, `lon` only for an existing one), the Studio push review, that `lon` returns before the first comparison settles, the import sequence under Live Sync, and the `so`/`ro` connection wait; `init`, `dr`, `docs`, `so`, `ro`, `status` and `sx` gained their missing flag help, and `rbx ip --help` shows script imports instead of a model file.

## 0.5.5 - 2026-10-30

### Bug fixes

- A Live Sync pull no longer overwrites a project file whose edits Studio has not received: files pending a push, or blocked by a failed push, keep their content and stay pending, and the daemon log names them. Before, a push batch that Studio rejected was followed by a pull that replaced the edited store with Studio's copy, so a model imported with `rbx mip` vanished from the files with nothing to undo.
- A write of Studio content into the project files now leaves a sync history entry: Live Sync pulls, `rbx pull`, and the files a reconcile (`rbx lon`, including `--prefer studio`) resolves toward Studio. `rbx rev --sync latest` restores the previous file content, as it already did for pushes. The entry is written before the pull reports completion; when it cannot be written, or a file was saved again in between, the replaced files stay in the export's recovery folder and the daemon log names it.
- A Live Sync pull that keeps a file back while Studio also changed its instances sends that file's next push through the three-way comparison, so the Studio edit is reported as a conflict rather than overwritten. A pull that fails on the current files (a store the daemon cannot decode) is retried with backoff once Studio reports again; before, pulls stopped until `rbx lof` and `rbx lon`.
- Live Sync's incremental pushes promote a heavy delta to a native service replacement under the same rules as `rbx ps` (2,000 or more new instances, or 64 or more engine-set field writes that outnumber the replacement's own; not for projects with files-to-Studio rules, a link manifest, or a service whose same-named top-level roots hold a package). The push then plans against the whole project, so the service's unchanged scripts and references into it from other services come along. Before, importing a 10,000-instance model into a store while Live Sync ran applied it instance by instance.
- The Studio plugin creates same-named siblings in the order of their store ordinals. Before, it sorted them as text (ordinal 11 before 2), so a push of more than 5,000 new instances whose parents hold many same-named children (a props folder of `Model`s) failed its second batch with `Cannot create instance; parent path was not found`, and the surviving siblings sat in another order than the store's.

## 0.5.4 - 2026-10-30

### Removed

- The Playtest teleport feature: Renium no longer intercepts `TeleportService:TeleportAsync` in Studio Play, loads destination places, hooks Studio's play launch or test clients, or ships the `ReniumTeleport` adapter. `rbx play` results no longer carry `teleport`, the `playTeleportEnabled` and `playTeleportNative` settings are gone, `rbx native-probe` lost its `--playtest-*` flags, and the `RENIUM/teleport.md` guide is removed. Play, Play Here and Server & Clients are unchanged.

### Improvements

- A native service import now writes the engine-set fields of the imported instances (a SurfaceAppearance TexturePack, a mesh id Studio's reader dropped) in the same push, in a short follow-up transaction once the import has joined its service; before, the packs kept their old values while the push reported verified, so a second push was needed. The result carries `importedEngineFields` with the row count.
- A store push whose delta is heavy (64 or more engine-set field writes in one service, counting a new MeshPart as three, a new SurfaceAppearance as one and a changed mesh field on an existing part as one, or 2,000 or more new instances) now replaces that service's authored contents through one native import instead of applying the change instance by instance. Before, a six-service push of a cloned game (about 4,000 new instances, mostly car meshes) queued about 2,000 native property writes one at a time, hitched Studio for two minutes and then failed; the same end state now lands in one deserialize. Instances of a replaced service get fresh engine identities, as in a full replacement push.
- `rbx ps STORE -i ID` now pushes the targeted instance with its whole subtree, so a newly added model arrives complete instead of as an empty root; a script ID selects the script alone, and a push that names properties keeps to the targeted instances.
- `rbx mip` says in its help that it writes the project store only, the configuration guide names the push that applies the import in Studio, and `rbx lst --wait` states its 120-second limit.

### Bug fixes

- Native property writes (MeshId, CollisionFidelity, TexturePack and the other engine-set fields) no longer fail a whole push with `Studio protected property call failed (0xE40F)` when a busy Studio frame skips the queued engine task: the engine call gets its own budget after discovery and history registration instead of their leftovers, the recording token is registered with Studio once per transaction instead of before every write, and a skipped task is retried once with a fresh target lookup.
- A native service replacement writes references from other services into the replaced service again, as after any recreation; before, an ObjectValue elsewhere kept pointing at the removed copy and nothing reported it. The replacement is skipped when the project disables native imports (files-to-Studio rules, a root `$ignoreUnknownInstances`, staged mounts, linked packages) or the service holds a package, and it is not chosen when it would cost more engine-set writes than it saves or when the changed fields are under one percent of the service.
- The extension's properties panel stores a script's Enabled flag under its canonical name, and the explorer dims a disabled script again (stores spell the flag `Enabled: false`).
- A native service replacement that followed an incremental push of the same instances no longer fails at commit with `Refusing editor mutation outside service root: CoreGui.Renium Transaction...`: the plugin resolved a post-import property row through the identity it had bound during the earlier push, which now pointed at the outgoing copy parked in the transaction's staging folder; an identity outside its service is skipped and the row resolves by path to the imported instance.
- A script that is disabled in Studio while the project files say it is enabled is now re-enabled by a push. The comparer treated a record without `Enabled` as saying nothing, so the push skipped the script and then failed its own retention check with `CaseHandler.Enabled was not retained (expected <absent>, Studio has false)`.
- `rbx lon --prefer studio` on a first pairing (no stored baseline) left the project's instance files unchanged while the new baseline took Studio's values, so the next Live Sync pass pushed the stale files into Studio and reverted Studio edits; the losing side is now written, and `--prefer editor` pushes from the document Studio actually holds.
- Every successful command on a place whose Live Sync is waiting for a decision now carries a `syncReview` line naming `rbx lst --details` and `rbx lon --prefer studio|editor`; before, the pending review showed only in the Studio widget.
- A pairing whose stored baseline points at deleted reconciliation packs no longer fails Play or Live Sync with `Failed to read reconciliation pack`; Renium drops the stale baseline, logs it, and the next pairing rebuilds it.

## 0.5.3 - 2026-10-27

### Improvements

- Text output is leaner where agents were re-parsing it. `rbx q` prints each match with a dotted path (`Workspace.Map.Pad[3]`) and without the repeated `name` or the input path; `rbx cmp --full` prints one line per difference (`changed Script ServerScriptService.Main: Source`) unless `--values` asks for the records; `rbx lks` prints one line per shared link with its places grouped by state; `rbx lk` no longer lists every settings id per link (`changedSettingsIds` still carries them); `rbx l` drops `context` when the target was pinned; `rbx co` drops the epoch and per-line sequence numbers unless `--since-seq` is used; `rbx ps --verify` names a mismatched script without hashes; a play-client selector error lists role, name and pid per bridge. `--output-mode json` keeps every structure.
- `rbx co` prints a header line and then one `[level] message` line per entry in text mode, the shape `--follow` already used, instead of a JSON object per entry; `--output-mode json` keeps the objects with `time` and `seq`.
- `rbx status` reports the native probe as verdict counts plus the operations that fall back, instead of every probe's readings (about 3,000 tokens on a large place); `--output-mode json` and `rbx native-probe` keep the readings.
- `rbx cmp --full` takes `--class CLASS` and `--props NAME,NAME` to compare one class or a few properties, engine-managed ones such as PhysicalConfigData included. Every command takes `--fields KEY,KEY` to print only those keys of the result and of each record in it. `rbx oc` help lists the actions before the shared options, and `rbx oc` results omit null and empty members in text mode.
- Action results are shorter in text mode: `rbx play` reports `serverReady`, the client count (names with `-p`), the teleport mode and the `--until` value instead of every launch identifier and bridge record; `rbx sc` reports `moved` and the capture size, omitting the window, device and the path the caller chose; `rbx wait` no longer echoes its condition; `rbx publish` reports the version numbers, `published` and `liveSync`; `rbx ck` counts checked files and lists only failing ones; `rbx oc fetch` omits the place name and byte count.
- Open Cloud errors print the status, the server's title and its field messages (`Open Cloud request 0 returned HTTP 400: One or more validation errors occurred; repository: ...`) instead of the whole response with its rate-limit headers; `rbx oc routes` without a category lists the categories with their action counts.
- The root guide says results are one JSON line on stdout and errors go to stderr, so agents stop adding `2>&1` and grep filters; the data guide documents the `q` record and the `cmp` line.
- The publishing guide says that a collaborator in Team Create is no reason to stop a Studio publish: the open draft is shared, and `rbx publish` ships it with their work.

### Bug fixes

- Native Play verifies callback layout and ownership before arming, supports Studio's compact continuations, and preserves running tests when a new multiplayer launch is refused.
- `rbx dev` and the Play start no longer cancel a device-simulator worker that Studio 0.745 has left suspended inside an engine call; cancelling it closed Studio. The call still answers within 1.5 s and the late return is ignored.
- The daemon no longer sends a device-simulator stop to every Studio that connects; device state is applied only after `rbx dev set` or `rbx dev stop` asked for it in this daemon session. On Studio 0.745 that unrequested call closed Studio whenever a device was active.
- `rbx play` starts even when the device-simulator status call stalls; the result carries the error instead of the device fields.
- The Server & Clients preflight error names the native probe's reason (an unpublished place, a failed structural check) instead of the generic native-hook sentence.
- Commands keep local Studio projects and explicit `--place` selections separate, including projects whose files share the same name.
- Large plugin fallback exports and sync batches yield regularly to keep Studio's controls and built-in plugins responsive.
- Server & Clients teleport now reports an unavailable native hook before starting the test and explains that compatibility travel supports solo Play only.
- Device simulation reports stalled Studio service calls promptly, so a failed device change does not leave later bridge requests waiting indefinitely.
- Automatic Play teleport setup stops retrying a known unavailable native hook and gives stalled Studios several minutes to recover after a timeout.
- Restore native serialization on Studio 0.745 so Live Sync and multi-client playtest setup can use the native path again.
- The daemon removes the control key files of daemons that have exited, instead of leaving one `control-PORT.key` behind in the private folder for every port it ever used.
- `rbx lk` and `rbx wally` report changed settings ids as `Service/ID`, and `rbx push -I` keeps such an id to that service; a bare id still selects that instance in every store. Ids are numbered per store, so a push given the 70,000 ids of thirteen links also matched same-numbered instances in other services, pushed instances outside every link target, and failed on a Wire whose SourceInstance pointed at an instance that is not in Studio.
- Large pushes no longer fail with "Renium request lease was cancelled" while automatic playtest teleport setup runs.

## 0.5.2 - 2026-10-25

### New

- Solo Play on Windows and on Apple silicon macOS supports TeleportService travel to saved destinations with native server/client models and join data. Travel uses Roblox's default loading screen, updates the window title immediately, and prepares the next launch before leaving the source. Stop restores the original unsaved Edit. A restricted compatibility adapter remains available when native switching is unavailable.

### Improvements

- Server & Clients tests connect even when the server never reports its place as loaded.
- Studio recordings keep the whole window across Play and teleport transitions.
- Commands that change the open Edit window (`rbx l` in Edit, `ps`, `prop`, `del`, `me` and `ai`) now answer with `persistence`: `teamCreate` when the place is in a Team Create session, which syncs the change to Roblox by itself, or `unsaved` when it stays in the Studio session until the user saves or publishes. `rbx status`, `lst` and `lon` report the same field, and every connected Edit window in `status` and `cs` carries `teamCreate`, so it no longer has to be inferred. A plugin that predates the field is asked once per Studio. An agent had added an anchored part to a Team Create place with `rbx l` and told the user to save the place; the guides now say never to ask for a save when `persistence` is `teamCreate`.
- A project bound to a local place file now selects the Studio that `rbx so FILE` opened when several Studios are connected, instead of refusing with "More than one Studio runtime matches this project" until `--place` is passed. `rbx so` records the opened place beside the project files (as `rbx sx` already did), and that record only breaks ties: a lone Studio is still selected as before.
- `rbx q --props` and `rbx bg` answer a legacy property name with the value Studio saved under its successor: `Image` on an ImageButton or ImageLabel returns the `ImageContent` asset instead of "not saved" or "Property not found", which sent an agent off grepping compressed files for asset ids.
- The Studio panel's sync line reads "Syncing" while Studio edits wait for the daemon, instead of "Last synced at ...", which read like a different state from the "Synced at ..." it turns into a moment later.

### Bug fixes

- A native capture that found one instance more or fewer than Studio had counted a moment earlier (a collaborator's edit replicating during the capture) is now retried like any other change that lands mid-capture, instead of failing the command that triggered it. An `rbx l --edit` on a Team Create place had been refused once with "Studio native Workspace snapshot contains 14632 instances; expected 14633" and worked on the next try.

## 0.5.1 - 2026-10-23

### Improvements

- When Studio cannot place a pushed instance, the error now names the candidates Studio compared and which values differed, or why the instance at the previous path could not be used (missing, claimed by another entry, or of another class), and the daemon log lists the entries at that path with their previous locations and identities.
- When a pull or link apply refuses to replace a linked copy because another store still references an instance inside it, the error now names the link, the instance's path and the referring instances instead of a bare store ID.

### Bug fixes

- Live Sync's push after a comparison now resolves each Studio instance by the identity Studio's own capture gave it, and only then by its previous path. The capture lists same-named siblings in another order than Studio does, so a group of twins (seventy same-named parts under one model, say) could be told to replace the wrong siblings and Studio refused the whole push as unidentifiable; the push plan also follows the comparison's pairing instead of pairing Studio a second time on its own.
- A store that reuses an identity for an instance of another class, as a replaced subtree numbered from the store's size can, no longer makes Live Sync treat the old instance as changed into the new one: the identity is released and the two merge as a removal and an addition. Before, a replaced model pushed as hundreds of class replacements and moves.
- A pushed instance the comparison found no Studio counterpart for is now created instead of matched to a same-named sibling nobody claimed, which refused with "unmatched siblings" when the leftover siblings differed.
- A pushed CFrame compares against what the engine stores back within the same noise the comparison allows (2e-4 studs, 9e-6 per rotation component) instead of f32 rounding; the engine re-derives a written CFrame, and the stricter check failed the push with "Roblox did not retain CFrame" and then failed its rollback. Anchored is written before CFrame so a welded part is not dragged off the written value, and when two siblings match a request within that noise the one matching exactly is chosen.
- A union, negation or intersection nested in a model whose geometry changed is removed and imported anew rather than edited in place; its CollisionFidelity values Box and Default compare as one value and a write between them is accepted as the engine's own state (it reports Box for a box placeholder, Default once cooked, and honours neither write), while Hull and PreciseConvexDecomposition remain real changes; a Union's collision cook is awaited like a MeshPart's. A push of a model with such operations had failed on the fidelity write.
- Two collision hulls that encode the same fidelity for the same mesh compare as equal in every comparison, and the box placeholder Studio saves before a mesh has cooked matches the hull the engine later cooks from it, so a push that makes the engine cook hulls (a native import of a service) is no longer reported as not retained on an untouched MeshPart, and a pull keeps the files' hull bytes while the mesh and fidelity agree; a hull is never carried across a mesh change.
- Live Sync no longer reports a PackageLink as removed when neither Studio nor the files hold it any more, which blocked a place that shared a copy whose link the consumer had dropped on purpose.
- A pull or link apply no longer refuses to replace a linked copy because of a reference that resolves inside the referring store itself; observation identities repeat across stores, and the check read them as references to the copy. A reference that names another service explicitly still counts as reaching into it.
- A pull's read-only link restore no longer writes empty `.luau` files over a consumer's shared scripts: a store record that carries no Source takes the package's text for that script, or keeps the file that is there (a pull keeps script sources aside, which emptied up to 489 files per place and shipped empty scripts in builds made right after a pull).
- Live Sync no longer reports a copy's deprecated `CollisionGroupId` (the engine's per-place index of the collision group name, `-1` vs `3` on a shared-link copy) as a difference; the `CollisionGroup` name still compares.
- Live Sync preserves completed commit/rollback results across retries and releases inactive failed transactions after bounded retries or Studio ownership changes. Recovery has at most eight scheduled opportunities under valid ownership; unresolved data is session-only, with cleanup scheduled 30 minutes after retirement once current work permits. Native preparations delayed 120 seconds are safely refused; authorized writes with unknown outcomes stay blocked until verified completion or Studio restart, which can lose retained data.
- Live Sync keeps its baseline when the project or experience configuration changes (a shared link applied with `lkp --share` or `lk --experience`, a place alias added). The next comparison is still a full one, but the files that change wrote are edits against the baseline instead of conflicts between both sides, so a consumer no longer holds on every transform of a freshly applied copy.
- Live Sync's first comparison no longer holds on Workspace's `InsertPoint`, transient editor state that Studio moves with the camera and never saves.
- Offline commands (`ck`, `report`, plugin calls) no longer try to resume Studio audio, and a failed resume is logged at debug level instead of being printed into a command's output; a sandboxed `rbx ck` had printed "Global Studio audio could not resume: Access is denied".
- Live Sync pairs reordered same-named siblings and their joints without losing additions or changing known instance identities, including unequal groups of reference-bearing twins that previously conflicted or stopped reconciliation. Renames, moves and references to changed twins remain conflicts; unchanged nested references and Studio package metadata updates no longer cause false conflicts, and repeated references stay fast in large places.
- Live Sync's first comparison no longer reports a fresh `pi` project as differing from its own Studio: tags compare as a set, an asset given as `rbxassetid://N` matches the `roblox.com/asset/?id=N` form Studio hands back, a CFrame or WorldPivot Studio recomputed within 2e-4 studs or 9e-6 in a rotation column (a rotation under about 0.0005 degrees) of its saved value is unchanged, a GuiButton's `InputSink`, which the native capture leaves out, and a world gui's `ResetOnSpawn`, which Studio reports as false while the saved place carries nothing, say nothing when one record lacks them, a WeldConstraint's `State` is engine state, and a MeshPart's collision hull compares by the fidelity it encodes rather than by the engine's bytes in that first comparison, while merges and pulls keep the bytes Studio has. The conflict description now lists only the members the comparison counts as different, instead of every default present on one side. On a scratch place this turned 898 "different values" lines into none.
- A MeshPart recreated by a push keeps its collision fidelity: Roblox stores CollisionFidelity only inside the cooked hull, so a store record with a hull but no fidelity now hands the plugin the fidelity the hull encodes (Hull, Box, PreciseConvexDecomposition) instead of letting Studio cook a Box placeholder. Before, cars moved between projects with `mep`/`mip` lost their hulls on push.
- Live Sync can start when Studio briefly changes context during a busy edit session. It retries briefly, then uses Studio's export fallback if native capture remains unavailable, and reports the attempt count and fallback in the startup result.
- Live Sync and pulls keep using fast native capture after compatible Studio layout changes, preserving native identity and engine-only fields. Unsupported layouts now report a clear compatibility reason and use Studio's export fallback without repeated capture refusals.
- Store IDs as `rbx find`, `bb` and `v` print them (plain hex such as `a8d7`) now work as parent selectors in `mip`, `ba`, `cr` and every other command that takes an ID or a path, including stores written by `pi`; before, only IDs containing a colon were tried as IDs and the rest were read as paths, which failed with "No matching instance path".

## 0.5.0 - 2026-10-21

### New

- `rbx report --upload <ID>` re-zips a written report folder and sends it to the Renium developer's report store: a Cloudflare Worker that accepts only the archive shape `rbx report` writes (report files only, every entry inflated and checksummed under size caps, UTF-8 text, a `report.json` whose ID and file list match), stores it in R2 once per ID within per-address, global and daily budgets, and answers with the ID it was filed under, so "report RNM-20261021-AB12CD" is enough to find the bundle. The new `RENIUM/bug-reports.md` guide makes agents read every file in the folder and remove anything private before uploading; files outside the report layout are left behind, and a refused or failed upload keeps the zip for a manual attachment. `report.json` now carries the message.

### Improvements

- The Studio lifecycle guide says to open Studio only with `rbx so` or `rbx ro`: Renium launches it behind the user's windows and blocks its self-activation, which a raw `Start-Process` or `Popen` launch cannot, so such a Studio takes the foreground after loading.
- Recordings default to 60 FPS and accept `--fps` up to 60. `re` reports `requestedFps` and `achievedFps`, and `throttled: true` with a note when the window delivered well under the requested rate, which a minimized or fully covered window does; a capture names a window it restored from the taskbar. The capture guide says to keep the recorded window restored behind other windows and never minimized.

## 0.4.9 - 2026-10-21

### New

- Places of one experience can share a subtree. `rbx lkp --share` in the place that owns it packs the subtree, scripts, UI, models and attributes together, into `links/ID.renium` at the experience root, records it under `sharedLinks` in `renium.experience.json`, and links every other place that has the same path to it read-only. `--all-places` also creates it where it is missing; other places are listed as skipped. The source place stays editable, and the pack never rewrites its files.
- After an edit in the source place, `rbx lk` in any place of the experience, or `rbx lk --experience` from anywhere inside it, re-packs each shared subtree whose source changed and updates every place that follows it. With Live Sync running in the source place this happens on its own once the edit settles, and each following place's Live Sync pushes the new copy to its Studio; a failure shows in the Live Sync status instead of stopping it.
- `rbx lks --experience` lists every shared link with its source place, whether the package is `stale`, and each following place as `ok`, `drift` or `missing`; `rbx lks` inside an experience adds the same `shared` section.
- Places that follow a shared link get the scripts as read-only files under the shared root, as in the source place, and files there that the package does not contain are moved to `.renium/link-replaced/ID/` (listed as `replacedFiles`, counted per place as `replaced`) instead of stopping the update.
- A Roblox PackageLink directly under a shared root is left out of the package and reported as `strippedPackageLinks`, together with the `rbx upl` command that unlinks it in the source place. Packages nested deeper, such as TopbarPlus, travel unchanged.

### Improvements

- Team Create reverts a script reparent out of Workspace.Terrain within a second, so a pull right after shows the old parent; the guide now says to move such instances with Clone plus Destroy.

### Bug fixes

- `ip --path-json` registers the script in the service store when the project is store-backed (a `pi` import), so `bep` and pushes include it; the result shows `storeInstance`. Before, the file was written and silently left out of builds.
- `pi` and model imports keep `SurfaceAppearance.SurfaceSlot` even at its default, so a build round-trips the API-limited type byte for byte.
- Applying a shared link into a place whose store happens to reuse a settings id no longer fails with "Ref selectors mix local and nonlocal targets"; a reference whose path names another service stays an outside reference, and the error names the reference when it does occur.
- `cmp --full` pairs same-named siblings by content when their subtrees swapped places (two car models with one name, a folder of `Part`s), including models that reference their own parts, reporting `reorderedSiblings` instead of a changed entry per twin; groups above 512 twins keep positional pairing.
- A push that cannot set a part's CFrame because a Weld, Motor6D or WeldConstraint holds it says which joint, and a rollback no longer fails on such a part when the engine already holds the journaled value.
- "Reconciliation state has unresolved changes" now names the ways out: `lst --details`, `lon --prefer studio|editor` (which also pushes the other side's one-sided edits), or `lof` followed by a scoped push.
- An unreviewed push logs the instances it deletes and the services it reconciles (where Studio-only instances are removed), with `-u` as the way to keep them.
- Every Open Cloud place-version upload (`publish --open-cloud`, `publish --as`, `oc place publish FILE` and raw requests to that endpoint, Saved or Published) validates the exact bytes it sends first: nonempty, at most 100 MiB, parseable binary or XML, and no known floating-point member written with the wrong width. A place built with `Camera.OrthographicSize` saved as a double, which Roblox servers could not initialize, is now refused before upload with the member named. `publish --open-cloud --file FILE --dry-run` runs the same checks without credentials, and `--saved` now also works with `--open-cloud`.
- Reading a place whose float members were written as doubles by an older build keeps their values instead of misreading the bytes.
- Pulls store known numeric properties as native records again; an import followed by `bep` no longer resets saved values such as `WrapTarget.Stiffness`.
- The publishing guides describe the Open Cloud limitations for EditableImage, EditableMesh, unions, SurfaceAppearance and wraps, the verification an agent owes before uploading, and a Studio-free engine check through Luau Execution.
- Read-only link mirrors are no longer reported as differing from their packages after every pull, and `lk --check` no longer reports drift for them. Engine identities (UniqueId, HistoryId, ScriptGuid), fields Studio recomputes after a load (collision hulls, aero data, migration flags, cached mesh bounds), `RBX_` attributes, values at the class default, typed-number wrappers, script line endings, tag order and the order of differently named children no longer count as differences; references compare by path below the shared root; and a subtree without a placement anchor (a folder of scripts) compares like any other. Lock fingerprints written by earlier versions are not read as edited targets.
- `rbx build`, `bep`, `mep` and publishing from files leave out a numeric member the bundled reflection database does not know and name it once in the log, instead of writing it with a guessed type; pulls keep such a member's engine type in the stores so a later build writes it correctly. Studio refused to open a place built with `Camera.OrthographicSize` saved as a double.
- The bundled Roblox reflection database is regenerated from Studio 0.742 (it was built from release 740), so the classes and properties added since then export, import and build with their real types and defaults.
- Pulls restore ordinary and shared read-only package mirrors only in the selected services, and report them under `readOnlyLinksRestored` with the first differing instance and property under `difference`. Restoration is included in the pull's safe publication, sourcemap and Live Sync tracking; failures keep the original files and pending changes. Shared stray files are preserved without replacing earlier backups, and an intentional override push keeps its result.
- `--place NAME` no longer fails for every Studio when one other Studio momentarily refuses its window-name query (a Studio busy with a heavy batch); the read is retried briefly before it counts as unavailable.
- `rbx push --verify` only compares script sources, including with no paths or a whole service selected. It does not prepare a review, replace Studio content or acknowledge pending Live Sync changes. `--verify-sources` remains push-then-check, and publish dry runs also bypass review.
- Package checks, status and read-only push guards agree on external script edits, references and model placement. Checking many links in one large service avoids repeatedly copying the whole store; shared-link status also reports stray files.
- Push verification accepts omitted properties at their defaults and ignores Studio's insert point, computed layout/media readbacks and reserved engine attributes. Authored attribute changes and deletions still require exact retention.
- Native Studio features now check their own live signatures, reflection bindings and allocator contract instead of refusing every feature after a Studio version change. `rbx status`, `rbx doctor` and `rbx native-probe --pid PID` report each capability and its fallback reason.
- Studio 0.742 history recordings and long property reads use Studio's allocator when strings or callbacks cross the native helper boundary, fixing the wrong-heap frees that caused `c0000374` crashes. Terrain subscriptions retain safe engine tables across helper generations.
- `rbx push --verify` checks ScriptDocument/source batches without applying an unfiltered place replacement or capturing a sync checkpoint, including when native capture is unavailable.
- A missing named daemon no longer connects silently to the default daemon. Native probes and named-daemon commands leave global audio and recovery watchers alone.- Targeted pushes filter script creation, deletion and source updates before changing the store; unrelated scripts and read-only links remain outside the selection. Full-service selections still check every affected link.
- Model exports and native insertions avoid accidental box collisions. Imported Box hulls survive without the original place, comparison reports them, and base geometry recovery checks class and collision fidelity.
- Cloning scripts and importing models refuse to overwrite existing source files with different contents.
- Native Open Cloud upload commands accept `--content-type`; explicit fetch universe/place flags override bound project IDs, and failed universe lookups no longer silently download a different place.
- Export configuration and sync completion stay on the Edit runtime during Play; play commands preserve the Edit pin used by an in-flight sync.
- Camera capture readback checks viewing direction as well as position. Numeric property values accept a leading minus sign, and each agent guide stays within 5,000 characters.
- `rbx sc --camera-position -10,5,0 --look-at -20,0,0` accepts coordinates that start with a minus sign without the `=` form.
- `rbx sc` with `--camera-position`/`--look-at` reports the camera it found after the move under `camera` (requested, actual, moved, cameraType) and says when Studio did not hold it, so the capture needs inspection before use; `--studio` help says that during Play it captures the play view.
- A push by target id (`ps -i ID`) skips script files outside the targets. It used to send every script file in the project, so a script whose instance had been deleted in Studio came back with stub parents even though the push was limited to another subtree.
- `rbx ba` for a script class adopts a script file that already exists at the new instance's path (the result names it under `adoptedSource`) instead of truncating it to the empty source, and refuses a `Source` property that differs from that file; a missing file is created as before.
- A push limited to one subtree (`ps -i ID`, `ps PATH`) no longer refuses with "Cannot edit read-only link" because a shared link elsewhere in the same service has drifted in the files; the read-only check now covers only links the push can reach (inside or above a pushed subtree), for pushes by path and by target id alike, so a link in another service never blocks a push. Full-service pushes check every link as before.
- `rbx play -s --players 1` is refused with a pointer to ordinary Play (pass `--mode play` as well when a separate server with one client is really wanted); multi-client starts and restarts say in their result that a local server plus N client windows are running and how to end them. The playtest guide opens its Sessions section with the one-client rule.
- `rbx oc fetch NAME` with a project bound to a place fetched the bound place and ignored the positional target; the positional now wins (a number is a universe when one exists with that id, otherwise a place id), and a delivery response without a download location names the place and says the place or version may not exist.
- `rbx oc asset create` sends uploaded files with their media type (`.glb` model/gltf-binary, `.gltf` model/gltf+json, `.fbx` model/fbx, `.rbxm`/`.rbxmx`, audio, video and font formats) instead of application/octet-stream, which Open Cloud refused for Model assets; `--content-type MIME` overrides it for multipart files too.
- Live Sync no longer wedges on "Another editor transaction is already active" while a Play test is driven from the CLI. Editor calls (transactions, source reads, change state) routed through the default target, which prefers a play server during Play, and a concurrent play-runtime command (`l`, `lc`, `inp`, `pr`, `sc` against a server or client) cleared the shared runtime pins, so a commit or rollback could reach the play server and the transaction stayed open in Edit. Editor methods now always route to the Edit runtime, Live Sync pins only Edit, and play-runtime commands leave the shared pins alone.
- Built places no longer give meshes box collisions. `rbx pi` dropped MeshPart collision hulls (PhysicalConfigData) as engine-managed, and the place writer then filled every part that lacked one with the database default, Studio's `CSGPHS ... BLOCK` placeholder, so the built place told Studio those parts collide as solid boxes (invisible walls on Baseplate Drifting's tracks). The import now keeps the hulls; `--base` and the import base supply a hull for any part that still lacks one, from the same part in the base when its mesh and collision fidelity are unchanged, or else the one compatible hull the base holds for that mesh; a part with Box collision fidelity takes Studio's box hull; and when parts of a class remain without hulls the place carries none for that class, so Studio rebuilds them from the meshes on load (the build logs how many). `rbx cmp` reports a placeholder against a computed hull instead of filing it under engine-managed properties. UnionOperation ChildData2 and MeshData2 (the CSG tree and mesh) were dropped by the import the same way, which left unions empty in built places; the import now keeps every SharedString- and NetAssetRef-typed property (hulls, union trees, meshes and SolidMeshHolder, aero meshes, Terrain.Materials) and SourceAssetId, the base supplies any of them a part lacks by path or asset id, and the build's hull line explains that a class with any part lacking a hull is written without hulls (`rbx q` lists those values under `defaulted`).
- Place snapshots, including `rbx publish --as`, use the plugin export fallback when their native probe fails. Snapshot diagnostics identify the Studio build, window, process and failure reason.
- `rbx pd` and `rbx pu` no longer fail with "Could not read Studio memory" on Studio 0.742, and the automatic package desync works there. Studio 0.742 moved the slot that holds a property's native binding on its reflection descriptors; the package path read the old slot. The binding is now located by its runtime type name, as the protected-property path already did.
- Package ownership checks ask Roblox for the account's group list once per Studio session instead of once per package. Places with many group packages tripped the rate limit, which left ownership unknown.
- Package links that replace an existing subtree keep the package's internal references (a Model's PrimaryPart, ObjectValues inside the package). The reorder that puts the new copy where the old one stood rewrote reference indices from settings ids and dropped the index-only references the clone remap had just produced, so copies came back with empty references and every status compared them as drifted.
- Linked models that sit elsewhere in a following place no longer show permanent drift. Each side is now compared relative to its own placement and CFrame values may differ by float noise (0.02 studs, 0.001 in rotation), and the comparison no longer depends on child order. `rbx lk --check` names the first differing instance and property under `drift`.
- A Live Sync session started in verify mode now continues in reconcile once its first comparison finds no difference, so later file edits reach Studio. Verify used to hold every push for the whole session while `rbx status` reported a running sync with nothing pending. While verify does hold pushes (differences are waiting for a side), the `liveSync` summary in `rbx status` says `mode: verify` and `pushesPaused: true`.
- A settings-file lock left behind by a process that no longer exists is cleared as soon as it is met, instead of only after it is thirty seconds old. A daemon stopped mid-write (an install, a crash) could otherwise block `rbx lk`, pulls and pushes on that store with "Timed out waiting for settings file lock" for half a minute.
- Shared links apply cleanly to a following place whose store carries duplicate settings ids: the copy takes a fresh id where the preserved one is already taken, instead of failing with "Package identity mapping produced duplicate settings id". An empty BinaryString (an unset SerializedOverrides on a Model) no longer counts as a difference between a copy and its package.
- `rbx lks --experience` loads each following place's store the way the apply does, so it no longer reports drift on copies the apply considers current (it compared raw stores, whose references are index-based, against the package). It also names the first differing instance and property per drifting place under `drift`, and link comparisons work on the target subtree alone instead of cloning whole stores, which cost gigabytes and minutes on large places.
- `rbx upl` unlinks the Roblox package in the connected Studio (it destroys the PackageLink there, which is what Unlink from Package does) and lets Live Sync pull the result into the files. It used to edit only the project store, and Live Sync then refused to push a direct PackageLink removal, leaving the session blocked. With no Studio open it still edits the files alone.
- `rbx ps --verify` now compares the selected script sources with Studio and pushes nothing, reporting mismatches under `sourceVerifyErrors`; `--verify-sources` keeps its push-then-verify meaning. `--verify` used to be an alias of `--verify-sources`, so a command meant as a check pushed the files.
- In verify mode, `rbx lst --details` lists the paths Live Sync would move as `push:` (project side differs) and `pull:` (Studio side differs) instead of the bare "Studio and project files differ".
- `rbx lon --prefer studio|editor` reconciles for that run even when `liveSync.initialSyncPriority` is `verify`; an explicit side used to be ignored in verify mode.
- `rbx cmp` and `rbx bep` no longer fail with "property Properties cannot be represented in a Roblox model" on projects whose StyleRules set enum properties (a `SortOrder`, for example). The project store kept only the item name for an enum nested inside an attribute map or an array, so the enum type was gone when the project was rebuilt into a model; nested enum items now carry their type (a new store value kind, read by this version and later).
- `rbx lon`, `rbx lst` and the other Live Sync commands now honour `liveSync.initialSyncPriority` and `liveSync.initialConflictPreference` from the project configuration, and accept `--initial-sync-priority` and `--initial-conflict-preference` for one run. The CLI never sent these settings to the daemon, so `rbx cfg set liveSync.initialSyncPriority verify` had no effect from the terminal: the first connection still reconciled and pushed Studio-side differences into the place. Only the VS Code extension applied the setting.
- `rbx publish --as` builds its snapshot on the previous version of the target place when the native snapshot probe fails: the services the project does not track and the root fields the plugin cannot read (Players.MaxPlayers, Workspace.StreamingIntegrityMode, ...) come from that version, Studio's tracked services on top, and the result reports `base`. The snapshot used to carry only the tracked services with those fields at their defaults. `RENIUM_PUBLISH_SNAPSHOT=PATH` keeps a copy of the uploaded file.
- Pushes and Luau runs that add instances use binary import when the native service-reader probe fails, before attempting a native insertion.
- `rbx audio` validates the Windows audio render client independently from engine features before attaching its output gate.
- With `liveSync.initialSyncPriority` set to `verify`, a `rbx lon` re-run or a daemon restart on a pair that had already continued in reconcile turned the running session read-only without a comparison: Studio edits (a collaborator's Lighting change in Team Create) then stopped reaching the files, with no error shown. The pair now keeps reconcile unless something calls for a new comparison, which then verifies as before.
- Places built by `rbx bep`, `rbx publish` and model exports open in Studio again when a StyleRule has no properties set. Studio reads a StyleRule's property map strictly and refuses the place with "Failed to read StyleRule properties: Unexpected end of file" when the map is written without its zero count; exports now write the counted empty map, as Studio does.
- Places built by `rbx bep`, `rbx publish` and model exports open in Studio 0.742 again when they carry a saved integer field the reflection database does not know (SurfaceAppearance.SurfaceSlot, which 0.742 started saving). The stores keep such a field as an integer, but the export wrote it as a double, and Studio refuses the file with "Unexpected int format 5 (expected 3 or 27)". Untyped integers now export as Int32 (Int64 beyond its range).
- `rbx bep`, `rbx publish` and model exports fill a saved field the reflection database cannot default from the values the stores carry. A field the database does not know (SurfaceAppearance.SurfaceSlot, Texture.ResampleMode) or has no default for (GuiObject.InputSink) used to reach instances that lacked it as the writer's zero value, an invalid enum (4294967295) among them, once any instance of the class carried it. Empty unscriptable blobs (an unset SerializedOverrides) are left out, as Studio leaves them out of its saves, so they no longer spread to every instance of the class in the built place.
- `rbx pi` records the place it imported, and `rbx bep` and `rbx build` use that file as the base while it is unchanged on disk, so a build without `--base` keeps the services the project does not track (HttpService with HttpEnabled, AvatarSettings, PhysicsService, Chat, ...) and the root fields it cannot read. The result says `baseSource: import`, or carries a `warning` when the file moved or changed. The import also keeps instance `Capabilities`.
- `rbx pi` and `rbx oc fetch -r` keep the saved service fields the plugin cannot read (MaterialService's custom material names, Workspace.SignalBehavior), so a later `rbx bep` without `--base` carries them. They used to be dropped on import.
- Linked models placed elsewhere in a following place are moved by proper rotations: saved rotations drift from orthonormal by float noise, and a transform built from them spread that drift to every part and grew with each propagation (a pivot axis of 0.99998 after a few rounds).
- `rbx cmp` no longer reports an empty blob against none (Studio versions save an unset SerializedOverrides either way) or a CFrame moved by float noise (under 0.001 studs, rotation components under 0.00002) as a difference, and same-named siblings that swapped places pair with the subtree they came from instead of by position, so two models named Model under one parent no longer appear as hundreds of removed and added instances. A member without a reflection default that every instance of a class carries on one side and none on the other (a field a newer Studio version started saving) is set aside under `oneSidedProperties` instead of being reported on every instance.

## 0.4.8 - 2026-10-08

### Bug fixes

- `rbx lc` with its arguments in the wrong order now says what is wrong and prints the corrected command in one line, instead of a usage dump or sending the player index to Studio as the code: the player given before the code (`rbx lc --detach probe 1 CODE`), code passed to `--collect NAME PLAYER`, and code split into several unquoted arguments.
- The Studio bridge refuses WebSocket connections that carry a browser origin other than roblox.com (HTTP 403 at the upgrade). Browsers always send the page's origin, so a web page open on the same machine could previously connect to the local bridge ports and pose as a Studio plugin; Studio's own client sends no origin.
- Pushes that change files inside a Roblox package this account does not own are refused before Studio is touched, naming the package and its creator. Renium used to desync the foreign package on the user's behalf, and on Studio 0.742 that path took Studio down with heap corruption when a Creator Store package (TopbarPlus) had local edits. Revert the files or unlink the package in Studio to carry a copy.
- `rbx pf use` and `rbx pf adv` no longer fail when one of Studio's child processes refuses to join the performance job. Studio's WebView2 renderers are sandboxed and answer `AssignProcessToJobObject` with access denied, which aborted the whole profile ("Could not assign process N to performance job (Windows error 5)") whenever a WebView2 panel was open. Such children are skipped and listed as `skippedProcesses` in `rbx pf show`; the Studio process and every child that accepts the job are constrained as before.
- `rbx play -s` and `rbx play -s --players N` issued right after `rbx play -x`, or a few seconds after `rbx so` opened a place, no longer fail after a long wait with "server ready: false, clients connected: 0/2". Studio drops a test start while the previous test is still being torn down or the place is still settling. `rbx play -x` now returns only once the test's DataModels and windows are gone, and a start Studio drops is noticed and requested again; the result says so with `retriedAfterMs`.
- `rbx play -r` after a multi-client test restarts it with the same number of clients instead of in ordinary Play. Restart reuses the mode and player count the session was started with (`-p N` and `--mode` override them); a session started from Studio's own buttons restarts as ordinary Play, and `restartNote` says so.
- Studio test server and client windows left running after the Edit window that launched them was closed or restarted no longer block the next multi-client start. `rbx status` and `rbx cs` list them as `orphans`, `rbx play -s` closes those of its own place before starting and lists their process ids as `closedOrphans`, and `rbx play --kill-orphans` closes them all. Edit windows, and tests whose Edit window is still open, are never touched. A start that fails while such windows remain says so.

### Improvements

- `rbx q PLACE --props NAME,NAME` (or `--props all`) prints the saved values of those properties for every match, so settings such as `Workspace.PlayerCharacterDestroyBehavior` can be read from a closed `.rbxl`/`.rbxlx` without Studio or a full `rbx v --json` dump. NotScriptable properties are read like any other; enums print as `Enum.Type.Item` and references as paths. Names the file does not store are listed per match as `defaulted` (shown with the class default), `notSaved` (derived properties like `Position`) or `unknown`.
- `rbx play --add-players N` adds N clients to a running multi-client test and returns once they have connected, with their player names and the new client count; `rbx play --leave -p N` has the server kick client N's player, so `PlayerRemoving` fires as it does when a real player leaves, closes that client's window when Studio allows it (`windowClosed`), and returns once the server no longer lists the player, while the other clients keep running. Studio's `LeaveTest` alone closes the window but leaves the Player on the server, which stalled repeated join/leave cycles. Join and leave churn, such as hunting what keeps a departed Player alive, no longer needs a restarted session. Studio's limit of 8 clients applies, and the error says how many more fit.
- `rbx perf heap --server|--player N --out FILE` saves the play server's or a play client's Luau heap report, the data behind Studio's Luau Heap tool: memory categories, object tags, the per-script graph and the reference paths that keep unparented Instances alive. The result summarises the largest entries and the retained Instances, so finding what holds a departed Player no longer needs the Developer Console.
- `rbx oc universe` adds the experience's `upVotes` and `downVotes` from the public votes endpoint next to `playing` and `visits`, plus `updated`, the stamp of its last save or publish.
- `rbx publish --as`, `rbx publish --open-cloud` and `rbx oc place publish` report `live: true` once the place's version history lists the upload as the current published version, which is normally the first check right after the upload (`--wait-live SECONDS` bounds the wait on `publish`). `live: false` comes with the reason: the upload was stored as a save, or a later publish already replaced it. The version history's `publishStatus` is 1 for the version players currently get and 2 for versions a later publish replaced; an earlier build and its guide read 1 as "still processing", which sent an agent polling for a status that never comes on a version that was already live.
- "More than one Studio runtime matches this project" now lists the candidate Studios and says to pass `--place <placeId|window name>` before the command (`--runtime-id` never chose). The guides document the JSON shapes `l` returns (arrays, objects, `_truncated`, `_type` markers), the `--place` rule for two open Studios, `co --grep` being a regex, what `oc team remove-members` actually does (it revokes collaborator access for the whole universe), and the recipe for publishing while a collaborator occupies the live place.
- `rbx inp` gains `dismiss [X,Y]` and `press LABEL|X,Y` for Roblox's own prompts in play clients. A CoreGui prompt such as the one `AvatarEditorService:PromptSetFavorite` opens used to leave a client stuck: keys failed with "CoreGUI has keyboard focus", Escape was refused and clicks went to the game underneath. `dismiss` answers the prompt at the screen center with its own Cancel/No/Close/OK button, so the game receives the result, hides the prompt when that press fails, releases a focused Roblox text box, and reports `pressed`, `hidden`, `focusReleased` and `holdsKeyboard` under `coreGui`. Keys refused because of a Roblox prompt or menu now say to run it.

## 0.4.7 - 2026-10-05

### New

- `rbx wait` waits up to an hour (`-t`, default now 60 s) by re-issuing its check in slices under Studio's 120 s runner limit, and returns the final `value`; the timeout error names `-t` and `--detach`. `rbx play -s --until EXPR` waits for a server expression right after the session starts, and `rbx play -r` restarts a running session the same way it was started, so a code change no longer needs `play -x`, a sleep and `play -s`.
- `rbx l --server` runs on the play server only and fails when there is none instead of quietly running in the Edit window; `rbx l --edit` runs in the Edit window during Play. Luau errors now say where they ran (`[Edit window]`, `[play server]`, `[client 1]`), and a runner that failed because a module did not load carries `consoleErrors` with the lines Studio logged during the run.
- `rbx co --grep` is a case-insensitive regex (`-F` for plain text), `--level` takes `error`, `warn`, `info` or `output`, and both filters now search the whole retained console before applying `-n`; results report `scanned` and `matched`, and consecutive identical lines fold into one entry with `repeat`. `co` and `l` accept `-p` for `--player` like `inp`, `net` and `wait`.
- `rbx inp` lists its actions in `--help`, `wait` accepts `300ms` and `0.3s`, `hold KEY MS` presses a key for a duration in one action, keys pressed with `kd` stay held across later `inp` calls until `ku`, and results report `heldKeys` and `keysObserved`.
- `rbx play -s` reports `serverReady` once the play server answers Luau (it waits up to 20 s), `rbx status` carries a `liveSync` summary (pending count, paused/syncing flags, last error) while Live Sync runs, `rbx q` reports how many instances it `searched` and hints at `-s` when a name query finds nothing, and the "no connected Studio matches this project" error names `rbx ro`.
- `rbx oc CATEGORY --help` lists every action with its values, HTTP method and path, read from the route table; it marks paged and destructive actions (deletes, restarts, shutdowns, flushes, removals), says which flag fills `{universe}`, `{place}` and `{scope_id}`, and lists aliases.
- `rbx oc server list` without a VERSION shows the active servers and players of the newest place versions that have servers, grouped by version with each server's player count and a total; `rbx oc server find JOB` finds a server and its version; `--active` drops shut-down servers. `rbx oc server logs` takes `--grep TEXT` and `--severity error,warning,info,output` and labels each line `severityName`.
- On paged `rbx oc` actions, `-l N` is a total fetched 100 per request (`-l 1000` on server logs used to fail with "MaxPageSize must be between 1 and 100"), `--all` follows every page, `--pages N` stops after N, and results say `"more": true` when another page exists.
- Inside a single-place project, `rbx oc` commands use the place Studio is bound to (`.renium/studio-target.json`, written by `rbx so` and `rbx sx`) for `{universe}` and `{place}`, so `oc universe`, `oc place history`, `oc server list` and `oc fetch` no longer need `--universe` and `--place-id` on every call.
- `rbx oc universe` adds the live `playing` and `visits` counts from the public games endpoint, and a numeric global `--place` (`PLACEID` or `GAMEID:PLACEID`) works for `rbx oc` like `--place-id`.
- `rbx publish` and `rbx publish --as` check Studio before uploading: they refuse while Play runs in the selected Studio (`rbx play -x`; `--as` also accepts `--allow-play`), wait up to 20 s for a running Live Sync to settle, and refuse while file changes are pending or a conflict is open unless `--allow-pending` is passed. Results, dry runs included, report `liveSync` (`{"pending":N,"settled":true}`), `previousVersion` and the new `versionNumber`.
- `rbx status`, `rbx cs` and `rbx play -s` (single and `--players N`) give every Edit, play-server and play-client runtime its Studio `pid`; play start results also give the Edit window's `editRuntimeId` and `editPid`.
- `rbx ck` with no paths checks the `.luau`/`.lua` files that `git status` reports as modified, added, renamed or untracked under the project, and says so when the folder is not a git repository or nothing changed; given a folder it checks every Luau file under it instead of failing with "Access is denied".
- `rbx ps` reports what it did: created, replaced and deleted instances, created, updated and deleted scripts, property and attribute updates, and `verified` for whether Renium read the result back (always for a full push or one that includes a `.renium` store, otherwise with `--verify`). A push with nothing to send returns `"unchanged":true`.
- `rbx cmp BEFORE AFTER` takes the second place positionally, the same as `--against AFTER`; with `--full`, `ConfigureServerService` and `FilteredSelection`, which differ between saves of the same content, are skipped and listed under `engineManagedServices`.
- `rbx status` and `rbx doctor` include `"updateAvailable":"X"` when a newer release is known; on Windows, doctor adds an `rbxLauncher` check that warns when an `rbx.exe` on PATH runs a different Renium build.
- Luau errors containing "lacking capability Plugin" end with a hint to use `rbx perf start --player N` or `rbx perf micro-start`; "Luau runner timed out after" ends with a hint to pass `-t SECONDS` or use `--detach NAME` and `--collect NAME`.
- `rbx net show` returns `{"settings":{...},"active":bool,"preset":name|null}` instead of the `set` result, and the `poor` preset's jitter drops from 100 ms to 30 ms: Studio applies jitter cumulatively on a 20 Hz stream, and 100 ms left a client a full round behind the server.
- Luau results drop the per-call `path` and `runner` fields on success; errors are printed as one JSON line (`{"ok":false,"error":...}`) whenever stderr is not a terminal, so pipelines that read the last line still see the failure; tables with more than 128 string keys keep their object shape and carry `_truncated: {kept, total}` instead of turning into an entries list.

- Requests to different play runtimes run concurrently. The daemon used to run every Studio request one after another, so a five-second sampler on client 1 held up `rbx lc` and `rbx inp` for client 2 and for the server until it returned. Luau, console, input, UI, screenshot, wait and goto requests now take a gate for the one play server or client they address; the Edit window keeps the shared gate.
- `rbx lc --detach NAME CODE PLAYER` and `rbx l --detach NAME CODE` keep a Play runner alive after the command returns. The command comes back as soon as the code first yields, its threads keep running (`--lifetime` seconds, default 600) and record into a `state` table. `rbx lc --collect NAME PLAYER` reads that table together with the captured output, whether the code finished and its final results; `--stop` removes the runner. Before, threads started inside a runner died when the runner returned, so timing a one-second event needed a temporary LocalScript in the project.
- `rbx publish --as PLACE_ID` publishes the open Studio place to another place, as Studio's Publish As does: the place is serialized by Studio itself and uploaded through Open Cloud in one command, so a development place reaches its live place without publishing it first and downloading the version back. `--universe` names the destination's experience when it differs from the project's, `--key NAME` or `--key-env ENV` selects the key, and `--saved` stores a version without publishing it. Roblox refuses the upload with HTTP 409 while the destination is open in a Team Create session.

- `rbx gfx` shows and sets Studio's render quality without opening Studio settings: `rbx gfx` reports the edit and play levels (1-21, 0 = automatic) and the in-game slider; `rbx gfx max`, `rbx gfx auto` and `rbx gfx set --edit N --play N` change them for the Edit window or, with `--player N`, for one play client's process; `rbx gfx restore` puts back the values from before the first override, and the plugin restores them when it unloads. The guides tell agents to raise quality before visual captures and to record it next to performance numbers.
- Live Sync failures are recorded. Every error the Studio panel or the editor shows as "Sync failed" is now written to the daemon log, and `rbx lst` keeps `lastError` and `lastErrorAt` after the sync recovers, so a failure that clears itself can still be read afterwards.

### Bug fixes

- `rbx oc universe restart` and other actions with an empty response body return what ran (`{"ok":true,"action":"restart","universeId":123}`) instead of `{}`; `restart-servers` and camelCase action names are accepted; an unknown action fails at once with the list of valid actions before any key or network work; "unresolved placeholder" errors name the flag that fills it; Open Cloud reads retry 429 and 5xx answers up to three times honouring `Retry-After`.
- `rbx oc fetch` always reports `version`: without `--version` it downloads the newest published version (or the newest saved one when none of the recent versions is published), and `rbx oc fetch NAME` inside a project bound to another place fetches NAME instead of the project's place.
- When Open Cloud refuses a publish upload with HTTP 409 ("Server is busy"), the error says what blocks it: the destination's Team Create members and any saves newer than the last published version, with a code (`team_create_active`, `unpublished_newer_save` or `place_busy`) and a hint; when neither lookup works it falls back to the original reply plus a Team Create hint.
- `rbx status` no longer hangs on a busy daemon: after about 12 s it says the daemon is busy, which operations it is serving and for how long, and points to `rbx dm status` and `rbx report`.
- `rbx lst --wait` no longer reports an unfinished sync when nothing is pending and no pass is running; otherwise it names what is still open (pending paths, a running pass, a conflict, paused file sync, unpulled Studio changes, or the current error) plus the last recorded error.
- `rbx` works in Git Bash on Windows: the installer, `rbx upd`, the Windows release archive and the VS Code extension bundle ship the extensionless POSIX `rbx` script next to `rbx.cmd`, including the stable copy in `~/.renium/bin`; the script looks for `renium.exe` explicitly and falls back to `%LOCALAPPDATA%\Renium\bin\renium.exe`.
- An outdated RENIUM.md no longer fails the command: the guides refresh whether the CLI runs as `rbx` or `renium`, the command still runs, and stderr gets one line saying the guide was updated.
- The "update available" banner no longer appears on every call. It prints only when stderr is a terminal, at most once an hour per installation; piped output stays clean JSON.
- Live Sync no longer reports "Sync failed" when a collaborator changes the place while a sync pass is staged. In a Team Create session, an export that found Studio changed under it ("Studio changed Workspace while native sync was staged" or "during native export") was treated as a failure: the panel showed Sync failed, the retry delay grew to 30 seconds, and the next collaborator edit started it over, so busy sessions showed the failure constantly even though every pass eventually synced. Such races are now retried quietly after half a second, like project files changing during a pass; only a persistent failure is reported. The same race during the Live Sync restore that follows a daemon restart used to leave Live Sync off until `rbx lon`; the restore now retries too.
- `rbx co --server` and `rbx perf --server` read the play server only. Before, when the server's bridge was not connected yet, or a request had been routed before it connected, the daemon quietly answered from the Edit window, whose console holds only the lines from launch, so later server output never appeared and an agent concluded the game had stopped logging. An explicit server request now waits for the play server and fails with the connected bridges listed when there is none.
- `rbx oc place publish FILE` no longer fails with "Invalid version type": the request defaults to `versionType=Published`, and `-q versionType=Saved` still saves without publishing. `rbx publish --open-cloud` accepts a stored key with `--key NAME` like every `rbx oc` command, not only `--key-env`.
- `rbx oc fetch` without `--version` now downloads the newest published version by number, read from the place's history, instead of the delivery copy, which could still serve the previous version right after a publish; the result reports the version. When the key cannot read the history, the delivery copy is used as before.

## 0.4.6 - 2026-09-30

### Improvements

- Pulls and pushes of large places are faster. A pull copies the existing project into its stage while Studio serializes and discards the stage without waiting for the delete, which antivirus scanning had stretched to about five seconds; a repeat pull of a 79,000-instance place went from about 6.6 s to about 1 s. A push prefetches its changed files in parallel, looks up scopes by ancestor instead of scanning every scope per path, reads snapshot files in parallel, keeps every service store cached and fetches live sources in byte-bounded batches across the bridge channels; a no-op push of that place went from about 700 ms to about 300 ms and its editor commit from about 900 ms to about 100 ms.
- A full push of a place with more than 5,000 models no longer fails at transaction begin with "post-commit property changes must be a bounded array", and paths with empty instance names, which Roblox allows, are accepted.
- `rbx perf micro-stop` and `rbx perf micro` now report `frames`, the number of complete frames the saved dump holds, with a note when it is zero. Studio keeps a fixed amount of profiler log per thread and drops frames whose data was overwritten, so a busy client keeps far fewer than the frame limit and a heavy game phase can leave none; an agent used to learn that only from `rbx perf analyze`, which now explains it as well instead of claiming collection was off. The performance guide describes the limit.

### Bug fixes

- A place opened by Renium no longer sits behind Studio 0.741's auto-recovery prompt, which one of Studio's own plugins draws where no automation can press its buttons. Before launching or reopening Studio, the place's auto-recovery files are moved to AutoSaves/Archived under the names Studio's own Ignore gives them, so they stay recoverable, and the daemon log says how many were set aside.
- The package-modification notice Studio can raise while a place loads, before any push is watching for it, is now accepted on Windows and macOS, so the plugin connects instead of `rbx status` timing out behind it.
- `rbx status`, `rbx ro` and every Studio command now say when a Studio window hung at launch instead of waiting for it, read from Studio's own hang monitor in that window's log. Studio 0.741 does this to windows opened while another Studio window is running, mostly before the automatic sign-in finishes, so the window sits at "Roblox Studio" unresponsive and never opens its place or connects. The verdict names the pid and the stage, says to close the window and open the place again, and to close the other Studio windows first or open the place from the running Studio if it repeats.
- `rbx cmp`, `rbx so` and every other offline place read now open a place by its content, as Studio does, so an .rbxl file that holds XML (saved by a tool that keeps the name) or an .rbxlx that holds binary no longer fails with "Invalid file header". The name still decides the format of a place Renium writes.
- A push no longer fails verification with "CFrame was not retained" over a difference of a few hundred-thousandths of a stud on a part inside a welded assembly. Studio re-derives such a part's CFrame from the assembly root through the weld offsets once the tree is in the place; verification now allows a thousandth of a stud and a ten-thousandth in rotation, and still reports a part that landed anywhere else.
- A push no longer fails verification with "Velocity was not retained" when the physics engine recomputes a part's velocity after the tree is in the place, which it does for every part inside a welded assembly. Velocity, RotVelocity and the assembly velocities are engine state during verification; the files keep their saved values.
- A push no longer fails verification with "TexturePack was not retained" when Studio issues a different texture pack asset for a SurfaceAppearance, Decal, MaterialVariant or TerrainDetail than the one in the files. Studio derives that pack from the appearance's maps and can replace the id, for example when the files came from another place; verification now accepts whichever pack Studio holds and the next pull records it.
- Studio 0.741 connects again on Windows. Its build compares the package-popup flag with different instructions than 0.740, and Renium's scan for the notice patch recognised only the old one, so every Edit connection was dropped with "Studio package popup flag consumer is not unique" and the plugin reconnected in a loop until `rbx status` timed out. The scan now recognises every form the compiler uses for that comparison, and a Studio build the scan does not recognise no longer keeps Studio from connecting: the patch is skipped with a warning and package pushes keep using the dialog watcher.
- `rbx pf off` no longer fails with "Could not restore Studio processor affinity (Windows error 5)" and stays in `cleanup-pending` after a Play-session Studio exits. Windows keeps an exited process openable while another process holds a handle to it, and Renium's process identity check only compared the start time, so the exited Studio still counted as enrolled. Every identity check now treats an exited process as gone, which also drops it from `rbx pf show`.
- `rbx pf adv` and `rbx pf use` no longer refuse CPU, core and priority limits with "Profile memory limits need … more bytes than the protected system commit budget" on a machine whose commit charge is near its limit. The budget check now runs only when a memory cap would raise Studio's commit above its current usage; limits that add no commit apply as before.
- On Windows, `rbx ky` and `rbx ty` now use the game's virtual input like every other input command, so they report `inputMethod: "virtual"` and touch neither the cursor nor window focus. 0.4.5 had moved the pointer commands but left key presses and typing on the window path, which contradicted the input guide and made an agent stop a test to report it. A key can now be held for up to 60 seconds; the old limit was 2 seconds, and a longer request was silently shortened.

## 0.4.5 - 2026-09-29

### New

- On Windows, `rbx inp`, `rbx clk` and `rbx pr --world` now deliver mouse input through Roblox's own virtual input instead of posting messages to the Studio window. A move fires `MouseEnter`, `MouseMoved` and `InputChanged`, `Mouse.Target` follows the injected position, and ClickDetectors respond to an injected click, none of which the window-level path could do. The physical cursor and window focus are never touched, so the Play window no longer needs to be located, calibrated or shielded. Set `RENIUM_INPUT_OS=1` to get the old path back.
- `rbx inp`, `rbx clk` and `rbx pr` no longer fail with "hits CoreGUI" when a Roblox overlay such as the chat window or the player list covers the target. The plugin hides those overlays for the event, as a tester closing the chat would, and restores them when the input batch ends. A point under a top bar icon is delivered too, with that element hidden for the moment, and the result then carries `throughSystemUi` so an agent knows a player could not have clicked there. The Roblox menu button's corner is reserved by the engine itself and stays refused, and the error now says so.
- `rbx oc fetch --version N` downloads a saved version of the place from Roblox's version history (`rbx oc place history` lists them), so an agent asked about an older state can compare real history instead of guessing that stray place files on the machine are earlier versions.
- `rbx rev --path FILE --print` writes a file's saved history copy to stdout instead of restoring it, so an agent can diff or copy an older version without undoing later edits. Pass a `.renium/editor-history/<id>` entry as `--path` to pick an older copy.
### Improvements

- `rbx status` now reports `teamCreate` and `placeVersion` for the selected Edit place. `teamCreate` is true when the place is in a Team Create session, where Studio saves every edit to Roblox by itself, and `placeVersion` is the place's saved version number. Agents used to tell users their synced work was "not saved" without any way to check, so the agent guides now tell them to report work as synced and to read these fields instead of guessing.
- The agent guides now explain how saving and publishing differ from syncing, that an agent can reopen a closed bound place with `rbx ro` instead of stopping, and that a reopened cloud place should be compared in verify mode before Live Sync merges it. They also give the real filter syntax for `rbx bb` searches (`is:Class`, `tag:Name`, `Prop=value`) and say that an empty `rbx co` result means there are no messages. They also cover Windows PowerShell 5.1 quoting, MicroProfiler capture windows, keeping the capture id, and Creator Store inserts becoming project content under Live Sync.
- `rbx status` now waits while a Studio that was just launched is still opening its place. Right after `rbx ro`, it used to report at once that Studio had a different place open, because another Studio was connected while the launched one was still loading, and its verdict told the agent to run `rbx ro` again. The verdict now names the starting Studio and how long ago it launched, and `status -w SECONDS` keeps waiting for it up to that long. A closed Studio still reports immediately.
- `rbx go PATH` now walks to the nearest point of the target part's or model's bounding box instead of its pivot. A wide or tall model such as a tree has its pivot inside the canopy or trunk, so the character could not get within eight studs of it and `go` reported a failure after its timeout. `go --pos` still targets the exact point.
- The lifecycle guide now tells agents that when a collaborator in Studio still sees old behaviour on a Team Create place, the code is the suspect rather than the sync, and that `rbx oc fetch` downloads the cloud copy to check what it holds. An agent had told a user that a tester in Studio needed a publish.
- The agent guides now say that Play runs the game's real server code against the signed-in account's live data when Studio API access is on, and that agents should not make backup copies of a project because `rbx rev` and Studio undo already cover reverts. They also tell agents never to hand the user steps they could run themselves, such as how to undo their own work, and to do them or offer to instead. The playtest guide now says that console stacks naming `cloud_<id>` or `user_<name>` scripts come from installed Studio plugins, not the game.

### Bug fixes

- `rbx upd` no longer gets stuck on the old CLI version after Cursor or VS Code has already installed a Renium extension update since the editor was opened. The editor refused the next update with "Please restart VS Code before reinstalling Renium", and `rbx upd` treated that as fatal, failed to roll back, and then failed the same way every time after that. It now finishes the CLI and plugin update and tells you to restart the editor and then run `rbx upd apply --component extension`.
- `rbx upd` no longer fails on Windows with "Access is denied" while replacing the CLI's folder. Renium's audio helper processes, which the daemon starts from that folder, were still running and kept it locked. The updater now stops them before it swaps the folder or restores the old one, and the daemon starts them again on its own.
- `rbx l -`, `rbx lc -` and `rbx ck -` no longer fail with "got Unicode character U+feff" when the piped code starts with a UTF-8 byte order mark, which PowerShell adds to text it pipes. The mark is now ignored, as `rbx bb -J -` already did.
- `rbx go --pos X,Y,Z` no longer rejects a negative first coordinate such as `-330,300,1485` as an unknown flag, and the same fix applies to the model generator's `--size`. A value that starts with a minus sign used to be read as a flag.
- When Studio has a different place open than the one the project is bound to, the `rbx status` verdict now says that `rbx ro` opens the bound place, instead of only telling you to "open that place".
- `rbx cmp --full` no longer reports differences that no edit made. Comparing a saved place with a project listed hundreds of them: the cached collision data Studio recomputes for every mesh, weld constraint state, the deprecated collision group id Studio derives from the group name, an explicit `InputSink` value equal to its default (the reflection database knows that property only under its serialized name), `Lighting.Technology` on a place Studio had already moved to Unified lighting (Studio keeps the old value in the file for rollback and shows Unified either way), engine `RBX_` migration attributes, hidden fields such as `TextChatService.IsLegacyChatDisabled` that a project never captures, and instances with `Archivable` off, which a saved place never contains. The result now skips all of these and counts them under `engineManagedProperties`, `notCapturedProjectProperties` and `unsavedProjectInstances`, so real changes such as script edits, collision groups and `Workspace.SignalBehavior` stand out.
- Live Sync now starts when the project files hold a rig or another model with constraints that Studio does not have yet. Pushing such a tree made the engine settle its constraint attachments after insertion, the change tracker counted those writes as Studio edits made during the import, and every attempt ended with "Studio changed Workspace while native import was staged; retry the sync". Writes to a tree the import itself inserted are no longer counted.
- `rbx pl` and Live Sync no longer fail with "Studio native Workspace snapshot contains N instances; expected N+1" on places with an R15 rig. Studio adds a `Status` object under such a rig's Humanoid and never saves it, whatever its `Archivable` value, so Renium counted one instance more than Studio serialized. Renium now leaves `Status` objects out of exports and change tracking, as it already did for touch transmitters. Agents used to work around this by deleting the object from the user's place.

## 0.3.15 - 2026-09-28

### Improvements

- `rbx l` now loads a ModuleScript's current source when you run it with Studio stopped. A module that changed since an earlier run, through Live Sync or an edit in Studio, returns its new version, not the version from the first run that required it. Edit-mode code runs inside Renium's plugin, which stays loaded between runs, and Roblox keeps each `require` result for as long as the plugin is loaded. Each run now has its own `require`. A module required twice in one run still returns one table, but nothing carries over to the next run. Cyclic requires and modules that return nothing raise the same errors as in Roblox, and requiring by asset ID still goes through Roblox. During Play, `rbx l` and `rbx lc` still use the running game's own `require`, so they share the modules the game has already loaded.

### Bug fixes

- Resizing the Renium widget around the width where its settings rows switch between side-by-side and stacked no longer fills Studio's Output with "Maximum event re-entrancy depth exceeded for Object.AbsoluteSizeChanged" or makes the rows flicker. Switching layout changed the rows' height, which showed or hid the list's scrollbar and changed their width again. The widget now switches layout at most once per frame, and a stacked row needs 12 extra pixels of width before it goes back to side-by-side.

## 0.3.14 - 2026-09-27

### Improvements

- The daemon now gives memory back to the system about a second after a pull, push or Live Sync cycle finishes, so after pulling a large place it sits idle at about 70 MB instead of about 290 MB and no longer grows with repeated pulls. The daemon's worker threads used to keep memory that had already been freed until they ran again, which could take indefinitely while the daemon was idle.
- Five minutes after the last pull, push or Live Sync activity, the daemon now also drops the caches it keeps to make back-to-back syncs fast. After a Live Sync push of a large place, idle memory falls from about 190 MB to about 75 MB. Most of that memory is the parsed copy of the project's `.renium` store files. The other caches are the project layout and the copy of the last Studio export. The first push or pull after a break like this reads the stores again, which takes well under a second, and a pull transfers unchanged services from Studio again.

### Bug fixes

- `rbx pl` and the first comparison when Live Sync starts no longer hang forever on computers with a single CPU core, such as small cloud VMs and some containers, or when `RAYON_NUM_THREADS` limits the daemon to one worker thread. The pull kept its only worker thread busy waiting for results that needed that same thread to run, so it never finished and showed no error. It now completes with any number of threads.
- The extension on Intel Macs and Linux ARM64 uses its bundled `rbx` again, so it no longer needs a separately installed Renium CLI to run commands. The 0.3.13 packages for those two platforms put `rbx` in the folder for a different processor, so the extension never found it. Windows, Linux x64 and Apple Silicon packages were not affected.

## 0.3.13 - 2026-09-27

### New

- `rbx report -m "what went wrong"` compiles a bug report for the Renium developer: the doctor checks, Studio status, the project file, the daemon log tail, recent crash reports and the last `rbx` commands with their output taken from the project's Codex or Claude Code transcripts, written to `.renium/reports/<ID>/` plus a zip, with home paths and key, token or password values masked. It prints the report ID and a GitHub issue link to attach the zip to. An agent that hits a Renium failure is told to run it and hand the user the ID.
- The daemon keeps a rolling log (`logs/daemon.log` beside its discovery file, 8 MB with one rotation) with one line per request, its duration and outcome, so a report shows what Renium did before a problem.

### Improvements

- `rbx access read TARGET PROPERTY [TARGET ...]` reads one property from several instances in one call and under one approval, up to 64 per call, and returns a `results` list with each path, class name and value. Reading the Status of every PackageLink in a place used to take a separate `read` and `approve` for each package.
- `rbx access` describes every argument in `--help`; TARGET, PROPERTY, `--ords`, VALUE, FUNCTION, ARGUMENTS and REQUEST_ID used to be blank.
- `rbx bg SERVICE TARGET PROPERTY` takes the property as a plain word after the target; `-p PROPERTY` still works, and with a flag selector such as `-i ID` or `-n NAME` the one free word is the property. A property written without `-p` used to be rejected, for example with "the following required arguments were not provided: --property".
- `rbx pp` and `rbx pu` wait up to 120 seconds by default instead of 20, and `--timeout` accepts up to 600 seconds. Publishing a large package used to fail every time with "Package operation did not finish before the deadline" or "Studio helper exceeded its 19989ms deadline", and `--timeout 60` was rejected with "Package timeout must be >0 and <=20s".
- `rbx init` in a folder that holds a Rojo project converts its `*.project.json` into `renium.project.jsonc` instead of writing a starter project beside it, so a Rojo project moves over with `rbx init` and `rbx lon`. `rbx ir` takes the Rojo file or folder as its argument (`rbx ir --preview`, `rbx ir default.project.json --apply`), writes the agent guides together with the project, and reports an existing identical file as unchanged instead of demanding `--force`. `rbx ir --project FILE` used to stop before converting anything.

### Bug fixes

- A project tree node named `StarterPlayerScripts` or `StarterCharacterScripts` under `StarterPlayer` builds that class when it declares no `$className`, as it does in Rojo, instead of becoming a Folder that Studio ignores; converted Rojo projects also carry the class explicitly.
- `rbx ro` and `rbx so` no longer fail on Windows with "Could not protect Studio activation: A dynamic link library (DLL) initialization routine failed. (os error 1114)" when Studio is still running its loader at launch. The launch guard retries a module snapshot that Windows briefly reports as unreadable, recognizes its own image under another spelling of the same path, and repeats the protection call instead of giving up on the first transient failure.

## 0.3.12 - 2026-09-26

### Bug fixes

- Live collaboration no longer loses a file saved while a change from another participant arrives for it. The mirror used to write the remote content over the pending save; it now merges the save with the remote change line by line (a line both sides changed keeps the local version) and shares the merged result.
- A collaboration participant can no longer write outside the shared project: a document key that leaves the project folder (`../x`), names another drive, or targets `.git` or `.renium` is refused and logged instead of written.
- Saving a file the project does not share (such as an `.env` in the project folder) no longer sends it to collaborators; only files under the configured project inputs and the recognized root files travel.
- A text-like file that is not valid UTF-8 (for example a Latin-1 `.txt`) is shared with its original bytes instead of arriving empty.
- `rbx publish` through Studio's own Publish command reads the result only from the log of the Studio it triggered, so a second open Studio publishing at the same time can no longer be reported as this place's success or failure.
- Writing a place or model no longer fails with "Property type mismatch: Expected Workspace.SimulationRate to be of type Float32, but it was of type Float64" (or any other number stored wider or narrower than the reflection database declares, as Studio does for several properties). Every export, build, publish and native import now converts such values to the declared width, so a single property can no longer abort the whole file.

## 0.3.11 - 2026-09-25

### New

- `rbx oc key add NAME` stores an Open Cloud API key once per user, read from a hidden prompt and kept DPAPI-protected on Windows or in the Keychain on macOS; every `rbx oc` command uses the stored default when the environment variable is unset, `--key NAME` picks another, and `key list`, `key use` and `key remove` manage them. The key never appears in arguments, project files or listings.
- `rbx oc games [NAME]` lists the experiences a key can reach (its scoped universes plus the public experiences of the key's user and their groups) and finds one by name ignoring case, emoji and punctuation; `rbx oc fetch NAME -r DIR` downloads its root place and imports it into a project in one step.
- `rbx lst --details` and `rbx lon --details` list every first-connection conflict with the properties that differ and both values instead of three names and a count.
- Mute or unmute Studio audio, or opt into muting only while its window is unfocused, from `rbx audio` or the editor's Studio Audio menu. A persistent global setting covers current and newly opened windows and is editable by agents. Project sounds and volume levels are unchanged.
- Publish places from Studio with `rbx publish`, or build and upload project files with `--open-cloud`; the editor includes a publish preview and confirmation.
- Agents find Renium after a fresh install: `rbx setup` (run by the installer) writes a short note into the global instruction files of installed agents (Claude Code, Codex, Gemini CLI, OpenCode, Windsurf) that explains `rbx` and points to `rbx init`; `rbx --help` opens with the same hint, and the editor extension offers to initialize a folder that has no project instead of creating one silently.
- Approved protected Studio function calls, including ordered batches of up to 32 calls with exact approvals and partial-failure results.

### Improvements

- `rbx status` names a Studio that could not open its place and gives Studio's reason (for example, the signed-in account cannot edit it) instead of reporting that no Renium plugin connected.
- `rbx plugin process PID` also reports whether the process is Roblox Studio, when it started and why it could not open its place; `--terminate-studio --started-unix TIME` closes a Studio a plugin launched and refuses any other process that reuses its PID.
- The bundled Roblox reflection database now matches Studio 0.740: 32 new classes (Path3D, ViewportCamera, AnimatedImage, MemoryStoreDistributedCounter, ...) and enums such as `DistanceAttenuationMode` are known, so `rbx cmp` and captures name them instead of failing or storing numbers; a store written with an enum number still compares equal to the named value.
- `rbx publish` from Studio runs Studio's own Publish to Roblox command when the place refuses `SavePlaceAsync` (no Save Place API), waits for Studio to log the result and reports the new version; it no longer needs a stored API key or manual publishing for such places.
- The Studio plugin's sources are `.luau` files.
- Native function discovery follows Studio's reflection dispatch and receiver relationships across relocated layouts, with verification on Windows and Apple Silicon.

### Bug fixes

- Store commands such as `rbx bem` no longer fail with "Failed to stat ...\src\<Service>\__roblox_sync_settings.renium" when the project folder or working directory is given as a Windows short path (`rbx -r C:\Users\SUPERW~1\...`); the short path is expanded to the long form the project is registered under, so the store in `instances/` is found.
- Several agents or editors working in one project while Studio also changes no longer get "changed on both sides" reviews for files only one of them edited. A reconcile that pushed to Studio and then failed used to leave its own push looking like a Studio edit, and the next reconcile reported every pushed file as a conflict.
- Files edited while Live Sync reconciled now reach Studio. The reconcile used to record them as already synchronized, so those edits stayed only in the files.
- Live Sync keeps working while files change continuously. A reconcile or Studio pull that races a file edit retries quietly instead of failing with "Project files changed while Studio export was running", and a store Studio changed is merged with edits made to other instances in it meanwhile.
- `rbx bs` and `rbx ba -p` store composite property values in their typed form, so `Size = {"x":6,"y":1,"z":6}` becomes a Vector3; a value that is not the property's type is rejected. An untyped value used to be stored as a table and stop every later push with "Vector3 expected, got table".
- A push into a place whose service roots lack the project's attributes (for example a fresh or empty place) no longer fails with "Studio did not retain native supplemental properties"; service-root attributes are now written after the native import, which applies only their properties.
- Commands run by a plugin that holds a Studio place lease no longer fail with "The running daemon did not confirm exclusive Studio ownership"; the daemon now confirms the lease after verifying it against the place.
- `rbx oc --key-env NAME` no longer falls back to the stored default key when `NAME` is unset; only the default `ROBLOX_API_KEY` does, so a caller that names its own key never runs with another one.
- A push that adds an instance Studio refuses to create for plugin code (such as `Noise`) now names the instance and the reason instead of "Native insertion is missing an expected root".
- Saved fields that no plugin API exposes (`Lighting.Technology`, `Workspace.StreamingMinRadius`, `Players.BanningEnabled`, `ServerScriptService.LoadStringEnabled`, `Terrain.GrassLength`, `Path2D.Transparency`, ...) now sync both ways: native captures carry them, so pulls and Live Sync reconciles compare them and correct a stale file value, and a push writes a changed one through the native property writer without an approval, as these are ordinary settings a user can change in Studio. A field that still cannot be written is returned as `unsupportedProperties` with the reason and a warning on stderr, instead of being dropped silently or failing the push as "not retained".
- The daemon no longer deadlocks when a pull, push or property command arrives while Live Sync is applying a Studio change; every command on that daemon, including Luau runs on another Studio, used to hang until the daemon was restarted.
- `rbx l` gives up with a timeout error once its own limit plus the Studio connection wait has passed instead of waiting up to thirty minutes for the daemon.
- AudioEmitter and AudioListener custom attenuation curves (`DistanceAttenuation` and `AngleAttenuation`) now sync: a push applies them through the engine's curve setters and a pull reads them back, instead of silently skipping them as unreadable while the files kept the curves.
- A deprecated property that Studio no longer reports (such as `CollisionGroupId`) no longer fails a push or a Live Sync start as "missing from Studio" when the project files still carry it.
- Studio audio control and other per-process features no longer fail with "Could not read the executable path" on Studio windows whose image Windows cannot express as a drive-letter path; the native path is used and mapped back to a drive letter.
- A push no longer reports a property Roblox never saves (such as `VRService.GuiInputUserCFrame`) as "not retained" when the project files lack it.
- Pushing a place whose MeshParts share names no longer stops with "Mesh geometry target path changed" when Studio orders those siblings differently from the files; the native geometry write now targets the part by its live position.
- Auto audio always unmutes the focused Studio window, including after reopening or controller restarts. Windows suppression no longer leaves a persistent mixer mute behind.
- A script whose files hold the legacy `Disabled` flag no longer conflicts with Studio's `Enabled`, and a property the reflection database does not know yet no longer conflicts when only Studio reports it; a first connection that differed only in those ways starts without review.
- On macOS, a Studio that Renium launched no longer locks, warps or hides the pointer while it is not the active application. A Play session that captures the mouse takes it only once the user switches to Studio and releases it when they switch away.
- Live Sync retries a reconcile that failed because files changed while Studio was exporting, with backoff, instead of staying on "Sync failed" until the next file edit; a manual retry also triggers it.
- A command run outside a project no longer creates a project file and agent guides in that folder; it reports that no project was found and how to create one. Only `rbx init` and an explicit `-r DIR` create projects.
- Terrain Live Sync stays attached to the correct Edit session during Play and automatically recovers replaced relays and failed attachments, including after daemon or helper updates.

## 0.3.10 - 2026-09-20

### New

- Every store command takes its target the same way: a positional name or dotted path (`rbx bs Workspace Lobby.Door -p Anchored --bool true`, `rbx br Workspace Lobby.OldPart`), `-i ID`, `-x INDEX`, `-n NAME` or `-c CLASS`. `mv`, `cp`, `rn`, `rm`, `upl`, `mep` and every parent option (`-I`) accept a dotted path where they took only a settings ID.
- `rbx bg` and `rbx bs` with no target address the service itself, so `rbx bg Workspace -p Gravity` works like `rbx in Workspace`.
- `rbx f` scopes a search to one subtree with `--path` or `-I`; `-I` takes an ID or a dotted path.
- Native mesh writes: after a MeshId is written directly, Renium cooks the mesh so the part renders at its saved size instead of the mesh's native scale.
- A `fast` Cargo profile (`cargo build --profile fast`) builds without link-time optimization in less than half the time of a release build.

### Improvements

- Text output is cheaper for agents: paths print as one dotted string with `[n]` ordinals (the same form path arguments accept), ambiguous-match lists share one path and repeat only id and ordinal, single-precision numbers print short, full records hide engine-recomputed properties unless `-F props` asks for them, console entries drop the unix stamp and use print/info/warn/error, script grep groups hits by file, and `rbx clients` drops channels and ports.
- Which properties take part in a comparison is decided in one place for equivalence checks, retention reports and merges, so a value never counts as equal in one and different in another.
- The reconcile engine is split into modules by concern.

### Bug fixes

- A Studio launched in the background stays in front once the user selects it, even while it is still settling.
- The viewport camera can move while a native sync is staged; Workspace.Camera changes no longer abort the sync.
- Live Sync starts when Studio and the files hold the same new instances in a different order; duplicate new instances pair by their data, and only a genuinely ambiguous pairing is reported.
- Merges no longer duplicate an instance both branches added under the same id, and engine-recomputed properties (VertexCount, Unscaled sizes, CFrame0, Decal ColorMapContent, RBX_ attributes) never conflict.
- Native root writes locate their instance by live path, and Roblox-internal attributes are left to Studio.
- File-only property names (WorldPivotData, InitialSize, FluidFidelityInternal) compare under their logical names, so a model import no longer reports false differences.
- ScrollingFrame.CanvasPosition is treated as engine state; the Studio reopen target survives daemon restarts; a root place file is preferred.
- Guide examples and the CLI accept `-r` before the command name, and the guides are embedded in the executable so a stale copy on disk cannot block commands.
- The build cache stays small: line-table debug info only, no debug info for dependencies, no incremental release cache.

## 0.3.9 - 2026-09-17

### New

- Live collaboration: `rbx collab start` shares a project's files as one live document and prints an invite; `rbx collab join` fills a folder from it. The room runs on the host through a Cloudflare quick tunnel, or on a relay that keeps the room and its history. `rbx collab relay deploy` publishes that relay to a free Cloudflare account in one command and makes it the default.
- The VS Code extension gained a Collaboration view with participants and the invite link, Start, Join, Leave and Copy Invite commands, a status bar item, and other participants' cursors and selections drawn in open editors.
- When no Studio runtime connects, the error and `rbx status` now say why: Studio closed, plugin missing, plugin needs a Studio restart, plugin not connecting, or a different place open.

### Improvements

- The Studio panel lays itself out by its size: a single row with icon buttons when small, the card and header when there is room, and settings rows stack when the settings window is narrow.
- Connect, Disconnect and Cancel are one power button whose color carries the state.
- Building from source now requires the current stable Rust; the old-toolchain check was removed.

### Bug fixes

- The Studio plugin could wait forever for the place to report itself loaded and never show its toolbar or connect. It now starts once the place settles.
- Studio process ages are read correctly on macOS.

## 0.3.8 - 2026-09-17

### New

- `--name` and `--class-name` combine into one selector in store commands.
- `rbx bb -J` accepts inline JSON as well as a file or stdin.
- Pulling or importing into a folder that does not exist yet creates it.

### Improvements

- Live Sync keeps working on Studio builds where the Terrain undo hook cannot be installed (Studio 0.739 and later). Cancelled recordings restore Terrain explicitly after Studio's own undo, so correctness no longer depends on that hook.
- Multiplayer tests keep waiting while the server and clients are still connecting, and close test windows that never connected.
- The agent guide tells agents to fix and rerun malformed commands, read each guide once per session, keep query results small, and fix defects they find instead of reporting them.

### Bug fixes

- Stores written by `rbx pi` no longer make Live Sync re-apply every mesh, fail verification on fields Studio never exposes, or report differences for CollisionFidelity and ClockTime the store never held.
- A failed Live Sync restore no longer replays on every command; the status reports the error once until the next `lon`, `rp` or `dp`.
- Long pushes no longer lose their Studio transaction while native writes run, and native MeshId and SourceAssetId values Studio already holds are not rewritten.
- Identical sibling parts no longer fail with "Could not uniquely identify".
- Place and model exports keep scripts disabled, and place and model imports read `Disabled` back.
- `rbx ba --no-parent` on a populated store adds the instance under the service root, as documented.

## 0.3.7 - 2026-09-15

### New

- `rbx pi` imports a saved RBXL/RBXLX place into project files without Studio.
- `rbx bep --base ORIGINAL.rbxl` rebuilds a place on top of its original file, keeping every service the project does not sync.
- Pulling or importing into an empty folder with `-r` creates that folder's own project instead of writing into a parent project.
- Every CLI argument is described in command help, and help is shorter.
- CLI output is compact by default; Luau string-keyed tables come back as JSON objects and error traces are trimmed.

### Improvements

- The daemon returns freed memory to the OS promptly. Heavy push and pull sessions now hold about 300 MB instead of 850 MB.
- Pushes skip work Studio already reflects, and the verified push proof survives while Live Sync is running.
- Full pushes no longer reset properties Studio cannot reset.
- Studio launched by Renium keeps its remembered window size and maximized state without taking focus.
- Undoing a sync keeps your selection instead of selecting the restored instances.
- On macOS, Studio's package modification notice is disabled when the plugin connects.
- Every privileged daemon request must be signed.
- The snapshot workflow, undocumented commands, hidden tuning knobs and pre-0.3.2 migrations are removed.

### Bug fixes

- Pulls no longer fail with "Unsupported attribute binary value" on BrickColor, Font, ColorSequence and NumberSequence attributes, and pushes accept those attributes again.
- Targeted pushes (`ps -i`) remove attributes deleted from the store and never assign one settings id to two instances.
- Instances inserted natively under a service keep their project identity, so renaming or moving them by id no longer duplicates them.
- Filtered pushes record native insertions without change tracking, fixing "Native insertion is missing an expected root", and failed import sessions are released on rollback instead of hitting "Too many active native import sessions".
- Whole-service upserts (`ps -u`) send values only for project-created instances, so they no longer take minutes on large services.
- Instances moved out of a subtree that is deleted in the same push are moved before the delete.
- `cp` clones script sources, `rm -R` keeps descendants, `cr` stores property names and qualified references, `ip` picks unique init stems and accepts dotted imports.
- `cmp` ignores the viewport camera placement.
- Model imports accept typed numbers, write scripts under the source root and store scalars the way pulls do.
- macOS package pushes no longer resolve the wrong sibling.
- Same-named new roots import natively, and pushes into an emptied place succeed.
- Legacy migrated properties, engine migration flags and forced text wrapping compare correctly during verification.
- Native import tag announcements and mesh re-applies stay out of the change journal.

## 0.3.6 - 2026-09-13

- Windows package warnings no longer interrupt Renium; package links remain intact.
- Studio opens without stealing focus and can still be brought forward manually.
- More reliable screenshots, place targeting and Explorer property editing.
- Improved sync and import fidelity for Lighting, models, constraints, attributes and references.
- Rollback no longer moves objects with missing parents to service roots. Internal recovery errors stay out of Studio Output.
- Per-client network delay and jitter support up to 1000ms on compatible Studio builds.

## 0.3.5 - 2026-09-12

### Sync and Studio

- Faster pushes for large places, small changes, and projects that haven't changed.
- Terrain sync preserves materials, water and collision data on Windows and Apple Silicon Macs, including Live Sync and Undo/Redo.
- More reliable Live Sync through rapid edits, reconnects and playtests, including with several places open.
- Interrupted pushes preserve newer Studio edits.
- Studio opens behind your active app. Starting and stopping multiplayer tests keeps your keyboard focus.

### New tools

- Capture frame timing, memory and MicroProfiler data with `rbx perf`.
- Simulate lag and packet loss per client with `rbx net`.
- Read and edit supported protected properties with `rbx access` on Windows and macOS. Ask mode is the default.
- Compare complete RBXL/RBXLX files with another file or your project.
- Recordings include a frame overview; inspect individual frames with `rbx rf`.
- Check Luau syntax without running code using `rbx ck`.
- Add custom commands with `rbx plugin new`.

### Projects and editor

- Instance stores move to project-level `instances/`, keeping script folders clean. Existing projects migrate automatically.
- Optional `src/client`, `src/server` and `src/shared` mappings support different project layouts.
- Clearing Explorer search restores the tree instead of getting stuck on Loading.

## 0.3.4 - 2026-09-03

### Roblox packages

- Editing inside a linked package automatically marks it Changed and reports the package path, while keeping its PackageLink intact.
- `rbx pd` marks a package Changed, `rbx pp` publishes its changes, and `rbx pu` discards local changes and updates to the latest published version.
- Package actions work directly on Windows and macOS without selecting instances, opening dialogs, moving windows, or taking input focus.
- Package roots remain protected during sync, including duplicate names, nested packages, rapid edits, retries, and full or filtered updates.
- Discarding package changes restores the published contents instead of only clearing the Changed marker.
- Failed package edits restore the original properties and script source before returning the package to Up To Date.
- Renaming or repositioning a package root remains a normal local override instead of being mistaken for changed package contents.
- Removing a PackageLink is now consistently named **Unlink Package** and remains an explicit `rbx upl` action.

### Live Sync and Studio targeting

- Live Sync reports packages it marked Changed so publishing remains an explicit choice.
- Daemon and Studio restarts reconnect to the exact saved local file or published place, even when several Studio windows are open.
- Direct editor commands return compact results while preserving package-change warnings and actionable errors.
- Script verification accepts Studio's normal line-ending conversion without hiding real source differences.
- Rapid file replacements wait through brief Windows file locks and sync the final saved revision.
- Expected command failures stay in Renium's result and logs instead of filling Studio's Output.
- Studio status lists the available sessions when a project can't select one unambiguously.

## 0.3.3 - 2026-09-01

### Studio sync

- Rapid Studio edit bursts settle into one complete pull instead of saving an intermediate state.
- Live Sync status and pull acknowledgements stay attached to the Edit session while Play starts, runs, or disconnects.
- Entire package roots can be replaced or removed normally while direct `PackageLink` edits remain protected.
- Sync retries when Studio changes during an update, while conflicting project-file edits remain untouched.

### Playtests

- Play status follows the real session in the selected Studio window, including delayed starts and sessions whose server connects before the client.
- Stop waits for the actual client and server to finish without reporting a timeout after Studio has returned to Edit mode.
- Repeated start and stop commands finish or reuse the current session instead of creating overlapping tests.

### Place inspection

- Closed RBXL and RBXLX files can be searched directly with `rbx q` without opening Studio.
- `rbx cmp` compares every projected script with the current project and reports changed, missing, and extra scripts.
- Script comparisons ignore line-ending-only changes and duplicate sibling order.

### Agent workflow

- Live Sync status stays compact unless detailed diagnostics are needed.
- Renium updates run only from an update notice or an explicit request.
- PowerShell examples now cover Luau strings containing apostrophes.

## 0.3.2 - 2026-08-31

### Sync safety

- Reconciliation updates only content that actually changed, including after Studio or the daemon restarts; one edit no longer replaces unrelated place content.
- Independent Studio and project-file edits are combined, while true overlaps remain untouched until a side is chosen.
- Package links and package-owned trees stay protected during ordinary pulls, pushes, moves, renames, deletes, retries, and interrupted syncs.
- Duplicate-named instances, cross-service moves, new and deleted scripts, properties, attributes, tags, and references keep the correct identity in both directions.
- Full pushes finish without hanging or repeating the same work, and commands that require approval are rejected before Studio is contacted.
- A completed sync no longer returns as a false pending Studio change after Studio reconnects.
- Live Sync stays attached to its exact project and Studio place after restarts, and a second project cannot take ownership of the same place.
- Fast create, move, edit, and delete bursts no longer leave stale Studio tracking or false reconciliation differences.
- Cross-service object references resolve correctly when their target is unique and report a clear conflict when it is ambiguous.

### Performance

- Small Live Sync edits update only their affected instances instead of exporting an entire service or rebuilding the place.
- Clean daemon restarts resume from the saved common state without rereading unchanged Studio content.
- Full pulls, no-change pushes, and source-only pushes skip redundant decoding, transfer, and verification work.
- Large services reuse decoded project data and resolve script paths directly, keeping create, delete, and source edits responsive.

### Performance testing

- Studio performance profiles can constrain CPU, processor cores, memory headroom, and priority without changing FPS or taking input.
- Built-in device tiers provide quick degraded-performance tests and are offered only when the current computer can enforce them.
- Custom profiles can be saved, inspected, replaced, and removed with short `rbx pf` commands.
- Active profiles follow replacement Studio processes and survive daemon restarts; turning them off restores Studio's original processor and priority settings.
- Windows applies and verifies the limits directly. macOS and Linux report the feature as unavailable instead of claiming unsupported controls are active.

### macOS

- Renium now uses the installed Roblox Studio app directly instead of creating a separate Renium Studio copy.
- Studio updates are detected and the Renium helper is reapplied to the official app when needed.
- Pulling and exporting no longer opens the macOS Export Place save panel or repeatedly asks for file access.
- Background Studio automation stays behind the user's other apps and avoids activating, resizing, or taking over global keyboard and mouse input.
- Local-place reopening, recovery prompts, and package-change dialogs are handled without changing the selected project or losing the connected session.

### CLI and installation

- Studio, Live Sync, pull, and push commands consistently use the same connected runtime after reconnects.
- macOS setup and updates install a matching CLI, Studio plugin, helper, guides, and editor bundle.
- Command output remains compact and stable, including consistent spacing for scripts and filters that parse it.

## 0.3.1 - 2026-08-29

### Sync safety

- Small edits update only the affected Studio instances instead of rebuilding unrelated place content.
- Packages and their links remain intact during ordinary sync, reconciliation, moves, renames, deletes, and failed updates.
- References continue pointing to the same instances after cross-service moves and renames.
- Duplicate-named instances and reused internal IDs remain distinct instead of being merged, replaced, or duplicated.
- A failed or interrupted transaction leaves the previous Studio state intact and can be retried safely.

### Reconciliation and Live Sync

- Independent Studio and project-file edits are combined automatically; only overlapping changes require a choice.
- Creates, deletes, moves, renames, properties, attributes, tags, and script edits sync reliably in both directions.
- Pulls no longer turn unchanged place content into thousands of false Live Sync changes.
- Live Sync uses the selected project consistently and resumes cleanly after Studio or the daemon reconnects.
- Missing script files, `init` scripts, plugin scripts, and parent-sensitive instance classes keep their intended Studio structure.

### Performance

- Large-place pulls, cross-service moves, reference repair, and file publishing avoid reprocessing unchanged data.
- Bridge payloads are compressed and reused when safe, reducing repeated transfer and decode work.
- Small Live Sync edits no longer fall back to full-place reconstruction.

### Fidelity

- Round trips preserve package IDs, unknown properties, special Roblox value types, MeshPart sizing, Lighting settings, MaterialService settings, hierarchy, attributes, tags, scripts, and references.
- Editor property names map to the correct Studio properties instead of creating transport-only differences.

### Studio and editor reliability

- Background Studio automation no longer brings Studio to the front, resizes it, or takes over keyboard and mouse input.
- Every project command uses the same active Studio connection, avoiding false “no Studio connected” results.
- Custom and isolated daemon ports start and connect to the same intended session.
- Windows installs a native `rbx` launcher while keeping the command-file fallback available.
- Console output keeps stable spacing after labels so existing scripts and filters continue to match it.

## 0.3.0 - 2026-08-26

### Agent commands

- Commands return compact one-line results by default. Use `--output-mode pretty` only when expanded JSON is useful.
- Command help shows short runnable examples without daemon, bridge, or protocol options.
- Saved-data edits rely on Live Sync when it's active instead of repeating the same edit with a manual push.
- Update notices use the short `rbx upd` command.
- Luau can be piped through standard input, and sourcemap reads can use the existing cached map without rebuilding it.
- Explorer searches stay inside the selected service or subtree instead of returning unrelated project instances.

### Live Sync

- Reconcile starts without a direction choice when edits are independent. If both sides changed the same content, choose the version to keep once and Live Sync finishes starting automatically.
- A conflict choice applies only to that overlap; the saved reconciliation policy remains unchanged.
- CLI conflicts return both resolution commands directly; checking Studio's UI isn't required.
- Verify mode compares Studio and project files without changing either side or starting live writes.
- Existing `studio`, `editor`, and `none` startup settings migrate to the matching reconcile or verify behavior.
- Independent script edits from Studio and project files merge against their last common version. Overlapping edits stay pending, and CRLF/LF differences don't create conflicts.
- Studio source, hierarchy, duplicate-name, and sibling-order changes wake Live Sync without waiting for a full rescan.
- Settings changed in the Studio plugin while disconnected are delivered after reconnect; untouched plugin settings don't replace editor settings.

### Explorer

- Large searches show results quickly and keep loading ahead of fast scrolling instead of leaving blank gaps.
- Expanding and collapsing large trees responds faster without reloading work that's already available.
- Clearing a search no longer expands unrelated instances or moves the scroll position backward.
- Search help opens only when starting a search, and search navigation icons display consistently.

### Packages and sync safety

- Package contents can sync without replacing the existing `PackageLink` or losing the package relationship.
- `PackageLink` instances are read-only during normal add, copy, move, rename, property, import, and delete operations. Package desync remains an explicit command.
- Package changes are confirmed after a successful push on Windows and macOS without taking over keyboard or mouse input.
- A failed native import restores the original Studio tree; failed rollback data remains available instead of being discarded.
- Settings files changed during a prepared Studio update are detected before the update can overwrite newer edits.
- The Studio plugin no longer shows the extra editor-sync undo notification.

### Configuration

- Renium settings can be listed, read, and changed through the short `rbx cfg` command.
- The settings list includes current and valid values.

### Open Cloud

- Open Cloud can query analytics, manage game events and experiments, and configure personalized thumbnails.
- Multi-image thumbnail uploads and repeated array parameters are sent intact, and experiments can be started without request-body failures.

## 0.2.9 - 2026-08-22

### Agent commands

- Every automation operation is available as a direct top-level `rbx` command. Context IDs, the `rbx a` layer, command payload files, and manual daemon setup are no longer part of normal agent workflows.
- Short command names are the canonical agent interface, while descriptive names remain available for people using the CLI directly.
- Command help includes short examples for every operation and keeps descriptive aliases pointed at the same examples.
- Studio commands start or reuse the shared connection, select the project and place, and handle required workflow confirmation themselves.
- Image uploads with an explicit user or group owner can use Open Cloud directly without opening Studio.

### Updates

- Every agent command checks for a newer Renium version through one shared five-minute cache and prints a short update command when one is available.
- Failed update checks also respect the five-minute cache instead of retrying on every command.
- Generated agent instructions recommend keeping Renium current and rereading the instructions after an update.

### Open Cloud

- Native Open Cloud commands use Roblox's current request formats for assets, passes, badges, localization, servers, thumbnails, memory stores, Creator Store, advertising, experiments, events, and configuration.
- Pagination uses the correct token and limit fields for each Roblox endpoint.
- Creator Store search supports current page tokens, verified-creator filtering, price limits, and audio-duration filters.
- Multipart uploads and asset-version rollbacks send files and form fields in the formats Roblox expects.
- Public read operations can use `--anonymous`; authenticated permission failures remain visible instead of silently retrying under a different identity.

### Live Sync and agent commands

- Live Sync remains enabled when the shared daemon is replaced and resumes when the project is used again.
- Agents can rely on Live Sync after an edit instead of sending the same change with a separate push command.
- One-off file pushes accept paths directly, such as `rbx ps src/StarterGui/Menu.client.luau`.
- Successful push commands return only useful results instead of repeating paths, targets, direction, and selection details from the command.
- Project agent guides refresh when their contents change, including changes published under the same Renium version.

## 0.2.8 - 2026-08-22

### Live sync

- Studio edits wake live sync immediately instead of waiting for a polling interval.
- Files-to-Studio creates and deletions reach Studio sooner without scanning unrelated instances.
- Long Studio change waits leave the other bridge channel available, so Explorer edits and automation commands can run while live sync is idle.
- Pulls and pushes wait for the complete Studio connection and cancel stale change waits when needed instead of failing during a partial reconnect.
- Auto-connect keeps using its fast retry period after an unexpected disconnect.

### Explorer

- Creating, editing, or deleting an instance from the editor starts or reuses the Studio connection and reports an error if Studio did not apply the edit.
- Empty service roots accept their first child, and deleting the last child keeps the service ready for later edits.
- Multiple instances with the same default name remain separate and sync in creation order.
- Opening the add-instance menu no longer changes the selected node's expanded state.

### Project state

- Importing snapshots rebases the live watcher to the imported files instead of treating the import as new editor work.

## 0.2.7 - 2026-08-21

### Updates

- Updating the Studio plugin now asks how to handle each connected local place: leave it open, save and close it, or terminate it without saving. The choice can be remembered for later updates.
- Places closed for an update reopen at the same local file or published universe and place after the update succeeds or rolls back.
- Saving a local place before an update includes its live unsaved changes without opening Studio's save dialog or taking keyboard and mouse input.
- Direct Studio close commands require an explicit save or terminate choice instead of guessing what to do with local work.

### Studio automation

- Luau commands, waits, and movement return their results through Renium without adding automation messages to Studio's Output.
- Project instructions refresh when the installed Renium version changes, and agent commands stop once to request a reread before continuing with changed instructions.

## 0.2.6 - 2026-08-21

### Live sync

- Live sync now watches project files in the shared Renium daemon, so editor commands and direct `rbx` use the same pending work, retries, and Studio connection.
- File edits made while Studio or the editor is disconnected remain pending across daemon restarts and are sent when live sync starts against the matching place again.
- Nearby saves, directory changes, renames, deletions, new source roots, nested projects, and project configuration changes are collected into complete pushes instead of partial or repeated syncs.
- Transient connection failures retry with a bounded delay, while permanent failures keep the affected files pending until they are edited or explicitly retried.
- Starting live sync clears a pause left by an interrupted editor session, and stopping it also stops file watching when Studio's live-mode cleanup fails.
- Sync on save sends the saved files to Studio even when continuous live sync is off.
- Pulls, manual pushes, Git changes, package updates, link updates, history restores, and generated file writes coordinate with the watcher so their own writes aren't pushed back as new edits.
- Live-sync state files stay under `.renium` and are ignored by version control in new and existing projects.

### Script syncing

- Script batches that span multiple services are checked against Studio's current Script Editor content, and only scripts that didn't apply are retried.
- A script that still differs remains pending with its exact verification error instead of making the rest of the batch repeat or silently reporting success.
- Files edited during a Studio pull are kept as local pending changes instead of being consumed by the pull.

### Editor

- Git branch changes pause file mirroring and resume from the final worktree without stopping and rebuilding the whole live-sync session.
- Live-sync status shows daemon-side pending files and failures without running a second editor-side filesystem watcher.
- The obsolete **Run Import** setting is gone; pulling from Studio always updates the project files required by the operation.

## 0.2.5 - 2026-08-20

### Updates

- Agent commands report when a newer Renium version is available and include the command that installs it.

### Roblox Open Cloud

- Persistent and ordered data, memory stores, universes, places, messages, servers, restrictions, secrets, notifications, users, inventories, groups, social interactions, Team Create, assets, passes, Creator Store, localization, configs, analytics, ads, experiments, events, matchmaking, thumbnails, and speech generation have direct `rbx cloud` commands.
- Open Cloud work no longer requires endpoint paths or temporary JSON payload files for supported operations.
- API-key scopes and resource limits can be checked without exposing the key, including user-owned, dedicated group-automation, and resource-restricted keys.

## 0.2.4 - 2026-08-20

### Roblox Open Cloud

- Open Cloud commands work directly without Roblox Studio, a Renium connection, or a running daemon.
- Developer products can be listed, read, created, and updated from `rbx cloud product`.
- Any Open Cloud endpoint can be called with API-key or OAuth authentication, including JSON, form, file, and raw uploads and binary downloads.
- Newly saved Roblox credentials on Windows are available without restarting the editor.

### Renium Link

- Linked models can be renamed, moved, and rotated without losing their link.
- Updating a linked model preserves its local name, position, and orientation while refreshing its contents.

### Installation

- Windows updates keep `renium` and `rbx` pointed at one current installation instead of leaving stale executable copies behind.

## 0.2.3 - 2026-08-20

### Package editing

- Editing scripts, properties, attributes, or children inside a Roblox package no longer removes its `PackageLink`.
- Renium accepts Studio's package-edit warning without taking over keyboard or mouse input on Windows and macOS.

### Studio plugin

- The Studio toolbar shows the Renium icon again.

## 0.2.2 - 2026-08-20

### Agent guidance

- Agents now start with a compact Renium guide and open only the task-specific instructions they need, reducing context use without removing commands or safety rules.
- New and existing projects receive the same topic guides whenever Renium creates or refreshes their instructions.

## 0.2.1 - 2026-08-19

### Syncing

- Files-to-Studio pushes now stage the affected roots before editing and restore them if any batch or final verification fails, including package-backed trees.
- Package edits desync only the package relationships on changed paths; unrelated packages, services, and descendants remain untouched.
- Large editor transactions are streamed through the bridge in bounded chunks instead of failing at the WebSocket request limit.
- Cross-service moves use one project transaction and preserve scripts, references, sibling order, and destination package links.
- Script writes are verified against Studio's active script document, standalone deleted script files remove their instances, and deleted `init` scripts keep their children as folders.
- Filtered native imports still apply independent source and property changes outside the imported services.
- Property commands resolve Roblox aliases and case differences to the property name actually stored in project data.

### Studio automation

- GUI presses verify that the target is visible, unobstructed, and receives the expected Roblox button events before reporting success.
- Input coordinates follow the real rendered viewport, including scaled and simulated views, while the input shield yields only to Renium's own pointer events.
- Device simulation state is kept by the shared daemon and restored when a new Studio process connects; stopping simulation also closes Studio's remaining emulator toolbar on Windows and macOS.
- Play and Studio status report active device simulation so automation doesn't silently test with mobile controls.
- Ambiguous selectors and other already-reported command failures exit once without printing the same error twice.
- Installed launchers keep pointing at the selected Renium version after an update.

## 0.2.0 - 2026-08-18

### Syncing

- Added direct `rbx pull`, which starts or reuses the shared daemon, waits for the matching Studio place, and keeps temporary data under `.renium`.
- Pulling a place to files and pushing it back preserves classes, properties, attributes, references, scripts, hierarchy, and sibling order.
- Fixed full pushes swapping instances that share the same parent.
- External script `Source` reads and writes now use the exact source file instead of exposing `__SOURCE_EXTERNAL__` or creating a shadow property.
- Snapshot export and import reproduce every generated project file byte-for-byte.
- Model and store inspection use stable instance references that remain useful across commands.
- Removing the final imported tree from a service also removes its empty settings store and directory.
- File-backed commands and sourcemaps work from experience roots and individual place folders.
- Multi-place commands infer the current place when possible and list valid places when selection is ambiguous.
- Pull and push results are smaller and clearly identify their direction and affected services.

### Studio and automation

- Runtime listing no longer repeats the same Studio runtime under separate collections.
- Unpublished Play and local-server runtimes retain the name of their originating Edit place.
- Studio Auto-Recovery dialogs are dismissed automatically for Studio instances controlled by Renium.
- Minimized Studio windows can be restored without taking focus or moving ahead of other windows.
- Input commands recover from a minimized `1x1` Play viewport before interacting with it.
- Held-key results include the effective duration, and navigation results include the arrival radius and final distance.
- MP4 recording can be controlled with `record-start` and `record-end` without JSON, context IDs, or recording IDs.
- Device status reflects Studio's actual emulator selection, including devices selected outside Renium.
- `device stop` resets Studio to the normal desktop device, while disconnecting Renium no longer changes the selected device.
- Device changes fail clearly during Play instead of reporting an edit-side state that does not affect the running client.
- Fixed portrait resolution, native-versus-effective density, rounded viewport dimensions, duplicate device IDs, and detailed native-orientation output.
- Local-server tests no longer print repeated missing-plugin-icon errors.

### Direct agent commands

- Added offline `project-validate`, `script-search`, `script-grep`, and ranged `script-read` commands that need no Studio connection, daemon, context, or JSON payload.
- Limited script searches report complete totals, deterministic ordering, and whether results were truncated.
- Creator Store search and Roblox documentation reads work directly without context binding.
- Creator Store results are compact by default and identify the requested asset type.
- Public Creator Store models use Roblox's plugin-accessible loader when ownership-only loading APIs reject them.
- AI model generation, creator-job polling, and local image validation have direct commands.
- Roblox documentation results contain readable text and signatures instead of minified page markup.
- Created, cloned, renamed, and moved instances return their resulting stable identity for immediate reuse.
- Batched `prop:Source` reads return exact external script text, and requested field filters no longer leak unrequested internal paths and IDs.
- Property and source values beginning with hyphens are accepted normally.
- Repeating an edit that changes nothing does not rewrite files or report false changes.
- Misspelled properties are rejected, while explicit property scope remains available for hidden or newly introduced Roblox properties.
- Typed instance references survive cloning and are remapped to cloned targets.

### Projects and configuration

- Single-place projects can be converted safely into multi-place experience layouts.
- Place addition validates IDs, aliases, destinations, and game identity before moving project files.
- Failed place conversions and renames restore the original project instead of leaving a partial migration.
- Place add, rename, and reorder results state when the project must be rebound.
- Project initialization previews every file and directory it will create or update and rejects wrong-type collisions before changing anything.
- Validation accepts absent source roots for mount-only projects but rejects existing source roots that are not directories.
- Rojo imports preserve JSONC comments, no longer mistake URLs for comments, and omit redundant default, empty, and null fields.
- Generated adapter modules remain visible through `find`, `tree`, `inspect`, and `bb` without invalidating later validation, builds, path explanations, or syncback.
- Adapter syncback counts only source files changed by the user.
- Writable mounts update their backing files, read-only mounts reject edits, and mount-only projects export through their projected content.
- `explain-path` identifies transformed sources, excluded rules, matching selectors, sync direction, and property or attribute decisions.
- Configuration paths are normalized across Windows, macOS, and Linux, and removing the final scoped value cleans up its empty file and directory.
- File and directory imports identify each file as `create`, `overwrite`, or `unchanged`; unchanged files are not rewritten or included in later push work.
- Newly imported scripts can be inspected before their service has a `.renium` settings store.
- `doctor` reports complete parser errors, normalized paths, correct repair instructions, and deterministic diagnostic bundles.

### Packages and version control

- Link application can initialize a missing service store without requiring a Studio pull first.
- Links can be removed permanently while keeping their instances as editable project content, and empty manifests and lock files are removed automatically.
- Link results distinguish total and active targets, return stable root IDs, and report no changes for unchanged refreshes.
- Fixed link path forms, ordinals, hierarchy counts, exact source reads, and manifest and lock cleanup.
- Wally directory `init.lua` files retain their children, lock versions are correct, unchanged normalized package trees are detected, and forced refresh is supported.
- Detaching a reusable package writes embedded scripts back as exact editable source files.
- Package operations return stable IDs for the complete materialized subtree, and repacking includes local packages referenced by the project.
- Unchanged packages, stores, and formatted project files retain their bytes and timestamps.
- Git initialization adds missing Renium rules without replacing existing user rules.
- Renium policy files and JSONC configuration retain LF line endings on Windows.
- Binary-store merges support independent field edits and clearly reject conflicting edits to the same field.
- Merge-driver paths containing spaces work correctly.

### Editor and installation

- Completed editor updates close their progress notification before asking for a reload.
- **Check for Updates** appears at the bottom of the main Renium menu.
- Windows installs directly from the selected platform ZIP instead of downloading the CLI again.
- Windows and macOS verify the Studio plugin against the signed release manifest before installation.
- macOS and Linux show editor choices and **Exit** before downloading release files.
- Normal command output no longer includes bridge startup lines, channel-ready messages, internal build timings, or per-service import progress.
- Generated `RENIUM.md` uses direct commands and avoids unnecessary daemon checks, help calls, recursive searches, temporary JSON files, repeated reads, and local-server tests.
- The Windows `rbx.cmd` fallback correctly handles complex inline Luau containing `cmd.exe`-sensitive syntax.

## 0.1.9 - 2026-08-17

- Preserved non-Archivable instances and current script documents during full Studio pulls without cloning the live DataModel.
- Kept package roots and cross-service references intact during full pushes while avoiding unnecessary package snapshot work.
- Reduced full-push time with direct project builds, filtered native exports, and faster retained-package matching.
- Verified a 95,691-instance pull-to-push round trip with no class, property, attribute, source, or reference differences.
- Sent only plugin settings edited while disconnected when the matching editor reconnects.
- Started automatic connections immediately in every Studio state and made the plugin show connection progress without moving its controls.
- Kept bound automation contexts valid when editor and direct `rbx` commands share one daemon.
- Improved source projection, duplicate-name mapping, sourcemap generation, model pivot restoration, and native export mutation checks.

## 0.1.8 - 2026-08-15

- Added one Windows installer that selects x64 or ARM64 automatically and recovers when the wrong platform ZIP was downloaded.
- Fixed standalone installers to verify downloads through the release update manifest instead of a removed checksum file.
- Kept the editor extension active without a workspace and initialized project features when a folder becomes available.
- Removed the redundant SPDX, checksum-list, and XML plugin files from GitHub release assets.
- Reorganized the editor menu around sync, project, and tool groups with shorter result-focused descriptions.
- Prevented full pushes from exposing an empty place while replacing Studio's service trees.
- Replaced untyped daemon command forwarding with a versioned operation registry, bound project/place contexts, stable errors, and review receipts.
- Reused one Studio daemon across editor windows and direct `rbx` commands, and waited for the matching Studio runtime before runtime-bound operations.
- Fixed pulls when Roblox omits engine-generated descendants while cloning and serializing a Studio tree.
- Made signed updates component-aware so the CLI, extension, and Studio plugin stay on compatible versions during installation and rollback.
- Added read-only `.rbxm` and `.rbxmx` inspection through `rbx view` and stdin support for batched project reads.
- Shortened the generated `RENIUM.md`, removed temporary command-payload files, and clarified ordinary Play, local-server, multiplayer, and Luau runtime selection.
- Split the daemon and automation implementation into focused modules while removing duplicated parsing and dispatch code.
- Removed the missing-property-database warning from installed builds that use the plugin's bundled schema.

## 0.1.7 - 2026-08-15

- Changed exact-window recordings from animated WebP images to H.264 MP4 clips on every supported platform.
- Kept normal pulls on Studio's plugin serializer and ignored Roblox-reserved service attributes that third-party plugins cannot recreate.
- Kept automatic plugin reconnection active across Edit, Play server, and Play client states with bounded retry delays.
- Fixed repeated Play start and stop cycles, multi-client runtime selection, stale runtime pins, and false duplicate-launch errors.
- Added a targeted cross-platform input shield with an orange viewport outline and the current Renium version while preserving system window switching.
- Added shielded plugin virtual input for Linux and retained exact-window native input on Windows and macOS.
- Fixed typed automation requests for plural instance properties and attributes, settings-ID editor mutations, live status, bound project validation, and Revert history.
- Returned useful Revert results, normalized Windows script paths, and bounded documentation snippets from minified Roblox pages.
- Prevented Play clients from creating edit-session locks and fixed console filtering results.
- Kept editor update prompts open until the user chooses **Update**, **Later**, or closes the prompt.

## 0.1.6 - 2026-08-14

- Restored a minimal `renium.project.jsonc` marker in every place root and create missing place markers during binding and place setup.
- Included every serialized instance in sourcemaps while retaining source-file paths for scripts.
- Fixed cached update checks when GitHub returns `304 Not Modified` and added **Check for Updates** to the editor menu.
- Moved the generated agent guide to `RENIUM.md` and kept project-owned instructions in `AGENTS.md`.
- Added one Unicode-marked guide instruction to `AGENTS.md` and to `CLAUDE.md` when Claude's file doesn't already refer to `AGENTS.md`.
- Fixed generated GitHub release notes so the change list appears directly below **What's Changed**.

## 0.1.5 - 2026-08-14

- Moved Renium's agent instructions into one packaged Markdown file instead of embedding the full guide in Rust and JavaScript source.
- Kept generated project instructions named `AGENTS.md` and the Claude pointer named `CLAUDE.md`.
- Included the agent guide in platform archives, editor extensions, installers, repairs, and signed updates.
- Updated generated instructions to use the installed `renium` and `rbx` commands from `PATH`, with stable fallback paths for shells opened before installation.
- Removed the unrelated snapshot-importer tagline from the CLI help header.

## 0.1.4 - 2026-08-13

- Added normal platform ZIP installers with short installation instructions and direct launchers.
- Added editor selection to the Windows and macOS installers, with an explicit exit option.
- Made the Windows launcher install directly from an open ZIP and put `renium` on the user PATH.
- Centralized signed update checks in Rust with a shared five-minute cache and ETag revalidation.
- Made every new Studio runtime receive the cached update result without repeating GitHub requests.
- Removed direct plugin downloads from the editor extension and kept matching CLI, extension, and plugin versions together.

## 0.1.3 - 2026-08-13

- Added batched Roblox Open Cloud requests with bound universe and place expansion, escaped path parameters, conditional requests, retry metadata, and Data Store support.
- Added Creator Store and user-inventory search, supported asset insertion, model generation jobs, local image validation, image upload, and official Roblox documentation reads.
- Added script search, saved-source reads, literal grep, exact multi-edit operations, temporary camera capture, and adjustable pathfinding speed to the agent API.
- Added ordered keyboard and mouse sequences sent only to the selected Studio window without moving the system cursor or taking focus.
- Added exact-window Studio and play-client recording as animated WebP clips.
- Reorganized the Rust crate into feature-focused modules and updated release validation for the new layout.
- Removed generated Studio plugin bundles from source control; release and extension builds now create them from the Luau source.
- Added startup update notifications and one-click signed updates for the installed editor extension and Studio plugin.

## 0.1.2 - 2026-07-10

- Added experience projects with separate place roots, exact GameId/PlaceId routing, active-place switching, and renameable aliases.
- Bundled the matching Renium CLI and `rbx` launcher with the extension so projects no longer need local executable copies.
- Pinned every multi-channel command to one Studio runtime so two windows on the same place cannot be mixed during chunked or parallel sync.
- Added Studio undo recordings, Explorer selection preservation, CollectionService tag tracking, and first-error batch stopping for filesystem-to-Studio changes.
- Hardened imports and uploads with recoverable stale-file backups, bounded/expiring sessions, explicit cancellation, and fail-closed place-guard reloads.
- Ignored line-ending-only script differences while preserving the filesystem's CRLF/LF convention.
- Made ordinary compile, test, package, and release builds use checked-in generated metadata without launching Studio; API and icon refreshes are now explicit maintenance commands.
- Expanded release verification with Rust formatting/Clippy, Linux/macOS tests, generated plugin parsing, binary round-trip fixtures, and Rojo builds for both plugin formats.

- Added the **Renium Store Viewer**: a new tab in the Renium sidebar where you drag any `.renium` file (or double-click one in the Explorer) to see its full instance tree, class icons, properties, attributes, and script source. Decoding goes through the `renium view` CLI so what you see matches exactly what syncs.
- Added **renium-link**: control one script's source from a single place and mirror it into multiple targets. Sources can be local, git (public/private), or Wally. Targets are read-only mirrors (with an `L` Explorer badge and native read-only editor) until broken. New commands: `Apply Links`, `Add Link`, `Link Status`, `Break Link`, `Reveal Link Source`, plus a `renium-link.json` manifest watcher and `renium.link.*` settings.
- Hardened **Wally** sync: dropped the Rojo dependency (packages are imported directly), added `wally.lock`-aware no-op detection, and added multi-realm import (`shared`/`server`/`dev`) via `renium.wallySync.realms`.
- Added a locked, version-checked release build that regenerates the VSIX and both Studio plugin artifacts with a checksum/provenance manifest.

## 0.1.1

- Added Renium GitHub sync in the main Renium panel with a normal tab layout, src-only default scope, git status/fetch/pull/commit/push flows, and optional Studio re-apply after pull.
- Added explicit `Renium: Export Game File` support for writing the current `src` tree to `.rbxl` / `.rbxlx` place files without changing GitHub sync's src-only default.
- Added git parsing/redaction helpers plus focused tests for GitHub sync parsing and commit-message utilities.
- Reduced Studio live-sync polling pressure by using a 250ms base interval with adaptive idle/error backoff.
- Wait for the Properties webview to signal readiness before sending the first property payload.
- Updated live-sync documentation and setting descriptions to match current two-way sync behavior.

## 0.1.0

- Initial VS Code/Cursor extension scaffold for Renium with native executables.
- Added command palette actions, status bar entry, output logging, live sync process management, and auto-sync-on-save support.
