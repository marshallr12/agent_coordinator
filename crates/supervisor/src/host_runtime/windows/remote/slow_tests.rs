//! A stop while the runner is slow: the real loop, runtime, link and pipe,
//! with a scripted runner that takes a while over each answer. However many
//! requests a preparation still has to make, they share one limit.
use super::super::launcher::{LaunchSpec, Staged};
use super::super::pipe::{Accepted, Line, Pipe};
use super::stop_tests::{Cloning, Real};
use super::tests::{Fixed, launch};
use super::*;
use crate::config::Config;
use crate::run_loop::iterate;
use crate::service::lifecycle::{Request, Signal};
use crate::service::stand_in::{Ledger, Recorded, StandIn};
use crate::service::supervisor::LoopDriver;
use std::path::Path;
use std::sync::Arc;
use std::thread::JoinHandle;

/// How long the link waits after a stop here, instead of [`LATE_ANSWER`].
const LATE: Duration = Duration::from_secs(2);
/// An answer within [`LATE`], of which no two are.
const SLOW: Duration = Duration::from_millis(1500);
/// What else a poll may take once it no longer waits for the runner.
const REST: Duration = Duration::from_secs(2);

/// An implementer's launches: a clone, two staged files and a prompt.
struct Implementing;

impl Planner for Implementing {
    fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)> {
        Fixed.plan(launch)
    }

    fn harness(&self) -> bool {
        true
    }

    fn clone_at(&self, launch: &Launch) -> Result<Option<At>> {
        Cloning.clone_at(launch)
    }

    fn staged(&self, _launch: &Launch) -> Result<Vec<(Staged, String)>> {
        Ok(vec![
            (Staged::RoleSettings, "{}".into()),
            (Staged::LaunchShell, "x".into()),
        ])
    }
}

/// When the service was asked to stop, and each `op` asked for since.
type Seen = (Instant, Vec<String>);

/// A runner that has the service asked to stop at the `nth` request `op`
/// and then takes `slow` over each answer, until its client is gone.
struct Script {
    op: &'static str,
    nth: usize,
    slow: Duration,
    signal: Arc<Signal>,
}

impl Script {
    /// Serves the one client of `pipe`.
    fn serve(self, mut pipe: Pipe) -> Seen {
        let patience = Duration::from_secs(30);
        let Accepted::Client(mut session) = pipe.accept(patience).unwrap() else {
            panic!("no client came");
        };
        let (mut stopped, mut since, mut met) = (None, Vec::new(), 0);
        while let Ok(Line::Request(bytes)) = session.read_line(patience) {
            let request: Value = serde_json::from_slice(&bytes).unwrap();
            let op = request["op"].as_str().unwrap().to_owned();
            met += usize::from(op == self.op);
            if stopped.is_none() && met == self.nth {
                stopped = Some(Instant::now());
                self.signal.request(Request::Stop);
            }
            let answer = answered(&op);
            if stopped.is_some() {
                since.push(op);
                std::thread::sleep(self.slow);
            }
            let _ = session.write_all(format!("{answer}\n").as_bytes());
        }
        (stopped.expect("the request never came"), since)
    }
}

/// The runner's answer to `op`; every clone is made at once.
fn answered(op: &str) -> Value {
    match op {
        "cloned" => json!({"ok": true, "done": true, "base": "a".repeat(40)}),
        "recover" => json!({"ok": true, "launches": [], "unreadable": []}),
        _ => json!({"ok": true}),
    }
}

/// `script` serving a new pipe, and a link to it that waits [`LATE`].
fn slow_runner(script: Script) -> (JoinHandle<Seen>, PipeLink) {
    let me = super::super::token::current_user_sid().unwrap();
    let name = format!("agentc-test-slow-{}", Uuid::new_v4().simple());
    let pipe = Pipe::create(&name, &me, &me, None).unwrap();
    let interrupt = Interrupt::by(script.signal.clone());
    let mut link = PipeLink::new(&name, &me).interrupted_by(interrupt);
    link.late = LATE;
    (std::thread::spawn(move || script.serve(pipe)), link)
}

