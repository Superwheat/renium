use std::io::{self, BufRead, Read};
use std::net::{IpAddr, SocketAddr};
#[cfg(target_os = "macos")]
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result, bail};

pub(crate) const DEFAULT_DAEMON_CONTROL_PORT: u16 = 8780;
pub(crate) const MAX_DAEMON_LINE_BYTES: usize = 8 * 1024 * 1024;
pub(crate) const MAX_DAEMON_CONTROL_CONNECTIONS: usize = 16;
pub(crate) const DAEMON_CONTROL_CONNECT_TIMEOUT: Duration = Duration::from_millis(250);
pub(crate) const DAEMON_CONTROL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const DAEMON_CONTROL_RESPONSE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
pub(crate) const DAEMON_DISCOVERY_MAX_FUTURE_SKEW_MS: u128 = 5 * 60 * 1000;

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

#[cfg(windows)]
fn windows_local_tcp_connections(table_class: i32) -> Result<Vec<(u16, u32)>> {
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCPTABLE_OWNER_PID,
    };
    use windows_sys::Win32::Networking::WinSock::AF_INET;

    unsafe {
        let mut size = 0;
        GetExtendedTcpTable(
            std::ptr::null_mut(),
            &raw mut size,
            0,
            AF_INET as u32,
            table_class,
            0,
        );
        if size == 0 {
            bail!("GetExtendedTcpTable returned no table size");
        }
        let mut buffer = vec![0u8; size as usize];
        let status = GetExtendedTcpTable(
            buffer.as_mut_ptr().cast(),
            &raw mut size,
            0,
            AF_INET as u32,
            table_class,
            0,
        );
        if status != 0 {
            bail!("GetExtendedTcpTable failed with status {status}");
        }
        let table = &*buffer.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>();
        let rows = std::slice::from_raw_parts(table.table.as_ptr(), table.dwNumEntries as usize);
        Ok(rows
            .iter()
            .map(|row| {
                (
                    u16::from_be((row.dwLocalPort & 0xFFFF) as u16),
                    row.dwOwningPid,
                )
            })
            .collect())
    }
}

#[cfg(windows)]
pub(crate) fn pid_for_local_tcp_port(port: u16) -> Result<u32> {
    use windows_sys::Win32::NetworkManagement::IpHelper::TCP_TABLE_OWNER_PID_ALL;

    let mut pids = windows_local_tcp_connections(TCP_TABLE_OWNER_PID_ALL)?
        .into_iter()
        .filter_map(|(candidate, pid)| (candidate == port).then_some(pid))
        .collect::<Vec<_>>();
    pids.sort_unstable();
    pids.dedup();
    match pids.as_slice() {
        [pid] => Ok(*pid),
        [] => bail!("No TCP connection with local port {port} found"),
        _ => bail!("Local TCP port {port} belongs to multiple processes"),
    }
}

