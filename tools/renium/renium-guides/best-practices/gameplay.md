# Gameplay

Good: the mechanic works with a player's real input, and everything else feels as before. Most time is lost waiting for the game's own timing.

1. Before editing, read what moves, locks or removes the player (rounds, tutorial, idle kick) and hold it for the test: `play -s --setup 'RoundService.start = function() task.wait(1) end'`. When you change how something feels, record the old behavior first with the calls under Feel.
2. Edit, `play -r`, then the proof that fits:
   - **Rules** (25 damage every 2 s): `l --server "workspace.Enemy.Humanoid.Health = 40 rec(workspace.Enemy) stand(me, workspace.Enemy)"`, `inp -p 1 key 1 click 640,300 wait 1700 click 640,300 wait 500 click 640,300`, `l --server "task.wait(6) return rec()"` shows the hit, the refused one, the death and the return.
   - **Course:** one `go` over all pads. Kill parts: `l --server "stand(me, workspace.Pad2) return stand(me, workspace.Lava)"`, then `l --server "task.wait(3) return root(me).Position"`. That already reads the next life, so waiting for `hum(me)` to be dead never ends.
   - **Feel:** `lc --detach run "while task.wait(.1) do table.insert(state, {UserInputService:IsKeyDown('D'), root(me).CFrame:VectorToObjectSpace(root(me).AssemblyLinearVelocity).X}) end"`, `inp -p 1 kd W wait 3000 hold D 900 wait 2000 ku W`, `lc --collect run --stop`. The same start and keys before and after the edit. Compare the part with the key held and the part after its release.
   - **Two players:** `stand(p2, me)`; `play --leave -p 2` and `play --add-players 1` for one who leaves or joins late.
3. Tune in the running game (`lc "DriveConfig.Grip = 2"`, fields of modules only), then write the value into the file once.

- A click on something in the world needs it on screen: `lc "workspace.CurrentCamera.CFrame = root(me).CFrame"` looks where the character faces.
- The 10 s spawn shield stops `TakeDamage`, on a cloned character too: destroy its `ForceField`.
- Leave 6 studs of room around kill parts. How far the default character jumps is in the world guide.
- A held Tool with the default `Grip`: the Handle is 1.5 right, 0.7 up and 1.9 in front of HumanoidRootPart, its -Z points forward and its +Y up.

Done: each rule seen once. An answer about feel names what changed and what stayed, in numbers.
