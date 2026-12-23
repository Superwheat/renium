use std::io::{self, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde_json::json;

use super::op;
use super::presence::DEFAULT_WAIT_SECONDS;
use crate::app::timing::current_millis;
use crate::daemon::daemon_control_endpoints;
use crate::daemon::transport::{
    BoundedLineRead, DAEMON_CONTROL_CONNECT_TIMEOUT, DAEMON_CONTROL_IDLE_TIMEOUT,
    DAEMON_CONTROL_RESPONSE_TIMEOUT, MAX_DAEMON_LINE_BYTES, read_bounded_line,
};
use crate::studio::automation::MAX_RUN_SECONDS;

fn transport_failure(id: u64, error: anyhow::Error) -> super::Response {
    super::Response::failure(
        id,
        Instant::now(),
        super::Failure::new("bridge_off", format!("{error:#}"), true, "bind"),
    )
}

pub(crate) fn send_request(request: &super::Request) -> Result<super::Response> {
    if let Some(response) = try_send_request(request)? {
        return Ok(response);
    }
    if request.op == op::BIND {
        crate::daemon::ensure_shared_daemon("8781,8782", 1.0)?;
    }
    try_send_request(request)?.context("Renium daemon is not running")
}

pub(crate) fn try_send_request(request: &super::Request) -> Result<Option<super::Response>> {
    let Some(stream) = connect_daemon() else {
        return Ok(None);
    };
    send_on_stream(&stream, request).map(Some)
}

fn connect_daemon() -> Option<TcpStream> {
    daemon_control_endpoints().into_iter().find_map(|address| {
        TcpStream::connect_timeout(&address, DAEMON_CONTROL_CONNECT_TIMEOUT).ok()
    })
}

fn send_on_stream(stream: &TcpStream, request: &super::Request) -> Result<super::Response> {
    let timeout = match request.op {
        op::PERFORMANCE_MONITOR
            if matches!(request.p["action"].as_str(), Some("micro" | "micro-stop")) =>
        {
            Duration::from_secs(30)
        }
        op::STUDIOS if request.p["killOrphans"] == true => Duration::from_secs(60),
        op::CAP | op::BIND | op::STUDIOS | op::PROPERTY_ACCESS | op::PERFORMANCE_MONITOR => {
            Duration::from_secs(5)
        }
        op::STUDIO_STATUS => status_response_limit(
            request.p["bridgeWaitSeconds"]
                .as_f64()
                .unwrap_or(DEFAULT_WAIT_SECONDS),
        ),
        op::LUAU | op::WAIT | op::GOTO => run_response_limit(&request.p),
        _ => DAEMON_CONTROL_RESPONSE_TIMEOUT,
    };
    send_on_stream_with_timeout(stream, request, timeout)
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
fn the_client_outwaits_the_longest_run() {
    let limit = run_response_limit(&json!({ "timeout": MAX_RUN_SECONDS }));
    assert!(limit > Duration::from_secs_f64(MAX_RUN_SECONDS));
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
                bail!("Renium daemon closed the connection before responding")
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
        if response.is_notice() {
            if let Some(text) = response.notice_text().filter(|text| shows_notice(text)) {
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
    let stream = TcpStream::connect_timeout(&address, DAEMON_CONTROL_CONNECT_TIMEOUT).ok()?;
    let response = send_on_stream_with_timeout(&stream, &capability_request(), timeout).ok()?;
    (response.ok == 1).then(|| response.r.unwrap_or_default())
}

fn daemon_active_operations(timeout: Duration) -> Option<Vec<serde_json::Value>> {
    let stream = connect_daemon()?;
    let response = send_on_stream_with_timeout(&stream, &capability_request(), timeout).ok()?;
    response.r?.get("active")?.as_array().cloned()
}

/// Whether a daemon request failed because its response deadline passed.
pub(crate) fn is_response_timeout(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            )
        })
    })
}

/// The error for a command the daemon did not answer within `waited`, naming
/// what the daemon reports it is serving.
pub(crate) fn daemon_busy_error(command: &str, waited: Duration) -> anyhow::Error {
    anyhow::anyhow!(daemon_busy_message(
        command,
        waited,
        daemon_active_operations(Duration::from_secs(2)).as_deref()
    ))
}

fn daemon_busy_message(
    command: &str,
    waited: Duration,
    active: Option<&[serde_json::Value]>,
) -> String {
    let serving = active
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| {
            Some(format!(
                "{} ({}s)",
                entry["op"].as_str()?,
                entry["seconds"].as_u64().unwrap_or_default()
            ))
        })
        .collect::<Vec<_>>();
    let state = match active {
        None => "it is not answering requests".to_string(),
        Some(_) if serving.is_empty() => {
            "it is busy and did not say which operation it is serving".to_string()
        }
        Some(_) => format!("it is busy serving {}", serving.join(", ")),
    };
    format!(
        "The Renium daemon did not answer `{command}` within {}s; {state}. Studio operations run one at a time: wait for the running one to finish and retry; `rbx dm status` shows whether the daemon responds and `rbx report` collects a bug report",
        waited.as_secs()
    )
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
        send_on_stream(&stream, request)
    };
    forward().unwrap_or_else(|error| transport_failure(request.id, error))
}

pub(crate) fn run_stdio_proxy(bridge_ports: String, bridge_wait_seconds: f64) -> Result<()> {
    super::stdio_proxy::run(io::stdin().lock(), io::stdout(), |request, control| {
        forward_proxy_request(request, control, &bridge_ports, bridge_wait_seconds)
    })
}
