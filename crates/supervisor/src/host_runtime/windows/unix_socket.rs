//! Unix-domain stream sockets on Windows: the listener a provider bridge
//! serves inside a launch and the stream of one connection (step 8d).
//!
//! The standard library has no `AF_UNIX` on Windows, so this is Winsock by
//! hand, and only what the bridge and its test need: bind a socket file and
//! listen, accept, connect, and blocking reads and writes. A launch needs
//! the `registryRead` capability for Winsock to start at all (error 10107
//! without it) and no network capability: the socket is a file in a
//! directory the launch may write, not an address.
use anyhow::{Context, Result};
use std::io::{self, Read, Write};
use std::sync::OnceLock;
use std::time::Duration;
use windows_sys::Win32::Networking::WinSock::{
    AF_UNIX, INVALID_SOCKET, POLLRDNORM, SD_BOTH, SOCK_STREAM, SOCKADDR, SOCKADDR_UN, SOCKET,
    WSADATA, WSAGetLastError, WSAPOLLFD, WSAPoll, WSAStartup, accept, bind, closesocket, connect,
    listen, recv, send, shutdown, socket,
};

/// How many connections may wait to be accepted.
const BACKLOG: i32 = 16;
/// The size of a Unix-domain address, as the calls want it.
const ADDRESS_BYTES: i32 = size_of::<SOCKADDR_UN>() as i32;

/// A socket closed when dropped.
#[derive(Debug)]
struct Socket(SOCKET);

impl Drop for Socket {
    fn drop(&mut self) {
        // SAFETY: the value came from a successful `socket` or `accept` and
        // is closed exactly once.
        unsafe { closesocket(self.0) };
    }
}

/// The calling thread's last Winsock error.
fn last_error() -> io::Error {
    // SAFETY: reads a per-thread value; no arguments.
    io::Error::from_raw_os_error(unsafe { WSAGetLastError() })
}

/// `Ok` when a Winsock call returned zero, its error otherwise.
fn zero(result: i32) -> io::Result<()> {
    match result {
        0 => Ok(()),
        _ => Err(last_error()),
    }
}

