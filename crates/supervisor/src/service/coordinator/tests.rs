use super::*;
use crate::config::Config;
use crate::run_loop::Suggestion;
use crate::service::interrupt::{OVERDUE, STOPPING};
use crate::service::lifecycle::{Request, Signal};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::Path;
use std::sync::Mutex;
use std::time::Instant;

/// A coordinator whose `next` and task details are fixed, recording the
/// projects it was asked about.
#[derive(Default)]
pub(super) struct FakeApi {
    pub(super) next: Value,
    pub(super) detail: Option<Value>,
    pub(super) asked: Mutex<Vec<String>>,
}

impl Api for FakeApi {
    fn next(&self, project: &str, exclude: &[String]) -> Result<Value> {
        let asked = format!("next {project} {}", exclude.join(","));
        self.asked.lock().unwrap().push(asked);
        Ok(self.next.clone())
    }

    fn task(&self, project: &str, task: &str) -> Result<Value> {
        self.asked
            .lock()
            .unwrap()
            .push(format!("task {project} {task}"));
        self.detail.clone().context("the detail could not be read")
    }
}

/// A CLI that answers each call with the next queued output (success with
/// `{}` when none is left) and records the calls.
#[derive(Default)]
pub(super) struct FakeCli {
    pub(super) answers: RefCell<VecDeque<CliOutput>>,
    pub(super) calls: RefCell<Vec<(String, Vec<String>, String)>>,
}

impl FakeCli {
    pub(super) fn answering(answers: Vec<CliOutput>) -> Self {
        Self {
            answers: RefCell::new(answers.into()),
            ..Self::default()
        }
    }

    /// The commands run, by their first argument.
    pub(super) fn commands(&self) -> Vec<String> {
        self.calls.borrow().iter().map(|c| c.1[0].clone()).collect()
    }
}

impl Cli for FakeCli {
    fn run(&self, session: &str, args: &[String], input: &[u8]) -> Result<CliOutput> {
        let input = String::from_utf8_lossy(input).into_owned();
        (self.calls.borrow_mut()).push((session.to_owned(), args.to_vec(), input));
        let ok = || ok(json!({}));
        Ok(self.answers.borrow_mut().pop_front().unwrap_or_else(ok))
    }
}

pub(super) fn ok(body: Value) -> CliOutput {
    CliOutput {
        code: Some(0),
        stdout: serde_json::to_vec(&body).unwrap(),
        stderr: Vec::new(),
    }
}

pub(super) fn refused(code: i32, error: &str) -> CliOutput {
    let body = json!({"error": {"code": error, "message": "refused"}});
    CliOutput {
        code: Some(code),
        ..ok(body)
    }
}

/// A `claim --json` answer for attempt `a1` at `generation`.
pub(super) fn claimed(generation: u64) -> Value {
    let attempt = json!({"id": "a1", "generation": generation,
                         "expires_at": "2026-11-26T02:00:00Z",
                         "last_progress_at": "2026-11-26T01:00:00Z"});
    json!({"data": {"claim": {"attempt": attempt, "lease_remaining_ms": 3_600_000},
                    "renew_after_seconds": 60}})
}

pub(super) fn launch() -> Launch {
    let suggestion = Suggestion {
        task: "t1".into(),
        revision: 3,
        title: String::new(),
    };
    Launch::plan(&Config::default(), "p1", suggestion)
}

pub(super) fn lease() -> Lease {
    Lease::parse(&claimed(2)).unwrap()
}

/// Work over `api` and `cli`, with a ledger in `dir`.
pub(super) fn work(
    dir: &tempfile::TempDir,
    api: FakeApi,
    cli: FakeCli,
) -> CoordinatorWork<FakeApi, FakeCli> {
    let ledger = Ledger::at(&dir.path().join("ledger.jsonl"));
    CoordinatorWork::new("p1", Arc::new(api), cli, ledger)
}

