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

/// Names a copy of the recorded Claude Code build.
const CLAUDE: &str = "AGENTC_TEST_CLAUDE";
/// Names the pinned POSIX shell, which the harness is given as its shell.
const SHELL: &str = "AGENTC_TEST_POSIX_SHELL";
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

/// The recorded Claude Code build, planned as an implementer launch of the
/// loop is and behind the bridge in a launch with `registryRead` alone,
/// completes a conversation against the repository's fake Messages API,
/// which is the test broker's destination for the provider host. Its Bash
/// tool runs a command through the launch's own prefix in its clone: the
/// command writes a file there, its output and error reach the harness,
/// and it does not get the harness's token. A command the role's rules
/// deny is refused though the harness's mode asks for no permission. The
/// token is synthetic and nothing leaves the host. It needs the build
/// named by [`CLAUDE`], the pinned shell named by [`SHELL`] and `python`;
/// without them it says so and checks nothing.
#[test]
fn the_recorded_harness_works_as_a_planned_implementer_behind_the_bridge() {
    if std::env::var_os(CLAUDE).is_none() || std::env::var_os(SHELL).is_none() {
        eprintln!("{CLAUDE} or {SHELL} is not set: NOTHING was checked");
        return;
    }
    in_a_new_session("harness");
}

/// The recorded Claude Code build, planned as a reviewer launch of the
/// loop is and prepared by a real runner with its candidate, completes a
/// conversation against the fake Messages API behind the bridge. Its Bash
/// tool's command runs through the reviewer's prefix and the shim in the
/// candidate's boundary, in the source tree: its output and error reach
/// the harness, and it gets neither the harness's token nor a way to the
/// provider. The token is synthetic and nothing leaves the host. It needs
/// what the implementer's test needs; without it, it checks nothing.
#[test]
fn the_recorded_harness_reviews_through_the_shim_into_its_candidate() {
    if std::env::var_os(CLAUDE).is_none() || std::env::var_os(SHELL).is_none() {
        eprintln!("{CLAUDE} or {SHELL} is not set: NOTHING was checked");
        return;
    }
    in_a_new_session("reviewer");
}

/// Names a directory that holds a native Git for Windows: `bin\git.exe`
/// and the libraries beside it.
const GIT: &str = "AGENTC_TEST_GIT";

/// What the pinned shell runs in a launch to show Git at work there: a
/// repository, a commit, and a bundle of it.
const GIT_PROBE: &str = "git --version; echo version=$?; git init -q repo; echo init=$?; \
    cd repo; echo hi > a.txt; git add a.txt; echo add=$?; \
    git -c user.name=t -c user.email=t@example.invalid commit -q -m first; echo commit=$?; \
    git rev-parse --verify -q HEAD >/dev/null; echo head=$?; \
    git bundle create -q ../b.bundle HEAD; echo bundle=$?; \
    git -c core.hooksPath=/dev/null status --short; echo status=$?";

/// Copies `git.exe` and the libraries beside it from the tree [`GIT`]
/// names into `tools\git\bin`, and returns that directory.
fn git_tools(tools: &Path) -> PathBuf {
    let from = PathBuf::from(std::env::var_os(GIT).unwrap()).join("bin");
    let to = tools.join("git").join("bin");
    std::fs::create_dir_all(&to).unwrap();
    for entry in std::fs::read_dir(&from).unwrap().flatten() {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if name == "git.exe" || name.ends_with(".dll") {
            std::fs::copy(entry.path(), to.join(entry.file_name())).unwrap();
        }
    }
    to
}

