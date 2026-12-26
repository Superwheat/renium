use std::io::{self, BufReader, Read};
use std::net::Shutdown;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use anyhow::Result;

use super::transport::{BoundedLineRead, MAX_DAEMON_LINE_BYTES, read_bounded_line};
use crate::studio::bridge::BridgeRequestLease;
use crate::system::LockRecover;
use crate::system::net::SharedTcpStream;

struct PatientReader {
    stream: SharedTcpStream,
    state: Arc<Mutex<ConnectionState>>,
}

impl Read for PatientReader {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.stream.read(buffer) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error)
                    if error.kind() == io::ErrorKind::TimedOut
                        && self.state.lock_recover().active.is_some() => {}
                read => return read,
            }
        }
    }
}

#[derive(Default)]
struct ConnectionState {
    closed: bool,
    active: Option<Arc<BridgeRequestLease>>,
}

pub(super) enum Request {
    Line(String),
    TooLong,
}

// One blocking reader per connection also observes EOF while a request executes.
// No per-request monitor, socket peeking, or millisecond wakeup loop, and no
// second socket: a computer has only so many ports for all its commands.
pub(super) struct ControlReader {
    stream: SharedTcpStream,
    requests: mpsc::Receiver<Request>,
    state: Arc<Mutex<ConnectionState>>,
}

impl ControlReader {
    pub(super) fn start(
        stream: SharedTcpStream,
        on_cancel: impl Fn(&BridgeRequestLease) + Send + 'static,
    ) -> Result<Self> {
        let input = stream.clone();
        let (sender, requests) = mpsc::sync_channel(1);
        let state = Arc::new(Mutex::new(ConnectionState::default()));
        let reader_state = Arc::clone(&state);
        thread::Builder::new()
            .name("renium-control-reader".into())
            .spawn(move || {
                let _disconnect = crate::system::files::OnDrop::new(|| {
                    let active = {
                        let mut state = reader_state.lock_recover();
                        state.closed = true;
                        state.active.take()
                    };
                    if let Some(lease) = active
                        && lease.cancel()
                    {
                        on_cancel(&lease);
                    }
                });
                let mut reader = BufReader::new(PatientReader {
                    stream: input,
                    state: Arc::clone(&reader_state),
                });
                loop {
                    let mut line = String::new();
                    let request =
                        match read_bounded_line(&mut reader, &mut line, MAX_DAEMON_LINE_BYTES) {
                            Ok(BoundedLineRead::Eof) => break,
                            Ok(BoundedLineRead::TooLong) => Request::TooLong,
                            Ok(BoundedLineRead::Line) if line.trim().is_empty() => continue,
                            Ok(BoundedLineRead::Line) => Request::Line(line),
                            Err(_) => break,
                        };
                    // Bound read-ahead; a flooding/pipelining peer must not grow memory
                    // or prevent disconnect detection while an operation is active.
                    if sender.try_send(request).is_err() {
                        break;
                    }
                }
            })?;
        Ok(Self {
            stream,
            requests,
            state,
        })
    }

    pub(super) fn next(&self) -> Option<Request> {
        self.requests.recv().ok()
    }

    pub(super) fn activate(&self, lease: Arc<BridgeRequestLease>) -> bool {
        let mut state = self.state.lock_recover();
        if state.closed {
            return false;
        }
        state.active = Some(lease);
        true
    }

    pub(super) fn finish(&self) {
        if let Some(lease) = self.state.lock_recover().active.take() {
            lease.finish();
        }
    }
}

impl Drop for ControlReader {
    fn drop(&mut self) {
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::support::tcp_pair;
    use std::io::Write;

    #[test]
    fn disconnect_cancels_active_request_without_polling() {
        let (mut client, server) = tcp_pair();
        let reader = ControlReader::start(server.into(), |_| {
            panic!("pending lease has no Studio operation to cancel")
        })
        .unwrap();
        client.write_all(b"request\n").unwrap();
        assert!(matches!(reader.next(), Some(Request::Line(_))));
        let lease = Arc::new(BridgeRequestLease::new("reader-test".into()));
        assert!(reader.activate(Arc::clone(&lease)));
        drop(client);
        assert!(reader.next().is_none());
        assert!(lease.is_cancelled());
        assert!(!reader.activate(Arc::new(BridgeRequestLease::new("late".into()))));

        let (mut client, server) = tcp_pair();
        drop(ControlReader::start(server.into(), |_| {}).unwrap());
        assert_eq!(client.read(&mut [0]).unwrap(), 0, "the peer sees the end");
    }
}
