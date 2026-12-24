# Effects

Good: one glance from where the player stands is enough, and it is cheap on a phone. The costliest mistake is choosing the glow before reading the lighting: bloom turns it white.

1. Look, in one call: `rbx tr Lighting -F tree,props`, the object with `--depth 3`, `rbx sg -i -E 'fountain|:Emit\(|shake' -c` for effect code to reuse.
2. Choose textures by eye: `as "smoke flipbook" --type Decal --limit 12 --shot`.
3. Tune the effect alone, in Edit: `sc --look-at ReplicatedStorage.VFX.Hit --frames-ms 0,60,120,250,500` plays it. Change values with `bs` and `sc` in one message.
4. See it in Play.
   - A moment: `inp -p 1 key E --frames-ms 0,100,200,300,500,800` (from the side with `--look-at Workspace.Dummy --no-ui`, which does not show shake and zoom), or what a script starts: `sc -p 1 --run 'VFX.hit(root().Position)' --frames-ms 0,60,120,250,500`. `motion` has the start of each sound and the camera's shake: flash, sound and shake begin within 0.05 s.
   - A loop: `rs -p 1 --look-at Workspace.Fountain --no-ui`, `wait 3s`, `re`.
   - Sound: `inp -p 1 key E` names in `changed` each sound it played, `rs -p 1`, `inp --frames-ms` and `re` list in `sounds` what played, when, how loud at the player's ear and how far away, and in `soundsWrong` what never loaded, plays twice, clicks or is cut off.
5. Look once at quality 1 (`gfx 1`, `sc`, `gfx restore`): what the player must read is still there. Read the cost with `perf -p 1 --seconds 3`.

- Strong bloom: deep colors, little Neon, `LightEmission` near 0. A texture drawn on black needs 1 and a low `Brightness`.
- One motion and one particle layer. More looks busy.
- A hit: one frame of flash, a burst with high Drag that is gone in 0.3 s, few slow leftovers. `Acceleration` is in world space, one emitter gives at most 400 particles a second and 100 on phones, Transparency ends at 1.
- "Too long" or "too weak": change it by half. A quarter is hardly felt.
- Another sound: `changed` of `inp -p 1 click Shop.Buy` names what played; press and release may both play, keep one. Choose by `heard`, not by the name: `as "soft tap" OLD_ID --type SoundEffect --creator ProSoundEffects --details --fields id,name,heard` (music: `--type Music --creator APMOfficial`) tells length, loudness, hits and loop of the found and the old one, `rf SoundService` or `rf src/PATH/Sounds.luau` the same of the game's own, with the `Volume` that evens each.
- Music under effects: each in a SoundGroup by its `SoundGroup` property, the parent does nothing. Tween the group's `Volume` to duck and both tracks' `Volume` to crossfade; stopping one that is still loud clicks.

Done: the final version seen moving once. Name the constants to tune.
