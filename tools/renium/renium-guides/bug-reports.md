# Renium bug reports

For an internal error, a crash, a sync that lost data or a command that misbehaves. Never upload a report you have not read.

1. `rbx report -m "what went wrong"` writes the folder `.renium/reports/RNM-20261021-AB12CD`: your message, the environment, the project file, `daemon.log`, crash files and `transcript.md` with the last `rbx` commands and their output. `--since 30` looks back 30 minutes instead of 120, `--no-transcript` leaves the commands out.
2. Read every file in the folder: it is exactly what will be sent. Keys and home paths are masked, but only where the pattern is known. Delete files or lines, or write `[removed]`, for:
   - keys, cookies, webhook URLs and data-store values of players
   - names, emails, user IDs of people, chat, IP addresses, machine names, paths outside the project
   - the user's own work beyond what the failure needs: script sources, place data, asset lists, plans for the game
   - whatever the user called private

   Keep `.json` files valid and add no files. If you are not sure about something, show the user the folder and ask.
3. `rbx report --upload RNM-20261021-AB12CD` packs the folder again and sends it. Tell the user the ID. If the upload fails, the user can attach the zip beside the folder to the GitHub issue that `report` links or post it at https://discord.gg/wwTFHSSNn3.

Also tell the user what you changed in their place to get past the failure.
