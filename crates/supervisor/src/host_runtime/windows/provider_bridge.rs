//! The provider bridge inside a launch (step 8d): how a harness with no
//! network capability reaches its provider through the egress broker.
//!
//! The bridge is the launch's first process. It listens on a Unix-domain
//! socket file in the launch's own directory, starts the harness with
//! [`SOCKET_VARIABLE`] naming that file, and returns the harness's exit
//! status. For each connection the harness makes it opens a session of its
//! own on the launch's egress pipe ([`PIPE_VARIABLE`]), sends the one
//! request [`crate::provider_bridge::request`] builds for the host on its
//! command line, and carries bytes both ways once the broker answers `200`.
//! The bytes are the harness's TLS session with the provider: the bridge
//! reads none of them and logs none of them.
//!
//! It fails closed. Without a pipe, with a path that is not a local pipe's,
//! with a socket path that does not fit, or when it cannot listen, the
//! harness is never started and the status is [`REFUSED_STATUS`]. A request
//! the broker refuses, or a broker that is gone, ends that connection with
//! nothing carried. The bridge adds no route of its own: it runs with the
//! launch's token and can open only what the launch could.
//!
//! The broker's pipe has a fixed number of instances per launch
//! ([`super::broker::INSTANCES`]), so that many connections are carried at
//! once and a further one waits for a free instance, up to [`Bridge::wait`].
use super::pipe::{Duplex, Got, Receiving, Sending, local_pipe};
use super::unix_socket::{Listener, Stream};
use crate::egress;
use crate::provider_bridge::{Answer, SOCKET_VARIABLE, check_socket_path, read_answer, request};
use anyhow::{Context, Result, bail, ensure};
use std::ffi::OsString;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

pub use super::egress_broker::PIPE_VARIABLE;

/// The status of a bridge that refused to start its command.
pub const REFUSED_STATUS: u32 = 126;
/// How long a connection waits for a free instance of the pipe by default.
pub const BUSY_WAIT: Duration = Duration::from_secs(60);
/// How long the broker may take to answer a request: it resolves the name
/// and tries each address before it does.
const ANSWER_PATIENCE: Duration = Duration::from_secs(60);
/// How long the broker may leave bytes of the harness unread before the
/// connection is given up.
const WRITE_PATIENCE: Duration = Duration::from_secs(300);
/// How long one wait for the broker's bytes lasts before the connection
/// looks whether its other direction ended.
const TICK: Duration = Duration::from_millis(250);
/// The most bytes one step of a connection carries.
const CHUNK: usize = 16 * 1024;

/// What a launch's planner fixed for its bridge.
#[derive(Debug, Clone)]
pub struct Bridge {
    /// The socket file the harness is pointed at.
    pub socket: String,
    /// The launch's egress pipe, as the runner named it.
    pub pipe: String,
    /// The provider host every connection is carried to.
    pub host: String,
    /// How long a connection waits for a free instance of the pipe.
    pub wait: Duration,
    /// The file the command reads as its standard input: a harness's
    /// prompt, which is too long for a command line and is written after
    /// the launch was planned. Without one the command has the bridge's.
    pub stdin: Option<PathBuf>,
    /// The directory the command runs in, made if it is not there: a
    /// harness's clone, inside the launch's working directory, which only
    /// the launch itself may write. Without one the command runs where
    /// the bridge does.
    pub directory: Option<PathBuf>,
}

/// What every connection of one bridge needs: where to ask and what for.
struct Route {
    pipe: String,
    host: String,
    request: Vec<u8>,
    wait: Duration,
}

/// Runs `command` behind the bridge and returns its exit status. A bridge
/// that cannot start says why and returns [`REFUSED_STATUS`]; the command
/// has not run then.
pub fn run(bridge: &Bridge, command: &[OsString]) -> u32 {
    match serve(bridge, command) {
        Ok(status) => status,
        Err(error) => {
            eprintln!("agentc-supervisor: provider bridge: refused: {error:#}");
            REFUSED_STATUS
        }
    }
}

/// Checks everything, listens, then runs the command to its end. The
/// accepting thread ends with the process.
fn serve(bridge: &Bridge, command: &[OsString]) -> Result<u32> {
    let route = Arc::new(Route::checked(bridge)?);
    let (program, arguments) = command.split_first().context("no command was given")?;
    check_socket_path(&bridge.socket)?;
    let listener = Listener::bind(&bridge.socket)?;
    make_temp();
    std::thread::spawn(move || accept_all(&listener, &route));
    let status = child_status(bridge, program, arguments);
    let _ = std::fs::remove_file(&bridge.socket);
    status
}