/// Test (git): runs [`GIT_PROBE`] with the pinned shell in a launch whose
/// tool directory holds Git, and returns what it printed.
fn git_in_a_launch() -> String {
    use agentc_supervisor::host_runtime::windows::process::Command;
    let dir = tempfile::Builder::new()
        .prefix("agentc-git-")
        .tempdir_in("C:\\")
        .unwrap();
    let (trees, mut launcher) = (Trees::new(&dir), Launcher::new().unwrap());
    let launch = prepare(&mut launcher, &trees, "git");
    // Git reads the attributes of every directory above its repository,
    // from the drive's root down, and fails at the first it may not read.
    // A launch may read none below `C:\Users` or `C:\ProgramData`, so the
    // launch is made below a directory of the drive's root, on which every
    // less-privileged package is granted that one right, as an installer
    // can grant it before any launch exists.
    let grant = "*S-1-15-2-2:(RA)".to_owned();
    let mut icacls = std::process::Command::new("icacls");
    let granted = icacls
        .arg(dir.path())
        .args(["/grant", &grant])
        .output()
        .unwrap();
    assert!(granted.status.success(), "{granted:?}");
    let tools = client_tools(&trees, &[&launch.package]);
    std::fs::copy(std::env::var_os(SHELL).unwrap(), tools.join("sh.exe")).unwrap();
    let (git, work) = (git_tools(&tools), launch.spec.work.clone());
    let root = std::env::var("SystemRoot").unwrap();
    let path = format!("{};{};{root}\\System32", git.display(), tools.display());
    let home = work.display().to_string();
    let pairs = [
        ("PATH", path),
        ("SystemRoot", root),
        ("LOCALAPPDATA", home.clone()),
        ("HOME", home.clone()),
        ("USERPROFILE", home),
        // An elevated test session's files belong to Administrators.
        ("GIT_CONFIG_COUNT", "1".into()),
        ("GIT_CONFIG_KEY_0", "safe.directory".into()),
        ("GIT_CONFIG_VALUE_0", "*".into()),
    ];
    let command = Command {
        argv: vec![
            tools.join("sh.exe").display().to_string(),
            "-c".into(),
            GIT_PROBE.into(),
        ],
        environment: pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
        directory: work,
        output: trees.at("git.log"),
    };
    launcher.start(&launch.id, &command, &[]).unwrap();
    let seen = launcher
        .observe(&launch.id, Duration::from_secs(60))
        .unwrap();
    let said = std::fs::read_to_string(&command.output).unwrap_or_default();
    launcher.cleanup(&launch.id).unwrap();
    for step in [
        "version", "init", "add", "commit", "head", "bundle", "status",
    ] {
        assert!(
            said.contains(&format!("{step}=0")),
            "{step} failed ({seen:?}): {said}"
        );
    }
    said.replace('\n', " | ")
}