/// The ledger's event names.
pub(super) fn events(work: &CoordinatorWork<FakeApi, FakeCli>) -> Vec<String> {
    let names = work.ledger.events().into_iter();
    names
        .map(|e| e["event"].as_str().unwrap().to_owned())
        .collect()
}

#[test]
fn settings_are_off_by_default_and_an_enabled_coordinator_needs_https_a_project_and_a_fixture() {
    let defaults = CoordinatorSettings::default();
    assert!(!defaults.enabled);
    defaults.validate(false).unwrap();
    let good = CoordinatorSettings {
        enabled: true,
        service_url: "https://agents.example.com".into(),
        project_id: "p1".into(),
        fixture: vec!["probe.exe".into()],
        ..defaults.clone()
    };
    good.validate(false).unwrap();
    let plain = CoordinatorSettings {
        service_url: "http://agents.example.com".into(),
        ..good.clone()
    };
    assert!(plain.validate(false).is_err());
    let no_project = CoordinatorSettings {
        project_id: String::new(),
        ..good.clone()
    };
    assert!(no_project.validate(false).is_err());
    let no_fixture = CoordinatorSettings {
        fixture: Vec::new(),
        ..good
    };
    assert!(no_fixture.validate(false).is_err());
    no_fixture.validate(true).unwrap();
}

#[test]
fn the_credential_binding_and_cli_state_live_in_the_protected_directory() {
    let settings = CoordinatorSettings::default();
    let directory = &settings.directory;
    assert_eq!(settings.credentials(), directory.join("credentials.toml"));
    assert_eq!(settings.binding_file(), directory.join("binding.toml"));
    assert_eq!(settings.state(), directory.join("state"));
}

#[test]
fn next_asks_the_project_leaving_the_hosts_holds_out() {
    let dir = tempfile::tempdir().unwrap();
    let api = FakeApi {
        next: json!({"action": null}),
        ..FakeApi::default()
    };
    let mut work = work(&dir, api, FakeCli::default());
    assert_eq!(Work::project(&work), "p1");
    let held = ["t7".to_owned(), "t8".to_owned()];
    assert_eq!(work.next(&held).unwrap(), json!({"action": null}));
    assert_eq!(*work.api.asked.lock().unwrap(), ["next p1 t7,t8"]);
}

#[test]
fn a_claim_connects_the_launchs_own_session_then_claims_at_the_suggested_revision() {
    let dir = tempfile::tempdir().unwrap();
    let cli = FakeCli::answering(vec![ok(json!({})), ok(claimed(1))]);
    let mut work = work(&dir, FakeApi::default(), cli);
    let launch = launch();
    let lease = work.claim(&launch).unwrap();
    assert_eq!((lease.attempt.as_str(), lease.generation), ("a1", 1));
    let calls = work.cli.calls.borrow();
    let session = launch.session_id.to_string();
    assert!(calls.iter().all(|call| call.0 == session));
    assert_eq!(
        calls[0].1,
        ["connect", "--harness=agentc-supervisor-windows"]
    );
    assert_eq!(calls[1].1, ["claim", "--task=t1", "--revision=3"]);
    drop(calls);
    assert_eq!(events(&work), ["claim"]);
}

#[test]
fn a_refused_claim_fails_and_records_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let cli = FakeCli::answering(vec![ok(json!({})), refused(5, "task_revision_conflict")]);
    let mut work = work(&dir, FakeApi::default(), cli);
    let error = work.claim(&launch()).unwrap_err().to_string();
    assert!(error.contains("task_revision_conflict"), "{error}");
    assert!(events(&work).is_empty());
}

#[test]
fn a_renewal_returns_the_new_lease() {
    let dir = tempfile::tempdir().unwrap();
    let mut work = work(
        &dir,
        FakeApi::default(),
        FakeCli::answering(vec![ok(claimed(2))]),
    );
    let renewed = work.renew(&launch(), &lease()).unwrap();
    assert_eq!(renewed.generation, 2);
    assert_eq!(
        work.cli.calls.borrow()[0].1,
        ["renew", "--attempt=a1", "--generation=2"]
    );
    assert_eq!(events(&work), ["renew"]);
}