/// Makes this process's temporary directory if it is not there. Windows
/// points `TEMP` of a process in an AppContainer at a directory below its
/// package's folder, whatever the launch was given, and makes none of it;
/// the harness needs it, and only something inside the launch knows it.
/// A failure is left for the harness to report.
fn make_temp() {
    let _ = std::fs::create_dir_all(std::env::temp_dir());
}

/// Runs the command with the socket's path in its environment, the
/// bridge's standard input file or this process's own, and this process's
/// other standard streams, to its end.
fn child_status(bridge: &Bridge, program: &OsString, arguments: &[OsString]) -> Result<u32> {
    let mut command = std::process::Command::new(program);
    command.args(arguments).env(SOCKET_VARIABLE, &bridge.socket);
    if let Some(directory) = &bridge.directory {
        std::fs::create_dir_all(directory).context("make the command's directory")?;
        command.current_dir(directory);
    }
    if let Some(file) = &bridge.stdin {
        let input = std::fs::File::open(file).context("open the standard input file")?;
        command.stdin(input);
    }
    let status = command.status().context("start the command")?;
    // Windows statuses are unsigned; a process always has one.
    Ok(status.code().map_or(1, |code| code as u32))
}

/// Carries every connection the listener gets, each on a thread of its
/// own. A listener that fails stops serving: the harness then reaches
/// nothing, which is the safe way for it to fail.
fn accept_all(listener: &Listener, route: &Arc<Route>) {
    loop {
        match listener.accept() {
            Ok(stream) => {
                let route = Arc::clone(route);
                std::thread::spawn(move || route.carry(&stream));
            }
            Err(error) => {
                eprintln!("agentc-supervisor: provider bridge: stopped listening: {error}");
                return;
            }
        }
    }
}

impl Route {
    /// The route of `bridge`, refused unless the launch was given the path
    /// of a local pipe and the host is a plain name.
    fn checked(bridge: &Bridge) -> Result<Self> {
        ensure!(
            local_pipe(&bridge.pipe),
            "{PIPE_VARIABLE} does not name a local pipe: the launch was given no egress"
        );
        Ok(Self {
            pipe: bridge.pipe.clone(),
            host: bridge.host.clone(),
            request: request(&bridge.host)?,
            wait: bridge.wait,
        })
    }

    /// Carries one connection to its end, says why if it failed, and ends
    /// the harness's side of it.
    fn carry(&self, stream: &Stream) {
        if let Err(error) = self.tunnel(stream) {
            eprintln!("agentc-supervisor: provider bridge: {error:#}");
        }
        stream.shut();
    }

    /// Opens a session on the egress pipe, asks for the tunnel and, once
    /// the broker opened it, carries bytes both ways.
    fn tunnel(&self, stream: &Stream) -> Result<()> {
        let mut pipe = Duplex::open(&self.pipe, self.wait).context("the egress pipe")?;
        let (mut from, mut to) = pipe.halves();
        to.write_all(&self.request, ANSWER_PATIENCE)?;
        let deadline = Instant::now() + ANSWER_PATIENCE;
        let early = match read_answer(|| answer_bytes(&mut from, deadline))? {
            Answer::Tunnel { early } => early,
            Answer::Refused(line) => bail!("the egress broker refused {}: {line}", self.host),
        };
        let mut harness = stream;
        harness.write_all(&early).context("the harness left")?;
        splice(stream, from, to)
    }
}

/// The broker's next bytes while its answer is awaited, none once it is
/// gone; an error at `deadline`.
fn answer_bytes(from: &mut Receiving<'_>, deadline: Instant) -> Result<Vec<u8>> {
    let mut buffer = vec![0_u8; egress::MAX_HEAD];
    loop {
        match from.read(&mut buffer, TICK)? {
            Got::Bytes(count) => return Ok(buffer[..count].to_vec()),
            Got::Closed => return Ok(Vec::new()),
            Got::Idle if Instant::now() >= deadline => bail!("the egress broker did not answer"),
            Got::Idle => {}
        }
    }
}

/// Carries bytes both ways until either side ends: the harness's to the
/// broker on a thread of its own, the broker's to the harness on this one.
/// Either direction's end ends the other.
fn splice(stream: &Stream, mut from: Receiving<'_>, mut to: Sending<'_>) -> Result<()> {
    let ended = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let up = scope.spawn(|| {
            let carried = upward(stream, &mut to, &ended);
            ended.store(true, Ordering::SeqCst);
            carried
        });
        let down = downward(stream, &mut from, &ended);
        ended.store(true, Ordering::SeqCst);
        let up = up
            .join()
            .unwrap_or_else(|_| bail!("a carrying thread panicked"));
        down.and(up)
    })
}

