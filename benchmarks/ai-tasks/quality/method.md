# The quality score: how a finished game gets its percent

Facts for the public description. The scripts and rules named here are in this folder, except `studio_mac.py`, which only reaches our own Mac, and the pictures, which are too large for it. In the published `../studio.py` the ids of our test experience are replaced by settings of your own, so its fingerprint is another one than in `frozen.json`.

## What the percent is

- 100 % means: everything the prompt asked for works in every case that was tried, and three judges found nothing to improve in what one sees.
- A game has two halves that count the same. **Asked for** is measured by a script that plays the game. **Made well** is judged from pictures.
- Asked for: every line of the prompt counts the same. A line is the mean of its checks, a check gives 0 to 1. A check over several cases gives the share that holds (nine of ten pads: 0.9).
- Made well: three judges answer three to five questions with 0 to 4 points (does each thing look like what it is, does it look finished, is the interface readable and tidy, does an action show that it worked, does anything look broken). Each number has a written meaning.
- A message that only says what the player has just done ("You bought a Dog!") earns nothing with the judges and counts as one small extra. That rule comes from Renium's owner and was added on 26 December, before the scripts were frozen and before any judge had seen a game.
- "Don't add anything else" is a line of the prompt. Its check for things nobody asked for is answered by the judges and counts in the first half.
- The two bug fixes (lost coins, lag) ask for nothing one can see, so they have only the first half.
- A tool's score is the mean of its games per prompt, then the mean of the eight prompts. The two halves are published beside it, so anybody can weigh them differently.
- With it comes the range in which the difference between the tools lies in 95 % of 10,000 draws of the same games. When that range includes 0, the text says that there is no clear difference.

- A game that falls short in any check is played twice more, each time from nothing, and the middle value of the three plays counts. So neither a busy computer nor a lucky moment decides. The pictures are those of the first play. `facts.json` keeps all three plays and lists the checks that differed.
- Before the key is opened, somebody looks at all pictures, sorted by random name. Where a picture does not show what its caption names, because the script or chance spoiled it, the game is played and judged again from nothing, whatever it scored before. The first results are kept in `set-aside`. In the 0.7.7 set that happened to two games: in one the script had put the player beyond the edge of the baseplate for the pick-up film, in the other a coin hung in front of the cat. A third game was played again because the overloaded computer had left checks without a result.
- What a script cannot measure stays empty, and a set with an empty check cannot be scored. Only where a game itself lets a player get no further, in two fresh starts and although the script's presses arrived at the buttons, everything after that point counts 0, and the judges are told which picture there cannot be.

All checks, limits, questions and points are in `rules.json`.

## Why it is fair to both

- The rules were written on 26 December 2026 from the prompts and the two start places, before any finished game was opened for it. The limits come from outside where there is something: Apple's smallest text (11 px) and touch size (44 px), WCAG 2.2's smallest target (24 px).
- The scripts were tried on 37 of 48 older games (22 and 23 December, Renium 0.7.6 and Studio MCP), which are not in the comparison, all six of the coin game, obby, sword, pet shop and trading, three of the shop on phones and two of each bug fix. What had to be corrected was mostly a script taking something good for bad, for example a pet that walks on the ground while the player is held in the air, or a sword whose blade meets the target a moment later than the last time. The damaged games also showed the opposite, such as a recorder that heard none of the game's messages. The judges' questions were tried on six of those games. Then, on 26 December, before any game of the comparison was played, rules and scripts were frozen: `frozen.json` has the time and the fingerprint of every file, and `score.py` names each file that changed since.
- One thing was seen too early: before the freeze, the author of the scripts read the closing summaries and pass or fail results of the six trading runs of the comparison, with the tool's name on them, to find out whether a fault in the published checks had made a verdict wrong. It had not. No finished game of the comparison was opened or played for it, and no check was changed because of what they said.
- `blind.py` copies the finished places under random names in random order. Which tool made which game stands only in `key.sealed.json`. `score.py` opens it only when every game has all its checks and judgements.
- The script does the same with every game of a prompt and knows only the random name.
- A judge gets the prompt from `tasks.json` and the pictures, inside one message. It has no tools, no files, no memory, no project instructions, and it is not told that tools are compared. The words of the message are the same for every game of a prompt. The saved `prompt.txt` of a run is not used, because it ends with a file name that tells the tool.
- For the pet shop, trading and the shop on phones the judges also see the game as it was before, the same pictures for every game, and are told that it earns and costs nothing.

