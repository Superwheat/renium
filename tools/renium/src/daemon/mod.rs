use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, BufWriter, Read, Write};
use std::net::{TcpListener, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
#[cfg(unix)]
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

mod control_reader;
pub(crate) mod memory;
pub(crate) mod questions;
pub(crate) mod renewal;
pub(crate) mod shortage;
pub(crate) mod transport;

use crate::app::timing::current_millis;
use crate::app::update;
use crate::automation;
use crate::automation::client::{
    self, DeadlineReader, run_stdio_proxy, shared_daemon_available, try_send_request,
};
use crate::automation::presence::{self, Presence};
use crate::automation::runtime::{
    automation_parse_response_with_lease, oversized_automation_request_response,
};
use crate::bytecode::explorer::watch_parent_and_exit;
use crate::cli::BridgeDaemonArgs;
use crate::cli::args::CursorPollArgs;
use crate::daemon::transport::{
    DAEMON_CONTROL_CONNECT_TIMEOUT, DAEMON_CONTROL_IDLE_TIMEOUT, DEFAULT_DAEMON_CONTROL_PORT,
    MAX_DAEMON_CONTROL_CONNECTIONS, connect_here, host_port, is_loopback_endpoint,
    normalize_loopback_host,
};
use crate::project::config;
use crate::snapshot::export::parse_bridge_ports;
use crate::studio::bridge::{BridgeRequestLease, BridgeServer};
use crate::studio::target::place_filter;
use crate::system::LockRecover;
use crate::system::files::{absolutize_for_daemon, fnv1a, sanitize_ascii_identifier};

const SHARED_DAEMON_START_TIMEOUT: Duration = Duration::from_secs(15);
const DAEMON_UPDATE_CHECK_INTERVAL: Duration = Duration::from_secs(15 * 60);
const DAEMON_UPDATE_INSTALL_INTERVAL: Duration = Duration::from_secs(60);
static NEXT_CONTROL_LEASE_ID: AtomicU64 = AtomicU64::new(1);
static CONTROL_LEASE_BOOT_ID: LazyLock<String> =
    LazyLock::new(|| format!("{:x}-{:x}", current_millis(), std::process::id()));

#[cfg(windows)]
pub(super) fn cursor_poll(args: CursorPollArgs) -> Result<()> {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_LBUTTON};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetWindowRect, WindowFromPoint,
    };

    let interval = Duration::from_millis(args.interval_ms.max(1));
    let mut stdout = io::BufWriter::new(io::stdout().lock());
    loop {
        let mut point = POINT { x: 0, y: 0 };
        let got_cursor = unsafe { GetCursorPos(&mut point) } != 0;
        if got_cursor {
            let hwnd = unsafe { WindowFromPoint(point) };
            let mut rect = RECT {
                left: 0,
                top: 0,
                right: 0,
                bottom: 0,
            };
            if !hwnd.is_null() {
                unsafe {
                    GetWindowRect(hwnd, &mut rect);
                }
            }
            let left_down = unsafe { GetKeyState(VK_LBUTTON as i32) } as u16 & 0x8000 != 0;
            if writeln!(
                stdout,
                "{},{},{},{},{},{},{}",
                point.x,
                point.y,
                rect.left,
                rect.top,
                rect.right,
                rect.bottom,
                i32::from(left_down)
            )
            .is_err()
            {
                break;
            }
            if stdout.flush().is_err() {
                break;
            }
        }
        thread::sleep(interval);
    }
    Ok(())
}

#[cfg(not(windows))]
pub(super) fn cursor_poll(_args: CursorPollArgs) -> Result<()> {
    bail!("cursor-poll is only supported on Windows")
}

/// A daemon that cannot start tells why to the command that started it, which
/// listens on `report_port`: its own output goes nowhere. One that serves comes
/// there without a word.
pub(super) fn bridge_daemon(args: BridgeDaemonArgs) -> Result<()> {
    let report_port = args.report_port;
    run_bridge_daemon(args).inspect_err(|error| {
        if let Some(Ok(mut starter)) = report_port.map(connect_to_starter) {
            let _ = write!(starter, "{error:#}");
        }
    })
}

fn connect_to_starter(port: u16) -> io::Result<TcpStream> {
    connect_here(
        &([127, 0, 0, 1], port).into(),
        DAEMON_CONTROL_CONNECT_TIMEOUT,
    )
}

fn run_bridge_daemon(args: BridgeDaemonArgs) -> Result<()> {
    // The command that started this daemon may carry a place pin; requests
    // bring their own, and threads outside a request must not inherit it.
    crate::studio::target::set_place_filter(None);
    crate::app::context::set_named_root(None);
    let name = args
        .name
        .clone()
        .or_else(|| std::env::var("RENIUM_DAEMON_NAME").ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "default".to_string());
    // Resolve --name before discovery, including the editor proxy path. A
    // missing named daemon must never connect to the default daemon instead.
    unsafe { std::env::set_var("RENIUM_DAEMON_NAME", &name) };
    let editor_stdio = args.editor_stdio;
    crate::app::context::set_automation_stdio(editor_stdio);
    if editor_stdio {
        if !shared_daemon_available() {
            ensure_shared_daemon(&args.bridge.ports, args.bridge.wait_seconds)?;
        }
        if let Some(parent_pid) = args.parent_pid {
            watch_parent_and_exit(parent_pid);
        }
        return run_stdio_proxy(args.bridge.ports, args.bridge.wait_seconds);
    }
    let turn = match args.after {
        Some(before) => renewal::take_over_from(before)?,
        None => hold_start_turn()?,
    };
    if shared_daemon_available() {
        return Ok(());
    }
    if let Some(parent_pid) = args.parent_pid {
        watch_parent_and_exit(parent_pid);
    }
    crate::app::output::open_daemon_log();
    #[cfg(unix)]
    allow_many_connections();
    release_freed_memory_when_idle();
    #[cfg(windows)]
    if is_default_daemon() {
        crate::studio::input::watch_studio_windows();
    }
    let automation_state = Arc::new(automation::State::default());
    let update_check_running = Arc::new(AtomicBool::new(false));
    check_for_available_update(
        Arc::clone(&automation_state),
        Arc::clone(&update_check_running),
    );
    let bridge_host = normalize_loopback_host(&args.host)?;
    let ports = parse_bridge_ports(&args.bridge.ports)?;
    let (bridge, listen_metrics) =
        BridgeServer::listen_daemon(&bridge_host, &ports, args.bridge.wait_seconds)?;
    let bridge = Arc::new(bridge);
    crate::studio::automation::saves::connect(&bridge);
    memory::mark_started();
    shortage::watch(Arc::clone(&bridge));
    questions::watch(Arc::clone(&bridge));
    spawn_daemon_control_server(
        &bridge_host,
        args.control_port,
        Arc::clone(&bridge),
        Arc::clone(&automation_state),
        args.bridge.wait_seconds,
    )?;
    let record = |pid| write_daemon_record(pid, &name, &bridge_host, args.control_port, &ports);
    record(std::process::id())?;
    crate::project::config::note_since();
    drop(turn);
    if let Some(port) = args.report_port {
        let _ = connect_to_starter(port);
    }

    let resuming = Arc::clone(&automation_state);
    thread::spawn(crate::system::cores::release_left);
    thread::spawn(move || resuming.collab().resume_all());

    println!(
        "[renium] daemon ready: channels={}/{}, bind_ms={:.1}, warmup_handshake_ms={:.1}",
        bridge.channel_count(),
        bridge.expected_channel_count(),
        listen_metrics.bind_ms,
        listen_metrics.wait_for_channels_ms
    );
    if let Ok(dir) = crate::app::update::user_data_dir() {
        let _ = std::fs::remove_dir_all(dir.join("cache").join("play-teleport"));
    }
    if update::is_installed() {
        update::discard_replaced_programs();
    }
    let mut studio_control_check = Instant::now();
    let mut update_check = Instant::now();
    let mut update_install = Instant::now();
    let mut renewal = renewal::Renewal::new();
    let mut left_check = Instant::now();
    let records = daemon_discovery_write_paths(&name);
    while bridge.alive.load(Ordering::Relaxed) {
        if is_default_daemon() && studio_control_check.elapsed() >= Duration::from_secs(2) {
            let _ = crate::studio::audio::global::resume();
            let _ = crate::studio::fps::global::resume();
            studio_control_check = Instant::now();
        }
        if update_check.elapsed() >= DAEMON_UPDATE_CHECK_INTERVAL {
            check_for_available_update(
                Arc::clone(&automation_state),
                Arc::clone(&update_check_running),
            );
            update_check = Instant::now();
        }
        if is_default_daemon() && update_install.elapsed() >= DAEMON_UPDATE_INSTALL_INTERVAL {
            if automation_state.collab().is_idle()
                && let Some(version) = automation_state.available_update()
            {
                update::install_when_idle(
                    &version,
                    !bridge.list_bridge_clients().is_empty(),
                    memory::quiet_for(),
                );
            }
            update_install = Instant::now();
        }
        automation::runtime::stop_unserved(&automation_state, &bridge);
        memory::release_when_idle();
        if renewal.done(&bridge, &automation_state, &record) {
            renewal::end_for_another();
        }
        if left_check.elapsed() >= renewal::LEFT_AFTER {
            if renewal::is_left(&bridge, &automation_state, &records, &record) {
                renewal::end();
            }
            left_check = Instant::now();
        }
        thread::sleep(Duration::from_millis(250));
    }
    bridge.alive.store(false, Ordering::Relaxed);
    println!("[renium] daemon stopped");
    Ok(())
}

/// Daemons of different names start side by side, unless two get one turn.
const START_TURNS: u64 = 64;

fn start_turn(turn: u64) -> Option<PathBuf> {
    Some(local_app_data_daemon_path()?.with_file_name(format!("starting-{turn}.lock")))
}

/// Held by a daemon from its look for another of its name until it answers.
fn hold_start_turn() -> Result<Option<fs::File>> {
    let record = daemon_discovery_paths().pop().unwrap_or_default();
    let turn = fnv1a(record.as_os_str().as_encoded_bytes()) % START_TURNS;
    let turn = start_turn(turn).and_then(|path| {
        fs::create_dir_all(path.parent()?).ok()?;
        let mut file = fs::File::options();
        let file = file.create(true).truncate(false).write(true).open(path);
        let file = file.ok()?;
        file.lock().ok()?;
        Some(file)
    });
    // In this order: an install waits for the turns once it is under way.
    update::refuse_during_install()?;
    Ok(turn)
}

