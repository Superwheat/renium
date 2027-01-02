use std::io::{self, BufRead, Read};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

pub(crate) const DEFAULT_DAEMON_CONTROL_PORT: u16 = 8780;
pub(crate) const MAX_DAEMON_LINE_BYTES: usize = 8 * 1024 * 1024;
/// A running command holds one, and many agents can work on one computer.
pub(crate) const MAX_DAEMON_CONTROL_CONNECTIONS: usize = 512;
/// A port that nobody holds refuses at once.
pub(crate) const DAEMON_CONTROL_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) const DAEMON_CONTROL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const DAEMON_CONTROL_RESPONSE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

#[derive(Debug, PartialEq)]
pub(crate) enum BoundedLineRead {
    Eof,
    Line,
    TooLong,
}

pub(crate) fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    output: &mut String,
    max_bytes: usize,
) -> io::Result<BoundedLineRead> {
    output.clear();
    let mut bytes = Vec::with_capacity(8192.min(max_bytes.saturating_add(1)));
    let read = {
        let mut limited = reader.take(max_bytes.saturating_add(1) as u64);
        limited.read_until(b'\n', &mut bytes)?
    };
    if read == 0 {
        return Ok(BoundedLineRead::Eof);
    }

    let has_newline = bytes.last() == Some(&b'\n');
    let content_len = bytes.len().saturating_sub(usize::from(has_newline));
    if content_len > max_bytes {
        loop {
            let available = reader.fill_buf()?;
            if available.is_empty() {
                break;
            }
            let newline = available.iter().position(|byte| *byte == b'\n');
            let consumed = newline.map_or(available.len(), |index| index + 1);
            reader.consume(consumed);
            if newline.is_some() {
                break;
            }
        }
        return Ok(BoundedLineRead::TooLong);
    }

    *output = String::from_utf8(bytes)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    Ok(BoundedLineRead::Line)
}

pub(crate) fn normalize_loopback_host(host: &str) -> Result<String> {
    let raw = host.trim();
    let normalized = if raw.is_empty() || raw.eq_ignore_ascii_case("localhost") {
        "127.0.0.1".to_string()
    } else {
        raw.strip_prefix('[')
            .and_then(|value| value.strip_suffix(']'))
            .unwrap_or(raw)
            .to_string()
    };
    let address: IpAddr = normalized
        .parse()
        .with_context(|| format!("Bridge host must be a loopback IP address, got {raw:?}"))?;
    if !address.is_loopback() {
        bail!("Renium only permits loopback bridge hosts; refusing {raw:?}");
    }
    Ok(address.to_string())
}

pub(crate) fn host_port(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub(crate) fn is_loopback_endpoint(address: &SocketAddr) -> bool {
    address.ip().is_loopback()
}

/// Connects to a port of this computer. Windows itself asks one that nobody
/// holds again and again, for up to two seconds. While programs make thousands
/// of connections, it has none left for a moment and ends a new one at once with
/// "address in use", which tells nothing of the port that was asked.
pub(crate) fn connect_here(address: &SocketAddr, limit: Duration) -> io::Result<TcpStream> {
    once_a_port_is_left(limit, || {
        #[cfg(windows)]
        if windows_listens(address).is_ok_and(|listens| !listens) {
            return Err(io::ErrorKind::ConnectionRefused.into());
        }
        TcpStream::connect_timeout(address, limit)
    })
}

fn once_a_port_is_left<T>(
    limit: Duration,
    mut connect: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let asked = Instant::now();
    loop {
        match connect() {
            Err(error) if error.kind() == io::ErrorKind::AddrInUse && asked.elapsed() < limit => {
                std::thread::sleep(Duration::from_millis(5));
            }
            connected => return connected,
        }
    }
}

/// Whether a program listens on the port of an address.
#[cfg(windows)]
fn windows_listens(address: &SocketAddr) -> Result<bool> {
    use std::mem::offset_of;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        MIB_TCP6ROW_OWNER_PID, MIB_TCPROW_OWNER_PID, TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};

    let (family, row, port) = if address.is_ipv4() {
        let port = offset_of!(MIB_TCPROW_OWNER_PID, dwLocalPort);
        (AF_INET, size_of::<MIB_TCPROW_OWNER_PID>(), port)
    } else {
        let port = offset_of!(MIB_TCP6ROW_OWNER_PID, dwLocalPort);
        (AF_INET6, size_of::<MIB_TCP6ROW_OWNER_PID>(), port)
    };
    let table = windows_tcp_table(family, TCP_TABLE_OWNER_PID_LISTENER)?;
    let (count, rows) = table.split_first_chunk().context("The table is empty")?;
    let mut rows = (rows.chunks_exact(row)).take(u32::from_le_bytes(*count) as usize);
    Ok(rows.any(|row| row[port..port + 2] == address.port().to_be_bytes()))
}

