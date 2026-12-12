use super::super::CliOutput;
use super::*;
use anyhow::bail;
use std::collections::VecDeque;

mod submit;

/// The token the fakes' failures quote, which no answer may carry.
const TOKEN: &str = "fake-token-0123456789";
/// A credential path the fakes' failures quote, which no answer may carry.
const PATH: &str = r"C:\ProgramData\agentc\supervisor\coordinator\credentials.toml";

/// A coordinator whose task detail names the credential it was read with;
/// while `broken`, every read fails quoting the token and a path.
struct FakeApi {
    name: &'static str,
    broken: bool,
    /// The state of attempt `a1` in every task detail.
    state: &'static str,
    asked: Mutex<Vec<String>>,
}

impl FakeApi {
    fn new(name: &'static str) -> Arc<Self> {
        Arc::new(Self {
            name,
            broken: false,
            state: "active",
            asked: Mutex::default(),
        })
    }
}

impl Api for FakeApi {
    fn next(&self, _project: &str, _exclude: &[String]) -> Result<Value> {
        bail!("no next in these tests")
    }

    fn task(&self, project: &str, task: &str) -> Result<Value> {
        self.asked.lock().unwrap().push(format!("{project} {task}"));
        if self.broken {
            bail!("GET failed with token {TOKEN} from {PATH}");
        }
        let attempts = json!([{"id": "a1", "state": self.state}]);
        Ok(json!({"id": task, "read_with": self.name, "revision": 4, "attempts": attempts}))
    }

    fn project(&self, project: &str) -> Result<Value> {
        if self.broken {
            bail!("GET failed with token {TOKEN} from {PATH}");
        }
        Ok(
            json!({"id": project, "repository_url": "https://example.test/r.git",
                  "policy_revision": 2}),
        )
    }

    fn workflow_policy(&self, _project: &str) -> Result<Value> {
        Ok(json!({"revision": 5, "canonical_repository_key": "example.test/r"}))
    }
}

/// The runs of a CLI (session, arguments, input), kept before the CLI
/// moves into a judge.
type Runs = Arc<Mutex<Vec<(String, Vec<String>, String)>>>;

/// A CLI answering each run with the next queued output, success with
/// `{"data":{"saved":true}}` once none is left, recording every run.
#[derive(Default)]
struct FakeCli {
    answers: Mutex<VecDeque<CliOutput>>,
    runs: Runs,
}

impl Cli for FakeCli {
    fn run(&self, session: &str, args: &[String], input: &[u8]) -> Result<CliOutput> {
        let input = String::from_utf8_lossy(input).into_owned();
        let run = (session.to_owned(), args.to_vec(), input);
        self.runs.lock().unwrap().push(run);
        let saved = || output(0, json!({"data": {"saved": true}}), "");
        Ok(self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(saved))
    }
}

/// A CLI run that exited `code`, printing `body` and `stderr`.
fn output(code: i32, body: Value, stderr: &str) -> CliOutput {
    CliOutput {
        code: Some(code),
        stdout: serde_json::to_vec(&body).unwrap(),
        stderr: stderr.as_bytes().to_vec(),
    }
}

/// A CLI answering its first runs with `answers`, in order.
fn queued(answers: impl IntoIterator<Item = CliOutput>) -> FakeCli {
    FakeCli {
        answers: Mutex::new(answers.into_iter().collect()),
        ..FakeCli::default()
    }
}

/// A CLI run whose response is lost: exit 7, a transport failure.
fn lost() -> CliOutput {
    output(7, json!({"error": {"code": "transport_failure"}}), "")
}

/// A CLI that refuses with the service's `code`, quoting the token and a
/// path in its message and standard error.
fn refusing(code: &str) -> FakeCli {
    let message = format!("refused for {TOKEN} at {PATH}");
    let body = json!({"error": {"code": code, "message": message}});
    queued([output(5, body, &message)])
}

/// A lease of attempt `a1` at generation 3.
fn lease() -> Lease {
    let attempt = json!({"id": "a1", "generation": 3,
                         "expires_at": "2026-12-07T02:00:00Z",
                         "last_progress_at": "2026-12-07T01:00:00Z"});
    let body = json!({"data": {"claim": {"attempt": attempt, "lease_remaining_ms": 600_000},
                               "renew_after_seconds": 60}});
    Lease::parse(&body).unwrap()
}

