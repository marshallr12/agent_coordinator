//! A stop that arrives while a launch is being prepared, end to end through
//! the supervisor's loop: the preparation is given up at once, nothing is
//! claimed or started, and what was made is cleaned up.
use super::super::harness::Harnessed;
use super::super::launcher::LaunchSpec;
use super::super::pipe::Pipe;
use super::tests::{Fixed, launch};
use super::*;
use crate::config::Config;
use crate::run_loop::{Outcome, iterate};
use crate::service::interrupt::STOPPING;
use crate::service::lifecycle::{Request, Signal};
use crate::service::stand_in::{Ledger, Recorded, StandIn};
use crate::service::supervisor::{LoopDriver, Pace};
use std::path::Path;
use std::rc::Rc;
use std::sync::Arc;

/// How soon after the stop a preparation must have ended here. The
/// documented bound allows for the clean-up of a real launch as well.
const SOON: Duration = Duration::from_secs(10);

/// A runner whose clones are never done. It remembers each request's `op`.
#[derive(Clone, Default)]
struct Endless(Rc<RefCell<Vec<String>>>);

impl Link for Endless {
    fn ask(&mut self, request: &Value) -> Result<Value> {
        let op = request["op"].as_str().unwrap_or("").to_owned();
        self.0.borrow_mut().push(op.clone());
        Ok(match op.as_str() {
            "cloned" => json!({"ok": true, "done": false}),
            "recover" => json!({"ok": true, "launches": [], "unreadable": []}),
            _ => json!({"ok": true}),
        })
    }
}

/// [`Fixed`]'s plan, each launch in a clone.
pub(super) struct Cloning;

impl Planner for Cloning {
    fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)> {
        Fixed.plan(launch)
    }

    fn clone_at(&self, _launch: &Launch) -> Result<Option<At>> {
        Ok(Some(At::Base {
            branch: "main".into(),
            revision: "a".repeat(40),
        }))
    }
}

/// The machine's own clock.
pub(super) struct Real;

impl Pace for Real {
    fn now_ms(&self) -> i64 {
        i64::try_from(crate::shadow::now_ms()).unwrap()
    }

    fn pause(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn free_bytes(&self) -> Result<u64> {
        Ok(u64::MAX)
    }
}

/// Asks the service behind `signal` to stop a moment from now, and says
/// when it did.
fn stop_soon(signal: &Arc<Signal>) -> std::thread::JoinHandle<Instant> {
    let signal = signal.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        signal.request(Request::Stop);
        Instant::now()
    })
}

/// One poll of a loop below `root` with one item of work, its launches
/// planned by `planner` and prepared by `link`, stopped a moment after it
/// began: its outcome, and what the ledger says happened.
fn stopped_poll(root: &Path, planner: impl Planner, link: Endless) -> (Outcome, Vec<Value>) {
    for directory in ["queue", "state"] {
        std::fs::create_dir(root.join(directory)).unwrap();
    }
    std::fs::write(root.join("queue").join("item-a"), b"").unwrap();
    let config = Config {
        state_dir: root.join("state"),
        ..Config::default()
    };
    let (signal, ledger) = (Arc::new(Signal::default()), root.join("ledger.jsonl"));
    let host = RemoteHost::new(planner, link).interrupted_by(Interrupt::by(signal.clone()));
    let host = Recorded::new(host, Ledger::at(&ledger));
    let work = StandIn::new(&root.join("queue"), Ledger::at(&ledger));
    let mut driver = LoopDriver::new(host, work, Real, signal.clone());
    let asked = stop_soon(&signal);
    let outcome = iterate(&mut driver, &config);
    let took = asked.join().unwrap().elapsed();
    assert!(took < SOON, "the preparation went on for {took:?}");
    (outcome, Ledger::at(&ledger).events())
}

/// Fails unless the poll failed because of the stop and claimed nothing.
fn gave_up((outcome, events): (Outcome, Vec<Value>)) {
    let Outcome::Failed(why) = outcome else {
        panic!("{outcome:?}");
    };
    assert!(why.contains(STOPPING), "{why}");
    let claimed = events.iter().any(|event| event["event"] == "claim");
    assert!(!claimed, "claimed after the stop: {events:?}");
}

