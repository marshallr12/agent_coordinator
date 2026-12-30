//! Drives the Windows backend through the `HostRuntime` interface the live
//! loop uses: prepare, start, observe, request_stop, terminate, recover and
//! cleanup, with the identities each returns.
//!
//! One process can hold one launcher, so this is a single test, and what the
//! runner service logs is tested in a child process. Where
//! another program already made the logon session's window station, the
//! backend must refuse to prepare, and the test checks that instead.
#![cfg(windows)]

mod support;

use agentc_supervisor::config::Config;
use agentc_supervisor::host_runtime::windows::desktop::StationNotOurs;
use agentc_supervisor::host_runtime::windows::job::Limits;
use agentc_supervisor::host_runtime::windows::launcher::{LaunchSpec, STOP_MARKER};
use agentc_supervisor::host_runtime::windows::process::Command;
use agentc_supervisor::host_runtime::windows::runner_service::Log;
use agentc_supervisor::host_runtime::windows::{Planner, WindowsHost};
use agentc_supervisor::host_runtime::{HostRuntime, Observation, Recovery, Removed, StartIntent};
use agentc_supervisor::run_loop::lease::Lease;
use agentc_supervisor::run_loop::record::LaunchRecord;
use agentc_supervisor::run_loop::{Launch, Suggestion};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Plans `cmd /d /c <script>` for every launch, with its directories and
/// log below `root`. The script comes from the launch's task id, and the
/// job's bounds are whatever `limits` holds when the launch is prepared.
struct Scripted {
    root: PathBuf,
    limits: Arc<Mutex<Limits>>,
}

/// The bounds of a launch that is not meant to meet them.
const ROOMY: Limits = Limits {
    processes: 8,
    process_memory_mb: 256,
    job_memory_mb: 512,
    cpu_percent: 0,
    stop_when_exceeded: false,
};
/// Names a built probe fixture (`deploy/agentc/windows-probe-fixture`),
/// whose `memhog` mode the memory-bound cases run.
const FIXTURE: &str = "AGENTC_TEST_PROBE_FIXTURE";
/// How often each memory case runs: Windows does not guarantee the job
/// message the stop depends on, so one arrival proves little.
const REPEATS: usize = 20;

impl Planner for Scripted {
    fn plan(&self, launch: &Launch) -> anyhow::Result<(LaunchSpec, Command)> {
        let base = self.root.join(launch.session_id.to_string());
        let windows = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
        let spec = LaunchSpec {
            profile: format!("agentc.test.{}", launch.session_id.simple()),
            less_privileged: true,
            capabilities: vec!["registryRead".into()],
            limits: *self.limits.lock().unwrap(),
            control: base.with_extension("control"),
            work: base.with_extension("work"),
        };
        let interpreter = format!("{windows}\\System32\\cmd.exe");
        let script = launch.suggestion.task.clone();
        let command = Command {
            argv: vec![interpreter, "/d".into(), "/c".into(), script],
            directory: spec.work.clone(),
            environment: BTreeMap::from([
                ("SystemRoot".to_owned(), windows),
                ("LOCALAPPDATA".to_owned(), std::env::var("LOCALAPPDATA")?),
            ]),
            output: base.with_extension("log"),
        };
        Ok((spec, command))
    }
}

/// A launch whose task id is the script to run.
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

/// The record the loop would save for `launch` from `intent`.
fn record(launch: &Launch, intent: &StartIntent) -> LaunchRecord {
    let lease = Lease {
        attempt: "a1".into(),
        generation: 1,
        renew_after_seconds: 60,
        progress_age_ms: 0,
    };
    LaunchRecord::new(launch, &lease, intent, 0)
}

