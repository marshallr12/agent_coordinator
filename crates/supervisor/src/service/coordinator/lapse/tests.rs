use super::super::tests::{FakeApi, FakeCli, claimed, events, launch, lease, ok, refused, work};
use super::*;
use crate::service::coordinator::CliOutput;
use crate::service::interrupt::Interrupt;
use crate::service::lifecycle::{Request, Signal};
use crate::service::supervisor::Work;
use std::sync::Arc;

/// A task at revision 7 whose attempts are `attempts`, as id and generation.
fn task(attempts: &[(&str, u64)]) -> FakeApi {
    let listed: Vec<Value> = (attempts.iter())
        .map(|(id, generation)| {
            json!({"id": id, "generation": generation, "state": "active",
                   "session_id": format!("session-{id}")})
        })
        .collect();
    let detail = json!({"revision": 7, "work_status": "recovery_required", "attempts": listed});
    detailed(detail)
}

/// A service that shows `detail` of the task.
fn detailed(detail: Value) -> FakeApi {
    FakeApi {
        detail: Some(detail),
        ..FakeApi::default()
    }
}

/// The session is connected again before its recovery is claimed.
const CONNECT: &str = "connect --harness=agentc-supervisor-windows";

/// A claim's answer naming the recovery attempt `r1` at generation 3.
fn recovery() -> Value {
    let mut body = claimed(3);
    body["data"]["claim"]["attempt"]["id"] = json!("r1");
    body
}

/// Releases attempt `a1` with a CLI that refuses the checkpoint and the
/// release with `code`, then answers `rest`: the commands' argument
/// vectors and inputs, the ledger's event names and its last recovery.
fn released(api: FakeApi, code: &str, rest: Vec<CliOutput>) -> Released {
    let dir = tempfile::tempdir().unwrap();
    let mut answers = vec![refused(5, code), refused(5, code)];
    answers.extend(rest);
    let mut work = work(&dir, api, FakeCli::answering(answers));
    let result = work.release(&launch(), &lease(), "the network was away");
    let made = work.cli.calls.borrow();
    let calls = made.iter().map(|c| (c.1.join(" "), c.2.clone())).collect();
    let ledger = work.ledger.events();
    let recovery = ledger.iter().find(|e| e["event"] == "lapse_recovery");
    Released {
        calls,
        events: events(&work),
        recovery: recovery.cloned(),
        settled: result.is_ok(),
    }
}

/// A task whose attempt `a1` lapsed and whose recovery `r1`, claimed in the
/// same session by an earlier try, stands as `recovery` says.
fn recovering(work_status: &str, recovery: Value) -> FakeApi {
    let mut newest = json!({"id": "r1", "generation": 3, "session_id": "s"});
    let known = newest.as_object_mut().unwrap();
    known.extend(recovery.as_object().unwrap().clone());
    let lapsed = json!({"id": "a1", "generation": 2, "session_id": "s", "state": "expired"});
    detailed(json!({"revision": 7, "work_status": work_status, "attempts": [newest, lapsed]}))
}

/// What [`released`] saw.
struct Released {
    calls: Vec<(String, String)>,
    events: Vec<String>,
    recovery: Option<Value>,
    /// Whether the release was reported done, so that the record goes.
    settled: bool,
}

impl Released {
    /// The commands run after the refused release, without their inputs.
    fn after(&self) -> Vec<&str> {
        self.calls[2..].iter().map(|c| c.0.as_str()).collect()
    }
}

#[test]
fn a_lapsed_attempt_is_recovered_and_released_before_the_session_closes() {
    let seen = released(
        task(&[("a1", 2)]),
        LAPSED,
        vec![ok(json!({})), ok(recovery())],
    );
    assert!(seen.settled);
    let wanted = [
        CONNECT,
        "claim --task=t1 --revision=7 --mode=recovery",
        "recovery resolve --attempt=r1 --generation=3 --input=-",
        "release --attempt=r1 --generation=3 --input=-",
        "session close --yes",
    ];
    assert_eq!(seen.after(), wanted);
    let resolved: Value = serde_json::from_str(&seen.calls[4].1).unwrap();
    assert_eq!(resolved["disposition"], "restart");
    let handoff: Value = serde_json::from_str(&seen.calls[5].1).unwrap();
    assert_eq!(handoff, json!({"summary": "the network was away"}));
    let order = ["checkpoint", "lapse_recovery", "release", "session_close"];
    assert_eq!(seen.events, order);
    let recovery = seen.recovery.unwrap();
    assert_eq!(
        (&recovery["ok"], &recovery["recovery"]),
        (&json!(true), &json!("r1"))
    );
}

#[test]
fn an_attempt_whose_release_had_arrived_is_not_recovered() {
    let detail = json!({"revision": 7,
                        "attempts": [{"id": "a1", "generation": 2, "state": "released"}]});
    let seen = released(detailed(detail), LAPSED, Vec::new());
    assert!(seen.settled);
    assert_eq!(seen.after(), ["session close --yes"]);
    assert_eq!(seen.recovery.unwrap()["ok"], false);
}