/// What Windows tells of the TCP ports of this computer.
#[cfg(windows)]
fn windows_tcp_table(family: u16, class: i32) -> Result<Vec<u8>> {
    use windows_sys::Win32::Foundation::{ERROR_INSUFFICIENT_BUFFER, NO_ERROR};
    use windows_sys::Win32::NetworkManagement::IpHelper::GetExtendedTcpTable;

    let mut size = 0;
    let mut table = Vec::<u8>::new();
    // It can grow between two calls.
    loop {
        let into = table.as_mut_ptr().cast();
        // SAFETY: Windows writes no more than `size` bytes, which `table` has.
        let status =
            unsafe { GetExtendedTcpTable(into, &raw mut size, 0, family.into(), class, 0) };
        match status {
            NO_ERROR if !table.is_empty() => return Ok(table),
            NO_ERROR | ERROR_INSUFFICIENT_BUFFER if size > 0 => table.resize(size as usize, 0),
            _ => bail!("GetExtendedTcpTable failed with status {status}"),
        }
    }
}

/// The connections of programs inside this computer: their own port, that of the
/// other end, and the process. One that has ended stays listed for minutes, of
/// process 0.
#[cfg(windows)]
fn windows_local_tcp_connections() -> Result<Vec<(u16, u16, u32)>> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        MIB_TCPTABLE_OWNER_PID, TCP_TABLE_OWNER_PID_CONNECTIONS,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    let table = windows_tcp_table(AF_INET, TCP_TABLE_OWNER_PID_CONNECTIONS)?;
    // SAFETY: Windows filled it as such a table.
    let rows = unsafe {
        let table = &*table.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
        std::slice::from_raw_parts(table.table.as_ptr(), table.dwNumEntries as usize)
    };
    Ok(rows.iter().filter_map(local_connection).collect())
}

/// A program can use one port for a connection inside this computer and for
/// another to the internet, and only the first can be the bridge's.
#[cfg(windows)]
fn local_connection(
    row: &windows_sys::Win32::NetworkManagement::IpHelper::MIB_TCPROW_OWNER_PID,
) -> Option<(u16, u16, u32)> {
    let port = |number: u32| u16::from_be((number & 0xFFFF) as u16);
    let (from, to) = (port(row.dwLocalPort), port(row.dwRemotePort));
    let is_local = row.dwLocalAddr.to_le_bytes()[0] == 127;
    (is_local && row.dwOwningPid != 0).then_some((from, to, row.dwOwningPid))
}

#[cfg(windows)]
pub(crate) fn pid_for_tcp_connection(port: u16, to: u16) -> Result<u32> {
    let mut connections = windows_local_tcp_connections()?.into_iter();
    connections
        .find_map(|(own, other, pid)| ((own, other) == (port, to)).then_some(pid))
        .with_context(|| format!("No process owns the TCP connection on local port {port}"))
}

/// Whether a process of this user holds the connection from `port` to `to`:
/// Windows opens no other user's process, and macOS does not tell its sockets.
#[cfg(not(target_os = "linux"))]
pub(crate) fn own_process_holds(port: u16, to: u16) -> bool {
    pid_for_tcp_connection(port, to).is_ok_and(super::is_process_alive)
}

/// Whether a process of this user holds the connection from `port` to `to`.
#[cfg(target_os = "linux")]
pub(crate) fn own_process_holds(port: u16, to: u16) -> bool {
    // SAFETY: it only reads who runs this process.
    let user = unsafe { libc::geteuid() };
    connections()
        .iter()
        .any(|(ends, owner, _)| *ends == (port, to) && *owner == user)
}

