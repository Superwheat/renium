use std::io::{self, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::json;

use super::op;
use super::presence::DEFAULT_WAIT_SECONDS;
use crate::app::timing::current_millis;
use crate::daemon::daemon_control_endpoints;
use crate::daemon::renewal::TAKES_TO_END;
use crate::daemon::transport::{
    BoundedLineRead, DAEMON_CONTROL_CONNECT_TIMEOUT, DAEMON_CONTROL_IDLE_TIMEOUT,
    DAEMON_CONTROL_RESPONSE_TIMEOUT, MAX_DAEMON_LINE_BYTES, connect_here, read_bounded_line,
};
use crate::studio::automation::MAX_RUN_SECONDS;

/// How often a request is asked again that a daemon left undone as it ended.
pub(crate) const ASKS: usize = 3;

fn transport_failure(id: u64, error: anyhow::Error) -> super::Response {
    super::Response::failure(
        id,
        Instant::now(),
        super::Failure::new("bridge_off", format!("{error:#}"), true, "bind"),
    )
}

pub(crate) fn try_send_request(request: &super::Request) -> Result<Option<super::Response>> {
    let Some(stream) = connect_daemon() else {
        return Ok(None);
    };
    send_on_stream(&stream, request).map(Some)
}

fn connect_daemon() -> Option<TcpStream> {
    daemon_control_endpoints()
        .into_iter()
        .find_map(|address| connect_here(&address, DAEMON_CONTROL_CONNECT_TIMEOUT).ok())
}

fn send_on_stream(stream: &TcpStream, request: &super::Request) -> Result<super::Response> {
    let limit = response_limit(request);
    let mut response = send_on_stream_with_timeout(stream, request, limit)?;
    let started = Instant::now();
    while response.handed_over() && started.elapsed() < TAKES_TO_END {
        std::thread::sleep(Duration::from_millis(20));
        let Some(next) = connect_daemon() else {
            break;
        };
        match send_on_stream_with_timeout(&next, request, limit) {
            Ok(next) => response = next,
            // No other daemon knows its context, so nothing was done.
            Err(_) if request.cx.is_some() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(response)
}

fn response_limit(request: &super::Request) -> Duration {
    match request.op {
        // Studio takes long over a heap report or MicroProfiler dump of a large game.
        op::PERFORMANCE_MONITOR => Duration::from_secs(60),
        op::STUDIOS if request.p["killOrphans"] == true => Duration::from_secs(60),
        op::STUDIOS => status_response_limit(request.p["waitSeconds"].as_f64().unwrap_or(1.0)),
        op::CAP => Duration::from_secs(5),
        // It reads and notes files, which can take seconds on a busy computer.
        op::BIND => Duration::from_secs(30),
        op::STUDIO_STATUS => status_response_limit(
            request.p["bridgeWaitSeconds"]
                .as_f64()
                .unwrap_or(DEFAULT_WAIT_SECONDS),
        ),
        op::LUAU | op::WAIT | op::GOTO => run_response_limit(&request.p),
        _ => DAEMON_CONTROL_RESPONSE_TIMEOUT,
    }
}

/// The longest `-w SECONDS` waits for a Studio to connect: a large place
/// opened cold takes minutes.
pub(crate) const MAX_BRIDGE_WAIT_SECONDS: f64 = 600.0;

// A run, a wait and a walk each end at their own limit and say so, so the
// client stops waiting once that limit, the Studio connection wait and a
// queueing margin have passed instead of at the generic half-hour cap.
const RUN_QUEUE_MARGIN: Duration = Duration::from_secs(25);

fn run_response_limit(parameters: &serde_json::Value) -> Duration {
    let timeout = parameters["timeout"]
        .as_f64()
        .unwrap_or(60.0)
        .clamp(0.1, MAX_RUN_SECONDS);
    let bridge_wait = parameters["bridgeWaitSeconds"]
        .as_f64()
        .unwrap_or(DEFAULT_WAIT_SECONDS)
        .clamp(1.0, MAX_BRIDGE_WAIT_SECONDS);
    Duration::from_secs_f64(timeout + bridge_wait) + RUN_QUEUE_MARGIN
}

#[test]
fn the_client_outwaits_the_longest_run_and_the_wait_for_a_studio() {
    let limit = run_response_limit(&json!({ "timeout": MAX_RUN_SECONDS }));
    assert!(limit > Duration::from_secs_f64(MAX_RUN_SECONDS));
    let studios = serde_json::from_value(
        json!({ "v": 1, "id": 1, "op": op::STUDIOS, "p": { "waitSeconds": 8 } }),
    );
    assert!(response_limit(&studios.unwrap()) > Duration::from_secs(8));
    let access = json!({ "v": 1, "id": 1, "op": op::PROPERTY_ACCESS, "p": { "action": "call" } });
    let access = serde_json::from_value(access).unwrap();
    assert!(response_limit(&access) > crate::studio::native::field_batch::NATIVE_LIMIT);
}

// Status waits for a Studio that is still launching for up to the Studio
// connection wait, then reads its state, so its answer can take that long.
const STATUS_RESPONSE_MARGIN: Duration = Duration::from_secs(4);

pub(crate) fn status_response_limit(bridge_wait_seconds: f64) -> Duration {
    Duration::try_from_secs_f64(bridge_wait_seconds.clamp(1.0, MAX_BRIDGE_WAIT_SECONDS))
        .unwrap_or(Duration::from_secs(8))
        + STATUS_RESPONSE_MARGIN
}

pub(crate) struct DeadlineReader<'a> {
    pub(crate) stream: &'a TcpStream,
    pub(crate) deadline: Instant,
}

impl Read for DeadlineReader<'_> {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "daemon response deadline elapsed",
            ));
        }
        self.stream.set_read_timeout(Some(remaining))?;
        self.stream.read(bytes)
    }
}

