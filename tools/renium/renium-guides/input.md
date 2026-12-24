# UI and input

Use runtime input only when the requested check needs interaction. For how a saved UI is laid out, `rbx ui StarterGui.Shop` reads the project files.

```powershell
rbx ui -p 1
rbx pr "Shop.BuyButton" -p 1
rbx ty "hello" --path "Chat.Box" --enter -p 1
rbx inp -p 1 move Shop.BuyButton
rbx inp -p 1 click 450,323
rbx inp -p 1 key E
rbx inp -p 1 hold W 700            # holds up to 60 s
rbx inp -p 1 drag "Settings.Volume.Knob" 315,430
rbx go "Workspace.Shop.Door" -p 1
rbx go Obby.Stage1 Obby.Stage2 Obby.Finish -p 1   # a course, in order
rbx go 745,40,510 -p 1             # a position
rbx go Obby.Stage1 Obby.Finish     # without Play: the way as planned in Edit
rbx go 1500,900 -p 1               # X,Z: onto the ground there, however high it is
rbx wait "workspace:GetAttribute('Ready') ~= nil" -c -t 20
```

Reuse paths from `ui`'s `p` field. Paths are relative to `PlayerGui`; its prefix is optional. A click or press on an element the player cannot see fails and says why: `Main.HUD has Visible=false` (the nearest hidden ancestor), a ScreenGui with `Enabled=false`, a zero `AbsoluteSize`, or a center outside the screen or a clipping ancestor; a covered element names what covers it.
Where a clear button lies over the pictures and labels of its control, those count as the button: a click on the label goes to it, `Shop::Buy` finds it by the text beside it, and a slider drags by its knob.
Buttons of a BillboardGui or SurfaceGui work the same way, also inside a part (`Workspace.Shop.Sign.Gui.Buy`), and a refusal also names a wall in front, `MaxDistance`, `Active=false` or a place behind the camera.
A click waits up to 2 s for a hidden or covered target; when another menu is open over the game it says so at once with the button that closes it (`Main.DailyRewards is open; inp click Main.DailyRewards.Exit closes it`).
Otherwise the error lists what takes a click now, nearest to the target first (`Clickable now: Main.Shop.Buy, ...`, up to 12 paths), so the retry needs no `ui` call. `Name[n]` selects duplicates in the client's own child order, which for replicated world parts can differ from Edit's.

`inp move X,Y` moves the game's mouse: hover events fire and `Mouse.Target` follows it. A point under Roblox's own UI (chat, player list, top bar icons) is still delivered to the game, with that element hidden for the moment; the result then carries `throughSystemUi`, meaning a player could not have clicked there. The Roblox menu button's corner stays refused.
While the game holds the mouse (first person, a camera turned with the right button held), a move turns the camera instead: by the way from where the game holds it, the middle of the view in first person, to `X,Y`, and the same move again turns it further. A drag turns it by its own way, so `right-drag 400,300 600,300` turns the default camera. The user's own mouse stays free all the while. Once the user has had that Studio in front and left it, Roblox gives a first-person game there no more mouse until the place is opened anew, and a move answers `nothing on screen or on the player`; `right-drag` still turns the default camera.

`go PATH...` walks and jumps to each part or model in order at the character's own speed and jump height, over gaps, steps and moving platforms, and never teleports without `--tp`, so a pass proves the course can be finished.
It keeps clear of parts whose `Touched` is connected where another way exists, jumps over kill bricks, and does not climb trusses or time moving kill parts and vanishing platforms.
`reached` says `on PART` when the character stands on it, `touched PART` when it got to its side or it has no collision, and `near PART` with `--near STUDS`; `falls` lists jumps it missed and recovered from. A failure names the target and where the character fell, died (with the part it touched) or got stuck. It is then put on that target and goes on to the next, so one call lists every place of a course that does not work.

