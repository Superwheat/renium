# Lag and slow connections

```powershell
rbx play -s --net high                       # every client of this test, loading included, also those added later; also on test and play -r
rbx net set -p 2 --preset poor               # one client of the running test
rbx net set -p 1 --preset high --out-loss 0.2
rbx play -s -p 1 --net slow                  # a line that carries little, from the first packet of the join on
rbx net set -p 2 --in-rate 2 --out-rate 0.5  # megabits a second to and from client 2
rbx net watch -p 1                           # KB received, ping, instances and frames of each second
rbx net show -p 1
rbx net restore -p 1                         # the values from before the first change; reset sets all to zero
```

| Preset | Delay each way | Jitter each way | Loss each way | To and from the client |
|---|---:|---:|---:|---:|
| `normal` | 15 ms | 2 ms | 0% | |
| `mid` | 50 ms | 10 ms | 0.05% | |
| `high` | 100 ms | 15 ms | 0.1% | |
| `poor` | 100 ms | 30 ms | 0.5% | |
| `mobile` | 40 ms | 15 ms | 0.1% | 5 and 1.5 Mbit/s |
| `slow` | 100 ms | 30 ms | 0.5% | 1 and 0.4 Mbit/s |

- `--net off` drops it, and Studio's own values return when Play ends, also when Studio is closed in it or crashes.
- Values of your own: `--in-delay`, `--out-delay`, `--in-jitter`, `--out-jitter` (0 to 1000 ms) and `--in-loss`, `--out-loss` (0 to 0.5, where `0.5` means 0.5%). `in` is from server to client. They override the preset, and without a preset what you leave out stays as it is.
- The ping rises by at least twice the delay and follows within a few seconds. `rbx l --server 'return me:GetNetworkPing()'` reads it in seconds. What a client draws of another player is about 60 ms later still, 160 ms on `poor`: a server that checks shots against the past needs that much history.
- Two clients with different connections need a test with `--players N`. `play -r` and `test --push` give each player their connection again, `--plain` and a new `--net` do not.
- Without `-p`, `net set` in Edit is for every client of every later test, until `rbx net reset`.
- A Studio opened in the seconds in which such a test starts has its lag too. `rbx net reset` there clears it.
- When you measure a steady state raise the delay in steps, since Roblox sends less for a while after a large jump.

## A line that carries little

- `--in-rate` and `--out-rate` (0.05 to 1000 Mbit/s, 0 lifts them) hold the packets between server and client back as a slow line does: what it cannot carry yet waits, the ping rises, and what would wait longer than 0.3 s is lost. 1 Mbit/s is 125 KB/s.
- That needs a client with a process of its own, so `--net slow` and `--net mobile` start one, also with `-p 1`. For `net set` start the test with `-p 1 --mode play` or more players: an ordinary Play has server and client in one process and refuses it. Only what goes between server and client is slowed: meshes, pictures and sounds come from Roblox at full speed.
- What a player sees while a large place arrives: `rbx play -s -p 1 --net slow --client-until Main.Shop`, then `rbx net watch -p 1`. On a slow line it counts from the first packet of the join on, also what comes before the game runs there; otherwise from when the game runs, by Studio's own figures: these say `about` and read far too high in a burst. No script of your own has to count along. The start waits as long as the place still arrives. `line` tells how much the line carried, how many packets it lost and how long one waits now.
- One player with a slow line beside one without: `rbx play -s -p 2`, `rbx net set -p 2 --preset slow`, then `rbx sc` of both.
