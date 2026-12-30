| One run of all 8 prompts (sum of the means) | Renium 0.7.9 | Studio MCP | robloxstudio-mcp | Renium beside Studio MCP | Renium beside robloxstudio-mcp |
|---|---:|---:|---:|---:|---:|
| Runs passing every check | 24 / 24 | 24 / 24 | 24 / 24 |  |  |
| Tool calls | 53 | 341 | 365 | 6.4x fewer | 6.9x fewer |
| Tokens of tool calls and their answers (`o200k_base`) | 82,431 | 180,240 | 115,092 | 2.2x fewer | 1.4x fewer |
| Tokens Claude read for the first time and wrote | 440,528 | 684,881 | 501,770 | 1.6x fewer | 1.1x fewer |
| Tokens reread from the cache | 1,804,804 | 7,739,278 | 6,369,872 | 4.3x fewer | 3.5x fewer |
| Cost at API list prices | $5.12 | $8.97 | $6.92 | 43% cheaper | 26% cheaper |

| Prompt | Tool | Passed | Tool calls | Tool tokens | First-read and written tokens | Reread tokens | Cost |
|---|---|---:|---:|---:|---:|---:|---:|
| Coin game | Renium 0.7.9 | 3 / 3 | 7 | 5,705 | 37,973 | 177,469 | $0.43 |
| Coin game | Studio MCP | 3 / 3 | 21 | 11,153 | 46,066 | 431,720 | $0.57 |
| Coin game | robloxstudio-mcp | 3 / 3 | 25 | 4,511 | 29,840 | 416,686 | $0.41 |
| Obby | Renium 0.7.9 | 3 / 3 | 7 | 7,063 | 56,590 | 161,797 | $0.67 |
| Obby | Studio MCP | 3 / 3 | 25 | 17,832 | 78,988 | 475,711 | $0.98 |
| Obby | robloxstudio-mcp | 3 / 3 | 53 | 21,844 | 90,209 | 675,689 | $1.21 |
| Sword | Renium 0.7.9 | 3 / 3 | 5 | 7,792 | 43,664 | 159,263 | $0.50 |
| Sword | Studio MCP | 3 / 3 | 34 | 19,324 | 75,042 | 441,734 | $0.87 |
| Sword | robloxstudio-mcp | 3 / 3 | 42 | 9,741 | 52,694 | 693,736 | $0.72 |
| Lost coins | Renium 0.7.9 | 3 / 3 | 4 | 5,045 | 23,839 | 127,177 | $0.24 |
| Lost coins | Studio MCP | 3 / 3 | 25 | 11,420 | 39,577 | 477,385 | $0.48 |
| Lost coins | robloxstudio-mcp | 3 / 3 | 19 | 5,240 | 22,797 | 268,565 | $0.28 |
| Lag after 10 min | Renium 0.7.9 | 3 / 3 | 4 | 7,579 | 29,136 | 109,563 | $0.29 |
| Lag after 10 min | Studio MCP | 3 / 3 | 28 | 15,743 | 49,735 | 433,013 | $0.58 |
| Lag after 10 min | robloxstudio-mcp | 3 / 3 | 30 | 9,109 | 32,534 | 473,657 | $0.42 |
| Pet shop | Renium 0.7.9 | 3 / 3 | 6 | 18,023 | 91,156 | 296,655 | $1.08 |
| Pet shop | Studio MCP | 3 / 3 | 48 | 29,051 | 111,327 | 1,001,508 | $1.44 |
| Pet shop | robloxstudio-mcp | 3 / 3 | 69 | 25,976 | 100,075 | 1,295,535 | $1.40 |
| Trading | Renium 0.7.9 | 3 / 3 | 15 | 25,601 | 117,079 | 645,402 | $1.46 |
| Trading | Studio MCP | 3 / 3 | 105 | 46,262 | 184,870 | 3,410,436 | $2.78 |
| Trading | robloxstudio-mcp | 3 / 3 | 87 | 26,521 | 115,338 | 1,888,945 | $1.72 |
| Shop on phones | Renium 0.7.9 | 3 / 3 | 4 | 5,622 | 41,091 | 127,479 | $0.44 |
| Shop on phones | Studio MCP | 3 / 3 | 56 | 29,455 | 99,276 | 1,067,771 | $1.26 |
| Shop on phones | robloxstudio-mcp | 3 / 3 | 40 | 12,151 | 58,283 | 657,059 | $0.75 |

Checks that did not run, although the other games of that prompt went through them: none.

Times are left out: other work kept the machine full, so they do not count.

