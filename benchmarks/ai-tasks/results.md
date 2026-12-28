| One run of all 8 prompts (sum of the means) | Renium 0.7.8 | Studio MCP | robloxstudio-mcp | Renium beside Studio MCP | Renium beside robloxstudio-mcp |
|---|---:|---:|---:|---:|---:|
| Runs passing every check | 24 / 24 | 24 / 24 | 24 / 24 |  |  |
| Time | 19m 06s | 35m 59s | 26m 48s | 88% faster | 40% faster |
| Tool calls | 38 | 342 | 308 | 8.9x fewer | 8.0x fewer |
| Tokens of tool calls and their answers (`o200k_base`) | 71,314 | 180,039 | 95,945 | 2.5x fewer | 1.3x fewer |
| Tokens Claude read for the first time and wrote | 404,787 | 706,292 | 461,284 | 1.7x fewer | 1.1x fewer |
| Tokens reread from the cache | 1,261,600 | 6,899,407 | 4,991,151 | 5.5x fewer | 4.0x fewer |
| Cost at API list prices | $4.60 | $8.96 | $6.12 | 49% cheaper | 25% cheaper |

| Prompt | Tool | Passed | Mean time | Fastest to slowest | Tool calls | Tool tokens | First-read and written tokens | Reread tokens | Cost |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|
| Coin game | Renium 0.7.8 | 3 / 3 | 98 s | 79 to 111 s | 6 | 4,394 | 34,783 | 176,103 | $0.40 |
| Coin game | Studio MCP | 3 / 3 | 100 s | 94 to 103 s | 19 | 11,054 | 47,547 | 488,639 | $0.58 |
| Coin game | robloxstudio-mcp | 3 / 3 | 116 s | 98 to 151 s | 26 | 6,213 | 35,348 | 467,841 | $0.48 |
| Obby | Renium 0.7.8 | 3 / 3 | 178 s | 169 to 188 s | 4 | 6,477 | 51,379 | 109,741 | $0.60 |
| Obby | Studio MCP | 3 / 3 | 524 s | 314 to 640 s | 26 | 17,195 | 81,273 | 504,932 | $1.01 |
| Obby | robloxstudio-mcp | 3 / 3 | 348 s | 315 to 402 s | 38 | 12,226 | 72,448 | 617,219 | $0.98 |
| Sword | Renium 0.7.8 | 3 / 3 | 110 s | 104 to 119 s | 4 | 5,576 | 40,185 | 120,335 | $0.46 |
| Sword | Studio MCP | 3 / 3 | 120 s | 103 to 132 s | 29 | 10,602 | 56,684 | 384,430 | $0.68 |
| Sword | robloxstudio-mcp | 3 / 3 | 136 s | 109 to 151 s | 27 | 5,898 | 40,355 | 365,310 | $0.52 |
| Lost coins | Renium 0.7.8 | 3 / 3 | 33 s | 32 to 34 s | 3 | 4,903 | 22,684 | 91,885 | $0.22 |
| Lost coins | Studio MCP | 3 / 3 | 61 s | 58 to 65 s | 27 | 10,924 | 39,344 | 443,053 | $0.47 |
| Lost coins | robloxstudio-mcp | 3 / 3 | 51 s | 40 to 58 s | 17 | 4,780 | 21,427 | 256,064 | $0.26 |
| Lag after 10 min | Renium 0.7.8 | 3 / 3 | 88 s | 81 to 95 s | 4 | 6,821 | 27,610 | 107,238 | $0.27 |
| Lag after 10 min | Studio MCP | 3 / 3 | 293 s | 270 to 312 s | 22 | 19,361 | 56,380 | 385,701 | $0.60 |
| Lag after 10 min | robloxstudio-mcp | 3 / 3 | 171 s | 125 to 204 s | 25 | 7,647 | 28,790 | 383,801 | $0.36 |
| Pet shop | Renium 0.7.8 | 3 / 3 | 266 s | 232 to 306 s | 7 | 18,818 | 92,007 | 274,360 | $1.08 |
| Pet shop | Studio MCP | 3 / 3 | 294 s | 263 to 338 s | 60 | 28,562 | 124,112 | 859,777 | $1.56 |
| Pet shop | robloxstudio-mcp | 3 / 3 | 261 s | 242 to 277 s | 62 | 20,518 | 88,866 | 859,480 | $1.17 |
| Trading | Renium 0.7.8 | 3 / 3 | 295 s | 266 to 318 s | 7 | 19,234 | 99,153 | 270,301 | $1.17 |
| Trading | Studio MCP | 3 / 3 | 539 s | 464 to 602 s | 96 | 52,970 | 197,020 | 2,794,123 | $2.75 |
| Trading | robloxstudio-mcp | 3 / 3 | 363 s | 333 to 404 s | 68 | 24,979 | 111,145 | 1,426,485 | $1.57 |
| Shop on phones | Renium 0.7.8 | 3 / 3 | 79 s | 75 to 83 s | 4 | 5,093 | 36,987 | 111,636 | $0.39 |
| Shop on phones | Studio MCP | 3 / 3 | 229 s | 184 to 276 s | 64 | 29,371 | 103,932 | 1,038,750 | $1.32 |
| Shop on phones | robloxstudio-mcp | 3 / 3 | 162 s | 110 to 209 s | 45 | 13,683 | 62,905 | 614,950 | $0.78 |

Checks that did not run, although the other games of that prompt went through them: none.

| Set aside | Tool | Round | Time | Tool calls | Passed | Lowest free memory |
|---|---|---:|---:|---:|---|---:|