/// The loop's record holding implementer launch `l1` (task `t1`, session
/// `s1`) and reviewer launch `l2` (task `t2`, session `s2`).
fn live() -> Arc<Live> {
    let live = Arc::new(Live::default());
    let launch = |role, task: &str, session: &str| LiveLaunch {
        role,
        task: task.into(),
        session: session.into(),
        lease: lease(),
        base: None,
    };
    live.hold("l1", launch(Role::Implementer, "t1", "s1"));
    live.hold("l2", launch(Role::Reviewer, "t2", "s2"));
    live
}

/// A judge of `live()`'s launches in project `p1` with an implementer
/// credential using `cli`, and a reviewer credential unless `no_reviewer`.
fn judging(cli: FakeCli, no_reviewer: bool) -> (Judge, Runs) {
    let runs = cli.runs.clone();
    let implementer = RoleAccess::new(FakeApi::new("implementer"), Box::new(cli));
    let judge = Judge::new("p1", live()).with_role(Role::Implementer, implementer);
    if no_reviewer {
        return (judge, runs);
    }
    let reviewer = RoleAccess::new(FakeApi::new("reviewer"), Box::new(FakeCli::default()));
    (judge.with_role(Role::Reviewer, reviewer), runs)
}

/// A forward of `request` from launch `launch` in `role`.
fn forward(launch: &str, role: Role, request: Request) -> Forward {
    Forward {
        launch: launch.into(),
        role,
        request,
    }
}

/// A checkpoint request saying `summary`.
fn checkpoint(summary: &str) -> Request {
    Request::Checkpoint {
        summary: summary.into(),
    }
}

/// `answer` on the wire, checked to carry neither the token nor the path.
fn wire(answer: &Answer) -> String {
    let text = answer.to_json().to_string();
    assert!(
        !text.contains(TOKEN) && !text.contains("credentials"),
        "{text}"
    );
    text
}

/// The answer to implementer launch `l1`'s checkpoint saying `x`, made
/// through `cli`, and the runs of `cli`.
fn checkpointed(cli: FakeCli) -> (Answer, Vec<(String, Vec<String>, String)>) {
    let (judge, runs) = judging(cli, false);
    let answer = judge.answer(&forward("l1", Role::Implementer, checkpoint("x")));
    let runs = runs.lock().unwrap().clone();
    (answer, runs)
}

/// Asserts that `judge` answers `call` with `refusal`.
fn assert_refused(judge: &Judge, call: &Forward, refusal: Refusal) {
    let answer = judge.answer(call);
    assert_eq!(answer.refusal(), Some(refusal), "{}", wire(&answer));
}

