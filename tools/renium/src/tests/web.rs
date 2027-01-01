//! Stands in for Roblox, GitHub and everybody else on the web. What this test
//! program asks of a name there reaches the test that holds a `Web`, without
//! encryption, and nothing leaves the computer.
use std::io::{self, BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream, ToSocketAddrs as _};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::JoinHandle;

use serde_json::Value;

use crate::system::LockRecover as _;

static TURN: Mutex<()> = Mutex::new(());
static OPEN_AT: Mutex<Option<SocketAddr>> = Mutex::new(None);

/// A request as it arrived.
#[derive(Clone, Debug)]
pub(crate) struct Asked {
    pub(crate) method: String,
    /// The name and what follows it, such as `apis.roblox.com/v1/games?id=1`.
    pub(crate) address: String,
    headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Asked {
    /// The method and the address, such as `GET apis.roblox.com/v1/games`.
    pub(crate) fn line(&self) -> String {
        format!("{} {}", self.method, self.address)
    }

    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        let mut headers = self.headers.iter();
        let found = headers.find(|(known, _)| known.eq_ignore_ascii_case(name));
        found.map(|(_, value)| value.as_str())
    }

    pub(crate) fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or_default()
    }

    pub(crate) fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// Each part of a form: its name, file name, type and content.
    pub(crate) fn parts(&self) -> Vec<[String; 4]> {
        let kind = self.header("content-type").unwrap_or("");
        let Some((_, boundary)) = kind.split_once("multipart/form-data; boundary=") else {
            return Vec::new();
        };
        let text = self.text();
        let boundary = format!("--{boundary}");
        let parts = text.split(boundary.as_str());
        let parts = parts.filter_map(|part| part.strip_prefix("\r\n")?.split_once("\r\n\r\n"));
        parts
            .map(|(head, content)| {
                let after = |begin: &str, end: char| {
                    let found = head.split_once(begin);
                    found.map_or("", |(_, rest)| rest.split(end).next().unwrap())
                };
                [
                    after(" name=\"", '"'),
                    after("filename=\"", '"'),
                    after("Content-Type: ", '\r'),
                    content.strip_suffix("\r\n").unwrap(),
                ]
                .map(str::to_string)
            })
            .collect()
    }

    /// The headers that do not come with every request.
    pub(crate) fn own_headers(&self) -> impl Iterator<Item = (&str, &str)> {
        let headers = self.headers.iter();
        let headers = headers.map(|(name, value)| (name.as_str(), value.as_str()));
        headers.filter(|(name, _)| {
            let name = name.to_ascii_lowercase();
            !["host", "user-agent", "accept", "accept-encoding"].contains(&name.as_str())
                && !["content-length", "content-type"].contains(&name.as_str())
        })
    }

    fn read(stream: &TcpStream) -> io::Result<Self> {
        let mut reader = BufReader::new(stream);
        let mut first = String::new();
        reader.read_line(&mut first)?;
        let mut words = first.split_whitespace();
        let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
        let mut headers = Vec::new();
        loop {
            let mut line = String::new();
            reader.read_line(&mut line)?;
            let Some((name, value)) = line.trim_end().split_once(':') else {
                break;
            };
            headers.push((name.to_string(), value.trim().to_string()));
        }
        let mut asked = Self {
            method: method.to_string(),
            address: String::new(),
            headers,
            body: Vec::new(),
        };
        asked.address = format!("{}{path}", asked.header("host").unwrap_or(""));
        let length = asked.header("content-length");
        asked.body = vec![0; length.map_or(0, |length| length.parse().unwrap())];
        reader.read_exact(&mut asked.body)?;
        Ok(asked)
    }
}

/// What is said to a request.
pub(crate) struct Answer {
    status: u16,
    headers: String,
    body: Vec<u8>,
}

impl Answer {
    pub(crate) fn with(mut self, name: &str, value: &str) -> Self {
        self.headers += &format!("{name}: {value}\r\n");
        self
    }
}

impl From<(u16, Value)> for Answer {
    fn from((status, body): (u16, Value)) -> Self {
        let headers = "content-type: application/json\r\n".to_string();
        let body = body.to_string().into_bytes();
        Self {
            status,
            headers,
            body,
        }
    }
}

