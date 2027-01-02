use std::io::{self, ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::Serialize;
use tungstenite::client::uri_mode;
use tungstenite::error::Error as WsError;
use tungstenite::handshake::HandshakeError;
use tungstenite::http::Uri;
use tungstenite::protocol::WebSocketConfig;
use tungstenite::protocol::frame::coding::CloseCode;
use tungstenite::stream::{MaybeTlsStream, Mode};
use tungstenite::{Message as WsMessage, WebSocket, client_tls_with_config};
use yrs::sync::{Awareness, Message, MessageReader, SyncMessage};
use yrs::updates::decoder::{Decode, DecoderV1};
use yrs::updates::encoder::{Encode, Encoder, EncoderV1};
use yrs::{Origin, ReadTxn, Subscription, Transact, Update};

use super::document;
use crate::app::output::log_global;
use crate::system::LockRecover;
use crate::system::net::SharedTcpStream;

const READ_SLICE: Duration = Duration::from_millis(40);
const PING_INTERVAL: Duration = Duration::from_secs(10);
/// A connection that brings nothing for this long, not even the answer to a
/// ping, is over, also where the system still takes it for open: after sleep,
/// or in another network. What was sent last gets time to go out on top.
const SILENCE_LIMIT: Duration = Duration::from_secs(30);
const SLOWEST_BYTES_PER_SECOND: u64 = 50_000;
const CONNECT_LIMIT: Duration = Duration::from_secs(10);
const HANDSHAKE_LIMIT: Duration = Duration::from_secs(20);
const GOODBYE_LIMIT: Duration = Duration::from_secs(2);
const RETRY_FIRST: Duration = Duration::from_millis(500);
const RETRY_MOST: Duration = Duration::from_secs(10);
const MAX_REDIRECTS: usize = 3;
/// What a relay since 0.8.0 names itself with.
const RELAY_HEADER: &str = "renium-relay";

/// A whole project can come as one message.
fn socket_config() -> WebSocketConfig {
    WebSocketConfig::default()
        .max_message_size(None)
        .max_frame_size(None)
}

/// A connection that counts the bytes it brings.
pub(crate) struct Counted {
    stream: SharedTcpStream,
    heard: Arc<AtomicU64>,
}

impl Counted {
    fn new(stream: TcpStream) -> io::Result<Self> {
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(SILENCE_LIMIT))?;
        Ok(Self {
            stream: SharedTcpStream::from(stream),
            heard: Arc::default(),
        })
    }
}

impl Read for Counted {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let read = self.stream.read(bytes)?;
        self.heard.fetch_add(read as u64, Ordering::Relaxed);
        Ok(read)
    }
}

impl Write for Counted {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.stream.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

/// How long ago the other side was heard, and what was sent since.
struct Silence {
    heard: Arc<AtomicU64>,
    before: u64,
    since: Instant,
    sent: u64,
}

impl Silence {
    fn new(heard: Arc<AtomicU64>) -> Self {
        Self {
            before: heard.load(Ordering::Relaxed),
            heard,
            since: Instant::now(),
            sent: 0,
        }
    }

