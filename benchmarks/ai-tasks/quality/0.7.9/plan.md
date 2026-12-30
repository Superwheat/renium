# How 0.7.9 is compared with 0.7.8

Written on 29 December 2026 at 10:10 UTC+1, before the first game of the set 0.7.9 was made.

- **What is compared:** Renium's 24 games of the set 0.7.9 with Renium's 24 games of the set final-0.7.8 (commit 09e127992, four changes before the published 0.7.8).
- **The older 24 are played and judged again,** on the same machine, by the same build that drives Studio (the published 0.7.9), in the same hours and by the same kind of judges as the new 72. All 96 get random names together, and the key is opened when every one has its result. The scores of these 24 from 27 December are not used for the answer; they only show how far a repeated score lies from the first one.
- **What counts:** the difference of the two totals, as score.py builds them (mean of the three games per prompt, then of the eight prompts).
- **When it is a clear difference:** when the 95 % range of score.py leaves out 0 and fewer than 5 % of 20,000 random deals of the games of each prompt give a difference as large (chance.py). Otherwise the answer is "no clear difference", with the range that stays possible.
- **Single prompts and the two halves** are shown, but three games each are too few to call one of them better.
- **Pictures that do not show what their caption names** are treated as before: played and judged again from nothing, chosen by random name before the key is opened, first results kept.
- **What this cannot rule out:** the older games were made two days earlier on another machine. The other two tools did not change, so what their totals move from final-0.7.8 to 0.7.9 shows roughly how much of a difference comes from that.

## Changes, written at 12:26, with every key closed and before the new Renium games were made

- **Renium's first 24 games of 0.7.9 do not count.** The benchmark's setup had left out the guide that Renium installs for every Claude Code user. They are made again. The benchmark found that by the number of tokens, before any game had a score.
- **The first coin plays (12:15 to 12:26) do not count either, for no tool.** The machine had a load of 150 to 195 on 90 processors, players' screens stood still up to 77 times in one play, and coins disappeared 1 to 1.7 s after the touch. They lie in 0.7.9-stopped on the machine. All games get new random names.
- **What is played when:** until the new games are there, only prompts that a full machine hardly affects (obby, shop on phones, lost coins, lag), and only games of the other two tools. Everything else is played afterwards, mixed: Renium's 24 new games, its 24 of 0.7.8, and what is still open of the other two tools.
- **Load, the same for every game:** a game that falls short in a check whose value differs between its three plays, with a load above 1.2 per processor in one of them, is set aside and played again from nothing when the machine is calmer. This is done by random name before the key is opened, and the first results are kept.
- **What this weakens:** whoever plays the games could know that the first 24 are not Renium's. The judges cannot, and the comparison of 0.7.9 with 0.7.8 is not touched by it.

## Change, written at 13:26, with every key closed

- **The film of a coin's pick-up starts closer, for all 12 coin games.** At a load of 1.5 per processor a player needs longer for the 9 studs to the coin than the film lasts, so in most films the coin was still there in the last picture. The films are of every tool alike, and nobody can judge a pick-up they do not see. The player now starts 6 studs away; moments, camera and caption stay the same. Tried first on an older coin game outside the set, at the same load: the coin is gone in the last three pictures, with the old start in the last one or two. All 12 coin games are played and judged again from nothing with it, after the other plays, and the first results are kept in set-aside.

## Played again from nothing, chosen by random name with every key closed

- 13:42, trading-081e: at the end of its first play the Studio did not answer for 40 seconds, so four checks stayed empty (a trade when somebody leaves, and what is saved). All others were full. First result in set-aside.

## Change, written at 14:48, with every key closed

- **The film of a sword swing lasts longer, for all 12 sword games, and its caption says that the delay after the click is the machine's.** At a load of 1.3 to 1.6 per processor a click reaches the game 0.3 to 0.8 s late, so 7 of the first 10 films ended before the swing did, and the judges marked at least one game down for a late swing. On the calm machine of 27 December every film showed the whole swing. Tried on an older sword game outside the set at the same load, three times each: the old film showed no swing at all once and half of one twice, the new one the whole swing every time. All 12 sword games are played and judged again from nothing with it, and the first results are kept in set-aside.
- **The coin film's caption says the same of a short delay** (14:52, before any new coin film was judged). In the first results 10 of the 12 coin games got 1 to 3 of 4 points for the answer to a pick-up, because the film ended before the coin was gone; the nine of 27 December, filmed on a calm machine, all got 4.
- 15:35, coins-4a45, 4bab, 6bdc, 6f8f and d749: in the second round, too, the coin is still there in the last picture of their films. They ran from 15:15 to 15:27 at a load of 1.7 to 2.0 per processor, while Roblox refused many requests (429) and most Studios opened only at the second try. Their results lie in set-aside/second, not judged. The other coin films of that round show the pick-up and count. From now on at most four Studios of mine are open at once, and the coin games go first.
- 15:42, how the load rule is read, for every game alike: a game falls short when the median of its three plays does. Games whose first play alone fell short (so far obby-114c, coins-dc26, trading-bd91 and trading-ce9b) are full with their median and are not played again.

## Change, written at 15:42, with every key closed

- **How the script finds an obby's checkpoints.** obby-150d builds each checkpoint of two slabs, a wide one on a slightly smaller one. The script took both for pads, so it saw the stages 1, 1, 2, 2 up to 5, 5, tested only half the course and counted six checks as failed that the game passes, the same way in all three plays. A slab under a pad of at least its size now belongs to that pad. The other eleven obbies have ten single pads, so nothing changes for them. The game is played and judged again from nothing, its first result lies in set-aside.
- 15:54, trading-0f7e: in its first play the request did not come up for the second player, so the second picture does not show what its caption names; in its other two plays it came up and every check is full. First result in set-aside.
