//! The whole output of a launch that is over, read for good.
use super::tests::{Fixed, launch};
use super::*;
use crate::host_runtime::windows::launcher::LaunchSpec;
use std::rc::Rc;

/// The output the runner of these tests has.
const TEXT: &[u8] = b"{\"a\":1}\n{\"b\":2}\n";

/// A runner that holds one launch and hands out its output in parts.
struct Runner {
    /// What its journal says of the launch; `None` when it is not there.
    entry: Option<(&'static str, &'static str)>,
    /// What `observe` answers.
    state: &'static str,
    /// The answer to the reads from this offset on, instead of the file.
    fails: Option<(usize, Option<Value>)>,
}

impl Runner {
    /// The answer to a read: eight bytes at most, or the failure.
    fn read(&self, request: &Value) -> Result<Value> {
        let from = request["offset"].as_u64().unwrap() as usize;
        if let Some((at, answer)) = &self.fails
            && from >= *at
        {
            return answer.clone().context("the pipe broke");
        }
        let part = &TEXT[from..TEXT.len().min(from + 8)];
        Ok(json!({"ok": true, "size": TEXT.len(), "hex": hex::encode(part)}))
    }
}

/// The link to a [`Runner`], for the launch named here.
struct Parts(Rc<RefCell<Runner>>, String);

impl Link for Parts {
    fn ask(&mut self, request: &Value) -> Result<Value> {
        let runner = self.0.borrow();
        let entry = |(stage, verdict): (&str, &str)| json!({"launch": self.1, "stage": stage, "verdict": verdict});
        match request["op"].as_str() {
            Some("recover") => {
                let launches: Vec<Value> = runner.entry.map(entry).into_iter().collect();
                Ok(json!({"ok": true, "launches": launches, "unreadable": []}))
            }
            Some("observe") => Ok(json!({"ok": true, "state": runner.state, "code": 0})),
            Some("read") => runner.read(request),
            _ => Ok(json!({"ok": true})),
        }
    }
}

/// [`Fixed`]'s plan, said to run a harness.
struct Harness;

impl Planner for Harness {
    fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)> {
        Fixed.plan(launch)
    }

    fn harness(&self) -> bool {
        true
    }
}

/// A host whose runner holds the ended launch, that runner and the launch.
fn ended() -> (RemoteHost<Harness, Parts>, Rc<RefCell<Runner>>, Launch) {
    let (launch, runner) = (
        launch(),
        Runner {
            entry: Some(("started", "held")),
            state: "exited",
            fails: None,
        },
    );
    let runner = Rc::new(RefCell::new(runner));
    let link = Parts(runner.clone(), launch.session_id.to_string());
    (RemoteHost::new(Harness, link), runner, launch)
}

/// What a runner says of a path that is not there, or that it cannot open.
fn refused(missing: bool) -> Option<Value> {
    Some(json!({"ok": false, "error": "refused by the test", "missing": missing}))
}

#[test]
fn an_output_is_read_to_its_end() {
    let (host, _, launch) = ended();
    assert_eq!(host.final_output(&launch).unwrap().as_deref(), Some(TEXT));
}

#[test]
fn a_read_that_fails_at_once_or_in_the_middle_is_no_answer_and_is_made_up_for_later() {
    for (at, answer) in [
        (0, None),
        (8, None),
        (0, refused(false)),
        (8, refused(false)),
    ] {
        let (host, runner, launch) = ended();
        runner.borrow_mut().fails = Some((at, answer));
        assert!(host.final_output(&launch).is_err(), "from {at}");
        runner.borrow_mut().fails = None;
        assert_eq!(host.final_output(&launch).unwrap().as_deref(), Some(TEXT));
    }
}

#[test]
fn an_answer_that_ends_before_the_file_does_is_no_whole_output() {
    let (host, runner, launch) = ended();
    let short = json!({"ok": true, "size": TEXT.len(), "hex": ""});
    runner.borrow_mut().fails = Some((8, Some(short)));
    assert!(host.final_output(&launch).is_err());
}

#[test]
fn an_output_that_is_gone_or_was_never_made_is_none() {
    let (host, runner, launch) = ended();
    runner.borrow_mut().fails = Some((0, refused(true)));
    assert_eq!(host.final_output(&launch).unwrap(), None);
    let (host, runner, launch) = ended();
    runner.borrow_mut().entry = None;
    assert_eq!(host.final_output(&launch).unwrap(), None);
}

#[test]
fn what_was_read_before_the_runner_removed_the_launch_is_its_output() {
    let (host, runner, launch) = ended();
    assert!(host.output(&launch).is_some());
    runner.borrow_mut().entry = None;
    assert_eq!(host.final_output(&launch).unwrap().as_deref(), Some(TEXT));
}

#[test]
fn a_launch_that_may_still_write_has_no_final_output_yet() {
    for (verdict, state) in [("held", "running"), ("may_be_running", "exited")] {
        let (host, runner, launch) = ended();
        runner.borrow_mut().entry = Some(("started", verdict));
        runner.borrow_mut().state = state;
        assert!(host.final_output(&launch).is_err(), "{verdict} {state}");
    }
}
