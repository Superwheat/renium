# Install Renium {{VERSION}}

- **Windows:** double-click **Install Renium.cmd**, inside or outside the ZIP.
- **macOS:** double-click **Install Renium.command**. If blocked, Control-click → Open.
- **Linux:** extract the ZIP and run `./install.sh`, without `sudo`. It needs glibc
  2.28 or newer: Ubuntu 20.04, Debian 10, Fedora 29 and later. Alpine has none; use
  Distrobox there. NixOS needs `programs.nix-ld.enable = true`.

Choose an editor when asked; without one, the editor extension is left out.
Installation adds Renium to PATH and installs the
Studio plugin; on Linux `rbx so` does so when it opens Studio through Vinegar for
the first time. Restart the editor and Studio.

To remove Renium on macOS or Linux run `./install.sh --uninstall`. Your projects stay.

[Documentation](https://github.com/Superwheat/renium/tree/v{{VERSION}}/tools/renium)
