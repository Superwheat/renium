# Effects

Good: one glance from where the player stands is enough, and it is cheap on a phone. The costliest mistake is choosing the glow before reading the lighting: bloom turns it white.

1. Look, in one call: `rbx tr Lighting -F tree,props`, the object with `--depth 3`, `rbx sg -i -E 'fountain|:Emit\(|shake' -c` for effect code to reuse.
2. Record it in Play.
   - A moment: `inp -p 1 key E --frames-ms 0,100,200,300,500,800`, counted from the input, without sound.
   - A loop, or from the side: `rs -p 1 --look-at Workspace.Fountain --no-ui`, `wait 3s`, `re`. This camera does not show shake and zoom.
   - Sound: `rs -p 1`, `inp`, and `re` lists in `sounds` what played, when, how loud at the player's ear and how far away, and in `soundsWrong` what never loaded, plays twice, clicks or is cut off.
3. Tune the running client with `lc`, write all values into the files once, record the final version, and read its cost with `perf -p 1 --seconds 3`.

- Strong bloom: deep colors, little Neon, `LightEmission` near 0. A texture drawn on black then shows black squares: give that one 1 and a low `Brightness`.
- One motion and one particle layer. More looks busy.
- "Too long" or "too weak": change it by half. A quarter is hardly felt.
- Another sound: `sg -i -E 'sound\w*[.:]play' --in '*Button*'` shows which one plays; press and release may both play, keep one. Choose by `heard`, not by the name: `as "soft tap" --type SoundEffect --creator ProSoundEffects --details --fields id,name,heard` (music: `--type Music --creator APMOfficial`) tells length, loudness, hits and loop, `rf SoundService` or `rf src/PATH/Sounds.luau` the same of the game's own, with the `Volume` that evens each.
- Music under effects: each in a SoundGroup by its `SoundGroup` property, the parent does nothing. Tween the group's `Volume` to duck and both tracks' `Volume` to crossfade; stopping one that is still loud clicks.

Done: the final version seen moving once. Name the constants to tune.
