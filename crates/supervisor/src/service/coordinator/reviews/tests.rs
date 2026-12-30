//! A review driven through a fake coordinator, CLI and host.
use super::super::CliOutput;
use super::recovery::LeftBehind;
use super::*;
use crate::host_runtime::{LaunchIdentity, Recovery, Removed, StartIntent};
use crate::run_loop::RunConfig;
use crate::run_loop::record::LaunchRecord;
use crate::run_loop::review::{LeftReviews, ReviewOutcome};
use crate::run_loop::review_cost::ReviewLaunch;
use crate::service::lifecycle::{Request, Signal};
use std::cell::Cell;
use std::sync::Mutex;

/// The candidate ref of the offered submission.
const REFERENCE: &str = "refs/agent-coordinator/candidates/t1/l1";

/// What the fakes saw, in order.
type Seen = Arc<Mutex<Vec<String>>>;

/// The commit of the offered submission's candidate.
fn revision() -> String {
    "c".repeat(40)
}

/// A coordinator that offers one review of a submission naming
/// `reference` as its candidate.
struct Offers {
    reference: Value,
}

impl ReviewApi for Offers {
    fn next_review(&self, _project: &str, exclude: &[String]) -> Result<Value> {
        if exclude.contains(&"s1".to_owned()) {
            return Ok(json!({"action": null}));
        }
        let body = json!({"expected_submission_id": "s1",
            "expected_project_policy_revision": 3, "expected_workflow_policy_revision": 5});
        Ok(
            json!({"action": {"kind": "claim_review", "activity_id": "a1",
            "subject_task_id": "t1", "title": "A task", "call": {"body": body}}}),
        )
    }

    fn read(&self, _project: &str, path: &str) -> Result<Value> {
        match path {
            "tasks/t1/workflow" => Ok(json!({"submission": {"id": "s1",
                "candidate_ref": self.reference, "candidate_revision": revision(),
                "base_revision": "b".repeat(40)}})),
            "tasks/t1" => Ok(json!({"acceptance_criteria": ["It works"]})),
            "workflow-activities/a1" => {
                Ok(json!({"activity": {"current_attempt": {"id": "at9", "generation": 4}}}))
            }
            other => bail!("unexpected read of {other}"),
        }
    }
}

/// A CLI that records each run and answers a claim with `claim`.
struct Recording {
    seen: Seen,
    claim: Value,
    /// Whether a decision loses its answer: it is then held, and every
    /// other change refused, until `retry`.
    loses_decision: bool,
    held: Cell<bool>,
}

impl Recording {
    /// The exit code of `args` while a decision may be held.
    fn code(&self, args: &[String]) -> i32 {
        let decides = args.get(1).is_some_and(|name| name == "decide");
        if decides && self.loses_decision {
            self.held.set(true);
            return 7;
        }
        match args[0].as_str() {
            "retry" => i32::from(!self.held.take()) * 2,
            _ => i32::from(self.held.get()) * 2,
        }
    }
}

impl Cli for Recording {
    fn run(&self, session: &str, args: &[String], input: &[u8]) -> Result<CliOutput> {
        let input = String::from_utf8_lossy(input);
        let line = format!("cli {} | {input} | {session}", args.join(" "));
        self.seen.lock().unwrap().push(line);
        let claiming = args.starts_with(&["reviews".to_owned(), "claim".to_owned()]);
        let answer = if claiming {
            self.claim.clone()
        } else {
            json!({"data": {}})
        };
        let stdout = serde_json::to_vec(&answer)?;
        Ok(CliOutput {
            code: Some(self.code(args)),
            stdout,
            stderr: Vec::new(),
        })
    }
}