/// Starts Winsock once for the process and returns how that went each
/// time: in a launch without `registryRead` it is error 10107 for good.
fn started() -> io::Result<()> {
    static STARTED: OnceLock<i32> = OnceLock::new();
    let code = *STARTED.get_or_init(|| {
        // SAFETY: WSADATA is plain data that the call fills in.
        let mut data: WSADATA = unsafe { std::mem::zeroed() };
        // SAFETY: `data` is writable and lives through the call.
        unsafe { WSAStartup(0x0202, &mut data) }
    });
    match code {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

/// A new, unconnected Unix-domain stream socket.
fn open() -> io::Result<Socket> {
    started()?;
    // SAFETY: plain values; the result is checked before use.
    match unsafe { socket(i32::from(AF_UNIX), SOCK_STREAM, 0) } {
        INVALID_SOCKET => Err(last_error()),
        raw => Ok(Socket(raw)),
    }
}

/// The address of the socket file `path`, which must fit with its
/// terminator and hold no NUL.
fn address(path: &str) -> io::Result<SOCKADDR_UN> {
    let bytes = path.as_bytes();
    // SAFETY: SOCKADDR_UN is plain data; all-zero is a valid value.
    let mut address: SOCKADDR_UN = unsafe { std::mem::zeroed() };
    if bytes.len() >= address.sun_path.len() || bytes.contains(&0) {
        let why = "not a path a Unix-domain address holds";
        return Err(io::Error::new(io::ErrorKind::InvalidInput, why));
    }
    address.sun_family = AF_UNIX;
    for (slot, byte) in address.sun_path.iter_mut().zip(bytes) {
        *slot = *byte as _;
    }
    Ok(address)
}

/// A Unix-domain socket listening on a socket file.
#[derive(Debug)]
pub struct Listener {
    socket: Socket,
    path: String,
}

impl Listener {
    /// Binds the socket file `path` and listens. A file a previous process
    /// left at `path` is removed first; a bind over a file fails otherwise.
    pub fn bind(path: &str) -> Result<Self> {
        let to = address(path).context("the socket path")?;
        let socket = open().context("start Winsock and make a Unix-domain socket")?;
        let _ = std::fs::remove_file(path);
        let at = std::ptr::from_ref(&to).cast::<SOCKADDR>();
        // SAFETY: `to` is a whole `sockaddr_un` that outlives both calls.
        zero(unsafe { bind(socket.0, at, ADDRESS_BYTES) }).context("bind the socket file")?;
        // SAFETY: the socket is bound.
        zero(unsafe { listen(socket.0, BACKLOG) }).context("listen on the socket file")?;
        let path = path.to_owned();
        Ok(Self { socket, path })
    }

    /// Waits for the next connection.
    pub fn accept(&self) -> io::Result<Stream> {
        let (nobody, no_length) = (std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: null address and length ask for no peer address.
        match unsafe { accept(self.socket.0, nobody, no_length) } {
            INVALID_SOCKET => Err(last_error()),
            raw => Ok(Stream(Socket(raw))),
        }
    }
}

impl Drop for Listener {
    /// Removes the socket file, which closing the socket leaves behind.
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// One connection of a Unix-domain socket. A shared reference reads and
/// writes, so one thread can read while another writes, as Winsock allows.
#[derive(Debug)]
pub struct Stream(Socket);

impl Stream {
    /// Connects to the socket file `path`.
    pub fn connect(path: &str) -> io::Result<Self> {
        let to = address(path)?;
        let socket = open()?;
        let at = std::ptr::from_ref(&to).cast::<SOCKADDR>();
        // SAFETY: `to` is a whole `sockaddr_un` that outlives the call.
        zero(unsafe { connect(socket.0, at, ADDRESS_BYTES) })?;
        Ok(Self(socket))
    }

    /// Ends both directions: the other end reads the end of the stream.
    /// It does not end a read another thread of this process waits in, so
    /// a reader that must notice an end waits with [`Stream::readable`].
    /// The socket stays open until it is dropped.
    pub fn shut(&self) {
        // SAFETY: the socket is open; a failure means it was shut already.
        unsafe { shutdown(self.0.0, SD_BOTH) };
    }

    /// Waits up to `patience` for something to read: bytes, the other
    /// end's leaving or an error, each of which the next read reports.
    pub fn readable(&self, patience: Duration) -> io::Result<bool> {
        let (fd, events) = (self.0.0, POLLRDNORM);
        let mut polled = WSAPOLLFD {
            fd,
            events,
            revents: 0,
        };
        let millis = i32::try_from(patience.as_millis()).unwrap_or(i32::MAX);
        // SAFETY: one entry, writable, that lives through the call.
        match unsafe { WSAPoll(&mut polled, 1, millis) } {
            0 => Ok(false),
            ready if ready > 0 => Ok(true),
            _ => Err(last_error()),
        }
    }
}

/// The length of a buffer as one Winsock call takes it.
fn length(buffer: &[u8]) -> i32 {
    i32::try_from(buffer.len()).unwrap_or(i32::MAX)
}

/// A count a Winsock call returned, or its error when it is negative.
fn counted(result: i32) -> io::Result<usize> {
    usize::try_from(result).map_err(|_| last_error())
}

impl Read for &Stream {
    /// Reads once; zero bytes once the other end is done sending.
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // SAFETY: the buffer is writable for the length given.
        counted(unsafe { recv(self.0.0, buffer.as_mut_ptr(), length(buffer), 0) })
    }
}

impl Write for &Stream {
    /// Writes once and returns how many bytes were taken.
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        // SAFETY: the buffer is readable for the length given.
        counted(unsafe { send(self.0.0, buffer.as_ptr(), length(buffer), 0) })
    }

    /// Nothing is buffered here.
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A socket path in a fresh directory, and the directory that keeps it.
    fn socket_file() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("s.sock").display().to_string();
        (dir, path)
    }

    #[test]
    fn a_connection_carries_bytes_both_ways_and_ends_when_one_side_leaves() {
        let (_dir, path) = socket_file();
        let listener = Listener::bind(&path).unwrap();
        let client = Stream::connect(&path).unwrap();
        let served = listener.accept().unwrap();
        (&client).write_all(b"to the server").unwrap();
        let mut got = [0_u8; 13];
        (&served).read_exact(&mut got).unwrap();
        assert_eq!(&got, b"to the server");
        (&served).write_all(b"back").unwrap();
        drop(served);
        let mut rest = Vec::new();
        (&client).read_to_end(&mut rest).unwrap();
        assert_eq!(rest, b"back");
    }

    #[test]
    fn a_stale_socket_file_is_replaced_and_the_file_goes_with_the_listener() {
        let (_dir, path) = socket_file();
        std::fs::write(&path, b"left behind").unwrap();
        let listener = Listener::bind(&path).unwrap();
        assert!(Stream::connect(&path).is_ok());
        drop(listener);
        assert!(!std::path::Path::new(&path).exists());
        assert!(Stream::connect(&path).is_err());
    }

    #[test]
    fn a_wait_to_read_ends_at_its_patience_at_bytes_and_at_the_other_ends_leaving() {
        let (_dir, path) = socket_file();
        let listener = Listener::bind(&path).unwrap();
        let client = Stream::connect(&path).unwrap();
        let served = listener.accept().unwrap();
        let (short, long) = (Duration::from_millis(50), Duration::from_secs(10));
        assert!(!client.readable(short).unwrap());
        (&served).write_all(b"x").unwrap();
        assert!(client.readable(long).unwrap());
        assert_eq!((&client).read(&mut [0_u8; 8]).unwrap(), 1);
        assert!(!client.readable(short).unwrap());
        drop(served);
        // The end of the stream is something to read: zero bytes.
        assert!(client.readable(long).unwrap());
        assert_eq!((&client).read(&mut [0_u8; 8]).unwrap(), 0);
    }

    #[test]
    fn a_path_too_long_for_an_address_is_refused_before_any_socket() {
        let long = format!("C:\\{}", "s".repeat(120));
        let refused = Listener::bind(&long).unwrap_err();
        assert!(format!("{refused:#}").contains("the socket path"));
    }
}