#[test]
fn a_renewal_refused_for_good_ends_the_attempt_with_its_state() {
    let dir = tempfile::tempdir().unwrap();
    let api = FakeApi {
        detail: Some(json!({"attempts": [{"id": "a1", "state": "expired", "generation": 2}]})),
        ..FakeApi::default()
    };
    let cli = FakeCli::answering(vec![refused(5, "lease_expired")]);
    let mut work = work(&dir, api, cli);
    let error = work.renew(&launch(), &lease()).unwrap_err();
    let ended = error.downcast_ref::<AttemptEnded>().unwrap();
    assert_eq!(ended.code, "lease_expired");
    assert_eq!(ended.state.as_deref(), Some("expired"));
}

#[test]
fn a_transient_renewal_failure_is_an_ordinary_error() {
    let dir = tempfile::tempdir().unwrap();
    let cli = FakeCli::answering(vec![refused(7, "transport_failure")]);
    let mut work = work(&dir, FakeApi::default(), cli);
    let error = work.renew(&launch(), &lease()).unwrap_err();
    assert!(error.downcast_ref::<AttemptEnded>().is_none());
    assert!(work.api.asked.lock().unwrap().is_empty());
}

#[test]
fn the_attempt_state_is_read_from_the_task_and_once_more_when_unreadable() {
    let dir = tempfile::tempdir().unwrap();
    let api = FakeApi {
        detail: Some(json!({"attempts": [{"id": "a1", "state": "released", "generation": 2}]})),
        ..FakeApi::default()
    };
    let mut work = work(&dir, api, FakeCli::default());
    let state = work.attempt_state(&launch(), &lease());
    assert_eq!(state.as_deref(), Some("released"));
    let mut unreadable = super::tests::work(&dir, FakeApi::default(), FakeCli::default());
    assert_eq!(unreadable.attempt_state(&launch(), &lease()), None);
    assert_eq!(unreadable.api.asked.lock().unwrap().len(), 2);
}

#[test]
fn a_release_checkpoints_the_summary_then_releases() {
    let dir = tempfile::tempdir().unwrap();
    let mut work = work(&dir, FakeApi::default(), FakeCli::default());
    let launch = launch();
    work.release(&launch, &lease(), "fixture exited 0").unwrap();
    assert_eq!(work.cli.commands(), ["checkpoint", "release", "session"]);
    let calls = work.cli.calls.borrow();
    let expected = ["checkpoint", "--attempt=a1", "--generation=2", "--input=-"];
    assert_eq!(calls[0].1, expected);
    let checkpoint: Value = serde_json::from_str(&calls[0].2).unwrap();
    assert_eq!(checkpoint["summary"], "fixture exited 0");
    let release: Value = serde_json::from_str(&calls[1].2).unwrap();
    assert_eq!(release, json!({"summary": "fixture exited 0"}));
    // The launch's own session is closed once its attempt is released.
    assert_eq!(calls[2].0, launch.session_id.to_string());
    assert_eq!(calls[2].1, ["session", "close", "--yes"]);
    drop(calls);
    assert_eq!(events(&work), ["checkpoint", "release", "session_close"]);
    let closed = &work.ledger.events()[2];
    assert_eq!(
        (&closed["close"], &closed["ok"]),
        (&json!("closed"), &json!(true))
    );
}

#[test]
fn a_refused_checkpoint_still_releases_and_a_conflict_counts_as_released() {
    let dir = tempfile::tempdir().unwrap();
    let cli = FakeCli::answering(vec![
        refused(5, "attempt_not_active"),
        refused(5, "attempt_not_active"),
    ]);
    let mut work = work(&dir, FakeApi::default(), cli);
    work.release(&launch(), &lease(), "drained").unwrap();
    assert_eq!(work.cli.commands(), ["checkpoint", "release", "session"]);
    let ledger = work.ledger.events();
    assert_eq!(
        (ledger[0]["ok"].clone(), ledger[1]["ended"].clone()),
        (json!(false), json!(true))
    );
}