/// A host whose launch ends after `looks` looks and wrote `output`.
struct Scripted {
    seen: Seen,
    looks: u32,
    output: String,
    /// How many times the output cannot be read to its end.
    unread: Cell<u32>,
    /// How often the whole output was asked for.
    reads: Cell<u32>,
    /// Whether a launch is prepared when that is asked for.
    prepares: bool,
    /// Whether the records cannot be written any more once it is prompted.
    loses_records: bool,
    /// Whether a launch is removed when that is asked for.
    removes: bool,
    /// The bounds its launch ran into.
    exceeded: Vec<String>,
    /// How many times the host says an earlier launch may still run.
    lingers: Cell<u32>,
    started: Cell<bool>,
    /// Where its launch is written down.
    config: Config,
}

impl Scripted {
    /// Records `what` about `launch`.
    fn note(&self, what: &str, launch: &Launch) {
        let line = format!("host {what} {}", launch.session_id);
        self.seen.lock().unwrap().push(line);
    }
}

impl HostRuntime for Scripted {
    /// The launch is written down before it is prepared.
    fn prepare(&mut self, launch: &Launch) -> Result<StartIntent> {
        self.note("prepare", launch);
        let written = ReviewLaunch::load_all(&self.config);
        assert!(written.len() == 1 && written[0].unstarted);
        ensure!(self.prepares, "the runner is stopped");
        Ok(StartIntent {
            job: Some("runner:10:500".into()),
            ..StartIntent::default()
        })
    }

    fn start(&mut self, launch: &Launch) -> Result<LaunchIdentity> {
        self.note("start", launch);
        assert!(!ReviewLaunch::load_all(&self.config)[0].unstarted);
        self.started.set(true);
        Ok(LaunchIdentity {
            pid: 1,
            started: None,
        })
    }

    fn observe(&mut self, _launch: &Launch) -> Observation {
        if self.started.get() {
            let left = &ReviewLaunch::load_all(&self.config)[0];
            assert_eq!(left.job.as_deref(), Some("runner:10:500"));
            assert_eq!(left.root.as_ref().map(|root| root.pid), Some(1));
        }
        if self.looks == 0 {
            return Observation::Exited { code: 0 };
        }
        self.looks -= 1;
        Observation::Running
    }

    fn exceeded(&mut self, _launch: &Launch) -> Vec<String> {
        self.exceeded.clone()
    }

    fn request_stop(&mut self, _launch: &Launch) {}

    fn terminate(&mut self, launch: &Launch) {
        self.note("terminate", launch);
    }

    /// A launch the record does not identify may run, as on Windows while
    /// its runner is stopped.
    fn recover(&self, record: &LaunchRecord, _now_ms: i64) -> Recovery {
        if record.job.is_none() {
            return Recovery::MayBeRunning;
        }
        // What the launch is judged by when its runner stays away.
        assert_eq!(record.job.as_deref(), Some("runner:10:500"));
        let own = (Some(1), None);
        let root = if self.started.get() {
            own
        } else {
            (Some(20), Some(700))
        };
        assert_eq!((record.pid, record.start_ticks), root);
        let left = self.lingers.get();
        self.lingers.set(left.saturating_sub(1));
        match left {
            0 => Recovery::Ended,
            _ => Recovery::MayBeRunning,
        }
    }

    fn cleanup(&mut self, launch: &Launch) -> Result<Removed> {
        self.note("cleanup", launch);
        ensure!(self.removes, "Windows is shutting down");
        Ok(Removed::Launch)
    }

    fn stage_prompt(&mut self, _launch: &Launch, prompt: &str) -> Result<()> {
        let titled = prompt.contains("<task-title>A task</task-title>");
        let line = format!(
            "host prompt titled={titled} data={}",
            prompt.contains("\"s1\"")
        );
        self.seen.lock().unwrap().push(line);
        if self.loses_records {
            let records = crate::run_loop::review_cost::dir(&self.config);
            std::fs::remove_dir_all(&records)?;
            std::fs::write(&records, "not a directory")?;
        }
        Ok(())
    }

    fn output(&self, _launch: &Launch) -> Option<Vec<u8>> {
        Some(self.output.clone().into_bytes())
    }

