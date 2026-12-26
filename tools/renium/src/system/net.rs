use std::io::{self, Read, Write};
use std::net::TcpStream;
use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::Duration;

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

    fn wait_for_input(&self) -> io::Result<()> {
        let patience = self.0.patience.load(Ordering::Relaxed);
        #[cfg(windows)]
        // SAFETY: the socket is open as long as `self`, and one entry is given.
        let ready = unsafe {
            use std::os::windows::io::AsRawSocket;
            use windows_sys::Win32::Networking::WinSock::{POLLRDNORM, WSAPOLLFD, WSAPoll};
            let mut socket = WSAPOLLFD {
                fd: self.as_raw_socket() as usize,
                events: POLLRDNORM,
                revents: 0,
            };
            WSAPoll(&raw mut socket, 1, patience)
        };
        #[cfg(unix)]
        // SAFETY: the socket is open as long as `self`, and one entry is given.
        let ready = unsafe {
            use std::os::fd::AsRawFd;
            let mut socket = libc::pollfd {
                fd: self.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            libc::poll(&raw mut socket, 1, patience)
        };
        match ready {
            0 => Err(io::ErrorKind::TimedOut.into()),
            1.. => Ok(()),
            _ => Err(io::Error::last_os_error()),
        }
    }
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
}