#[test]
fn any_other_release_failure_is_an_error_and_keeps_the_session_for_the_next_try() {
    let dir = tempfile::tempdir().unwrap();
    let cli = FakeCli::answering(vec![ok(json!({})), refused(7, "transport_failure")]);
    let mut work = work(&dir, FakeApi::default(), cli);
    assert!(work.release(&launch(), &lease(), "x").is_err());
    assert_eq!(events(&work), ["checkpoint"]);
    assert_eq!(work.cli.commands(), ["checkpoint", "release"]);
}

#[test]
fn a_release_in_a_session_that_was_closed_after_an_earlier_one_counts_as_made() {
    let dir = tempfile::tempdir().unwrap();
    let closed = || refused(3, "session_closed");
    let mut work = work(
        &dir,
        FakeApi::default(),
        FakeCli::answering(vec![closed(), closed()]),
    );
    work.release(&launch(), &lease(), "x").unwrap();
    assert_eq!(work.ledger.events()[1]["ended"], true);
    // Any other refusal of the session leaves the release to be made.
    let other = refused(3, "authentication_required");
    let answers = vec![other.clone(), other];
    let mut work = super::tests::work(&dir, FakeApi::default(), FakeCli::answering(answers));
    assert!(work.release(&launch(), &lease(), "x").is_err());
}

/// Releases with a CLI whose `session close` runs answer `closes` in turn,
/// returning what the release returned, the commands run and the ledger's
/// session-close event.
fn closed_with(closes: Vec<CliOutput>) -> (Result<()>, Vec<String>, Value) {
    let dir = tempfile::tempdir().unwrap();
    let mut answers = vec![ok(json!({})), ok(json!({}))];
    answers.extend(closes);
    let mut work = work(&dir, FakeApi::default(), FakeCli::answering(answers));
    let released = work.release(&launch(), &lease(), "fixture exited 0");
    let ledger = work.ledger.events();
    let close = ledger.iter().find(|e| e["event"] == "session_close");
    (
        released,
        work.cli.commands(),
        close.cloned().unwrap_or_default(),
    )
}

#[test]
fn a_session_close_that_fails_is_recorded_and_leaves_the_release_standing() {
    let token = "leaked-token-value";
    let quoted = format!("could not close with {token}");
    let body = json!({"error": {"code": "session_closed", "message": quoted}});
    let failure = CliOutput {
        stderr: quoted.into_bytes(),
        ..refused(3, "session_closed")
    };
    let failure = CliOutput {
        stdout: serde_json::to_vec(&body).unwrap(),
        ..failure
    };
    let (released, commands, close) = closed_with(vec![failure]);
    released.unwrap();
    assert_eq!(commands, ["checkpoint", "release", "session"]);
    assert_eq!(
        (&close["close"], &close["ok"]),
        (&json!("failed"), &json!(false))
    );
    assert!(!close.to_string().contains(token), "{close}");
}

#[test]
fn a_session_with_no_saved_state_has_nothing_to_close() {
    let (released, commands, close) = closed_with(vec![refused(2, "local_session_missing")]);
    released.unwrap();
    assert_eq!(commands, ["checkpoint", "release", "session"]);
    let outcome = (&close["close"], &close["ok"]);
    assert_eq!(outcome, (&json!("nothing_to_close"), &json!(true)));
    let (_, _, usage) = closed_with(vec![refused(2, "invalid_arguments")]);
    assert_eq!(
        usage["close"], "failed",
        "exit 2 alone is not a missing session"
    );
}

