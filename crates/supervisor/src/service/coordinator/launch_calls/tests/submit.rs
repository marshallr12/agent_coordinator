//! The host's recording of a launch's submission, against fakes.
use super::*;

/// The commit the launches' clones were made at.
const BASE: &str = "b000000000000000000000000000000000000000";
/// The ref the broker publishes launch `l1`'s candidate of task `t1` to.
const REFERENCE: &str = "refs/agent-coordinator/candidates/t1/l1";

/// A remote holding one candidate, or none, that records what it is
/// asked for.
#[derive(Default)]
struct Remote {
    missing: bool,
    asked: Mutex<Vec<(String, String)>>,
}

impl Candidates for Remote {
    fn published(&self, reference: &str, base: &str) -> Result<Published> {
        let asked = (reference.to_owned(), base.to_owned());
        self.asked.lock().unwrap().push(asked);
        if self.missing {
            bail!("no such ref; token {TOKEN}");
        }
        Ok(Published {
            revision: "c".repeat(40),
            tree: "d".repeat(40),
        })
    }
}

/// The loop's record with implementer launch `l1` on a clone made at
/// [`BASE`], and reviewer launch `l2`.
fn cloned() -> Arc<Live> {
    let live = live();
    let mut held = live.live("l1").unwrap();
    held.base = Some(BASE.into());
    live.hold("l1", held);
    live
}

/// A judge of [`cloned`]'s launches whose implementer uses `cli`, reading
/// candidates from `remote` when one is given.
fn judging(cli: FakeCli, remote: Option<Arc<Remote>>) -> (Judge, Runs) {
    let runs = cli.runs.clone();
    let implementer = RoleAccess::new(FakeApi::new("implementer"), Box::new(cli));
    let reviewer = RoleAccess::new(FakeApi::new("reviewer"), Box::new(FakeCli::default()));
    let judge = Judge::new("p1", cloned())
        .with_role(Role::Implementer, implementer)
        .with_role(Role::Reviewer, reviewer);
    let judge = match remote {
        Some(remote) => judge.with_candidates(remote, "host-1"),
        None => judge,
    };
    (judge, runs)
}

/// What the service answers the two reads a submission makes: the
/// projects, then the workflow policy.
fn reads() -> [CliOutput; 2] {
    let project = json!({"id": "p1", "repository_url": "https://example.test/r.git",
                         "policy_revision": 2});
    let other = json!({"id": "p0", "repository_url": "https://example.test/other.git"});
    let policy = json!({"revision": 5, "canonical_repository_key": "example.test/r"});
    [
        output(0, json!({"data": {"items": [other, project]}}), ""),
        output(0, json!({"data": policy}), ""),
    ]
}

/// A submit request holding `submission`.
fn submit(submission: Value) -> Request {
    let submission = submission.as_object().unwrap().clone();
    Request::Submit { submission }
}

/// The evidence a launch sends.
fn evidence() -> Value {
    json!({"summary": "done", "acceptance_evidence": [{"criterion": "c", "evidence": "e"}],
           "handoff": "none"})
}

/// The answer to launch `l1`'s submission of [`evidence`] through `cli`,
/// and the runs of `cli`.
fn submitted(cli: FakeCli) -> (Answer, Vec<(String, Vec<String>, String)>) {
    let (judge, runs) = judging(cli, Some(Arc::default()));
    let answer = judge.answer(&forward("l1", Role::Implementer, submit(evidence())));
    let runs = runs.lock().unwrap().clone();
    (answer, runs)
}

#[test]
fn a_submit_line_holds_the_launchs_account_and_nothing_else() {
    let line = br#"{"op":"submit","submission":{"summary":"s"}}"#;
    assert_eq!(Request::parse(line), Ok(submit(json!({"summary": "s"}))));
    for line in [
        &br#"{"op":"submit","submission":"text"}"#[..],
        br#"{"op":"submit","submission":{},"attempt":"a9"}"#,
    ] {
        assert_eq!(Request::parse(line), Err(Refusal::BadRequest));
    }
}

