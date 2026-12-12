//! What a provider harness's bridge to the egress broker says and accepts
//! (Windows host phase 8, step 8d): the part that needs no operating system.
//!
//! A Windows launch has no network capability. Its harness is pointed at a
//! Unix-domain socket file ([`SOCKET_VARIABLE`]) for its provider requests,
//! and a bridge inside the launch
//! ([`crate::host_runtime::windows::provider_bridge`]) listens there. For
//! each connection the bridge opens a session on the launch's egress pipe,
//! sends one `CONNECT host:443` ([`request`]) for the host its own command
//! line names, and carries bytes both ways once the broker answers `200`
//! ([`answer`]). Nothing the harness sends chooses the destination, and any
//! other answer ends the connection with nothing carried. The broker still
//! decides: the bridge holds no allowlist and adds no route.
use crate::egress;
use anyhow::{Result, bail, ensure};

/// The variable the recorded Claude Code build takes its API socket from.
/// It is not in the harness's documentation: it was observed on build
/// 2.1.326 only, so it belongs to that pinned build.
pub const SOCKET_VARIABLE: &str = "ANTHROPIC_UNIX_SOCKET";
/// The provider host a bridge asks for unless its command line names one.
pub const PROVIDER_HOST: &str = "api.anthropic.com";
/// The longest socket path, in bytes: a Unix-domain address holds 108 with
/// its terminator.
pub const MAX_SOCKET_PATH: usize = 107;
/// The longest host name a request carries.
const MAX_HOST: usize = 253;

/// What the broker's answer to a bridge's request came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Answer {
    /// The tunnel is open; `early` are the destination's bytes that came
    /// with the answer and belong to the harness.
    Tunnel { early: Vec<u8> },
    /// The broker refused, with this status line. Nothing is carried.
    Refused(String),
}

/// The one request a bridge sends on a new session of the egress pipe.
/// `host` must be a plain DNS name, so nothing in it can add a second
/// request line or a port.
pub fn request(host: &str) -> Result<Vec<u8>> {
    let plain = |c: char| c.is_ascii_alphanumeric() || c == '.' || c == '-';
    ensure!(
        !host.is_empty() && host.len() <= MAX_HOST && host.chars().all(plain),
        "the provider host must be a plain DNS name"
    );
    Ok(format!("CONNECT {host}:443 HTTP/1.1\r\nHost: {host}:443\r\n\r\n").into_bytes())
}

/// The broker's answer in `bytes`, once its head is whole; `None` while
/// more must be read. Only status `200` opens the tunnel.
pub fn answer(bytes: &[u8]) -> Option<Answer> {
    let end = egress::head_end(bytes)?;
    let head = String::from_utf8_lossy(&bytes[..end]);
    let line = head.lines().next().unwrap_or_default().to_owned();
    let mut parts = line.split(' ');
    let http = parts.next().is_some_and(|v| v.starts_with("HTTP/1."));
    match http && parts.next() == Some("200") {
        true => Some(Answer::Tunnel {
            early: bytes[end..].to_vec(),
        }),
        false => Some(Answer::Refused(line)),
    }
}

/// Reads the broker's answer with `read`, which returns the bytes of one
/// read (none once the broker is gone). An answer head longer than
/// [`egress::MAX_HEAD`], or a broker that leaves before a whole head, is an
/// error: the connection is ended with nothing carried.
pub fn read_answer(mut read: impl FnMut() -> Result<Vec<u8>>) -> Result<Answer> {
    let mut bytes = Vec::new();
    loop {
        if let Some(answer) = answer(&bytes) {
            return Ok(answer);
        }
        ensure!(bytes.len() < egress::MAX_HEAD, "the answer is too long");
        let more = read()?;
        ensure!(!more.is_empty(), "the broker left before it answered");
        bytes.extend(more);
    }
}

/// Checks a socket path before anything listens on it: absolute, since the
/// harness runs in another directory than the bridge may, and short enough
/// for a Unix-domain address.
pub fn check_socket_path(path: &str) -> Result<()> {
    if !std::path::Path::new(path).is_absolute() {
        bail!("the socket path must be absolute");
    }
    ensure!(
        path.len() <= MAX_SOCKET_PATH,
        "the socket path is {} bytes; a Unix-domain address holds at most {MAX_SOCKET_PATH}",
        path.len()
    );
    ensure!(!path.contains('\0'), "the socket path holds a NUL");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A reader that hands out `chunks` one read at a time, then nothing.
    fn reads(chunks: &[&[u8]]) -> impl FnMut() -> Result<Vec<u8>> {
        let mut left: Vec<Vec<u8>> = chunks.iter().rev().map(|c| c.to_vec()).collect();
        move || Ok(left.pop().unwrap_or_default())
    }

    #[test]
    fn the_request_is_one_connect_to_port_443_of_a_plain_host() {
        let sent = String::from_utf8(request(PROVIDER_HOST).unwrap()).unwrap();
        assert_eq!(
            sent,
            "CONNECT api.anthropic.com:443 HTTP/1.1\r\nHost: api.anthropic.com:443\r\n\r\n"
        );
        // The broker's own parser reads it as that host.
        assert_eq!(
            egress::connect_target(&sent).as_deref(),
            Some(PROVIDER_HOST)
        );
    }

    #[test]
    fn a_host_that_could_carry_a_port_a_path_or_a_second_line_is_refused() {
        let long = "a".repeat(MAX_HOST + 1);
        for host in ["", "a:22", "a b", "a\r\nCONNECT b:443", "a/b", &long] {
            assert!(request(host).is_err(), "{host:?}");
        }
    }

    #[test]
    fn only_a_whole_200_answer_opens_the_tunnel_and_its_early_bytes_are_kept() {
        assert_eq!(answer(b"HTTP/1.1 200 Connection"), None);
        let mut opened = egress::ESTABLISHED.to_vec();
        opened.extend(b"hello");
        let early = b"hello".to_vec();
        assert_eq!(answer(&opened), Some(Answer::Tunnel { early }));
        let refused = Answer::Refused("HTTP/1.1 403 Forbidden".into());
        assert_eq!(answer(egress::FORBIDDEN), Some(refused));
        for other in ["HTTP/1.1 2000 x\r\n\r\n", "200 OK\r\n\r\n", "\r\n\r\n"] {
            let judged = answer(other.as_bytes());
            assert!(matches!(judged, Some(Answer::Refused(_))), "{other:?}");
        }
    }

    #[test]
    fn an_answer_is_read_across_reads_and_a_broker_that_leaves_early_is_an_error() {
        let split = read_answer(reads(&[b"HTTP/1.1 200 ", b"OK\r\n\r", b"\nab"])).unwrap();
        let early = b"ab".to_vec();
        assert_eq!(split, Answer::Tunnel { early });
        let gone = read_answer(reads(&[b"HTTP/1.1 200 OK\r\n"])).unwrap_err();
        assert!(gone.to_string().contains("left before"), "{gone}");
    }

    #[test]
    fn an_answer_head_past_the_limit_is_an_error() {
        let filler = vec![b'x'; egress::MAX_HEAD];
        let endless = read_answer(reads(&[&filler, b"more"])).unwrap_err();
        assert!(endless.to_string().contains("too long"), "{endless}");
    }

    #[test]
    fn a_socket_path_must_be_absolute_and_fit_a_unix_domain_address() {
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let fits = format!("{root}{}", "s".repeat(MAX_SOCKET_PATH - root.len()));
        check_socket_path(&fits).unwrap();
        assert!(check_socket_path(&format!("{fits}s")).is_err());
        assert!(check_socket_path("bridge.sock").is_err());
    }
}