#[test]
fn a_close_whose_response_was_lost_is_asked_once_more() {
    let lost = || refused(7, "transport_failure");
    let (released, commands, close) = closed_with(vec![lost(), ok(json!({}))]);
    released.unwrap();
    assert_eq!(commands, ["checkpoint", "release", "session", "session"]);
    assert_eq!(close["close"], "closed");
    let (released, commands, close) = closed_with(vec![lost(), lost()]);
    released.unwrap();
    assert_eq!(commands.len(), 4, "asked twice, never more");
    assert_eq!(close["close"], "failed");
}

#[test]
fn the_authority_reader_reports_the_attempts_state_and_generation_and_fails_closed() {
    let api = FakeApi {
        detail: Some(json!({"attempts": [{"id": "a1", "state": "active", "generation": 4}]})),
        ..FakeApi::default()
    };
    let reader = Reader::new("p1", Arc::new(api));
    let view = reader.read("t1", "a1").unwrap().unwrap();
    assert_eq!((view.state.as_str(), view.generation), ("active", 4));
    assert_eq!(reader.read("t1", "a9").unwrap(), None);
    assert_eq!(
        *reader.api.asked.lock().unwrap(),
        ["task p1 t1", "task p1 t1"]
    );
    let unreadable = Reader::new("p1", Arc::new(FakeApi::default()));
    assert!(unreadable.read("t1", "a1").is_err());
}

#[test]
fn a_summary_is_cut_to_what_the_service_accepts_on_a_character_boundary() {
    assert_eq!(bounded("short"), "short");
    let long = "é".repeat(MAX_SUMMARY);
    let cut = bounded(&long);
    assert!(cut.len() <= MAX_SUMMARY && cut.len() >= MAX_SUMMARY - 1);
    assert!(cut.chars().all(|c| c == 'é'));
}

#[test]
fn the_credential_is_read_for_the_configured_origin_and_the_binding_written_beside_it() {
    let dir = tempfile::tempdir().unwrap();
    let settings = CoordinatorSettings {
        enabled: true,
        service_url: "https://agents.example.com".into(),
        project_id: "p1".into(),
        directory: dir.path().to_owned(),
        ..CoordinatorSettings::default()
    };
    let text = "[[credentials]]\norigin = \"https://other.example.com\"\ntoken = \"wrong-token\"\n\
                [[credentials]]\norigin = \"https://agents.example.com\"\ntoken = \"secret-token\"\n";
    std::fs::write(settings.credentials(), text).unwrap();
    let access = Access::open(&settings).unwrap();
    let binding = std::fs::read_to_string(settings.binding_file()).unwrap();
    assert_eq!(Binding::parse(&binding).unwrap(), settings.binding());
    let cli = access.cli(&settings);
    for shown in [format!("{access:?}"), format!("{cli:?}")] {
        assert!(!shown.contains("secret-token"), "{shown}");
    }
    let command = cli.command("s1", &["renew".to_owned()]);
    let token = command
        .get_envs()
        .find(|(k, _)| *k == "AGENT_COORDINATOR_TOKEN");
    assert_eq!(
        token.and_then(|(_, v)| v),
        Some(std::ffi::OsStr::new("secret-token"))
    );
}

#[test]
fn a_cli_child_gets_the_global_arguments_and_only_the_kept_variables_and_credential() {
    let dir = tempfile::tempdir().unwrap();
    let settings = CoordinatorSettings {
        service_url: "https://agents.example.com".into(),
        project_id: "p1".into(),
        directory: dir.path().to_owned(),
        ..CoordinatorSettings::default()
    };
    let text = "[[credentials]]\norigin = \"https://agents.example.com\"\ntoken = \"t\"\n";
    std::fs::write(settings.credentials(), text).unwrap();
    let cli = Access::open(&settings).unwrap().cli(&settings);
    let command = cli.command("s1", &["claim".to_owned()]);
    let args: Vec<String> = command
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    let state = format!("--state-dir={}", settings.state().display());
    let binding = format!("--repo-config={}", settings.binding_file().display());
    assert_eq!(args, ["--json", "--session=s1", &state, &binding, "claim"]);
    let names: Vec<String> = command
        .get_envs()
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    let allowed = |name: &String| {
        access::KEPT.contains(&name.as_str()) || name.starts_with("AGENT_COORDINATOR_")
    };
    assert!(names.iter().all(allowed), "{names:?}");
    assert!(names.contains(&"AGENT_COORDINATOR_ORIGIN".to_owned()));
}

