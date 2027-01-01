# UI and input

`inp` plays a list of clicks, keys and waits in a play client and answers what they did. It goes to the game itself: Studio may stand behind other windows or be minimized, and nothing moves the user's mouse or takes the focus. In a test you start, a game that locks the mouse, such as one in first person, gets the user's only once they click into it, and again each time they come back to that test. How a saved UI is laid out needs no Play: `rbx ui StarterGui.Shop`.

## Click, press and read the answer

```powershell
rbx inp -p 1 click Main.HUD.Shop click Main.Shop.Buy --read Main.Shop.Title.Text me@Coins --shot
rbx inp -p 1 click Chat.Box text "hello" key Return
rbx inp -p 1 kd W wait 1500 key Space ku W
rbx inp -p 1 click-if-visible Popup::Close click Main.Play wait-for Main.Lobby 5s
```

- Write no `wait` before a click, a reading or a picture. A click waits up to 2 s for its target and scrolls it into view, and after the last action the call waits up to 1.5 s for a still screen (`--no-settle` does not).
- `changed` tells the effect: windows that opened and closed, also one that a later press of the same command put back, texts, stats and attributes of the player, position, health, tool, camera, sounds, the gamepad's selection and virtual cursor. `nothing on screen or on the player` means the input did nothing there within 0.3 s. Sounds stand loudest first; those too far away to be heard are left out. What vanished near the player is one line, `gone from the world`. What else the input did to the world is not in it: read that with `--result` or on the server.
- The first action that fails ends the list, and `--read`, `--result` and `--shot` do not run then. `--failure-shot` takes a picture of that moment.
- `--read PATH...`, `--result LUAU` (on the same client) and `--shot` are options. They run once, after the last action.
- A click that a button took needs no word. `hits` names what was under the pointer of any other. A button that replaces itself or opens a prompt reports no click: it is counted in `unconfirmedClicks`, and a list of clicks and waits alone fails there.

## The actions

T is a GUI path, a `Workspace.` path or a point `X,Y`. C is a condition as in the next section.

| Action | Meaning |
|---|---|
| `click T`, `right T` | press and release |
| `down T`, `up`, `right-down T`, `right-up` | hold a mouse button until `up`, also into the next call |
| `move T` | move the pointer there; hover events fire |
| `drag FROM TO [MS]`, `right-drag FROM TO [MS]` | 300 ms unless you say otherwise, up to 10 s |
| `su T`, `sd T` | mouse wheel up, down |
| `key E`, `key 1`, `hold W 900` | press a key; hold it for ms or `2s`, up to 60 s |
| `kd W`, `ku W` | key down until key up, also into the next call |
| `text "abc"` | type into the box that has the focus, and fail when none has it; `textObserved: false` means it did not arrive |
| `wait 300` | ms, or `0.3s`, up to 60 s |
| `wait-for C [5s]`, `wait-gone C [5s]` | wait for a condition or for its end; a bare number up to 60 is seconds |
| `wait-clickable PATH [5s]` | wait until a click would reach it |
| `click-if-visible PATH` | click it, or go on without it |
| `dismiss`, `press LABEL` | Roblox's own prompts, see below |
| `go T [MS]` | walk to a part, a model or `X,Y,Z`, in up to 60 s unless you say otherwise, see below |
| `look T` | turn the view to a part, a model, a GUI in the world or `X,Y,Z`, as the mouse does |

`key 1` takes the first hotbar tool, `key Tab`, `key Escape` and `key F9` act on Roblox's own UI. A failed action lets go of everything that is held.

## Paths and conditions

The same forms work in `inp`, `wait -p 1`, `--read`, `--until` and `--client-until`:

- `Main.Shop`: is it seen, with text, size and center, or what hides it. Paths start in `PlayerGui`. A name that exists once is enough (`ClaimBtn`), `Row[2].Buy` picks one of several in the client's own order, `Shop::Buy` the control with that text or label.
- `Main.Shop.Title.Text`, `Shop.List.AbsoluteSize.X`: a property. `me@Coins`: an attribute, or without one the leaderstat of that name. `me.leaderstats.Coins`: a value object. Paths may also start at `me`, `Character`, `Camera`, `Workspace` or a service.
- Conditions: `Main.Shop` (there and seen), `not Main.Loading`, `'Shop.Title.Text~=""'`, `'me@Coins>=50'`, with `=`, `~=`, `<`, `<=`, `>`, `>=` and `~` (contains), joined by `and` and `or` (or `|`). Quote them.
- A condition that starts with the name of a ModuleScript is Luau about that module. For a GUI of the same name write `PlayerGui.Name`.