/// Returns once the daemons that were starting answer and have a record.
pub(crate) fn wait_for_starting_daemons() {
    let deadline = Instant::now() + SHARED_DAEMON_START_TIMEOUT;
    for path in (0..START_TURNS).filter_map(start_turn) {
        let turn = fs::File::options().write(true).open(path);
        while turn.as_ref().is_ok_and(|turn| turn.try_lock().is_err()) && Instant::now() < deadline
        {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

const MI_OPTION_PURGE_DELAY: libmimalloc_sys::mi_option_t = 15;

/// For a process about to end, whose memory the system takes back at once: the
/// allocator would first hand back what is free in it piece by piece.
pub(crate) fn keep_freed_memory() {
    unsafe { libmimalloc_sys::mi_option_set(MI_OPTION_PURGE_DELAY, -1) };
}

/// Freed memory goes back to the system after a tenth of a second. The next
/// step of a command takes up what the one before it freed, where pages taken
/// anew cost a seventh of the time of an edit in a place of 200,000 instances.
/// Held for seconds, each command's memory would stack on that of the one
/// before it. `memory::release_when_idle`
/// hands back what the thread caches still hold after a run of commands.
/// `RENIUM_PURGE_DELAY_MS` sets another delay for measuring.
pub(crate) fn release_freed_memory_when_idle() {
    const MI_OPTION_PURGE_DECOMMITS: libmimalloc_sys::mi_option_t = 5;
    const PURGE_DELAY_MS: std::ffi::c_long = 100;
    unsafe {
        libmimalloc_sys::mi_option_set(MI_OPTION_PURGE_DECOMMITS, 1);
        libmimalloc_sys::mi_option_set(
            MI_OPTION_PURGE_DELAY,
            std::env::var("RENIUM_PURGE_DELAY_MS")
                .ok()
                .and_then(|value| value.parse().ok())
                .unwrap_or(PURGE_DELAY_MS),
        );
    }
}

fn check_for_available_update(state: Arc<automation::State>, running: Arc<AtomicBool>) {
    if running.swap(true, Ordering::AcqRel) {
        return;
    }
    thread::spawn(move || {
        let _clear = crate::system::files::OnDrop::new(|| {
            running.store(false, Ordering::Release);
        });
        match update::available_release_version() {
            Ok(version) => {
                if let Some(version) = version.as_deref()
                    && state.available_update().as_deref() != Some(version)
                {
                    eprintln!("{}", update::format_update_notice(version));
                }
                state.set_available_update(version);
            }
            Err(error) => eprintln!("[renium] update check failed: {error:#}"),
        }
        if let Err(error) = crate::roblox::classes::renew(std::time::Duration::from_secs(120)) {
            eprintln!("[renium] Studio's newest classes could not be read: {error:#}");
        }
    });
}

/// Why the daemon cannot listen on `port`.
pub(crate) fn port_error(port: u16, error: io::Error) -> anyhow::Error {
    if error.kind() == io::ErrorKind::AddrInUse {
        return anyhow::anyhow!(
            "Port {port} is held by another program, or by the Renium of another user or home folder of this computer. End it, a Renium with `rbx dm stop` there, then run this again"
        );
    }
    anyhow::Error::from(error).context(format!("Could not listen on port {port}"))
}

/// Every connection is an open file, of which macOS gives a process 256.
#[cfg(unix)]
fn allow_many_connections() {
    const FILES: libc::rlim_t = 8192;
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: both calls only use the limits they are given.
    unsafe {
        if libc::getrlimit(libc::RLIMIT_NOFILE, &raw mut limit) == 0 && limit.rlim_cur < FILES {
            limit.rlim_cur = FILES.min(limit.rlim_max);
            libc::setrlimit(libc::RLIMIT_NOFILE, &raw const limit);
        }
    }
}

fn spawn_daemon_control_server(
    host: &str,
    port: u16,
    bridge: Arc<BridgeServer>,
    state: Arc<automation::State>,
    bridge_wait_seconds: f64,
) -> Result<()> {
    let bind_host = normalize_loopback_host(host)?;
    let listener =
        TcpListener::bind((bind_host.as_str(), port)).map_err(|error| port_error(port, error))?;
    state
        .authority
        .set(automation::authorization::Authority::initialize(
            listener.local_addr()?.port(),
        )?)
        .map_err(|_| anyhow::anyhow!("Daemon control authority was already initialized"))?;
    println!("[renium] daemon control listening on {bind_host}:{port}");
    let active_connections = Arc::new(AtomicUsize::new(0));
    thread::spawn(move || {
        while bridge.alive.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _addr)) => {
                    let Some(stream) = admit_control_connection(stream, &active_connections) else {
                        continue;
                    };
                    let _ = stream.set_nonblocking(false);
                    let bridge = Arc::clone(&bridge);
                    let state = Arc::clone(&state);
                    let active_connections = Arc::clone(&active_connections);
                    thread::spawn(move || {
                        let result = handle_daemon_control_connection(
                            stream,
                            &bridge,
                            &state,
                            bridge_wait_seconds,
                        );
                        active_connections.fetch_sub(1, Ordering::Relaxed);
                        if let Err(err) = result {
                            eprintln!("[renium] daemon control error: {err:#}");
                        }
                    });
                }
                Err(err) => {
                    if bridge.alive.load(Ordering::Relaxed) {
                        println!("[renium] warning: daemon control accept failed: {err}");
                        thread::sleep(Duration::from_millis(25));
                    }
                }
            }
        }
    });
    Ok(())
}

/// Counts a new control connection in, or answers it `busy` at the limit.
fn admit_control_connection(stream: TcpStream, active: &AtomicUsize) -> Option<TcpStream> {
    if active.fetch_add(1, Ordering::Relaxed) < MAX_DAEMON_CONTROL_CONNECTIONS {
        return Some(stream);
    }
    active.fetch_sub(1, Ordering::Relaxed);
    eprintln!(
        "[renium] warning: rejecting daemon control connection; {MAX_DAEMON_CONTROL_CONNECTIONS} connection limit reached"
    );
    refuse_control_connection(&stream);
    None
}

/// A connection over the limit gets this long to deliver its request; the
/// accept loop waits on it, and a caller writes its request as it connects.
const REFUSED_REQUEST_WAIT: Duration = Duration::from_millis(500);

/// Answers the request of a connection over the limit with a `busy` failure.
/// The request is read first: closing a socket that still holds unread data
/// resets the connection, and the caller would get a socket error in place
/// of the answer.
fn refuse_control_connection(stream: &TcpStream) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(REFUSED_REQUEST_WAIT));
    let mut request = String::new();
    let _ = transport::read_bounded_line(
        &mut io::BufReader::new(DeadlineReader {
            stream,
            deadline: Instant::now() + REFUSED_REQUEST_WAIT,
        }),
        &mut request,
        transport::MAX_DAEMON_LINE_BYTES,
    );
    let id =
        serde_json::from_str::<RequestEnvelope>(request.trim()).map_or(0, |request| request.id);
    let response = automation::Response::failure(
        id,
        Instant::now(),
        automation::Failure::new(
            "busy",
            format!(
                "The Renium daemon has {MAX_DAEMON_CONTROL_CONNECTIONS} open connections, its limit; retry when a running command finishes"
            ),
            true,
            "retry",
        ),
    );
    if let Ok(line) = serde_json::to_string(&response) {
        let mut stream = stream;
        let _ = writeln!(stream, "{line}");
    }
}

/// Who sent a request: the agent, as far as its environment tells it from
/// others, the process and the command line.
#[derive(Clone, Default, serde::Deserialize, serde::Serialize)]
pub(crate) struct Caller {
    pub(crate) agent: String,
    pub(crate) process: u32,
    pub(crate) command: String,
    /// Whether it passes on what is told beside the answer.
    #[serde(default)]
    pub(crate) hears: bool,
    /// Whether anybody reads what it writes beside the answer. A Play start
    /// passes on no news of the Play, and is told of a window all the same.
    #[serde(default)]
    pub(crate) is_read: bool,
    /// The name of the turn in Studio it belongs to.
    #[serde(default)]
    pub(crate) turn: String,
    /// The copy of a project that it works in.
    #[serde(default)]
    pub(crate) copy: String,
    /// Whether it is an agent's, which waits while Studio is another's.
    #[serde(default)]
    pub(crate) is_agent: bool,
    /// Whether it is a step of a call to the MCP server.
    #[serde(default)]
    pub(crate) is_step: bool,
}

static COMMAND_LINE: Mutex<String> = Mutex::new(String::new());

/// What the command tells after its answer.
static LAST_WORDS: Mutex<Vec<String>> = Mutex::new(Vec::new());

