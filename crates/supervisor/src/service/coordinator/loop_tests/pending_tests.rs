//! What a checkpoint or release that was cut off leaves behind: a CLI that
//! refuses every other change until the saved one was sent again.
use super::*;
use crate::run_loop::record::MAX_RELEASE_TRIES;
use crate::service::interrupt::OVERDUE;

/// The one request a session of the coordinator CLI holds between saving it
/// and the service's answer, and what the service made of the attempt.
#[derive(Default)]
pub(super) struct Saved {
    /// The command to cut off, and whether the service still gets it.
    cut_off: Option<(&'static str, bool)>,
    /// The time after the stop is over: nothing more is run.
    over: bool,
    /// The service cannot be reached.
    offline: bool,
    /// The attempt's lease ran out; the claim of its recovery ends that.
    lapsed: bool,
    held: Option<(String, Vec<u8>)>,
    released: bool,
}

impl Saved {
    /// What `command` comes to; `None` leaves it to the test's other
    /// answers.
    pub(super) fn answer(&mut self, command: &str, input: &[u8]) -> Option<Result<CliOutput>> {
        if self.over {
            return Some(Err(anyhow::anyhow!(OVERDUE)));
        }
        match command {
            "retry" => Some(Ok(self.retry())),
            "checkpoint" | "release" => Some(self.send(command, input)),
            "claim" => {
                self.lapsed = false;
                None
            }
            _ => None,
        }
    }

    /// Saves a change and sends it, unless another one is held.
    fn send(&mut self, command: &str, input: &[u8]) -> Result<CliOutput> {
        let change = (command.to_owned(), input.to_vec());
        if (self.held.as_ref()).is_some_and(|held| *held != change) {
            return Ok(refused(2, "invalid_client_input"));
        }
        self.held = Some(change);
        if let Some((_, arrives)) = self.cut_off.take_if(|(cut, _)| *cut == command) {
            self.released |= arrives && command == "release";
            self.over = true;
            anyhow::bail!(OVERDUE);
        }
        Ok(self.deliver())
    }

    /// Sends the held change again.
    fn retry(&mut self) -> CliOutput {
        match self.held {
            Some(_) => self.deliver(),
            None => refused(2, "invalid_client_input"),
        }
    }

    /// The service's answer to the held change, which is then forgotten. It
    /// says `lease_expired` of a released attempt, too.
    fn deliver(&mut self) -> CliOutput {
        if self.offline {
            return refused(7, "transport_failure");
        }
        let releases = (self.held.take()).is_some_and(|(command, _)| command == "release");
        if self.released || self.lapsed {
            return refused(5, "lease_expired");
        }
        self.released = releases;
        ok(json!({}))
    }
}

/// A host whose claim is granted during a stop and whose `cut_off` command
/// is ended at its limit; `arrives` says whether the service still got it.
/// Returns what the next start finds.
fn stopped(cut_off: &'static str, arrives: bool) -> (tempfile::TempDir, Config, Commands) {
    let (dir, config) = setup();
    let saved = Rc::new(RefCell::new(Saved {
        cut_off: Some((cut_off, arrives)),
        ..Saved::default()
    }));
    let cli = Commands {
        stop_during: Some("claim"),
        saved: Some(saved.clone()),
        ..Commands::default()
    };
    let host = scripted(Behaviour::Exits, Recovery::Ended);
    iterate(&mut driver(dir.path(), &["t1"], host, cli), &config);
    let kept = LaunchRecord::load_all(&config);
    assert_eq!((kept.len(), kept[0].released), (1, false), "{cut_off}");
    assert!(saved.borrow().held.is_some(), "{cut_off}");
    saved.borrow_mut().over = false;
    let next = Commands {
        saved: Some(saved),
        ..Commands::default()
    };
    (dir, config, next)
}

#[test]
fn a_release_cut_off_by_a_stop_is_made_after_the_next_start_and_work_goes_on() {
    for (cut_off, arrives) in [
        ("checkpoint", false),
        ("checkpoint", true),
        ("release", false),
        ("release", true),
    ] {
        let (dir, config, cli) = stopped(cut_off, arrives);
        let (calls, saved) = (cli.calls.clone(), cli.saved.clone().unwrap());
        let host = scripted(Behaviour::Exits, Recovery::Ended);
        let mut driver = driver(dir.path(), &[], host, cli);
        assert_eq!(iterate(&mut driver, &config), Outcome::Idle, "{cut_off}");
        assert!(LaunchRecord::load_all(&config).is_empty(), "{cut_off}");
        assert!(saved.borrow().released && saved.borrow().held.is_none());
        let expected = ["checkpoint", "retry", "checkpoint", "release", "session"];
        assert_eq!(*calls.borrow(), expected, "{cut_off}");
        let ledger = events(dir.path());
        assert_eq!(ledger.iter().filter(|e| *e == "release").count(), 1);
    }
}

#[test]
fn a_saved_request_the_service_never_gets_keeps_the_record_until_it_can_be_reached() {
    let (dir, config, cli) = stopped("release", false);
    let saved = cli.saved.clone().unwrap();
    saved.borrow_mut().offline = true;
    let host = scripted(Behaviour::Exits, Recovery::Ended);
    let mut driver = driver(dir.path(), &["t1"], host, cli);
    assert!(matches!(iterate(&mut driver, &config), Outcome::Refused(_)));
    assert_eq!(LaunchRecord::load_all(&config).len(), 1);
    assert!(!saved.borrow().released);
    saved.borrow_mut().offline = false;
    iterate(&mut driver, &config);
    assert!(saved.borrow().released);
    assert!(LaunchRecord::load_all(&config).is_empty());
}

/// A launch left behind whose renewal never got its answer, and whose
/// lease runs out while the service cannot be reached.
fn lost_renewal() -> (tempfile::TempDir, Config, Commands) {
    let (dir, config, cli) = stopped("release", false);
    *cli.saved.as_ref().unwrap().borrow_mut() = Saved {
        offline: true,
        lapsed: true,
        held: Some(("renew".to_owned(), Vec::new())),
        ..Saved::default()
    };
    (dir, config, cli)
}

#[test]
fn a_loss_that_outlasts_five_polls_and_the_lease_is_recovered_without_a_restart() {
    let (dir, config, cli) = lost_renewal();
    let (calls, saved) = (cli.calls.clone(), cli.saved.clone().unwrap());
    let api = Queue {
        // The task after the one the lost launch had, which is held.
        tasks: vec!["t2".to_owned()],
        asked: Mutex::default(),
        attempt: "expired",
    };
    let host = scripted(Behaviour::Exits, Recovery::Ended);
    let mut driver = driver_over(dir.path(), api, host, cli);
    // The release that the stop cut off counted; a start would reset it.
    let tries = |config| LaunchRecord::load_all(config)[0].release_failures;
    let before = tries(&config);
    for _ in 0..3 * MAX_RELEASE_TRIES {
        let outcome = iterate(&mut driver, &config);
        assert!(matches!(outcome, Outcome::Refused(_)), "{outcome:?}");
    }
    assert_eq!(
        tries(&config),
        before,
        "an unanswered release used up a try"
    );
    saved.borrow_mut().offline = false;
    calls.borrow_mut().clear();
    let outcome = iterate(&mut driver, &config);
    assert!(matches!(outcome, Outcome::Launched { .. }), "{outcome:?}");
    let recovered = [
        "checkpoint",
        "retry",
        "checkpoint",
        "release",
        "connect",
        "claim",
        "recovery",
        "release",
        "session",
    ];
    assert_eq!(calls.borrow()[..recovered.len()], recovered);
}