fn send_on_stream_with_timeout(
    mut stream: &TcpStream,
    request: &super::Request,
    timeout: Duration,
) -> Result<super::Response> {
    let deadline = Instant::now() + timeout;
    let encoded = super::authorization::encode_request(request, stream.peer_addr()?.port())?;
    stream.set_write_timeout(Some(timeout.min(DAEMON_CONTROL_IDLE_TIMEOUT)))?;
    writeln!(stream, "{}", encoded)?;
    stream.flush()?;
    let mut reader = BufReader::new(DeadlineReader { stream, deadline });
    loop {
        let mut line = String::new();
        match read_bounded_line(&mut reader, &mut line, MAX_DAEMON_LINE_BYTES).with_context(
            || {
                format!(
                    "Waiting for daemon response to operation {} ({}s limit)",
                    request.op,
                    timeout.as_secs_f64()
                )
            },
        )? {
            BoundedLineRead::Line => {}
            BoundedLineRead::Eof => {
                return Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "Renium daemon closed the connection before responding",
                )
                .into());
            }
            BoundedLineRead::TooLong => {
                bail!(
                    "The answer is over the {} MB one command can return. Ask for less at a time: a count, fewer fields or a part of the list",
                    MAX_DAEMON_LINE_BYTES / (1024 * 1024)
                )
            }
        }
        let response: super::Response =
            serde_json::from_str(line.trim()).context("Invalid Renium daemon response")?;
        // A notice tells the caller what the request waits for (a Studio
        // review); the answer follows on its own line.
        if response.is_notice() && response.is_last_notice() {
            if let Some(text) = response.notice_text() {
                crate::daemon::say_last(text);
            }
            if response.is_failing() {
                crate::daemon::fail_last();
            }
            continue;
        }
        if response.is_notice() {
            if let Some(text) = response
                .notice_text()
                .filter(|text| shows_notice(text) && crate::app::context::first_told(text))
            {
                eprintln!("{text}");
                let _ = io::stderr().flush();
            }
            continue;
        }
        print_update_notice(&response);
        return Ok(response);
    }
}

fn shows_notice(text: &str) -> bool {
    text != super::PLACE_NOT_SAVED || crate::app::output::compact_text_output()
}

#[test]
fn only_text_output_says_that_the_place_is_not_saved() {
    use crate::app::output::{CaptureMode, capture_output};
    for (mode, text) in [(CaptureMode::Text, true), (CaptureMode::Json, false)] {
        let (result, ..) = capture_output(mode, || {
            assert_eq!(shows_notice(super::PLACE_NOT_SAVED), text);
            assert!(shows_notice("[renium] held for review"));
            Ok(())
        });
        result.unwrap();
    }
}

