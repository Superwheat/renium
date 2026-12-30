# UI

Good: it looks like the game's other screens and works on the smallest phone.

1. Look: `rbx ui` of the window and its script. When scripts build the UI, read the script of the nearest screen and the module it uses.
   - A closed window on phone, tablet and PC, without Play: `dev set "Samsung Galaxy A06" "iPad 10th Generation" off --preview StarterGui.Shop`. One that scripts build: the same in Play.
   - A design: `mip StarterGui -m design/Shop.html --push` builds the HTML page; its `notes` name what is left. Then connect the buttons.
2. Build for the phone first: centered, `Size` `[1,-16,1,-16]` with a `UISizeConstraint` at the PC size, long content in a ScrollingFrame, `DisplayOrder` above the HUD.
   - What a finger taps is at least 44x44 px, `TextSize` at least 14. The smallest phone leaves a window 264 px of height: in a card the texts have fixed lines and the picture gets what is left (`UIFlexItem`).
   - A phone hides the scroll bar: let the edge of a list cut a row in two, so one sees that it goes on.
   - What is laid out for the phone is small on a PC. A `UIScale` in the window, which its script sets to `math.clamp(workspace.CurrentCamera.ViewportSize.Y / 700, 1, 1.5)`, enlarges it with its size limit.
   - On a phone the window lies over the HUD's buttons: its script hides those while it is open.
   - Title, close button and rows end on the same left and right edge. A switch answers on its whole row.
   - One action and the best reward stand out. Price, owned, equipped and cannot afford look different at a glance.
3. Prove it in one message on the smallest phone: `play -s --device "Samsung Galaxy A06"`, `inp -p 1 click HUD.Shop --shot`, `move` to the last item of the list (it scrolls there, buys nothing), `click Shop.Close click HUD.Shop`, and last `dev set "iPhone 14" "HD 1080" --shot`, a common phone and the screen most PC players have.
   - Judge the pictures before you stop that Play. A fix of the layout shows in it at once, in cloned cards and rows too: `ba - --push` or `bs` with all fixes, then `dev set "Samsung Galaxy A06" off --shot`. No new start.
   - What a script sets (`CellSize`, the camera of a ViewportFrame): try two or three values there, `lc 'me.PlayerGui.Shop.Window.Cards.Dog.View.CurrentCamera.CFrame *= CFrame.new(0, 0, -2)'` and `sc -p 1` after each, and write the one that fits into the file.
   - A design: `sc -p 1 --like design/Shop.html` (or a picture) names every box and text that is off. Fix those and stop.
   - Other languages: `sg --untranslated --in StarterGui.Shop`, the translations as a CSV file (`mip LocalizationService -m Texts.csv --push`, data guide), then `dev set "Samsung Galaxy A06" --preview StarterGui.Shop --language de,ar`.
   - Gamepad: `inp -p 1 key DPadDown wait 200 key DPadDown`; `changed` has the way of the selection and the virtual cursor. For a game with a controller interface start with `--device "Xbox One"`.

- Landscape screens: small phones 705x338 and 666x374, tablet 1179x818. The top 58 px belong to Roblox's bar; a ScreenGui starts below it unless `IgnoreGuiInset` is on. With touch the jump button takes 70x70 px, 25 from the right and 20 from the bottom (tablet 120x120, 50 and 90), the thumbstick the lower left 40%.
- `TextSize` is the CSS size times 1.21 (Fredoka One), 1.22 (Montserrat), 1.26 (Builder Sans) or 1.17 (Roboto), in whole pixels.
- CSS draws a text stroke half over the letters: for that look put a second label on top with `TextTransparency` 1 and the same stroke.
- Symbols like ★ look different or are missing: draw them with `Path2D`.
- Gamepad selection: set it once the window rests, again after a rebuild, and on closing back where it was. `Selectable` off on lists. The virtual cursor ignores the D-pad; `GamepadService:EnableGamepadCursor(button)` moves it.

Done: opened, read to the end and closed on the phone, one picture on PC. Press Buy only when buying is the task. A color or size you chose yourself needs one picture too.
