//! What settles left reviews and the next client of the reviewer runner: the
//! real link and planner, a real runner and its pipe, which has one instance.
use super::super::harness_launches::left_reviews;
use super::super::pipe::Pipe;
use super::super::runner::Runner;
use super::tests::serve_one;
use super::*;
use crate::config::Config;
use crate::run_loop::health::Vendor;
use crate::run_loop::review_cost::ReviewLaunch;
use crate::service::lifecycle::{Request, Signal};
use crate::service::supervisor::SupervisorSettings;
use std::sync::Arc;

/// Writes down a review launch that an earlier supervisor started.
fn leave_a_launch(config: &Config) {
    let record = ReviewLaunch {
        session: Uuid::new_v4(),
        project: "p".into(),
        task: "t".into(),
        activity: "a".into(),
        attempt: "at".into(),
        vendor: Vendor::primary(&config.run),
        choice: None,
        boot_id: String::new(),
        recorded_ms: 1,
        job: None,
        root: None,
        unstarted: false,
    };
    record.save(config).unwrap();
}

/// Looks for a left launch at the runner of the pipe `name`, then asks that
/// runner as its next client while what looked is still there, then looks
/// again. The two looks' answers, and the other client's.
fn look_ask_look(name: &str, account: &str) -> [Option<String>; 3] {
    let state = tempfile::tempdir().unwrap();
    let config = Config {
        state_dir: state.path().to_owned(),
        ..Config::default()
    };
    let settings = SupervisorSettings {
        reviewer_runner_pipe: name.to_owned(),
        reviewer_runner_sid: account.to_owned(),
        ..SupervisorSettings::default()
    };
    // A wait for the launch's end is over after one tick.
    let signal = Arc::new(Signal::default());
    signal.request(Request::Stop);
    leave_a_launch(&config);
    let mut left = left_reviews(&settings, &config, signal);
    let first = left.recover();
    let other = PipeLink::new(name, account).ask(&json!({"op": "recover"}));
    let other = other.err().map(|error| format!("{error:#}"));
    [first, other, left.recover()]
}

/// The answers of [`look_ask_look`] at a runner that serves `clients` in
/// turn, with an entry in its journal that cannot be read when `torn`.
fn at_a_runner(torn: bool, clients: usize) -> [Option<String>; 3] {
    let me = super::super::token::current_user_sid().unwrap();
    let name = format!("agentc-test-left-{}", Uuid::new_v4().simple());
    let mut pipe = Pipe::create(&name, &me, &me, None).unwrap();
    let state = tempfile::tempdir().unwrap();
    let mut runner = Runner::new(state.path()).unwrap();
    if torn {
        std::fs::write(state.path().join("torn.json"), "{").unwrap();
    }
    let asker = std::thread::spawn(move || look_ask_look(&name, &me));
    for _ in 0..clients {
        serve_one(&mut pipe, &mut runner);
    }
    asker.join().unwrap()
}

#[test]
fn the_next_client_is_served_after_a_left_launch_was_settled() {
    // The second look finds nothing left and does not ask the runner.
    assert_eq!(at_a_runner(false, 2), [None, None, None]);
}

#[test]
fn the_next_client_and_the_next_look_are_served_after_one_that_may_still_run() {
    let [first, other, second] = at_a_runner(true, 3);
    assert_eq!(other, None, "the runner did not serve its next client");
    for look in [first, second] {
        let reason = look.expect("the runner cannot say that it ended");
        assert!(reason.contains("may still run"), "{reason}");
    }
}