#[test]
fn a_launch_line_is_one_of_the_two_operations_and_nothing_else() {
    assert_eq!(Request::parse(br#"{"op":"task"}"#), Ok(Request::Task {}));
    let saved = Request::parse(br#"{"op":"checkpoint","summary":"halfway"}"#);
    assert_eq!(saved, Ok(checkpoint("halfway")));
    let long = format!(r#"{{"op":"task","pad":"{}"}}"#, "x".repeat(MAX_LINE));
    for line in [
        &br#"{"op":"task","launch":"l9"}"#[..],
        br#"{"op":"submit"}"#,
        br#"{"op":"checkpoint"}"#,
        br#"{"op":"checkpoint","summary":"x","generation":9}"#,
        br#"{"summary":"x"}"#,
        b"not json",
        long.as_bytes(),
    ] {
        let shown = String::from_utf8_lossy(&line[..line.len().min(80)]).into_owned();
        assert_eq!(Request::parse(line), Err(Refusal::BadRequest), "{shown}");
    }
    let task = serde_json::to_string(&Request::Task {}).unwrap();
    assert_eq!(task, r#"{"op":"task"}"#);
}

#[test]
fn a_forward_names_the_launch_a_known_role_and_a_launch_request_only() {
    let line = br#"{"launch":"l1","role":"implementer","request":{"op":"task"}}"#;
    let parsed = Forward::parse(line).unwrap();
    assert_eq!(parsed, forward("l1", Role::Implementer, Request::Task {}));
    for line in [
        &br#"{"launch":"l1","role":"admin","request":{"op":"task"}}"#[..],
        br#"{"launch":"l1","role":"reviewer","request":{"op":"task"},"task":"t9"}"#,
        br#"{"launch":"l1","role":"reviewer"}"#,
        br#"{"launch":"l1","role":"reviewer","request":{"op":"renew"}}"#,
    ] {
        assert_eq!(Forward::parse(line), Err(Refusal::BadRequest));
    }
}

#[test]
fn each_role_reads_its_own_launchs_task_with_its_own_credential() {
    let (judge, runs) = judging(FakeCli::default(), false);
    let implementer = judge.answer(&forward("l1", Role::Implementer, Request::Task {}));
    let expected = json!({"ok": true, "data": {"id": "t1", "read_with": "implementer", "revision": 4,
                                              "attempts": [{"id": "a1", "state": "active"}]}});
    assert_eq!(implementer.to_json(), expected, "{}", wire(&implementer));
    let reviewer = judge.answer(&forward("l2", Role::Reviewer, Request::Task {}));
    let expected = json!({"ok": true, "data": {"id": "t2", "read_with": "reviewer", "revision": 4,
                                              "attempts": [{"id": "a1", "state": "active"}]}});
    assert_eq!(reviewer.to_json(), expected, "{}", wire(&reviewer));
    assert!(runs.lock().unwrap().is_empty(), "a read runs no CLI");
}

#[test]
fn an_implementer_checkpoints_its_own_attempt_in_its_own_session() {
    let (judge, runs) = judging(FakeCli::default(), false);
    let answer = judge.answer(&forward("l1", Role::Implementer, checkpoint("tests pass")));
    assert_eq!(
        answer,
        Answer::Data(json!({"saved": true})),
        "{}",
        wire(&answer)
    );
    let runs = runs.lock().unwrap();
    assert_eq!(runs.len(), 1);
    let (session, args, input) = &runs[0];
    assert_eq!(session, "s1");
    let expected = ["checkpoint", "--attempt=a1", "--generation=3", "--input=-"];
    assert_eq!(args, &expected);
    let input: Value = serde_json::from_str(input).unwrap();
    assert_eq!(input, json!({"summary": "tests pass"}));
}

#[test]
fn a_checkpoint_whose_response_was_lost_is_sent_once_more_unchanged() {
    let (answer, runs) = checkpointed(queued([lost()]));
    assert_eq!(
        answer,
        Answer::Data(json!({"saved": true})),
        "{}",
        wire(&answer)
    );
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0], runs[1], "the same session, arguments and input");
    let (answer, runs) = checkpointed(queued([lost(), lost()]));
    assert_eq!(answer.refusal(), Some(Refusal::CoordinatorRefused));
    assert_eq!(runs.len(), 2, "never more than twice");
}

#[test]
fn a_cli_success_that_is_no_object_holding_data_is_answered_coordinator_unavailable() {
    for body in [
        json!([1]),
        json!("ok"),
        json!(7),
        json!(true),
        json!(null),
        json!({}),
    ] {
        let (answer, _) = checkpointed(queued([output(0, body.clone(), "")]));
        let unavailable = Answer::refused(Refusal::CoordinatorUnavailable);
        assert_eq!(answer, unavailable, "{body}");
    }
    let (answer, _) = checkpointed(queued([output(0, json!({"data": null}), "")]));
    assert_eq!(answer, Answer::Data(Value::Null));
}

#[test]
fn a_reviewer_may_not_checkpoint_and_runs_nothing() {
    let (judge, runs) = judging(FakeCli::default(), false);
    let answer = judge.answer(&forward("l2", Role::Reviewer, checkpoint("verdict")));
    assert_eq!(
        answer.refusal(),
        Some(Refusal::ReadOnly),
        "{}",
        wire(&answer)
    );
    assert!(runs.lock().unwrap().is_empty());
}

#[test]
fn a_launch_not_held_or_named_in_another_role_is_refused_unasked() {
    let (judge, runs) = judging(FakeCli::default(), false);
    let task = |launch, role| forward(launch, role, Request::Task {});
    assert_refused(&judge, &task("l9", Role::Implementer), Refusal::NotHeld);
    assert_refused(&judge, &task("l1", Role::Reviewer), Refusal::WrongRole);
    let saving = forward("l2", Role::Implementer, checkpoint("x"));
    assert_refused(&judge, &saving, Refusal::WrongRole);
    assert!(runs.lock().unwrap().is_empty());
}

#[test]
fn a_role_without_an_installed_credential_is_refused() {
    let (judge, _) = judging(FakeCli::default(), true);
    let answer = judge.answer(&forward("l2", Role::Reviewer, Request::Task {}));
    assert_eq!(
        answer.refusal(),
        Some(Refusal::NoCredential),
        "{}",
        wire(&answer)
    );
    let bare = Judge::new("p1", live());
    let answer = bare.answer(&forward("l1", Role::Implementer, Request::Task {}));
    assert_eq!(answer.refusal(), Some(Refusal::NoCredential));
}

#[test]
fn a_summary_that_is_empty_or_too_long_is_refused_before_the_cli_runs() {
    let (judge, runs) = judging(FakeCli::default(), false);
    for summary in [String::new(), "é".repeat(MAX_SUMMARY / 2 + 1)] {
        let answer = judge.answer(&forward("l1", Role::Implementer, checkpoint(&summary)));
        assert_eq!(answer.refusal(), Some(Refusal::BadRequest));
    }
    assert!(runs.lock().unwrap().is_empty());
    let longest = "x".repeat(MAX_SUMMARY);
    let answer = judge.answer(&forward("l1", Role::Implementer, checkpoint(&longest)));
    assert_eq!(answer.refusal(), None, "{}", wire(&answer));
    let line = json!({"launch": "l1", "role": "implementer",
                      "request": {"op": "checkpoint", "summary": "\u{1}".repeat(MAX_SUMMARY)}});
    assert!(
        Forward::parse(line.to_string().as_bytes()).is_ok(),
        "escaped"
    );
}

/// A judge of `live()`'s launches whose implementer reads all fail,
/// quoting the token and a path.
fn reading_broken() -> Judge {
    let broken = Arc::new(FakeApi {
        name: "implementer",
        broken: true,
        state: "active",
        asked: Mutex::default(),
    });
    let access = RoleAccess::new(broken, Box::new(FakeCli::default()));
    Judge::new("p1", live()).with_role(Role::Implementer, access)
}

#[test]
fn a_coordinator_failure_answers_a_code_and_never_the_token_or_a_path() {
    let (answer, _) = checkpointed(refusing("lease_expired"));
    let text = wire(&answer);
    assert_eq!(
        answer.refusal(),
        Some(Refusal::CoordinatorRefused),
        "{text}"
    );
    assert!(text.contains("(lease_expired)"), "{text}");
    let (answer, _) = checkpointed(refusing(&format!("token {TOKEN}")));
    let refused = Answer::refused(Refusal::CoordinatorRefused);
    assert_eq!(answer, refused, "{}", wire(&answer));
    let read = forward("l1", Role::Implementer, Request::Task {});
    let answer = reading_broken().answer(&read);
    let unavailable = Some(Refusal::CoordinatorUnavailable);
    assert_eq!(answer.refusal(), unavailable, "{}", wire(&answer));
}

/// An answerer that answers every call with its launch, counting them.
#[derive(Default)]
struct Echo(Mutex<u32>);

impl Answerer for Echo {
    fn answer(&self, forward: &Forward) -> Answer {
        *self.0.lock().unwrap() += 1;
        Answer::Data(json!(forward.launch))
    }
}

/// The forward line of implementer launch `l1`'s task read.
const TASK_LINE: &[u8] = br#"{"launch":"l1","role":"implementer","request":{"op":"task"}}"#;

/// A forward line from an implementer launch whose id alone is longer
/// than [`MAX_LINE`].
fn too_long_line() -> Vec<u8> {
    let launch = "l".repeat(MAX_LINE);
    let long = json!({"launch": launch, "role": "implementer", "request": {"op": "task"}});
    long.to_string().into_bytes()
}

#[test]
fn a_runner_speaks_only_for_its_own_roles_launches() {
    let echo = Echo::default();
    let answered = respond(&echo, Some(Role::Implementer), TASK_LINE);
    assert_eq!(answered.to_json(), json!({"ok": true, "data": "l1"}));
    for caller in [Some(Role::Reviewer), None] {
        let answer = respond(&echo, caller, TASK_LINE);
        assert_eq!(answer.refusal(), Some(Refusal::WrongRole), "{caller:?}");
    }
    let malformed = respond(&echo, Some(Role::Implementer), b"{\"launch\":\"l1\"}");
    let expected = json!({"ok": false, "error": "bad_request",
                          "message": "the request is not one the host answers"});
    assert_eq!(malformed.to_json(), expected);
    let too_long = respond(&echo, Some(Role::Implementer), &too_long_line());
    assert_eq!(too_long.refusal(), Some(Refusal::BadRequest));
    let answered = *echo.0.lock().unwrap();
    assert_eq!(answered, 1, "only the matching call was answered");
}

/// An answerer that panics on every call.
struct Panics;

impl Answerer for Panics {
    fn answer(&self, _forward: &Forward) -> Answer {
        panic!("answering panics")
    }
}

#[test]
fn a_call_whose_answering_panics_is_answered_coordinator_unavailable() {
    let answer = respond(&Panics, Some(Role::Implementer), TASK_LINE);
    let expected = json!({"ok": false, "error": "coordinator_unavailable",
                          "message": "the coordinator could not be asked"});
    assert_eq!(answer.to_json(), expected);
}

#[test]
fn the_callers_are_the_two_runner_accounts_each_with_its_role() {
    const IMPLEMENTER: &str = "S-1-5-80-1";
    const REVIEWER: &str = "S-1-5-80-2";
    let both = Callers::new(IMPLEMENTER, Some(REVIEWER)).unwrap();
    assert_eq!(both.accounts(), [IMPLEMENTER, REVIEWER]);
    assert_eq!(both.role_of(IMPLEMENTER), Some(Role::Implementer));
    assert_eq!(both.role_of("s-1-5-80-2"), Some(Role::Reviewer));
    for stranger in ["S-1-5-80-3", "S-1-5-18", "", "S-1-5-80-1 "] {
        assert_eq!(both.role_of(stranger), None, "{stranger:?}");
    }
    let alone = Callers::new(IMPLEMENTER, None).unwrap();
    assert_eq!(alone.accounts(), [IMPLEMENTER]);
    assert_eq!(alone.role_of(REVIEWER), None);
    assert!(
        Callers::new(IMPLEMENTER, Some("s-1-5-80-1")).is_err(),
        "one account"
    );
    assert!(Callers::new("WD", None).is_err());
    assert!(Callers::new(IMPLEMENTER, Some("S-1-5-80)(A;;GA;;;WD")).is_err());
}

/// A fixed set of live launches, as a host without a loop could hold.
struct Fixed(BTreeMap<String, LiveLaunch>);

impl LiveLaunches for Fixed {
    fn live(&self, launch: &str) -> Option<LiveLaunch> {
        self.0.get(launch).cloned()
    }
}

#[test]
fn a_forgotten_launch_is_refused_and_any_record_of_live_launches_serves_the_judge() {
    let record = live();
    record.forget("l1");
    assert_eq!(record.live("l1"), None);
    assert_eq!(record.live("l2").map(|l| l.session), Some("s2".to_owned()));
    let held = record.live("l2").unwrap();
    let fixed = Arc::new(Fixed(BTreeMap::from([("l7".to_owned(), held)])));
    let access = RoleAccess::new(FakeApi::new("reviewer"), Box::new(FakeCli::default()));
    let judge = Judge::new("p1", fixed).with_role(Role::Reviewer, access);
    let answer = judge.answer(&forward("l7", Role::Reviewer, Request::Task {}));
    assert_eq!(answer.to_json()["data"]["id"], "t2", "{}", wire(&answer));
}