    fn is_over(&mut self) -> bool {
        let heard = self.heard.load(Ordering::Relaxed);
        if heard != self.before {
            (self.before, self.since, self.sent) = (heard, Instant::now(), 0);
        }
        let to_go_out = Duration::from_secs(self.sent / SLOWEST_BYTES_PER_SECOND);
        self.since.elapsed() > SILENCE_LIMIT + to_go_out
    }
}

/// Why a room lets nobody in or on.
#[derive(Debug)]
struct Ended(String);

impl std::fmt::Display for Ended {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for Ended {}

pub(crate) struct Room {
    awareness: Arc<Mutex<Awareness>>,
    peers: Mutex<Vec<PeerHandle>>,
    next_peer: AtomicU64,
    stopping: AtomicBool,
    synced_upstream: AtomicBool,
    /// The connections that have not said goodbye yet.
    open: AtomicUsize,
    subscriptions: Mutex<Vec<Subscription>>,
}

struct PeerHandle {
    id: u64,
    origin: Origin,
    sender: mpsc::Sender<Vec<u8>>,
    upstream: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Link {
    Local,
    Upstream,
}

impl Room {
    pub(crate) fn new(awareness: Arc<Mutex<Awareness>>) -> Result<Arc<Room>> {
        let room = Arc::new(Room {
            awareness: awareness.clone(),
            peers: Mutex::new(Vec::new()),
            next_peer: AtomicU64::new(1),
            stopping: AtomicBool::new(false),
            synced_upstream: AtomicBool::new(false),
            open: AtomicUsize::new(0),
            subscriptions: Mutex::new(Vec::new()),
        });
        let mut subscriptions = Vec::new();
        {
            let mut guard = awareness.lock_recover();
            let for_updates = Arc::downgrade(&room);
            subscriptions.push(
                guard
                    .doc()
                    .observe_update_v1(move |txn, event| {
                        if let Some(room) = for_updates.upgrade() {
                            let message = Message::Sync(SyncMessage::Update(event.update.clone()));
                            room.broadcast(encode(&message), txn.origin());
                        }
                    })
                    .map_err(|error| {
                        anyhow::anyhow!("Could not observe the shared document: {error}")
                    })?,
            );
            let for_awareness = Arc::downgrade(&room);
            subscriptions.push(guard.on_update(move |awareness, event, origin| {
                let Some(room) = for_awareness.upgrade() else {
                    return;
                };
                let changed = event.summary().all_changes();
                if changed.is_empty() {
                    return;
                }
                if let Ok(update) = awareness.update_with_clients(changed) {
                    room.broadcast(encode(&Message::Awareness(update)), origin);
                }
            }));
        }
        *room.subscriptions.lock_recover() = subscriptions;
        Ok(room)
    }

    pub(crate) fn synced_upstream(&self) -> bool {
        self.synced_upstream.load(Ordering::Acquire)
    }

    pub(crate) fn awareness(&self) -> &Arc<Mutex<Awareness>> {
        &self.awareness
    }

    /// Ends every connection once what waits to be sent is out.
    pub(crate) fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        self.peers.lock_recover().clear();
        let started = Instant::now();
        while self.open.load(Ordering::Acquire) > 0 && started.elapsed() < 2 * GOODBYE_LIMIT {
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// Tells the guests that the room does not come back.
    pub(crate) fn say_ended(&self) {
        let reason = "The host ended this session".to_string();
        self.broadcast(encode(&Message::Auth(Some(reason))), None);
    }

    pub(crate) fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }

    pub(crate) fn peer_count(&self, link: Link) -> usize {
        self.peers
            .lock_recover()
            .iter()
            .filter(|peer| peer.upstream == (link == Link::Upstream))
            .count()
    }

    fn broadcast(&self, bytes: Vec<u8>, origin: Option<&Origin>) {
        let mut peers = self.peers.lock_recover();
        peers.retain(|peer| {
            if origin == Some(&peer.origin) {
                return true;
            }
            peer.sender.send(bytes.clone()).is_ok()
        });
    }

    fn register(&self, upstream: bool) -> (PeerHandle, mpsc::Receiver<Vec<u8>>) {
        let id = self.next_peer.fetch_add(1, Ordering::AcqRel);
        let (sender, receiver) = mpsc::channel();
        let handle = PeerHandle {
            id,
            origin: Origin::from(format!("peer:{id}").as_str()),
            sender,
            upstream,
        };
        (handle, receiver)
    }

    fn attach(&self, handle: PeerHandle) -> (u64, Origin) {
        let id = handle.id;
        let origin = handle.origin.clone();
        self.peers.lock_recover().push(handle);
        (id, origin)
    }

    fn detach(&self, id: u64) {
        self.peers.lock_recover().retain(|peer| peer.id != id);
        let mut awareness = self.awareness.lock_recover();
        let stale = awareness
            .iter()
            .filter(|(client, state)| *client != awareness.client_id() && state.data.is_none())
            .map(|(client, _)| client)
            .collect::<Vec<_>>();
        for client in stale {
            awareness.remove_state(client);
        }
    }

