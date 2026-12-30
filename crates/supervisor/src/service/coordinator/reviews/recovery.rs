//! What a reviewer's launch leaves when it is over, or when the supervisor
//! that started it stopped first.
//!
//! Each launch is written down ([`ReviewLaunch`]) before it is prepared. The
//! record goes once the launch is removed and its cost is in the ledger, so
//! a record that is there between two reviews belongs to a launch nobody
//! looked after: its supervisor stopped, or it could not be removed then.
//! [`Settling::settle_earlier`] ends such a launch and removes it, for a host
//! that reviews and, through [`LeftBehind`], for one that does not now.
//!
//! Its verdict is not read. The supervisor that claimed the review is gone,
//! the review's lease is not renewed, and whoever claims the review next
//! decides it.
//!
//! Until the start is asked for, the record says that it was not
//! ([`ReviewLaunch::unstarted`]). Such a launch cannot run, also when nobody
//! can be asked about it, so it is removed when that is possible and holds
//! nothing else back.
use super::{HostReviewer, Tick};
use crate::config::Config;
use crate::host_runtime::{HostRuntime, Recovery, StartIntent};
use crate::run_loop::cost;
use crate::run_loop::lease::Lease;
use crate::run_loop::record::LaunchRecord;
use crate::run_loop::review::{LeftReviews, Review, ReviewClaim};
use crate::run_loop::review_cost::{self, ReviewLaunch};
use crate::run_loop::{Launch, Suggestion};
use crate::service::coordinator::Cli;
use anyhow::{Context, Result};
use std::collections::BTreeSet;
use std::time::{SystemTime, UNIX_EPOCH};
use uuid::Uuid;

/// How many looks an earlier launch is given to end, a tick apart: a minute.
/// A runner that was started again right after it stopped still finds its
/// predecessor's process for a moment.
const LOOKS: u32 = 60;

/// Milliseconds since the epoch.
fn now_ms() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| since.as_millis() as i64)
}

/// `launch` as the record the host is asked about. The host goes by its
/// session; a review's generation is not kept, and nothing is sent with it.
fn asked(launch: &Launch, recorded: &ReviewLaunch) -> LaunchRecord {
    let lease = Lease {
        attempt: recorded.attempt.clone(),
        generation: 0,
        renew_after_seconds: 0,
        progress_age_ms: 0,
    };
    let intent = StartIntent {
        job: recorded.job.clone(),
        ..StartIntent::default()
    };
    let mut record = LaunchRecord::new(launch, &lease, &intent, recorded.recorded_ms);
    if let Some(root) = &recorded.root {
        record.identify(root);
    }
    record
}

impl<H: HostRuntime, C: Cli> HostReviewer<H, C> {
    /// The record of the launch that is to judge `review`.
    pub(super) fn recorded(&self, review: &Review, claim: &ReviewClaim) -> ReviewLaunch {
        ReviewLaunch {
            session: claim.session,
            project: self.parts.project.clone(),
            task: review.subject.clone(),
            activity: review.activity.clone(),
            attempt: claim.attempt.clone(),
            vendor: claim.choice.vendor.clone(),
            choice: claim.choice.recorded(),
            boot_id: String::new(),
            recorded_ms: now_ms(),
            job: None,
            root: None,
            unstarted: true,
        }
    }

    /// Saves `recorded` again. A failure is only logged: the record is there,
    /// and a launch it does not identify is judged by its runner alone.
    pub(super) fn note(&self, recorded: &ReviewLaunch) {
        if let Err(error) = recorded.save(&self.parts.config) {
            eprintln!("agentc-supervisor run: record the review launch: {error:#}");
        }
    }

    /// Writes down that the start of the launch is asked for. Without that no
    /// start may be: its record would say that nothing of it can run.
    pub(super) fn note_start(&self, recorded: &mut ReviewLaunch) -> Result<()> {
        recorded.unstarted = false;
        let saved = recorded.save(&self.parts.config);
        saved.context("record the start of the review launch")
    }

    /// What settles this reviewer's launches.
    fn settling(&mut self) -> Settling<'_, H> {
        Settling {
            host: &mut self.host,
            config: &self.parts.config,
            tick: &mut self.parts.tick,
            uncosted: &mut self.uncosted,
        }
    }

    /// Records what the ended `launch` cost and removes it
    /// ([`Settling::settle`]), and forgets what was held for it.
    pub(super) fn settle(&mut self, launch: &Launch, recorded: &ReviewLaunch) {
        self.settling().settle(launch, recorded);
        (self.parts.name)(launch.session_id, None);
    }

    /// Ends and removes every launch an earlier supervisor left. Says why no
    /// other launch may start yet when one of them may still run.
    pub(super) fn settle_earlier(&mut self) -> Option<String> {
        self.settling().settle_earlier()
    }
}

/// Settles the launches that were left on a host that takes no reviews now:
/// its harness is off, a probe runs, or it has no reviewer credential. It
/// makes no coordinator call.
pub struct LeftBehind<H: HostRuntime> {
    host: H,
    config: Config,
    tick: Tick,
    uncosted: BTreeSet<Uuid>,
}