thread_local! {
    static HEARS: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// Whether the requests of this thread are told what is new in a Play, for as
/// long as the returned guard lives.
pub(crate) fn hears(hears: bool) -> impl Drop {
    let before = HEARS.replace(hears);
    crate::system::files::OnDrop::new(move || HEARS.set(before))
}

pub(crate) fn say_last(text: &str) {
    let mut words = LAST_WORDS.lock_recover();
    if !words.iter().any(|known| known == text) {
        words.push(text.to_string());
    }
}

/// Has the command fail once it has printed its answer.
pub(crate) fn fail_last() {
    FAILS.store(true, Ordering::Relaxed);
}

static FAILS: AtomicBool = AtomicBool::new(false);

/// Tells what `say_last` kept, once the command has printed its answer, and
/// fails where `fail_last` asked for it.
pub(crate) fn tell_last() -> Result<()> {
    let words = std::mem::take(&mut *LAST_WORDS.lock_recover());
    if !words.is_empty() {
        let _ = io::stdout().flush();
        eprintln!("{}", words.join("\n"));
    }
    match FAILS.swap(false, Ordering::Relaxed) {
        true => Err(crate::app::output::ReportedFailure.into()),
        false => Ok(()),
    }
}

/// Keeps the command line this process runs, to name it to other callers.
pub(crate) fn runs_command(arguments: &[std::ffi::OsString]) {
    let words = arguments.iter().skip(1);
    let words = words.map(|word| word.to_string_lossy().into_owned());
    let line = crate::app::report::without_secrets(words).join(" ");
    *COMMAND_LINE.lock_recover() = crate::studio::automation::one_line(&line);
}

fn this_caller() -> Caller {
    let agents = [
        "CLAUDE_CODE_SESSION_ID",
        "CODEX_THREAD_ID",
        "RENIUM_VIA_MCP",
    ];
    let is_read = !crate::system::is_stderr_discarded();
    Caller {
        agent: agents
            .iter()
            .find_map(|name| std::env::var(name).ok())
            .unwrap_or_default(),
        process: std::process::id(),
        command: COMMAND_LINE.lock_recover().clone(),
        hears: HEARS.get() && is_read,
        is_read,
        turn: crate::app::context::turn(),
        copy: crate::project::copies::here()
            .map_or_else(String::new, |copy| copy.root.display().to_string()),
        is_agent: crate::project::workflows::an_agent_runs_this(),
        is_step: crate::is_a_step(),
    }
}

/// The command line this process runs.
pub(crate) fn command_line() -> String {
    COMMAND_LINE.lock_recover().clone()
}

/// Who sent the request this thread is serving.
pub(crate) fn request_caller() -> Option<Caller> {
    REQUEST_NOTICE_SINK.with(|sink| sink.borrow().as_ref().map(|sink| sink.caller.clone()))
}

#[derive(Clone)]
struct NoticeSink {
    stream: crate::system::net::SharedTcpStream,
    id: u64,
    caller: Caller,
    /// Whether the answer is still to come. Another thread sends a notice too,
    /// so whoever writes one holds this.
    open: Arc<Mutex<bool>>,
}

impl NoticeSink {
    fn is_open(&self) -> bool {
        *self.open.lock_recover()
    }

    fn send(&self, notice: impl FnOnce(u64) -> automation::Response) {
        let open = self.open.lock_recover();
        let Ok(line) = serde_json::to_string(&notice(self.id)) else {
            return;
        };
        if *open {
            let mut stream = self.stream.clone();
            let _ = stream
                .write_all((line + "\n").as_bytes())
                .and_then(|()| stream.flush());
        }
    }
}

/// Where the request of this thread hears of what is no part of its answer.
fn request_sink() -> Option<NoticeSink> {
    REQUEST_NOTICE_SINK.with(|sink| sink.borrow().clone())
}

/// For a helper thread that is to tell the caller of this thread's request:
/// the helper calls what this returns.
pub(crate) fn sharing_notices() -> impl FnOnce() + Send {
    let sink = request_sink();
    move || REQUEST_NOTICE_SINK.with(|slot| *slot.borrow_mut() = sink)
}

/// Has nobody send a notice any more: the answer comes next.
fn end_notices() {
    if let Some(sink) = REQUEST_NOTICE_SINK.with(|sink| sink.borrow_mut().take()) {
        *sink.open.lock_recover() = false;
    }
}

thread_local! {
    static REQUEST_NOTICE_SINK: std::cell::RefCell<Option<NoticeSink>> =
        const { std::cell::RefCell::new(None) };
    static EARLY_RESPONSE: std::cell::RefCell<Option<EarlyResponse>> = const { std::cell::RefCell::new(None) };
    static AFTER_ANSWER: std::cell::RefCell<Vec<AfterAnswer>> = const { std::cell::RefCell::new(Vec::new()) };
}

type AfterAnswer = Box<dyn FnOnce(&BridgeServer)>;

/// Does `work` once this thread's request is answered, or now without one.
pub(crate) fn after_answer(bridge: &BridgeServer, work: impl FnOnce(&BridgeServer) + 'static) {
    if EARLY_RESPONSE.with_borrow(Option::is_some) {
        AFTER_ANSWER.with_borrow_mut(|later| later.push(Box::new(work)));
    } else {
        work(bridge);
    }
}

struct EarlyResponse {
    stream: crate::system::net::SharedTcpStream,
    id: u64,
    started: std::time::Instant,
    sent: bool,
}

pub(crate) fn can_respond_before_settle() -> bool {
    EARLY_RESPONSE.with(|slot| slot.borrow().as_ref().is_some_and(|reply| !reply.sent))
}

#[cfg(test)]
pub(crate) fn fixture_early_response() -> impl Drop {
    let (client, stream) = crate::tests::support::tcp_pair();
    EARLY_RESPONSE.with(|slot| {
        *slot.borrow_mut() = Some(EarlyResponse {
            stream: stream.into(),
            id: 1,
            started: std::time::Instant::now(),
            sent: false,
        })
    });
    crate::system::files::OnDrop::new(move || {
        EARLY_RESPONSE.with(|slot| slot.borrow_mut().take());
        drop(client);
    })
}

/// Where a caller hears of notices, and what reads them there.
#[cfg(test)]
fn fixture_sink(caller: Caller) -> (NoticeSink, TcpStream) {
    let (client, stream) = crate::tests::support::tcp_pair();
    let sink = NoticeSink {
        stream: stream.into(),
        id: 1,
        caller,
        open: Arc::new(Mutex::new(true)),
    };
    (sink, client)
}

/// Takes the notices this thread's requests send; the returned function
/// stops and gives their text.
#[cfg(test)]
pub(crate) fn fixture_request_notices(caller: Caller) -> impl FnOnce() -> Vec<String> {
    let (sink, client) = fixture_sink(caller);
    REQUEST_NOTICE_SINK.with(|slot| *slot.borrow_mut() = Some(sink));
    move || {
        REQUEST_NOTICE_SINK.with(|slot| slot.borrow_mut().take());
        io::BufRead::lines(io::BufReader::new(client))
            .map_while(io::Result::ok)
            .filter_map(|line| serde_json::from_str::<automation::Response>(&line).ok())
            .filter_map(|response| response.notice_text().map(str::to_string))
            .collect()
    }
}

/// The request thread becomes the daemon's continuation. Its stack still
/// owns the Edit gate, tracking guard, selection and Live Sync pause.
/// The caller must switch to a daemon lease and persist recovery first.
pub(crate) fn respond_before_settle(result: Value) {
    EARLY_RESPONSE.with(|slot| {
        let mut slot = slot.borrow_mut();
        let Some(reply) = slot.as_mut().filter(|reply| !reply.sent) else {
            return;
        };
        reply.sent = true;
        end_notices();
        let response = automation::Response::success(reply.id, reply.started, result);
        let written = serde_json::to_string(&response)
            .map_err(io::Error::other)
            .and_then(|line| {
                writeln!(reply.stream, "{line}")?;
                reply.stream.flush()
            });
        if let Err(error) = written {
            // The import is committed. A disconnected caller must not abort
            // settlement; its durable journal still describes the outcome.
            crate::app::output::log_global(
                3,
                format_args!("[renium] import response disconnected: {error}"),
            );
        }
    });
}

/// Sends an interim notice line to the caller of the request this thread is
/// serving, when that caller asked for notices (`p.notices`); a request
/// served without one, or outside the daemon, gets nothing.
pub(crate) fn emit_request_notice(text: &str) {
    send_notice(|id| automation::Response::notice(id, text));
}

/// Sends a notice that the caller tells after the answer.
pub(crate) fn emit_last_notice(text: &str) {
    send_notice(|id| automation::Response::last_notice(id, text));
}

/// Has the caller's command fail after its answer, and tells it why.
pub(crate) fn emit_failure(text: &str) {
    send_notice(|id| automation::Response::failing(id, text));
}

fn send_notice(notice: impl FnOnce(u64) -> automation::Response) {
    if let Some(sink) = request_sink() {
        sink.send(notice);
    }
}

/// Tells `text` to the caller of the request this thread is serving, or to
/// whoever runs this command.
pub(crate) fn tell(text: &str) {
    if request_takes_notices() {
        emit_request_notice(text);
    } else if crate::app::context::first_told(text) {
        crate::app::output::log_global(3, format_args!("{text}"));
    }
}

pub(crate) fn request_takes_notices() -> bool {
    REQUEST_NOTICE_SINK.with(|sink| sink.borrow().is_some())
}

#[derive(serde::Deserialize)]
struct RequestEnvelope {
    #[serde(default)]
    id: u64,
    #[serde(default)]
    p: Value,
}

fn request_notice_sink(
    line: &str,
    stream: &crate::system::net::SharedTcpStream,
) -> Option<NoticeSink> {
    let mut envelope = serde_json::from_str::<RequestEnvelope>(line).ok()?;
    let caller = serde_json::from_value(envelope.p.get_mut("notices")?.take()).ok()?;
    Some(NoticeSink {
        stream: stream.clone(),
        id: envelope.id,
        caller,
        open: Arc::new(Mutex::new(true)),
    })
}

/// Every wire envelope asks for notices and says for whom, at the top level
/// the connection reader looks at; the operation's own parameters stay free of
/// transport fields, since a review stores them and runs them later on the
/// apply request's connection.
pub(crate) fn request_with_notices(mut parameters: Value) -> Value {
    if let Some(object) = parameters.as_object_mut() {
        object.insert("notices".to_string(), json!(this_caller()));
    }
    parameters
}

fn review_prepare_parameters(operation: u16, parameters: Value) -> Value {
    request_with_notices(json!({ "op": operation, "p": parameters }))
}

fn review_apply_parameters(review_id: &str) -> Value {
    request_with_notices(json!({ "reviewId": review_id }))
}

/// A command's wire requests: a reviewed operation travels as a review-prepare
/// carrying its parameters and a review-apply naming the receipt, any other
/// operation as itself.
fn send_operation_requests(
    operation: u16,
    context_id: u64,
    parameters: Value,
    requires_review: bool,
    mut send: impl FnMut(automation::Request) -> Result<automation::Response>,
) -> Result<automation::Response> {
    let _span = crate::app::profile::span("the daemon's answer");
    let request = |op, p| automation::Request {
        v: automation::PROTOCOL_VERSION,
        id: current_millis().min(u128::from(u64::MAX)) as u64,
        op,
        cx: Some(context_id),
        p,
    };
    if !requires_review {
        return send(request(operation, request_with_notices(parameters)));
    }
    let prepare = send(request(
        automation::op::REVIEW_PREPARE,
        review_prepare_parameters(operation, parameters),
    ))?;
    if prepare.ok == 0 {
        let error = prepare
            .e
            .context("Review preparation failed without an error")?;
        return Err(automation::DaemonFailure::from(error).into());
    }
    let review_id = prepare
        .r
        .as_ref()
        .and_then(|result| result.get("reviewId"))
        .and_then(Value::as_str)
        .context("Review preparation omitted reviewId")?;
    send(request(
        automation::op::REVIEW_APPLY,
        review_apply_parameters(review_id),
    ))
}

fn handle_daemon_control_connection(
    stream: TcpStream,
    bridge: &Arc<BridgeServer>,
    state: &automation::State,
    bridge_wait_seconds: f64,
) -> Result<()> {
    let _ = stream.set_write_timeout(Some(DAEMON_CONTROL_IDLE_TIMEOUT));
    let stream = crate::system::net::SharedTcpStream::from(stream);
    stream.set_read_timeout(Some(DAEMON_CONTROL_IDLE_TIMEOUT));
    let monitor_bridge = Arc::clone(bridge);
    let reader = control_reader::ControlReader::start(stream.clone(), move |lease| {
        let _ = monitor_bridge.cancel_request_lease(lease);
    })?;
    let notice_stream = stream.clone();
    let mut writer = BufWriter::new(stream);
    while let Some(request) = reader.next() {
        let line = match request {
            control_reader::Request::Line(line) => line,
            control_reader::Request::TooLong => {
                let response = oversized_automation_request_response();
                writeln!(writer, "{}", serde_json::to_string(&response)?)?;
                writer.flush()?;
                continue;
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let lease_id = format!(
            "{}-{:x}",
            *CONTROL_LEASE_BOOT_ID,
            NEXT_CONTROL_LEASE_ID.fetch_add(1, Ordering::Relaxed)
        );
        let request_lease = Arc::new(BridgeRequestLease::new(lease_id));
        if !reader.activate(Arc::clone(&request_lease)) {
            break;
        }
        REQUEST_NOTICE_SINK.with(|sink| {
            *sink.borrow_mut() = request_notice_sink(trimmed, &notice_stream);
        });
        EARLY_RESPONSE.with(|slot| {
            *slot.borrow_mut() =
                serde_json::from_str::<RequestEnvelope>(trimmed)
                    .ok()
                    .map(|envelope| EarlyResponse {
                        stream: notice_stream.clone(),
                        id: envelope.id,
                        started: std::time::Instant::now(),
                        sent: false,
                    });
        });
        let response = automation_parse_response_with_lease(
            trimmed,
            state,
            bridge,
            bridge_wait_seconds,
            Some(Arc::clone(&request_lease)),
        );
        end_notices();
        let sent =
            EARLY_RESPONSE.with(|slot| slot.borrow_mut().take().is_some_and(|reply| reply.sent));
        let mut write_result = Ok(());
        if !sent {
            let response = serde_json::to_string(&response)?;
            write_result = writeln!(writer, "{response}").and_then(|()| writer.flush());
        }
        reader.finish();
        for work in AFTER_ANSWER.take() {
            work(bridge);
        }
        write_result?;
    }
    Ok(())
}

fn write_daemon_record(
    pid: u32,
    name: &str,
    host: &str,
    control_port: u16,
    bridge_ports: &[u16],
) -> Result<()> {
    let bind_host = normalize_loopback_host(host)?;
    let process_start_identity = update::process_start_identity(pid)
        .context("Could not read the daemon process start identity")?;
    let payload = json!({
        "schemaVersion": 2,
        "name": name,
        "host": bind_host,
        "controlPort": control_port,
        "bridgePorts": bridge_ports,
        "pid": pid,
        "processStartIdentity": process_start_identity,
        "starting": pid != std::process::id(),
        "updatedUnixMs": current_millis(),
    });
    let mut text = serde_json::to_vec_pretty(&payload)?;
    text.push(b'\n');
    let paths = daemon_discovery_write_paths(name);
    if paths.is_empty() {
        bail!("No daemon discovery path is available");
    }
    let mut errors = Vec::new();
    for path in paths {
        // Commands read it at any moment: without one they start a daemon.
        if let Err(error) = crate::system::files::atomic_write_note(&path, &text) {
            errors.push(format!("{}: {error:#}", path.display()));
        }
    }
    if !errors.is_empty() {
        bail!(
            "Could not publish Renium daemon discovery: {}",
            errors.join("; ")
        );
    }
    Ok(())
}

/// The control port in a daemon's record at `path`.
fn recorded_control_port(path: &Path) -> Option<u16> {
    let value: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    u16::try_from(value.get("controlPort")?.as_u64()?).ok()
}

/// Removes the record of a daemon that ended. The name and port of a named one
/// stay for its next start, as the name of a file: hundreds of them take
/// seconds to read.
pub(crate) fn retire_daemon_record(path: &Path) -> io::Result<()> {
    let stem = path.file_stem().and_then(OsStr::to_str);
    if let Some(name) = stem.and_then(|stem| stem.strip_prefix("daemon-"))
        && let Some(port) = recorded_control_port(path)
    {
        let _ = fs::write(path.with_file_name(format!("stopped-{name}.{port}")), name);
    }
    fs::remove_file(path)
}

fn daemon_discovery_write_paths(name: &str) -> Vec<PathBuf> {
    if let Ok(path) = std::env::var("RENIUM_DAEMON_FILE") {
        let path = path.trim();
        if !path.is_empty() {
            return vec![PathBuf::from(path)];
        }
    }
    let Some(default) = local_app_data_daemon_path() else {
        return Vec::new();
    };
    if name == "default" {
        return vec![default];
    }
    vec![default.with_file_name(format!("daemon-{}.json", sanitize_ascii_identifier(name)))]
}

pub(super) fn daemon_control_endpoints() -> Vec<std::net::SocketAddr> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    if let Ok(raw) = std::env::var("RENIUM_DAEMON") {
        push_daemon_endpoint(&mut out, &mut seen, raw.trim());
        if !out.is_empty() {
            return out;
        }
    }

    let env_host = std::env::var("RENIUM_DAEMON_HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    if let Ok(raw_port) = std::env::var("RENIUM_DAEMON_CONTROL_PORT")
        && let Ok(port) = raw_port.trim().parse::<u16>()
    {
        push_daemon_endpoint(&mut out, &mut seen, &host_port(env_host.trim(), port));
        if !out.is_empty() {
            return out;
        }
    }

    for endpoint in recorded_daemon_endpoints() {
        if seen.insert(endpoint.to_string()) {
            out.push(endpoint);
        }
    }

    // Where this user has no key for it, another user's daemon has the port.
    if is_default_daemon() && automation::authorization::has_key(DEFAULT_DAEMON_CONTROL_PORT) {
        push_daemon_endpoint(
            &mut out,
            &mut seen,
            &host_port("127.0.0.1", DEFAULT_DAEMON_CONTROL_PORT),
        );
    }
    out
}

/// The bridge ports of the daemons that run beside the one commands here go
/// to, whichever home folder they were started from.
pub(crate) fn bridge_ports_of_other_daemons() -> Vec<u16> {
    let own = daemon_control_endpoints();
    update::other_processes()
        .iter()
        .filter_map(|(_, line)| ports_of_daemon(line))
        .filter(|(control, _)| !own.iter().any(|own| own.port() == *control))
        .flat_map(|(_, bridge)| bridge)
        .collect()
}

/// The control port and the bridge ports of the daemon with this command line.
fn ports_of_daemon(line: &str) -> Option<(u16, Vec<u16>)> {
    (update::subcommand(line) == Some("bd")).then_some(())?;
    let given = |name: &str| {
        let words = line.split([' ', '=', '"']).skip_while(|word| *word != name);
        words.skip(1).find(|word| !word.is_empty())
    };
    let control = given("--control-port").map_or(Ok(DEFAULT_DAEMON_CONTROL_PORT), str::parse);
    let bridge = parse_bridge_ports(given("--ports").unwrap_or("8781,8782"));
    Some((control.ok()?, bridge.ok()?))
}

/// The endpoints of recorded daemons whose processes still exist, once one
/// that takes the place of another serves.
fn recorded_daemon_endpoints() -> impl Iterator<Item = std::net::SocketAddr> {
    daemon_discovery_paths().into_iter().filter_map(|path| {
        let looked = Instant::now();
        loop {
            let record: Value = serde_json::from_slice(&fs::read(&path).ok()?).ok()?;
            let endpoint = daemon_discovery_endpoint(&record)?;
            let starts = record["starting"] == true && record["pid"] != std::process::id();
            if !starts || looked.elapsed() > renewal::TAKES_TO_END {
                return Some(endpoint);
            }
            thread::sleep(Duration::from_millis(10));
        }
    })
}

/// Whether `rbx so FILE` starts the background process before Studio.
#[cfg(windows)]
pub(crate) fn starts_before_studio() -> bool {
    !is_default_daemon() && !daemon_discovery_paths().iter().any(|path| path.exists())
}

pub(crate) fn is_default_daemon() -> bool {
    default_daemon_selection(
        std::env::var("RENIUM_DAEMON_NAME").ok().as_deref(),
        std::env::var("RENIUM_DAEMON_FILE").ok().as_deref(),
    )
}

fn default_daemon_selection(name: Option<&str>, file: Option<&str>) -> bool {
    file.is_none_or(|file| file.trim().is_empty())
        && name.is_none_or(|name| matches!(name.trim(), "" | "default"))
}

pub(super) fn daemon_discovery_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Ok(path) = std::env::var("RENIUM_DAEMON_FILE") {
        let path = path.trim();
        if !path.is_empty() {
            paths.push(PathBuf::from(path));
            return paths;
        }
    }
    if let Some(path) = local_app_data_daemon_path() {
        if let Ok(name) = std::env::var("RENIUM_DAEMON_NAME") {
            let name = name.trim();
            if !name.is_empty() && name != "default" {
                paths.push(
                    path.with_file_name(format!("daemon-{}.json", sanitize_ascii_identifier(name))),
                );
                return paths;
            }
        }
        paths.push(path);
    }
    paths
}

pub(super) fn local_app_data_daemon_path() -> Option<PathBuf> {
    if let Some(base) = std::env::var_os("LOCALAPPDATA") {
        return Some(PathBuf::from(base).join("Renium").join("daemon.json"));
    }
    let home = std::env::var_os("HOME")?;
    Some(PathBuf::from(home).join(".renium").join("daemon.json"))
}

fn daemon_discovery_endpoint(value: &Value) -> Option<std::net::SocketAddr> {
    let schema_version = value.get("schemaVersion").and_then(Value::as_u64);
    if schema_version != Some(2) {
        return None;
    }
    let host = normalize_loopback_host(value.get("host")?.as_str()?).ok()?;
    let port = value
        .get("controlPort")
        .and_then(Value::as_u64)
        .and_then(|value| u16::try_from(value).ok())?;
    if port == 0 {
        return None;
    }
    let pid = value
        .get("pid")
        .and_then(Value::as_u64)
        .and_then(|value| u32::try_from(value).ok())?;
    let process_start_identity = value.get("processStartIdentity")?.as_str()?;
    // The record is written once, when the daemon starts, and holds for as
    // long as that process runs, whatever the clock says of its time.
    if !is_recorded_process(pid, process_start_identity) {
        return None;
    }
    host_port(&host, port)
        .to_socket_addrs()
        .ok()?
        .find(is_loopback_endpoint)
}

/// Whether `pid` is still the process that recorded `start_identity` for
/// itself, not a later process the system gave the same number.
pub(crate) fn is_recorded_process(pid: u32, start_identity: &str) -> bool {
    holds_ports(pid) && update::process_start_identity(pid).as_deref() == Some(start_identity)
}

/// Whether the ports of the process `pid` can still be taken by it. On Linux
/// a killed one runs nothing more once its first thread ended, and holds them
/// until its last one did, which takes the time its memory does.
fn holds_ports(pid: u32) -> bool {
    #[cfg(target_os = "linux")]
    if linux_stat(pid).is_some_and(|stat| stat[17] != "1") {
        return true;
    }
    is_process_alive(pid)
}

pub(crate) fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
        };

        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return false;
        }
        let alive = WaitForSingleObject(handle, 0) == 0x0000_0102;
        CloseHandle(handle);
        alive
    }
    #[cfg(not(windows))]
    {
        let exists = unsafe {
            libc::kill(pid as libc::pid_t, 0) == 0
                || io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
        };
        exists && !unix_zombie(pid)
    }
}