/// Settings for `https://agents.example.com` whose protected directory is
/// `dir`, holding an implementer credential with token `implementer-token`.
fn with_implementer(dir: &tempfile::TempDir) -> CoordinatorSettings {
    let settings = CoordinatorSettings {
        service_url: "https://agents.example.com".into(),
        project_id: "p1".into(),
        directory: dir.path().to_owned(),
        ..CoordinatorSettings::default()
    };
    std::fs::write(settings.credentials(), credential("implementer-token")).unwrap();
    settings
}

/// A credentials file holding `token` for `https://agents.example.com`.
fn credential(token: &str) -> String {
    format!("[[credentials]]\norigin = \"https://agents.example.com\"\ntoken = \"{token}\"\n")
}

#[test]
fn the_reviewer_credential_and_its_cli_state_live_below_reviewer() {
    let settings = CoordinatorSettings::default();
    let reviewer = settings.directory.join("reviewer");
    assert_eq!(
        settings.reviewer_credentials(),
        reviewer.join("credentials.toml")
    );
    assert_eq!(settings.reviewer_state(), reviewer.join("state"));
}

#[test]
fn without_a_reviewer_credential_there_is_no_reviewer_access() {
    let dir = tempfile::tempdir().unwrap();
    let settings = with_implementer(&dir);
    let access = Access::open(&settings).unwrap();
    assert!(access.reviewer_api().unwrap().is_none());
    assert!(access.reviewer_cli(&settings).is_none());
    assert_eq!(access.known_credentials(), ["implementer-token"]);
}

#[test]
fn a_reviewer_credential_gets_its_own_cli_state_and_gate_and_is_never_shown() {
    let dir = tempfile::tempdir().unwrap();
    let settings = with_implementer(&dir);
    std::fs::create_dir(dir.path().join("reviewer")).unwrap();
    std::fs::write(
        settings.reviewer_credentials(),
        credential("reviewer-token"),
    )
    .unwrap();
    let access = Access::open(&settings).unwrap();
    assert!(access.reviewer_api().unwrap().is_some());
    let reviewer = access.reviewer_cli(&settings).unwrap();
    let command = reviewer.command("s1", &["show".to_owned()]);
    let arg = |prefix: &str| {
        let args = command.get_args().map(|a| a.to_string_lossy().into_owned());
        args.into_iter().find(|a| a.starts_with(prefix)).unwrap()
    };
    let state = format!("--state-dir={}", settings.reviewer_state().display());
    assert_eq!(arg("--state-dir="), state);
    let binding = format!("--repo-config={}", settings.binding_file().display());
    assert_eq!(arg("--repo-config="), binding);
    let token = command
        .get_envs()
        .find(|(k, _)| *k == "AGENT_COORDINATOR_TOKEN");
    let token = token.and_then(|(_, v)| v.map(|v| v.to_string_lossy().into_owned()));
    assert_eq!(token.as_deref(), Some("reviewer-token"));
    let implementer = access.cli(&settings);
    assert!(implementer.shares_gate_with(&access.cli(&settings)));
    assert!(implementer.shares_gate_with(&implementer.clone()));
    assert!(!implementer.shares_gate_with(&reviewer));
    let known = access.known_credentials();
    assert_eq!(known, ["implementer-token", "reviewer-token"]);
    for shown in [format!("{access:?}"), format!("{reviewer:?}")] {
        assert!(!shown.contains("-token"), "{shown}");
    }
}

