//! Whether a contained launch can serve and reach a Unix-domain socket of
//! its own (step 8d). A provider harness can be pointed at a socket path
//! for its requests, and a launch has no network capability, so a bridge
//! inside the launch would listen on such a socket and pass the bytes on
//! to the egress broker's pipe. Each case is one real launch made through
//! the `HostRuntime` interface, as the installed runner makes them: a
//! less-privileged AppContainer in a job, on a desktop of its own.
//!
//! One process can hold one launcher, so this is a single test. It needs a
//! built probe fixture (`deploy/agentc/windows-probe-fixture`), named by
//! `AGENTC_TEST_PROBE_FIXTURE`; without one, and where another program
//! already made the logon session's window station, it says so and checks
//! nothing.
#![cfg(windows)]

use agentc_supervisor::config::Config;
use agentc_supervisor::host_runtime::windows::desktop::StationNotOurs;
use agentc_supervisor::host_runtime::windows::job::Limits;
use agentc_supervisor::host_runtime::windows::launcher::LaunchSpec;
use agentc_supervisor::host_runtime::windows::process::Command;
use agentc_supervisor::host_runtime::windows::{Planner, WindowsHost};
use agentc_supervisor::host_runtime::{HostRuntime, Observation, Removed};
use agentc_supervisor::run_loop::{Launch, Suggestion};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Names a built probe fixture, whose `unix-socket` mode makes the rows.
const FIXTURE: &str = "AGENTC_TEST_PROBE_FIXTURE";
/// The name the fixture has inside a launch's work directory.
const COPY: &str = "fixture.exe";
/// The socket file a launch makes in its work directory.
const SOCKET: &str = "bridge.sock";

/// Bounds no case here comes near.
const ROOMY: Limits = Limits {
    processes: 8,
    process_memory_mb: 256,
    job_memory_mb: 512,
    cpu_percent: 0,
    stop_when_exceeded: false,
};

/// Plans every launch with the capabilities set for the next case, its
/// directories and log below `root`; its first process is the fixture's
/// `unix-socket` mode on a socket file in its work directory.
struct Cases {
    root: PathBuf,
    capabilities: Arc<Mutex<Vec<String>>>,
}

/// Where Windows is installed.
fn system_root() -> String {
    std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())
}

impl Planner for Cases {
    fn plan(&self, launch: &Launch) -> anyhow::Result<(LaunchSpec, Command)> {
        let base = self.root.join(launch.session_id.to_string());
        let work = base.with_extension("work");
        let spec = LaunchSpec {
            profile: format!("agentc.test.{}", launch.session_id.simple()),
            less_privileged: true,
            capabilities: self.capabilities.lock().unwrap().clone(),
            limits: ROOMY,
            control: base.with_extension("control"),
            work: work.clone(),
        };
        let command = Command {
            argv: vec![path(&work.join(COPY)), "unix-socket".into(), SOCKET.into()],
            directory: work,
            environment: environment()?,
            output: base.with_extension("log"),
        };
        Ok((spec, command))
    }
}

/// A path as an argument.
fn path(of: &Path) -> String {
    of.display().to_string()
}

/// The two variables a launch's first process needs to start.
fn environment() -> anyhow::Result<BTreeMap<String, String>> {
    Ok(BTreeMap::from([
        ("SystemRoot".to_owned(), system_root()),
        ("LOCALAPPDATA".to_owned(), std::env::var("LOCALAPPDATA")?),
    ]))
}

/// A launch with no task of note.
fn launch() -> Launch {
    let suggestion = Suggestion {
        task: "unix-socket".into(),
        revision: 1,
        title: String::new(),
    };
    Launch::plan(&Config::default(), "p", suggestion)
}

/// Observes `launch` until it exits or `seconds` pass.
fn exit_code(host: &mut impl HostRuntime, launch: &Launch, seconds: u64) -> Option<i32> {
    let deadline = Instant::now() + Duration::from_secs(seconds);
    while Instant::now() < deadline {
        if let Observation::Exited { code } = host.observe(launch) {
            return Some(code);
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    None
}

/// The test's host, where its launches live and the switch for the next case.
struct Bench {
    host: WindowsHost<Cases>,
    root: PathBuf,
    capabilities: Arc<Mutex<Vec<String>>>,
}

impl Bench {
    /// Runs one launch with `capabilities` and returns the fixture's
    /// `unix.` rows. The fixture is copied into the launch's work
    /// directory first, the one place the launch may run it from.
    fn rows(&mut self, capabilities: &[&str], fixture: &Path) -> Vec<String> {
        *self.capabilities.lock().unwrap() = capabilities.iter().map(|c| c.to_string()).collect();
        let made = launch();
        self.host.prepare(&made).unwrap();
        let base = self.root.join(made.session_id.to_string());
        std::fs::copy(fixture, base.with_extension("work").join(COPY)).unwrap();
        self.host.start(&made).unwrap();
        assert_eq!(exit_code(&mut self.host, &made, 60), Some(0));
        let text = std::fs::read_to_string(base.with_extension("log")).unwrap();
        assert_eq!(self.host.cleanup(&made).unwrap(), Removed::Launch);
        let lines = text.lines().map(|line| line.trim().to_owned());
        lines.filter(|line| line.starts_with("unix.")).collect()
    }

    /// Whether this session lets the backend prepare a launch at all.
    fn can_prepare(&mut self) -> bool {
        let first = launch();
        match self.host.prepare(&first) {
            Ok(_) => self.host.cleanup(&first).is_ok(),
            Err(error) => {
                let ours = error.downcast_ref::<StationNotOurs>().is_some();
                assert!(ours, "{error:#}");
                false
            }
        }
    }
}

/// The rows of a launch in which every step worked.
fn all_ok() -> Vec<String> {
    let steps = [
        "winsock",
        "address",
        "bind",
        "listen",
        "connect",
        "accept",
        "to_server",
        "to_client",
    ];
    steps.map(|step| format!("unix.{step}=ok")).into()
}

/// A launch with `registryRead` alone, as the loop's launches are, serves
/// a Unix-domain socket in its work directory and reaches it; a launch
/// with no capability cannot even start Winsock (error 10107).
fn a_launch_serves_a_socket_only_with_registry_read(bench: &mut Bench, fixture: &Path) {
    let bare = bench.rows(&[], fixture);
    eprintln!("unix-socket, no capability: {bare:?}");
    assert_eq!(bare, ["unix.winsock=error:10107"]);
    let reading = bench.rows(&["registryRead"], fixture);
    eprintln!("unix-socket, registryRead: {reading:?}");
    assert_eq!(reading, all_ok());
}

#[test]
fn a_contained_launch_serves_and_reaches_a_unix_socket_of_its_own() {
    let Some(fixture) = std::env::var_os(FIXTURE) else {
        eprintln!("{FIXTURE} is not set: NOTHING was checked");
        return;
    };
    let dir = tempfile::tempdir().unwrap();
    let capabilities = Arc::new(Mutex::new(Vec::new()));
    let planner = Cases {
        root: dir.path().to_owned(),
        capabilities: capabilities.clone(),
    };
    let host = WindowsHost::new(planner).unwrap();
    let root = dir.path().to_owned();
    let mut bench = Bench {
        host,
        root,
        capabilities,
    };
    if !bench.can_prepare() {
        eprintln!("another program made this session's window station: NOTHING was checked");
        return;
    }
    a_launch_serves_a_socket_only_with_registry_read(&mut bench, Path::new(&fixture));
}