#[test]
fn another_holders_attempt_is_left_alone() {
    let seen = released(task(&[("a1", 2), ("b1", 3)]), LAPSED, Vec::new());
    assert_eq!(seen.after(), ["session close --yes"]);
    assert_eq!(seen.recovery.unwrap()["ok"], false);
}

#[test]
fn an_attempt_that_ended_otherwise_is_not_recovered() {
    let seen = released(task(&[("a1", 2)]), "attempt_not_active", Vec::new());
    assert_eq!(seen.after(), ["session close --yes"]);
    assert_eq!(seen.recovery, None);
}

#[test]
fn only_what_the_cli_did_not_send_or_saw_unanswered_is_tried_again() {
    let again = |exit, code| unanswered(&refused(exit, code));
    assert!(again(LOST_EXIT, "transport_failure") && again(LOCAL_EXIT, NOT_SENT));
    assert!(again(6, OTHER_CLI) && !again(6, "validation_failed"));
    assert!(!again(LOCAL_EXIT, "not_found") && !again(5, "policy_changed"));
}

#[test]
fn a_refused_recovery_is_recorded_and_the_launch_still_counts_as_released() {
    let refusal = vec![ok(json!({})), refused(4, "manual_recovery")];
    let seen = released(task(&[("a1", 2)]), LAPSED, refusal);
    let claim = "claim --task=t1 --revision=7 --mode=recovery";
    assert_eq!(seen.after(), [CONNECT, claim, "session close --yes"]);
    assert!(seen.settled);
    let recovery = seen.recovery.unwrap();
    assert_eq!(recovery["ok"], false);
    assert!(
        recovery["error"]
            .as_str()
            .unwrap()
            .contains("manual_recovery")
    );
}

#[test]
fn a_task_that_cannot_be_read_is_tried_again_later() {
    let seen = released(FakeApi::default(), LAPSED, Vec::new());
    assert!(!seen.settled && seen.after().is_empty());
    let recovery = seen.recovery.unwrap();
    assert_eq!(recovery["again"], true);
    assert_eq!(recovery["summary"], "the network was away");
    assert_eq!(seen.events, ["checkpoint", "lapse_recovery"]);
}

#[test]
fn a_detail_that_does_not_say_how_the_task_stands_settles_the_attempt() {
    let unsaid = json!({"revision": 7, "attempts": [{"id": "a1", "generation": 2}]});
    for detail in [json!({}), unsaid] {
        assert!(matches!(standing(&detail, &lease()), Standing::Settled(_)));
    }
}

#[test]
fn a_recovery_step_whose_answer_was_lost_keeps_the_launch_for_another_try() {
    let steps = [ok(json!({})), ok(recovery()), ok(json!({})), ok(json!({}))];
    for lost in 0..steps.len() {
        let mut answers = steps[..lost].to_vec();
        answers.push(refused(LOST_EXIT, "outcome_unknown"));
        let seen = released(task(&[("a1", 2)]), LAPSED, answers);
        assert!(!seen.settled, "step {lost}");
        assert_eq!(seen.after().len(), lost + 1, "step {lost}");
        assert_eq!(seen.events, ["checkpoint", "lapse_recovery"]);
    }
}

#[test]
fn a_recovery_an_earlier_try_claimed_is_finished_where_it_ended() {
    let resolve = "recovery resolve --attempt=r1 --generation=3 --input=-";
    let release = "release --attempt=r1 --generation=3 --input=-";
    let close = "session close --yes";
    let state = |mode: &str| json!({"state": "active", "mode": mode});
    let claimed = recovering("in_progress", state("recovery"));
    let seen = released(claimed, LAPSED, Vec::new());
    assert_eq!(seen.after(), [resolve, release, close]);
    let resolved = recovering("in_progress", state("work"));
    let seen = released(resolved, LAPSED, Vec::new());
    assert_eq!(seen.after(), [release, close]);
    let done = recovering("ready", json!({"state": "released", "mode": "work"}));
    let seen = released(done, LAPSED, Vec::new());
    assert!(seen.settled);
    assert_eq!(seen.after(), [close]);
}

#[test]
fn a_recovery_that_lapsed_itself_is_recovered_again() {
    let state = json!({"state": "active", "mode": "recovery"});
    let lapsed = recovering("recovery_required", state);
    let seen = released(lapsed, LAPSED, vec![ok(json!({})), ok(recovery())]);
    let claim = "claim --task=t1 --revision=7 --mode=recovery";
    assert_eq!(seen.after()[..2], [CONNECT, claim]);
}

#[test]
fn a_lapsed_attempt_is_left_to_the_next_start_once_the_service_is_to_end() {
    let dir = tempfile::tempdir().unwrap();
    let answers = vec![refused(5, LAPSED), refused(5, LAPSED)];
    let signal = Arc::new(Signal::default());
    let mut work = work(&dir, task(&[("a1", 2)]), FakeCli::answering(answers))
        .interrupted_by(Interrupt::by(signal.clone()));
    signal.request(Request::Stop);
    let kept = work.release(&launch(), &lease(), "the network was away");
    assert!(kept.is_err(), "the launch's record must stay");
    assert_eq!(work.cli.commands(), ["checkpoint", "release"]);
    assert_eq!(events(&work), ["checkpoint"]);
}
