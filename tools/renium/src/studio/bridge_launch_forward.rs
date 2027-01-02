use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::net::SocketAddr;

use super::*;
use crate::daemon::is_process_alive;
use crate::daemon::transport::{DAEMON_CONTROL_CONNECT_TIMEOUT, connect_here, own_process_holds};

const YIELD_REQUEST: &[u8] = b"RENIUM-YIELD\n";

/// Comes before the two bridge ports of a daemon and the Studios it launched.
const LAUNCHED_BY: &str = "RENIUM-LAUNCHED ";

/// How often the stand-in looks which Studios are still awaited, says so on
/// the ports it does not hold and tries to take them.
const LOOK_INTERVAL: Duration = Duration::from_millis(500);

/// How long a daemon's word on its Studios counts. It repeats it until they
/// have connected to it.
const WORD_LASTS: Duration = Duration::from_secs(5);

/// A launched Studio's plugin connects within minutes.
const LAUNCH_LIMIT: Duration = Duration::from_secs(15 * 60);

/// How long the stand-in leaves the ports to others after it turned a
/// connection away; longer than another stand-in takes to try them again.
const YIELD_PAUSE: Duration = Duration::from_millis(1500);

/// The connections taken from one port before the yield request and the
/// awaited Studios are looked at again.
const ACCEPT_BATCH: usize = 16;

struct Forwarder {
    awaited: Vec<(u32, Instant)>,
    running: bool,
}

static FORWARDER: Mutex<Forwarder> = Mutex::new(Forwarder {
    awaited: Vec::new(),
    running: false,
});

/// The Studios that daemons wait for, with the bridge ports of the daemon and
/// when it last said so.
#[derive(Default)]
pub(super) struct Launched(Mutex<BTreeMap<u32, (Vec<u16>, Instant)>>);

impl Launched {
    fn note(&self, ports: &[u16], studios: &[u32]) {
        let mut launched = self.0.lock_recover();
        launched.retain(|_, (_, said)| said.elapsed() < WORD_LASTS);
        launched.extend((studios.iter()).map(|pid| (*pid, (ports.to_vec(), Instant::now()))));
    }

    /// The ports of the daemon that launched Studio `pid` and waits for it.
    pub(super) fn awaited_on(&self, pid: u32) -> Option<Vec<u16>> {
        let launched = self.0.lock_recover();
        let (ports, said) = launched.get(&pid)?;
        (said.elapsed() < WORD_LASTS).then(|| ports.clone())
    }

    /// The Studios that another daemon names on a new connection to `port`,
    /// noted if that daemon is this user's; None for any other connection, of
    /// which nothing is taken.
    pub(super) fn hear(&self, stream: &TcpStream, port: u16) -> Option<Vec<u32>> {
        let mut words = [0; 1024];
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
        let read = stream.peek(&mut words).ok()?;
        let words = std::str::from_utf8(&words[..read]).ok()?;
        let mut words = words.strip_prefix(LAUNCHED_BY)?.split_ascii_whitespace();
        let ports = [words.next()?.parse().ok()?, words.next()?.parse().ok()?];
        let mut studios = words.filter_map(|pid| pid.parse().ok()).collect::<Vec<_>>();
        if own_process_holds(stream.peer_addr().ok()?.port(), port) {
            self.note(&ports, &studios);
        } else {
            studios.clear();
        }
        Some(studios)
    }
}

/// A Studio this daemon launched connects to the plugin's saved ports, not to
/// this daemon's on `own_ports`. Until it has come here, the daemon tells
/// whoever holds the saved ports that the Studio is its own, and stands in on
/// those that nobody holds: a Studio that a daemon waits for is sent on to it
/// and every other connection is turned away, so a named daemon's launch needs
/// no default daemon.
pub(crate) fn forward_launched_studio(pid: u32, own_ports: Vec<u16>, saved_ports: &'static [u16]) {
    let mut forwarder = FORWARDER.lock_recover();
    if !(forwarder.awaited.iter()).any(|(awaited, _)| *awaited == pid) {
        forwarder.awaited.push((pid, Instant::now()));
    }
    if forwarder.running {
        return;
    }
    forwarder.running = true;
    drop(forwarder);
    thread::spawn(move || stand_in(saved_ports, &own_ports, still_awaited));
}