## Points read off a picture

A reply with a picture has `clickAs`, such as `X,Y@1391`: a button seen at 640,300 is `click 640,300@1391`. Without the `@` a point counts in Roblox's UI units from the top left. A `--crop` reply gives the click point as `gui.crop.x` and `gui.crop.y`. When a reply has no `clickAs`, click by path.

## Motion and feel: `--sample`, `--frames-ms`

```powershell
rbx inp -p 1 hold W 2s wait 1s --sample "{speed = root(me).AssemblyLinearVelocity.Magnitude, fast = root(me).AssemblyLinearVelocity.Magnitude > 30}"
rbx inp -p 1 key E --frames-ms 0,100,250,600
```

- `--sample LUAU` reads the value every frame and gives its course, highest, lowest and end. The first run of the same call stands under it, so the same line after an edit is the comparison.
- `--frames-ms` shows these moments side by side, counted in whole ms from the first input, and names the `video` ([capture-device](capture-device.md)). `--look-at PATH --no-ui` shows it from the side, `--crop 0.25,0.25,0.5,0.5` one part of the picture larger, and `jumps` names what flashes or pops in between.
- When the list ends with a hold, `--read` and `--result` read before the key goes up (`readWhile`). Add `wait 100` for the value after it. For a picture with the key held use `kd W`, `--shot`, and `ku W` in the next call.
- `--profile 1` measures frame times for 1 s before, during and after the input.

## Click things in the world

`rbx inp -p 1 click Workspace.Shop.Sign` turns the camera to a part or model and presses it where it shows. Buttons on a BillboardGui or SurfaceGui are paths below it (`Workspace.Shop.Sign.Gui.Buy`). Something far away or hidden needs `go PATH` before it in the same list. When no `ClickDetector` took the press, a `note` says why: out of reach, a tool in the hand, or none there.

A ProximityPrompt takes `rbx inp -p 1 go Workspace.Counter key E`: `go` stops in front of it and looks at it, so prompts that a game draws itself show too. The answer of `go` names under `prompts` what works there, such as `hold E 700` where the `HoldDuration` is 0.5. `changed` says `triggered Workspace.Counter.Prompt`, or that the key was let go too early.

In first person the game holds the mouse, and every press lands in the middle of the view. `click PATH` and `click X,Y` turn the camera to what stands there first, and `hits` says what the middle was on. A button on the screen takes no click, as for a player, until a menu frees the mouse (a visible button with `Modal` on does).

While the game holds the mouse (first person, or a camera turned with the right button), `move X,Y` turns the camera by the way from the middle of the view to that point, and once more turns it further. `right-drag 400,300 600,300` turns the default camera. An open menu frees the mouse, and nothing turns.

## Walk to a place or through a course: `go`

```powershell
rbx go Workspace.Shop.Door -p 1
rbx go Obby.Stage1 Obby.Stage2 Obby.Finish -p 1   # a course, in order
rbx go Coins.Coin Coins.Coin Coins.Coin -p 1     # of several with one name the nearest, each once
rbx go '@Kind=lab' tag:Shop -p 1                  # the nearest with this attribute, then with this tag
rbx go 745,40,510 -p 1                            # X,Y,Z; 1500,900 is X,Z on the ground there
rbx go Obby.Stage1 Obby.Finish                    # without Play: the way as planned in Edit
```

- It moves the player there: it walks and jumps at the character's own speed and jump height, so what it reaches a player can reach. The view turns along the way as a player's does and rests on the last target. `view` says what the middle of the screen shows then.
- To look at places, not to walk, take `rbx sc -p 1 --visit PLACE...`: it brings the player to each, waits until it is loaded and puts them back ([pictures](capture-device.md), which also tells how to name a place by what it is).
- It stops in front of a character (4 studs) and of something with a prompt (2 studs), and touches everything else. `--near STUDS` changes that. `--tp` teleports, to the same place in front of the target and with the view on it, or into a room. When the game puts the player back after that, a `[player]` line says so.
- It walks around people and lets those pass who come towards it. `stoodStill` names what it waited for, where and how long. Somebody who stays in the only way is jumped over. Where there is no room for that, it names them after a few seconds. `--through Workspace.Guard` walks through that one, `--through characters` through all.
- When no way leads to a target, it names what closes it: the wall or the closed door, and the key that opens the door, or how wide the gap is and how wide the character. Do not turn or push the character by hand then: open the door, or name a place in between.
- `rbx inp -p 1 go PATH hold E 700 look OTHER --shot` does the same in a list of actions.
- At a target it cannot reach it says where the character fell, died or got stuck, puts it there and goes on, so one call finds every fault of a course.
- It does not climb trusses, nor time moving kill parts and vanishing platforms.
- Without Play it names the tightest jumps and the kill parts close to the way in a second or two. It knows kill parts by words such as Kill, Lava or Spike in name, tag or folder, and it proves nothing: walk the course in Play once.

