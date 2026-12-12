//! Whether a launch can serve and reach a Unix-domain socket of its own
//! (step 8d).
//!
//! A provider harness can be told to send its requests to a socket path
//! instead of the network. A launch has no network capability, so a bridge
//! inside it would have to listen on such a socket: an `AF_UNIX` stream
//! socket named by a file in a directory the launch may write. The
//! `unix-socket` mode binds one at the path it is given, listens, connects
//! to it from the same process and passes a few bytes each way. Each step
//! is a `name=value` row on standard output, `ok` or `error:CODE` with the
//! Winsock error. The mode judges nothing: its reader compares launches.

use std::ffi::c_void;
use std::io;

/// The address family of a Unix-domain socket.
const AF_UNIX: i32 = 1;
/// A connection-oriented socket.
const SOCK_STREAM: i32 = 1;
/// What `socket` and `accept` return when they fail.
const INVALID_SOCKET: usize = usize::MAX;
/// The longest path a Unix-domain address holds, with its terminator.
const PATH_BYTES: usize = 108;
/// The bytes each side sends the other.
const GREETING: &[u8] = b"agentc-unix";

/// A Unix-domain socket address, as `sockaddr_un`.
#[repr(C)]
struct Address {
    family: u16,
    path: [u8; PATH_BYTES],
}

#[link(name = "ws2_32")]
unsafe extern "system" {
    fn WSAStartup(version: u16, data: *mut u8) -> i32;
    fn WSAGetLastError() -> i32;
    fn socket(family: i32, kind: i32, protocol: i32) -> usize;
    fn bind(socket: usize, address: *const Address, length: i32) -> i32;
    fn listen(socket: usize, backlog: i32) -> i32;
    fn connect(socket: usize, address: *const Address, length: i32) -> i32;
    fn accept(socket: usize, address: *mut c_void, length: *mut i32) -> usize;
    fn send(socket: usize, bytes: *const u8, length: i32, flags: i32) -> i32;
    fn recv(socket: usize, bytes: *mut u8, length: i32, flags: i32) -> i32;
    fn closesocket(socket: usize) -> i32;
}

/// A socket closed when dropped.
struct Socket(usize);

impl Drop for Socket {
    fn drop(&mut self) {
        // SAFETY: the value came from a successful `socket` or `accept`.
        unsafe { closesocket(self.0) };
    }
}

/// The last Winsock error of this thread.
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

/// Starts Winsock, returning the error a launch without `registryRead`
/// gets (10107) instead of panicking as the standard library would.
fn start_winsock() -> io::Result<()> {
    let mut data = [0u8; 1024];
    // SAFETY: the buffer is larger than WSADATA and lives through the call.
    match unsafe { WSAStartup(0x0202, data.as_mut_ptr()) } {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

/// A new Unix-domain stream socket.
fn open() -> io::Result<Socket> {
    // SAFETY: plain values; the result is checked before use.
    match unsafe { socket(AF_UNIX, SOCK_STREAM, 0) } {
        INVALID_SOCKET => Err(last_error()),
        raw => Ok(Socket(raw)),
    }
}

/// The address of the socket file `path`, which must fit with its terminator.
fn address(path: &str) -> io::Result<Address> {
    let bytes = path.as_bytes();
    if bytes.len() >= PATH_BYTES {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "path too long"));
    }
    let mut address = Address {
        family: AF_UNIX as u16,
        path: [0; PATH_BYTES],
    };
    address.path[..bytes.len()].copy_from_slice(bytes);
    Ok(address)
}

/// The size of an address, as the calls want it.
const ADDRESS_BYTES: i32 = size_of::<Address>() as i32;

/// Binds a new socket to `to`.
fn bound(to: &Address) -> io::Result<Socket> {
    let listener = open()?;
    // SAFETY: the address is a whole `sockaddr_un` that outlives the call.
    zero(unsafe { bind(listener.0, to, ADDRESS_BYTES) })?;
    Ok(listener)
}

/// Connects a new socket to `to`.
fn connected(to: &Address) -> io::Result<Socket> {
    let client = open()?;
    // SAFETY: as in `bound`.
    zero(unsafe { connect(client.0, to, ADDRESS_BYTES) })?;
    Ok(client)
}

/// Takes the connection waiting on `listener`.
fn accepted(listener: &Socket) -> io::Result<Socket> {
    // SAFETY: null address and length ask for no peer address.
    match unsafe { accept(listener.0, std::ptr::null_mut(), std::ptr::null_mut()) } {
        INVALID_SOCKET => Err(last_error()),
        raw => Ok(Socket(raw)),
    }
}

/// Sends the greeting from `from` and reads it whole at `to`.
fn passes(from: &Socket, to: &Socket) -> io::Result<()> {
    let length = GREETING.len() as i32;
    // SAFETY: the greeting is readable for its length.
    if unsafe { send(from.0, GREETING.as_ptr(), length, 0) } != length {
        return Err(last_error());
    }
    let mut got = [0u8; 32];
    // SAFETY: the buffer is writable for its length.
    let read = unsafe { recv(to.0, got.as_mut_ptr(), got.len() as i32, 0) };
    match read == length && &got[..GREETING.len()] == GREETING {
        true => Ok(()),
        false => Err(last_error()),
    }
}

/// One step as a row value.
fn row(name: &str, result: &io::Result<()>) {
    match result {
        Ok(()) => println!("unix.{name}=ok"),
        Err(error) => println!("unix.{name}=error:{}", crate::report::code(error)),
    }
}

/// Prints a row for `step` and hands its value on; `None` ends the rows.
fn step<T>(name: &str, result: io::Result<T>) -> Option<T> {
    match result {
        Ok(value) => {
            row(name, &Ok(()));
            Some(value)
        }
        Err(error) => {
            row(name, &Err(error));
            None
        }
    }
}

/// Every row in order, stopping at the first step that fails.
fn rows(path: &str) -> Option<()> {
    step("winsock", start_winsock())?;
    let to = step("address", address(path))?;
    let listener = step("bind", bound(&to))?;
    // SAFETY: the socket is bound; a small backlog holds the one client.
    step("listen", zero(unsafe { listen(listener.0, 4) }))?;
    let client = step("connect", connected(&to))?;
    let served = step("accept", accepted(&listener))?;
    step("to_server", passes(&client, &served))?;
    step("to_client", passes(&served, &client))
}

/// Connects to the socket file `path`, which somebody else serves, and
/// closes the connection at once: whether a context reaches a bridge's
/// socket is the connection, and nothing is sent.
pub fn connect_existing(path: &str) -> io::Result<()> {
    start_winsock()?;
    connected(&address(path)?).map(|_| ())
}

/// The `unix-socket` mode: prints the rows for the socket file `path`,
/// removes the file and returns 0, since the rows are the result.
pub fn diagnose(path: &str) -> i32 {
    rows(path);
    let _ = std::fs::remove_file(path);
    0
}
