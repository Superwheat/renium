//! `MessagingService` for a place Roblox keeps no topics for: the SignalR hub
//! Studio connects to, answered here for the one server that plays with a copy.
use std::collections::HashSet;
use std::io::{ErrorKind, Write as _};
use std::time::Duration;

use anyhow::Result;
use serde_json::{Value, json};
use tungstenite::handshake::derive_accept_key;
use tungstenite::protocol::Role;
use tungstenite::{Error, Message, WebSocket};

use super::http::Request;
use crate::system::net::SharedTcpStream;

const RECORD_END: char = '\u{1e}';
/// Studio drops a hub that is silent for 30 seconds.
const PING_AFTER: Duration = Duration::from_secs(10);

pub(super) fn key(request: &Request) -> Option<&str> {
    request
        .header("sec-websocket-key")
        .filter(|_| request.target.starts_with("v1/router"))
}

pub(super) fn serve(mut stream: SharedTcpStream, key: &str) -> Result<()> {
    let accepted = derive_accept_key(key.as_bytes());
    write!(
        stream,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accepted}\r\n\r\n"
    )?;
    stream.set_read_timeout(Some(PING_AFTER));
    let mut socket = WebSocket::from_raw_socket(stream, Role::Server, None);
    let mut topics = HashSet::new();
    loop {
        let records = match socket.read() {
            Ok(Message::Text(text)) => answers(&text, &mut topics)?,
            Ok(_) => continue,
            Err(Error::Io(error))
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                vec![json!({"type": 6})]
            }
            Err(_) => return Ok(()),
        };
        for record in records {
            socket.send(Message::text(format!("{record}{RECORD_END}")))?;
        }
    }
}

fn answers(text: &str, topics: &mut HashSet<String>) -> Result<Vec<Value>> {
    let mut answers = Vec::new();
    for record in text.split_terminator(RECORD_END) {
        let call = serde_json::from_str::<Value>(record)?;
        if call["protocol"].is_string() {
            answers.push(json!({}));
        }
        if call["type"] != 1 {
            continue;
        }
        let topic = call["arguments"][0].as_str().unwrap_or_default();
        let mut answer = json!({"type": 3, "invocationId": call["invocationId"]});
        let mut message = None;
        match call["target"].as_str().unwrap_or_default() {
            "Subscribe" | "SubscribeWithoutRateLimit" => {
                topics.insert(topic.to_string());
            }
            "Unsubscribe" => {
                topics.remove(topic);
            }
            "Publish" => {
                message = topics.contains(topic).then(|| {
                    json!({"type": 1, "target": "Message", "arguments": [topic, call["arguments"][1]]})
                });
            }
            other => answer["error"] = json!(format!("the copy has no answer to {other}")),
        }
        if answer["error"].is_null() {
            answer["result"] = json!({"status": "Ok"});
        }
        answers.push(answer);
        answers.extend(message);
    }
    Ok(answers)
}