Without Play, `go` looks for the same way in Edit in a second or two, from the spawn over the named targets, with the walk speed and jump of StarterPlayer or StarterCharacter: how much of a jump's reach the tightest gap of each part takes, what kill part it touches or passes within a stud of, or how far short it ends. It tells kill parts by words such as Kill, Lava or Spike in their name, tag or folder, and proves nothing: walk the course in Play once it reads well.

`click`, `right`, `down` and `drag` on a `Workspace.` part or model (or `pr PATH --world`) turn the player's camera to it when it is off the screen; use `go PATH --near 8` first where it is far or hidden. The pointer goes to its middle, or to where it shows when something stands before the middle, and follows it when it moves. The press waits until the game reports the pointer over the `ClickDetector`, at any frame rate.
A character, or all that one `ClickDetector` covers, counts as one target, and the mouse passes through the player's own character. A target that is covered, or off screen while the game holds the camera, is not pressed, and the error says why: `Workspace.Player2.UpperTorso is covered by Workspace.Door`. `hits` names the part that was pressed, and `verifiedClicks` counts the clicks a `ClickDetector` took.
When none did, a `note` on the hit says so: `no ClickDetector` (a tool or a script that reads the mouse still sees the press), `its ClickDetector reaches 32 studs; the player is 60 away`, `its ClickDetector takes no clicks while the player holds Sword` or `its ClickDetector did not take the click`; `unconfirmedClicks` counts all but the first. A press at `X,Y` waits for the game too, and is counted where a `ClickDetector` is.

Input goes through the game's own input pipeline: the cursor, window focus and physical input stay untouched. Keys that Roblox binds itself act as they do for a player: `key 1` equips the first hotbar tool and unequips it again, `key Tab` toggles the player list, `key Escape` opens and closes the Roblox menu, `key F9` opens the console.
A left `click X,Y` on a hotbar slot selects it, and `hits` names the slot. Both need a Windows Play client; where Renium cannot send one, the action fails and says why.

`X,Y` counts Roblox UI units from the top-left corner of the client's screen. A point read off a capture is written with the picture's width behind it, as `clickAs` in the reply shows: with `"clickAs":"X,Y@1391"` a button seen at 640,300 is `click 640,300@1391`. Every action that takes `X,Y` takes it.
A `--crop` reply gives the element's click point as `gui.crop.x` and `gui.crop.y`. On macOS a capture shows the whole Studio window; click GUI paths there.

