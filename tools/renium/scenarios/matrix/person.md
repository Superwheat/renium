# Somebody works in Studio while agents do: situation matrix

Enumerated 2027-01-01. What a person at Studio has selected, sees, drags and writes stays theirs. Size small = baseplate fixture.

| id | feature | precondition | action | must-hold | size |
|---|---|---|---|---|---|
| PERS-001 | pushes | a script open with the cursor in a line, two instances selected, a step to undo | `ps` of that script with lines above, then on both sides of the cursor; of a new script | the cursor is in its line, the selection had no event, view and step to undo are the same | small |
| PERS-002 | pictures of something else | the same without an open script | `sc --look-at`, `--around`, `--levels --fov` | between the frames the camera is theirs, selection and steps are the same | small |
| PERS-003 | a test | a script in front with the cursor in a line; on Windows with `RENIUM_SCENARIO_POINTER` somebody is in that Studio | `play -s`, `-r`, `-x`; a test the game ends; one without a script in front | the script is in front again with its cursor, and no other comes | small |
| PERS-004 | the user's own Play | a test that Renium did not start | an agent's `play -x`, `-r`, `-s`, `test --push`, then `play -x --users-play` | the same Play runs on, each answer says whose it is, reading works; the last one ends it | small |
| PERS-005 | pictures, in the window | Windows, Studio in front, `RENIUM_SCENARIO_POINTER` | `sc --look-at`, `--around`, `--size` of a red block far away | no frame of the window shows the red block | small |
| PERS-006 | the panels in a test | Windows, a test started behind another window, `RENIUM_SCENARIO_POINTER` | somebody comes to Studio, or to the window of one of two players, and moves the mouse | the Explorer is there within 3 s, in the player's window within 10 s | small |
| PERS-007 | typing | Windows, a script in front, `RENIUM_SCENARIO_POINTER` | somebody types a line while `sp File`, `sp Explorer`, `ps` run | the line is whole | small |
| PERS-008 | dragging | Windows, a red block in the view, `RENIUM_SCENARIO_POINTER` | somebody drags the block while `ps`, `sc --look-at` run | it moved, and one step to undo brings it back | small |
| PERS-009 | undo in a new Studio | a Studio with a window that was just opened, a part as the last step | `sc --look-at`, `--around` | the last step to undo is still theirs | small |
| PERS-010 | a saved place | a part, a stored part, a rig with an animation, the place saved | `sc --look-at`, `--around`, of the stored part, `--no-ui`, `--play`; then a change of theirs and a picture | Studio has nothing to save, and after their change it has | small |
| PERS-011 | the end of a test somebody plays in | Windows, a script in front, `RENIUM_SCENARIO_POINTER` | somebody clicks into the game and holds W while `play -x` runs; then a test in which only `inp` presses W and clicks | nothing is typed into the script and the 3D view stays; after the second test the script is in front again | small |
