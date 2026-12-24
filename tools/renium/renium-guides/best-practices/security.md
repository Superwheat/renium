# Security

Good: every hole refuses and honest players notice nothing. The costliest mistake is going on after the holes are found: the extra limits hit honest players.

1. `rbx sg --remotes --in 'ServerScriptService/*Trade*'` prints what clients can call in scripts and folders with that name: each remote with its whole handler, wrapped ones too (`Net.On("Buy")`), who fires it, and the functions it calls. The whole game: without `--in`. For duplication without a known way: `rbx sg -w GiveCoins -l 500`, everything that pays or charges. Leave out effects, movement and the anticheat.
2. Fix and prove in one message: `se`, `play -s --saves copy --until 'DataService.get(me).Coins'` (before the data is loaded everything is refused), then `l --server` sets the money to the price of one item, one `lc --server 'DataService.get(me)'` calls the remotes as a cheater would (buys it: passes; buys another and equips one they do not own: both refused) and prints what changed on the server, `play -x`.

- Odd arguments: `lc "return fuzz(ReplicatedStorage.Buy, 'Sword', 1)"`, given what an honest client sends, sends each kind of wrong one and 50 calls at once. Read the money and the items after it.
- Races: `lc --times 3 --server ...` sends the call three times at once; one may pay.
- Change the wrong line, not a function's parameters: every caller you touch needs its own proof.
- NaN passes `n < 1 or n > max` and `math.clamp`. `if not (n >= 1 and n <= max)` stops it.
- A new limit on speed, distance or rate: cheat with `lc 'root(me).CFrame = workspace.Finish.CFrame'`, then play honestly (`go`, `inp`) under `rbx net set -p 1 --preset high`. `stand` trips the limit too.

Done: each hole refused once and each honest use passed once, on the new code. Limits, kicks and strikes nobody asked for: only name the gap. Say that running servers keep the hole until they restart.