impl From<Value> for Answer {
    fn from(body: Value) -> Self {
        (200, body).into()
    }
}

impl From<&[u8]> for Answer {
    fn from(body: &[u8]) -> Self {
        Self {
            status: 200,
            headers: String::new(),
            body: body.to_vec(),
        }
    }
}

pub(crate) struct Web {
    asked: Arc<Mutex<Vec<Asked>>>,
    address: SocketAddr,
    over: Arc<AtomicBool>,
    serves: Option<JoinHandle<()>>,
    _turn: MutexGuard<'static, ()>,
}

impl Web {
    /// The web as `answer` has it, one request after the other, until it goes.
    /// A request without an answer gets a 404.
    pub(crate) fn saying(answer: impl FnMut(&Asked) -> Option<Answer> + Send + 'static) -> Self {
        let turn = TURN.lock_recover();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let asked = Arc::default();
        let over = Arc::new(AtomicBool::new(false));
        let (heard, ended) = (Arc::clone(&asked), Arc::clone(&over));
        let serves = std::thread::spawn(move || serve(&listener, &heard, &ended, answer));
        *OPEN_AT.lock_recover() = Some(address);
        Self {
            asked,
            address,
            over,
            serves: Some(serves),
            _turn: turn,
        }
    }

    /// The requests since the last look.
    pub(crate) fn asked(&self) -> Vec<Asked> {
        std::mem::take(&mut *self.asked.lock_recover())
    }

    /// `asked`, each as its `line`.
    pub(crate) fn lines(&self) -> Vec<String> {
        self.asked().iter().map(Asked::line).collect()
    }
}

impl Drop for Web {
    fn drop(&mut self) {
        *OPEN_AT.lock_recover() = None;
        self.over.store(true, Ordering::Relaxed);
        let _ = TcpStream::connect(self.address);
        let ended = self.serves.take().unwrap().join();
        if !std::thread::panicking() {
            ended.unwrap();
        }
    }
}

fn serve(
    listener: &TcpListener,
    heard: &Mutex<Vec<Asked>>,
    over: &AtomicBool,
    mut answer: impl FnMut(&Asked) -> Option<Answer>,
) {
    for stream in listener.incoming() {
        if over.load(Ordering::Relaxed) {
            return;
        }
        let mut stream = stream.unwrap();
        let Ok(asked) = Asked::read(&stream) else {
            continue;
        };
        let nothing = || (404, serde_json::json!({ "message": "nothing is here" })).into();
        let said = answer(&asked).unwrap_or_else(nothing);
        heard.lock_recover().push(asked);
        let head = format!(
            "HTTP/1.1 {} Said\r\n{}content-length: {}\r\nconnection: close\r\n\r\n",
            said.status,
            said.headers,
            said.body.len()
        );
        let _ = stream.write_all(&[head.as_bytes(), &said.body].concat());
    }
}

#[derive(Debug)]
struct Unencrypted;

impl ureq::TlsConnector for Unencrypted {
    fn connect(
        &self,
        _name: &str,
        stream: Box<dyn ureq::ReadWrite>,
    ) -> Result<Box<dyn ureq::ReadWrite>, ureq::Error> {
        Ok(stream)
    }
}

/// Has the requests of `web` go to the `Web` of a test, except those to this
/// computer.
pub(crate) fn instead_of(web: ureq::AgentBuilder) -> ureq::AgentBuilder {
    let resolve = |name: &str| {
        if name.parse::<SocketAddr>().is_ok() || name.starts_with("localhost:") {
            return Ok(name.to_socket_addrs()?.collect());
        }
        let open = OPEN_AT.lock_recover().map(|address| vec![address]);
        open.ok_or_else(|| io::Error::other(format!("A test asked {name}, and holds no Web")))
    };
    web.resolver(resolve).tls_connector(Arc::new(Unencrypted))
}

#[test]
fn no_test_reaches_the_web() {
    let _turn = TURN.lock_recover();
    let refused = crate::cloud::agent().get("https://www.roblox.com/").call();
    let told = refused.unwrap_err().to_string();
    assert!(told.contains("A test asked www.roblox.com:443"), "{told}");
}