/// A native Git, with no shell of its own, runs in a launch with
/// `registryRead` alone: it makes a repository, commits and bundles the
/// commit, which is what an implementer needs to hand a candidate to the
/// publication broker. It does so only where the launch may read the
/// attributes of every directory above the repository: seen 2026-12-12,
/// below a temporary directory in the user's profile `git init` failed
/// with "unable to create directory" and every other command with
/// "failed to stat" the first such directory. It needs the Git tree named by [`GIT`] and the
/// pinned shell named by [`SHELL`]; without them it checks nothing.
#[test]
fn a_native_git_commits_and_bundles_in_a_launch() {
    if std::env::var_os(GIT).is_none() || std::env::var_os(SHELL).is_none() {
        eprintln!("{GIT} or {SHELL} is not set: NOTHING was checked");
        return;
    }
    in_a_new_session("git");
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
        "harness" => harness::behind_the_bridge(),
        "reviewer" => harness::through_the_shim(),
        "git" => git_in_a_launch(),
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

// ---- The recorded harness behind the bridge ----

/// The real harness, planned as the loop plans it, against the
/// repository's fake Messages API.
mod harness {
    use super::*;
    use agentc_supervisor::config::Config;
    use agentc_supervisor::host_runtime::windows::Planner;
    use agentc_supervisor::host_runtime::windows::egress_broker::{Upstream, connect_first};
    use agentc_supervisor::host_runtime::windows::harness::{self, Harnessed};
    use agentc_supervisor::host_runtime::windows::launcher::Staged;
    use agentc_supervisor::host_runtime::windows::runner::{Request, Runner, answer};
    use agentc_supervisor::profile::{Harness, Role};
    use agentc_supervisor::provider_bridge::PROVIDER_HOST;
    use agentc_supervisor::run_loop::{Launch as Planned, Suggestion};
    use serde_json::json;
    use std::net::{SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::AtomicUsize;
    use std::sync::{Arc, Mutex};

    /// The fake Messages API of the containment suite.
    const FAKE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../deploy/agentc/fake-messages-api.py"
    );
    /// A provider credential that is none.
    const TOKEN: &str = "synthetic-provider-token-8d";
    /// How long the harness may take.
    const HARNESS_PATIENCE: Duration = Duration::from_secs(240);

    /// The fake provider's process, ended when dropped.
    struct Fake(std::process::Child);

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// Starts the fake provider, which has the harness run `command` with
    /// its Bash tool once and then ends the conversation, and returns it
    /// with its loopback address.
    fn fake(dir: &Path, command: &str) -> (Fake, SocketAddr) {
        let (port, asked) = (dir.join("fake.port"), dir.join("fake.command"));
        let _ = std::fs::remove_file(&port);
        std::fs::write(&asked, command).unwrap();
        let mut python = std::process::Command::new("python");
        python.args([Path::new(FAKE), &port, &asked]).arg("600");
        let fake = Fake(python.spawn().expect("start python"));
        let written = || std::fs::read_to_string(&port).is_ok_and(|p| !p.is_empty());
        wait_for(written, "fake provider");
        let port: u16 = std::fs::read_to_string(&port)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        (fake, SocketAddr::from(([127, 0, 0, 1], port)))
    }

    /// Counts the connections that pass through it to the fake provider:
    /// how many in all, how many at once at most.
    #[derive(Default)]
    struct Counts {
        total: AtomicUsize,
        open: AtomicUsize,
        peak: AtomicUsize,
    }

    /// A listener that passes each connection on to `to` and counts it.
    fn relay(to: SocketAddr) -> (SocketAddr, Arc<Counts>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (address, counts) = (listener.local_addr().unwrap(), Arc::<Counts>::default());
        let counted = Arc::clone(&counts);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let counts = Arc::clone(&counted);
                std::thread::spawn(move || pass(stream, to, &counts));
            }
        });
        (address, counts)
    }

    /// Carries one connection to `to` and back until both sides are done.
    fn pass(from: TcpStream, to: SocketAddr, counts: &Counts) {
        counts.total.fetch_add(1, Ordering::SeqCst);
        let open = counts.open.fetch_add(1, Ordering::SeqCst) + 1;
        counts.peak.fetch_max(open, Ordering::SeqCst);
        if let Ok(onward) = TcpStream::connect(to) {
            let (mut up, mut down) = (from.try_clone().unwrap(), onward.try_clone().unwrap());
            let back = std::thread::spawn(move || {
                let _ = std::io::copy(&mut down, &mut &from);
                let _ = from.shutdown(std::net::Shutdown::Both);
            });
            let _ = std::io::copy(&mut up, &mut &onward);
            let _ = onward.shutdown(std::net::Shutdown::Both);
            let _ = back.join();
        }
        counts.open.fetch_sub(1, Ordering::SeqCst);
    }

    /// Sends the provider host to the relay and remembers every host asked.
    struct ToFake {
        address: SocketAddr,
        asked: Mutex<Vec<String>>,
    }

    impl Upstream for ToFake {
        fn connect(&self, host: &str) -> anyhow::Result<Option<TcpStream>> {
            self.asked.lock().unwrap().push(host.to_owned());
            match host == PROVIDER_HOST {
                true => connect_first(&[self.address]),
                false => Ok(None),
            }
        }
    }

    /// A planned implementer launch of the task `t`.
    fn planned() -> Planned {
        let suggestion = Suggestion {
            task: "t".into(),
            revision: 1,
            title: String::new(),
        };
        Planned::plan(&Config::default(), "p", suggestion)
    }

    /// The tool directory as the planner expects it, readable by
    /// `packages`: this program, the harness, and the shell twice.
    fn tools(trees: &Trees, packages: &[&str]) -> PathBuf {
        let tools = client_tools(trees, packages);
        let shell = std::env::var_os(SHELL).unwrap();
        let program = env!("CARGO_BIN_EXE_agentc-supervisor");
        std::fs::copy(program, tools.join(harness::PROGRAM)).unwrap();
        std::fs::copy(
            std::env::var_os(CLAUDE).unwrap(),
            tools.join(harness::HARNESS),
        )
        .unwrap();
        std::fs::copy(&shell, tools.join(harness::SHELL)).unwrap();
        std::fs::copy(&shell, tools.join(harness::BASH)).unwrap();
        tools
    }

    /// What one launch of the harness did.
    struct Ran {
        seen: Seen,
        /// The launch's output: the harness's events.
        log: String,
        /// Whether the command left `out.txt` in the launch's clone.
        wrote: bool,
        /// What is worth printing besides.
        note: String,
    }

    /// The variables the fake provider needs besides the planner's: a
    /// plain-HTTP base URL for the provider host, so the fake needs no
    /// certificate, the synthetic token, and the launch's egress pipe.
    fn fake_variables(pipe: &str) -> [(String, String); 3] {
        [
            (
                "ANTHROPIC_BASE_URL".into(),
                format!("http://{PROVIDER_HOST}"),
            ),
            ("ANTHROPIC_API_KEY".into(), TOKEN.into()),
            (PIPE_VARIABLE.into(), pipe.to_owned()),
        ]
    }

    /// Plans an implementer launch as the loop does, stages its files as
    /// its runner does, and runs it to its end with the fake provider
    /// asking for `command`.
    fn run(command: &str) -> Ran {
        let dir = tempfile::tempdir().unwrap();
        let (_fake, provider) = fake(dir.path(), command);
        let (address, counts) = relay(provider);
        let asked = Mutex::new(Vec::new());
        let upstream = Arc::new(ToFake { address, asked });
        let served = Served::through(&[PROVIDER_HOST], upstream.clone());
        let (trees, mut launcher) = (Trees::new(&dir), Launcher::new().unwrap());
        let (limits, launch) = (trees.launch("limits").limits, planned());
        let program = Path::new(env!("CARGO_BIN_EXE_agentc-supervisor"));
        let planner = Harnessed::new(Role::Implementer, &trees.at("tools"), dir.path(), limits);
        let planner = planner.as_program(program);
        let (spec, mut command) = planner.plan(&launch).unwrap();
        let id = launch.session_id.to_string();
        let package = launcher.prepare(&id, spec.clone()).unwrap().package_sid;
        tools(&trees, &[&package]);
        planner
            .admit(&launch)
            .expect("the recorded build is admitted");
        let (tools, role) = (trees.at("tools"), Role::Implementer);
        let build = harness::admitted(&tools, role, Harness::Claude, program);
        for (file, text) in planner.staged(&launch).unwrap() {
            launcher.stage(&id, file, &text).unwrap();
        }
        launcher
            .stage(&id, Staged::Prompt, "Reply with the single word done.\n")
            .unwrap();
        let admitted = Launch {
            id: id.clone(),
            spec: spec.clone(),
            package,
        };
        let pipe = pipe_path(&admit(&served, &admitted).pipe).unwrap();
        command.environment.extend(fake_variables(&pipe));
        let started = std::time::Instant::now();
        launcher.start(&id, &command, &[]).unwrap();
        let seen = launcher.observe(&id, HARNESS_PATIENCE).unwrap();
        let note = format!(
            "{seen:?} in {:?} as {}; exceeded {:?}; {} connections, {} at once; hosts {:?}",
            started.elapsed(),
            build.unwrap().map_or("no build", |build| build.version),
            launcher.exceeded(&id).unwrap(),
            counts.total.load(Ordering::SeqCst),
            counts.peak.load(Ordering::SeqCst),
            upstream.asked.lock().unwrap(),
        );
        let log = std::fs::read_to_string(&command.output).unwrap_or_default();
        let wrote = spec.work.join("clone").join("out.txt").exists();
        launcher.cleanup(&id).unwrap();
        Ran {
            seen,
            log,
            wrote,
            note,
        }
    }

    /// The text of the Bash tool's result in the harness's events.
    fn tool_result(log: &str) -> String {
        let mut results = log.lines().filter(|line| line.contains("\"tool_result\""));
        let line: serde_json::Value =
            serde_json::from_str(results.next_back().unwrap_or("{}")).unwrap();
        let content = &line["message"]["content"][0]["content"];
        content.as_str().unwrap_or_default().to_owned()
    }

    /// One request to `runner`, which must not refuse it, and its answer.
    fn ask(runner: &mut Runner, request: serde_json::Value) -> serde_json::Value {
        let parsed = serde_json::from_value::<Request>(request.clone());
        let outcome = parsed.map_err(anyhow::Error::from);
        let said = answer(outcome.and_then(|request| runner.handle(request)));
        assert_eq!(said["ok"], true, "{said} to {}", request["op"]);
        said
    }

    /// Prepares `launch` at `runner` as a reviewer with the planner's
    /// candidate, makes the tool directory for both packages, and stages
    /// the planner's files and a prompt. Returns the reviewer's package.
    fn prepare_reviewer(
        runner: &mut Runner,
        planner: &Harnessed,
        trees: &Trees,
        launch: &Planned,
    ) -> String {
        let (id, (spec, _)) = (launch.session_id.to_string(), planner.plan(launch).unwrap());
        let candidate = planner.candidate(launch).unwrap();
        let prepare = json!({"op": "prepare", "launch": id, "spec": spec, "candidate": candidate});
        let prepared = ask(runner, prepare);
        let package = prepared["package_sid"].as_str().unwrap();
        tools(
            trees,
            &[package, prepared["candidate_package_sid"].as_str().unwrap()],
        );
        planner
            .admit(launch)
            .expect("the recorded build is admitted");
        let mut files = planner.staged(launch).unwrap();
        files.push((Staged::Prompt, "Reply with the single word done.\n".into()));
        for (file, text) in files {
            ask(
                runner,
                json!({"op": "stage", "launch": id, "file": file, "text": text}),
            );
        }
        package.to_owned()
    }

    /// Plans a reviewer launch as the loop does, has a real runner prepare
    /// it with its candidate, and runs it to its end with the fake
    /// provider asking for `command`. Returns how it ended, its events and
    /// a note.
    fn review(command: &str) -> (serde_json::Value, String, String) {
        let dir = tempfile::tempdir().unwrap();
        let (_fake, provider) = fake(dir.path(), command);
        let (address, counts) = relay(provider);
        let upstream = Arc::new(ToFake {
            address,
            asked: Mutex::new(Vec::new()),
        });
        let served = Served::through(&[PROVIDER_HOST], upstream.clone());
        let (trees, launch) = (Trees::new(&dir), planned());
        let mut runner = Runner::new(&trees.at("state")).unwrap();
        let limits = trees.launch("limits").limits;
        let planner = Harnessed::new(Role::Reviewer, &trees.at("tools"), dir.path(), limits);
        let planner = planner.as_program(Path::new(env!("CARGO_BIN_EXE_agentc-supervisor")));
        let (spec, mut command) = planner.plan(&launch).unwrap();
        let (id, package) = (
            launch.session_id.to_string(),
            prepare_reviewer(&mut runner, &planner, &trees, &launch),
        );
        let admitted = Launch {
            id: id.clone(),
            spec,
            package,
        };
        let pipe = pipe_path(&admit(&served, &admitted).pipe).unwrap();
        command.environment.extend(fake_variables(&pipe));
        let start = json!({"op": "start", "launch": id, "argv": command.argv,
            "directory": command.directory, "environment": command.environment,
            "output": command.output});
        ask(&mut runner, start);
        let wait = HARNESS_PATIENCE.as_millis() as u64;
        let seen = ask(
            &mut runner,
            json!({"op": "observe", "launch": id, "wait_ms": wait}),
        );
        let log = std::fs::read_to_string(&command.output).unwrap_or_default();
        let note = format!(
            "{seen}; {} connections; hosts {:?}",
            counts.total.load(Ordering::SeqCst),
            upstream.asked.lock().unwrap(),
        );
        ask(
            &mut runner,
            json!({"op": "cleanup", "launch": id, "remove_directories": true}),
        );
        (seen, log, note)
    }

    /// Test (reviewer): see the test that starts it.
    pub fn through_the_shim() -> String {
        let work = "echo marker-$((6*7)); pwd; echo key=${ANTHROPIC_API_KEY:-unset}; \
                    echo pipe=${AGENTC_EGRESS_PIPE:-unset}; echo oops >&2";
        let (seen, log, note) = review(work);
        let said = tool_result(&log);
        let all = format!("{note}; said {said:?}; log {} bytes", log.len());
        assert!(!log.contains(TOKEN), "the token is in the launch's output");
        assert_eq!(
            (&seen["state"], &seen["code"]),
            (&json!("exited"), &json!(0)),
            "{all}\n{log}"
        );
        let lines: Vec<&str> = said.lines().collect();
        assert_eq!(lines[0], "marker-42", "{all}");
        assert!(lines[1].ends_with("-source"), "{all}");
        assert_eq!(&lines[2..], ["key=unset", "pipe=unset", "oops"], "{all}");
        all
    }

    /// Test (harness): see the test that starts it.
    pub fn behind_the_bridge() -> String {
        let work = "echo marker-$((6*7)) > out.txt; cat out.txt; pwd; \
                    echo key=${ANTHROPIC_API_KEY:-unset}; echo oops >&2";
        let ran = run(work);
        let said = tool_result(&ran.log);
        let all = format!("{}; said {said:?}; log {} bytes", ran.note, ran.log.len());
        assert!(
            !ran.log.contains(TOKEN),
            "the token is in the launch's output"
        );
        assert_eq!(ran.seen, Seen::Exited(0), "{all}\n{}", ran.log);
        assert!(ran.wrote, "the command wrote no file in the clone: {all}");
        let lines: Vec<&str> = said.lines().collect();
        assert_eq!(lines[0], "marker-42", "{all}");
        assert!(lines[1].ends_with("-work/clone"), "{all}");
        assert_eq!(&lines[2..], ["key=unset", "oops"], "{all}");
        let pushed = run("git push origin main");
        let refused = tool_result(&pushed.log);
        assert_eq!(
            pushed.seen,
            Seen::Exited(0),
            "{}\n{}",
            pushed.note,
            pushed.log
        );
        assert!(refused.contains("has been denied"), "{refused:?}");
        format!("{all}; a denied command: {refused:?}")
    }
}