/// The harness's bytes to the broker until the harness is done or the
/// other direction ended. It never waits in a read: shutting a socket does
/// not end one, so it waits a tick at a time for something to read.
fn upward(mut stream: &Stream, to: &mut Sending<'_>, ended: &AtomicBool) -> Result<()> {
    let mut buffer = vec![0_u8; CHUNK];
    while !ended.load(Ordering::SeqCst) {
        if !stream.readable(TICK).context("wait for the harness")? {
            continue;
        }
        match stream.read(&mut buffer).context("read from the harness")? {
            0 => break,
            count => to.write_all(&buffer[..count], WRITE_PATIENCE)?,
        }
    }
    Ok(())
}

/// The broker's bytes to the harness until the broker is gone or the other
/// direction ended. A write the harness no longer takes is the end.
fn downward(mut stream: &Stream, from: &mut Receiving<'_>, ended: &AtomicBool) -> Result<()> {
    let mut buffer = vec![0_u8; CHUNK];
    while !ended.load(Ordering::SeqCst) {
        match from.read(&mut buffer, TICK)? {
            Got::Bytes(count) if stream.write_all(&buffer[..count]).is_err() => break,
            Got::Bytes(_) | Got::Idle => {}
            Got::Closed => break,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::pipe::{Accepted, Pipe, Received};
    use super::*;
    use crate::host_runtime::windows::token;
    use crate::service::pipe_policy::pipe_path;

    const PATIENCE: Duration = Duration::from_secs(10);

    /// A socket path in a fresh directory, and the directory that keeps it.
    fn socket_file() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("b.sock").display().to_string();
        (dir, path)
    }

    /// A bridge to `pipe` on `socket` for the host `allowed.test`.
    fn bridge(socket: &str, pipe: &str) -> Bridge {
        Bridge {
            socket: socket.to_owned(),
            pipe: pipe.to_owned(),
            host: "allowed.test".into(),
            wait: Duration::from_millis(300),
            stdin: None,
            directory: None,
        }
    }

    /// A one-instance pipe this account may connect to, standing in for
    /// the broker's, and its path.
    fn broker_pipe() -> (Pipe, String) {
        let name = format!("agentc-test-bridge-{}", uuid::Uuid::new_v4().simple());
        let me = token::current_user_sid().unwrap();
        let pipe = Pipe::create(&name, &me, &me, None).unwrap();
        (pipe, pipe_path(&name).unwrap())
    }

    /// Serves one client of `pipe` as a broker would: reads its request
    /// head, sends `answer` with `early` after it, then sends back what
    /// comes until the client leaves. Returns the head it read.
    fn broker(pipe: &mut Pipe, answer: &[u8], early: &[u8]) -> String {
        let Accepted::Client(mut session) = pipe.accept(PATIENCE).unwrap() else {
            panic!("no client was admitted");
        };
        let mut head = Vec::new();
        while egress::head_end(&head).is_none() {
            let Received::Data(data) = session.read(4096, PATIENCE).unwrap() else {
                panic!("no whole request head");
            };
            head.extend(data);
        }
        session.write_all(&[answer, early].concat()).unwrap();
        while let Received::Data(data) = session.read(4096, PATIENCE).unwrap() {
            session.write_all(&data).unwrap();
        }
        String::from_utf8(head).unwrap()
    }

    /// A listening bridge route for `bridge`, accepting on a thread.
    fn listening(bridge: &Bridge) {
        let route = Arc::new(Route::checked(bridge).unwrap());
        let listener = Listener::bind(&bridge.socket).unwrap();
        std::thread::spawn(move || accept_all(&listener, &route));
    }

    #[test]
    fn a_connection_is_carried_through_one_connect_for_the_bridges_own_host() {
        let ((_dir, socket), (mut pipe, path)) = (socket_file(), broker_pipe());
        listening(&bridge(&socket, &path));
        let serving = std::thread::spawn(move || broker(&mut pipe, egress::ESTABLISHED, b"early"));
        let client = Stream::connect(&socket).unwrap();
        // What the harness sends first is carried, never read as a request.
        (&client)
            .write_all(b"CONNECT evil.test:443 HTTP/1.1\r\n\r\n")
            .unwrap();
        let mut got = vec![0_u8; 5 + 34];
        (&client).read_exact(&mut got).unwrap();
        assert_eq!(&got[..5], b"early");
        assert!(got[5..].starts_with(b"CONNECT evil.test"));
        drop(client);
        let head = serving.join().unwrap();
        assert!(
            head.starts_with("CONNECT allowed.test:443 HTTP/1.1\r\n"),
            "{head}"
        );
    }

    #[test]
    fn a_refused_request_ends_the_connection_with_nothing_carried() {
        let ((_dir, socket), (mut pipe, path)) = (socket_file(), broker_pipe());
        listening(&bridge(&socket, &path));
        let serving = std::thread::spawn(move || broker(&mut pipe, egress::FORBIDDEN, b""));
        let client = Stream::connect(&socket).unwrap();
        let _ = (&client).write_all(b"hello");
        let mut got = Vec::new();
        let _ = (&client).read_to_end(&mut got);
        assert!(got.is_empty(), "{got:?}");
        serving.join().unwrap();
    }

    #[test]
    fn with_no_pipe_to_open_a_connection_ends_with_nothing_carried() {
        let (_dir, socket) = socket_file();
        let gone = pipe_path(&format!(
            "agentc-test-gone-{}",
            uuid::Uuid::new_v4().simple()
        ));
        listening(&bridge(&socket, &gone.unwrap()));
        let client = Stream::connect(&socket).unwrap();
        let mut got = Vec::new();
        let _ = (&client).read_to_end(&mut got);
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn a_bridge_that_cannot_be_set_up_refuses_before_its_command_runs() {
        let (dir, socket) = socket_file();
        let marker = dir.path().join("ran");
        let command: Vec<OsString> = ["cmd.exe", "/c", "echo ran >", &marker.display().to_string()]
            .map(OsString::from)
            .into();
        let good = bridge(&socket, r"\\.\pipe\agentc-test-unused");
        let relative = bridge("b.sock", &good.pipe);
        let long = bridge(&format!("C:\\{}", "s".repeat(120)), &good.pipe);
        let mut odd_host = good.clone();
        odd_host.host = "a:22".into();
        let no_pipe = bridge(&socket, "");
        let a_file = bridge(&socket, &dir.path().join("f").display().to_string());
        for refused in [&relative, &long, &odd_host, &no_pipe, &a_file] {
            assert_eq!(run(refused, &command), REFUSED_STATUS, "{refused:?}");
        }
        assert_eq!(run(&good, &[]), REFUSED_STATUS);
        assert!(!marker.exists());
    }

    #[test]
    fn the_command_reads_the_file_it_is_given_as_its_standard_input() {
        let (dir, socket) = socket_file();
        let (prompt, seen) = (dir.path().join("prompt.md"), dir.path().join("seen.txt"));
        std::fs::write(&prompt, "the prompt\r\n").unwrap();
        let script = format!("findstr prompt > {}", seen.display());
        let command: Vec<OsString> = ["cmd.exe", "/c", &script].map(OsString::from).into();
        let mut fed = bridge(&socket, r"\\.\pipe\agentc-test-unused");
        fed.stdin = Some(prompt);
        assert_eq!(run(&fed, &command), 0);
        assert_eq!(std::fs::read_to_string(seen).unwrap().trim(), "the prompt");
        fed.stdin = Some(dir.path().join("none.md"));
        assert_eq!(run(&fed, &command), REFUSED_STATUS);
    }

    #[test]
    fn the_command_runs_in_the_directory_it_is_given_which_is_made() {
        let (dir, socket) = socket_file();
        let clone = dir.path().join("work").join("clone");
        let command: Vec<OsString> = ["cmd.exe", "/c", "cd > where.txt"]
            .map(OsString::from)
            .into();
        let mut placed = bridge(&socket, r"\\.\pipe\agentc-test-unused");
        placed.directory = Some(clone.clone());
        assert_eq!(run(&placed, &command), 0);
        let said = std::fs::read_to_string(clone.join("where.txt")).unwrap();
        assert_eq!(std::path::Path::new(said.trim()), clone);
    }

    #[test]
    fn the_command_gets_the_socket_path_and_its_status_is_the_bridges() {
        let (dir, socket) = socket_file();
        let seen = dir.path().join("seen.txt");
        let script = format!("echo %{SOCKET_VARIABLE}%> {} & exit 7", seen.display());
        let command: Vec<OsString> = ["cmd.exe", "/c", &script].map(OsString::from).into();
        let status = run(&bridge(&socket, r"\\.\pipe\agentc-test-unused"), &command);
        assert_eq!(status, 7);
        assert_eq!(std::fs::read_to_string(seen).unwrap().trim(), socket);
        assert!(!std::path::Path::new(&socket).exists());
    }
}
