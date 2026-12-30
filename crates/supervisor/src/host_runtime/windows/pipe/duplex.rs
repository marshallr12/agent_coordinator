//! The client's end of a launch's broker pipe as a byte stream both ways
//! (step 8d).
//!
//! The broker's other clients send a request and then read an answer, in
//! turn. A tunnel does both at once, and Windows runs the operations on a
//! pipe handle opened for synchronous use one after another: a write would
//! wait behind the other direction's pending read. So this end is opened
//! for overlapped use and each direction has an event of its own, as the
//! server's side has ([`super::Session::split`]).
use super::{Event, Got, Port};
use crate::host_runtime::windows::sys::Handle;
use crate::service::pipe_policy::CLIENT_ACCESS;
use anyhow::{Context, Result, ensure};
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::IntoRawHandle;
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, SECURITY_IDENTIFICATION};

/// The start of every local pipe's path.
const LOCAL_PIPES: &str = r"\\.\pipe\";
/// How often an open that found every instance taken tries again.
const RETRY: Duration = Duration::from_millis(100);

/// A client's connection to a pipe, for reading and writing at once.
pub struct Duplex {
    port: Port,
    reads: Event,
    writes: Event,
}

/// The reading direction of a [`Duplex`].
pub struct Receiving<'d> {
    port: &'d Port,
    event: &'d Event,
}

/// The writing direction of a [`Duplex`].
pub struct Sending<'d> {
    port: &'d Port,
    event: &'d Event,
}

/// Whether `path` names a pipe of this machine and nothing else: the form
/// the runner gives a launch, never a remote pipe or a file.
pub fn local_pipe(path: &str) -> bool {
    let name = path.strip_prefix(LOCAL_PIPES).unwrap_or_default();
    !name.is_empty() && !name.contains(['\\', '/'])
}

/// Opens `path` with a broker client's rights for overlapped use. The
/// server may identify this process on the connection and may not act as it.
fn open(path: &str) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .access_mode(CLIENT_ACCESS)
        .custom_flags(FILE_FLAG_OVERLAPPED)
        .security_qos_flags(SECURITY_IDENTIFICATION);
    options.open(path)
}

impl Duplex {
    /// Connects to the pipe at `path` (`\\.\pipe\<name>`), waiting up to
    /// `busy` while every instance of it is taken.
    pub fn open(path: &str, busy: Duration) -> Result<Self> {
        ensure!(local_pipe(path), "not the path of a local pipe");
        let deadline = Instant::now() + busy;
        let pipe = loop {
            match open(path) {
                Err(error) if taken(&error) && Instant::now() < deadline => {
                    std::thread::sleep(RETRY);
                }
                opened => break opened.context("open the pipe")?,
            }
        };
        Self::over(pipe)
    }

    /// The stream over an opened pipe, which this takes ownership of.
    fn over(pipe: File) -> Result<Self> {
        let handle = Handle::owned(pipe.into_raw_handle().cast(), "open the pipe")?;
        let port = Port { handle, wake: None };
        let (reads, writes) = (Event::new()?, Event::new()?);
        Ok(Self {
            port,
            reads,
            writes,
        })
    }

    /// The two directions, so that one thread reads while another writes.
    /// Each is exclusive: its event serves one operation at a time.
    pub fn halves(&mut self) -> (Receiving<'_>, Sending<'_>) {
        let (port, reads, writes) = (&self.port, &self.reads, &self.writes);
        let receiving = Receiving { port, event: reads };
        let sending = Sending {
            port,
            event: writes,
        };
        (receiving, sending)
    }
}

/// Whether an open failed only because every instance of the pipe is taken.
fn taken(error: &std::io::Error) -> bool {
    error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32)
}

impl Receiving<'_> {
    /// Reads once into `buffer`, waiting up to `patience`.
    pub fn read(&mut self, buffer: &mut [u8], patience: Duration) -> Result<Got> {
        self.port.read_into(self.event, buffer, (true, patience))
    }
}

impl Sending<'_> {
    /// Writes all of `bytes`, or fails once the server has left them unread
    /// for `patience` or is gone.
    pub fn write_all(&mut self, bytes: &[u8], patience: Duration) -> Result<()> {
        let written = self.port.write_all(self.event, bytes, (false, patience));
        written.context("write to the pipe")
    }
}