#[test]
fn a_stop_while_a_run_waits_for_its_turn_keeps_the_cli_from_starting() {
    let dir = tempfile::tempdir().unwrap();
    let settings = CoordinatorSettings {
        cli: dir.path().join("no-such-cli"),
        ..with_implementer(&dir)
    };
    let cli = Access::open(&settings).unwrap().cli(&settings);
    let signal = Arc::new(Signal::default());
    let interrupt = Interrupt::by(signal.clone());
    let turn = cli.hold_gate();
    let refused = std::thread::scope(|scope| {
        let run = scope.spawn(|| {
            let limit = interrupt.letting_end(LATE_CLAIM);
            cli.run_within(&limit, "s1", &["claim".to_owned()], b"")
        });
        // Time for the run to reach its wait; the test holds without it too.
        std::thread::sleep(std::time::Duration::from_millis(300));
        signal.request(Request::Stop);
        drop(turn);
        run.join().unwrap().unwrap_err()
    });
    // A run that started would have failed on the missing program instead.
    assert_eq!(refused.to_string(), STOPPING);
}

/// A CLI in `dir` that notes each command it was run with in `runs` and
/// takes half a minute to answer.
fn slow_cli(dir: &Path) -> PathBuf {
    let runs = dir.join("runs");
    let (name, script) = if cfg!(windows) {
        let wait = "@ping -n 31 127.0.0.1 >nul";
        let line = format!("@echo %*>>\"{}\"\r\n{wait}\r\n", runs.display());
        ("slow.cmd", line)
    } else {
        let line = format!("echo \"$*\" >>'{}'\nsleep 30\n", runs.display());
        ("slow.sh", format!("#!/bin/sh\n{line}"))
    };
    let program = dir.join(name);
    std::fs::write(&program, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let all = std::fs::Permissions::from_mode(0o755);
        std::fs::set_permissions(&program, all).unwrap();
    }
    program
}

/// Asks `signal` to stop once a program has written to `runs`, or after
/// half a minute, and says when that was.
fn stop_once_it_runs(signal: &Arc<Signal>, runs: PathBuf) -> std::thread::JoinHandle<Instant> {
    let signal = signal.clone();
    std::thread::spawn(move || {
        let began = Instant::now();
        let written = || std::fs::metadata(&runs).is_ok_and(|file| file.len() > 0);
        while !written() && began.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(50));
        }
        signal.request(Request::Stop);
        Instant::now()
    })
}

/// Asks `signal` to stop a second from now.
fn stop_in_a_second(signal: &Arc<Signal>) -> std::thread::JoinHandle<()> {
    let signal = signal.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs(1));
        signal.request(Request::Stop);
    })
}

#[test]
fn a_stop_ends_a_connect_that_takes_long_and_no_claim_follows() {
    let dir = tempfile::tempdir().unwrap();
    let settings = CoordinatorSettings {
        cli: slow_cli(dir.path()),
        ..with_implementer(&dir)
    };
    std::fs::create_dir_all(settings.state()).unwrap();
    let access = Access::open(&settings).unwrap();
    let signal = Arc::new(Signal::default());
    let ledger = Ledger::at(&dir.path().join("ledger.jsonl"));
    let api = Arc::new(access.api().unwrap());
    let mut work = CoordinatorWork::new("p1", api, access.cli(&settings), ledger)
        .interrupted_by(Interrupt::by(signal.clone()));
    let asker = stop_once_it_runs(&signal, dir.path().join("runs"));
    let given_up = work.claim(&launch()).unwrap_err();
    let stopped = asker.join().unwrap();
    assert!(stopped.elapsed() < Duration::from_secs(10), "{given_up:#}");
    assert_eq!(given_up.to_string(), STOPPING);
    let runs = std::fs::read_to_string(dir.path().join("runs")).unwrap();
    assert_eq!(runs.lines().count(), 1, "{runs}");
    assert!(runs.contains("connect"), "{runs}");
}

