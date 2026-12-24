# World

Good: nothing looks wrong from where players stand, and what was right is untouched. The costliest mistake is moving hundreds of props by a rule when a handful were wrong.

First find where the map lives. `rbx sg -i -E 'map.*:Clone\('` shows rounds that load it from ServerStorage: fix it there, but only a copy in Workspace can be measured. A map built by a script is changed in the script and seen in Play.

**Floating or sunk things**
1. `rbx sc --look-at Workspace.Harbor.Props` with `"images":"none"`, one look per folder of props, lists the worst first. Not the whole map: a look ends after 3000 pieces, and a ground made of parts uses them up.
2. Before you move anything, find the break in the list: a few large gaps, then many small ones of similar size. Only the large ones are faults.
3. In one batch lower what floats and raise what is buried by its gap (`"Position.Y-=":4.2`), look again (what stood on them now floats) and take one picture. No Play. Leave what hangs from something, and name it.

The list skips whatever touches something, so most trees in a forest. For those one `rbx l` with a ray per tree, from high above onto the ground alone: a bottom at or below the hit is planted, however the leaves look.

**New buildings and scenery:** take the ground's height from such rays, one Model per house or tree in one Folder, then look at the Folder. One touching corner satisfies the look, so on a slope build from the highest corner and fill below. Clone the game's own trees; else `rbx as "pine tree"` and `rbx ai ID`.

**Ways to climb:** the default character is 5.4 studs tall, walks 16 studs a second and jumps 7 up. From the very edge it clears 13 studs to a platform 10 lower, 11 at the same height, 10 at 3 higher, 9 at 6 higher. Leave 2 of them unused.

**Light and mood:** `rbx tr Lighting -F tree,props` and `rbx sg Lighting -c`, since a script that sets it wins. Edit shows the light of Play: change values and take the picture in one message, `--from` 5 studs above the spawn. Bloom turns Neon and pale colors white.
