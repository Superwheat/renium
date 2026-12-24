# Saves and money

Good: nobody loses anything and every deal counts once. The costliest mistake is code that does not recognize an old save: the next save then makes the loss final.

1. Edit and proof together.
   - A module works it out (streak, price, converting a save): `se`, then `l --edit 'return Login.Next({last=6,run=3},7)'` with every case: never, today, a missed day, the last day. No Play.
   - Anything else: `se`, `play -s --saves copy --until 'DataService.get(me)'` (the game's own check for loaded data), pay the player through the game's function with `l --server` (values set directly may not be saved), make the deal with `inp`, `play -r`, `l --server 'return DataService.get(me)'`, `play -x`.
2. Add what applies.
   - A key, field or type changes: convert the old form on load and keep the old key. Seed the copy with an old save, in the exact spelling and shape the game used, before `play -r`: `l --server 'me:Kick() assert(till(function() return not DataService.get(me) end)) task.wait(1) STORE:RemoveAsync(NEWKEY) STORE:SetAsync(OLDKEY,OLD)'`. Rejoin twice: nothing lost, nothing granted again.
   - Trade: `-p 2`, one full swap, `play --leave -p 2` in the middle of the next, `play -r`, read both players.
   - Robux: `ProcessReceipt` cannot be called, so grant in a module and call that twice with one `PurchaseId`. Without a product, a made-up id shows the offer; 0 hides it.
   - "He lost his coins": `l --edit 'local s,out=DataStoreService:GetDataStore("Main"),{} for _,k in s:ListKeysAsync():GetCurrentPage() do local n=k.KeyName:gsub("%d%d%d+","ID") out[n]=out[n] or s:GetAsync(n) or "none" end return out'`, with his user ID for `ID`, shows his save under each spelling of the key. Only one spelling: `ListVersionsAsync`. Repair with `UpdateAsync` in the form today's code reads, returning nil if the value has changed since. Say that the server he is on may overwrite it, name who else was hit, and offer the fix in code.

A copy of the saves does not hold back purchases, badges or messages of a published game.

Done: the value is right after `play -r`. No waiting for autosaves.
