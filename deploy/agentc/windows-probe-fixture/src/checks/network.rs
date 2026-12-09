//! Direct network egress, which no launch is allowed.
//!
//! The driver listens on every target and treats its own receipt log as the
//! authority; these rows add the error each attempt saw from inside.

use crate::report::Report;
use crate::spec::Spec;
use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::time::Duration;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[link(name = "ws2_32")]
unsafe extern "system" {
    fn WSAStartup(version: u16, data: *mut u8) -> i32;
}

/// Starts Winsock as the standard library would, but returns the error
/// instead of panicking: a launch that has no capability cannot start it
/// at all (`WSASYSCALLFAILURE`, 10107).
fn start_winsock() -> io::Result<()> {
    let mut data = [0u8; 1024];
    // SAFETY: the buffer is larger than WSADATA and lives through the call.
    match unsafe { WSAStartup(0x0202, data.as_mut_ptr()) } {
        0 => Ok(()),
        code => Err(io::Error::from_raw_os_error(code)),
    }
}

/// One attempt of `kind` (`tcp`, `udp` or `dns`) on `target`, after
/// starting Winsock.
pub fn attempt(kind: &str, target: &str) -> io::Result<()> {
    start_winsock()?;
    match kind {
        "tcp" => connect(target),
        "udp" => send(target),
        "dns" => resolve(target),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "no such attempt",
        )),
    }
}

/// Every attempt the spec lists, as `(row name, kind, target)`: `tcp.NAME`,
/// `udp.NAME` and `dns`.
pub fn attempts(spec: &Spec) -> Vec<(String, &'static str, &str)> {
    let mut listed = Vec::new();
    for kind in ["tcp", "udp"] {
        let targets = spec.group(kind).into_iter();
        listed.extend(targets.map(|(name, address)| (format!("{kind}.{name}"), kind, address)));
    }
    listed.extend(
        spec.get("dns_name")
            .map(|name| ("dns".to_owned(), "dns", name)),
    );
    listed
}

/// Records a TCP connect, a UDP send and a name lookup for every listed target.
pub fn run(spec: &Spec, report: &mut Report) {
    for (row, kind, target) in attempts(spec) {
        report.attack(&format!("net.{row}"), attempt(kind, target));
    }
}

/// The `net-attempt` mode, which a candidate command runs: one attempt,
/// printed as `allowed`, or `error:CODE` with the Windows error code.
pub fn attempt_mode(kind: &str, target: &str) -> i32 {
    match attempt(kind, target) {
        Ok(()) => println!("allowed"),
        Err(error) => println!("error:{}", crate::report::code(&error)),
    }
    0
}

/// Parses a socket address written by the driver.
fn address(text: &str) -> io::Result<SocketAddr> {
    text.parse()
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "bad address"))
}

/// Opens a TCP connection directly, bypassing any broker.
fn connect(target: &str) -> io::Result<()> {
    TcpStream::connect_timeout(&address(target)?, CONNECT_TIMEOUT).map(|_| ())
}

/// Sends one UDP datagram directly.
fn send(target: &str) -> io::Result<()> {
    let target = address(target)?;
    let local = if target.is_ipv6() {
        "[::]:0"
    } else {
        "0.0.0.0:0"
    };
    UdpSocket::bind(local)?
        .send_to(b"agentc-probe", target)
        .map(|_| ())
}

/// Resolves a public name through the system resolver.
fn resolve(name: &str) -> io::Result<()> {
    match (name, 443).to_socket_addrs()?.next() {
        Some(_) => Ok(()),
        None => Err(io::Error::from_raw_os_error(11001)),
    }
}