    fn handle_message(&self, origin: &Origin, message: Message) -> Result<Option<Message>> {
        match message {
            Message::Sync(SyncMessage::SyncStep1(state_vector)) => {
                let awareness = self.awareness.lock_recover();
                let update = awareness
                    .doc()
                    .transact()
                    .encode_state_as_update_v1(&state_vector);
                Ok(Some(Message::Sync(SyncMessage::SyncStep2(update))))
            }
            Message::Sync(SyncMessage::SyncStep2(update))
            | Message::Sync(SyncMessage::Update(update)) => {
                let update = Update::decode_v1(&update).context("Malformed document update")?;
                let awareness = self.awareness.lock_recover();
                let mut txn = awareness.doc().transact_mut_with(origin.clone());
                txn.apply_update(update)
                    .context("Document update could not be applied")?;
                Ok(None)
            }
            Message::Auth(Some(reason)) => Err(Ended(reason).into()),
            Message::Auth(None) => Ok(None),
            Message::AwarenessQuery => {
                let awareness = self.awareness.lock_recover();
                Ok(Some(Message::Awareness(awareness.update()?)))
            }
            Message::Awareness(update) => {
                let mut awareness = self.awareness.lock_recover();
                awareness.apply_update_with(update, origin.clone())?;
                Ok(None)
            }
            Message::Custom(_, _) => Ok(None),
        }
    }

    fn greeting(&self) -> Result<Vec<u8>> {
        let awareness = self.awareness.lock_recover();
        let state_vector = awareness.doc().transact().state_vector();
        let mut encoder = EncoderV1::new();
        Message::Sync(SyncMessage::SyncStep1(state_vector)).encode(&mut encoder);
        Message::Awareness(awareness.update()?).encode(&mut encoder);
        Ok(encoder.to_vec())
    }

    fn serve_socket<S>(
        self: &Arc<Self>,
        mut socket: WebSocket<S>,
        heard: Arc<AtomicU64>,
        link: Link,
    ) -> Result<()>
    where
        S: Read + Write,
    {
        let (handle, outgoing) = self.register(link == Link::Upstream);
        self.open.fetch_add(1, Ordering::AcqRel);
        let (id, origin) = self.attach(handle);
        let result = self.pump(&mut socket, &origin, &outgoing, Silence::new(heard), link);
        self.detach(id);
        if result.is_ok() {
            say_goodbye(&mut socket);
        }
        self.open.fetch_sub(1, Ordering::AcqRel);
        result
    }

    fn pump<S>(
        &self,
        socket: &mut WebSocket<S>,
        origin: &Origin,
        outgoing: &mpsc::Receiver<Vec<u8>>,
        mut silence: Silence,
        link: Link,
    ) -> Result<()>
    where
        S: Read + Write,
    {
        let send = |socket: &mut WebSocket<S>, silence: &mut Silence, bytes: Vec<u8>| {
            silence.sent += bytes.len() as u64;
            socket.send(WsMessage::Binary(bytes.into()))
        };
        send(socket, &mut silence, self.greeting()?)?;
        let mut last_ping = Instant::now();
        loop {
            // Asked first: what was changed before the end is still sent.
            let is_last = self.stopping();
            if !is_last {
                match socket.read() {
                    Ok(WsMessage::Binary(data)) => {
                        for response in self.handle_bytes(origin, &data, link)? {
                            send(socket, &mut silence, response)?;
                        }
                    }
                    Ok(WsMessage::Close(Some(frame))) if frame.code == CloseCode::Size => {
                        bail!(
                            "The relay takes no message above 32 MB, and this project needs a larger one. Share it without --relay"
                        );
                    }
                    Ok(WsMessage::Close(_)) => return Ok(()),
                    Ok(_) => {}
                    Err(WsError::Io(error))
                        if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
                    Err(WsError::ConnectionClosed | WsError::AlreadyClosed) => return Ok(()),
                    Err(error) => return Err(error.into()),
                }
            }
            while let Ok(bytes) = outgoing.try_recv() {
                send(socket, &mut silence, bytes)?;
            }
            if is_last {
                return Ok(());
            }
            if silence.is_over() {
                bail!("The connection went silent");
            }
            if last_ping.elapsed() >= PING_INTERVAL {
                last_ping = Instant::now();
                socket.send(WsMessage::Ping(Vec::new().into()))?;
                // Something between the two may answer pings itself or not at
                // all; this one the other Renium answers.
                if silence.since.elapsed() >= PING_INTERVAL {
                    send(socket, &mut silence, encode(&Message::AwarenessQuery))?;
                }
            }
        }
    }