    fn final_output(&self, launch: &Launch) -> Result<Option<Vec<u8>>> {
        self.reads.set(self.reads.get() + 1);
        let left = self.unread.get();
        self.unread.set(left.saturating_sub(1));
        ensure!(left == 0, "the output was not read to its end");
        Ok(self.output(launch))
    }
}

/// Clean clones that are a directory with one file.
struct Made(Seen);

impl Checkouts for Made {
    fn make(&self, dest: &Path) -> Result<()> {
        std::fs::create_dir_all(dest)?;
        std::fs::write(dest.join("file"), "x")?;
        self.0.lock().unwrap().push("checkout made".to_owned());
        Ok(())
    }
}

/// An event stream ending in an approval of the one criterion.
fn approval() -> String {
    let verdict = json!({"decision": "approve", "summary": "Checked.", "findings": [],
        "criteria_evidence": [{"criterion": "It works", "evidence": "ran it"}],
        "amendment_decision": null});
    let result = json!({"type": "result", "structured_output": verdict});
    format!("{}\n{result}\n", json!({"type": "system"}))
}

/// What a test varies.
struct Case {
    reference: Value,
    claim: Value,
    looks: u32,
    output: String,
    go_on: bool,
    loses_decision: bool,
    /// What the host's stop is recorded in.
    signal: Arc<Signal>,
    /// How many times the output cannot be read to its end.
    unread: u32,
    /// Whether the host prepares the launch when asked.
    prepares: bool,
    /// Whether the records cannot be written any more once it is prompted.
    loses_records: bool,
    /// Whether the host removes the launch when asked.
    removes: bool,
    /// The bounds the launch ran into.
    exceeded: Vec<String>,
    /// How many times the host says an earlier launch may still run.
    lingers: u32,
}

impl Default for Case {
    fn default() -> Self {
        let claim = json!({"data": {"attempt": {"id": "at1", "generation": 2}}});
        let (reference, output) = (json!(REFERENCE), approval());
        Self {
            reference,
            claim,
            looks: 2,
            output,
            go_on: true,
            loses_decision: false,
            unread: 0,
            prepares: true,
            loses_records: false,
            removes: true,
            exceeded: Vec::new(),
            lingers: 0,
            signal: Arc::default(),
        }
    }
}

/// The reviewer of `case`, what its fakes saw, and where its clean clones
/// are made.
fn reviewer(case: Case) -> (HostReviewer<Scripted, Recording>, Seen, tempfile::TempDir) {
    let (seen, work) = (Seen::default(), tempfile::tempdir().unwrap());
    let named = seen.clone();
    let name: Naming = Box::new(move |_session, candidate| {
        named.lock().unwrap().push(format!("named {candidate:?}"));
    });
    let go_on = case.go_on;
    let parts = Parts {
        project: "p1".into(),
        api: Arc::new(Offers {
            reference: case.reference,
        }),
        checkouts: Box::new(Made(seen.clone())),
        work: work.path().join("clones"),
        workstation: "ws".into(),
        name,
        tick: Box::new(move || go_on),
        interrupt: Interrupt::by(case.signal),
        config: Config {
            state_dir: work.path().join("state"),
            ..Config::default()
        },
    };
    let host = Scripted {
        seen: seen.clone(),
        looks: case.looks,
        output: case.output,
        unread: Cell::new(case.unread),
        reads: Cell::default(),
        prepares: case.prepares,
        loses_records: case.loses_records,
        removes: case.removes,
        exceeded: case.exceeded,
        lingers: Cell::new(case.lingers),
        started: Cell::default(),
        config: parts.config.clone(),
    };
    let cli = Recording {
        seen: seen.clone(),
        claim: case.claim,
        loses_decision: case.loses_decision,
        held: Cell::default(),
    };
    (HostReviewer::new(host, cli, parts), seen, work)
}