fn print_update_notice(response: &super::Response) {
    let Some(version) = response.u.as_deref() else {
        return;
    };
    crate::app::update::report_update_notice(version);
}

pub(crate) fn shared_daemon_available() -> bool {
    crate::daemon::daemon_control_endpoints()
        .into_iter()
        .any(|address| daemon_endpoint_available(address, Duration::from_millis(500)))
}

fn capability_request() -> super::Request {
    super::Request {
        v: super::PROTOCOL_VERSION,
        id: current_millis().min(u128::from(u64::MAX)) as u64,
        op: op::CAP,
        cx: None,
        p: json!({}),
    }
}

pub(crate) fn daemon_endpoint_available(address: SocketAddr, timeout: Duration) -> bool {
    daemon_activity(address, timeout).is_some()
}

pub(crate) fn daemon_activity(address: SocketAddr, timeout: Duration) -> Option<serde_json::Value> {
    ask_at(address, &capability_request(), timeout)
}

/// Has the daemon at `address` end if it serves no work, or tells which. None
/// from one that does not answer or is too old to know.
pub(crate) fn end_when_served(address: SocketAddr) -> Option<serde_json::Value> {
    let request = super::Request {
        op: op::UPDATE_STUDIOS,
        p: json!({ "localAction": crate::app::update::END_WHEN_SERVED }),
        ..capability_request()
    };
    ask_at(address, &request, Duration::from_secs(5))
}

fn ask_at(
    address: SocketAddr,
    request: &super::Request,
    timeout: Duration,
) -> Option<serde_json::Value> {
    let stream = connect_here(&address, DAEMON_CONTROL_CONNECT_TIMEOUT).ok()?;
    let response = send_on_stream_with_timeout(&stream, request, timeout).ok()?;
    (response.ok == 1).then(|| response.r.unwrap_or_default())
}

fn running_daemon() -> Option<serde_json::Value> {
    let limit = Duration::from_secs(2);
    send_on_stream_with_timeout(&connect_daemon()?, &capability_request(), limit)
        .ok()?
        .r
}

fn failed_with(error: &anyhow::Error, kinds: &[io::ErrorKind]) -> bool {
    error.chain().any(|cause| {
        let error = cause.downcast_ref::<io::Error>();
        error.is_some_and(|error| kinds.contains(&error.kind()))
    })
}

/// Whether the daemon ended before it answered.
pub(crate) fn was_cut_off(error: &anyhow::Error) -> bool {
    failed_with(
        error,
        &[
            io::ErrorKind::UnexpectedEof,
            io::ErrorKind::ConnectionReset,
            io::ErrorKind::ConnectionAborted,
            io::ErrorKind::BrokenPipe,
        ],
    )
}

/// What a command is told when the daemon left its request unanswered: what
/// it serves, or that it ended and cut the work off. Any other error stays.
pub(crate) fn unanswered(operation: u16, waited: Duration, error: anyhow::Error) -> anyhow::Error {
    if failed_with(
        &error,
        &[io::ErrorKind::TimedOut, io::ErrorKind::WouldBlock],
    ) {
        return daemon_busy_error(
            waited,
            super::opcode_by_id(operation).map_or("", |it| it.name),
        );
    }
    if was_cut_off(&error) {
        // One that started since is another one, and the one that was asked ended.
        let runs = running_daemon()
            .and_then(|daemon| daemon["uptimeSeconds"].as_f64())
            .is_some_and(|uptime| uptime > waited.as_secs_f64());
        return anyhow::anyhow!(cut_off_message(operation, runs));
    }
    error
}

fn cut_off_message(operation: u16, runs: bool) -> String {
    let name = super::opcode_by_id(operation).map_or("", |operation| operation.name);
    let command = crate::cli::command_of(name);
    let again = match crate::cli::queue::usual_kind(&command).reads() {
        true => "Run it again",
        false => "That was cut off and may be half done: check what it did, then run it again",
    };
    match runs {
        true => format!(
            "The Renium daemon runs, but the connection to it broke before `rbx {command}` was done. {again}. If that repeats, `rbx report` collects a bug report"
        ),
        false => format!(
            "The Renium daemon was stopped or crashed before `rbx {command}` was done. {again}. If nobody stopped it, `rbx report` collects the crash log"
        ),
    }
}

