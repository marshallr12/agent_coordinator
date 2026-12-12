//! The provider bridge inside real AppContainer launches (step 8d).
//!
//! Each test runs in a new logon session of the same account ([`support`]).
//! There an egress broker of the test serves its control pipe and admits
//! each launch as the runner would. The launch's first process is the real
//! `agentc-supervisor windows-provider-bridge`, copied into a tool
//! directory only the launch's package may read, and behind it runs this
//! test program again, as a harness would: it knows only the socket file in
//! [`SOCKET_VARIABLE`]. The broker's destination is a listener of the test
//! on loopback that sends back what it gets.
//!
//! Every launch is less-privileged with `registryRead` alone, as the loop's
//! launches are: no network capability. This is a development check of the
//! mechanism, not acceptance evidence. It contacts nothing off the host, no
//! provider and no harness are involved, and the installed network policy
//! is not in place here.
#![cfg(windows)]

mod support;

use agentc_supervisor::host_runtime::windows::broker_control::Opened;
use agentc_supervisor::host_runtime::windows::egress_broker::PIPE_VARIABLE;
use agentc_supervisor::host_runtime::windows::launcher::{Launcher, Seen};
use agentc_supervisor::host_runtime::windows::provider_bridge::REFUSED_STATUS;
use agentc_supervisor::host_runtime::windows::unix_socket::Stream;
use agentc_supervisor::provider_bridge::SOCKET_VARIABLE;
use agentc_supervisor::service::pipe_policy::pipe_path;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::Duration;
use support::egress::{ALLOWED, Listener, Served, ToListener, admit};
use support::{
    LAUNCH_PATIENCE, Launch, Trees, child_main, client_command, client_tools, finish,
    in_a_new_session, outcome, prepare, wait_for,
};

/// Which probe the client behind the bridge runs.
const PROBE: &str = "AGENTC_BRIDGE_TEST_PROBE";
/// The bridge's name in a launch's tool directory.
const BRIDGE: &str = "agentc-supervisor.exe";
/// The socket file a launch's bridge listens on, in its work directory.
const SOCKET: &str = "provider.sock";
/// A name the test broker does not allow.
const DENIED: &str = "denied.test";
/// The bytes of the large exchange: more than the pipe's buffer many times.
const LARGE: usize = 1024 * 1024;
/// How long a probe waits for bytes that must come.
const PATIENCE: Duration = Duration::from_secs(30);

/// Behind the bridge a client's bytes reach the broker's destination and
/// come back: a few, a megabyte written while it is read, and on five
/// connections at once, where the fifth waits for one of the pipe's four
/// instances. The broker made every connection for the bridge's own host.
#[test]
fn a_client_behind_the_bridge_reaches_the_brokers_destination() {
    in_a_new_session("carried");
}

/// A bridge whose host the broker refuses carries nothing and reaches
/// nothing; a launch given no egress pipe is refused before its command
/// runs.
#[test]
fn a_refused_host_carries_nothing_and_a_launch_without_egress_runs_nothing() {
    in_a_new_session("refused");
}

/// Closing a launch at the broker ends its bridged connection; a launch
/// ended while its bridge still listens leaves a socket file that does not
/// keep its directory from being removed.
#[test]
fn closing_a_launch_ends_its_connection_and_a_left_socket_file_is_removable() {
    in_a_new_session("lost");
}

/// The child's side. Ignored so that it runs only when a test above starts
/// it, with its role, in a new logon session or inside a launch.
#[test]
#[ignore = "started by the tests above in a new logon session"]
fn child_in_a_new_logon_session() {
    child_main(|role| match role {
        "carried" => carried(),
        "refused" => refused(),
        "lost" => lost(),
        "client" => client(),
        other => panic!("no such role: {other}"),
    });
}

// ---- The host's side, in the new logon session ----