/// What the fakes saw, each line cut before the session id.
fn lines(seen: &Seen) -> Vec<String> {
    let seen = seen.lock().unwrap();
    let cut = |line: &String| match line.strip_prefix("host ") {
        Some(rest) if !rest.starts_with("prompt") => {
            format!("host {}", rest.split(' ').next().unwrap_or_default())
        }
        _ => line
            .rsplit_once(" | ")
            .map_or(line.clone(), |(kept, _)| kept.to_owned()),
    };
    seen.iter().map(cut).collect()
}

#[test]
fn a_review_is_claimed_in_a_clean_clone_run_at_the_host_and_decided() {
    let (mut reviewer, seen, work) = reviewer(Case::default());
    let outcome = review::review(&mut reviewer, &RunConfig::default());
    let decided = ReviewOutcome::Decided {
        activity: "a1".into(),
        decision: "approved".into(),
    };
    assert_eq!(outcome, decided);
    let lines = lines(&seen);
    assert_eq!(lines[0], "checkout made");
    assert_eq!(
        lines[1],
        format!("cli connect --harness={HARNESS} --workstation=ws | ")
    );
    let claim = &lines[2];
    assert!(
        claim.starts_with("cli reviews claim --activity=a1 --submission=s1"),
        "{claim}"
    );
    assert!(claim.contains("--project-policy-revision=3 --workflow-policy-revision=5"));
    assert!(
        claim.contains("--review-independence=distinct_launch"),
        "{claim}"
    );
    let named = format!("named Some((\"{REFERENCE}\", \"{}\"))", revision());
    let run = [
        &named,
        "host prepare",
        "host prompt titled=true data=true",
        "host start",
    ];
    assert_eq!(lines[3..7], run);
    assert_eq!(lines[7..9], ["host cleanup", "named None"]);
    let decide = &lines[9];
    let authority = "cli reviews decide --activity=a1 --attempt=at1 --generation=2";
    assert!(decide.starts_with(authority), "{decide}");
    assert!(decide.contains("--submission=s1 --input=- | {"), "{decide}");
    assert!(decide.contains("\"decision\":\"approved\""), "{decide}");
    assert!(
        !decide.contains("submission_id"),
        "the CLI adds the submission: {decide}"
    );
    assert_eq!(
        std::fs::read_dir(work.path().join("clones"))
            .unwrap()
            .count(),
        0,
        "a clone was left"
    );
}

#[test]
fn one_session_claims_runs_and_decides_and_it_is_the_launchs() {
    let (mut reviewer, seen, _work) = reviewer(Case::default());
    review::review(&mut reviewer, &RunConfig::default());
    let seen = seen.lock().unwrap();
    let session = seen[1].rsplit(' ').next().unwrap();
    assert!(Uuid::parse_str(session).is_ok(), "{session}");
    let of_session = |line: &&String| line.ends_with(session);
    let with_session = seen.iter().filter(of_session).count();
    assert_eq!(
        with_session, 6,
        "connect, claim, prepare, start, cleanup, decide: {seen:?}"
    );
}

#[test]
fn a_submission_without_a_candidate_of_this_host_is_refused_before_any_claim() {
    for reference in [
        json!("refs/heads/main"),
        json!(null),
        json!(format!("{CANDIDATE_REFS}x/t")),
    ] {
        let case = Case {
            reference,
            ..Case::default()
        };
        let (mut reviewer, seen, _work) = reviewer(case);
        let settings = RunConfig::default();
        let outcome = review::review(&mut reviewer, &settings);
        assert!(matches!(outcome, ReviewOutcome::Failed(_)), "{outcome:?}");
        assert!(
            seen.lock().unwrap().is_empty(),
            "something was claimed or run"
        );
        let held = review::review(&mut reviewer, &settings);
        assert_eq!(held, ReviewOutcome::Idle, "the submission is passed over");
    }
}