/// The error for a command the daemon did not answer within `waited`, naming
/// what the daemon reports it is serving beside the command's own `operation`.
pub(crate) fn daemon_busy_error(waited: Duration, operation: &str) -> anyhow::Error {
    let daemon = running_daemon();
    let active = daemon
        .as_ref()
        .and_then(|daemon| daemon["active"].as_array());
    let overload = crate::studio::bridge::overload();
    anyhow::anyhow!(daemon_busy_message(
        waited,
        active.map(|active| others(active, operation, waited)),
        overload
    ))
}

/// The `active` requests without the one that has `waited` itself.
fn others(
    active: &[serde_json::Value],
    operation: &str,
    waited: Duration,
) -> Vec<serde_json::Value> {
    let mut others = active.to_vec();
    let own = (others.iter().enumerate())
        .filter(|(_, entry)| entry["op"] == operation)
        .min_by_key(|(_, entry)| {
            (entry["seconds"].as_u64().unwrap_or_default()).abs_diff(waited.as_secs())
        })
        .map(|(at, _)| at);
    if let Some(own) = own {
        others.remove(own);
    }
    others
}

fn daemon_busy_message(
    waited: Duration,
    active: Option<Vec<serde_json::Value>>,
    overload: Option<String>,
) -> String {
    let state = match (active.as_deref().map(serving), overload) {
        (Some(serving), _) if !serving.is_empty() => format!(
            "It is busy with {serving}: run the command again when that is done, which `rbx dm status` shows"
        ),
        (_, Some(overload)) => format!("{overload}. Run the command again when it has less to do"),
        (None, None) => "It answers nothing else either: `rbx dm stop --force` ends it, and the next command starts a new one".to_string(),
        (Some(_), None) => {
            "It serves nothing else, so run the command again; if that repeats, `rbx report` collects a bug report".to_string()
        }
    };
    format!(
        "The Renium daemon has not answered for {} s. {state}",
        waited.as_secs()
    )
}

/// The requests a daemon says it serves, as a sentence names them.
pub(crate) fn serving(active: &[serde_json::Value]) -> String {
    let mut serving = Vec::new();
    for entry in active {
        let Some(operation) = entry["op"].as_str() else {
            continue;
        };
        let command = crate::cli::command_of(operation);
        let seconds = entry["seconds"].as_u64().unwrap_or_default();
        serving.push(format!("`{command}` ({seconds} s)"));
    }
    serving.dedup();
    serving.join(", ")
}

#[test]
fn an_unanswered_command_is_told_what_became_of_the_daemon() {
    for runs in [false, true] {
        for (operation, command, changes) in [
            (op::LUAU, "`rbx l`", true),
            (op::STUDIO_STATUS, "`rbx status`", false),
        ] {
            let told = cut_off_message(operation, runs);
            assert!(told.contains(command), "{told}");
            assert_eq!(told.contains("half done"), changes, "{told}");
            assert_eq!(told.contains("stopped or crashed"), !runs, "{told}");
        }
    }
    let other = anyhow::Error::from(io::Error::from(io::ErrorKind::NotFound)).context("Other");
    let waited = Duration::from_secs(5);
    assert_eq!(unanswered(op::LUAU, waited, other).to_string(), "Other");
    let busy = json!([{ "op": "luau", "seconds": 9 }, { "op": "luau", "seconds": 5 }]);
    for (active, expected) in [
        (None, "`rbx dm stop --force`"),
        (Some(json!([])), "It serves nothing else"),
        (Some(busy), "for 5 s. It is busy with `l` (9 s): run"),
    ] {
        let active = active.map(|active| others(active.as_array().unwrap(), "luau", waited));
        let told = daemon_busy_message(waited, active, None);
        assert!(told.contains(expected), "{told}");
    }
    assert_eq!(
        daemon_busy_message(waited, None, Some("Overloaded".to_owned())),
        "The Renium daemon has not answered for 5 s. Overloaded. Run the command again when it has less to do"
    );
}

