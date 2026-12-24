# Network simulation

See [playtest](playtest.md) for the main workflow.

## Network simulation

`rbx play -s --net high` (also `test`, `play -r`) gives every client of that test a preset: in ordinary Play from the first frame on, loading included, with several clients as each connects. `--net off` drops it, and Studio's own values return when Play ends. `net` changes a client that already runs, by the name or index used by `lc`:

```powershell
rbx net presets                              # Offline template list
rbx net show --player 1
rbx net set --player 1 --preset normal
rbx net set --player 1 --preset mid           # Change that client while Play stays running
rbx net set --player 2 --preset poor          # A different connection for client 2
rbx net set --player 1 --preset high --out-loss 0.2
rbx net restore --player 1                   # Restore values from before the first override
rbx net reset --player 2                     # Zero all six simulation values
```

| Preset | Minimum delay each way | Jitter each way | Packet loss each way | Use |
|---|---:|---:|---:|---|
| `normal` | 15 ms | 2 ms | 0% | Typical low-latency test |
| `mid` | 50 ms | 10 ms | 0.05% | Moderate latency |
| `high` | 100 ms | 15 ms | 0.1% | High latency |
| `poor` | 100 ms | 30 ms | 0.5% | Highly variable, lossy connection |

`poor` keeps jitter at 30 ms: Studio applies jitter cumulatively to a 20 Hz replication stream, so 100 ms made a client fall a whole round behind.

These are test templates, not measured device profiles. Added round-trip delay is at least twice the listed delay. What a client draws of another player is later still: its delay from the server plus about 60 ms of interpolation, 160 ms on `poor`. A server that checks a shot against the past needs that much history. Studio supports 0–1000 ms delay/jitter per direction and at most 0.5% loss; a loss value of `0.5` means **0.5%**, not 50%. Presets do not simulate outages or bandwidth caps.

For custom asymmetric conditions, use `--in-delay`, `--out-delay`, `--in-jitter`, `--out-jitter`, `--in-loss` and `--out-loss`. Inbound means server→client; outbound means client→server. A preset fills all six values; explicit flags override it. Without a preset, omitted settings stay unchanged.

`set`, `reset` and `restore` return the selected runtime/PID, applied settings and changed fields; trust a successful result instead of rereading. `show` returns `settings`, `active` (any non-zero value) and the matching `preset` or `null`. A readback does not prove gameplay works under those conditions. Large latency jumps trigger congestion control—step changes gradually when measuring steady state.

Without `--player`, `net set` in Edit is for every client of every later test, from its join on, so loading and joining under lag are tested too; Studio keeps it until `rbx net reset`. During Play, use `--player`, which changes one client and ends with the test. On a Mac, a Studio opened while such a test runs starts with its lag; `rbx net reset` there clears it.
`play -r`, `test -r` and `test --push` give each player their connection again (`network` in the answer), but not `--plain` or a new `--net`. Clients can differ only in a test with `--players N`, where each has a process of its own; `net` refuses a client that shares one.
`play -s` adds a player's ping to the `ready` line from 80 ms on; `rbx l --server 'return p2:GetNetworkPing()'` reads it in seconds. It follows a change within a few seconds.

This uses Studio's plugin API, not injected game code or OS-level throttling, and does not touch `IncomingReplicationLag`, which stays additive if enabled. See [Roblox's network simulation reference](https://create.roblox.com/docs/studio/testing-modes#network-simulation).