/// A killed process stays listed until its parent reaps it, and on macOS while
/// its memory goes; such a zombie answers signals but runs nothing.
#[cfg(target_os = "macos")]
fn unix_zombie(pid: u32) -> bool {
    const PROC_FLAG_INEXIT: u32 = 4;
    let own = unsafe { libc::kill(pid as libc::pid_t, 0) == 0 };
    process_info(pid).map_or(own, |info| {
        info.pbi_status == libc::SZOMB || info.pbi_flags & PROC_FLAG_INEXIT != 0
    })
}

#[cfg(target_os = "linux")]
fn unix_zombie(pid: u32) -> bool {
    linux_state(pid, 'Z')
}

#[cfg(target_os = "linux")]
fn linux_state(pid: u32, wanted: char) -> bool {
    linux_stat(pid).is_some_and(|stat| stat[0].starts_with(wanted))
}

/// What Linux tells of a process after its name: its state first, the number of
/// its threads at 17, and when it started at 19. The first thread is asked,
/// because the line of the process itself adds up all its threads, of which a
/// Studio has hundreds.
#[cfg(target_os = "linux")]
pub(crate) fn linux_stat(pid: u32) -> Option<Vec<String>> {
    let stat = fs::read_to_string(format!("/proc/{pid}/task/{pid}/stat")).ok()?;
    let (_, told) = stat.rsplit_once(')')?;
    let told = told.split_whitespace().map(str::to_string);
    Some(told.collect()).filter(|told: &Vec<String>| told.len() > 19)
}

/// Whether a signal, such as that of Ctrl+Z, stopped a process until it is
/// told to go on.
#[cfg(target_os = "linux")]
pub(crate) fn is_suspended(pid: u32) -> bool {
    linux_state(pid, 'T')
}

#[cfg(target_os = "macos")]
pub(crate) fn is_suspended(pid: u32) -> bool {
    process_info(pid).is_some_and(|info| info.pbi_status == libc::SSTOP)
}

#[cfg(windows)]
pub(crate) const fn is_suspended(_pid: u32) -> bool {
    false
}

/// How long the processors have worked for a process so far.
pub(crate) fn worked(pid: u32) -> Option<Duration> {
    #[cfg(windows)]
    // SAFETY: the handle is checked and closed, and every time is writable.
    unsafe {
        use windows_sys::Win32::Foundation::{CloseHandle, FILETIME};
        use windows_sys::Win32::System::Threading::{
            GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return None;
        }
        let mut times: [FILETIME; 4] = std::mem::zeroed();
        let [creation, exit, kernel, user] = &mut times;
        let told = GetProcessTimes(handle, creation, exit, kernel, user) != 0;
        CloseHandle(handle);
        let length =
            |time: &FILETIME| u64::from(time.dwHighDateTime) << 32 | u64::from(time.dwLowDateTime);
        told.then(|| Duration::from_nanos((length(&times[2]) + length(&times[3])) * 100))
    }
    #[cfg(target_os = "linux")]
    {
        let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        let (_, told) = stat.rsplit_once(')')?;
        let ticks = told.split_whitespace().skip(11).take(2);
        let ticks = ticks.map_while(|ticks| ticks.parse::<u64>().ok()).sum();
        // SAFETY: it only reads a constant of the system.
        let a_second = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        Some(Duration::from_secs(ticks) / u32::try_from(a_second).ok()?.max(1))
    }
    #[cfg(target_os = "macos")]
    {
        // SAFETY: the structure is plain numbers, of the version that is asked for.
        let usage = unsafe {
            let mut usage: libc::rusage_info_v2 = std::mem::zeroed();
            let pid = libc::c_int::try_from(pid).ok()?;
            let out = (&raw mut usage).cast();
            (libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, out) == 0).then_some(usage)?
        };
        // Apple's processors count in steps of 125/3 ns, those of Intel in ns.
        let steps = usage.ri_user_time + usage.ri_system_time;
        let apple = cfg!(target_arch = "aarch64");
        Some(Duration::from_nanos(if apple {
            steps * 125 / 3
        } else {
            steps
        }))
    }
}

/// What macOS knows of a process of this user that has not ended.
#[cfg(target_os = "macos")]
pub(crate) fn process_info(pid: u32) -> Option<libc::proc_bsdinfo> {
    // SAFETY: all-zero is a valid proc_bsdinfo, and proc_pidinfo writes no more than `size` into it.
    unsafe {
        let mut info: libc::proc_bsdinfo = std::mem::zeroed();
        let size = size_of_val(&info) as libc::c_int;
        let out = (&raw mut info).cast();
        let written = libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTBSDINFO, 0, out, size);
        (written == size).then_some(info)
    }
}

fn push_daemon_endpoint(
    out: &mut Vec<std::net::SocketAddr>,
    seen: &mut HashSet<String>,
    raw: &str,
) {
    let text = raw.trim();
    if text.is_empty() {
        return;
    }
    if let Ok(address) = text.parse::<std::net::SocketAddr>() {
        if !is_loopback_endpoint(&address) {
            return;
        }
        let key = address.to_string();
        if seen.insert(key) {
            out.push(address);
        }
        return;
    }
    if let Ok(addresses) = text.to_socket_addrs() {
        for address in addresses {
            if !is_loopback_endpoint(&address) {
                continue;
            }
            let key = address.to_string();
            if seen.insert(key) {
                out.push(address);
            }
        }
    }
}

