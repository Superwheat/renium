use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

#[cfg(unix)]
use libc::{POLLIN as READABLE, pollfd as Watched};
#[cfg(windows)]
use windows_sys::Win32::Networking::WinSock::{POLLRDNORM as READABLE, WSAPOLLFD as Watched};

// Share cancellation/read/write access without duplicating an OS socket. On
// Windows, duplicated sockets can be inherited by children and outlive us.
#[derive(Clone)]
pub(crate) struct SharedTcpStream(Arc<Socket>);

struct Socket {
    stream: TcpStream,
    /// How many milliseconds a read waits for data, below 0 without end.
    patience: AtomicI32,
}

impl From<TcpStream> for SharedTcpStream {
    fn from(stream: TcpStream) -> Self {
        Self(Arc::new(Socket {
            stream,
            patience: AtomicI32::new(-1),
        }))
    }
}

impl SharedTcpStream {
    /// How long a read waits for data before it fails as timed out. The socket
    /// itself gets no timeout: on Windows, a receive that ends by one can still
    /// take the data that comes at that moment out of the stream.
    pub(crate) fn set_read_timeout(&self, timeout: Option<Duration>) {
        let patience = timeout.map_or(-1, |timeout| {
            i32::try_from(timeout.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX)
        });
        self.0.patience.store(patience, Ordering::Relaxed);
    }

    fn watched(&self) -> Watched {
        #[cfg(windows)]
        let fd = std::os::windows::io::AsRawSocket::as_raw_socket(&self.0.stream) as usize;
        #[cfg(unix)]
        let fd = std::os::fd::AsRawFd::as_raw_fd(&self.0.stream);
        Watched {
            fd,
            events: READABLE,
            revents: 0,
        }
    }

    fn wait_for_input(&self) -> io::Result<()> {
        let patience = self.0.patience.load(Ordering::Relaxed);
        match poll(&mut [self.watched()], patience)? {
            0 => Err(io::ErrorKind::TimedOut.into()),
            _ => Ok(()),
        }
    }
}

/// Waits until one of the sockets, which stay open meanwhile, has something to
/// read or has ended, and tells how many do.
fn poll(sockets: &mut [Watched], patience: i32) -> io::Result<i32> {
    let count = sockets.len() as _;
    #[cfg(windows)]
    // SAFETY: `count` entries are given.
    let ready = unsafe {
        windows_sys::Win32::Networking::WinSock::WSAPoll(sockets.as_mut_ptr(), count, patience)
    };
    #[cfg(unix)]
    // SAFETY: `count` entries are given.
    let ready = unsafe { libc::poll(sockets.as_mut_ptr(), count, patience) };
    if ready < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(ready)
}

/// Which of the streams have something to read or have ended, by one question
/// to the system for all of them.
pub(crate) fn have_input<'a>(streams: impl Iterator<Item = &'a SharedTcpStream>) -> Vec<bool> {
    let mut sockets = streams.map(SharedTcpStream::watched).collect::<Vec<_>>();
    let is_known = poll(&mut sockets, 0).is_ok();
    (sockets.iter())
        .map(|socket| !is_known || socket.revents != 0)
        .collect()
}

impl Deref for SharedTcpStream {
    type Target = TcpStream;

    fn deref(&self) -> &TcpStream {
        &self.0.stream
    }
}

impl Read for SharedTcpStream {
    fn read(&mut self, bytes: &mut [u8]) -> io::Result<usize> {
        self.wait_for_input()?;
        (&self.0.stream).read(bytes)
    }
}

impl Write for SharedTcpStream {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        (&self.0.stream).write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        (&self.0.stream).flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_comes_after_a_read_timed_out_stays_in_the_stream() {
        let (mut peer, stream) = crate::tests::support::tcp_pair();
        let mut stream = SharedTcpStream::from(stream);
        stream.set_read_timeout(Some(Duration::from_millis(5)));
        let mut bytes = [0; 8];
        let error = stream.read(&mut bytes).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        assert_eq!(stream.read_timeout().unwrap(), None);
        stream.set_read_timeout(None);
        peer.write_all(b"later").unwrap();
        assert_eq!(stream.read(&mut bytes).unwrap(), 5);
        assert_eq!(&bytes[..5], b"later");
    }

    #[test]
    fn one_question_finds_the_streams_with_input_and_the_ended_ones() {
        let pairs = [(); 3].map(|()| crate::tests::support::tcp_pair());
        let [(quiet, first), (mut speaks, second), (ends, third)] = pairs;
        let streams = [first, second, third].map(SharedTcpStream::from);
        assert_eq!(have_input(streams.iter()), [false; 3]);
        speaks.write_all(b"news").unwrap();
        drop(ends);
        for stream in &streams[1..] {
            stream.set_read_timeout(Some(Duration::from_secs(5)));
            stream.wait_for_input().unwrap();
        }
        assert_eq!(have_input(streams.iter()), [false, true, true]);
        assert!(have_input([].into_iter()).is_empty());
        drop(quiet);
    }
}