/// Every connection: its own port and that of the other end, its user, and the
/// number of the socket it starts at.
#[cfg(target_os = "linux")]
fn connections() -> Vec<((u16, u16), u32, String)> {
    let mut found = Vec::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let table = std::fs::read_to_string(path).unwrap_or_default();
        found.extend(table.lines().skip(1).filter_map(|line| {
            let mut columns = line.split_ascii_whitespace().skip(1);
            let mut end = || u16::from_str_radix(columns.next()?.rsplit(':').next()?, 16).ok();
            let ends = (end()?, end()?);
            (columns.next() == Some("01")).then_some(())?;
            let user = columns.nth(3)?.parse().ok()?;
            Some((ends, user, columns.nth(1)?.to_owned()))
        }));
    }
    found
}

/// The TCP sockets a process holds: their own port, that of the other end, and
/// whether they are connected.
#[cfg(target_os = "macos")]
fn sockets_of(pid: u32) -> Vec<(u16, u16, bool)> {
    // From <sys/proc_info.h>, which `libc` does not have in full: the size of
    // `socket_fdinfo`, and where it holds what as numbers of 4 bytes.
    const SOCKET_INFO: libc::c_int = 3;
    const NUMBERS: usize = 792 / 4;
    const KIND: usize = 256 / 4;
    const OTHER_PORT: usize = 264 / 4;
    const OWN_PORT: usize = 268 / 4;
    const STATE: usize = 344 / 4;
    const TCP: u32 = 2;
    const CONNECTED: u32 = 4;

    open_files(pid, libc::PROX_FDTYPE_SOCKET)
        .into_iter()
        .filter_map(|file| {
            let info = about_open_file::<NUMBERS>(pid, file, SOCKET_INFO)?;
            let port = |at: usize| u16::from_be(info[at] as u16);
            (info[KIND] == TCP).then(|| {
                let connected = info[STATE] == CONNECTED;
                (port(OWN_PORT), port(OTHER_PORT), connected)
            })
        })
        .collect()
}

/// The files a process has open, by their paths.
#[cfg(target_os = "macos")]
pub(crate) fn files_held_by(pid: u32) -> Vec<std::path::PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    // `vnode_fdinfowithpath` of <sys/proc_info.h> in numbers of 4 bytes.
    const PATH_INFO: libc::c_int = 2;
    const NUMBERS: usize = 1200 / 4;
    const PATH: usize = 176 / 4;

    open_files(pid, libc::PROX_FDTYPE_VNODE)
        .into_iter()
        .filter_map(|file| {
            let info = about_open_file::<NUMBERS>(pid, file, PATH_INFO)?;
            let path = info[PATH..].iter().flat_map(|part| part.to_ne_bytes());
            let path = path.take_while(|byte| *byte != 0).collect::<Vec<_>>();
            Some(std::ffi::OsStr::from_bytes(&path).into())
        })
        .collect()
}

/// What macOS tells of a file a process has open, when it is all that was
/// asked for.
#[cfg(target_os = "macos")]
fn about_open_file<const NUMBERS: usize>(
    pid: u32,
    file: libc::c_int,
    question: libc::c_int,
) -> Option<[u32; NUMBERS]> {
    let mut info = [0u32; NUMBERS];
    let size = size_of_val(&info) as libc::c_int;
    let out = info.as_mut_ptr().cast();
    // SAFETY: at most `size` bytes are written, which `info` has.
    let written = unsafe { libc::proc_pidfdinfo(pid as libc::c_int, file, question, out, size) };
    (written == size).then_some(info)
}

/// The numbers of the open files of one kind.
#[cfg(target_os = "macos")]
fn open_files(pid: u32, kind: libc::c_int) -> Vec<libc::c_int> {
    use libc::{c_int, proc_fdinfo};

    let pid = pid as c_int;
    let list = |files: &mut Vec<proc_fdinfo>| {
        let bytes = files.capacity() * size_of::<proc_fdinfo>();
        let out = if bytes == 0 {
            std::ptr::null_mut()
        } else {
            files.as_mut_ptr().cast()
        };
        // SAFETY: at most `bytes` are written, which `files` has room for.
        let used =
            unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDLISTFDS, 0, out, bytes as c_int) };
        usize::try_from(used).unwrap_or(0) / size_of::<proc_fdinfo>()
    };
    let mut files = Vec::new();
    let open = list(&mut files);
    files.reserve_exact(open);
    let held = list(&mut files);
    // SAFETY: the call above filled this many of them.
    unsafe { files.set_len(held.min(files.capacity())) };
    let of_kind = files.iter().filter(|file| file.proc_fdtype == kind as u32);
    of_kind.map(|file| file.proc_fd).collect()
}