#[test]
fn a_stop_while_a_clone_is_made_ends_the_preparation_and_cleans_it_up() {
    let (root, link) = (tempfile::tempdir().unwrap(), Endless::default());
    gave_up(stopped_poll(root.path(), Cloning, link.clone()));
    let asked = link.0.borrow();
    assert!(asked.iter().any(|op| op == "cleanup"), "{asked:?}");
    assert!(!asked.iter().any(|op| op == "start"), "{asked:?}");
}

#[test]
fn a_stop_in_the_middle_of_the_tool_check_ends_the_preparation() {
    let root = tempfile::tempdir().unwrap();
    let (tools, pins) = (root.path().join("tools"), root.path().join("pins.json"));
    std::fs::create_dir(&tools).unwrap();
    // One file that takes seconds to hash.
    let large = std::fs::File::create(tools.join("large.exe")).unwrap();
    large.set_len(3 << 30).unwrap();
    let text = r#"{"schema":"agentc-tool-pins/1","files":{"large.exe":"00"}}"#;
    std::fs::write(&pins, text).unwrap();
    let signal = Arc::new(Signal::default());
    let limits = Fixed.plan(&launch()).unwrap().0.limits;
    let role = crate::profile::Role::Implementer;
    let planner = Harnessed::new(role, &tools, root.path(), limits)
        .pinned(&pins)
        .interrupted_by(Interrupt::by(signal.clone()));
    let asked = stop_soon(&signal);
    let refused = format!("{:#}", planner.admit(&launch()).unwrap_err());
    let took = asked.join().unwrap().elapsed();
    assert!(refused.contains(STOPPING), "{refused}");
    assert!(took < SOON, "the check went on for {took:?}");
}

#[test]
fn a_stop_while_the_harness_itself_is_read_ends_the_preparation() {
    let root = tempfile::tempdir().unwrap();
    let harness = root
        .path()
        .join(crate::host_runtime::windows::harness::HARNESS);
    let large = std::fs::File::create(harness).unwrap();
    large.set_len(3 << 30).unwrap();
    let signal = Arc::new(Signal::default());
    let limits = Fixed.plan(&launch()).unwrap().0.limits;
    let role = crate::profile::Role::Implementer;
    // Without pins only the tools a launch runs are read.
    let planner = Harnessed::new(role, root.path(), root.path(), limits)
        .interrupted_by(Interrupt::by(signal.clone()));
    let asked = stop_soon(&signal);
    let refused = format!("{:#}", planner.admit(&launch()).unwrap_err());
    let took = asked.join().unwrap().elapsed();
    assert!(refused.contains(STOPPING), "{refused}");
    assert!(took < SOON, "the reading went on for {took:?}");
}

#[test]
fn once_the_stop_was_asked_for_nothing_is_prepared_or_started() {
    let (signal, link) = (Arc::new(Signal::default()), Endless::default());
    let interrupt = Interrupt::by(signal.clone());
    let mut host = RemoteHost::new(Fixed, link.clone()).interrupted_by(interrupt);
    let (prepared, late) = (launch(), launch());
    host.prepare(&prepared).unwrap();
    signal.request(Request::Preshutdown);
    let refused = host.start(&prepared).unwrap_err().to_string();
    assert_eq!(refused, STOPPING);
    assert_eq!(host.prepare(&late).unwrap_err().to_string(), STOPPING);
    assert_eq!(*link.0.borrow(), ["prepare"]);
}

/// A runner's pipe that is there and whose client is never answered.
fn silent_runner() -> (Pipe, String, String) {
    let me = super::super::token::current_user_sid().unwrap();
    let name = format!("agentc-test-silent-{}", Uuid::new_v4().simple());
    let pipe = Pipe::create(&name, &me, &me, None).unwrap();
    (pipe, name, me)
}

#[test]
fn a_runner_that_never_answers_is_not_waited_for_long_after_a_stop() {
    let (_pipe, name, me) = silent_runner();
    let signal = Arc::new(Signal::default());
    let mut link = PipeLink::new(&name, &me).interrupted_by(Interrupt::by(signal.clone()));
    link.late = Duration::from_secs(1);
    let asked = stop_soon(&signal);
    let request = json!({"op": "recover"});
    let given_up = link.ask(&request).unwrap_err();
    let took = asked.join().unwrap().elapsed();
    assert_eq!(given_up.to_string(), OVERDUE);
    assert!(took >= link.late && took < SOON, "waited {took:?}");
    let again = Instant::now();
    assert_eq!(link.ask(&request).unwrap_err().to_string(), OVERDUE);
    assert!(again.elapsed() < link.late, "it was asked again");
}