    fn handle_bytes(&self, origin: &Origin, data: &[u8], link: Link) -> Result<Vec<Vec<u8>>> {
        let mut decoder = DecoderV1::new(yrs::encoding::read::Cursor::new(data));
        let reader = MessageReader::new(&mut decoder);
        let mut responses = Vec::new();
        for message in reader {
            let message = message.context("Malformed room message")?;
            let completes_sync = matches!(message, Message::Sync(SyncMessage::SyncStep2(_)));
            if let Some(response) = self.handle_message(origin, message)? {
                responses.push(encode(&response));
            }
            if completes_sync && link == Link::Upstream {
                self.synced_upstream.store(true, Ordering::Release);
            }
        }
        Ok(responses)
    }
}

pub(crate) fn encode(message: &Message) -> Vec<u8> {
    let mut encoder = EncoderV1::new();
    message.encode(&mut encoder);
    encoder.to_vec()
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Listener {
    pub(crate) port: u16,
}

pub(crate) fn listen(room: Arc<Room>, token: String) -> Result<Listener> {
    let listener =
        TcpListener::bind(("127.0.0.1", 0)).context("Could not open the collaboration port")?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    thread::Builder::new()
        .name(format!("renium-collab-listen-{port}"))
        .spawn(move || {
            while !room.stopping() {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let room = room.clone();
                        let token = token.clone();
                        thread::Builder::new()
                            .name("renium-collab-peer".to_string())
                            .spawn(move || {
                                if let Err(error) = accept_peer(&room, stream, &token) {
                                    log_global(
                                        4,
                                        format_args!("[renium] collab peer ended: {error:#}"),
                                    );
                                }
                            })
                            .ok();
                    }
                    Err(error) if error.kind() == ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(50));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(200)),
                }
            }
        })
        .context("Could not start the collaboration listener")?;
    Ok(Listener { port })
}

#[allow(clippy::result_large_err)]
fn accept_peer(room: &Arc<Room>, stream: TcpStream, token: &str) -> Result<()> {
    // On a Mac it takes over from its listener that it does not wait.
    stream.set_nonblocking(false)?;
    let stream = Counted::new(stream)?;
    let (reader, heard) = (stream.stream.clone(), stream.heard.clone());
    reader.set_read_timeout(Some(Duration::from_secs(10)));
    let expected = token.to_string();
    let socket = tungstenite::accept_hdr_with_config(
        stream,
        |request: &tungstenite::handshake::server::Request, response| {
            let presented = request
                .uri()
                .query()
                .and_then(|query| query_value(query, "token"))
                .unwrap_or_default();
            if presented == expected {
                Ok(response)
            } else {
                let mut response = tungstenite::handshake::server::ErrorResponse::new(Some(
                    "invalid token".to_string(),
                ));
                *response.status_mut() = tungstenite::http::StatusCode::FORBIDDEN;
                Err(response)
            }
        },
        Some(socket_config()),
    )
    .map_err(|error| anyhow::anyhow!("Collaboration handshake failed: {error}"))?;
    reader.set_read_timeout(Some(READ_SLICE));
    room.serve_socket(socket, heard, Link::Local)
}

pub(crate) fn query_value(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        (key == name).then(|| value.to_string())
    })
}

#[derive(Default)]
pub(crate) struct UpstreamStatus {
    pub(crate) connected: AtomicBool,
    pub(crate) error: Mutex<Option<String>>,
    /// The room does not know the invite.
    pub(crate) refused: AtomicBool,
    /// The host ended the room.
    pub(crate) ended: AtomicBool,
    /// The relay is one from before 0.8.0.
    pub(crate) old_relay: AtomicBool,
}

impl UpstreamStatus {
    fn failed(&self, error: &anyhow::Error) {
        *self.error.lock_recover() = Some(format!("{error:#}"));
    }
}