#[cfg(target_os = "macos")]
pub(crate) fn pid_for_tcp_connection(port: u16, to: u16) -> Result<u32> {
    let running = crate::studio::diagnosis::running_processes().into_iter();
    // It is a Studio nearly always.
    let (studios, others): (Vec<_>, Vec<_>) = running.partition(|(_, studio)| *studio);
    let mut pids = studios.into_iter().chain(others).map(|(pid, _)| pid);
    pids.find(|pid| sockets_of(*pid).contains(&(port, to, true)))
        .with_context(|| format!("No process owns the TCP connection on local port {port}"))
}

/// The sockets a process holds, by their number.
#[cfg(target_os = "linux")]
fn sockets_of(pid: u32) -> std::collections::HashSet<String> {
    let files = std::fs::read_dir(format!("/proc/{pid}/fd"));
    let files = files.into_iter().flatten();
    let targets = files.filter_map(|file| std::fs::read_link(file.ok()?.path()).ok());
    targets
        .filter_map(|target| {
            let socket = target.to_str()?.strip_prefix("socket:[")?;
            socket.strip_suffix(']').map(str::to_owned)
        })
        .collect()
}

/// Who holds the connection from `port` to `to`. Connections to somewhere else
/// can start at the same port.
#[cfg(target_os = "linux")]
pub(crate) fn pid_for_tcp_connection(port: u16, to: u16) -> Result<u32> {
    use crate::project::workflows::vinegar::{start_ticks, studios};
    use std::collections::HashSet;

    let inodes = (connections().into_iter())
        .filter_map(|(ends, _, inode)| (ends == (port, to)).then_some(inode))
        .collect::<HashSet<_>>();
    if inodes.is_empty() {
        bail!("No TCP connection with local port {port} found");
    }
    let holds_it = |pid: u32| !sockets_of(pid).is_disjoint(&inodes);
    // It is a Studio nearly always, and the open files of all other processes
    // take most of a second to go through where there are many.
    if let Some((pid, _)) = studios().into_iter().find(|(pid, _)| holds_it(*pid)) {
        return Ok(pid);
    }

    let mut pids = Vec::new();
    for process in std::fs::read_dir("/proc").context("Failed to inspect Linux processes")? {
        let Ok(process) = process else {
            continue;
        };
        let Some(pid) = process
            .file_name()
            .to_str()
            .and_then(|value| value.parse::<u32>().ok())
        else {
            continue;
        };
        if holds_it(pid) {
            pids.push(pid);
        }
    }
    // Under Wine the wineserver holds a copy of every socket its Windows
    // processes open, so it shows up beside Studio as a second owner.
    if pids.len() > 1 {
        pids.retain(|pid| {
            std::fs::read_to_string(format!("/proc/{pid}/comm"))
                .map_or(true, |name| name.trim_end() != "wineserver")
        });
    }
    // A process it starts holds copies too, until that runs its own program.
    // The older one owns it: Linux gives low numbers again after the highest.
    pids.into_iter()
        .min_by_key(|pid| (start_ticks(*pid).unwrap_or(u64::MAX), *pid))
        .with_context(|| format!("No process owns the TCP connection on local port {port}"))
}

#[cfg(windows)]
pub(crate) fn local_tcp_ports_owned_by_pid(pid: u32) -> Vec<u16> {
    let connections = windows_local_tcp_connections().unwrap_or_default();
    connections
        .into_iter()
        .filter_map(|(port, _, owner)| (owner == pid).then_some(port))
        .collect()
}

#[cfg(target_os = "macos")]
pub(crate) fn local_tcp_ports_owned_by_pid(pid: u32) -> Vec<u16> {
    let ports = sockets_of(pid).into_iter().map(|(own, ..)| own);
    ports.filter(|port| *port != 0).collect()
}

/// The ports at the other ends of a process's connections.
#[cfg(windows)]
pub(crate) fn ports_connected_from(pid: u32) -> Vec<u16> {
    let connections = windows_local_tcp_connections().unwrap_or_default();
    let of_it = connections.into_iter().filter(|(.., owner)| *owner == pid);
    of_it.map(|(_, to, _)| to).collect()
}

/// The ports at the other ends of a process's connections.
#[cfg(target_os = "macos")]
pub(crate) fn ports_connected_from(pid: u32) -> Vec<u16> {
    let connected = sockets_of(pid).into_iter().filter(|(.., is)| *is);
    connected.map(|(_, to, _)| to).collect()
}