/// What a request's bind asks besides its root. Opening a given file or
/// place, or a place `--place` pins, binds the project alone, so it never
/// selects a connected Studio, and leaves out a `--place` that pins the
/// place it opens rather than the project's; beside a given file the pin
/// stays, as the place the caller works on. The published place it opens is
/// the place its resource lease is checked against, and a check writes
/// nothing. The number of a Studio needs no place of a project with several.
pub(crate) fn bind_scope(operation: u16, parameters: &Value) -> Value {
    let by_pid = automation::runtime::names_studio_pid(operation, parameters);
    let experience_only = by_pid
        || matches!(
            operation,
            automation::op::PLACE_ADD
                | automation::op::PLACE_RENAME
                | automation::op::PLACE_REORDER
        );
    let opening = operation == automation::op::STUDIO_OPEN;
    let text = |key: &str| {
        parameters
            .get(key)
            .and_then(Value::as_str)
            .filter(|_| opening)
    };
    let names = |key: &str| text(key).is_some();
    let opens = match (text("file"), text("place"), text("pin")) {
        (None, Some(place), _) => Some(place),
        (None, None, Some(pin)) => automation::published_place(pin).map(|_| pin),
        _ => None,
    };
    json!({
        "place": place_filter().filter(|_| !by_pid && (!names("pin") || names("file"))),
        "projectOnly": experience_only || names("file") || names("place") || names("pin"),
        "experienceOnly": experience_only,
        "opens": opens,
        "check": opening && parameters.get("check").and_then(Value::as_bool) == Some(true),
    })
}

/// The bind a request from this process sends: its scope with the project
/// root, the `--project` override and the plugin's resource lease.
pub(crate) fn bind_request(project_root: Option<&Path>, scope: &Value) -> Result<Value> {
    let resource_lease = crate::plugins::environment_claim()?;
    let project = crate::app::context::project_override().map(|path| absolutize_for_daemon(&path));
    let project = project.filter(|_| {
        // A turn that works in the project's Studio asks from its copy.
        let project = crate::project::copies::here().map(|copy| copy.project);
        !project_root
            .zip(project)
            .is_some_and(|(root, project)| root.starts_with(project))
    });
    if project.is_none()
        && let Some(named) = crate::app::context::named_root()
        && !config::holds_project(&named)
    {
        return Err(config::no_project(None));
    }
    let root = project_root
        .or_else(|| daemon_project_root(project.as_deref()))
        .map_or_else(
            || std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
            absolutize_for_daemon,
        )
        .display()
        .to_string();
    let mut bind = scope.clone();
    bind["root"] = json!(root);
    bind["project"] = json!(project);
    bind["resourceLease"] = json!(resource_lease);
    Ok(bind)
}

type Binding = thread::JoinHandle<Result<Option<automation::Response>>>;

/// The bind that `bind_meanwhile` sent, with the thread that has its answer.
static BOUND_MEANWHILE: Mutex<Option<(Value, Binding)>> = Mutex::new(None);

/// Has a command that `pushes` what it is about to write bind while it does:
/// Studio can take long to tell which place it has open.
pub(crate) fn bind_meanwhile(pushes: bool) {
    let bind = pushes.then(|| bind_request(None, &bind_scope(automation::op::PUSH, &json!({}))));
    *BOUND_MEANWHILE.lock_recover() = bind.and_then(Result::ok).map(|bind| {
        let sent = bind.clone();
        (bind, thread::spawn(move || send_bind(sent)))
    });
}

fn send_bind(bind: Value) -> Result<Option<automation::Response>> {
    try_send_request(&automation::Request {
        v: automation::PROTOCOL_VERSION,
        id: current_millis().min(u128::from(u64::MAX)) as u64,
        op: automation::op::BIND,
        cx: None,
        p: request_with_notices(bind),
    })
}

fn try_bind_daemon_context(project_root: Option<&Path>, scope: &Value) -> Result<Option<Value>> {
    let bind = bind_request(project_root, scope)?;
    let leased = !bind["resourceLease"].is_null();
    let meanwhile = BOUND_MEANWHILE.lock_recover().take();
    let bound = meanwhile
        .filter(|(sent, _)| *sent == bind)
        .and_then(|(_, answer)| answer.join().ok()?.ok()?);
    let Some(bind) = bound.map_or_else(|| send_bind(bind), |bound| Ok(Some(bound)))? else {
        return Ok(None);
    };
    if bind.ok == 0 {
        let error = bind.e.context("Daemon bind failed without an error")?;
        return Err(automation::DaemonFailure::from(error).into());
    }
    let response = bind.r.context("Daemon bind response omitted its context")?;
    crate::plugins::verify_lease_ack(leased, &response)?;
    Ok(Some(response))
}

/// Whether more than one Studio fits what was asked for, which no wait for
/// another one changes.
fn fits_several(error: &anyhow::Error) -> bool {
    error
        .downcast_ref::<automation::DaemonFailure>()
        .and_then(|failure| failure.detail.as_ref())
        .is_some_and(|detail| detail["candidates"].is_array())
}

pub(crate) fn daemon_project_root(project: Option<&Path>) -> Option<&Path> {
    project.map(|path| {
        if path.is_file() {
            path.parent().unwrap_or(path)
        } else {
            path
        }
    })
}

#[cfg(unix)]
pub(crate) fn detach(command: &mut Command) {
    use std::os::unix::process::CommandExt;

    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                Err(io::Error::last_os_error())
            } else {
                Ok(())
            }
        });
    }
}

#[cfg(unix)]
fn spawn_shared_daemon(executable: &Path, arguments: &[&OsStr]) -> io::Result<u32> {
    let mut command = Command::new(executable);
    command
        .args(arguments)
        .env_remove("RENIUM_RESOURCE_LEASE")
        .env_remove("RENIUM_PLACE")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    detach(&mut command);
    command.spawn().map(|daemon| daemon.id())
}

#[cfg(windows)]
fn spawn_shared_daemon(executable: &Path, arguments: &[&OsStr]) -> io::Result<u32> {
    crate::project::workflows::windows_launch::spawn_detached_on_visible_desktop(
        executable,
        arguments,
        None,
        &["RENIUM_RESOURCE_LEASE", "RENIUM_PLACE"],
    )
}

/// A command given during an install goes on after it.
pub(crate) fn ensure_shared_daemon(ports: &str, wait_seconds: f64) -> Result<()> {
    loop {
        update::wait_for_install()?;
        match start_shared_daemon(ports, wait_seconds) {
            Err(error) if update::says_install_runs(&error) => {}
            started => return started,
        }
    }
}

fn start_shared_daemon(ports: &str, wait_seconds: f64) -> Result<()> {
    #[cfg(windows)]
    crate::project::workflows::windows_launch::turn_to_explorer();
    // A killed daemon holds its ports until the system has taken it down. One
    // that starts on others meanwhile is not found by the Studios of the old.
    let deadline = Instant::now() + SHARED_DAEMON_START_TIMEOUT;
    while recorded_daemon_endpoints().next().is_some() && Instant::now() < deadline {
        if shared_daemon_available() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(25));
    }
    let explicit_control_port = std::env::var("RENIUM_DAEMON_CONTROL_PORT")
        .ok()
        .and_then(|value| value.trim().parse::<u16>().ok())
        .filter(|port| *port != 0);
    if let Some(control_port) = explicit_control_port {
        return ensure_shared_daemon_on(ports, wait_seconds, control_port);
    }
    if is_default_daemon() {
        return ensure_shared_daemon_on(ports, wait_seconds, DEFAULT_DAEMON_CONTROL_PORT);
    }
    ensure_named_daemon(|ports, control_port| {
        ensure_shared_daemon_on(ports, wait_seconds, control_port)
    })
}

const NAMED_DAEMON_FIRST_CONTROL_PORT: u16 = 8790;
/// The port above a daemon's three that the command starting it holds until it
/// answers, so that daemons starting at the same moment take different blocks.
const NAMED_DAEMON_CLAIM: u16 = 3;
const NAMED_DAEMON_START_ATTEMPTS: usize = 4;

/// How long a stopped named daemon's ports stay its own.
const NAMED_DAEMON_PORTS_KEPT: Duration = Duration::from_secs(24 * 60 * 60);

/// A named daemon started on demand takes the ports it had before, which an
/// open Studio keeps trying, or else the first free block no other named
/// daemon had lately. One that did not become ready on a block someone else
/// now holds is started again on the next free block. Where two commands start
/// the same daemon, the second to come up finds the first and ends.
fn ensure_named_daemon(start: impl FnMut(&str, u16) -> Result<()>) -> Result<()> {
    let name = std::env::var("RENIUM_DAEMON_NAME").unwrap_or_default();
    let records = daemon_discovery_write_paths(name.trim());
    let recorded = records.iter().find_map(|path| recorded_control_port(path));
    let name = sanitize_ascii_identifier(name.trim());
    let (noted, others) = local_app_data_daemon_path()
        .and_then(|path| Some(recent_named_daemon_ports(path.parent()?, &name)))
        .unwrap_or_default();
    start_on_free_block(
        recorded.or(noted),
        &others,
        |port| TcpListener::bind(("127.0.0.1", port)),
        start,
    )
}

/// The control port the daemon `name` stopped on last, and those named daemons
/// had in `dir` within `NAMED_DAEMON_PORTS_KEPT`, running or not. Older notes
/// of stopped daemons are removed.
fn recent_named_daemon_ports(dir: &Path, name: &str) -> (Option<u16>, HashSet<u16>) {
    let mut last = None;
    let mut ports = HashSet::new();
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let file = entry.file_name();
        let Some((stem, end)) = file.to_str().and_then(|file| file.rsplit_once('.')) else {
            continue;
        };
        let stopped = stem.strip_prefix("stopped-");
        if stopped.is_none() && !stem.starts_with("daemon-") {
            continue;
        }
        let written = entry.metadata().and_then(|data| data.modified()).ok();
        let old = written
            .and_then(|written| written.elapsed().ok())
            .is_some_and(|age| age > NAMED_DAEMON_PORTS_KEPT);
        if old {
            if stopped.is_some() {
                let _ = fs::remove_file(entry.path());
            }
            continue;
        }
        // Renium 0.7.8 wrote the port into `stopped-NAME.json`.
        let port = end.parse().ok();
        let Some(port) = port.or_else(|| recorded_control_port(&entry.path())) else {
            continue;
        };
        ports.insert(port);
        if stopped == Some(name) {
            last = last.max(Some((written, port)));
        }
    }
    (last.map(|(_, port)| port), ports)
}

/// `bind` holds one local port for as long as its value lives.
fn start_on_free_block<Bound>(
    own: Option<u16>,
    others: &HashSet<u16>,
    bind: impl Fn(u16) -> io::Result<Bound>,
    mut start: impl FnMut(&str, u16) -> Result<()>,
) -> Result<()> {
    let mut first = NAMED_DAEMON_FIRST_CONTROL_PORT;
    let mut attempt = 1;
    loop {
        let (control_port, _claim) = own
            .filter(|_| attempt == 1)
            .and_then(|port| match bind(port.checked_add(NAMED_DAEMON_CLAIM)?) {
                Ok(claim) => {
                    (!named_daemon_block_taken(port, &bind)).then_some((port, Some(claim)))
                }
                // Another command starts this daemon there already.
                Err(_) => Some((port, None)),
            })
            .map_or_else(|| free_named_daemon_block_from(first, others, &bind), Ok)?;
        let ports = format!("{},{}", control_port + 1, control_port + 2);
        let started = start(&ports, control_port);
        if started.is_ok()
            || attempt >= NAMED_DAEMON_START_ATTEMPTS
            || !named_daemon_block_taken(control_port, &bind)
        {
            return started;
        }
        if own != Some(control_port) {
            first = control_port.saturating_add(10);
        }
        attempt += 1;
    }
}