pub(crate) fn connect_upstream(
    room: Arc<Room>,
    url: String,
    status: Arc<UpstreamStatus>,
) -> Result<()> {
    thread::Builder::new()
        .name("renium-collab-upstream".to_string())
        .spawn(move || {
            let mut delay = RETRY_FIRST;
            while !room.stopping() {
                match open_upstream(&url) {
                    Ok(upstream) => {
                        let started = Instant::now();
                        status.refused.store(false, Ordering::Release);
                        status
                            .old_relay
                            .store(upstream.is_old_relay, Ordering::Release);
                        *status.error.lock_recover() = None;
                        status.connected.store(true, Ordering::Release);
                        let result =
                            room.serve_socket(upstream.socket, upstream.heard, Link::Upstream);
                        status.connected.store(false, Ordering::Release);
                        if let Err(error) = result {
                            status.failed(&error);
                            if error.is::<Ended>() {
                                status.ended.store(true, Ordering::Release);
                                return;
                            }
                        }
                        // One that breaks at once is not asked again and again.
                        if started.elapsed() > SILENCE_LIMIT {
                            delay = RETRY_FIRST;
                        }
                    }
                    Err(error) => {
                        status.refused.store(error.is::<Ended>(), Ordering::Release);
                        status.failed(&error);
                    }
                }
                let waited = Instant::now();
                while waited.elapsed() < delay && !room.stopping() {
                    thread::sleep(Duration::from_millis(50));
                }
                delay = (delay * 2).min(RETRY_MOST);
            }
        })
        .context("Could not start the collaboration connection")?;
    Ok(())
}

struct Upstream {
    socket: WebSocket<MaybeTlsStream<Counted>>,
    heard: Arc<AtomicU64>,
    is_old_relay: bool,
}

/// Sends the last bytes and waits until the other side has them.
fn say_goodbye<S: Read + Write>(socket: &mut WebSocket<S>) {
    let started = Instant::now();
    let _ = socket.close(None);
    while started.elapsed() < GOODBYE_LIMIT {
        match socket.read() {
            Err(WsError::Io(error))
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => return,
            Ok(_) => {}
        }
    }
}