/// The ports at the other ends of a process's connections.
#[cfg(target_os = "linux")]
pub(crate) fn ports_connected_from(pid: u32) -> Vec<u16> {
    let held = sockets_of(pid);
    let connections = connections().into_iter();
    let of_it = connections.filter(|(.., inode)| held.contains(inode));
    of_it.map(|((_, to), ..)| to).collect()
}

#[cfg(test)]
mod tests {
    use super::{
        connect_here, once_a_port_is_left, own_process_holds, pid_for_tcp_connection,
        ports_connected_from,
    };
    use std::io;
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    #[test]
    fn a_port_nobody_holds_refuses_at_once() {
        let refuses = |host: &str| {
            let listener = TcpListener::bind(host).unwrap();
            let address = listener.local_addr().unwrap();
            assert!(connect_here(&address, Duration::from_secs(5)).is_ok());
            drop(listener);
            let asked = Instant::now();
            let refused = connect_here(&address, Duration::from_secs(5)).is_err();
            refused && asked.elapsed() < Duration::from_secs(1)
        };
        for host in ["127.0.0.1:0", "[::1]:0"] {
            // Another program can get the port right after it was let go of.
            assert!((0..5).any(|_| refuses(host)), "{host}");
        }
    }

    /// Windows says "address in use" for a moment when it has no port left for
    /// the connection itself, which tells nothing of the other end.
    #[test]
    fn a_connection_waits_for_a_free_port_and_for_nothing_else() {
        let tried = std::cell::Cell::new(0);
        let connect = |fails: u32, kind: io::ErrorKind| {
            tried.set(0);
            once_a_port_is_left(Duration::from_millis(200), || {
                tried.set(tried.get() + 1);
                match tried.get() > fails {
                    true => Ok(()),
                    false => Err(kind.into()),
                }
            })
        };
        assert!(connect(3, io::ErrorKind::AddrInUse).is_ok());
        assert_eq!(tried.get(), 4);
        let refused = connect(1, io::ErrorKind::ConnectionRefused).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::ConnectionRefused);
        assert_eq!(tried.get(), 1);
        let asked = Instant::now();
        assert!(connect(u32::MAX, io::ErrorKind::AddrInUse).is_err());
        assert!(asked.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn a_connection_is_known_by_both_its_ends() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let to = listener.local_addr().unwrap().port();
        let socket = TcpStream::connect(("127.0.0.1", to)).unwrap();
        let _accepted = listener.accept().unwrap();
        let port = socket.local_addr().unwrap().port();
        for (port, to) in [(port, to), (to, port)] {
            assert_eq!(
                pid_for_tcp_connection(port, to).unwrap(),
                std::process::id()
            );
            assert!(own_process_holds(port, to));
            assert!(pid_for_tcp_connection(port, to ^ 1).is_err());
            assert!(ports_connected_from(std::process::id()).contains(&to));
            #[cfg(windows)]
            assert!(super::local_tcp_ports_owned_by_pid(std::process::id()).contains(&port));
        }
        #[cfg(windows)]
        assert!(super::local_tcp_ports_owned_by_pid(u32::MAX).is_empty());
        #[cfg(windows)]
        for (address, listens) in [(listener.local_addr(), true), (socket.local_addr(), false)] {
            assert_eq!(super::windows_listens(&address.unwrap()).unwrap(), listens);
        }
        assert!(ports_connected_from(u32::MAX).is_empty());
    }

