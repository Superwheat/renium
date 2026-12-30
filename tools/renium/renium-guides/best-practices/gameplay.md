# Gameplay

Good: the mechanic works with a player's real input, and everything else feels as before. Most time is lost waiting for the game's own timing.

1. Before editing, read what moves, locks or removes the player (rounds, tutorial, idle kick) and hold it for the test: `play -s --setup 'RoundService.start = function() task.wait(1) end'`. When you change how something feels, record the old behavior first with the calls under Feel.
2. Edit, `play -r`, then the proof that fits:
   - **Rules** (25 damage every 2 s): `l --server "local d = dummy(workspace.Arena) d.Humanoid.Health = 40 rec(d) stand(me, d)"`, `inp -p 1 key 1 click 640,300 wait 1700 click 640,300 wait 500 click 640,300`, `l --server "task.wait(6) return rec()"` shows the hit, the refused one and the death.
   - **Course:** `go Obby.Pad1 Obby.Pad2 Obby.Finish` without Play names the tightest jumps, with `-p 1` every fall and death in one run. Kill parts: `l --server "return stand(me, workspace.Lava)"`; `died` is in the reply, while the health you read later may be that of the next character.
   - **What comes back** (a coin, a door, a cooldown): `l --server 'rec("coins", function() return #workspace.Coins:GetChildren() end) stand(me, workspace.Coins.Coin) task.wait(4) return rec()'` has every change with its time. A clock you begin after the act runs short, because `stand` waits until the character rests.
   - **Feel:** `inp -p 1 kd W wait 3000 hold D 900 wait 2000 ku W wait 1000 --sample "root(me).CFrame:VectorToObjectSpace(root(me).AssemblyLinearVelocity)"`, from the same start before and after the edit: the first run stands under the new one. Compare the part with the key held and the part after its release.
   - **Two players:** `stand(p2, me)`; `play --leave -p 2` and `play --add-players 1` for one who leaves or joins late.
   - **Several servers** (party, teleport, matchmaking, invites, weekly winners, first-win badge): `server()` in Edit, no Play, as the runtime guide shows. Lose what can be lost once each: `a.fail[ann] = 1` before the teleport, `a.crash()` after the queue is read, `skip(86400)` for midnight with two servers that both want to pay.
   - **Just spawned** (a pet, a car, a character): it may still settle, so read a series (`--sample`, `rec`) instead of one number.
3. One sign tells the player at once that it worked: the thing itself moves, changes color or sounds, in the lines that handle it. Particles, floating labels, camera moves and a script of its own for the looks only when asked. Prompts, pickups and messages act like those the game has. What is taken and comes back leaves its place marked.
4. Tune in the running game (`lc "DriveConfig.Grip = 2"`, fields of modules only), then write the value into the file once.

- `stand` turns the player's camera to where the character faces, a click on something in the world to that.
- The 10 s spawn shield stops `TakeDamage`: destroy the `ForceField`. A `dummy` has none.
- A gold coin or star turns brown to black on the side away from the sun, and a bright Neon turns it plain yellow: Neon in a dark gold (`#aa6e08`, the rim `#8c5500`) is gold from every side.
- Leave 6 studs of room around kill parts. How far the default character jumps is in the world guide.
- A held Tool with the default `Grip`: the Handle is 1.5 right, 0.7 up and 1.9 in front of HumanoidRootPart, its -Z points forward and its +Y up.

Done: each rule seen once. An answer about feel names what changed and what stayed, in numbers.