/// The test's broker, its destination and where its launches live.
struct Bench {
    dir: tempfile::TempDir,
    launcher: Launcher,
    listener: Listener,
    upstream: std::sync::Arc<ToListener>,
    served: Served,
}

impl Bench {
    /// A broker that allows [`ALLOWED`] and sends it to a fresh listener.
    fn new() -> Self {
        let listener = Listener::bind("127.0.0.1:0").unwrap();
        let upstream = ToListener::to(&listener);
        Self {
            dir: tempfile::tempdir().unwrap(),
            launcher: Launcher::new().unwrap(),
            served: Served::start(upstream.clone()),
            listener,
            upstream,
        }
    }

    /// Prepares the launch `id` and a tool directory of its own holding
    /// the client and the bridge.
    fn launch(&mut self, id: &str) -> (Launch, PathBuf) {
        let trees = Trees::new(&self.dir);
        let launch = prepare(&mut self.launcher, &trees, id);
        let tools = client_tools(&Trees::below(&self.dir, id), &[&launch.package]);
        let built = env!("CARGO_BIN_EXE_agentc-supervisor");
        std::fs::copy(built, tools.join(BRIDGE)).unwrap();
        (launch, tools)
    }

    /// Starts the bridge for `host` in `launch` with the client running
    /// `probe` behind it and, when the broker admitted the launch, its
    /// pipe in [`PIPE_VARIABLE`]. Returns the client's report's path.
    fn start(
        &mut self,
        at: (&Launch, &Path),
        host: &str,
        probe: &str,
        opened: Option<&Opened>,
    ) -> PathBuf {
        let (launch, tools) = at;
        let mut extra = vec![(PROBE, probe.to_owned())];
        if let Some(opened) = opened {
            extra.push((PIPE_VARIABLE, pipe_path(&opened.pipe).unwrap()));
        }
        let (mut command, report) = client_command(launch, tools, extra);
        command.argv = bridged(tools, &socket(launch), host, command.argv);
        self.launcher.start(&launch.id, &command, &[]).unwrap();
        report
    }
}

/// The socket file of `launch`'s bridge.
fn socket(launch: &Launch) -> PathBuf {
    launch.spec.work.join(SOCKET)
}

/// The bridge's command line around the client's `argv`.
fn bridged(tools: &Path, socket: &Path, host: &str, argv: Vec<String>) -> Vec<String> {
    let text = |path: &Path| path.display().to_string();
    let mut line = vec![text(&tools.join(BRIDGE)), "windows-provider-bridge".into()];
    line.extend([
        "--socket".into(),
        text(socket),
        "--host".into(),
        host.into(),
    ]);
    line.extend(["--wait-seconds".into(), "30".into(), "--".into()]);
    line.extend(argv);
    line
}

/// Test (carried): every exchange of the client comes back through the
/// bridge, the broker and the listener.
fn carried() -> String {
    let mut bench = Bench::new();
    let (launch, tools) = bench.launch("brg-carried");
    let opened = admit(&bench.served, &launch);
    let report = bench.start((&launch, &tools), ALLOWED, "carry", Some(&opened));
    let lines = finish(&mut bench.launcher, &launch, &report);
    assert_eq!(outcome(&lines, "ping"), "echoed ping", "{lines:?}");
    let large = format!("echoed {LARGE} bytes");
    assert_eq!(outcome(&lines, "large"), large, "{lines:?}");
    assert_eq!(
        outcome(&lines, "fifth"),
        "waited, then echoed ping",
        "{lines:?}"
    );
    // One connection for the ping, one for the megabyte, five at once.
    assert_eq!(bench.upstream.connected.load(Ordering::SeqCst), 7);
    assert_eq!(bench.listener.reached(), 7);
    assert!(
        !socket(&launch).exists(),
        "the bridge removes its socket file"
    );
    bench.launcher.cleanup(&launch.id).unwrap();
    lines.join("; ")
}