/// Polls once below `root`, with one item of work, over `link`.
fn poll(root: &Path, link: PipeLink, signal: &Arc<Signal>) {
    for directory in ["queue", "state"] {
        std::fs::create_dir(root.join(directory)).unwrap();
    }
    std::fs::write(root.join("queue").join("item-a"), b"").unwrap();
    let config = Config {
        state_dir: root.join("state"),
        ..Config::default()
    };
    let ledger = root.join("ledger.jsonl");
    let host = RemoteHost::new(Implementing, link).interrupted_by(Interrupt::by(signal.clone()));
    let host = Recorded::new(host, Ledger::at(&ledger));
    let work = StandIn::new(&root.join("queue"), Ledger::at(&ledger));
    iterate(
        &mut LoopDriver::new(host, work, Real, signal.clone()),
        &config,
    );
}

/// A poll whose runner has the stop asked for at the `nth` request `op` and
/// is `slow` from then on: how long after the stop it ended, and what the
/// runner was asked since, once the runner has seen its client leave.
fn stopped_at(op: &'static str, nth: usize, slow: Duration) -> (Duration, Vec<String>) {
    let (root, signal) = (tempfile::tempdir().unwrap(), Arc::new(Signal::default()));
    let (runner, link) = slow_runner(Script {
        op,
        nth,
        slow,
        signal: signal.clone(),
    });
    poll(root.path(), link, &signal);
    let ended = Instant::now();
    let (stopped, asked) = runner.join().unwrap();
    (ended.duration_since(stopped), asked)
}

#[test]
fn a_slow_runner_s_answers_share_one_limit_wherever_the_stop_comes() {
    // The third file staged is the prompt, after the claim.
    let cases = [
        ("prepare", 1, "recover"),
        ("stage", 1, "recover"),
        ("clone", 1, "cleanup"),
        ("cloned", 1, "recover"),
        ("stage", 3, "recover"),
    ];
    for (op, nth, last) in cases {
        let (took, asked) = stopped_at(op, nth, SLOW);
        assert!(took < LATE + REST, "{op} {nth}: {took:?}, asked {asked:?}");
        assert_eq!(asked, [op, last], "a stop at {op} {nth}");
    }
}

#[test]
fn a_prepare_answered_too_late_ends_the_wait_and_leaves_the_runner_without_a_client() {
    // Longer than the link waits. The script returns only once its client
    // left, which is when a runner removes what was never started.
    let (took, asked) = stopped_at("prepare", 1, LATE * 2);
    assert!(took >= LATE && took < LATE + REST, "{took:?}");
    assert_eq!(asked, ["prepare"], "nothing more was asked");
}

#[test]
fn each_answer_about_a_started_launch_has_the_whole_limit() {
    let signal = Arc::new(Signal::default());
    let (runner, mut link) = slow_runner(Script {
        op: "observe",
        nth: 1,
        slow: SLOW,
        signal,
    });
    link.looks_after(true);
    for _ in 0..3 {
        link.ask(&json!({"op": "observe"})).unwrap();
    }
    link.looks_after(false);
    link.ask(&json!({"op": "cleanup"})).unwrap();
    let over = link.ask(&json!({"op": "recover"})).unwrap_err();
    assert_eq!(over.to_string(), OVERDUE);
    drop(link);
    runner.join().unwrap();
}

/// A link that starts every launch and remembers what it was told to look
/// after.
#[derive(Default)]
struct Told(Vec<bool>);

impl Link for Told {
    fn ask(&mut self, request: &Value) -> Result<Value> {
        let mut answer = answered(request["op"].as_str().unwrap());
        answer["pid"] = json!(7);
        Ok(answer)
    }

    fn looks_after(&mut self, started: bool) {
        self.0.push(started);
    }
}

#[test]
fn a_launch_is_looked_after_from_its_start_to_its_cleanup() {
    let (mut host, launch) = (RemoteHost::new(Fixed, Told::default()), launch());
    host.prepare(&launch).unwrap();
    host.start(&launch).unwrap();
    host.cleanup(&launch).unwrap();
    assert_eq!(host.link.borrow().0, [false, true, false]);
}
