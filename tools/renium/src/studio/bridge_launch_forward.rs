use std::io::{Read, Write};
use std::net::SocketAddr;

use super::*;
use crate::project::workflows::{launch_ticket_pending, take_launch_ticket};

const YIELD_REQUEST: &[u8] = b"RENIUM-YIELD\n";

/// How often the stand-in looks at the launch tickets and tries the ports it
/// does not hold.
const TICKET_CHECK_INTERVAL: Duration = Duration::from_millis(500);

/// How long the stand-in leaves the ports to others after it turned a
/// connection away; longer than another stand-in takes to try them again.
const YIELD_PAUSE: Duration = Duration::from_millis(1500);

/// The connections taken from one port before the yield request and the
/// launch tickets are looked at again.
const ACCEPT_BATCH: usize = 16;

struct Forwarder {
    awaited: Vec<u32>,
    running: bool,
}

static FORWARDER: Mutex<Forwarder> = Mutex::new(Forwarder {
    awaited: Vec::new(),
    running: false,
});

/// A Studio this daemon launched connects to the plugin's saved ports, not to
/// this daemon's. While no daemon listens on the saved ports, this daemon
/// stands in on them until the Studio ends or its launch ticket is taken: a
/// ticketed Studio is sent on to its daemon and every other connection is
/// turned away, so a named daemon's launch needs no default daemon.
pub(crate) fn forward_launched_studio(pid: u32, saved_ports: &[u16]) {
    let mut forwarder = FORWARDER.lock_recover();
    if !forwarder.awaited.contains(&pid) {
        forwarder.awaited.push(pid);
    }
    if forwarder.running {
        return;
    }
    forwarder.running = true;
    drop(forwarder);
    let ports = saved_ports.to_vec();
    thread::spawn(move || stand_in(&ports, still_awaited));
}

fn still_awaited() -> bool {
    let mut forwarder = FORWARDER.lock_recover();
    (forwarder.awaited)
        .retain(|pid| launch_ticket_pending(*pid) && crate::daemon::is_process_alive(*pid));
    forwarder.running = !forwarder.awaited.is_empty();
    forwarder.running
}

/// Listens on whichever of `ports` are free and returns once `awaited` no
/// longer holds. A port another process holds is tried again: that process
/// may be a daemon that takes the tickets itself, or a stand-in about to
/// finish. A connection it turns away pauses the stand-in: it lets go of its
/// ports for `YIELD_PAUSE` and then tries them again. The connection may be a
/// starting daemon's, which keeps the ports, or that of a Studio which another
/// user's daemon launched: that daemon stands in next and the Studio finds it
/// when it connects again.
fn stand_in(ports: &[u16], awaited: impl Fn() -> bool) {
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
        if resumes || checked.is_none_or(|at| at.elapsed() >= TICKET_CHECK_INTERVAL) {
            checked = Some(Instant::now());
            if !awaited() {
                return;
            }
            if paused.is_none() {
                bind_free_ports(ports, &mut listeners);
            }
        }
        for (port, listener) in &listeners {
            accept_batch(*port, listener, &session_id, &yielded, &connections);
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
        let yielded = Arc::clone(yielded);
        thread::spawn(move || {
            let _permit = permit;
            forward_connection(stream, addr, port, &session_id, &yielded)
        });
    }
}

fn forward_connection(
    stream: TcpStream,
    addr: SocketAddr,
    port: u16,
    session_id: &str,
    yielded: &AtomicBool,
) {
    let peer = addr.to_string();
    let ticketed = BridgeServer::studio_pid_for_peer(&peer, port)
        .ok()
        .filter(|pid| launch_ticket_pending(*pid));
    let Some(pid) = ticketed else {
        yielded.store(true, Ordering::Relaxed);
        return;
    };
    let outcome = (|| -> Result<Vec<u16>> {
        let mut socket =
            BridgeServer::accept_ready_socket("127.0.0.1", port, stream, peer, session_id)?;
        let ports = take_launch_ticket(pid).context("its launch ticket was already taken")?;
        if socket.bridge_info.registration_ack {
            let ack = json!({
                "id": 0, "method": "bridgeRegistered", "params": {},
                "session_id": session_id,
            });
            socket.socket.send(Message::Text(ack.to_string().into()))?;
        }
        let answer = BridgeServer::call_on_socket_with_timeout(
            &mut socket,
            2,
            "redirectBridgePorts",
            &json!({ "ports": ports }),
            Some(Duration::from_secs(5)),
            None,
        )?;
        anyhow::ensure!(
            answer.get("ok").and_then(Value::as_bool) != Some(false),
            "it refused the redirect: {answer}"
        );
        Ok(ports)
    })();
    match outcome {
        Ok(ports) => crate::app::output::log_global(
            3,
            format_args!("[renium] launched Studio {pid} moves to bridge ports {ports:?}"),
        ),
        Err(error) => crate::app::output::log_global(
            3,
            format_args!(
                "[renium] launched Studio {pid} was not sent on from port {port}: {error:#}"
            ),
        ),
    }
}

/// Asks a stand-in on `port` to give the port up; true when something there
/// took the request and closed the connection.
fn ask_to_yield(host: &str, port: u16) -> bool {
    let Ok(address) = format!("{host}:{port}").parse::<SocketAddr>() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&address, Duration::from_millis(250)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(1)));
    if stream.write_all(YIELD_REQUEST).is_err() {
        return false;
    }
    let mut rest = Vec::new();
    let _ = stream.read_to_end(&mut rest);
    true
}

/// Binds a bridge port. A daemon standing in on it for a Studio launch gives
/// it up when asked; the launch tickets stay for the daemon that binds.
pub(super) fn bind_bridge_port(host: &str, port: u16) -> io::Result<TcpListener> {
    let first = TcpListener::bind((host, port));
    match &first {
        Err(error) if error.kind() == io::ErrorKind::AddrInUse && ask_to_yield(host, port) => {}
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
                move || stand_in(&[port], || awaited.load(Ordering::Relaxed))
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

        fn finish_when_the_tickets_are_taken(self) {
            assert!(
                !self.serving.is_finished(),
                "the stand-in lasts while a launch is awaited"
            );
            self.awaited.store(false, Ordering::Relaxed);
            self.serving.join().unwrap();
        }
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
        stand_in.finish_when_the_tickets_are_taken();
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
        stand_in.finish_when_the_tickets_are_taken();
    }
}
