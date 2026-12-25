# Lag: network simulation

```powershell
rbx play -s --net high                       # every client of this test, loading included, also those added later; also on test and play -r
rbx net set -p 2 --preset poor               # one client of the running test
rbx net set -p 1 --preset high --out-loss 0.2
rbx net show -p 1
rbx net restore -p 1                         # the values from before the first change; reset sets all to zero
```

| Preset | Delay each way | Jitter each way | Loss each way |
|---|---:|---:|---:|
| `normal` | 15 ms | 2 ms | 0% |
| `mid` | 50 ms | 10 ms | 0.05% |
| `high` | 100 ms | 15 ms | 0.1% |
| `poor` | 100 ms | 30 ms | 0.5% |

- `--net off` drops it, and Studio's own values return when Play ends, also when Studio is closed in it or crashes.
- Values of your own: `--in-delay`, `--out-delay`, `--in-jitter`, `--out-jitter` (0 to 1000 ms) and `--in-loss`, `--out-loss` (0 to 0.5, where `0.5` means 0.5%). `in` is from server to client. They override the preset, and without a preset what you leave out stays as it is.
- The ping rises by at least twice the delay and follows within a few seconds. `rbx l --server 'return me:GetNetworkPing()'` reads it in seconds. What a client draws of another player is about 60 ms later still, 160 ms on `poor`: a server that checks shots against the past needs that much history.
- Two clients with different connections need a test with `--players N`. `play -r` and `test --push` give each player their connection again, `--plain` and a new `--net` do not.
- Without `-p`, `net set` in Edit is for every client of every later test, until `rbx net reset`.
- A Studio opened in the seconds in which such a test starts has its lag too. `rbx net reset` there clears it.
- When you measure a steady state raise the delay in steps, since Roblox sends less for a while after a large jump.
- Outages and bandwidth limits are not simulated.