#[cfg(target_os = "macos")]
pub(crate) fn pid_for_local_tcp_port(port: u16) -> Result<u32> {
    let output = Command::new("/usr/sbin/lsof")
        .args([
            "-nP",
            "-a",
            &format!("-iTCP:{port}"),
            "-sTCP:ESTABLISHED",
            "-Fpc",
        ])
        .output()
        .context("Failed to run lsof while mapping the Studio bridge")?;
    if !output.status.success() && output.status.code() != Some(1) {
        bail!("lsof failed while mapping the Studio bridge");
    }
    let mut current_pid = None;
    let mut matches = Vec::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some(value) = line.strip_prefix('p') {
            current_pid = value.parse::<u32>().ok();
        } else if let Some(command) = line.strip_prefix('c')
            && (command.contains("RobloxStudio") || command.contains("ReniumStudio"))
            && let Some(pid) = current_pid
        {
            matches.push(pid);
        }
    }
    matches.sort_unstable();
    matches.dedup();
    match matches.as_slice() {
        [pid] => Ok(*pid),
        _ => bail!(
            "Bridge port {port} mapped to {} Studio processes",
            matches.len()
        ),
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn pid_for_local_tcp_port(port: u16) -> Result<u32> {
    use std::collections::HashSet;

    let expected_port = format!("{port:04X}");
    let mut inodes = HashSet::new();
    for path in ["/proc/net/tcp", "/proc/net/tcp6"] {
        let Ok(table) = std::fs::read_to_string(path) else {
            continue;
        };
        for line in table.lines().skip(1) {
            let mut columns = line.split_ascii_whitespace();
            let _ = columns.next();
            let local = columns.next();
            let _ = columns.next();
            let state = columns.next();
            let inode = columns.nth(5);
            if state == Some("01")
                && local.and_then(|value| value.rsplit(':').next()) == Some(&expected_port)
                && let Some(inode) = inode
            {
                inodes.insert(inode.to_string());
            }
        }
    }
    if inodes.is_empty() {
        bail!("No TCP connection with local port {port} found");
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
        let Ok(files) = std::fs::read_dir(process.path().join("fd")) else {
            continue;
        };
        let owns_socket = files.filter_map(|file| file.ok()).any(|file| {
            let Ok(target) = std::fs::read_link(file.path()) else {
                return false;
            };
            target
                .to_str()
                .and_then(|value| value.strip_prefix("socket:["))
                .and_then(|value| value.strip_suffix(']'))
                .is_some_and(|inode| inodes.contains(inode))
        });
        if owns_socket {
            pids.push(pid);
        }
    }
    pids.sort_unstable();
    pids.dedup();
    // Under Wine the wineserver holds a copy of every socket its Windows
    // processes open, so it shows up beside Studio as a second owner.
    if pids.len() > 1 {
        pids.retain(|pid| {
            std::fs::read_to_string(format!("/proc/{pid}/comm"))
                .map_or(true, |name| name.trim_end() != "wineserver")
        });
    }
    match pids.as_slice() {
        [pid] => Ok(*pid),
        [] => bail!("No process owns the TCP connection on local port {port}"),
        _ => bail!("Local TCP port {port} belongs to multiple processes"),
    }
}

#[cfg(windows)]
pub(crate) fn local_tcp_ports_owned_by_pid(pid: u32) -> Vec<u16> {
    use windows_sys::Win32::NetworkManagement::IpHelper::TCP_TABLE_OWNER_PID_CONNECTIONS;

    let Ok(connections) = windows_local_tcp_connections(TCP_TABLE_OWNER_PID_CONNECTIONS) else {
        return Vec::new();
    };
    connections
        .into_iter()
        .filter_map(|(port, owner)| (owner == pid).then_some(port))
        .collect()
}

#[cfg(target_os = "macos")]
pub(crate) fn local_tcp_ports_owned_by_pid(pid: u32) -> Vec<u16> {
    let Ok(output) = Command::new("/usr/sbin/lsof")
        .args(["-nP", "-a", "-p"])
        .arg(pid.to_string())
        .args(["-iTCP", "-F", "n"])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let mut ports = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| line.strip_prefix('n'))
        .filter_map(|endpoint| endpoint.split("->").next())
        .filter_map(|endpoint| endpoint.rsplit(':').next())
        .filter_map(|port| port.parse::<u16>().ok())
        .collect::<Vec<_>>();
    ports.sort_unstable();
    ports.dedup();
    ports
}

#[cfg(all(test, target_os = "linux"))]
mod linux_tests {
    use super::pid_for_local_tcp_port;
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

    // Another test's child holds every descriptor between fork and exec.
    fn owner(port: u16) -> anyhow::Result<u32> {
        for _ in 0..50 {
            if let Ok(pid) = pid_for_local_tcp_port(port) {
                return Ok(pid);
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        pid_for_local_tcp_port(port)
    }

    #[test]
    fn a_wineserver_holding_the_socket_does_not_hide_its_owner() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let socket = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let _accepted = listener.accept().unwrap();
        let port = socket.local_addr().unwrap().port();
        assert_eq!(owner(port).unwrap(), std::process::id());

        let mut wineserver = waiter_sharing(&socket, "wineserver");
        let with_wineserver = owner(port);
        let mut other = waiter_sharing(&socket, "another");
        let with_another = pid_for_local_tcp_port(port);
        for child in [&mut wineserver, &mut other] {
            child.kill().unwrap();
            child.wait().unwrap();
        }
        assert_eq!(with_wineserver.unwrap(), std::process::id());
        assert!(
            with_another
                .unwrap_err()
                .to_string()
                .contains("belongs to multiple processes")
        );
    }
}
