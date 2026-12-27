# Saves and money

Good: nobody loses anything and every deal counts once. The costliest mistake is code that does not recognize an old save: the next save then makes the loss final.

1. Edit and proof together.
   - A module works it out (streak, price, converting a save): `se`, then `l --edit 'return Login.Next({last=6,run=3},7)'` with every case: never, today, a missed day, the last day. No Play.
   - Anything else, in one command after `se`: `test --saves copy --until 'DataService.get(me)' --server 'Shop.Buy(me, "Sword")' --rejoin 'return DataService.get(me)'`. `--until` has the game's own check for loaded data, `--server` pays and deals through the game's functions (values set directly may not be saved), `--rejoin` reads after the next join. A deal by button: `play -s --saves copy --until 'DataService.get(me)'`, `inp`, `l --server 'return saved(me)'`, `play -x`; `play -r` before the reading only where the game saves nothing until a player leaves.
2. Add what applies.
   - A key, field or type changes: convert the old form on load and keep the old key. Start on an old save, in the exact spelling and shape the game used: `play -r --seed 'Main/OLDKEY_{id}={"coins":5}' --seed 'Main/NEWKEY_{id}=null'`. Rejoin twice: nothing lost, nothing granted again.
   - Trade: all of it in one start with `-p 2`, in this order. One full swap by clicks, then `l --server 'return saved(p1), saved(p2)'`. What must be refused (`lc -p 2` sends what a cheat would), decline, cancel. The other device (`dev set`). Last `play --leave -p 2` in the middle of a swap. The one who stays sees it a moment later, so `wait -p 1 'not Trade.Window' --read Trade.Notice.Text --shot`, then `l --server 'return saved(p1), saved("Player2")'`: nobody lost anything. What the stores hold is what the next join loads, so a second start shows nothing new, unless you wrote or changed how saves are read: then once, with the checks that are left, such as the other device. `play -r -p 1` is enough where the second player has nothing more to do: alone you have what Player1 saved.
   - Robux: keep `ProcessReceipt` in a module. `l --edit "local a, b = server(), server() a.require('Shop') b.require('Shop') local ann = a.join('Ann', 1) a.lose.ProcessReceipt = 1 a.buy(ann, 123) a.crash() b.join('Ann', 1) task.wait(1) return b.require('Shop').Load(1)"` loses the server between grant and acknowledgement, and the receipt comes again on the next one: granted once. Also with `a.lose.UpdateAsync = 1` (saved, answer lost) and `a.fail.UpdateAsync = 1` (not saved). Without a product, a made-up id shows the offer; 0 hides it.
   - "They lost their coins", in the published place:
     1. `l --edit 'return saved("NAME")'` finds the player's possible keys, each with what it holds now and held before.
     2. Confirm the exact store, scope and key in the script that loads the saves.
     3. Once the user has approved the change and the player has left every server: `l --edit 'return saved("NAME", function(saves) local save = saves["Main/KEY"] assert(save.coins == 140) save.coins = 5200 end)'`, with the reviewed value in the `assert` and the save in the form today's code reads.
     4. Check the result of each key: `before` and `after`, or `not written` and why. Name who else was hit, and offer the fix in code.

`--saves copy` holds back badges too, but not messages to the servers of a published game. Studio only mocks purchases: nobody pays.

Done: `saved(me)` has the value, and after a change to how saves are read the game has it after `play -r`. No waiting for autosaves: a game that saves on leaving does it at `play --leave -p 2` or `play -r`.