#[test]
fn a_launch_stopped_for_a_limit_names_it_unless_it_gave_its_verdict_before() {
    let ran = |output: String| {
        let case = Case {
            output,
            exceeded: vec!["process_memory".into()],
            ..Case::default()
        };
        let (mut reviewer, seen, _work) = reviewer(case);
        review::review(&mut reviewer, &RunConfig::default());
        lines(&seen).pop().unwrap()
    };
    let released = ran("{\"type\":\"system\"}\n".into());
    let named = "stopped by the host for going over its limit on process_memory";
    assert!(released.starts_with("cli reviews release"), "{released}");
    assert!(released.contains(named), "{released}");
    let decided = ran(approval());
    assert!(decided.starts_with("cli reviews decide"), "{decided}");
}

#[test]
fn a_launch_without_a_verdict_releases_the_review() {
    let case = Case {
        output: "{\"type\":\"system\"}\n".into(),
        ..Case::default()
    };
    let (mut reviewer, seen, _work) = reviewer(case);
    let outcome = review::review(&mut reviewer, &RunConfig::default());
    assert!(
        matches!(outcome, ReviewOutcome::Requeued { .. }),
        "{outcome:?}"
    );
    let lines = lines(&seen);
    let last = lines.last().unwrap();
    let release = "cli reviews release --activity=a1 --attempt=at1 --generation=2 --input=- | ";
    assert!(last.starts_with(release), "{last}");
    assert!(lines.contains(&"host cleanup".to_owned()), "{lines:?}");
}

#[test]
fn a_decision_that_got_no_answer_is_sent_again_before_the_release() {
    let case = Case {
        loses_decision: true,
        ..Case::default()
    };
    let (mut reviewer, seen, _work) = reviewer(case);
    review::review(&mut reviewer, &RunConfig::default());
    let lines = lines(&seen);
    let asked = lines.iter().filter_map(|line| line.strip_prefix("cli "));
    let asked: Vec<_> = asked
        .map(|line| line.split(" --").next().unwrap().trim_end_matches(" | "))
        .collect();
    let after = asked.iter().position(|line| *line == "reviews decide");
    let wanted = ["reviews release", "retry", "reviews release"];
    assert_eq!(asked[after.unwrap() + 1..], wanted, "{lines:?}");
}

#[test]
fn a_host_asked_to_stop_while_it_clones_claims_no_review() {
    let case = Case::default();
    case.signal.request(Request::Stop);
    let (mut reviewer, seen, _work) = reviewer(case);
    let outcome = review::review(&mut reviewer, &RunConfig::default());
    assert!(matches!(outcome, ReviewOutcome::Failed(_)), "{outcome:?}");
    let lines = lines(&seen);
    let claimed = lines.iter().any(|line| line.starts_with("cli reviews"));
    assert!(!claimed, "{lines:?}");
}

#[test]
fn a_stopping_host_ends_the_launch_and_releases_the_review() {
    let case = Case {
        go_on: false,
        looks: 5,
        ..Case::default()
    };
    let (mut reviewer, seen, _work) = reviewer(case);
    let outcome = review::review(&mut reviewer, &RunConfig::default());
    assert!(
        matches!(outcome, ReviewOutcome::Requeued { .. }),
        "{outcome:?}"
    );
    let lines = lines(&seen);
    let ended = lines
        .iter()
        .position(|line| line == "host terminate")
        .unwrap();
    assert_eq!(lines[ended + 1..ended + 3], ["host cleanup", "named None"]);
    assert!(
        lines.last().unwrap().starts_with("cli reviews release"),
        "{lines:?}"
    );
}

#[test]
fn a_launch_past_its_limit_is_ended() {
    let case = Case {
        looks: u32::MAX,
        ..Case::default()
    };
    let (reviewer, seen, _work) = reviewer(case);
    let mut reviewer = reviewer.within(Duration::from_millis(200));
    let outcome = review::review(&mut reviewer, &RunConfig::default());
    assert!(
        matches!(outcome, ReviewOutcome::Requeued { .. }),
        "{outcome:?}"
    );
    assert!(lines(&seen).contains(&"host terminate".to_owned()));
}