/// The control port of a named daemon started on demand and its claim: the
/// first free block from `first` up that is not one of `others`, in steps of
/// ten, so it never fights the default daemon's 8780-8782 or another named
/// daemon's.
fn free_named_daemon_block_from<Bound>(
    first: u16,
    others: &HashSet<u16>,
    bind: &impl Fn(u16) -> io::Result<Bound>,
) -> Result<(u16, Option<Bound>)> {
    let mut control_port = first;
    while control_port <= u16::MAX - NAMED_DAEMON_CLAIM {
        if !others.contains(&control_port)
            && let Ok(claim) = bind(control_port + NAMED_DAEMON_CLAIM)
            && !named_daemon_block_taken(control_port, bind)
        {
            return Ok((control_port, Some(claim)));
        }
        control_port = control_port.saturating_add(10);
    }
    bail!(
        "No free control port for a named daemon from {NAMED_DAEMON_FIRST_CONTROL_PORT} up; pass RENIUM_DAEMON_CONTROL_PORT"
    )
}

fn named_daemon_block_taken<Bound>(
    control_port: u16,
    bind: &impl Fn(u16) -> io::Result<Bound>,
) -> bool {
    (control_port..=control_port + 2).any(|port| bind(port).is_err())
}

fn ensure_shared_daemon_on(ports: &str, wait_seconds: f64, control_port: u16) -> Result<()> {
    let _profile = crate::app::profile::span("the background process starts");
    let executable = crate::system::files::resolved_current_executable()
        .context("Cannot locate the Renium executable")?;
    let reports = TcpListener::bind(("127.0.0.1", 0)).context("No local port is free")?;
    reports.set_nonblocking(true)?;
    let report_port = reports.local_addr()?.port();
    let [wait, control, report] = [
        wait_seconds.to_string(),
        control_port.to_string(),
        report_port.to_string(),
    ];
    let arguments = [
        "bd",
        "--ports",
        ports,
        "--wait-seconds",
        &wait,
        "--control-port",
        &control,
        "--report-port",
        &report,
    ]
    .map(OsStr::new);
    let started = spawn_shared_daemon(&executable, &arguments)
        .context("Could not start the Renium daemon")?;
    let mut ended = false;
    let mut deadline = Instant::now() + SHARED_DAEMON_START_TIMEOUT;
    let mut failure = format!("no answer within 15 s on control port {control_port}");
    // Another daemon may have the block or serve this name by now, and the
    // record of one that was killed names its port still: what commands will
    // ask counts.
    while !shared_daemon_available() {
        if Instant::now() >= deadline {
            bail!("The Renium daemon did not start: {failure}");
        }
        let looked = Instant::now();
        let report = loop {
            match reports.accept() {
                Ok((report, _)) => break Some(report),
                Err(_) if looked.elapsed() > Duration::from_millis(25) => break None,
                Err(_) => thread::sleep(Duration::from_millis(1)),
            }
        };
        if let Some(mut report) = report {
            report.set_nonblocking(false)?;
            report.set_read_timeout(Some(Duration::from_secs(1)))?;
            let mut told = String::new();
            let _ = report.read_to_string(&mut told);
            if told.is_empty() {
                break;
            }
            failure = told;
            if failure.contains(update::INSTALL_RUNS) {
                bail!(failure);
            }
            // The one another command starts at this moment can still come.
            deadline = Instant::now() + Duration::from_secs(1);
            ended = true;
        } else if !ended && !is_process_alive(started) {
            // What it reported as it ended is still to be read.
            failure = "it ended before it could answer. Run the command again; `rbx report` collects its log if that does not help".to_string();
            deadline = Instant::now() + Duration::from_secs(1);
            ended = true;
        }
    }
    Ok(())
}

pub(crate) fn try_daemon_project_root(project_root: &Path) -> Result<Option<PathBuf>> {
    try_bind_daemon_context(
        Some(project_root),
        &bind_scope(automation::op::BIND, &json!({})),
    )?
    .map(|context| {
        context
            .get("root")
            .and_then(Value::as_str)
            .map(PathBuf::from)
            .context("Daemon bind response omitted the project root")
    })
    .transpose()
}

pub(super) fn try_daemon_control_request(
    operation: u16,
    parameters: Value,
) -> Result<Option<Value>> {
    daemon_control_request_inner(operation, None, parameters, false, false)
}

pub(crate) fn try_scoped_daemon_control_request(
    operation: u16,
    root: &Path,
    parameters: Value,
) -> Result<Option<Value>> {
    daemon_control_request_inner(operation, Some(root), parameters, false, false)
}

/// A test's answer to a daemon request, from its operation and parameters;
/// null when no daemon runs.
#[cfg(test)]
pub(crate) type TestAnswer = fn(u16, &Value) -> Value;

