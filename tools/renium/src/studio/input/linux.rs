//! Studio's windows as the X server knows them.
use super::StudioWindow;
pub(super) use crate::studio::native::serializer::{enlarge_small_view, studio_window_title};
use anyhow::{Context, Result, bail};
use std::collections::HashSet;
use std::time::Duration;
use x11rb::connection::Connection as _;
use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ConfigureWindowAux, ConnectionExt as _, StackMode, Window,
};
use x11rb::rust_connection::RustConnection;

pub struct WindowHandle;

pub fn window_for_pid(pid: u32, _viewport: Option<(i32, i32)>) -> Result<StudioWindow> {
    Ok(StudioWindow {
        label: format!("Studio PID {pid}"),
        handle: WindowHandle,
    })
}

fn connect() -> Result<(RustConnection, usize)> {
    x11rb::connect(None).context(
        "Renium sees no X11 desktop: set DISPLAY to what `echo $DISPLAY` says in a terminal there, then run `rbx dm stop`",
    )
}

/// The windows of a process on the desktop. Wine tells its windows the process
/// number it has inside Vinegar's sandbox; the X server knows the one outside.
fn windows_of(x: &RustConnection, root: Window, pid: u32) -> Result<Vec<Window>> {
    let every = ClientIdSpec {
        client: 0,
        mask: ClientIdMask::LOCAL_CLIENT_PID,
    };
    let clients = x.res_query_client_ids(&[every])?.reply()?.ids;
    let client = !x.setup().resource_id_mask;
    let own = (clients.iter().filter(|known| known.value == [pid]))
        .map(|known| known.spec.client & client)
        .collect::<HashSet<_>>();
    let list = x.intern_atom(false, b"_NET_CLIENT_LIST")?.reply()?.atom;
    let list = (x.get_property(false, root, list, AtomEnum::WINDOW, 0, u32::MAX)?).reply()?;
    let windows = list.value32().into_iter().flatten();
    Ok(windows
        .filter(|window| own.contains(&(window & client)))
        .collect())
}

/// Studio draws no world while it is minimized. Its window comes back behind
/// all others and without the focus.
pub fn bring_back(pid: u32) -> Result<()> {
    const ICONIC: u32 = 3;
    let (x, screen) = connect()?;
    let state = x.intern_atom(false, b"WM_STATE")?.reply()?.atom;
    let mut minimized = false;
    for window in windows_of(&x, x.setup().roots[screen].root, pid)? {
        let state = x.get_property(false, window, state, state, 0, 1)?.reply()?;
        if state.value32().and_then(|mut state| state.next()) == Some(ICONIC) {
            let below = ConfigureWindowAux::new().stack_mode(StackMode::BELOW);
            x.configure_window(window, &below)?;
            x.map_window(window)?.check()?;
            minimized = true;
        }
    }
    if minimized {
        std::thread::sleep(Duration::from_millis(400));
    }
    Ok(())
}

pub fn capture_window_rgba(_handle: &WindowHandle) -> Result<(u32, u32, Vec<u8>)> {
    bail!("Window capture is only supported on Windows and macOS")
}

pub fn watch_auto_recovery_dialog_for_pid(pid: u32) {
    std::thread::spawn(move || crate::studio::native::serializer::watch_auto_recovery_dialog(pid));
}
