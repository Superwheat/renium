# World

Good: nothing looks wrong from where players stand, and what was right is untouched. The costliest mistake is moving hundreds of props by a rule when a handful were wrong.

First find where the map lives. `rbx sg -i -E 'map.*:Clone\('` shows rounds that load it from ServerStorage: fix it there, but only a copy in Workspace can be measured. A map built by a script is changed in the script and seen in Play.

**Floating or sunk things**
1. `rbx sc --look-at Workspace.Harbor.Props` with `"images":"none"`, one look per folder of props, lists the worst first. Not the whole map: a look ends after 2 seconds and says how many things it got to.
2. Before you move anything, find the break in the list: a few large gaps, then many small ones of similar size. Only the large ones are faults.
3. In one batch lower what floats and raise what is buried by its gap (`"Position.Y-=":4.2`), look again (what stood on them now floats) and take one picture. No Play. Leave what hangs from something, and name it.

The list skips whatever touches something, so most trees in a forest. For those one `rbx l` with a ray per tree, from high above onto the ground alone: a bottom at or below the hit is planted, however the leaves look.

**Terrain, or a world of thousands of studs**
1. `rbx terrain --help` shows a world file: a height function or a PNG height map, materials by slope and height, water, caves, roads and rivers as `path`, props with a `where`, walls. Write that file, no voxels and no scatter script.
2. `rbx terrain world.luau` builds it in the project in seconds. Read its map and `looksWrong` (holes, places out of reach, pits, things in the air) and repeat until both are right, then `--push`.
3. Judge it as a player: `rbx sc --from 0,60 --look-at -300,-300`, where X,Z is eye height above the ground there, at three places. In Play one `rbx go 1500,900 -p 1` over the way that matters.

To change finished ground give `from`, `to` and `height(x, z, y, material)`: where it returns nil the ground stays. Flatten a road by the height `path` gives, not by the land under it. In `math.noise(x / 900 + seed, z / 900)` whole numbers alone give 0. `rbx terrain` without a file judges the saved world.

**New buildings and scenery:** take the ground's height from such rays, one Model per house or tree in one Folder, then look at the Folder. One touching corner satisfies the look, so on a slope build from the highest corner and fill below. Clone the game's own trees; else `rbx as "pine tree"` and `rbx ai ID`.

**Ways to climb:** the default character is 5.4 studs tall, walks 16 studs a second and jumps 7 up. From the very edge it clears 13 studs to a platform 10 lower, 11 at the same height, 10 at 3 higher, 9 at 6 higher. Leave 2 of them unused. Terrain it walks up to 56 degrees and climbs by jumping to 72.

**Light and mood:** `rbx tr Lighting -F tree,props` and `rbx sg Lighting -c`, since a script that sets it wins. Edit shows the light of Play: change values and take the picture in one message, `--from X,Z` of the spawn. Bloom turns Neon and pale colors white.
