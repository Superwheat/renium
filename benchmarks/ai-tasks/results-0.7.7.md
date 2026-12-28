| One run of all 8 prompts (sum of the means) | Renium 0.7.7 | Studio MCP | Renium |
|---|---:|---:|---:|
| Runs passing every check | 24 / 24 | 24 / 24 |  |
| Time | 27m 25s | 35m 03s | 28% faster |
| Tool calls | 65 | 342 | 5.3x fewer |
| Tokens of tool calls and their answers (`o200k_base`) | 79,541 | 207,440 | 2.6x fewer |
| Tokens Claude read for the first time and wrote | 439,849 | 782,459 | 1.8x fewer |
| Tokens reread from the cache | 1,612,706 | 8,647,457 | 5.4x fewer |
| Cost at API list prices | $5.10 | $9.90 | 48% cheaper |

| Prompt | Tool | Passed | Mean time | Fastest to slowest | Tool calls | Tool tokens | First-read and written tokens | Reread tokens | Cost |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Coin game | Renium 0.7.7 | 3 / 3 | 98 s | 81 to 119 s | 6 | 4,478 | 28,843 | 141,767 | $0.35 |
| Coin game | Studio MCP | 3 / 3 | 140 s | 109 to 162 s | 29 | 17,336 | 67,299 | 727,033 | $0.83 |
| Obby | Renium 0.7.7 | 3 / 3 | 261 s | 201 to 367 s | 9 | 7,518 | 54,432 | 180,635 | $0.65 |
| Obby | Studio MCP | 3 / 3 | 507 s | 438 to 594 s | 32 | 23,871 | 96,735 | 814,651 | $1.23 |
| Sword | Renium 0.7.7 | 3 / 3 | 147 s | 133 to 167 s | 7 | 4,687 | 41,680 | 144,229 | $0.49 |
| Sword | Studio MCP | 3 / 3 | 127 s | 123 to 132 s | 32 | 24,615 | 91,266 | 626,124 | $1.01 |
| Lost coins | Renium 0.7.7 | 3 / 3 | 29 s | 24 to 32 s | 4 | 4,141 | 27,787 | 119,066 | $0.26 |
| Lost coins | Studio MCP | 3 / 3 | 65 s | 58 to 75 s | 27 | 12,065 | 42,282 | 536,943 | $0.51 |
| Lag after 10 min | Renium 0.7.7 | 3 / 3 | 88 s | 86 to 91 s | 6 | 7,155 | 24,223 | 137,123 | $0.25 |
| Lag after 10 min | Studio MCP | 3 / 3 | 279 s | 233 to 310 s | 21 | 16,905 | 58,227 | 426,594 | $0.63 |
| Pet shop | Renium 0.7.7 | 3 / 3 | 301 s | 256 to 341 s | 9 | 18,204 | 94,708 | 191,052 | $1.07 |
| Pet shop | Studio MCP | 3 / 3 | 305 s | 288 to 321 s | 59 | 35,169 | 136,827 | 1,399,832 | $1.77 |
| Trading | Renium 0.7.7 | 3 / 3 | 624 s | 420 to 740 s | 18 | 27,007 | 126,781 | 550,136 | $1.57 |
| Trading | Studio MCP | 3 / 3 | 482 s | 338 to 572 s | 83 | 47,177 | 180,241 | 2,994,174 | $2.57 |
| Shop on phones | Renium 0.7.7 | 3 / 3 | 96 s | 86 to 105 s | 6 | 6,352 | 41,395 | 148,698 | $0.46 |
| Shop on phones | Studio MCP | 3 / 3 | 197 s | 185 to 220 s | 58 | 30,302 | 109,583 | 1,122,108 | $1.35 |

| Set aside | Tool | Round | Time | Tool calls | Passed | Lowest free memory |
|---|---|---:|---:|---:|---|---:|
| Coin game | Renium 0.7.7 | 1 | 104.3 s | 5 | yes | 2.3 GB |
| Lag after 10 min | Renium 0.7.7 | 2 | 80.8 s | 7 | yes | 2.3 GB |
| Lag after 10 min | Renium 0.7.7 | 2 | 80.8 s | 7 | yes | 1.5 GB |
| Lag after 10 min | Studio MCP | 2 | 313.8 s | 19 | yes | 0.2 GB |
| Lag after 10 min | Studio MCP | 2 | 369.3 s | 22 | yes | 0.0 GB |
| Obby | Renium 0.7.7 | 1 | 273.9 s | 10 | yes | 0.1 GB |
| Obby | Studio MCP | 1 | 516.8 s | 26 | yes | 0.6 GB |
| Obby | Studio MCP | 2 | 825.2 s | 39 | yes | 0.0 GB |
| Sword | Renium 0.7.7 | 1 | 169.3 s | 6 | yes | 0.0 GB |
| Sword | Studio MCP | 1 | 148.5 s | 33 | yes | 0.0 GB |
| Sword | Studio MCP | 1 | 164.0 s | 30 | yes | 1.5 GB |