#[test]
fn the_loop_interface_runs_stops_and_recovers_a_contained_launch() {
    let dir = tempfile::tempdir().unwrap();
    let limits = Arc::new(Mutex::new(ROOMY));
    let planner = Scripted {
        root: dir.path().to_owned(),
        limits: limits.clone(),
    };
    let mut host = WindowsHost::new(planner).unwrap();
    assert!(host.account_sid().starts_with("S-1-5-"));
    let quick = launch("exit 3");
    let intent = match host.prepare(&quick) {
        Ok(intent) => intent,
        Err(error) => {
            assert!(
                error.downcast_ref::<StationNotOurs>().is_some(),
                "{error:#}"
            );
            eprintln!("another program made this session's window station; refusal checked");
            assert!(host.start(&quick).is_err());
            let left = std::fs::read_dir(dir.path()).unwrap().count();
            assert_eq!(left, 0, "a refused prepare leaves no launch directory");
            assert_eq!(host.cleanup(&quick).unwrap(), Removed::Nothing);
            return;
        }
    };
    intent_names_the_launch(&intent);
    runs_to_its_exit(&mut host, &quick, &intent);
    is_stopped_and_judged(&mut host, dir.path());
    *limits.lock().unwrap() = ROOMY;
    survives_its_process_bound_when_not_asked_to_stop(&mut host);
    *limits.lock().unwrap() = Limits {
        stop_when_exceeded: true,
        ..ROOMY
    };
    is_stopped_for_its_process_bound(&mut host);
    let Some(fixture) = built_fixture() else {
        eprintln!("{FIXTURE} is not set: the memory bounds were NOT checked");
        return;
    };
    for (bound, process_mb, job_mb) in [("process_memory", 128, 1024), ("job_memory", 1024, 128)] {
        *limits.lock().unwrap() = Limits {
            process_memory_mb: process_mb,
            job_memory_mb: job_mb,
            stop_when_exceeded: true,
            ..ROOMY
        };
        for round in 0..REPEATS {
            is_stopped_for_a_memory_bound(&mut host, dir.path(), &fixture, (bound, round));
        }
    }
    eprintln!("memory bounds: {REPEATS} of {REPEATS} launches stopped at each bound");
}

/// The service's log holds its own lines and the launcher's, each once: the
/// launch stopped for a limit is named there with the limit.
#[test]
fn a_launch_stopped_for_a_limit_is_named_in_the_service_s_log() {
    support::in_a_new_session("limit");
}

/// The child process of the test above, its window station its own.
#[test]
#[ignore = "started by the test above in a new logon session"]
fn child_in_a_new_logon_session() {
    support::child_main(|_| logs_the_limit());
}

/// Opens the runner service's log, as the service does, runs a launch over
/// its process bound and returns the log, once it was checked.
fn logs_the_limit() -> String {
    let dir = tempfile::tempdir().unwrap();
    let mut log = Log::open(dir.path());
    log.line("running");
    let limits = Limits {
        stop_when_exceeded: true,
        ..ROOMY
    };
    let planner = Scripted {
        root: dir.path().to_owned(),
        limits: Arc::new(Mutex::new(limits)),
    };
    is_stopped_for_its_process_bound(&mut WindowsHost::new(planner).unwrap());
    let said = std::fs::read_to_string(dir.path().join("service.log")).unwrap();
    let naming = |text: &str| said.lines().filter(|line| line.contains(text)).count();
    assert_eq!(naming("running"), 1, "{said}");
    assert_eq!(naming("exceeded processes; it is stopped"), 1, "{said}");
    said
}

/// The built fixture's path; `None` when no fixture is named.
fn built_fixture() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os(FIXTURE)?))
}

/// A launch whose first command asks for far more memory than `bound`
/// allows (the fixture's `memhog` commits 64 MiB chunks until refused and
/// then exits) and which then spins is killed by a look, and the host
/// names `bound` among what it ran into. The fixture is copied into the
/// launch's own work directory, the one place the launch may run it from.
fn is_stopped_for_a_memory_bound(
    host: &mut WindowsHost<Scripted>,
    root: &Path,
    fixture: &Path,
    (bound, round): (&str, usize),
) {
    let hungry = launch("fixture.exe memhog 4096 & for /l %i in () do @rem");
    host.prepare(&hungry).unwrap();
    let base = root.join(hungry.session_id.to_string());
    std::fs::copy(fixture, base.with_extension("work").join("fixture.exe")).unwrap();
    host.start(&hungry).unwrap();
    let code = exit_code(host, &hungry, 30);
    let exceeded = host.exceeded(&hungry);
    let out = std::fs::read_to_string(base.with_extension("log")).unwrap_or_default();
    let said = format!("{bound} round {round}: exit {code:?}, exceeded {exceeded:?}, log {out:?}");
    assert_eq!(code, Some(1), "killed, not exited: {said}");
    assert!(exceeded.iter().any(|b| b == bound), "{said}");
    assert_eq!(host.cleanup(&hungry).unwrap(), Removed::Launch);
}
/// A launch that runs into its process bound without asking to be stopped
/// goes on: the host names the bound and kills nothing, as the containment
/// probes need. The nest of shells unwinds and the script exits by itself.
fn survives_its_process_bound_when_not_asked_to_stop(host: &mut impl HostRuntime) {
    let nest = "cmd /c ".repeat(10);
    let greedy = launch(&format!("{nest}exit 0 & exit 7"));
    host.prepare(&greedy).unwrap();
    host.start(&greedy).unwrap();
    assert_eq!(exit_code(host, &greedy, 30), Some(7), "its own exit");
    assert_eq!(host.exceeded(&greedy), ["processes"]);
    assert_eq!(host.cleanup(&greedy).unwrap(), Removed::Launch);
}