## What to know about its limits

- The judges are three separate calls of Claude Opus 5.6 at high effort, the model that also made the games of both tools. It may like its own style, but that style is on both sides.
- The judges see still pictures and short strips of frames, no code and no sound. Roblox's own player list, hotbar, menu and chat are not in the still pictures.
- Trading needs two players, whose windows cannot be photographed on the Mac that did the scoring. There the script copies everything on a player's screen, value by value, and draws it again in a start with one player. The judges see that drawing.
- The cheating client sends again what the game's own messages really sent, from too far away, too often, or with an item its player does not own. Messages that wait for an answer cannot be recorded, so those are tried with usual words. The recorder has to catch a test message of its own in every start, otherwise the game counts as not measured.
- Renium drives Studio for the script, for the games of both tools alike.
- Saving is tried with a stand-in for DataStoreService (`luau/TestStore.luau`): every game starts with empty saves, nothing is left behind, and no test experience is needed. It takes 0.15 s per call, copies values and refuses what Roblox refuses. That the games save with Roblox's own data stores was already shown by the pass or fail checks.
- The lag check does not wait ten minutes. It lets coins live a fortieth as long until 3,750 have come and gone, which is what ten minutes bring, and compares the server before and after.
- The games were played on a computer that did other work at the same time (0.7.7 on a Mac, 0.7.8 on a Linux machine). The script notes when the game's server or a player's game stood still for more than 0.35 s and writes it beside the results ("stood still"), with how busy the computer was ("load"). Playing a game three times when it falls short takes care of most of it.
- For the two bug fixes the world is compared with the start game value by value (`island.json`). When the start game changes, `island_baseline.py` has to write that file again first, or every game looks changed.
- With three games per prompt and tool, a few points of difference in a single prompt are chance.
- The games of today's agents do nearly everything that was asked, so the first half hardly tells them apart. The difference comes from the judges.

## What is different in the 0.7.8 set

- Three tools (Renium, Studio MCP, robloxstudio-mcp) with three games per prompt each, 72 games. Rules, questions and judges are those of 0.7.7. The scripts have five corrections, which stand with their reasons in `corrected-0.7.8.json`.
- Three of them were made before any finished game of the set had been played for the score: how the coin's three seconds are counted, from which side the player walks into the coin that is filmed, and coins that are hidden while a pet is photographed.
- The other two were made after every game had been played once, with the results known by random name and the key closed. The sword's click in the test with two players could land in Roblox's own chat window and counted as a miss. A press in the trading game that did not arrive stopped the play, although one game had rightly switched that button off and in the other the button moved with a waving arm. Both were tried on practice copies first. They concern only presses that did not arrive.
- The games were played on the Linux machine on which they were made (Studio in Wine), not on the Mac. Studio opens its window only 1,280 wide there, which leaves 786 for the game, so text of 14 points came out 6 pixels high. That was noticed before any judge had seen a game. For the score the window is made 2,240 x 1,250. A PC's picture is 1,418 wide then and a phone's 1,080 to 1,360, of which the judges see 1,280 at most, as in the 0.7.7 set; only the iPad's is smaller than there (931 instead of 1,146). `BENCH_BIG` in `linux.py` does it.
- Twelve practice games were played there first, two of them twice, and five once more with the build that then drove Studio for all 72 games. Every check was measured, and what they lost they lose on the Mac too.
- Roblox draws its mouse pointer into the pictures there, which it does not on the Mac. It is there for all tools.
- On that machine, tests with several players that an earlier build of Renium started often left the players without some of Roblox's own scripts (walking by keys, following camera, footsteps). That was a fault of the Renium that drives Studio, not of a game. For the score Studio was driven by a build in which it is repaired (6bfa7c75c), for the games of all three tools. For every start with two players it is written down whether both have these scripts, and both had them each time.
- Seven games were played and judged again from nothing before the key was opened: three coin games whose film ended before the coin was picked up, because the machine was so busy, and the two swords and two trading games that the last two corrections concern. The films of the other six coin games show the pick-up. The first results are kept in `set-aside`, and `0.7.8/readme-facts.md` says what the score would be with them.
- Eighteen more games, the pet shop and trading played again by all three tools with a repaired Renium, have a set and a score of their own (`again-0.7.8`). They are no part of the 72.
- Two sets are not to be compared point by point: another machine and other games. Within a set all tools have the same conditions.
- The one who plays the games and looks at the pictures by random name had read reports about the run that name the tool of some games, for example which ones failed their first pass or fail check. The random names say nothing about that, and the key stays closed until every game has its score.

