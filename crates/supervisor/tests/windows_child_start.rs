//! Whether a contained launch can start a child process depends on one
//! capability of its package (task f98aae4e): with `registryRead` it can,
//! without it Windows refuses every start with "Access is denied". Each
//! case is one real launch made through the `HostRuntime` interface, as the
//! installed runner makes them: a less-privileged AppContainer in a job, on
//! a desktop of its own.
//!
//! One process can hold one launcher, so this is a single test. Where
//! another program already made the logon session's window station the
//! backend refuses to prepare, and the test says so and checks nothing.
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

/// Names a built probe fixture (`deploy/agentc/windows-probe-fixture`),
/// whose `spawn-diag` mode starts children without a shell in between.
const FIXTURE: &str = "AGENTC_TEST_PROBE_FIXTURE";
/// The name the fixture has inside a launch's work directory.
const COPY: &str = "fixture.exe";

/// What the next launch is: its package's capabilities and its first
/// process, the shell with a script or the fixture's diagnostic mode.
#[derive(Clone, Default)]
struct Case {
    capabilities: Vec<String>,
    fixture: bool,
}

/// Plans every launch as the current [`Case`] says, with its directories
/// and log below `root`. A shell launch's script is its task id.
struct Cases {
    root: PathBuf,
    case: Arc<Mutex<Case>>,
}

/// Bounds no case here comes near.
const ROOMY: Limits = Limits {
    processes: 8,
    process_memory_mb: 256,
    job_memory_mb: 512,
    cpu_percent: 0,
    stop_when_exceeded: false,
};

impl Cases {
    /// The first process of a launch working in `work`, running `script`.
    fn argv(&self, case: &Case, work: &Path, script: &str) -> Vec<String> {
        if case.fixture {
            let program = work.join(COPY).display().to_string();
            return vec![program, "spawn-diag".into()];
        }
        let shell = format!("{}\\System32\\cmd.exe", system_root());
        let words = [&shell, "/v:on", "/d", "/c", script];
        words.map(str::to_owned).into()
    }
}

/// Where Windows is installed.
fn system_root() -> String {
    std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into())
}

impl Planner for Cases {
    fn plan(&self, launch: &Launch) -> anyhow::Result<(LaunchSpec, Command)> {
        let base = self.root.join(launch.session_id.to_string());
        let case = self.case.lock().unwrap().clone();
        let spec = LaunchSpec {
            profile: format!("agentc.test.{}", launch.session_id.simple()),
            less_privileged: true,
            capabilities: case.capabilities.clone(),
            limits: ROOMY,
            control: base.with_extension("control"),
            work: base.with_extension("work"),
        };
        let command = Command {
            argv: self.argv(&case, &spec.work, &launch.suggestion.task),
            directory: spec.work.clone(),
            environment: BTreeMap::from([
                ("SystemRoot".to_owned(), system_root()),
                ("LOCALAPPDATA".to_owned(), std::env::var("LOCALAPPDATA")?),
            ]),
            output: base.with_extension("log"),
        };
        Ok((spec, command))
    }
}

/// A launch whose task id is `script`.
fn launch(script: &str) -> Launch {
    let suggestion = Suggestion {
        task: script.into(),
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
    case: Arc<Mutex<Case>>,
}

impl Bench {
    /// Runs one launch as `case` and returns what it wrote, one line each.
    /// A fixture case first gets `fixture` copied into its work directory,
    /// the one place the launch may run it from.
    fn run(&mut self, case: Case, script: &str, fixture: Option<&Path>) -> Vec<String> {
        *self.case.lock().unwrap() = case;
        let made = launch(script);
        self.host.prepare(&made).unwrap();
        let base = self.root.join(made.session_id.to_string());
        if let Some(fixture) = fixture {
            std::fs::copy(fixture, base.with_extension("work").join(COPY)).unwrap();
        }
        self.host.start(&made).unwrap();
        assert_eq!(exit_code(&mut self.host, &made, 60), Some(0), "{script}");
        let text = std::fs::read_to_string(base.with_extension("log")).unwrap();
        assert_eq!(self.host.cleanup(&made).unwrap(), Removed::Launch);
        text.lines().map(|line| line.trim().to_owned()).collect()
    }

    /// Whether this session lets the backend prepare a launch at all.
    fn can_prepare(&mut self) -> bool {
        let first = launch("exit 0");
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

/// A case with the capabilities `names`.
fn with(names: &[&str], fixture: bool) -> Case {
    Case {
        capabilities: names.iter().map(|name| name.to_string()).collect(),
        fixture,
    }
}

/// The shell of a launch starts a child shell only with `registryRead`:
/// with it the child's exit code comes back, without it the start is
/// refused with error 5.
fn the_shell_starts_a_child_only_with_registry_read(bench: &mut Bench) {
    let script = "cmd /c exit 3 & echo child=!errorlevel!";
    let bare = bench.run(with(&[], false), script, None);
    assert_eq!(bare, ["Access is denied.", "child=5"]);
    let reading = bench.run(with(&["registryRead"], false), script, None);
    assert_eq!(reading, ["child=3"]);
    let other = bench.run(with(&["lpacAppExperience"], false), script, None);
    assert_eq!(
        other,
        ["Access is denied.", "child=5"],
        "another capability"
    );
}

/// The fixture's rows named `prefix`, joined for a message.
fn rows(lines: &[String], prefix: &str) -> Vec<String> {
    let named = lines.iter().filter(|line| line.starts_with(prefix));
    named.cloned().collect()
}

/// With no shell in between, `CreateProcessW` by full path is refused in a
/// launch without `registryRead` (error 5, `STATUS_ACCESS_DENIED`) and
/// works in one with it, for the fixture itself and for a System32 program;
/// a child started there finds itself in the launch's package and in a job.
fn create_process_is_refused_without_registry_read(bench: &mut Bench, fixture: &Path) {
    let bare = bench.run(with(&[], true), "", Some(fixture));
    eprintln!("spawn-diag, no capability: {bare:?}");
    let refused = "refused,error:5,status:0xc0000022";
    let expected = ["self", "boundary", "system"].map(|row| format!("spawn.{row}={refused}"));
    assert_eq!(rows(&bare, "spawn."), expected);
    let reading = bench.run(with(&["registryRead"], true), "", Some(fixture));
    eprintln!("spawn-diag, registryRead: {reading:?}");
    // `spawn.boundary` is the child's own answer: exit 0 says it found
    // itself in the launch's package and in a job.
    let started = ["self", "boundary", "system"].map(|row| format!("spawn.{row}=started,exit:0"));
    assert_eq!(rows(&reading, "spawn."), started);
}

#[test]
fn a_contained_launch_starts_children_only_with_registry_read() {
    let dir = tempfile::tempdir().unwrap();
    let case = Arc::new(Mutex::new(Case::default()));
    let planner = Cases {
        root: dir.path().to_owned(),
        case: case.clone(),
    };
    let host = WindowsHost::new(planner).unwrap();
    let root = dir.path().to_owned();
    let mut bench = Bench { host, root, case };
    if !bench.can_prepare() {
        eprintln!("another program made this session's window station: NOTHING was checked");
        return;
    }
    the_shell_starts_a_child_only_with_registry_read(&mut bench);
    match std::env::var_os(FIXTURE) {
        Some(fixture) => {
            create_process_is_refused_without_registry_read(&mut bench, Path::new(&fixture))
        }
        None => eprintln!("{FIXTURE} is not set: CreateProcessW without a shell was NOT checked"),
    }
}