impl<H: HostRuntime> LeftBehind<H> {
    /// The launches recorded in `config`'s state directory, which ran at
    /// `host`; a wait for their end goes on while `tick` says so.
    pub fn new(host: H, config: Config, tick: Tick) -> Self {
        Self {
            host,
            config,
            tick,
            uncosted: BTreeSet::new(),
        }
    }
}

impl<H: HostRuntime> LeftReviews for LeftBehind<H> {
    /// The runner serves one client at a time, and this one is not the only
    /// one it has: the reviewer side or a probe comes next. So the
    /// connection is closed after each look, whatever the look came to.
    fn recover(&mut self) -> Option<String> {
        let mut settling = Settling {
            host: &mut self.host,
            config: &self.config,
            tick: &mut self.tick,
            uncosted: &mut self.uncosted,
        };
        let reason = settling.settle_earlier();
        self.host.leave();
        reason
    }
}

/// What it takes to end, pay for and remove a recorded launch: the host it
/// ran at and this host's files, but neither a credential nor the
/// coordinator.
struct Settling<'a, H: HostRuntime> {
    host: &'a mut H,
    config: &'a Config,
    tick: &'a mut Tick,
    /// The launches it was said of that no cost is recorded for them.
    uncosted: &'a mut BTreeSet<Uuid>,
}

impl<H: HostRuntime> Settling<'_, H> {
    /// Records what the ended `launch` cost, once, and removes it. Its
    /// record stays when either fails, and the next poll tries again.
    fn settle(&mut self, launch: &Launch, recorded: &ReviewLaunch) {
        if self.paid(launch, recorded) && self.discard(launch) {
            ReviewLaunch::remove(self.config, &launch.session_id);
            self.uncosted.remove(&launch.session_id);
        }
    }

    /// Whether the cost of the ended `launch` is in the ledger, or it has
    /// none: one that was never started spent nothing. It is not while its
    /// output can still be read later: a cost is recorded once, so a part of
    /// the output would leave it too low for good.
    fn paid(&mut self, launch: &Launch, recorded: &ReviewLaunch) -> bool {
        if recorded.unstarted || cost::review_settled(self.config, recorded) {
            return true;
        }
        let session = launch.session_id;
        let output = match self.host.final_output(launch) {
            Ok(output) => output.filter(|bytes| !bytes.is_empty()),
            Err(error) => {
                eprintln!(
                    "agentc-supervisor run: the cost of review launch {session} is not recorded \
                     yet, and the launch is kept: {error:#}"
                );
                return false;
            }
        };
        if output.is_none() {
            self.say_uncosted(session);
        }
        review_cost::settle(self.config, recorded, output.as_deref(), now_ms())
    }

    /// Says once that the launch `session` has no cost to record.
    fn say_uncosted(&mut self, session: Uuid) {
        if self.uncosted.insert(session) {
            eprintln!(
                "agentc-supervisor run: review launch {session} has no output to read, so no cost \
                 is recorded for it"
            );
        }
    }

    /// Ends and removes every launch an earlier supervisor left. Says why no
    /// other launch may start yet when one of them may still run.
    fn settle_earlier(&mut self) -> Option<String> {
        let left = ReviewLaunch::load_all(self.config);
        left.iter().find_map(|recorded| self.settle_left(recorded))
    }

    /// Settles one launch that was left; the reason when it may still run.
    /// One whose start was never asked for is not waited for.
    fn settle_left(&mut self, recorded: &ReviewLaunch) -> Option<String> {
        let (launch, session) = (self.left(recorded), recorded.session);
        eprintln!("agentc-supervisor run: ending review launch {session}, which was left");
        if !recorded.unstarted && !self.ended(&launch, recorded) {
            return Some(format!("review launch {session} may still run"));
        }
        self.settle(&launch, recorded);
        None
    }

    /// The launch `recorded` names.
    fn left(&self, recorded: &ReviewLaunch) -> Launch {
        let suggestion = Suggestion {
            task: recorded.task.clone(),
            revision: 0,
            title: String::new(),
        };
        let (config, session) = (self.config, recorded.session);
        let mut launch = Launch::at(config, &recorded.project, suggestion, session);
        launch.vendor = recorded.vendor.clone();
        launch
    }

    /// Has the host end `launch` and waits until it says so, for [`LOOKS`]
    /// ticks or until the service is asked to stop.
    fn ended(&mut self, launch: &Launch, recorded: &ReviewLaunch) -> bool {
        let record = asked(launch, recorded);
        let over = |host: &H| host.recover(&record, now_ms()) == Recovery::Ended;
        if over(self.host) {
            return true;
        }
        self.host.terminate(launch);
        for _ in 0..LOOKS {
            if over(self.host) {
                return true;
            }
            if !(self.tick)() {
                return false;
            }
        }
        false
    }

    /// Removes the launch and says whether it is gone.
    fn discard(&mut self, launch: &Launch) -> bool {
        let removed = self.host.cleanup(launch);
        if let Err(error) = &removed {
            eprintln!("agentc-supervisor run: review cleanup: {error:#}");
        }
        removed.is_ok()
    }
}