/// Test (refused): a host the broker does not allow, then no egress at all.
fn refused() -> String {
    let mut bench = Bench::new();
    let (denied, tools) = bench.launch("brg-denied");
    let opened = admit(&bench.served, &denied);
    let report = bench.start((&denied, &tools), DENIED, "ping", Some(&opened));
    let lines = finish(&mut bench.launcher, &denied, &report);
    let ping = outcome(&lines, "ping").to_owned();
    assert!(!ping.starts_with("echoed"), "{lines:?}");
    assert_eq!(bench.listener.reached(), 0, "{lines:?}");
    bench.launcher.cleanup(&denied.id).unwrap();
    format!("denied host: {ping}; {}", without_egress(&mut bench))
}

/// A launch the broker never admitted, so it has no pipe: its bridge ends
/// with the refusal status and the client behind it never ran.
fn without_egress(bench: &mut Bench) -> String {
    let (bare, tools) = bench.launch("brg-bare");
    let report = bench.start((&bare, &tools), ALLOWED, "ping", None);
    let seen = bench.launcher.observe(&bare.id, LAUNCH_PATIENCE).unwrap();
    let log = std::fs::read_to_string(bare.spec.work.join("client.log")).unwrap_or_default();
    assert_eq!(seen, Seen::Exited(REFUSED_STATUS), "{log}");
    assert!(log.contains("provider bridge: refused"), "{log}");
    assert!(!report.exists(), "the client ran");
    assert!(!socket(&bare).exists(), "the bridge listened");
    bench.launcher.cleanup(&bare.id).unwrap();
    format!("no egress: exit {REFUSED_STATUS}, client not run")
}

/// Test (lost): the client holds a bridged connection; closing the launch
/// at the broker ends it. Then a launch is ended while its bridge listens.
fn lost() -> String {
    let mut bench = Bench::new();
    let (launch, tools) = bench.launch("brg-lost");
    let opened = admit(&bench.served, &launch);
    let report = bench.start((&launch, &tools), ALLOWED, "hold", Some(&opened));
    let echoed = || bench.listener.echoed.load(Ordering::SeqCst) == 4;
    wait_for(echoed, "the client's ping through the bridge");
    assert!(bench.served.client().close(&launch.id).unwrap());
    let lines = finish(&mut bench.launcher, &launch, &report);
    let held = outcome(&lines, "held").to_owned();
    assert!(held.starts_with("echoed ping, then "), "{lines:?}");
    bench.launcher.cleanup(&launch.id).unwrap();
    format!("{held}; {}", ended_while_listening(&mut bench))
}

/// Ends a launch whose client still waits behind its bridge: the socket
/// file is left, and the launch's work directory is removed all the same.
fn ended_while_listening(bench: &mut Bench) -> String {
    let (launch, tools) = bench.launch("brg-ended");
    let opened = admit(&bench.served, &launch);
    bench.start((&launch, &tools), ALLOWED, "hold", Some(&opened));
    let echoed = || bench.listener.echoed.load(Ordering::SeqCst) == 8;
    wait_for(echoed, "the second client's ping through the bridge");
    assert!(bench.launcher.terminate(&launch.id).unwrap());
    assert!(
        socket(&launch).exists(),
        "the ended bridge left no socket file"
    );
    bench.launcher.cleanup(&launch.id).unwrap();
    std::fs::remove_dir_all(&launch.spec.work).unwrap();
    "a left socket file went with its directory".into()
}

// ---- The client's side, behind the bridge inside a launch ----

/// The client behind the bridge: runs the probe [`PROBE`] names.
fn client() -> String {
    let socket = std::env::var(SOCKET_VARIABLE).unwrap();
    match std::env::var(PROBE).unwrap().as_str() {
        "carry" => carry(&socket),
        "ping" => format!("ping = {}", ping(&socket).1),
        "hold" => hold(&socket),
        other => panic!("no such probe: {other}"),
    }
}

/// An attempt's error as `error <code>`.
fn failed(error: &std::io::Error) -> String {
    format!("error {}", error.raw_os_error().unwrap_or(-1))
}