    #[cfg(windows)]
    #[test]
    fn a_connection_to_elsewhere_or_of_an_ended_program_is_not_told() {
        use windows_sys::Win32::NetworkManagement::IpHelper::MIB_TCPROW_OWNER_PID;
        let told = |address: [u8; 4], pid| {
            super::local_connection(&MIB_TCPROW_OWNER_PID {
                dwState: 5,
                dwLocalAddr: u32::from_le_bytes(address),
                dwLocalPort: 50_000u16.to_be().into(),
                dwRemoteAddr: 0,
                dwRemotePort: 34_872u16.to_be().into(),
                dwOwningPid: pid,
            })
        };
        assert_eq!(told([127, 0, 0, 1], 8), Some((50_000, 34_872, 8)));
        assert_eq!(told([192, 168, 0, 127], 8), None);
        assert_eq!(told([127, 0, 0, 1], 0), None);
    }
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use super::pid_for_tcp_connection;
    use std::net::{TcpListener, TcpStream};
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};

    fn waiter_sharing(socket: &TcpStream, name: &str) -> Child {
        let directory =
            std::env::temp_dir().join(format!("renium-port-owner-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let program = directory.join(name);
        let _ = std::fs::remove_file(&program);
        std::os::unix::fs::symlink("/bin/sh", &program).unwrap();
        let descriptor = socket.as_raw_fd();
        let mut command = Command::new(&program);
        command
            .arg0("sh")
            .args(["-c", "read line"])
            .stdin(Stdio::piped());
        unsafe {
            command.pre_exec(move || {
                let flags = libc::fcntl(descriptor, libc::F_GETFD);
                if flags == -1
                    || libc::fcntl(descriptor, libc::F_SETFD, flags & !libc::FD_CLOEXEC) == -1
                {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let child = command.spawn().unwrap();
        std::fs::remove_dir_all(&directory).unwrap();
        child
    }

    #[test]
    fn who_else_holds_a_socket_does_not_hide_its_owner() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let _accepted = listener.accept().unwrap();
        let port = socket.local_addr().unwrap().port();
        let to = listener.local_addr().unwrap().port();
        let alone = pid_for_tcp_connection(port, to);
        assert!(pid_for_tcp_connection(port, to ^ 1).is_err());
        let mut others = ["wineserver", "another"].map(|name| waiter_sharing(&socket, name));
        let shared = pid_for_tcp_connection(port, to);
        let namesake = TcpListener::bind(("127.0.0.2", port)).unwrap();
        let elsewhere = TcpStream::connect(namesake.local_addr().unwrap()).unwrap();
        let _same_port = namesake.accept().unwrap();
        let mut far = waiter_sharing(&elsewhere, "far");
        drop(elsewhere);
        drop(socket);
        let left = pid_for_tcp_connection(port, to);
        for child in others.iter_mut().chain([&mut far]) {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        assert_eq!(alone.unwrap(), std::process::id());
        assert_eq!(shared.unwrap(), std::process::id());
        assert_eq!(left.unwrap(), others[1].id());
    }
}

#[cfg(all(test, target_os = "macos"))]
mod macos_tests {
    use super::{files_held_by, local_tcp_ports_owned_by_pid, ports_connected_from, sockets_of};
    use std::net::{TcpListener, TcpStream, UdpSocket};

    #[test]
    fn a_process_shows_its_sockets_and_where_they_lead() {
        let own = std::process::id();
        for host in ["127.0.0.1:0", "[::1]:0"] {
            let listener = TcpListener::bind(host).unwrap();
            let to = listener.local_addr().unwrap().port();
            let socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
            let accepted = listener.accept().unwrap();
            let port = socket.local_addr().unwrap().port();
            let held = sockets_of(own);
            assert!(held.contains(&(port, to, true)) && held.contains(&(to, port, true)));
            assert!(held.contains(&(to, 0, false)));
            let ports = local_tcp_ports_owned_by_pid(own);
            assert!(ports.contains(&port) && ports.contains(&to) && !ports.contains(&0));
            let leads = ports_connected_from(own);
            assert!(leads.contains(&to) && leads.contains(&port) && !leads.contains(&0));
            drop((socket, accepted));
        }
        let [one, other] = [(); 2].map(|()| UdpSocket::bind("127.0.0.1:0").unwrap());
        one.connect(other.local_addr().unwrap()).unwrap();
        let [one, other] = [&one, &other].map(|socket| socket.local_addr().unwrap().port());
        let held = sockets_of(own);
        assert!(held.iter().all(|(own, to, _)| (*own, *to) != (one, other)));
        assert!(sockets_of(u32::MAX).is_empty());
    }

    #[test]
    fn a_process_shows_the_files_it_has_open() {
        let folder = crate::tests::support::temp_dir("files-held");
        let file = std::fs::canonicalize(&folder)
            .unwrap()
            .join("ä place.rbxl.lock");
        let held = std::fs::File::create(&file).unwrap();
        assert!(files_held_by(std::process::id()).contains(&file));
        drop(held);
        assert!(!files_held_by(std::process::id()).contains(&file));
        assert!(files_held_by(u32::MAX).is_empty());
    }
}