| Set aside | Tool | Round | Tool calls | Cost | Why |
|---|---|---:|---:|---:|---|
| Lag after 10 min | Renium 0.7.9 | 2 | 5 | $0.29 | Another game of this round was spoiled. The round was made again with all three tools. |
| Lag after 10 min | robloxstudio-mcp | 2 | 37 | $0.48 | While this game was made, the line between the agents' computer and the machine with the Studios was down for 20 s and the processors of the agents' computer were full for 19 s. The round was made again with all three tools. |
| Lag after 10 min | Studio MCP | 2 | 27 | $0.54 | While this game was made, the line between the agents' computer and the machine with the Studios was down for 22 s and the processors of the agents' computer were full for 19 s. The round was made again with all three tools. |
| Lag after 10 min | Renium 0.7.9 | 3 | 5 | $0.27 | Another game of this round was spoiled. The round was made again with all three tools. |
| Lag after 10 min | robloxstudio-mcp | 3 | 28 | $0.44 | Another game of this round was spoiled. The round was made again with all three tools. |
| Lag after 10 min | Studio MCP | 3 | 30 | $0.59 | While this game was made, the processors of the agents' computer were full for 20 s. The round was made again with all three tools. |
| Obby | Renium 0.7.9 | 2 | 8 | $0.66 | Another game of this round was spoiled. The round was made again with all three tools. |
| Obby | robloxstudio-mcp | 2 | 34 | $0.77 | Another game of this round was spoiled. The round was made again with all three tools. |
| Obby | Studio MCP | 2 | 44 | $1.44 | While this game was made, the line between the agents' computer and the machine with the Studios was down for 86 s. The round was made again with all three tools. |
| Obby | Renium 0.7.9 | 3 | 7 | $0.66 | While this game was made, the line between the agents' computer and the machine with the Studios was down for 80 s. The round was made again with all three tools. |
| Obby | robloxstudio-mcp | 3 | 28 | $0.82 | While this game was made, the line between the agents' computer and the machine with the Studios was down for 80 s. The round was made again with all three tools. |
| Obby | Studio MCP | 3 | 36 | $1.54 | While this game was made, the line between the agents' computer and the machine with the Studios was down for 80 s. The round was made again with all three tools. |
| Shop on phones | Renium 0.7.9 | 1 | 5 | $0.44 | While this game was made, the line between the agents' computer and the machine with the Studios was down for 22 s and the processors of the agents' computer were full for 19 s. The round was made again with all three tools. |
| Shop on phones | robloxstudio-mcp | 1 | 34 | $0.57 | While this game was made, the line between the agents' computer and the machine with the Studios was down for 20 s and the processors of the agents' computer were full for 19 s. The round was made again with all three tools. |
| Shop on phones | Studio MCP | 1 | 48 | $1.07 | While this game was made, the line between the agents' computer and the machine with the Studios was down for 22 s and the processors of the agents' computer were full for 19 s. The round was made again with all three tools. |
| Shop on phones | Renium 0.7.9 | 2 | 9 | $0.49 | While this game was made, the line between the agents' computer and the machine with the Studios was down for 22 s. The round was made again with all three tools. |
| Shop on phones | robloxstudio-mcp | 2 | 57 | $1.01 | While this game was made, the line between the agents' computer and the machine with the Studios was down for 22 s. The round was made again with all three tools. |
| Shop on phones | Studio MCP | 2 | 66 | $1.38 | While this game was made, the line between the agents' computer and the machine with the Studios was down for 22 s. The round was made again with all three tools. |
| Trading | Renium 0.7.9 | 3 | 14 | $1.47 | While this game was made, the line between the agents' computer and the machine with the Studios was down for 86 s. The round was made again with all three tools. |
| Trading | robloxstudio-mcp | 3 | 89 | $1.78 | Another game of this round was spoiled. The round was made again with all three tools. |
| Trading | Studio MCP | 3 | 92 | $2.68 | While this game was made, the line between the agents' computer and the machine with the Studios was down for 86 s. The round was made again with all three tools. |
| Coin game | Renium 0.7.9 | 1 | 6 | $0.33 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Coin game | Renium 0.7.9 | 2 | 6 | $0.38 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Coin game | Renium 0.7.9 | 3 | 10 | $0.39 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Lag after 10 min | Renium 0.7.9 | 1 | 6 | $0.31 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Lag after 10 min | Renium 0.7.9 | 2 | 4 | $0.30 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Lag after 10 min | Renium 0.7.9 | 3 | 5 | $0.30 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Obby | Renium 0.7.9 | 1 | 6 | $0.64 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Obby | Renium 0.7.9 | 2 | 14 | $0.83 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Obby | Renium 0.7.9 | 3 | 8 | $0.60 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Pet shop | Renium 0.7.9 | 1 | 8 | $1.13 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Pet shop | Renium 0.7.9 | 2 | 10 | $1.16 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Pet shop | Renium 0.7.9 | 3 | 8 | $1.07 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Shop on phones | Renium 0.7.9 | 1 | 5 | $0.41 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Shop on phones | Renium 0.7.9 | 2 | 9 | $0.51 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Shop on phones | Renium 0.7.9 | 3 | 8 | $0.48 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Lost coins | Renium 0.7.9 | 1 | 4 | $0.20 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Lost coins | Renium 0.7.9 | 2 | 8 | $0.24 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Lost coins | Renium 0.7.9 | 3 | 5 | $0.23 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Sword | Renium 0.7.9 | 1 | 10 | $0.59 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Sword | Renium 0.7.9 | 2 | 17 | $0.74 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Sword | Renium 0.7.9 | 3 | 7 | $0.49 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Trading | Renium 0.7.9 | 1 | 14 | $1.24 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Trading | Renium 0.7.9 | 2 | 18 | $1.50 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
| Trading | Renium 0.7.9 | 3 | 12 | $1.28 | The benchmark's setup had left out the guide that Renium installs, so Renium's 24 games were made again. |
