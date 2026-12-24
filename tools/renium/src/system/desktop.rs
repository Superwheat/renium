//! The desktop of the user. Most agents start an MCP server with a bare
//! environment, and so does ssh: Studio then finds no screen to open on.
use std::env;
use std::path::Path;
use std::process::{Command, Stdio};

const NAMES: [&str; 5] = [
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XAUTHORITY",
    "DBUS_SESSION_BUS_ADDRESS",
    "XDG_RUNTIME_DIR",
];

/// Takes the variables that lead to the desktop from the user's session where
/// this process has no display. Call it before the first thread starts.
pub(crate) fn join() {
    // SAFETY: getuid only reads the user id.
    let runtime = format!("/run/user/{}", unsafe { libc::getuid() });
    if NAMES[..2].iter().any(|name| env::var_os(name).is_some())
        || !Path::new(&runtime).join("bus").exists()
    {
        return;
    }
    let session = Command::new("systemctl")
        .args(["--user", "show-environment"])
        .env("XDG_RUNTIME_DIR", runtime)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    let session = session.map_or_else(|_| Vec::new(), |output| output.stdout);
    for (name, value) in variables(&String::from_utf8_lossy(&session)) {
        // SAFETY: no other thread runs yet.
        unsafe { env::set_var(name, value) };
    }
}

fn variables(session: &str) -> impl Iterator<Item = (&str, &str)> {
    session
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(name, _)| NAMES.contains(name))
}

#[test]
fn only_what_leads_to_the_desktop_is_taken_from_the_session() {
    let session =
        "HOME=/home/u\nDISPLAY=:0\nXAUTHORITY=/run/x=1\nXDG_DATA_HOME=/d\nDISPLAY_DPI=96\n";
    assert_eq!(
        variables(session).collect::<Vec<_>>(),
        [("DISPLAY", ":0"), ("XAUTHORITY", "/run/x=1")]
    );
}