## What is different in the final-0.7.8 set

- A third set of 72 games with three tools, made with a later Renium (commit 09e127992). Rules, questions, judges, machine and scripts are those of the 0.7.8 set, with its five corrections, which were all fixed before the first game of this set was made (`corrected-final-0.7.8.json`).
- The Renium that drives Studio for the score is still 6bfa7c75c, for the games of all three tools, not the one that is measured.
- The coin games were played first, with at most five Studios at once, because their film needs a quiet machine. The others were played with at most nine.
- One game, a trading game, was played and judged again from nothing before the key was opened: its first two pictures showed neither the Trade button nor the request that their captions name. `final-0.7.8/readme-facts.md` says what the score would be with the first result.
- Both players had Roblox's own scripts in every start with two players.

## What is different in the 0.7.9 set

- 96 games: 72 new ones (the published 0.7.9, Studio MCP and robloxstudio-mcp, three per prompt) and the 24 of Renium from final-0.7.8, which are played and judged once more under new random names. So 0.7.9 and 0.7.8 are compared on one machine, in the same hours, by the same kind of judges. How the two are compared, and when a difference counts as clear, was written down before the first game was made (`0.7.9/plan.md`).
- Renium's first 24 games do not count and were made again: the benchmark's setup had left out the guide that Renium installs. It was noticed by the number of tokens, before any game had a score.
- The machine is another one (Linux with Studio in Wine again, 122 processors, 90 of them open to these plays), and it was full while the games were played: a load of 0.4 to 2.0 per processor, mostly from other people's work. The published 0.7.9 drives Studio, for the games of all tools.
- Because it was full, two films were corrected, for every tool alike and with the key closed (`corrected-0.7.9.json`, the changed scripts are in `0.7.9/scripts`): the player starts 6 studs from the coin and no longer 9, and the film of a sword's swing lasts 1.3 seconds and no longer 0.8. Before that, most films ended before the coin was gone or the swing was over. The captions of these two films now say that a delay comes from the test machine. All 12 coin games and all 12 sword games were played and judged again from nothing with them.
- A third correction concerns one obby that builds each checkpoint of two slabs. The script took them for two stages; now a slab under a pad of at least its size belongs to that pad. The game turned out to be Renium's, and the lead of 0.7.9 depends on it (see the README).
- A game that falls short in a check that comes out differently in its three plays, with a load above 1.2 per processor in one of them, was to be played again from nothing when the machine is calmer.
- 24 games of the other two tools (obby, shop on phones, lost coins, lag) were played before Renium's new games were there. Whoever played them knew that these are not Renium's. The judges did not.
- The first results of every game that was played again are kept in `set-aside`, and the README says what the score would be with them.

## How the score itself was checked

`control/` holds games whose faults are known, and `control.py` says whether the checks notice exactly those: the two bug-fix start places with their fault still in, the same places before the fault was put in (the perfect repair), the shop nobody repaired, and games of the older set that were damaged on purpose (coins, sword, obby, pets, and trading twice).

All eleven came out as expected in their last complete play. Nine of them were played again with the final scripts; the damaged pet shop and one of the two trading games were last played shortly before the last freeze, because Studio on the Mac was signed out afterwards. The judges see only what shows in pictures: the unrepaired shop got 0 to 1 of 4 points, a counter in the wrong place 1 for the interface, a winning text that is there from the start 1 to 2 for faults, while the damaged sword and trading games, whose faults do not show, got 2 to 4.

## Doing it again

```
python blind.py RESULTS SET          random names, sealed key
python play.py SET                   plays every game once or three times: facts.json and pictures (about 2 minutes a play)
python judge.py SET                  three judges per game
python score.py SET                  scores by random name
python score.py SET --open           opens the key, writes quality.json and quality.md
python chance.py SET                 how far chance reaches, and the scores with the first results of games that were played again
```

With several screens `play.py SET CODE --play N` plays only the first, second or third time, and `--join` puts them together. A set keeps the scripts it was played with in `scripts`; corrections made after the freeze stand with their reason in `corrected-SET.json`, and `quality.json` names them.

`play.py` needs Studio with Renium's plugin, as `bench.py` does. `BENCH_DRIVER` names another module with a `Studio` class when Studio is reached in another way.
