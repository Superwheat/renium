use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

const MAX_HEAD: u64 = 256 * 1024;
const MAX_BODY: u64 = 64 * 1024 * 1024;

#[derive(Debug, Default)]
pub(super) struct Request {
    pub(super) method: String,
    pub(super) target: String,
    pub(super) headers: HashMap<String, String>,
    pub(super) body: Vec<u8>,
}

impl Request {
    pub(super) fn read(stream: &TcpStream) -> Result<Self> {
        let mut reader = BufReader::new(stream);
        let mut head = (&mut reader).take(MAX_HEAD);
        let mut line = String::new();
        let mut next = || -> Result<String> {
            line.clear();
            head.read_line(&mut line)?;
            ensure!(line.ends_with('\n'), "The request ended early");
            Ok(line.trim_end().to_string())
        };
        let first = next()?;
        let mut words = first.split(' ');
        let (Some(method), Some(target)) = (words.next(), words.next()) else {
            bail!("The request has no address");
        };
        let mut request = Self {
            method: method.to_string(),
            target: target
                .strip_prefix('/')
                .context("The request address is not a path")?
                .to_string(),
            ..Self::default()
        };
        loop {
            let line = next()?;
            if line.is_empty() {
                break;
            }
            let (name, value) = line
                .split_once(':')
                .context("The request has a broken header")?;
            request
                .headers
                .insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
        ensure!(
            !request.headers.contains_key("transfer-encoding"),
            "The request body has no length"
        );
        let length = request
            .header("content-length")
            .map_or(Ok(0), str::parse::<u64>)?;
        ensure!(length <= MAX_BODY, "The request body is too large");
        if length > 0 && request.header("expect").is_some() {
            let mut stream = stream;
            stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
        }
        request.body.resize(usize::try_from(length)?, 0);
        reader.read_exact(&mut request.body)?;
        match request.header("content-encoding") {
            None | Some("identity") => {}
            Some("gzip") => {
                let mut plain = Vec::new();
                flate2::read::GzDecoder::new(request.body.as_slice())
                    .take(MAX_BODY)
                    .read_to_end(&mut plain)?;
                request.body = plain;
            }
            Some(other) => bail!("The request body is encoded as {other}"),
        }
        Ok(request)
    }

    pub(super) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(name)
            .map(String::as_str)
            .filter(|value| !value.is_empty())
    }
}

#[derive(Debug)]
pub(super) struct Answer {
    pub(super) status: u16,
    pub(super) headers: Vec<(&'static str, String)>,
    pub(super) body: Vec<u8>,
}

impl Answer {
    pub(super) fn empty() -> Self {
        Self {
            status: 204,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    pub(super) fn json(status: u16, value: &Value) -> Self {
        Self {
            status,
            headers: vec![("Content-Type", "application/json".into())],
            body: value.to_string().into_bytes(),
        }
    }

    pub(super) fn error(status: u16, message: &str) -> Self {
        let message = format!("Separate saves: {message}");
        Self::json(
            status,
            &json!({"code": 0, "message": message, "correlationId": "", "errors": [{"code": 0, "message": message}]}),
        )
    }

    pub(super) fn redirect(url: String) -> Self {
        Self {
            status: 307,
            headers: vec![("Location", url)],
            body: Vec::new(),
        }
    }

    pub(super) fn write(&self, mut stream: &TcpStream) -> Result<()> {
        let mut head = format!(
            "HTTP/1.1 {} Renium\r\nConnection: close\r\nCache-Control: no-store\r\n",
            self.status
        );
        for (name, value) in &self.headers {
            ensure!(
                !value.contains(['\r', '\n']),
                "The answer has a broken {name} header"
            );
            head.push_str(&format!("{name}: {value}\r\n"));
        }
        if self.status != 204 {
            head.push_str(&format!("Content-Length: {}\r\n", self.body.len()));
        }
        head.push_str("\r\n");
        stream.write_all(&[head.as_bytes(), &self.body].concat())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    fn received(parts: &[&[u8]]) -> Result<Request> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let mut client = TcpStream::connect(listener.local_addr()?)?;
        let (stream, _) = listener.accept()?;
        for part in parts {
            client.write_all(part)?;
        }
        client.shutdown(std::net::Shutdown::Write)?;
        Request::read(&stream)
    }

    #[test]
    fn plain_and_compressed_bodies_arrive_whole() -> Result<()> {
        let mut packed = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        packed.write_all(b"{\"Coins\":5}")?;
        let packed = packed.finish()?;
        let head = format!(
            "POST /secret/a?b=c%20d HTTP/1.1\r\nIf-Match: \"1\"\r\nContent-Encoding: gzip\r\nContent-Length: {}\r\n\r\n",
            packed.len()
        );
        let request = received(&[head.as_bytes(), &packed])?;
        assert_eq!(request.method, "POST");
        assert_eq!(request.target, "secret/a?b=c%20d");
        assert_eq!(request.header("if-match"), Some("\"1\""));
        assert_eq!(request.body, b"{\"Coins\":5}");
        let plain = received(&[b"POST /x HTTP/1.1\r\nContent-Length: 2\r\n\r\n12"])?;
        assert_eq!(plain.body, b"12");
        Ok(())
    }

    #[test]
    fn cut_off_and_unknown_bodies_are_refused() {
        for request in [
            "POST /x HTTP/1.1\r\nContent-Length: 5\r\n\r\n12",
            "POST /x HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n",
            "POST /x HTTP/1.1\r\nContent-Encoding: br\r\nContent-Length: 1\r\n\r\n1",
            "GET /x HTTP/1.1\r\nHost: a",
        ] {
            assert!(received(&[request.as_bytes()]).is_err(), "{request}");
        }
    }
}