#[cfg(test)]
thread_local! {
    /// The daemon's answer to each request of this thread, in a test that
    /// answers for it; `daemonRefuses` makes it an error.
    pub(crate) static TEST_DAEMON: std::cell::Cell<Option<TestAnswer>> =
        const { std::cell::Cell::new(None) };
    /// Whether the request that `TEST_DAEMON` answers was approved beforehand.
    pub(crate) static TEST_APPROVED: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// `TEST_DAEMON` for every thread of a test that has its process to itself.
#[cfg(test)]
pub(crate) static TEST_DAEMON_OF_ALL: std::sync::OnceLock<TestAnswer> = std::sync::OnceLock::new();

#[cfg(test)]
fn test_daemon() -> Option<TestAnswer> {
    TEST_DAEMON
        .get()
        .or_else(|| TEST_DAEMON_OF_ALL.get().copied())
}

#[cfg(not(test))]
pub(crate) fn can_ask_daemon(start: bool) -> bool {
    start || shared_daemon_available()
}

#[cfg(test)]
pub(crate) fn can_ask_daemon(_: bool) -> bool {
    test_daemon().is_some()
}

pub(crate) fn daemon_control_request(
    operation: u16,
    project_root: Option<&Path>,
    parameters: Value,
    approved: bool,
) -> Result<Value> {
    daemon_control_request_inner(operation, project_root, parameters, approved, true)?
        .context("Renium daemon did not accept the command")
}

fn daemon_control_request_inner(
    operation: u16,
    project_root: Option<&Path>,
    parameters: Value,
    approved: bool,
    required: bool,
) -> Result<Option<Value>> {
    let started = Instant::now();
    let mut asks = 0;
    loop {
        let mut begun = false;
        let again = parameters.clone();
        let answer = ask_daemon(
            operation,
            project_root,
            again,
            approved,
            required,
            &mut begun,
        );
        match answer {
            Err(error) if asks < client::ASKS && left_undone(&error, begun) => {
                asks += 1;
                thread::sleep(Duration::from_millis(20));
            }
            answer => {
                return answer
                    .map_err(|error| client::unanswered(operation, started.elapsed(), error));
            }
        }
    }
}

/// Whether a daemon that ended did nothing of a request, `begun` telling
/// whether it was sent work.
fn left_undone(error: &anyhow::Error, begun: bool) -> bool {
    match error.downcast_ref::<automation::DaemonFailure>() {
        Some(failure) => failure.is_for_another(),
        None => !begun && client::was_cut_off(error),
    }
}

#[test]
fn only_what_no_daemon_began_is_asked_again() {
    let failed = |failure: automation::Failure| automation::DaemonFailure::from(failure.0).into();
    let cut_off = || io::Error::from(io::ErrorKind::ConnectionReset).into();
    assert!(left_undone(&cut_off(), false) && !left_undone(&cut_off(), true));
    let changed = automation::Failure::new("stale_cx", "Project identity changed", false, "bind");
    for (failure, undone) in [
        (automation::Failure::handed_over(), true),
        (automation::Failure::of_another_daemon(), true),
        (changed, false),
    ] {
        assert_eq!(left_undone(&failed(failure), true), undone);
    }
}

/// Notes in `begun` when it sends more than a question.
fn ask_daemon(
    operation: u16,
    project_root: Option<&Path>,
    mut parameters: Value,
    approved: bool,
    required: bool,
    begun: &mut bool,
) -> Result<Option<Value>> {
    #[cfg(test)]
    if let Some(answer) = test_daemon() {
        TEST_APPROVED.set(approved);
        let answer = answer(operation, &parameters);
        if let Some(reason) = answer["daemonRefuses"].as_str() {
            let failure = automation::runtime::classify_failure(&anyhow::anyhow!("{reason}"));
            return Err(automation::DaemonFailure::from(failure.0).into());
        }
        return Ok(Some(answer).filter(|answer| !answer.is_null()));
    }
    let opcode = automation::opcode_by_id(operation)?;
    let in_project = match automation::turn::studio_of(operation, &parameters, project_root)? {
        Some(automation::turn::Reached::Root(root)) => Some(root),
        Some(automation::turn::Reached::Answer(answer)) => return Ok(Some(answer)),
        None => None,
    };
    let project_root = in_project.as_deref().or(project_root);
    let mut scope = bind_scope(operation, &parameters);
    let bridge_wait_seconds = parameters
        .get("bridgeWaitSeconds")
        .and_then(Value::as_f64)
        .unwrap_or(presence::DEFAULT_WAIT_SECONDS)
        .clamp(1.0, crate::automation::client::MAX_BRIDGE_WAIT_SECONDS);
    let bridge_ports = parameters
        .get("bridgePorts")
        .and_then(Value::as_str)
        .unwrap_or("8781,8782")
        .to_string();
    let image_upload_needs_runtime = operation == automation::op::IMAGE_UPLOAD
        && (crate::cloud::assets::studio_upload(&parameters)
            || parameters.get("userId").and_then(Value::as_u64).is_none()
                && parameters.get("groupId").and_then(Value::as_u64).is_none());
    let object = parameters
        .as_object_mut()
        .context("Daemon operation parameters must be a JSON object")?;
    let opens = object.remove(presence::OPENS_STUDIO) == Some(json!(true));
    let direct_package = matches!(
        operation,
        automation::op::PACKAGE_DESYNC
            | automation::op::PACKAGE_PUBLISH
            | automation::op::PACKAGE_UPDATE
    ) && object.get("pid").and_then(Value::as_u64).is_some();
    if matches!(
        operation,
        automation::op::CAP
            | automation::op::STUDIOS
            | automation::op::PERFORMANCE_PROFILE
            | automation::op::COLLAB_START
            | automation::op::COLLAB_JOIN
            | automation::op::COLLAB_STOP
            | automation::op::COLLAB_STATUS
            | automation::op::COLLAB_AWARENESS
    ) || direct_package
        || matches!(
            operation,
            automation::op::STUDIO_AUDIO | automation::op::STUDIO_FPS
        ) && object.get("global").and_then(Value::as_bool) == Some(true)
    {
        let request = automation::Request {
            v: automation::PROTOCOL_VERSION,
            id: current_millis().min(u128::from(u64::MAX)) as u64,
            op: operation,
            cx: None,
            p: request_with_notices(std::mem::take(&mut parameters)),
        };
        *begun = !automation::does_nothing(opcode.name);
        let mut response = try_send_request(&request)?;
        if response.is_none() && required {
            ensure_shared_daemon(&bridge_ports, bridge_wait_seconds)?;
            response = try_send_request(&request)?;
        }
        let Some(response) = response else {
            return Ok(None);
        };
        if response.ok == 0 {
            let error = response
                .e
                .context("Daemon request failed without an error")?;
            return Err(automation::DaemonFailure::from(error).into());
        }
        return Ok(Some(response.r.unwrap_or_else(|| json!({}))));
    }
    // A PID close binds only the project. Its context will never acquire a
    // runtime, even when that Studio is connected and healthy.
    let needs_runtime = image_upload_needs_runtime
        || automation::runtime::automation_requires_runtime(operation, &parameters);
    let mut context = try_bind_daemon_context(project_root, &scope)?;
    let ready = |context: &Option<Value>| {
        context.as_ref().is_some_and(|context| {
            !needs_runtime || context.get("runtimeId").and_then(Value::as_str).is_some()
        })
    };
    let mut place = None;
    let ends_studio = presence::ends_studio(operation, &parameters);
    if needs_runtime && !ready(&context) {
        let place = place.insert(presence::known_place(project_root));
        if !presence::opens_place(operation, &parameters, opens, place)
            && let Some(diagnosis) = presence::closed(project_root, place)?
            && !(ends_studio && presence::unconnected_studio(&diagnosis)?.is_some())
        {
            bail!(crate::studio::diagnosis::refusal(
                &diagnosis,
                Duration::ZERO
            ));
        }
    }
    let daemon_started = context.is_none() && (required || needs_runtime);
    if daemon_started {
        ensure_shared_daemon(&bridge_ports, bridge_wait_seconds)?;
        context = try_bind_daemon_context(project_root, &scope)?;
    }
    if needs_runtime && !ready(&context) && shared_daemon_available() {
        let reconnect_grace = if daemon_started {
            Duration::from_secs(2)
        } else {
            Duration::ZERO
        };
        let wait = Duration::from_secs_f64(bridge_wait_seconds) + reconnect_grace;
        let started = Instant::now();
        let mut deadline = started + wait;
        let mut bind_error = None;
        let mut delay = Duration::from_millis(50);
        let mut next_look = match ends_studio {
            true => started,
            false => started + presence::LOOK_EVERY,
        };
        let mut diagnosis = Value::Null;
        let mut absent_since = None;
        let mut opened = false;
        let mut note = presence::WaitNote::new();
        let mut window = questions::AtStart::new();
        while !ready(&context) && (diagnosis.is_null() || Instant::now() < deadline) {
            let asked = Instant::now();
            let until_look = next_look.saturating_duration_since(asked);
            scope["waitSeconds"] = json!(until_look.as_secs_f64());
            match try_bind_daemon_context(project_root, &scope) {
                Ok(bound) => context = bound,
                Err(error) if fits_several(&error) || left_undone(&error, false) => {
                    return Err(error);
                }
                Err(error) => bind_error = Some(error),
            }
            if ready(&context) {
                break;
            }
            // A place no Studio has open cannot connect within the wait: two
            // looks in a row (not one failed listing) that find none end it.
            if !opened && Instant::now() >= next_look {
                let place = place.get_or_insert_with(|| presence::known_place(project_root));
                let (found, seen) = presence::find_studio(project_root, place)?;
                diagnosis = seen;
                next_look = Instant::now() + presence::look_after(&found);
                if ends_studio && let Some(pid) = presence::unconnected_studio(&diagnosis)? {
                    parameters["pid"] = json!(pid);
                    return ask_daemon(
                        operation,
                        project_root,
                        parameters,
                        approved,
                        required,
                        begun,
                    );
                }
                if let Presence::Absent = found {
                    let since = *absent_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= presence::sure_after(&diagnosis) {
                        // Another Studio would only ask for the same sign-in.
                        opened = bind_error.is_none()
                            && !crate::studio::diagnosis::needs_the_user(&diagnosis)
                            && presence::open_known_place(
                                operation,
                                &parameters,
                                opens,
                                project_root,
                                place,
                                bridge_wait_seconds,
                            )?;
                        if !opened {
                            break;
                        }
                        deadline = Instant::now() + wait;
                    }
                } else {
                    absent_since = None;
                    if let Ok(Some(pid)) = presence::unconnected_studio(&diagnosis) {
                        crate::project::workflows::expect_cut_off_studio(pid);
                    }
                    // One on the project's place would have been ended above.
                    if !ends_studio {
                        deadline = deadline
                            .max(started + presence::starting_wait(&found, bridge_wait_seconds));
                    }
                    let limit = deadline.duration_since(started).as_secs_f64();
                    note.tell(|| crate::studio::diagnosis::awaited(&diagnosis, limit));
                    window.tell_of(&diagnosis);
                }
            }
            thread::sleep(delay.saturating_sub(asked.elapsed()));
            delay = (delay * 2).min(Duration::from_millis(100));
        }
        if !ready(&context) {
            if let Some(error) = bind_error {
                return Err(error);
            }
            bail!(crate::studio::diagnosis::refusal(
                &diagnosis,
                started.elapsed()
            ));
        }
    }
    let Some(context) = context else {
        return Ok(None);
    };
    let context_id = context
        .get("id")
        .and_then(Value::as_u64)
        .context("Daemon bind response omitted the context ID")?;
    let waits = presence::waits_for_turn(bridge_wait_seconds)
        && presence::edits_studio_directly(operation, &parameters);
    let _turn = waits
        .then(|| automation::turn::for_this_command(project_root, bridge_wait_seconds))
        .transpose()?;
    let requires_review = opcode.requires_review(&parameters, approved);
    let response = send_operation_requests(
        operation,
        context_id,
        parameters,
        requires_review,
        |request| {
            *begun = !automation::opcode_by_id(request.op)
                .is_ok_and(|sent| automation::does_nothing(sent.name));
            let left = || automation::DaemonFailure::from(automation::Failure::handed_over().0);
            try_send_request(&request)?.ok_or_else(|| left().into())
        },
    )?;
    if response.ok == 0 {
        let error = response
            .e
            .context("Daemon request failed without an error")?;
        return Err(automation::DaemonFailure::from(error).into());
    }
    Ok(Some(response.r.unwrap_or_else(|| json!({}))))
}

#[cfg(test)]
mod notice_tests {
    use std::io::{BufRead, BufReader};

    use super::*;

    #[test]
    fn a_connection_can_queue_its_next_request_during_settlement() {
        let (mut client, server) = crate::tests::support::tcp_pair();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let server = crate::system::net::SharedTcpStream::from(server);
        let reader = control_reader::ControlReader::start(server.clone(), |_| {
            panic!("a completed client lease must not cancel settlement")
        })
        .unwrap();
        let (bridge, _) =
            BridgeServer::listen_with_initial_wait("127.0.0.1", &[0], 0.0, false).unwrap();
        client.write_all(b"push\n").unwrap();
        assert!(matches!(
            reader.next(),
            Some(control_reader::Request::Line(_))
        ));
        let lease = Arc::new(BridgeRequestLease::new("early-response".into()));
        assert!(reader.activate(Arc::clone(&lease)));
        let held = bridge.activate_request_lease(lease).unwrap();
        EARLY_RESPONSE.with(|slot| {
            *slot.borrow_mut() = Some(EarlyResponse {
                stream: server,
                id: 1,
                started: Instant::now(),
                sent: false,
            })
        });
        bridge.continue_request_lease().unwrap();
        respond_before_settle(json!({"ok": true, "filesSettling": true}));
        let mut client = BufReader::new(client);
        let mut response = String::new();
        client.read_line(&mut response).unwrap();
        client.get_mut().write_all(b"pull\n").unwrap();
        // The control reader can accept the next line while the handler still
        // owns the continuation. It is dispatched only after that tail returns.
        assert!(
            matches!(reader.next(), Some(control_reader::Request::Line(line)) if line == "pull\n")
        );
        assert!(
            bridge
                .active_request_lease()
                .unwrap()
                .ensure_active()
                .is_ok()
        );
        drop(client);
        assert!(reader.next().is_none());
        assert!(
            bridge
                .active_request_lease()
                .unwrap()
                .ensure_active()
                .is_ok()
        );
        reader.finish();
        drop(held);
        EARLY_RESPONSE.with(|slot| slot.borrow_mut().take());
    }

    #[test]
    fn early_reply_is_flushed_once_and_does_not_depend_on_the_caller_staying() {
        let (client, server) = crate::tests::support::tcp_pair();
        client
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        EARLY_RESPONSE.with(|slot| {
            *slot.borrow_mut() = Some(EarlyResponse {
                stream: server.into(),
                id: 42,
                started: Instant::now(),
                sent: false,
            })
        });
        assert!(can_respond_before_settle());
        respond_before_settle(json!({"ok": true, "verified": true, "filesSettling": true}));
        let mut reader = BufReader::new(client);
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        let response: automation::Response = serde_json::from_str(&line).unwrap();
        assert_eq!(response.id, 42);
        assert_eq!(response.r.unwrap()["filesSettling"], true);
        drop(reader);
        assert!(!can_respond_before_settle());
        respond_before_settle(json!({"mustNotSend": true}));
        assert!(EARLY_RESPONSE.with(|slot| slot.borrow_mut().take().unwrap().sent));
    }

    #[test]
    fn a_reviewed_edit_sends_its_hold_notice_to_the_caller() {
        use crate::automation::authorization::signed_fixture_request;
        use crate::studio::bridge::routing_tests::{connect, edit_info, fixture};
        use tungstenite::{Message, WebSocket, protocol::Role};
        let root = crate::tests::support::temp_dir("reviewed-notice");
        fs::write(
            root.join("renium.project.jsonc"),
            r#"{"schemaVersion":1,"sourceRoot":"src","tree":{}}"#,
        )
        .unwrap();
        fs::create_dir_all(root.join("src")).unwrap();
        fs::create_dir_all(root.join(".renium")).unwrap();
        fs::write(
            root.join(".renium").join("config.json"),
            r#"{"schemaVersion":1,"liveSync":{"changesThreshold":0}}"#,
        )
        .unwrap();
        let bridge = Arc::new(fixture());
        let stream = connect(&bridge, 0, edit_info("reviewed-notice", 20));
        let methods = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = Arc::clone(&methods);
        let plugin = thread::spawn(move || {
            let mut socket = WebSocket::from_raw_socket(stream, Role::Client, None);
            while let Ok(message) = socket.read() {
                let Message::Text(text) = message else {
                    continue;
                };
                let request: Value = serde_json::from_str(&text).unwrap();
                let method = request["method"].as_str().unwrap().to_string();
                let result = match method.as_str() {
                    "getEditorMutationPackages" => json!({ "packages": [] }),
                    "requestEditorPushReview" => {
                        json!({ "required": true, "reviewId": "studio-1" })
                    }
                    "getEditorPushReviewDecision" => {
                        json!({ "decided": true, "decision": "skip" })
                    }
                    _ => json!({}),
                };
                seen.lock().unwrap().push(method);
                let answer = json!({ "id": request["id"], "ok": true, "result": result });
                if socket
                    .send(Message::Text(answer.to_string().into()))
                    .is_err()
                {
                    break;
                }
            }
        });
        let state = automation::State::default();
        let (client, served) = crate::tests::support::tcp_pair();
        let mut reader = BufReader::new(client.try_clone().unwrap());
        let mut writer = client;
        thread::scope(|scope| {
            scope.spawn(|| handle_daemon_control_connection(served, &bridge, &state, 0.1));
            let mut exchange = |value: Value| -> Vec<automation::Response> {
                writeln!(writer, "{}", signed_fixture_request(&state, value)).unwrap();
                writer.flush().unwrap();
                let mut responses = Vec::new();
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    let response: automation::Response = serde_json::from_str(&line).unwrap();
                    let interim = response.is_notice();
                    responses.push(response);
                    if !interim {
                        break;
                    }
                }
                responses
            };
            let bound = exchange(json!({
                "v": 1, "id": 1, "op": automation::op::BIND,
                "p": { "root": root, "place": "10:20" }
            }));
            let bound = bound.last().unwrap();
            assert_eq!(bound.ok, 1, "{}", serde_json::to_string(bound).unwrap());
            let context = bound.r.as_ref().unwrap()["id"].as_u64().unwrap();
            let parameters = json!({
                "editor": true, "service": "Workspace", "className": "StringValue",
                "pathSegments": ["Props", "Sign"], "pathOrdinals": [],
                "scope": "property", "property": "Value", "value": "held", "srcDir": "src"
            });
            let prepared = exchange(json!({
                "v": 1, "id": 2, "op": automation::op::REVIEW_PREPARE, "cx": context,
                "p": review_prepare_parameters(automation::op::SET_PROPERTY, parameters)
            }));
            let prepared = prepared.last().unwrap();
            assert_eq!(
                prepared.ok,
                1,
                "{}",
                serde_json::to_string(prepared).unwrap()
            );
            let review_id = prepared.r.as_ref().unwrap()["reviewId"]
                .as_str()
                .unwrap()
                .to_string();
            let applied = exchange(json!({
                "v": 1, "id": 3, "op": automation::op::REVIEW_APPLY, "cx": context,
                "p": review_apply_parameters(&review_id)
            }));
            let [notice, result] = applied.as_slice() else {
                panic!(
                    "expected the hold notice and the result: {}",
                    serde_json::to_string(&applied).unwrap()
                )
            };
            assert_eq!(notice.id, 3);
            assert!(
                notice.notice_text().is_some_and(
                    |text| text.contains("held for review in Studio (id=studio-1, changes=1)")
                ),
                "{}",
                serde_json::to_string(notice).unwrap()
            );
            assert_eq!(result.ok, 1, "{}", serde_json::to_string(result).unwrap());
            assert_eq!(result.r.as_ref().unwrap()["skippedByReview"], json!(true));
            writer.shutdown(std::net::Shutdown::Both).unwrap();
        });
        assert!(
            methods
                .lock()
                .unwrap()
                .contains(&"requestEditorPushReview".to_string())
        );
        drop(bridge);
        plugin.join().unwrap();
        let _ = fs::remove_dir_all(root);
    }
}

