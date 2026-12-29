# Install Renium {{VERSION}}

- **Windows:** double-click **Install Renium.cmd**, inside or outside the ZIP.
- **macOS:** double-click **Install Renium.command**. If macOS blocks it, press **Open
  Anyway** under System Settings → Privacy & Security.
- **Linux:** extract the ZIP and run `./install.sh`, without `sudo`. It needs glibc
  2.28 or newer: Ubuntu 20.04, Debian 10, Fedora 29 and later. Alpine has none; use
  Distrobox there. NixOS needs `programs.nix-ld.enable = true`.

Choose an editor for the extension when asked, or none. Installation adds `rbx` to
PATH, installs the Studio plugin and tells the coding agents it finds of Renium. On
Linux the plugin comes when `rbx so` opens Studio through Vinegar for the first time.
Restart the editor and Studio, open a new terminal in a folder for your game and run
`rbx init`: it says how to go on.

To remove Renium on macOS or Linux run `./install.sh --uninstall`. Your projects stay.

[Documentation](https://github.com/Superwheat/renium/tree/v{{VERSION}}/tools/renium)