/// What the daemon serves and says beside an answer reaches the command.
#[test]
fn a_daemon_tells_what_it_serves_and_what_fails_the_command() {
    use std::io::BufRead as _;

    if !crate::tests::support::runs_for_a_new_user(
        "automation::client::a_daemon_tells_what_it_serves_and_what_fails_the_command",
    ) {
        return;
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let here = listener.local_addr().unwrap();
    // SAFETY: the test has this process to itself, and no other thread runs yet.
    unsafe { std::env::set_var("RENIUM_DAEMON", here.to_string()) };
    super::authorization::Authority::initialize(here.port()).unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = BufReader::new(stream.unwrap());
            let mut line = String::new();
            stream.read_line(&mut line).unwrap();
            let asked: serde_json::Value = serde_json::from_str(&line).unwrap();
            let success = |result| super::Response::success(1, Instant::now(), result);
            let said = match asked["op"] == op::CAP {
                true => vec![success(json!({
                    "active": [{ "op": "push", "seconds": 40 }], "uptimeSeconds": 100,
                }))],
                false => vec![
                    super::Response::failing(1, "Two were left out"),
                    success(json!("done")),
                ],
            };
            for said in said {
                writeln!(stream.get_mut(), "{}", json!(said)).unwrap();
            }
        }
    });
    let told = |waited, kind: io::ErrorKind| {
        unanswered(
            op::LUAU,
            Duration::from_secs(waited),
            io::Error::from(kind).into(),
        )
        .to_string()
    };
    let busy = told(5, io::ErrorKind::TimedOut);
    assert!(busy.contains("It is busy with `ps` (40 s)"), "{busy}");
    for (waited, became) in [
        (5, "The Renium daemon runs, but"),
        (200, "stopped or crashed"),
    ] {
        let cut = told(waited, io::ErrorKind::UnexpectedEof);
        assert!(cut.contains(became), "{cut}");
    }
    let asked = json!({ "v": 1, "id": 1, "op": op::STUDIO_STATUS, "p": {} });
    let asked = serde_json::from_value(asked).unwrap();
    let answer = try_send_request(&asked).unwrap().unwrap();
    assert_eq!(answer.r, Some(json!("done")));
    assert!(crate::daemon::tell_last().is_err());
    let forwarded = forward_proxy_request(&asked, &Default::default(), "", 0.0);
    assert_eq!(forwarded.r, Some(json!("done")));
    let lost = transport_failure(7, anyhow::anyhow!("gone"));
    let error = lost.e.unwrap();
    assert_eq!((lost.id, &*error.c, error.rt), (7, "bridge_off", 1));
}

fn forward_proxy_request(
    request: &super::Request,
    control: &super::stdio_proxy::RequestControl,
    bridge_ports: &str,
    bridge_wait_seconds: f64,
) -> super::Response {
    let forward = || {
        let stream = match connect_daemon() {
            Some(stream) => stream,
            None => {
                crate::daemon::ensure_shared_daemon(bridge_ports, bridge_wait_seconds)?;
                connect_daemon().context("Renium daemon did not become available")?
            }
        };
        let stream = crate::system::net::SharedTcpStream::from(stream);
        control.attach(&stream)?;
        let request = super::Request {
            v: request.v,
            id: request.id,
            op: request.op,
            cx: request.cx,
            p: crate::daemon::request_with_notices(request.p.clone()),
        };
        send_on_stream(&stream, &request)
    };
    let mut answer = forward();
    for _ in 0..ASKS {
        if !answer.as_ref().is_ok_and(super::Response::handed_over) {
            break;
        }
        answer = forward();
    }
    answer.unwrap_or_else(|error| transport_failure(request.id, error))
}

pub(crate) fn run_stdio_proxy(bridge_ports: String, bridge_wait_seconds: f64) -> Result<()> {
    super::stdio_proxy::run(io::stdin().lock(), io::stdout(), |request, control| {
        forward_proxy_request(request, control, &bridge_ports, bridge_wait_seconds)
    })
}