#[cfg(test)]
mod connection_limit_tests {
    use std::io::{BufRead, BufReader};

    use super::*;

    #[test]
    fn freed_memory_goes_back_within_a_moment() {
        release_freed_memory_when_idle();
        // SAFETY: reading an option has no preconditions.
        let option = |option| unsafe { libmimalloc_sys::mi_option_get(option) };
        assert_eq!([option(5), option(15)], [1, 100]);
    }

    #[test]
    fn a_command_waits_long_enough_for_a_daemon_on_a_loaded_computer() {
        assert!(SHARED_DAEMON_START_TIMEOUT >= Duration::from_secs(15));
    }

    #[test]
    fn a_connection_over_the_limit_is_told_the_daemon_is_busy() {
        let (mut client, served) = crate::tests::support::tcp_pair();
        writeln!(client, "{}", json!({"v": 1, "id": 7, "op": 0, "p": {}})).unwrap();
        let active = AtomicUsize::new(MAX_DAEMON_CONTROL_CONNECTIONS);
        assert!(admit_control_connection(served, &active).is_none());
        assert_eq!(
            active.load(Ordering::Relaxed),
            MAX_DAEMON_CONTROL_CONNECTIONS
        );
        let mut line = String::new();
        let read = BufReader::new(&client).read_line(&mut line);
        assert!(read.is_ok(), "{read:?}");
        let response: automation::Response = serde_json::from_str(&line).expect(&line);
        assert_eq!((response.id, response.ok), (7, 0));
        let error = response.e.unwrap();
        assert_eq!((error.c.as_str(), error.rt), ("busy", 1));
        assert!(
            error.m.contains(" open connections, its limit"),
            "{}",
            error.m
        );

        let (_admitted, served) = crate::tests::support::tcp_pair();
        let active = AtomicUsize::new(MAX_DAEMON_CONTROL_CONNECTIONS - 1);
        assert!(admit_control_connection(served, &active).is_some());
        assert_eq!(
            active.load(Ordering::Relaxed),
            MAX_DAEMON_CONTROL_CONNECTIONS
        );
    }
}

#[cfg(test)]
mod named_daemon_port_tests {
    #[test]
    fn a_daemon_tells_its_ports_by_its_command_line() {
        let ports = super::ports_of_daemon;
        let named = r#""C:\Program Files\Renium\renium.exe" bd --ports 8791,8792 --wait-seconds 1 --control-port 8790 --report-port 51000"#;
        assert_eq!(ports(named), Some((8790, vec![8791, 8792])));
        assert_eq!(ports("renium bd"), Some((8780, vec![8781, 8782])));
        assert_eq!(
            ports("/opt/renium bd --control-port=9000 --ports=9001,9002"),
            Some((9000, vec![9001, 9002]))
        );
        assert_eq!(ports("renium mcp --ports 8791,8792"), None);
    }

    #[test]
    fn a_port_that_is_taken_says_who_may_have_it() {
        let held = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = held.local_addr().unwrap().port();
        let said = |error: io::Error| format!("{:#}", port_error(port, error));
        let taken = said(TcpListener::bind(("127.0.0.1", port)).unwrap_err());
        assert!(
            taken.starts_with(&format!("Port {port} is held by another program")),
            "{taken}"
        );
        let refused = said(io::ErrorKind::PermissionDenied.into());
        assert!(
            refused.starts_with(&format!("Could not listen on port {port}: ")),
            "{refused}"
        );
    }

    #[test]
    fn no_wait_helps_where_several_studios_fit() {
        let failure = |detail: Option<Value>| {
            anyhow::Error::from(automation::DaemonFailure {
                code: "ambiguous_studio".into(),
                message: "Two Studios fit".into(),
                detail,
            })
            .context("Could not bind")
        };
        assert!(fits_several(&failure(Some(
            json!({ "candidates": [1, 2] })
        ))));
        assert!(!fits_several(&failure(Some(json!({ "pid": 1 })))));
        assert!(!fits_several(&failure(None)));
    }

    use super::*;
    use std::cell::RefCell;
    use std::collections::BTreeSet;

    #[derive(Default)]
    struct Ports(RefCell<BTreeSet<u16>>);

    struct Held<'a>(&'a Ports, u16);

    impl Ports {
        fn bind(&self, port: u16) -> io::Result<Held<'_>> {
            if self.0.borrow_mut().insert(port) {
                Ok(Held(self, port))
            } else {
                Err(io::ErrorKind::AddrInUse.into())
            }
        }
    }

    impl Drop for Held<'_> {
        fn drop(&mut self) {
            self.0.0.borrow_mut().remove(&self.1);
        }
    }

    /// The blocks of commands that each start a daemon while the one before
    /// them waits for its own.
    fn starting_together(owns: &[Option<u16>], others: &[u16], ports: &Ports) -> Vec<u16> {
        let Some((own, later)) = owns.split_first() else {
            return Vec::new();
        };
        let mut on = Vec::new();
        start_on_free_block(
            *own,
            &others.iter().copied().collect(),
            |port| ports.bind(port),
            |bridge, port| {
                assert_eq!(bridge, format!("{},{}", port + 1, port + 2));
                on.push(port);
                on.extend(starting_together(later, others, ports));
                Ok(())
            },
        )
        .unwrap();
        on
    }

    fn started_on(own: Option<u16>, others: &[u16], ports: &Ports) -> u16 {
        starting_together(&[own], others, ports)[0]
    }

    #[test]
    fn simultaneous_named_starts_allocate_different_blocks() {
        let ports = Ports::default();
        let on = starting_together(&[None, None, None], &[], &ports);
        assert_eq!(on, [8790, 8800, 8810]);
        assert_eq!(started_on(None, &[], &ports), 8790);
    }

    #[test]
    fn two_commands_restart_a_named_daemon_on_its_ports() {
        let ports = Ports::default();
        let on = starting_together(&[Some(8840), Some(8840)], &[8840], &ports);
        assert_eq!(on, [8840, 8840]);
    }

    #[test]
    fn a_restarted_named_daemon_takes_its_ports_again() {
        let ports = Ports::default();
        assert_eq!(started_on(Some(8840), &[8840], &ports), 8840);
        let _held = ports.bind(8841).unwrap();
        assert_eq!(started_on(Some(8840), &[8840], &ports), 8790);
    }

    #[test]
    fn a_new_named_daemon_leaves_a_stopped_ones_ports_alone() {
        let ports = Ports::default();
        assert_eq!(started_on(None, &[8790, 8800], &ports), 8810);
    }

    #[test]
    fn a_failed_start_moves_past_the_block_someone_took() {
        let ports = Ports::default();
        let held = RefCell::new(Vec::new());
        let mut tried = Vec::new();
        start_on_free_block(
            Some(8840),
            &HashSet::new(),
            |port| ports.bind(port),
            |_, port| {
                tried.push(port);
                if tried.len() == 3 {
                    return Ok(());
                }
                held.borrow_mut().push(ports.bind(port).unwrap());
                bail!("taken")
            },
        )
        .unwrap();
        assert_eq!(tried, [8840, 8790, 8800]);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_killed_process_is_recorded_until_its_last_thread_ended() {
        extern "C" fn rest(_: *mut libc::c_void) -> *mut libc::c_void {
            // SAFETY: waits for the signal that ends the process.
            unsafe { libc::pause() };
            std::ptr::null_mut()
        }
        // SAFETY: the child starts one thread, ends its first and is killed.
        let child = unsafe {
            let child = libc::fork();
            if child == 0 {
                let mut thread = 0;
                let none = std::ptr::null_mut();
                libc::pthread_create(&raw mut thread, std::ptr::null(), rest, none);
                libc::syscall(libc::SYS_exit, 0);
            }
            child
        };
        let pid = u32::try_from(child).unwrap();
        let started = update::process_start_identity(pid).unwrap();
        let becomes = |wanted: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !wanted() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            wanted()
        };
        let first_ended = becomes(&|| !is_process_alive(pid));
        let held = is_recorded_process(pid, &started);
        // SAFETY: the child is this test's own and is reaped below.
        unsafe { libc::kill(child, libc::SIGKILL) };
        let ended = becomes(&|| !is_recorded_process(pid, &started));
        // SAFETY: as above.
        unsafe { libc::waitpid(child, std::ptr::null_mut(), 0) };
        assert_eq!((first_ended, held, ended), (true, true, true));
    }

    #[cfg(unix)]
    #[test]
    fn a_process_that_ended_runs_no_more_before_anybody_waited_for_it() {
        let mut ended = Command::new("true").spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while is_process_alive(ended.id()) {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        ended.wait().unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn what_the_processors_worked_for_a_process_is_told_in_seconds() {
        let counted = || {
            // SAFETY: the call fills the numbers it is given.
            let used = unsafe {
                let mut used = std::mem::zeroed::<libc::rusage>();
                libc::getrusage(libc::RUSAGE_SELF, &raw mut used);
                used
            };
            let length = |time: libc::timeval| {
                Duration::from_secs(time.tv_sec as u64) + Duration::from_micros(time.tv_usec as u64)
            };
            length(used.ru_utime) + length(used.ru_stime)
        };
        while counted() < Duration::from_millis(200) {
            std::hint::black_box((0..1_000_000u64).sum::<u64>());
        }
        let before = counted();
        let told = worked(std::process::id()).unwrap();
        // Linux tells it in hundredths of a second.
        let near = Duration::from_millis(50);
        let range = before.saturating_sub(near)..counted() + near;
        assert!(range.contains(&told), "{told:?} of {range:?}");
    }

    #[test]
    fn only_records_of_the_last_day_keep_ports() {
        let dir = std::env::temp_dir().join(format!("renium-ports-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let now = std::time::SystemTime::now();
        let hours = |count: u64| now - Duration::from_secs(count * 60 * 60);
        for (file, port, written) in [
            ("daemon-new.json", 8790, now),
            ("daemon-old.json", 8800, hours(25)),
            ("daemon.json", 8780, now),
            ("stopped-of078.json", 8810, now),
            ("stopped-new.8820", 0, hours(1)),
            ("stopped-new.8830", 0, hours(2)),
            ("stopped-old.8840", 0, hours(25)),
        ] {
            let record = json!({ "controlPort": port }).to_string();
            fs::write(dir.join(file), record).unwrap();
            let file = fs::File::options().write(true).open(dir.join(file));
            file.unwrap().set_modified(written).unwrap();
        }
        let ports = HashSet::from([8790, 8810, 8820, 8830]);
        for (name, last) in [("new", Some(8820)), ("of078", Some(8810)), ("old", None)] {
            assert_eq!(recent_named_daemon_ports(&dir, name), (last, ports.clone()));
        }
        assert!(!dir.join("stopped-old.8840").exists());

        for record in ["daemon-old.json", "daemon.json"] {
            retire_daemon_record(&dir.join(record)).unwrap();
            assert!(!dir.join(record).exists());
        }
        let (last, ports) = recent_named_daemon_ports(&dir, "old");
        assert_eq!((last, ports.contains(&8780)), (Some(8800), false));
    }
}