#[test]
fn a_launch_whose_preparation_used_up_the_limit_is_not_started() {
    let (reviewer, seen, _work) = reviewer(Case::default());
    let mut reviewer = reviewer.within(Duration::ZERO);
    let outcome = review::review(&mut reviewer, &RunConfig::default());
    assert!(
        matches!(outcome, ReviewOutcome::Requeued { .. }),
        "{outcome:?}"
    );
    let lines = lines(&seen);
    assert!(!lines.contains(&"host start".to_owned()), "{lines:?}");
    assert!(lines.contains(&"host cleanup".to_owned()), "{lines:?}");
}

#[test]
fn a_launch_the_runner_does_not_remove_at_preshutdown_still_gives_its_review_back() {
    let case = Case {
        go_on: false,
        removes: false,
        ..Case::default()
    };
    let (mut reviewer, seen, _work) = reviewer(case);
    review::review(&mut reviewer, &RunConfig::default());
    let lines = lines(&seen);
    let at = |start: &str| lines.iter().position(|line| line.starts_with(start));
    let (cleanup, release) = (at("host cleanup"), at("cli reviews release"));
    assert!(cleanup.is_some() && cleanup < release, "{lines:?}");
}

#[test]
fn a_claim_reply_that_names_no_attempt_releases_what_the_activity_holds() {
    let case = Case {
        claim: json!({"data": {}}),
        ..Case::default()
    };
    let (mut reviewer, seen, _work) = reviewer(case);
    let outcome = review::review(&mut reviewer, &RunConfig::default());
    assert!(matches!(outcome, ReviewOutcome::Failed(_)), "{outcome:?}");
    let lines = lines(&seen);
    let release = "cli reviews release --activity=a1 --attempt=at9 --generation=4 --input=- | ";
    assert!(lines.last().unwrap().starts_with(release), "{lines:?}");
    assert!(
        !lines.iter().any(|line| line.starts_with("host")),
        "a launch ran: {lines:?}"
    );
}

#[test]
fn a_clean_clone_that_an_ended_service_left_is_removed_with_the_next_claim() {
    let (mut reviewer, _seen, work) = reviewer(Case::default());
    let left = work.path().join("left-behind");
    std::fs::create_dir(&left).unwrap();
    std::fs::write(left.join("pack"), b"x").unwrap();
    review::review(&mut reviewer, &RunConfig::default());
    assert_eq!(
        std::fs::read_dir(work.path().join("clones"))
            .unwrap()
            .count(),
        0
    );
}

/// The reviewer of `case` whose earlier supervisor left the launch it
/// answers too.
fn left_with(case: Case) -> (HostReviewer<Scripted, Recording>, Seen, tempfile::TempDir) {
    let (reviewer, seen, work) = reviewer(case);
    let vendor = crate::run_loop::health::Vendor::primary(&RunConfig::default());
    let launch = ReviewLaunch {
        session: Uuid::new_v4(),
        project: "p1".into(),
        task: "t1".into(),
        activity: "a1".into(),
        attempt: "at1".into(),
        vendor,
        choice: None,
        boot_id: String::new(),
        recorded_ms: 1,
        job: Some("runner:10:500".into()),
        root: Some(LaunchIdentity {
            pid: 20,
            started: Some(700),
        }),
        unstarted: false,
    };
    launch.save(&reviewer.parts.config).unwrap();
    (reviewer, seen, work)
}

/// The records and the cost rows the reviewer's state directory holds.
fn kept(reviewer: &HostReviewer<Scripted, Recording>) -> (usize, usize) {
    let config = &reviewer.parts.config;
    let ledger = crate::run_loop::cost::ledger(config);
    let rows = std::fs::read_to_string(ledger).unwrap_or_default();
    (ReviewLaunch::load_all(config).len(), rows.lines().count())
}

#[test]
fn a_finished_review_leaves_its_cost_and_no_record() {
    let (mut reviewer, _seen, _work) = reviewer(Case::default());
    review::review(&mut reviewer, &RunConfig::default());
    assert_eq!(kept(&reviewer), (0, 1));
    assert_eq!(reviewer.recover(), None);
    assert_eq!(kept(&reviewer), (0, 1), "nothing is left to settle");
}