#[test]
fn a_submission_is_recorded_in_the_launchs_session_with_the_hosts_own_facts() {
    let (answer, runs) = submitted(queued(reads()));
    assert_eq!(
        answer,
        Answer::Data(json!({"saved": true})),
        "{}",
        wire(&answer)
    );
    assert_eq!(runs.len(), 4, "{runs:?}");
    assert!(
        runs.iter().all(|(session, _, _)| session == "s1"),
        "{runs:?}"
    );
    let attempt = "--path=/api/v1/projects/p1/attempts/a1";
    let posted = |what: &str| {
        vec![
            "request".to_owned(),
            "--method=post".into(),
            format!("{attempt}/{what}"),
            "--input=-".into(),
        ]
    };
    assert_eq!(
        runs[0].1,
        ["request", "--method=get", "--path=/api/v1/projects"]
    );
    assert_eq!(
        (&runs[2].1, &runs[3].1),
        (&posted("checkout"), &posted("submissions"))
    );
    let checkout: Value = serde_json::from_str(&runs[2].2).unwrap();
    let wanted = json!({"generation": 3, "workstation_id": "host-1", "clean": true,
        "identity": "agentc-launch:l1", "path": "agentc-launch:l1/clone",
        "branch": "agentc/l1", "base_revision": BASE});
    assert_eq!(checkout, wanted);
    let sent: Value = serde_json::from_str(&runs[3].2).unwrap();
    let mut wanted = evidence();
    let own = json!({"generation": 3, "task_revision": 4, "project_policy_revision": 2,
        "workflow_policy_revision": 5, "kind": "code", "base_revision": BASE,
        "repository": "https://example.test/r.git", "candidate_remote": "example.test/r",
        "candidate_ref": REFERENCE, "candidate_revision": "c".repeat(40),
        "candidate_tree": "d".repeat(40)});
    wanted
        .as_object_mut()
        .unwrap()
        .extend(own.as_object().unwrap().clone());
    assert_eq!(sent, wanted);
}

#[test]
fn the_candidate_is_read_from_the_launchs_own_ref_on_its_clones_base() {
    let remote = Arc::new(Remote::default());
    let (judge, _) = judging(queued(reads()), Some(remote.clone()));
    judge.answer(&forward("l1", Role::Implementer, submit(evidence())));
    let asked = remote.asked.lock().unwrap().clone();
    assert_eq!(asked, [(REFERENCE.to_owned(), BASE.to_owned())]);
}

#[test]
fn a_launch_names_no_candidate_attempt_or_revision_of_its_own() {
    let remote = Arc::new(Remote::default());
    let (judge, runs) = judging(FakeCli::default(), Some(remote.clone()));
    let mut extra = evidence();
    extra["candidate_revision"] = json!("e".repeat(40));
    let mut short = evidence();
    short.as_object_mut().unwrap().remove("handoff");
    for submission in [extra, short, json!({})] {
        let call = forward("l1", Role::Implementer, submit(submission));
        assert_refused(&judge, &call, Refusal::BadRequest);
    }
    assert!(runs.lock().unwrap().is_empty() && remote.asked.lock().unwrap().is_empty());
}

#[test]
fn a_reviewer_may_not_submit_and_nothing_is_read_for_it() {
    let remote = Arc::new(Remote::default());
    let (judge, runs) = judging(FakeCli::default(), Some(remote.clone()));
    let call = forward("l2", Role::Reviewer, submit(evidence()));
    assert_refused(&judge, &call, Refusal::ReadOnly);
    assert!(runs.lock().unwrap().is_empty() && remote.asked.lock().unwrap().is_empty());
}