## Fingers on a phone

```powershell
# start with: rbx play -s --device "iPhone 16 Pro". Walk with the left thumb, aim with the right one, tap Fire meanwhile
rbx inp -p 1 touch 1 160,300 touch-move 1 +60,0 200 touch 2 500,150 touch-move 2 +150,0 1s wait 300 touch 3 Gun.Fire touch-up 3 touch-up 2 touch-up 1
rbx inp -p 1 pinch 450,200 80 240 400
```

- `touch N T` puts finger N down, `touch-move N T [MS]` slides it (`+60,0` counts from where it is, 300 ms unless you say otherwise), `touch-up N` lifts it. A finger stays down across calls.
- A `touch-move` goes on while the next actions run. `touch-up` and the next move of the same finger wait for it.
- `pinch T FROM TO [MS]` moves two fingers from FROM to TO pixels apart.
- A game on a phone or tablet has touch and neither keyboard nor mouse from its first line on, as on a real one. A `key` you send still arrives and switches nothing on, but Roblox's own controls walk by finger there, so walk with `touch` or `go`.

## Gamepad

```powershell
rbx play -s --device "Xbox One"                    # a gamepad and nothing else from the game's first line on
rbx inp -p 1 key DPadDown wait 200 key DPadDown   # changed: selected in Shop: Sword -> Shield -> Close; virtual cursor off
rbx inp -p 1 stick L 0,1 wait 500 stick L 0,0 trigger R2 0.7 trigger R2 0
```

Buttons are keys: `ButtonA`, `B`, `X`, `Y`, `L1`, `R1`, `L2`, `R2`, `L3`, `R3`, `Start`, `Select` (each with `Button` before it), `DPadUp`, `DPadDown`, `DPadLeft`, `DPadRight`. `stick L|R X,Y` goes from -1 to 1 with +Y up, `trigger L2|R2` from 0 to 1. Both stay until you set them again.

- On a console no button has to be pressed first to get the game's controller interface. A key or a click you send there arrives, and the game still has only its gamepad.
- With a gamepad in use every answer has under `changed` what is selected, with the whole way there, and whether the virtual cursor (`GamepadCursorEnabled`) is on: `virtual cursor off -> on at 960,215 over Vote.Map1`. You need no trace of your own for it.
- While the virtual cursor is on, the left stick moves it, not the character. Roblox and the game switch it on and off, also after a key or a click you send.
- `--device` with a phone or a PC has no gamepad until the first button.

## Roblox prompts, purchases and chat

- An open Roblox prompt or menu takes the input. `rbx inp -p 1 dismiss` declines or closes it and never buys. Roblox's own menu it closes too. A prompt it can only hide stays unanswered, so the game gets no result.
- `rbx inp -p 1 press Buy` buys only where the dialog says "This is a test purchase", which needs Studio in English. Close the sheet after it with `press OK`. `coreGui.buttonsNow` lists the buttons there are.
- Chat: `rbx inp -p 1 key Slash text "hello" key Return`.
- `throughSystemUi` in a reply means that Roblox's own UI covers that point, so a player could not have clicked there.

## See what is on the screen: `ui`

```powershell
rbx ui -p 1                          # what can be pressed or read now
rbx ui Shop -p 1 --depth 3           # one UI as a tree, with sizes in pixels and what looks wrong in it
rbx ui --include screen -p 1         # the open menu, the button that closes it, a hidden HUD
```

You rarely need it before a click: a refused one says what hides or covers the target and lists what takes a click now. In the tree `px=WxH@X,Y` is size and center, `offscreen` that the center is off the screen or clipped, and `unseen=REASON` why a player cannot see it. `--include visibility,layout,canvas,overlaps` adds more to every line, and `rbx ui PlayerGui` is all of it.
