# Renium windows, focus and pointer matrix

Somebody works in a window of their own while Studio opens, tests run and an agent uses them. Windows only: the same rules stand in `native/tests/launch_macos.mm` for the Mac, and a Studio without a window has none of this. `RENIUM_SCENARIO_POINTER` lets WIN-003 move the system's own pointer, where nobody sits at the computer: `1`, or the port of a program that moves it where the user of the rows may not.

| id | feature | must-hold | covered by |
|---|---|---|---|
| WIN-001 | opening Studio and tests | no Studio comes to the front or over the own window, none holds the pointer and no console window shows while `ro`, `play -s`, `play -s -p 2` and `play -x` run; Studio opens as large as it was | windows.py:studio_and_tests_stay_behind |
| WIN-002 | minimized Studio | `inp click` and `sc` of a test work in a minimized window, which comes back behind the own one | windows.py:a_minimized_studio_answers |
| WIN-003 | the mouse of a first-person test | the game gets the pointer with a click of somebody at the computer, not with an agent's, each test anew, and nothing of that stays after it | windows.py:a_test_waits_for_a_click |
| WIN-004 | frames of a Studio somebody left | Edit and a player draw one frame in four without the focus, all of them while `fps unlock` holds, also under another window and when the focus goes again, one in four after `fps default`; `fps unlock --global` holds for a test that starts later | windows.py:a_studio_somebody_left_draws_on |
| WIN-005 | films of a window that changes size | `rs --studio` goes on in its own size and shows the view while the window gets larger and smaller again | windows.py:film_of_a_window_that_grows |
| WIN-006 | input to the window | with `RENIUM_INPUT_OS=1` and a new background process `inp key`, `inp click` and `type --path` answer `inputMethod: os` with the player's window, arrive in the game where they were sent, also where that window had no size yet, and leave the own window in front | windows.py:input_goes_to_the_window |
| WIN-007 | a player without a size | a player whose window was minimized before it ever had a size, so that the game has a screen of 1x1, gets one with the first `ui`, `inp click`, `inp move`, `pr` or `type`; each answers as in any window, with the sizes of what scales with the screen, also while a script still lays out its UI for that size, and it comes back behind the own one | windows.py:a_player_without_a_size_answers |
| WIN-008 | keys of who comes to a test | a game that leaves the mouse alone gets the keys at once of who brings Studio to the front, by the taskbar and with a click into the game, and of who was in the 3D view as the test began | windows.py:who_comes_to_a_game_is_in_it |
| WIN-009 | a dialog that an agent opened, somebody at work in Studio | out of sight at their first press, also while the agent goes on; it shows with a press once no agent used it for 10 s | windows.py:a_window_out_of_sight_comes_back |