#[test]
fn a_launch_that_ended_while_no_supervisor_ran_is_removed_and_paid_for_once() {
    let (mut reviewer, seen, _work) = left_with(Case::default());
    assert_eq!(reviewer.recover(), None);
    assert_eq!(kept(&reviewer), (0, 1));
    // No CLI call: its verdict is not sent, whatever its lease says.
    assert_eq!(lines(&seen), ["host cleanup"]);
}

#[test]
fn a_launch_that_still_runs_is_ended_before_it_is_removed() {
    let (mut reviewer, seen, _work) = left_with(Case {
        lingers: 3,
        ..Case::default()
    });
    assert_eq!(reviewer.recover(), None);
    assert_eq!(kept(&reviewer), (0, 1));
    let ended = ["host terminate", "host cleanup"];
    assert_eq!(lines(&seen), ended);
}

#[test]
fn a_launch_that_may_still_run_is_kept_and_holds_every_other_launch_back() {
    let (mut reviewer, seen, _work) = left_with(Case {
        lingers: u32::MAX,
        ..Case::default()
    });
    let reason = reviewer.recover().expect("a launch may start");
    assert!(reason.contains("may still run"), "{reason}");
    assert_eq!(kept(&reviewer), (1, 0));
    assert_eq!(lines(&seen), ["host terminate"]);
}

#[test]
fn a_launch_that_cannot_be_removed_is_tried_again_and_paid_for_once() {
    let (mut reviewer, _seen, _work) = left_with(Case {
        removes: false,
        ..Case::default()
    });
    assert_eq!(reviewer.recover(), None, "it ended, so others may start");
    assert_eq!(kept(&reviewer), (1, 1));
    for _ in 0..3 {
        assert_eq!(reviewer.recover(), None);
    }
    assert_eq!(reviewer.host.reads.get(), 1, "its cost is in the ledger");
    assert!(reviewer.uncosted.is_empty(), "it has a cost");
    reviewer.host.removes = true;
    reviewer.recover();
    assert_eq!(kept(&reviewer), (0, 1));
}

#[test]
fn a_launch_whose_runner_was_stopped_at_the_claim_holds_nothing_back() {
    let (mut reviewer, seen, _work) = reviewer(Case {
        prepares: false,
        removes: false,
        ..Case::default()
    });
    let outcome = review::review(&mut reviewer, &RunConfig::default());
    let requeued = matches!(outcome, ReviewOutcome::Requeued { .. });
    assert!(requeued, "{outcome:?}");
    assert_eq!(kept(&reviewer), (1, 0), "its removal is still to be tried");
    for _ in 0..3 {
        assert_eq!(reviewer.recover(), None, "nothing of it can run");
    }
    assert!(!lines(&seen).contains(&"host start".to_owned()));
    reviewer.host.removes = true;
    assert_eq!(reviewer.recover(), None);
    assert_eq!(kept(&reviewer), (0, 0), "removed, and nothing was spent");
}

#[test]
fn a_launch_whose_start_cannot_be_written_down_is_not_started() {
    let (mut reviewer, seen, _work) = reviewer(Case {
        loses_records: true,
        ..Case::default()
    });
    let outcome = review::review(&mut reviewer, &RunConfig::default());
    let requeued = matches!(outcome, ReviewOutcome::Requeued { .. });
    assert!(requeued, "{outcome:?}");
    let lines = lines(&seen);
    assert!(!lines.contains(&"host start".to_owned()), "{lines:?}");
    assert!(lines.contains(&"host cleanup".to_owned()), "{lines:?}");
}

#[test]
fn a_record_that_does_not_say_whether_it_started_is_of_a_launch_that_may_run() {
    let (reviewer, _seen, _work) = left_with(Case::default());
    let mut left = ReviewLaunch::load_all(&reviewer.parts.config).remove(0);
    let silent = serde_json::to_value(&left).unwrap();
    assert!(silent.get("unstarted").is_none(), "{silent}");
    let read: ReviewLaunch = serde_json::from_value(silent).unwrap();
    assert!(!read.unstarted);
    left.unstarted = true;
    assert_eq!(serde_json::to_value(&left).unwrap()["unstarted"], true);
}

