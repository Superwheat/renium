# Saves and money

Good: nobody loses anything and every deal counts once. The costliest mistake is code that does not recognize an old save: the next save then makes the loss final.

1. Edit and proof together.
   - A module works it out (streak, price, converting a save): `se`, then `l --edit 'return Login.Next({last=6,run=3},7)'` with every case: never, today, a missed day, the last day. No Play.
   - Anything else, in one command after `se`: `test --saves copy --until 'DataService.get(me)' --server 'Shop.Buy(me, "Sword")' --rejoin 'return DataService.get(me)'`. `--until` has the game's own check for loaded data, `--server` pays and deals through the game's functions (values set directly may not be saved), `--rejoin` reads after the next join. A deal by button: `play -s --saves copy --until 'DataService.get(me)'`, `inp`, `play -r`, `l --server` reads, `play -x`.
2. Add what applies.
   - A key, field or type changes: convert the old form on load and keep the old key. Start on an old save, in the exact spelling and shape the game used: `play -r --seed 'Main/OLDKEY_{id}={"coins":5}' --seed 'Main/NEWKEY_{id}=null'`. Rejoin twice: nothing lost, nothing granted again.
   - Trade: `-p 2`, one full swap, `play --leave -p 2` in the middle of the next, `play -r`, read both players.
   - Robux: `ProcessReceipt` cannot be called, so grant in a module and call that twice with one `PurchaseId`. Without a product, a made-up id shows the offer; 0 hides it.
   - "They lost their coins", in the published place:
     1. `l --edit 'return saved("NAME")'` finds the player's possible keys, each with what it holds now and held before.
     2. Confirm the exact store, scope and key in the script that loads the saves.
     3. Once the user has approved the change and the player has left every server: `l --edit 'return saved("NAME", function(saves) local save = saves["Main/KEY"] assert(save.coins == 140) save.coins = 5200 end)'`, with the reviewed value in the `assert` and the save in the form today's code reads.
     4. Check the result of each key: `before` and `after`, or `not written` and why. Name who else was hit, and offer the fix in code.

A copy of the saves does not hold back purchases, badges or messages of a published game.

Done: the value is right after `play -r`. No waiting for autosaves.
