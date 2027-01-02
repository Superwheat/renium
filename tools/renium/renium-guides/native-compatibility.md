# Native compatibility: what works after a Studio update

Some of what Renium does calls functions inside Studio. After an update of Studio it looks for each of them again.

```powershell
rbx status                                       # the verdicts of the connected Studio; also in rbx dr
rbx native-probe --pid PID                       # one verdict per operation, with the reason
rbx native-probe --studio PATH_TO_STUDIO_EXE     # of a Studio that is not running
rbx native-patch update                          # signed patches for the installed Studio, which Renium also fetches by itself
```

- `native`: the operation is there. This is not a test of what it does.
- `degraded`: this Studio has changed, and the reason says what was found instead. Renium uses the plugin where that can do the job. A protected value it cannot move safely stays pending with an error. Run `rbx upd apply` and `rbx native-patch update`, and if it stays, report it (`RENIUM/bug-reports.md`).
- `unsupported`: this system has no such operation.
- `runningOnly`: only a running Studio can tell.

`--require-native` fails when anything is degraded.

## What single operations mean for the user

- `studioActions`: without it `rbx save` and `rbx sx --save` cannot save.
- `publishAs`: `rbx publish --as PLACE_ID --universe UNIVERSE_ID --dry-run` tests it without an upload.
- `textureMemory`: without it `rbx perf assets` refuses.
- `separateSaves`: without it `--saves copy` does not start.
- `layoutSaving`: what the user changes of Studio's windows, toolbars and panels is saved within a second, so ending Studio in any way keeps it. A panel moved during ordinary Play is saved when Play stops. What Renium, a test or Studio changes is not saved as the user's, except `gfx` and `net` in Edit.
- `instanceLimit`: Studio opens any number of windows, without its notes about low resources and the maximum number of windows, and a window of a test has 10 s instead of 4 to learn what it runs. Renium sets the flags `FIntStudioMaxInstanceCount`, `FIntStudioPerInstanceMemoryMB`, and `FIntServerAndClientsTestExecutorFetchTestArgTaskTimeoutInMs` for the Studios that start from then on: on Windows in `ClientSettings` beside Studio's program, on a Mac in `~/Library/Roblox/ClientSettings`, on Linux beside Studio's program and under `[studio.fflags]` in Vinegar's configuration, from which Vinegar writes that file anew when no Studio is open yet. A value the user set stays.
- `signIn`: Studios that start together take turns with renewing the sign-in. A Studio without it that starts beside others can sign the user out everywhere. On Windows and Linux it covers the Studios Renium starts, and others while Renium's background process runs. On Linux `rbx so` also starts one Studio after the other in the last two of its 15 minutes. Without `signIn` a test there does so too, and `play -s -p N` waits up to a minute so that the server renews the sign-in before the players log in.
- `testPanels`: a test that Renium starts leaves out those of Studio's own panels that only a person looks at, such as the Explorer, the ribbon and the Assistant, because they take longer to start than the game does. Studio loads them as soon as somebody has the open Studio in front, and in the windows of a test once they click or type there; moving the mouse over such a window or bringing it to the front does not. A test the user starts in Studio has them all at once. While `StudioMCP` runs, the Assistant loads too, because Studio's own tools need it. Without `testPanels` a test starts with all of them.
- `meshWait`: a test that ends while its game makes a `MeshPart` from a mesh of its own with `CreateMeshPartAsync` made Studio stand still for good. With it that call fails with an error instead, as it does for any mesh that cannot be loaded. It also covers tests stopped by hand.
- `testCopy`: `play --with` and `--random` with one player run in the open Studio, because Renium changes the copy of the place that Studio makes for that Play. Without it such a test has a server of its own, in two more windows.
- `pace`: while a command waits in a test, the next frame begins as soon as the last one is done, so 30 s of the game often take 5 to 10. The game gets the same frames, and the same seconds by each of its clocks. Without it a command waits as long as the game takes.
- `weakPlayer`: one player of a test gets a line that carries little (`rbx net set -p 1 --in-rate`) or a slow processor (`rbx pf use NAME -p 1`). Without it delay, jitter and loss still work.
- `shaderCache` (Windows): NVIDIA's driver keeps its shader cache in Studio's memory, a file that grows to many gigabytes. Renium takes it out half a minute after Studio starts and whenever 256 MB or more are back. `mappedMB` is the size of the file, `residentMB` what was in memory after the last of `checks`, `lastReleasedMB` what was taken out. `mappedMB` 0 means that this Studio maps no such file. `RENIUM_NO_STUDIO_PATCHES=1` in the environment Studio starts with leaves it in. The driver reads the whole file before Studio draws, so Renium's background process deletes one of more than 256 MB in `%LOCALAPPDATA%\NVIDIA\DXCache` once no Studio uses it; the driver begins a new one.
- `memoryAreas` (Linux): Linux limits the memory areas of a process, in Ubuntu 22.04 and Debian 12 to 65,530 (`sysctl vm.max_map_count`). A Studio with a large place reached that after long work and crashed. Renium has Studio keep its free memory in one piece, which takes no more of it. `givesBack` true means that it does not yet.

On a Mac Renium sets `MIMALLOC_PURGE_DELAY=0` and `MIMALLOC_PAGE_COMMIT_ON_DEMAND=1` in the environment of each Studio that starts, also of one the user opens. Studio then gives back memory that it no longer uses, as Roblox has it do on Windows, and holds about 1 GB less. Values that are set already stay.

## Linux

Studio is the Windows program there and runs in Wine, so the Windows Renium does these operations. It lies beside `renium` in the package as `renium.exe`. Renium starts it in the Wine of each open Studio, and it ends with that Studio or with Renium. Where it cannot, one line says why, and everything goes through the plugin, which is slower and leaves protected properties out.

`shaderCache`, `rbx pf` for all of Studio and `RENIUM_INPUT_OS` are for Windows itself.

## What a Mac does not have

`layoutSaving`. In a Studio before 0.745 protected properties go through the plugin.

## For maintainers of Renium

- `powershell -File tools/renium/tests/native-canary.ps1` downloads the current Windows Studio into a scratch folder, probes its files, starts it with a scratch place in the background, probes it again and writes a table of both. `-Studio PATH -Place FILE` takes an installed one. `tools/renium/tests/native-canary.sh RENIUM VERSION DIRECTORY` reads a Mac Studio's executable without starting it.
- The workflow **Studio native canary** does both for every new release of Studio, and fails until a degraded operation is fixed.
- When a probe fails keep `probes.json` and the deployment manifest, and correct what the lookup in `src/studio/native/serializer` knows (Windows in `x64/`, Mac in `macos_lookup.rs`, `macos_panels.rs`, and `arm64_flow.rs`). A lookup accepts exactly one place or reports what it found.
- Never match instruction bytes, registers or distances, never extend a list of allowed builds, and never relax the checks of allocator or ownership to make a probe pass.
- Add the new form as a small made-up sample beside the old one, then run the probes and the affected operation on a scratch place, with reconnects. CI on Windows proves nothing about a running Mac Studio.
