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
        .map(|(id, generation)| json!({"id": id, "generation": generation}))
        .collect();
    FakeApi {
        detail: Some(json!({"revision": 7, "attempts": listed})),
        ..FakeApi::default()
    }
}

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
    work.release(&launch(), &lease(), "the network was away")
        .unwrap();
    let made = work.cli.calls.borrow();
    let calls = made.iter().map(|c| (c.1.join(" "), c.2.clone())).collect();
    let ledger = work.ledger.events();
    let recovery = ledger.iter().find(|e| e["event"] == "lapse_recovery");
    Released {
        calls,
        events: events(&work),
        recovery: recovery.cloned(),
    }
}

/// What [`released`] saw.
struct Released {
    calls: Vec<(String, String)>,
    events: Vec<String>,
    recovery: Option<Value>,
}

impl Released {
    /// The commands run after the refused release, without their inputs.
    fn after(&self) -> Vec<&str> {
        self.calls[2..].iter().map(|c| c.0.as_str()).collect()
    }
}

#[test]
fn a_lapsed_attempt_is_recovered_and_released_before_the_session_closes() {
    let seen = released(task(&[("a1", 2)]), LAPSED, vec![ok(recovery())]);
    let wanted = [
        "claim --task=t1 --revision=7 --mode=recovery",
        "recovery resolve --attempt=r1 --generation=3 --input=-",
        "release --attempt=r1 --generation=3 --input=-",
        "session close --yes",
    ];
    assert_eq!(seen.after(), wanted);
    let resolved: Value = serde_json::from_str(&seen.calls[3].1).unwrap();
    assert_eq!(resolved["disposition"], "restart");
    let handoff: Value = serde_json::from_str(&seen.calls[4].1).unwrap();
    assert_eq!(handoff, json!({"summary": "the network was away"}));
    let order = ["checkpoint", "release", "lapse_recovery", "session_close"];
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
    let api = FakeApi {
        detail: Some(detail),
        ..FakeApi::default()
    };
    let seen = released(api, LAPSED, Vec::new());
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
fn a_refused_recovery_is_recorded_and_the_launch_still_counts_as_released() {
    let refusal = vec![refused(4, "manual_recovery")];
    let seen = released(task(&[("a1", 2)]), LAPSED, refusal);
    let claim = "claim --task=t1 --revision=7 --mode=recovery";
    assert_eq!(seen.after(), [claim, "session close --yes"]);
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
fn a_task_that_cannot_be_read_is_left_as_it_is() {
    let seen = released(FakeApi::default(), LAPSED, Vec::new());
    assert_eq!(seen.after(), ["session close --yes"]);
    assert_eq!(seen.recovery.unwrap()["ok"], false);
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
