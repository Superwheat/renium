# Studio itself, and Roblox through it

Rows of `areas/studio.py`. A row that publishes needs `~/.renium-scenarios.json` with `{"universe": ID, "place": ID}`, a private experience of the account Studio is signed in with; without it the row stays with what needs none.

| id | feature | precondition | action | must-hold | covered by | size |
|---|---|---|---|---|---|---|
| PLUG-101 | native operations | H1 open | `rbx native-probe --pid PID`; on Linux 40 more times, four at once | every operation this system has is found in the installed Studio; no start of the helper in Wine hangs | `studio.py:every_native_operation_is_found` | small |
| PLUG-102 | one Studio for many opens | no Studio | three `rbx so` of one place at once, then two `rbx pl` | all connected, one pid, one edit client; the pulls go through at once | `studio.py:one_studio_for_many_opens` | small |
| PLUG-103 | place another daemon has | H1 open | `rbx --daemon OTHER so Scenario.rbxl` | told at once whose the place is; the Studio still answers its own daemon | `studio.py:a_place_another_daemon_has` | small |
| PLUG-104 | publish goes where it went | H1 open, never published | `rbx publish`; `publish --as ID --universe ID`, then `publish` | refused with the way to name a destination; then both versions at the destination | `studio.py:publish_goes_where_it_went` | small |
| PLUG-105 | requests without a key | H1 open, no API key | `rbx oc games`, `oc key --universe ID`, `oc data stores` | the games of the account Studio is signed in with; what the user allows (without a window: that there is no key); the way to a key where one is needed | `studio.py:requests_without_a_key` | small |
| PLUG-106 | tools of Studio | H1 open | `rbx tool`, `rbx tool list_roblox_skills` | lists the tools of Studio's own MCP server without the one that asks for more rights, and runs one (without a window: says that it is not there) | `studio.py:tools_of_studio` | small |
| PLUG-107 | packages of Roblox | a second place with somebody else's package at version 1 and one of the account's own | `rbx pd`, `pp`, `pu` of the first; `pu` of one that only its makers may update; `pd` and a push into the second | refused with the reason; the newest version, with nothing selected; Roblox's own refusal told; Changed, and the script inside edited | `studio.py:packages_of_roblox` | small |
| PLUG-108 | script of a data file on both sides | H1 open, a Rojo project that maps a folder with Prices.json | push it twice; edit the script in Studio and the file; `rbx ps`, `rbx ps shop/Prices.json` | the push tells of Studio's edit, which stays; then the file's text | `studio.py:script_of_a_data_file_on_both_sides` | small |
