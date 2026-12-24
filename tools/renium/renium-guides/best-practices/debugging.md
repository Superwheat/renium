# Debugging

Good: the reported thing is gone, seen once the way the player met it. Most time is lost reading on and measuring after the cause is known.

1. Look, in one message: `rbx sg -i streak` for a word of the report, `rbx sr PetService Rewards --all` for the server scripts and shared modules, and of client scripts only what the button runs, `rbx sg EquipBest --fn`.
   - Only in the live game: `rbx oc server logs --severity error` groups the errors of the servers that run now.
   - Lag that grows, or lost saves: the performance and the saves guide have the search.
2. A line explains the report: do not play the broken game first. Send the fix and its proof together.
   - A function of plain values (a date, a price): `se`, `rbx l --edit 'return Rewards.State({Day=9},10)'`, no Play.
   - Anything else: `se`, `play -s --saves copy --until 'DataService.get(me)'`, set the moment before the failure, use the real button or remote, read the server's value, `play -x`. `play -r` is the rejoin.
3. No line explains it: `rec(me, Shop)`, do what the player did, `return rec()`. Only sometimes: `rbx lc --times 3 'LUAU'` sends it three times at once, and `rbx play -r --net high` is slow from loading on.
4. Answer: the cause, whether lost progress comes back, who else is hit, and what looks like this bug but is meant.
