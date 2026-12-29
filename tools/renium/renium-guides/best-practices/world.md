# World

Good: nothing looks wrong from where players stand, and what was right is untouched. The costliest mistake is moving hundreds of props by a rule when a handful were wrong.

First find where the map lives. `rbx sg -i -E 'map.*:Clone\('` shows rounds that load it from ServerStorage: look at it and fix it there. A map built by a script is changed in the script and seen in Play.

**Floating or sunk things**
1. `rbx sc --look-at Workspace.Harbor` with `"images":"none"` measures all that is in a map, a stored one too (`ServerStorage.Maps.Harbor`). First comes what floats unlike its kind, then the usual gaps by kind: leave those. What only touches something beside it (a car with its nose in a wall) is a fault too, unless it hangs from that.
2. `rbx bs Workspace.Harbor --ground --push` sets down what stands out, with what stands on it. `rbx bs Workspace.Harbor.Car --ground --push` takes one thing, a sunk one up. Name what you left.
3. One picture, no Play.

**Props you built or changed**
1. `rbx sc --look-at ReplicatedStorage.Props --around` shows each from eight sides and names holes, faces turned the wrong way, faces that flicker and loose pieces, of all things in the folder at once. Fix each line, then look at the picture yourself: is it what it should be, does it stand on something, is it closed from below?
2. Where they stand in the map: `rbx sc --look-at Workspace.Harbor.Awning --around`, which leaves out what a wall or the ground hides.

**Terrain, or a world of thousands of studs**
1. `rbx terrain --help` shows a world file: a height function or a PNG height map, materials by slope and height, water, caves, roads and rivers as `path`, props with a `where`, walls. Write that file, no voxels and no scatter script.
2. `rbx terrain world.luau` builds it in the project in seconds. Read its map and `looksWrong` (holes, places out of reach, pits, things in the air) and repeat until both are right, then `--push`.
3. Judge it as a player: `rbx sc --from 0,60 --look-at -300,-300`, where X,Z is eye height above the ground there, at three places. In Play one `rbx go 1500,900 -p 1` over the way that matters.

To change finished ground give `from`, `to` and `height(x, z, y, material)`: where it returns nil the ground stays. Flatten a road by the height `path` gives, not by the land under it. In `math.noise(x / 900 + seed, z / 900)` whole numbers alone give 0. `rbx terrain` without a file judges the saved world.

**What you build looks made**
- Several shapes instead of one block, a material on wide faces, a darker trim of 0.3 to 1 stud at their ends: from 12 studs behind the character the floor and the nearest wall fill the view.
- One calm base color, a darker shade of it, one accent. Strong colors and Neon only on small things, and on what kills or can be picked up.
- Trim, boards and bands stand out 0.05 from what they lie on: two faces in one plane flicker.
- A building in an empty place gets ground around it and a way to its door. In a new place the side that faces -X is lit, the one that faces -Z is in the shade; the light of the place stays as it is. Inside, light comes from lamps one sees, with `Shadows` on.
- A ProximityPrompt on a wall or behind a counter: `RequiresLineOfSight` off. Of two in reach with one key only one shows, so keep them apart.
- Doors 5 wide and 8 high, rooms 12 high or more, corridors 8 wide, tables 3 high, seats 2.

**New buildings and scenery:** one `l --edit` script makes all of it, `pl -s Workspace` and two pictures follow in the same message, and no other guide is needed. One Model per house or tree in one Folder, a little above the ground; `rbx bs Workspace.Houses --where is:Model --ground --push` sets each down. Then look at the Folder: what rests on a slope on one side and hangs on the other needs a base below. Clone the game's own trees; else `rbx as "pine tree"` and `rbx ai ID`.

**Ways to climb:** the default character is 5.4 studs tall, walks 16 studs a second and jumps 7 up. From the very edge it clears 13 studs to a platform 10 lower, 11 at the same height, 10 at 3 higher, 9 at 6 higher. Leave 2 of them unused. Terrain it walks up to 56 degrees and climbs by jumping to 72.

**Light and mood:** `rbx tr Lighting -F tree,props` and `rbx sg Lighting -c`, since a script that sets it wins. Edit shows the light of Play: change values and take the picture in one message, `--from spawn`. Bloom turns Neon and pale colors white.
