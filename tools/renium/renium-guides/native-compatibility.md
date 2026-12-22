# Native compatibility

Studio updates do not disable native features by version. `rbx native-probe --pid PID` performs read-only structural checks and prints one verdict per operation. `--require-native` exits unsuccessfully if any operation is degraded. `rbx status` and `rbx dr` include the selected process's cached verdicts and reasons. A passing probe validates locators; it does not claim a runtime stress test passed.

On Windows, `publishAs` locates StudioPublishService in the active Edit model and discovers the method and its defaults from the running Studio. It checks the signature, ownership and identity request. If discovery fails, the probe and Publish As report the same reason. To run the identity read without uploading, use `rbx publish --as PLACE_ID --universe UNIVERSE_ID --dry-run`.

On Windows, `layoutSaving` writes the user's own changes to Studio's window, toolbars and panels where Studio reads them at its next start, within a second of the change, so ending Studio in any way keeps them. It covers the main window and the server and client windows of a test in every connected Studio.
Changes made by Renium, a test or Studio itself are not saved as the user's preference: window sizes, panels, simulated devices, and the render quality and network conditions of one test window. `gfx` and `net` in Edit still persist, because the next test window reads them from Studio's settings file.
A window the user did not change no longer replaces a newer layout when it closes, and Studio's settings files keep newer values another Studio saved. Studio takes its panels apart while it plays in the same window, so a panel moved during such a Play is saved when Play stops. Studio saves the settings of the in-game menu when the game ends.
A Studio build without a needed Qt function or layout name saves as it does without Renium, and the verdict names what is missing.

A failed operation uses its available plugin path. Source verification remains available. Protected values without a lossless bridge path remain pending with a precise error. Optional voxel-history acceleration can be degraded while ordinary history recording and explicit Terrain rollback work.

Maintainers: `powershell -File tools/renium/tests/native-canary.ps1` downloads the current WindowsStudio64 deployment into a unique scratch directory, launches its scratch place without taking focus, probes it and writes a per-operation table. It stops only its own scratch window and leaves evidence. Use `-Studio PATH -Place FILE` to compare an installed build.
The scheduled **Studio native canary** workflow runs on `self-hosted, Windows, X64` and fails for any degraded operation except the optional voxel-history acceleration.

When a probe fails, retain `probes.json` and the deployment manifest; compare executable code/RTTI and update the narrow locator in `src/studio/native/serializer`. Add a relocated-layout regression and rerun probes plus the affected operation on a scratch place, including reconnects. Never extend a build allowlist or relax allocator/ownership checks to make a probe pass. Windows CI does not verify macOS runtime behavior.

macOS uses the same verdict model. Its local-save locator follows function boundaries, the serializer call graph and libc++ ownership. Studio action probes look up the window's QAction without activating it. Viewport capture accepts both the engine and launcher bundle layouts and checks Screen Recording access without opening a permission prompt.
Service deserialization, native attribute observation and package actions still lack macOS implementations or verified bindings. PID-scoped native input was removed before these probes were introduced; macOS input uses the Studio bridge.
`layoutSaving` is also missing there: it needs the same Qt and docking functions rebound in the macOS helper, that helper in Studios the user opened, and the time of the last user input from `CGEventSourceSecondsSinceLastEventType`. These gaps report degraded even when their bridge alternatives work.
Voxel playback remains optional and requires its own verified binding; ordinary history and explicit Terrain restoration work without it.