#[test]
fn without_a_clone_a_reader_or_a_published_candidate_nothing_is_recorded() {
    let call = forward("l1", Role::Implementer, submit(evidence()));
    let (unread, runs) = judging(FakeCli::default(), None);
    assert_refused(&unread, &call, Refusal::NoCandidate);
    let missing = Arc::new(Remote {
        missing: true,
        ..Remote::default()
    });
    let (judge, more) = judging(FakeCli::default(), Some(missing));
    assert_refused(&judge, &call, Refusal::NoCandidate);
    let remote: Arc<Remote> = Arc::default();
    let bare = Judge::new("p1", live()).with_candidates(remote, "host-1");
    let access = RoleAccess::new(FakeApi::new("implementer"), Box::new(FakeCli::default()));
    let bare = bare.with_role(Role::Implementer, access);
    assert_refused(&bare, &call, Refusal::NoCandidate);
    assert!(runs.lock().unwrap().is_empty() && more.lock().unwrap().is_empty());
}

#[test]
fn a_second_try_finds_the_clone_registered_and_submits_again() {
    let registered = json!({"error": {"code": "checkout_registered", "message": "already"}});
    let refused = json!({"error": {"code": "invalid_evidence", "message": TOKEN}});
    let [projects, policy] = reads();
    let answers = [
        projects,
        policy,
        output(5, registered, ""),
        output(5, refused, TOKEN),
    ];
    let (answer, runs) = submitted(queued(answers));
    assert_eq!(answer.refusal(), Some(Refusal::CoordinatorRefused));
    assert!(
        wire(&answer).contains("(invalid_evidence)"),
        "{}",
        wire(&answer)
    );
    assert_eq!(
        runs.len(),
        4,
        "the submission was sent after the registration"
    );
}

#[test]
fn a_try_the_service_refuses_is_answered_recorded_once_the_attempt_is_submitted() {
    let api = Arc::new(FakeApi {
        name: "implementer",
        broken: false,
        state: "submitted",
        asked: Mutex::default(),
    });
    let expired = json!({"error": {"code": "lease_expired", "message": "over"}});
    let [projects, policy] = reads();
    let cli = queued([projects, policy, output(5, expired, "")]);
    let remote: Arc<Remote> = Arc::default();
    let judge = Judge::new("p1", cloned())
        .with_role(Role::Implementer, RoleAccess::new(api, Box::new(cli)))
        .with_candidates(remote, "host-1");
    let answer = judge.answer(&forward("l1", Role::Implementer, submit(evidence())));
    assert_eq!(
        answer,
        Answer::Data(json!({"submitted": true})),
        "{}",
        wire(&answer)
    );
}

/// The publication broker and the judge must name a launch's candidate
/// ref alike, or no submission ever finds its candidate.
#[cfg(windows)]
#[test]
fn the_judge_reads_the_ref_the_publication_broker_writes() {
    use coordinator_local::candidate_push::HelperSpec;
    let work = std::env::temp_dir();
    let spec = HelperSpec::new("https://example.test/r.git", "t1", "l1", &work).unwrap();
    assert_eq!(spec.reference(), REFERENCE);
    assert_eq!(candidate_ref("t1", "l1"), REFERENCE);
}

#[test]
fn a_registration_the_service_refuses_stops_the_submission() {
    let refused = json!({"error": {"code": "checkout_in_use", "message": "busy"}});
    let [projects, policy] = reads();
    let (answer, runs) = submitted(queued([projects, policy, output(5, refused, "")]));
    assert!(
        wire(&answer).contains("(checkout_in_use)"),
        "{}",
        wire(&answer)
    );
    assert_eq!(runs.len(), 3, "{runs:?}");
}

#[test]
fn a_lost_response_is_asked_for_once_more_and_unreadable_facts_refuse() {
    let [projects, policy] = reads();
    let (answer, runs) = submitted(queued([projects, policy, lost(), lost()]));
    assert!(
        wire(&answer).contains("(transport_failure)"),
        "{}",
        wire(&answer)
    );
    assert_eq!(
        runs.len(),
        4,
        "the registration ran twice and nothing after"
    );
    assert_eq!(runs[2], runs[3]);
    let unlisted = output(0, json!({"data": {"items": []}}), "");
    let (answer, runs) = submitted(queued([unlisted]));
    assert_eq!(answer.refusal(), Some(Refusal::CoordinatorUnavailable));
    assert_eq!(runs.len(), 1, "{runs:?}");
}
