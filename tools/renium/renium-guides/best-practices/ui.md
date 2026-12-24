# UI

Good: it looks like the game's other screens and works on the smallest phone.

1. Look: `rbx ui` of the window and its script. When scripts build the UI, read the script of the nearest screen and the module it uses.
   - Phone complaint: look for fixed sizes over 666x280. A picture says nothing yet, the closed window is not on it.
   - HTML design: render it in headless Chrome with the fonts from `$LOCALAPPDATA/Roblox/Versions/*/content/fonts` and print every box and text with its size.
2. Build for the phone first: centered, `Size` `[1,-16,1,-16]` with a `UISizeConstraint` at the PC size, long content in a ScrollingFrame, `DisplayOrder` above the HUD.
3. Prove it in one message on the smallest phone: `play -s --device "Samsung Galaxy A06" --until 'HUD.Shop and not Loading'`, `inp -p 1 click HUD.Shop --shot`, `move` to the last item of the list (it scrolls there, buys nothing), `click Shop.Close click HUD.Shop`, and last `dev set "iPad 10th Generation" off --shot`. Look at the whole picture, Roblox's own buttons included.
   - Copy of a design: `--device "HD 720"` is 1280x720, so save `sc -p 1 C:/temp/shot.png` and lay both over each other in the same message. Within 2 px, stop.
   - Gamepad: one press at a time, `inp -p 1 key DPadDown --result GuiService.SelectedObject`.

- Landscape screens: small phones 705x338 and 666x374, tablet 1179x818. The top 58 px belong to Roblox's bar; a ScreenGui starts below it unless `IgnoreGuiInset` is on. With touch the jump button takes 70x70 px, 25 from the right and 20 from the bottom (tablet 120x120, 50 and 90), the thumbstick the lower left 40%.
- `TextSize` is the CSS size times 1.21 (Fredoka One), 1.22 (Montserrat), 1.26 (Builder Sans) or 1.17 (Roboto), in whole pixels.
- A CSS text stroke is a second label on top with `TextTransparency` 1 and a stroke half as thick.
- Symbols like ★ look different or are missing: draw them with `Path2D`.
- Gamepad selection: set it once the window rests, again after a rebuild, and on closing back where it was. `Selectable` off on lists. The virtual cursor ignores the D-pad; `GamepadService:EnableGamepadCursor(button)` moves it.

Done: opened, read to the end and closed on the phone, one picture on PC. Press Buy only when buying is the task. A color or size you chose yourself needs one picture too.