fn still_awaited() -> Vec<u32> {
    let mut forwarder = FORWARDER.lock_recover();
    forwarder.awaited.retain(|(pid, launched)| {
        launched.elapsed() < LAUNCH_LIMIT
            && is_process_alive(*pid)
            && !(studio_connections(*pid).iter()).any(BridgeConnection::is_open)
    });
    forwarder.running = !forwarder.awaited.is_empty();
    forwarder.awaited.iter().map(|(pid, _)| *pid).collect()
}

/// Listens on whichever of `ports` are free and returns once no Studio is
/// `awaited`. A port another process holds is tried again: that process may be
/// a stand-in about to finish. A connection it turns away pauses the stand-in:
/// it lets go of its ports for `YIELD_PAUSE` and then tries them again. The
/// connection may be a starting daemon's, which keeps the ports, or that of a
/// Studio which another user's daemon launched: that daemon stands in next and
/// the Studio finds it when it connects again.
fn stand_in(ports: &[u16], own_ports: &[u16], awaited: impl Fn() -> Vec<u32>) {
    let launched = Arc::new(Launched::default());
    let yielded = Arc::new(AtomicBool::new(false));
    let connections = Arc::new(AtomicUsize::new(0));
    let session_id = format!("launch-forward-{:x}", std::process::id());
    let mut listeners: Vec<(u16, TcpListener)> = Vec::new();
    let mut checked: Option<Instant> = None;
    let mut paused: Option<Instant> = None;
    loop {
        if yielded.swap(false, Ordering::Relaxed) && paused.is_none() {
            listeners.clear();
            paused = Some(Instant::now());
        }
        let resumes = paused.is_some_and(|at| at.elapsed() >= YIELD_PAUSE);
        if resumes {
            paused = None;
        }
        if resumes || checked.is_none_or(|at| at.elapsed() >= LOOK_INTERVAL) {
            checked = Some(Instant::now());
            let studios = awaited();
            if studios.is_empty() {
                return;
            }
            launched.note(own_ports, &studios);
            if paused.is_none() {
                bind_free_ports(ports, &mut listeners);
            }
            for port in ports {
                if !listeners.iter().any(|(held, _)| held == port) {
                    tell(*port, own_ports, &studios);
                }
            }
        }
        for (port, listener) in &listeners {
            accept_batch(
                *port,
                listener,
                &session_id,
                &launched,
                &yielded,
                &connections,
            );
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn bind_free_ports(ports: &[u16], listeners: &mut Vec<(u16, TcpListener)>) {
    for port in ports {
        if listeners.iter().any(|(bound, _)| bound == port) {
            continue;
        }
        if let Ok(listener) = TcpListener::bind(("127.0.0.1", *port))
            && listener.set_nonblocking(true).is_ok()
        {
            listeners.push((*port, listener));
        }
    }
}

/// Takes at most `ACCEPT_BATCH` waiting connections. Each is handled on its
/// own thread while a handshake permit is free and dropped otherwise.
fn accept_batch(
    port: u16,
    listener: &TcpListener,
    session_id: &str,
    launched: &Arc<Launched>,
    yielded: &Arc<AtomicBool>,
    connections: &Arc<AtomicUsize>,
) {
    for _ in 0..ACCEPT_BATCH {
        let Ok((stream, addr)) = listener.accept() else {
            return;
        };
        let Some(permit) = HandshakePermit::acquire(connections) else {
            continue;
        };
        let session_id = session_id.to_string();
        let launched = Arc::clone(launched);
        let yielded = Arc::clone(yielded);
        thread::spawn(move || {
            let _permit = permit;
            forward_connection(stream, addr, port, &session_id, &launched, &yielded)
        });
    }
}

fn forward_connection(
    stream: TcpStream,
    addr: SocketAddr,
    port: u16,
    session_id: &str,
    launched: &Launched,
    yielded: &AtomicBool,
) {
    if launched.hear(&stream, port).is_some() {
        return;
    }
    let peer = addr.to_string();
    let studio = BridgeServer::studio_pid_for_peer(&peer, port).ok();
    let Some(ports) = studio.and_then(|pid| launched.awaited_on(pid)) else {
        yielded.store(true, Ordering::Relaxed);
        return;
    };
    match BridgeServer::accept_ready_socket("127.0.0.1", port, stream, peer, session_id) {
        Ok(mut socket) => send_on(&mut socket, &ports),
        Err(error) => crate::app::output::log_global(
            3,
            format_args!(
                "[renium] launched Studio {studio:?} left port {port}, as it does when another port has sent it on: {error:#}"
            ),
        ),
    }
}

/// Sends a Studio to the bridge `ports` of the daemon that launched it. That
/// daemon goes on asking until the Studio is there, so nothing depends on the
/// answer, which often gets lost as the Studio leaves.
pub(super) fn send_on(socket: &mut BridgeSocket, ports: &[u16]) {
    if socket.bridge_info.registration_ack {
        let ack = json!({
            "id": 0, "method": "bridgeRegistered", "params": {},
            "session_id": socket.request_session_id,
        });
        let _ = socket.socket.send(Message::Text(ack.to_string().into()));
    }
    crate::app::output::log_global(
        3,
        format_args!(
            "[renium] launched Studio {:?} goes on from port {} to bridge ports {ports:?}",
            socket.studio_pid, socket.port
        ),
    );
    let _ = BridgeServer::call_on_socket_with_timeout(
        socket,
        2,
        "redirectBridgePorts",
        &json!({ "ports": ports }),
        Some(Duration::from_secs(5)),
        None,
    );
}

/// Tells the holder of `port` that the daemon on `own_ports` launched `studios`.
pub(super) fn tell(port: u16, own_ports: &[u16], studios: &[u32]) {
    let ports = own_ports.iter().map(ToString::to_string);
    let studios = studios.iter().map(ToString::to_string);
    let numbers = ports.chain(studios).collect::<Vec<_>>().join(" ");
    say(
        "127.0.0.1",
        port,
        format!("{LAUNCHED_BY}{numbers}\n").as_bytes(),
    );
}

/// Says `words` to the holder of `port`; true when something there took them
/// and closed the connection.
fn say(host: &str, port: u16, words: &[u8]) -> bool {
    let Ok(address) = format!("{host}:{port}").parse::<SocketAddr>() else {
        return false;
    };
    let Ok(mut stream) = connect_here(&address, DAEMON_CONTROL_CONNECT_TIMEOUT) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    if stream.write_all(words).is_err() {
        return false;
    }
    let mut rest = Vec::new();
    let _ = stream.read_to_end(&mut rest);
    true
}

/// Binds a bridge port. A daemon standing in on it for a Studio launch gives
/// it up when asked, and then tells the daemon that binds which Studios it
/// waits for.
pub(super) fn bind_bridge_port(host: &str, port: u16) -> io::Result<TcpListener> {
    let first = TcpListener::bind((host, port));
    match &first {
        Err(error)
            if error.kind() == io::ErrorKind::AddrInUse && say(host, port, YIELD_REQUEST) => {}
        _ => return first,
    }
    let started = Instant::now();
    loop {
        thread::sleep(Duration::from_millis(25));
        match TcpListener::bind((host, port)) {
            Err(error)
                if error.kind() == io::ErrorKind::AddrInUse
                    && started.elapsed() < Duration::from_secs(1) => {}
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct StandIn {
        port: u16,
        address: SocketAddr,
        awaited: Arc<AtomicBool>,
        serving: thread::JoinHandle<()>,
    }

    impl StandIn {
        fn start() -> Self {
            let port = TcpListener::bind(("127.0.0.1", 0))
                .unwrap()
                .local_addr()
                .unwrap()
                .port();
            let awaited = Arc::new(AtomicBool::new(true));
            let serving = thread::spawn({
                let awaited = Arc::clone(&awaited);
                let studios = move || vec![u32::MAX; awaited.load(Ordering::Relaxed).into()];
                move || stand_in(&[port], &[1, 2], studios)
            });
            Self {
                port,
                address: SocketAddr::from(([127, 0, 0, 1], port)),
                awaited,
                serving,
            }
        }

        fn until_held(&self) {
            let started = Instant::now();
            while TcpListener::bind(self.address).is_ok() {
                assert!(
                    started.elapsed() < Duration::from_secs(10),
                    "the stand-in never took its port"
                );
                thread::sleep(Duration::from_millis(10));
            }
        }

        fn turns_away(&self, request: &[u8]) -> bool {
            let mut stranger = TcpStream::connect(self.address).unwrap();
            stranger.write_all(request).unwrap();
            stranger
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut answer = Vec::new();
            let _ = stranger.read_to_end(&mut answer);
            answer.is_empty()
        }

        /// When the stranger came for whom the port was let go. A busy machine
        /// may look only after the pause: then another one comes.
        fn lets_go_of_its_port_for(&self, request: &[u8]) -> Option<Instant> {
            (0..10).find_map(|_| {
                self.until_held();
                let asked = Instant::now();
                assert!(self.turns_away(request), "a stranger gets no handshake");
                while asked.elapsed() < YIELD_PAUSE {
                    if TcpListener::bind(self.address).is_ok() {
                        return Some(asked);
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                None
            })
        }

        fn finish_when_its_studio_has_come(self) {
            assert!(
                !self.serving.is_finished(),
                "the stand-in lasts while a launch is awaited"
            );
            self.awaited.store(false, Ordering::Relaxed);
            self.serving.join().unwrap();
        }
    }

    #[test]
    fn a_launched_studio_is_awaited_while_it_runs_and_has_not_come() {
        let mut ended = crate::tests::support::sleeper();
        let own = std::process::id();
        let of_these = |pids: Vec<u32>| {
            let mut pids = pids;
            pids.retain(|pid| [own, ended.id()].contains(pid));
            pids
        };
        let launched = |pid: u32, at: Instant| {
            FORWARDER.lock_recover().awaited.push((pid, at));
        };
        launched(own, Instant::now());
        launched(ended.id(), Instant::now());
        assert_eq!(of_these(still_awaited()), [own, ended.id()]);
        ended.kill().unwrap();
        ended.wait().unwrap();
        let awaited = still_awaited();
        assert!(awaited.contains(&own) && !awaited.contains(&ended.id()));
        FORWARDER
            .lock_recover()
            .awaited
            .retain(|(pid, _)| *pid != own);
        if let Some(long_ago) = Instant::now().checked_sub(LAUNCH_LIMIT) {
            launched(own, long_ago);
            assert!(!still_awaited().contains(&own));
        }
        FORWARDER
            .lock_recover()
            .awaited
            .retain(|(pid, _)| *pid != own);
    }

    /// A look asks the system for its processes and their connections.
    #[test]
    fn a_stand_in_looks_for_its_studio_twice_a_second() {
        use std::sync::atomic::AtomicU32;
        let looks = AtomicU32::new(0);
        let began = Instant::now();
        stand_in(&[], &[1, 2], || {
            let is_last = looks.fetch_add(1, Ordering::Relaxed) == 2;
            vec![u32::MAX; usize::from(!is_last)]
        });
        assert!(began.elapsed() >= LOOK_INTERVAL * 2);
    }

    #[test]
    fn a_stand_in_gives_its_port_to_a_starting_daemon() {
        let stand_in = StandIn::start();
        // On a busy machine the stand-in may let go only after the asker gave up.
        let listener = (0..10).find_map(|_| {
            stand_in.until_held();
            bind_bridge_port("127.0.0.1", stand_in.port).ok()
        });
        assert!(listener.is_some(), "the stand-in yields");
        stand_in.finish_when_its_studio_has_come();
        drop(listener);
    }

    #[test]
    fn a_stand_in_leaves_its_port_for_a_moment_to_whoever_it_turns_away() {
        let stand_in = StandIn::start();
        for request in [
            YIELD_REQUEST,
            b"GET / HTTP/1.1\r\nUpgrade: websocket\r\n\r\n",
        ] {
            // Another test can get the free port for a moment, which looks as
            // if the stand-in had it back.
            let left_alone = (0..5).any(|_| {
                let asked = (stand_in.lets_go_of_its_port_for(request)).expect("it kept its port");
                stand_in.until_held();
                asked.elapsed() >= YIELD_PAUSE
            });
            assert!(
                left_alone,
                "the stand-in leaves the port alone for the pause"
            );
        }
        stand_in.finish_when_its_studio_has_come();
    }
}