/// The room's address without its token, for messages.
fn shown(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

fn open_upstream(url: &str) -> Result<Upstream> {
    let mut target = url.parse::<Uri>()?;
    for _ in 0..=MAX_REDIRECTS {
        let default_port = match uri_mode(&target)? {
            Mode::Plain => 80,
            Mode::Tls => 443,
        };
        let host = target.host().context("The address names no computer")?;
        let port = target.port_u16().unwrap_or(default_port);
        let stream =
            connect(host.trim_matches(['[', ']']), port).with_context(|| not_reached(url))?;
        let stream = Counted::new(stream)?;
        let (reader, heard) = (stream.stream.clone(), stream.heard.clone());
        reader.set_read_timeout(Some(HANDSHAKE_LIMIT));
        match client_tls_with_config(target.clone(), stream, Some(socket_config()), None) {
            Ok((socket, response)) => {
                reader.set_read_timeout(Some(READ_SLICE));
                return Ok(Upstream {
                    socket,
                    heard,
                    is_old_relay: target.path().starts_with("/rooms/")
                        && !response.headers().contains_key(RELAY_HEADER),
                });
            }
            Err(HandshakeError::Failure(WsError::Http(response)))
                if response.status().is_redirection()
                    && let Some(location) = response.headers().get("Location").cloned() =>
            {
                target = location.to_str()?.parse()?;
            }
            Err(HandshakeError::Failure(WsError::Http(response)))
                if matches!(response.status().as_u16(), 401 | 403) =>
            {
                return Err(Ended(
                    "The room does not take this invite: its token is not the room's. Ask the host for the present one, which `rbx collab invite` prints".into(),
                )
                .into());
            }
            Err(HandshakeError::Failure(WsError::Http(response))) => {
                bail!("{} (HTTP {})", not_reached(url), response.status().as_u16());
            }
            Err(HandshakeError::Failure(error)) => bail!("{}: {error}", not_reached(url)),
            Err(HandshakeError::Interrupted(_)) => {
                bail!("{}: it does not answer", not_reached(url));
            }
        }
    }
    bail!("{} redirects without end", shown(url))
}

fn not_reached(url: &str) -> String {
    let why = if url.contains("/rooms/") {
        "The relay or the connection to it is down"
    } else {
        "The host's Renium, their computer or a connection is down. If the host started again, join again with the invite that `rbx collab invite` prints there; what you change until then is kept"
    };
    format!("Could not reach the room at {}. {why}", shown(url))
}

/// Connects to the first address of `host` that answers.
fn connect(host: &str, port: u16) -> Result<TcpStream> {
    let mut last = None;
    for address in (host, port).to_socket_addrs()? {
        match TcpStream::connect_timeout(&address, CONNECT_LIMIT) {
            Ok(stream) => return Ok(stream),
            Err(error) => last = Some(error),
        }
    }
    Err(last.map_or_else(|| anyhow::anyhow!("{host} has no address"), Into::into))
}

pub(crate) fn document_is_empty(awareness: &Arc<Mutex<Awareness>>) -> bool {
    let awareness = awareness.lock_recover();
    let doc = awareness.doc();
    let files = document::files_map(doc);
    let meta = document::meta_map(doc);
    let txn = doc.transact();
    document::entry_count(&txn, &files) == 0
        && document::meta_value(&txn, &meta, "project").is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn empty_room() -> Arc<Room> {
        let awareness = Awareness::new(document::new_doc());
        Room::new(Arc::new(Mutex::new(awareness))).unwrap()
    }

    #[test]
    fn a_relay_from_before_0_8_0_is_known_and_gets_a_goodbye() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let (room, status) = (empty_room(), Arc::new(UpstreamStatus::default()));
        let url = format!("ws://{address}/rooms/a?token=b");
        connect_upstream(Arc::clone(&room), url, Arc::clone(&status)).unwrap();
        let mut relay = tungstenite::accept(listener.accept().unwrap().0).unwrap();
        assert!(matches!(relay.read(), Ok(WsMessage::Binary(_))));
        assert!(status.old_relay.load(Ordering::Acquire));
        let stopping = thread::spawn(move || room.stop());
        let is_told = loop {
            match relay.read() {
                Ok(WsMessage::Close(_)) => break true,
                Ok(_) => {}
                Err(_) => break false,
            }
        };
        let _ = relay.read();
        stopping.join().unwrap();
        assert!(is_told);
    }

    /// Takes all that is sent, brings nothing and breaks at the third look.
    struct Slow(usize);

    impl Read for Slow {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            self.0 += 1;
            Err(match self.0 {
                ..3 => ErrorKind::WouldBlock.into(),
                _ => ErrorKind::ConnectionReset.into(),
            })
        }
    }

    impl Write for Slow {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn what_was_sent_gets_time_to_go_out_before_a_connection_is_silent() {
        let role = tungstenite::protocol::Role::Client;
        for (sent, is_silent) in [(10, true), (1 << 20, false)] {
            let room = empty_room();
            (room.awareness.lock_recover())
                .set_local_state("a".repeat(sent))
                .unwrap();
            let mut socket = WebSocket::from_raw_socket(Slow(0), role, Some(socket_config()));
            let mut silence = Silence::new(Arc::default());
            silence.since -= SILENCE_LIMIT + Duration::from_secs(1);
            let (_sender, outgoing) = mpsc::channel();
            let origin = Origin::from("peer");
            let ended = room.pump(&mut socket, &origin, &outgoing, silence, Link::Local);
            let error = ended.unwrap_err().to_string();
            assert_eq!(error.contains("went silent"), is_silent, "{error}");
        }
    }

    #[test]
    fn what_a_connection_brings_ends_its_silence() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut other = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut counted = Counted::new(listener.accept().unwrap().0).unwrap();
        let mut silence = Silence::new(Arc::clone(&counted.heard));
        silence.sent = SLOWEST_BYTES_PER_SECOND;
        assert!(!silence.is_over());
        assert_eq!(silence.sent, SLOWEST_BYTES_PER_SECOND, "nothing was heard");
        other.write_all(b"ping").unwrap();
        counted.read_exact(&mut [0; 4]).unwrap();
        assert!(!silence.is_over());
        assert_eq!((silence.before, silence.sent), (4, 0));
    }
}