A Roblox prompt (favorite, purchase, permission) or the open Roblox menu blocks virtual input: clicks land on the game under it, and keys other than Escape fail and say what has the keyboard focus.
Roblox's own text boxes can be typed into: `inp -p 1 key Slash text "hello" key Return` writes in the chat, and `coreGui` names the box under `typedInto` and `submitted`.
`rbx inp -p 1 dismiss` answers the prompt at the screen center (`dismiss X,Y` for another point) with its own Cancel/No/Close/OK button (never one that may buy), hides it when that press fails, releases a focused Roblox text box, and closes the Roblox menu when that is open.
The result's `coreGui` lists `pressed`, `hidden`, `focusReleased` and `pressError`; `holdsKeyboard: false` means keys reach the game again, `menuOpen: true` means an open Roblox menu still holds them. A hidden prompt stays unanswered, so the game never gets its result. `rbx inp -p 1 press Yes` presses one Roblox button by label or `X,Y`.
`press Buy` confirms a Studio test purchase: of a dialog that sells, the button that buys (or an OK beside Cancel) is pressed only in Studio where the dialog shows "This is a test purchase" (English Studio), and its other buttons only when they decline, close or acknowledge.
A press that buys waits up to 15 s for the purchase to answer; `coreGui.buttonsNow` lists the buttons the prompt shows after any press (a purchase's success sheet closes with `press OK`). Outside Studio `press` only declines, closes or takes a lone OK. A mouse press where a prompt button stands fails and names the `press` that takes it, if one does.

For several ordered actions, use `rbx inp -p 1 click Shop.Open click Shop.Buy --read Shop.Title.Text --shot`. `--read PATH...` reads what the paths below name, `--result LUAU` evaluates an expression on the same client and returns it as `result`; `--shot` screenshots that client (`shot`; `--shot FILE.png` also keeps the image there). They are options, not actions: they run once, after the last action.
When that is a hold (`hold W 1500`, or `kd W wait 1500 ku W`), `--read` and `--result` read just before the key goes up, and `readWhile` says so (`W held`): a speed is the speed of the walk. For the value after the release add `wait 100` behind it. `--shot` comes after the release; for a picture of a held key leave it down with `kd` and let it go in the next call.

Write no `wait` before a click, a reading or a picture. After the last action the call waits until the visible UI keeps its place, size, text and transparency and its images are loaded, up to 1.5 s; what moved by itself before the action (a shine, a timer) does not count. `stillMoving` names what never came to rest. `--no-settle` reads at once, and `--frames-ms` records the motion.

The answer says what the input did in `changed`, nearest to the pressed element first:

```json
{"changed":["opened Main.Shop 'Item Shop'; buttons: Close, List.Sword.Buy, List.Shield.Buy","Main.HUD.Coins.Text: '100' -> '50'","me.leaderstats.Coins 100 -> 50"],"verifiedClicks":1}
```

It holds up to 12 lines: a Roblox menu that opened or closed over the game, windows that opened and closed, texts (long ones from the word that differs), leaderstats, other values and attributes of the player, where the character went, its health and the tool in its hand, whom the camera follows, the sounds that started, with their seconds after the input, length and volume at the player's ear (`played SoundService.Click: 0 0.03, 2 times, 0.4 s long, volume 0.5`) and what is wrong with them (`plays twice at once`), and what a gamepad selected (`selected Shop.Buy -> Shop.Close`, `selected Shop.Buy, as before`, `the gamepad's pointer is on Shop.Buy`); with little else, also what moved or changed color. Without an effect within 0.7 s, the server's answer included, it is one line: `nothing on screen or on the player`, `only the camera turned`, `nothing but the look of PATH` (only the pressed element reacted), or `nothing but what changes by itself: ...` with the timers and counters that went on meanwhile. What the input did to the world is not in it: ask with `--result` or on the server.

`--sample LUAU` reads an expression on that client every frame while the actions run and says in `samples` what it did, with the keys at their times: a table of names gives several, a condition the time it held. The first run of the same call stands under it, so after an edit the same line again is the comparison:

```powershell
rbx inp -p 1 hold W 2s wait 1s --sample "{speed = root(me).AssemblyLinearVelocity.Magnitude, fast = root(me).AssemblyLinearVelocity.Magnitude > 30}"
```

```text
3 s, every 0.2 s from the first input; W 0 to 2
fast: false 0, true 0.6 s; true for 1.42 s
  first run, 4 min ago: always false
speed: highest 41.2 at 1.9 s, lowest 0 at 0 s, end 0.1; 0 8.1 16 ...
  first run, 4 min ago: highest 16 at 0.31 s, lowest 0 at 0 s, end 0; 0 13.2 16 ...
```

## Read and wait by path

`--read` on `inp`, `wait`, `play`, `test` and `dev set`, `wait-for` and `wait-gone` here, `rbx wait -p 1`, `--until` and `--client-until` take the same paths:

- `Shop.Window`: whether the player sees it, with its text, size and center (`shown 'Item Shop' 600x400@640,360`), or what hides it (`hidden: Main.Shop has Visible=false; 'Buy' 120x40@640,360`).
- `Shop.Title.Text`, `Shop.List.AbsoluteSize.X`: a property. `me@Coins`: an attribute. `me.leaderstats.Coins`: the value of a value object.
- Paths start in `PlayerGui`, or at `me` (the client's own player), `Character`, `Camera`, `Workspace` or a service. Several elements of one name are all read, each under its `Name[n]`.
- A path that names nothing answers `missing: ...` with what is there and where that name is instead; the others are still read.

A condition is a path (it is there and visible), `not PATH`, or a comparison with `=`, `~=`, `<`, `<=`, `>`, `>=` or `~` (contains), also with `nil`, joined by `and`; `|` or `or` separates alternatives:

```powershell
rbx inp -p 1 click Trade.Accept wait-for 'Trade.Window.Countdown.Text~=""' wait-gone Trade.Window 10s
rbx wait -p 1 'Shop.Window and me@Coins>=50' --read Shop.Title.Text
```

A `click` on a GUI path is verified wherever it stands in the list: when its turn comes the client scrolls the element into view, refuses it when hidden or covered, clicks it and checks that a button fired `Activated` once or a text box took focus (`verifiedClicks` counts both). On any other element the button under that point takes the press and `hits` names it; `no button there` says that there is none.
The pointer moves onto the element before any press, so hover events fire, and `right`, `down` and `drag` refuse a hidden or covered element too. In a list that holds other actions too, a button that fires no event on the press (it opens a prompt or replaces itself) is counted in `unconfirmedClicks` and the list goes on; a list of clicks and waits alone fails on it.
The first action that fails stops the list and nothing after it runs, `--result` and `--shot` included: `Action 3 of 5 (click Main.Shop.Redeem) failed; actions 1-2 ran, actions 4-5 did not: ...`. `textObserved: false` means text typed after a box click did not arrive in it. `down`, `up`, `su`, `sd`, `move` and `drag` on a path read its point at their turn.
`drag FROM TO [MS]` presses at FROM, moves every frame for MS (default 300, up to 10 s) and releases at TO. `down` holds the button until `up`, across calls too (`heldButtons`); `up` alone lets go where the pointer is; each `move` is its own event. A failed action releases held keys, mouse buttons and gamepad input.
Actions: `kd KEY`, `ku KEY`, `key KEY`, `hold KEY MS` or `key KEY 2s` (up to 60 s), `text STRING`, `click`/`right`/`down`/`up`/`right-down`/`right-up`/`su`/`sd` (wheel up, down)/`move`/`drag`/`right-drag` with a GUI path, a `Workspace.` part path or `X,Y` (`up` also without), `wait MS` (`300ms`, `0.3s`; up to 60 s), `dismiss [X,Y]`, `press LABEL|X,Y`.
`down W` and `up W` hold and let go of the key when nothing on the screen is called W.

Fingers, on a client started as a phone or tablet (`rbx play -s --device "iPhone 16 Pro"`), each with a number of its own:

- `touch N PATH|X,Y` puts finger N down, `touch-move N PATH|X,Y|+X,+Y [MS]` slides it there (`+0,-80` counts from where it is; default 300 ms, up to 10 s) and `touch-up N` lifts it.
- A `touch-move` goes on while the next actions run, `touch-up` and a second move of the same finger wait for it, and the list ends once every finger has arrived. A finger stays down across calls until `touch-up` or a failed action (`heldTouches`).
- `pinch PATH|X,Y FROM TO [MS]` moves two fingers from FROM to TO pixels apart.

```powershell
# strafe with the left thumb, aim with the right one and tap Fire meanwhile
rbx inp -p 1 touch 1 160,300 touch-move 1 +60,0 200 touch 2 500,150 touch-move 2 +150,0 1s wait 300 touch 3 Gun.Fire touch-up 3 wait 200 touch 3 Gun.Fire touch-up 3 touch-up 2 touch-up 1
rbx inp -p 1 pinch 450,200 80 240 400
```
A key held with `kd` stays held across later `inp` calls until `ku`; the result lists `heldKeys` and `keysObserved` (whether the client saw each key change).

A gamepad works on a Windows Play client (`-p N`). Its buttons go through the key actions `key`/`kd`/`ku`/`hold` under their KeyCode names: `ButtonA`, `ButtonB`, `ButtonX`, `ButtonY`, `ButtonL1`, `ButtonR1`, `ButtonL2`, `ButtonR2`, `ButtonL3`, `ButtonR3`, `ButtonStart`, `ButtonSelect`, `DPadUp`, `DPadDown`, `DPadLeft`, `DPadRight`.
`stick L|R X,Y` sets a thumbstick (X and Y from -1 to 1, +Y is up) and `trigger L2|R2 VALUE` an analog trigger (0 to 1); both stay as set until set again, so center a stick with `stick L 0,0` and let a trigger go with `trigger R2 0`. Held gamepad buttons stay held across calls like keys.
A virtual controller connects on the first gamepad action, in the first free slot (`Gamepad1` unless a real controller holds it), and disconnects when Play ends. The result names the slot in `gamepad` and lists `heldGamepadButtons`, `gamepadSticks` and `gamepadTriggers`; `gamepadObserved` is what the client saw.

```powershell
rbx inp -p 1 key DPadDown wait 200 key DPadDown   # changed: selected Shop.Sword -> Shop.Shield -> Shop.Close
rbx inp -p 1 key ButtonA
rbx inp -p 1 stick L 0,1 wait 500 stick L 0,0
```

## Choose a visible target

`rbx ui Shop -p 1` prints that UI of the running client as a tree, hidden and noninteractive instances included: each line has the layout, text and color values that are not the default, then `px=WxH@X,Y` (size and center on the screen) and `offscreen` where the center is off the screen or clipped. Of more than eight siblings that share a name and hold no text, button or list only the first is shown, as `Ray[1-142]`, and a line under the tree names them. The first line ends with `unseen=REASON` where a player cannot see the target. `looks wrong:` under the tree lists what is cut off, overlapping or out of line in it (capture guide).
`--depth 3` stops three levels down, `rbx ui PlayerGui` is all of it, and `--include visibility,layout,canvas,overlaps` adds the reason on every line, grid dimensions, canvas and window sizes, and center overlaps. `rbx ui --include screen` names the menu that is open, the button that closes it and a hidden HUD.
`--output-mode json` returns records with ids, clipping and display order. Use `Shop.Row[2].Buy` for duplicate names or `Shop::Buy` for one visible control with that label; `#ID` with an id from the JSON names that element. A failed path lists the resolved parent and nearby ordinal names.

`wait-for PATH [5s|300ms]` accepts explicit units. A bare number up to 60 is seconds (`5` and `5.0` both mean five seconds), a larger one is milliseconds, and the maximum is 60 seconds. `wait-for 'Menu.Play|Menu.Resume' 5s` returns the matched path. `wait-gone PATH` ends once the element is hidden or removed and says so when it was not there before either. `wait-clickable Menu.Play 5s` also checks the hit test. A wait that runs out names what stands instead.
`click-if-visible Popup::Close` reports absent and hidden targets in `skipped`, including duplicate matches that are all hidden. Multiple visible matches still need disambiguation. Label clicks wait for motion to settle. `rbx inp move Menu.Play click Menu.Play --failure-shot` captures failures.
Coordinate clicks and moves include `hits` with the top GUI path, the hotbar slot a click selects, the part under the pointer, or false.

`rbx inp click Menu.Play --profile 1` samples a baseline, input window and steady state, each one second, including graphics settings, sample counts, FPS and frame times. Use a profiler capture for a deeper investigation.
`rbx inp click Menu.Play --frames-ms 0,100,250,600` records the interaction and returns the contact sheet (`framesReview`), the `video` and `actionMs`, the moment of the input in that video; the sheet labels each frame with its time in the same video. Timing and profiling begin at the first input after leading waits. Use integer milliseconds without suffixes. `--look-at PATH`, `--from X,Y,Z` and `--no-ui` show the action from the side (also for `--shot`), and on Windows the video has its sound, with the level in `audioSignal`.
Trailing options also accept `=`, as in `rbx inp -p 1 key ButtonA --frames-ms=0,250 --profile=1 --failure-shot=miss.png` on Windows.