/// A launch that starts more processes than its job allows (8) is killed by
/// the look that finds out, and the host names the bound. The script nests
/// ten shells, then spins: Windows ends the shell past the bound, the nest
/// unwinds, and the root would run for ever if it were not stopped.
fn is_stopped_for_its_process_bound(host: &mut impl HostRuntime) {
    let nest = "cmd /c ".repeat(10);
    let greedy = launch(&format!("{nest}exit 0 & for /l %i in () do @rem"));
    host.prepare(&greedy).unwrap();
    assert_eq!(host.exceeded(&greedy), Vec::<String>::new());
    host.start(&greedy).unwrap();
    assert_eq!(host.cpu_ms(&greedy), None, "not looked at yet");
    assert_eq!(exit_code(host, &greedy, 30), Some(1), "killed, not exited");
    assert_eq!(host.exceeded(&greedy), ["processes"]);
    assert!(host.cpu_ms(&greedy).is_some(), "its job's processor time");
    assert_eq!(host.cleanup(&greedy).unwrap(), Removed::Launch);
}

/// The intent carries what identifies the launch before it starts.
fn intent_names_the_launch(intent: &StartIntent) {
    let container = intent.container.as_deref().unwrap();
    assert!(container.starts_with("S-1-15-2-"), "{container}");
    assert!(intent.job.as_deref().unwrap().starts_with("runner:"));
    assert!(intent.executable.as_deref().unwrap().ends_with("cmd.exe"));
    assert_eq!(intent.boot_id, "");
}

/// A launch that exits by itself reports its code, and cleanup removes its
/// directories.
fn runs_to_its_exit(host: &mut impl HostRuntime, quick: &Launch, intent: &StartIntent) {
    let mut saved = record(quick, intent);
    assert_eq!(saved.job, intent.job);
    assert_eq!(host.recover(&saved, 0), Recovery::MayBeRunning);
    let identity = host.start(quick).unwrap();
    saved.identify(&identity);
    assert!(identity.pid > 0 && identity.started.unwrap() > 0);
    assert_eq!(exit_code(host, quick, 30), Some(3));
    assert_eq!(host.cleanup(quick).unwrap(), Removed::Launch);
    assert_eq!(
        host.cleanup(quick).unwrap(),
        Removed::Nothing,
        "already gone"
    );
}

/// A launch that never exits is asked to stop (the marker appears), is
/// terminated, reports an exit, and is then judged from its saved record.
fn is_stopped_and_judged(host: &mut impl HostRuntime, root: &Path) {
    let spin = launch("for /l %i in () do @rem");
    let intent = host.prepare(&spin).unwrap();
    let mut saved = record(&spin, &intent);
    saved.identify(&host.start(&spin).unwrap());
    assert_eq!(host.observe(&spin), Observation::Running);
    host.request_stop(&spin);
    let base = root.join(spin.session_id.to_string());
    let control = base.with_extension("control");
    assert!(control.join(STOP_MARKER).is_file());
    host.terminate(&spin);
    assert!(exit_code(host, &spin, 10).is_some());
    host.cleanup(&spin).unwrap();
    assert!(!control.exists());
    // The launch is gone but this process, its job owner, still runs.
    assert_eq!(host.recover(&saved, 0), Recovery::MayBeRunning);
    saved.job = Some("runner:4294967281:1".into());
    assert_eq!(host.recover(&saved, 0), Recovery::Ended);
}