#[test]
fn a_stop_ends_a_read_for_new_work_that_is_never_answered() {
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("https://{}", silent.local_addr().unwrap());
    let signal = Arc::new(Signal::default());
    let api = ServiceApi::of_origin(&origin).interrupted_by(Interrupt::by(signal.clone()));
    let began = Instant::now();
    let asker = stop_in_a_second(&signal);
    let given_up = api.next("p1", &[]).unwrap_err();
    asker.join().unwrap();
    assert_eq!(given_up.to_string(), STOPPING);
    let late = reviews::ReviewApi::read(&api, "p1", "tasks/t1").unwrap_err();
    assert_eq!(late.to_string(), OVERDUE, "it still had a little time");
    assert!(began.elapsed() < Duration::from_secs(10));
}

#[test]
fn a_read_of_an_attempt_that_is_never_answered_ends_at_its_limit() {
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let api = ServiceApi::of_origin(&format!("https://{}", silent.local_addr().unwrap()));
    let (began, patience) = (Instant::now(), Duration::from_millis(300));
    let given_up = api.task_within("p1", "t1", patience).unwrap_err();
    assert_eq!(
        given_up.to_string(),
        "the service did not answer within 300ms"
    );
    assert!(began.elapsed() < Duration::from_secs(5));
}

#[test]
fn a_reviewer_credential_that_cannot_be_used_refuses_without_quoting_it() {
    let dir = tempfile::tempdir().unwrap();
    let settings = with_implementer(&dir);
    std::fs::create_dir_all(settings.reviewer_credentials()).unwrap();
    let unreadable = format!("{:#}", Access::open(&settings).unwrap_err());
    assert!(unreadable.contains("reviewer"), "{unreadable}");
    std::fs::remove_dir(settings.reviewer_credentials()).unwrap();
    std::fs::write(
        settings.reviewer_credentials(),
        "token = \"leaked-value\" [",
    )
    .unwrap();
    let malformed = format!("{:#}", Access::open(&settings).unwrap_err());
    assert!(!malformed.contains("leaked-value"), "{malformed}");
    let other = "[[credentials]]\norigin = \"https://other.example.com\"\ntoken = \"t\"\n";
    std::fs::write(settings.reviewer_credentials(), other).unwrap();
    assert!(
        Access::open(&settings).is_err(),
        "no credential for the origin"
    );
}

#[test]
fn an_unreadable_or_invalid_credential_file_is_refused_without_quoting_it() {
    let dir = tempfile::tempdir().unwrap();
    let settings = CoordinatorSettings {
        service_url: "https://agents.example.com".into(),
        project_id: "p1".into(),
        directory: dir.path().to_owned(),
        ..CoordinatorSettings::default()
    };
    assert!(Access::open(&settings).is_err());
    std::fs::write(settings.credentials(), "token = \"leaked-value\" [").unwrap();
    let error = format!("{:#}", Access::open(&settings).unwrap_err());
    assert!(!error.contains("leaked-value"), "{error}");
    let other = "[[credentials]]\norigin = \"https://other.example.com\"\ntoken = \"t\"\n";
    std::fs::write(settings.credentials(), other).unwrap();
    assert!(Access::open(&settings).is_err());
}

#[test]
fn the_service_log_names_each_event_and_its_attempt_but_not_the_summary() {
    let fields = json!({"task": "t1", "session": "s1", "attempt": "a1", "generation": 2});
    assert_eq!(
        log_line("claim", &fields),
        "agentc-supervisor coordinator: claim task=t1 session=s1 attempt=a1 generation=2"
    );
    let mut checkpoint = fields.clone();
    checkpoint["ok"] = json!(false);
    assert!(log_line("checkpoint", &checkpoint).ends_with("generation=2 ok=false"));
    let mut release = fields;
    release["ended"] = json!(true);
    release["summary"] = json!("the launch exited with code 0");
    let line = log_line("release", &release);
    assert!(
        line.ends_with("attempt=a1 generation=2 ended=true"),
        "{line}"
    );
    assert!(!line.contains("exited"), "{line}");
}