#[cfg(test)]
mod tests {
    use super::super::{Pipe, Received};
    use super::*;
    use crate::host_runtime::windows::token;
    use crate::service::pipe_policy::pipe_path;

    const SECOND: Duration = Duration::from_secs(1);

    /// A one-instance pipe this account may connect to, and its path.
    fn pipe() -> (Pipe, String) {
        let name = format!("agentc-test-duplex-{}", uuid::Uuid::new_v4().simple());
        let me = token::current_user_sid().unwrap();
        let pipe = Pipe::create(&name, &me, &me, None).unwrap();
        (pipe, pipe_path(&name).unwrap())
    }

    /// Reads from `from` until `wanted` bytes came.
    fn read_whole(from: &mut Receiving<'_>, wanted: usize) -> Vec<u8> {
        let (mut all, mut buffer) = (Vec::new(), vec![0_u8; 8192]);
        while all.len() < wanted {
            match from.read(&mut buffer, 10 * SECOND).unwrap() {
                Got::Bytes(count) => all.extend(&buffer[..count]),
                other => panic!("{other:?} after {} bytes", all.len()),
            }
        }
        all
    }

    #[test]
    fn only_the_path_of_a_local_pipe_is_opened() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f").display().to_string();
        std::fs::write(&file, b"x").unwrap();
        for path in [&file, r"\\server\pipe\x", r"\\.\pipe\", r"\\.\pipe\a\b"] {
            let refused = Duplex::open(path, Duration::ZERO).err().unwrap();
            assert!(refused.to_string().contains("local pipe"), "{path}");
        }
    }

    #[test]
    fn a_pipe_with_every_instance_taken_is_waited_for_and_then_refused() {
        let (_pipe, path) = pipe();
        let _held = Duplex::open(&path, Duration::ZERO).unwrap();
        let started = Instant::now();
        assert!(Duplex::open(&path, 3 * RETRY).is_err());
        assert!(started.elapsed() >= 3 * RETRY);
    }

    #[test]
    fn a_write_larger_than_the_pipes_buffer_passes_while_a_read_is_outstanding() {
        let (mut pipe, path) = pipe();
        let payload: Vec<u8> = (0..300_000_u32).map(|i| (i % 251) as u8).collect();
        let mut client = Duplex::open(&path, SECOND).unwrap();
        let serving = std::thread::spawn(move || echo(&mut pipe));
        let (mut from, mut to) = client.halves();
        let echoed = std::thread::scope(|scope| {
            // The client's read is outstanding before anything is written
            // and stays so while its write of more than a buffer goes on.
            let reading = scope.spawn(|| read_whole(&mut from, payload.len()));
            to.write_all(&payload, 10 * SECOND).unwrap();
            reading.join().unwrap()
        });
        assert_eq!(echoed, payload);
        drop(client);
        assert_eq!(serving.join().unwrap(), payload.len());
    }

    /// Serves one client of `pipe`: sends back what it sends until it
    /// leaves. Returns how many bytes went back. It must not leave first:
    /// Windows discards what a client has not read when its server
    /// disconnects.
    fn echo(pipe: &mut Pipe) -> usize {
        let super::super::Accepted::Client(mut session) = pipe.accept(10 * SECOND).unwrap() else {
            panic!("no client was admitted");
        };
        let mut sent = 0;
        while let Received::Data(data) = session.read(8192, 10 * SECOND).unwrap() {
            session.write_all(&data).unwrap();
            sent += data.len();
        }
        sent
    }

    #[test]
    fn a_read_says_when_nothing_came_and_when_the_server_left() {
        let (mut pipe, path) = pipe();
        let mut client = Duplex::open(&path, SECOND).unwrap();
        let (mut from, mut to) = client.halves();
        to.write_all(b"hello", SECOND).unwrap();
        let mut buffer = [0_u8; 16];
        let idle = from.read(&mut buffer, Duration::from_millis(50)).unwrap();
        assert_eq!(idle, Got::Idle);
        let session = pipe.accept(10 * SECOND).unwrap();
        drop(session);
        assert_eq!(from.read(&mut buffer, SECOND).unwrap(), Got::Closed);
    }
}