#[test]
fn a_launch_whose_output_is_not_read_to_its_end_is_kept_until_it_is() {
    let (mut reviewer, seen, _work) = left_with(Case {
        unread: 2,
        ..Case::default()
    });
    for _ in 0..2 {
        assert_eq!(reviewer.recover(), None, "it ended, so others may start");
        assert_eq!(kept(&reviewer), (1, 0), "nothing is recorded for a part");
    }
    assert_eq!(lines(&seen), Vec::<String>::new(), "it was removed");
    assert_eq!(reviewer.recover(), None);
    assert_eq!(kept(&reviewer), (0, 1));
    assert_eq!(lines(&seen), ["host cleanup"]);
}

#[test]
fn a_finished_review_whose_output_is_not_read_again_is_decided_and_paid_for_later() {
    let (mut reviewer, _seen, _work) = reviewer(Case {
        unread: 1,
        ..Case::default()
    });
    let outcome = review::review(&mut reviewer, &RunConfig::default());
    assert!(
        matches!(outcome, ReviewOutcome::Decided { .. }),
        "{outcome:?}"
    );
    assert_eq!(kept(&reviewer), (1, 0));
    assert_eq!(reviewer.recover(), None);
    assert_eq!(kept(&reviewer), (0, 1));
}

#[test]
fn a_launch_without_an_output_is_said_once_to_have_no_cost_and_is_removed() {
    let (mut reviewer, _seen, _work) = left_with(Case {
        output: String::new(),
        removes: false,
        ..Case::default()
    });
    let session = ReviewLaunch::load_all(&reviewer.parts.config)[0].session;
    for _ in 0..3 {
        assert_eq!(reviewer.recover(), None);
        assert_eq!(kept(&reviewer), (1, 0));
    }
    assert!(!reviewer.uncosted.insert(session), "it was not said");
    reviewer.host.removes = true;
    assert_eq!(reviewer.recover(), None);
    assert_eq!(kept(&reviewer), (0, 0));
    assert!(reviewer.uncosted.is_empty(), "it is gone");
}

/// The host of `case` that takes no reviews now, with a launch that was
/// left; also what it saw and its configuration.
fn without_reviews(case: Case) -> (LeftBehind<Scripted>, Seen, Config, tempfile::TempDir) {
    let (reviewer, seen, work) = left_with(case);
    let HostReviewer { host, parts, .. } = reviewer;
    let left = LeftBehind::new(host, parts.config.clone(), parts.tick);
    (left, seen, parts.config, work)
}

#[test]
fn a_host_that_takes_no_reviews_now_ends_pays_for_and_removes_what_was_left() {
    let (mut left, seen, config, _work) = without_reviews(Case {
        lingers: 3,
        ..Case::default()
    });
    assert_eq!(left.recover(), None);
    assert_eq!(ReviewLaunch::load_all(&config).len(), 0);
    let ledger = std::fs::read_to_string(crate::run_loop::cost::ledger(&config)).unwrap();
    assert_eq!(ledger.lines().count(), 1);
    // Neither the coordinator nor its CLI was asked for anything.
    assert_eq!(lines(&seen), ["host terminate", "host cleanup"]);
    assert_eq!(left.recover(), None);
    assert_eq!(lines(&seen).len(), 2, "nothing is left to ask about");
}

#[test]
fn a_host_that_takes_no_reviews_now_says_when_what_was_left_may_still_run() {
    let (mut left, _seen, config, _work) = without_reviews(Case {
        lingers: u32::MAX,
        go_on: false,
        ..Case::default()
    });
    let reason = left.recover().expect("another launch may start");
    assert!(reason.contains("may still run"), "{reason}");
    assert_eq!(ReviewLaunch::load_all(&config).len(), 1);
}