/// Sends `bytes` on `stream` and reads as many back: `echoed <text>`.
fn echo(mut stream: &Stream, bytes: &[u8]) -> String {
    if let Err(error) = stream.write_all(bytes) {
        return failed(&error);
    }
    let mut back = vec![0_u8; bytes.len()];
    match stream
        .readable(PATIENCE)
        .and_then(|_| stream.read_exact(&mut back))
    {
        Ok(()) if back == bytes => format!("echoed {}", String::from_utf8_lossy(&back)),
        Ok(()) => "other bytes came back".into(),
        Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => "closed".into(),
        Err(error) => failed(&error),
    }
}

/// A new connection to the bridge and what a ping on it came to.
fn ping(socket: &str) -> (Option<Stream>, String) {
    match Stream::connect(socket) {
        Ok(stream) => {
            let said = echo(&stream, b"ping");
            (Some(stream), said)
        }
        Err(error) => (None, failed(&error)),
    }
}

/// The carry probe: a ping, the large exchange and five connections.
fn carry(socket: &str) -> String {
    let lines = [
        format!("ping = {}", ping(socket).1),
        format!("large = {}", large(socket)),
        format!("fifth = {}", fifth(socket)),
    ];
    lines.join("\n")
}

/// Writes [`LARGE`] bytes on one thread while this one reads them back:
/// neither direction waits for the other to finish.
fn large(socket: &str) -> String {
    let payload: Vec<u8> = (0..LARGE).map(|i| (i % 251) as u8).collect();
    let stream = match Stream::connect(socket) {
        Ok(stream) => stream,
        Err(error) => return failed(&error),
    };
    let mut back = vec![0_u8; LARGE];
    let read = std::thread::scope(|scope| {
        scope.spawn(|| (&stream).write_all(&payload));
        (&stream).read_exact(&mut back)
    });
    match read {
        Ok(()) if back == payload => format!("echoed {LARGE} bytes"),
        Ok(()) => "other bytes came back".into(),
        Err(error) => failed(&error),
    }
}

/// Holds four echoing connections, which take every instance of the
/// launch's pipe, and opens a fifth: it must wait, and be carried once one
/// of the four is closed.
fn fifth(socket: &str) -> String {
    let mut held = Vec::new();
    for _ in 0..4 {
        match ping(socket) {
            (Some(stream), said) if said == "echoed ping" => held.push(stream),
            (_, said) => return format!("one of four: {said}"),
        }
    }
    let Ok(fifth) = Stream::connect(socket) else {
        return "no fifth connection".into();
    };
    let sent = (&fifth).write_all(b"ping");
    let early = fifth.readable(Duration::from_millis(1500));
    if sent.is_err() || !matches!(early, Ok(false)) {
        return format!("the fifth did not wait: {early:?}");
    }
    held.pop();
    match answered(&fifth) {
        Ok(back) => format!("waited, then echoed {back}"),
        Err(error) => format!("waited, then {}", failed(&error)),
    }
}

/// The four bytes the fifth connection's ping brings back, once it is
/// carried.
fn answered(mut fifth: &Stream) -> std::io::Result<String> {
    let mut back = [0_u8; 4];
    fifth.readable(PATIENCE)?;
    fifth.read_exact(&mut back)?;
    Ok(String::from_utf8_lossy(&back).into_owned())
}

/// The hold probe: a connection kept open until the broker's side ends it.
fn hold(socket: &str) -> String {
    let (stream, said) = ping(socket);
    let ended = match &stream {
        Some(stream) => {
            let (mut reading, mut rest) = (stream, Vec::new());
            match reading.read_to_end(&mut rest) {
                Ok(_) => "then closed".to_owned(),
                Err(error) => format!("then broken {}", failed(&error)),
            }
        }
        None => "no connection".to_owned(),
    };
    format!("held = {said}, {ended}")
}
