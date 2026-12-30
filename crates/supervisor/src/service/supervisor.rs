//! The supervisor's own service role: the existing live loop
//! ([`crate::run_loop::run`]) over a [`LoopDriver`].
//!
//! The loop already knows how to end: once [`Driver::stopping`] is true it
//! claims nothing more, asks a running launch to stop, terminates it after
//! `[run] drain_seconds`, releases its attempt and returns; after a restart
//! it settles what the earlier run left through the host runtime's
//! `recover`. A service only has to make `stopping` follow the stop or
//! preshutdown its control handler recorded ([`Signal`]) and keep reporting
//! until the loop has returned ([`super::stop_reports`]).
//!
//! Where the work comes from is a [`Work`]. On Windows there are three:
//! [`NoHarness`], which claims nothing because no provider harness is
//! supported there; the acceptance stand-in ([`super::stand_in::StandIn`]),
//! which never contacts a coordinator; and a coordinator project
//! ([`super::coordinator::CoordinatorWork`], step 8a), whose launches still
//! run a fixture until a provider harness driver exists.
use super::authority::{ACTIVE, Authority, Held};
use super::caps::{Caps, QuietHours};
use super::coordinator::CoordinatorSettings;
use super::coordinator::launch_calls::{self, Callers, Live, LiveLaunch};
use super::harness_settings::HarnessSettings;
use super::lifecycle::Signal;
use super::pipe_policy::{checked_sid, pipe_path};
use super::probe::ProbeSettings;
use super::stand_in::{StandIn, StandInSettings};
use super::tool_probe::ToolProbeSettings;
use crate::host_runtime::HostRuntime;
use crate::profile::{Harness, Role};
use crate::run_loop::lease::Lease;
use crate::run_loop::review::{LeftReviews, ReviewDriver};
use crate::run_loop::{Driver, Launch};
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

/// Why a Windows supervisor without a stand-in claims nothing.
pub const NO_HARNESS: &str = "no provider harness is supported on Windows; \
     the supervisor service claims nothing";

/// The `[windows_supervisor]` table of the supervisor configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct SupervisorSettings {
    /// The service's name, as registered with the Service Control Manager.
    pub name: String,
    /// Where the loop keeps its launch records and heartbeat. It replaces
    /// the configuration's `state_dir` for this service.
    pub state_dir: PathBuf,
    /// The runner service's pipe, below `\\.\pipe\`.
    pub runner_pipe: String,
    /// The runner service's account, as SID text. A pipe it does not own is
    /// never used. Empty: the service refuses to start.
    pub runner_sid: String,
    /// The reviewer runner service's pipe, below `\\.\pipe\`. Only the role
    /// probe launches through it; the loop's launches go to `runner_pipe`.
    pub reviewer_runner_pipe: String,
    /// The reviewer runner service's account, as SID text. Empty: there is
    /// no reviewer runner. When set, the role probe launches through it and
    /// the launch-calls pipe serves it.
    pub reviewer_runner_sid: String,
    /// Seconds between status reports while the service is stopping.
    pub status_interval_seconds: u64,
    /// The authority pipe the publication broker asks before each push,
    /// below `\\.\pipe\`.
    pub authority_pipe: String,
    /// The publication broker's account, as SID text: the only client the
    /// authority pipe serves. Empty: the pipe is not served, and a broker
    /// that asks is refused every push.
    pub publication_broker_sid: String,
    /// The pipe on which the supervisor answers forwarded launch
    /// coordinator calls ([`launch_calls`]), below `\\.\pipe\`. It is
    /// served while a coordinator is enabled, and during the role probe's
    /// round with the probe's answerer, to `runner_sid` and
    /// `reviewer_runner_sid` only.
    pub launch_calls_pipe: String,
    /// The acceptance stand-in; off by default.
    pub stand_in: StandInSettings,
    /// Work from a coordinator project; off by default. Never on together
    /// with the stand-in.
    pub coordinator: CoordinatorSettings,
    /// Whether a coordinator's launches run the provider harness, and
    /// where its parts are; off by default. Only with a coordinator.
    pub harness: HarnessSettings,
    /// The role probe of step 8b, run once instead of taking work; off by
    /// default. Never on together with the stand-in or a coordinator.
    pub probe: ProbeSettings,
    /// The tool probe of step 8g, run once instead of taking work; off by
    /// default.
    pub tool_probe: ToolProbeSettings,
    /// The bounds of each launch and how many are admitted at once.
    pub caps: Caps,
    /// The span of local time in which nothing is admitted and a running
    /// launch is drained; none by default.
    pub quiet_hours: QuietHours,
}

impl Default for SupervisorSettings {
    fn default() -> Self {
        Self {
            name: "agentc-supervisor".into(),
            state_dir: PathBuf::from(r"C:\ProgramData\agentc\supervisor"),
            runner_pipe: "agentc-runner".into(),
            runner_sid: String::new(),
            reviewer_runner_pipe: "agentc-runner-reviewer".into(),
            reviewer_runner_sid: String::new(),
            status_interval_seconds: 3,
            authority_pipe: "agentc-supervisor-authority".into(),
            publication_broker_sid: String::new(),
            launch_calls_pipe: launch_calls::DEFAULT_PIPE.into(),
            stand_in: StandInSettings::default(),
            coordinator: CoordinatorSettings::default(),
            harness: HarnessSettings::default(),
            probe: ProbeSettings::default(),
            tool_probe: ToolProbeSettings::default(),
            caps: Caps::default(),
            quiet_hours: QuietHours::default(),
        }
    }
}

impl SupervisorSettings {
    /// Refuses settings the service could not honor, before it opens
    /// anything.
    pub fn validate(&self) -> Result<()> {
        ensure!(!self.name.is_empty(), "windows_supervisor.name is empty");
        self.validate_runners()?;
        ensure!(
            self.status_interval_seconds >= 1,
            "windows_supervisor.status_interval_seconds must be at least 1"
        );
        self.validate_pipes()?;
        if !self.publication_broker_sid.is_empty() {
            checked_sid(&self.publication_broker_sid)?;
        }
        self.caps.validate()?;
        self.quiet_hours.validate()?;
        self.validate_sources()
    }

    /// The supervisor's named pipes in a fixed order, each with its
    /// setting's name and what the pipe is.
    fn pipes(&self) -> [(&'static str, &'static str, &str); 4] {
        [
            (
                "runner_pipe",
                "implementer runner's pipe",
                &self.runner_pipe,
            ),
            (
                "reviewer_runner_pipe",
                "reviewer runner's pipe",
                &self.reviewer_runner_pipe,
            ),
            ("authority_pipe", "authority pipe", &self.authority_pipe),
            (
                "launch_calls_pipe",
                "launch-calls pipe",
                &self.launch_calls_pipe,
            ),
        ]
    }

    /// Refuses a pipe setting that cannot name a pipe, and any two of
    /// [`Self::pipes`] that name one pipe. Windows compares pipe names
    /// ignoring case, and [`pipe_path`] admits only ASCII names, so two
    /// names that differ only in ASCII case are one pipe.
    fn validate_pipes(&self) -> Result<()> {
        let pipes = self.pipes();
        for (index, &(setting, _, name)) in pipes.iter().enumerate() {
            pipe_path(name)?;
            for &(_, what, earlier) in &pipes[..index] {
                ensure!(
                    !name.eq_ignore_ascii_case(earlier),
                    "windows_supervisor.{setting} is the {what} (pipe names ignore case)"
                );
            }
        }
        Ok(())
    }

    /// Refuses the stand-in and a coordinator together, then the probe's,
    /// the stand-in's and the coordinator's own settings.
    fn validate_sources(&self) -> Result<()> {
        ensure!(
            !(self.stand_in.enabled && self.coordinator.enabled),
            "windows_supervisor.stand_in and windows_supervisor.coordinator are both enabled; \
             a supervisor takes its work from one of them"
        );
        ensure!(
            !self.harness.enabled || self.coordinator.enabled,
            "windows_supervisor.harness is enabled without windows_supervisor.coordinator;              only a coordinator's launches run the harness"
        );
        self.validate_probe()?;
        self.validate_tool_probe()?;
        self.stand_in.validate()?;
        self.harness.validate()?;
        self.coordinator.validate(self.harness.enabled)
    }

    /// Refuses a probe that would share the service with another source of
    /// work, or that has no reviewer runner to make its reviewer launch.
    fn validate_probe(&self) -> Result<()> {
        if !self.probe.enabled {
            return Ok(());
        }
        ensure!(
            !(self.stand_in.enabled || self.coordinator.enabled),
            "windows_supervisor.probe is enabled with the stand-in or a coordinator; \
             the probe round runs alone"
        );
        ensure!(
            self.reviewer_runner().is_some(),
            "windows_supervisor.probe needs a reviewer runner (reviewer_runner_sid)"
        );
        self.probe.validate()
    }

    /// Refuses a tool round that would share the service with another
    /// source of work or the role round, one with a reviewer launch and no
    /// reviewer runner, and the harness's parts it could not use.
    fn validate_tool_probe(&self) -> Result<()> {
        if !self.tool_probe.enabled {
            return Ok(());
        }
        ensure!(
            !(self.stand_in.enabled || self.coordinator.enabled || self.probe.enabled),
            "windows_supervisor.tool_probe is enabled with another source of work; \
             the tool round runs alone"
        );
        ensure!(
            self.tool_probe.candidate_ref.is_empty() || self.reviewer_runner().is_some(),
            "windows_supervisor.tool_probe names a candidate and there is no reviewer runner \
             (reviewer_runner_sid)"
        );
        self.harness.validate_parts()?;
        self.tool_probe.validate()
    }

    /// Refuses a missing runner account, a runner account or a set reviewer
    /// runner account that is not SID text, and a reviewer runner whose
    /// account is the implementer runner's. The runners' pipes are checked
    /// with the others ([`Self::validate_pipes`]).
    fn validate_runners(&self) -> Result<()> {
        ensure!(
            !self.runner_sid.is_empty(),
            "windows_supervisor.runner_sid names no runner account; no pipe could be trusted"
        );
        checked_sid(&self.runner_sid)?;
        if self.reviewer_runner_sid.is_empty() {
            return Ok(());
        }
        checked_sid(&self.reviewer_runner_sid)?;
        let same = (self.reviewer_runner_sid).eq_ignore_ascii_case(&self.runner_sid);
        ensure!(
            !same,
            "windows_supervisor.reviewer_runner_sid is the implementer runner's account"
        );
        Ok(())
    }

    /// The publication broker's account, when the authority pipe is to be
    /// served to it.
    pub fn publication_broker(&self) -> Option<&str> {
        Some(self.publication_broker_sid.as_str()).filter(|sid| !sid.is_empty())
    }

    /// The reviewer runner's pipe and account, in that order, when a
    /// reviewer runner is named; `None` when `reviewer_runner_sid` is empty.
    pub fn reviewer_runner(&self) -> Option<(&str, &str)> {
        let sid = Some(self.reviewer_runner_sid.as_str()).filter(|sid| !sid.is_empty())?;
        Some((self.reviewer_runner_pipe.as_str(), sid))
    }

    /// The runner accounts the launch-calls pipe serves: the implementer
    /// runner's and, when one is named, the reviewer runner's.
    pub fn launch_callers(&self) -> Result<Callers> {
        let reviewer = self.reviewer_runner().map(|(_, sid)| sid);
        Callers::new(&self.runner_sid, reviewer)
    }
}

/// Where a supervisor's work comes from.
pub trait Work {
    /// The project launch records carry; `local` when no coordinator
    /// project is worked on.
    fn project(&self) -> &str {
        "local"
    }
    /// Whether launches can run at `now_ms`; an error stops every claim
    /// and is the reason the heartbeat shows.
    fn available(&self, now_ms: i64) -> Result<()>;
    /// The `next` answer, leaving the task ids in `exclude` (this host's
    /// holds) out where the source knows how.
    fn next(&mut self, exclude: &[String]) -> Result<Value>;
    /// Claims the suggested task for `launch`.
    fn claim(&mut self, launch: &Launch) -> Result<Lease>;
    /// Renews `launch`'s attempt.
    fn renew(&mut self, launch: &Launch, lease: &Lease) -> Result<Lease>;
    /// The attempt's state now; a source with no coordinator has only
    /// active attempts.
    fn attempt_state(&mut self, _launch: &Launch, _lease: &Lease) -> Option<String> {
        Some(ACTIVE.to_owned())
    }
    /// Releases `launch`'s attempt with the loop's handoff `summary`.
    fn release(&mut self, launch: &Launch, lease: &Lease, summary: &str) -> Result<()>;
    /// Records `event` with `fields` where the source keeps its ledger:
    /// something the loop did that is no launch's own. A source without a
    /// ledger records nothing.
    fn note(&mut self, _event: &str, _fields: Value) {}
}

/// The work of a host with no supported harness: none, ever.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoHarness;

impl Work for NoHarness {
    fn available(&self, _now_ms: i64) -> Result<()> {
        bail!(NO_HARNESS)
    }

    fn next(&mut self, _exclude: &[String]) -> Result<Value> {
        Ok(json!({ "action": null }))
    }

    fn claim(&mut self, _launch: &Launch) -> Result<Lease> {
        bail!(NO_HARNESS)
    }

    fn renew(&mut self, _launch: &Launch, _lease: &Lease) -> Result<Lease> {
        bail!(NO_HARNESS)
    }

    /// Nothing was ever claimed, so there is nothing to release.
    fn release(&mut self, _launch: &Launch, _lease: &Lease, _summary: &str) -> Result<()> {
        Ok(())
    }
}

impl Work for StandIn {
    /// Unavailable while the stand-in waits after failed prepares.
    fn available(&self, now_ms: i64) -> Result<()> {
        match self.held(now_ms) {
            Some(why) => bail!(why),
            None => Ok(()),
        }
    }

    /// The stand-in's queue knows no holds; the loop still checks what it
    /// is offered.
    fn next(&mut self, _exclude: &[String]) -> Result<Value> {
        Ok(StandIn::next(self))
    }

    fn claim(&mut self, launch: &Launch) -> Result<Lease> {
        StandIn::claim(self, launch)
    }

    fn renew(&mut self, _launch: &Launch, lease: &Lease) -> Result<Lease> {
        StandIn::renew(self, lease)
    }

    fn note(&mut self, event: &str, fields: Value) {
        StandIn::note(self, event, fields);
    }

    fn release(&mut self, launch: &Launch, lease: &Lease, summary: &str) -> Result<()> {
        StandIn::release(self, launch, lease, summary)
    }
}

/// The host's clock, waits and disk, which a test replaces.
pub trait Pace {
    /// Milliseconds since the epoch.
    fn now_ms(&self) -> i64;
    /// Waits `duration`.
    fn pause(&mut self, duration: Duration);
    /// Free bytes on the filesystem holding the state directory.
    fn free_bytes(&self) -> Result<u64>;
    /// Minutes since midnight in the host's local time, for quiet hours.
    fn local_minute(&self) -> u32 {
        use chrono::Timelike;
        let now = chrono::Local::now();
        now.hour() * 60 + now.minute()
    }
}

/// The loop's driver for a supervisor service.
pub struct LoopDriver<H: HostRuntime, W: Work, P: Pace> {
    host: H,
    work: W,
    pace: P,
    signal: Arc<Signal>,
    /// Where the launches it holds attempts for are recorded, for the
    /// publication broker's questions; `None` records nothing.
    authority: Option<Arc<Authority>>,
    /// Where the same launches are recorded for their own coordinator
    /// calls; `None` records nothing.
    live: Option<Arc<Live>>,
    /// How many launches are admitted at once.
    caps: Caps,
    /// When nothing is admitted and a running launch is drained.
    quiet_hours: QuietHours,
    /// The admission refusal last recorded, so the ledger gets one line
    /// when the reason changes and not one per poll.
    refused: Option<String>,
    /// The length of each held launch's output when it was last seen to
    /// change, and when that was; forgotten with the launch.
    written: RefCell<BTreeMap<Uuid, (u64, i64)>>,
    /// The host's reviewer side; `None` on a host that reviews nothing.
    reviewer: Option<Box<dyn ReviewDriver>>,
    /// What settles the reviewer launches that were left when it has none.
    left: Option<Box<dyn LeftReviews>>,
}

impl<H: HostRuntime, W: Work, P: Pace> LoopDriver<H, W, P> {
    /// A driver whose launches run on `host`, whose work comes from `work`
    /// and which stops once `signal` holds a stop or preshutdown request.
    pub fn new(host: H, work: W, pace: P, signal: Arc<Signal>) -> Self {
        Self {
            host,
            work,
            pace,
            signal,
            authority: None,
            live: None,
            caps: Caps::default(),
            quiet_hours: QuietHours::default(),
            refused: None,
            written: RefCell::default(),
            reviewer: None,
            left: None,
        }
    }

    /// This driver, admitting launches within `settings`' concurrency cap
    /// and outside its quiet hours.
    pub fn with_limits(mut self, settings: &SupervisorSettings) -> Self {
        self.caps = settings.caps.clone();
        self.quiet_hours = settings.quiet_hours.clone();
        self
    }

    /// Why nothing runs now, when the host's local time is in quiet hours.
    fn quiet(&self) -> Option<String> {
        self.quiet_hours.refusal(self.pace.local_minute())
    }

    /// Records in the work source's ledger that admission is now refused
    /// for `reason`, or admitted again, when that differs from what was
    /// last recorded.
    fn note_admission(&mut self, reason: &Option<String>) {
        if *reason == self.refused {
            return;
        }
        match reason {
            Some(reason) => (self.work).note("admission_refused", json!({ "reason": reason })),
            None => self.work.note("admission_resumed", json!({})),
        }
        self.refused.clone_from(reason);
    }

    /// This driver, recording in `authority` each launch from its claim
    /// until just before its release.
    pub fn with_authority(mut self, authority: Arc<Authority>) -> Self {
        self.authority = Some(authority);
        self
    }

    /// This driver, taking reviews through `reviewer` before each poll for
    /// a task, when the loop's settings say it reviews.
    pub fn with_reviewer(mut self, reviewer: Box<dyn ReviewDriver>) -> Self {
        self.reviewer = Some(reviewer);
        self
    }

    /// This driver, settling with `left` before each poll the reviewer
    /// launches that were left, while it takes no reviews.
    pub fn with_left(mut self, left: Box<dyn LeftReviews>) -> Self {
        self.left = Some(left);
        self
    }

    /// This driver, recording in `live` each launch, its session and its
    /// lease from its claim until just before its release. Every launch
    /// of the loop is an implementer's.
    pub fn with_live(mut self, live: Arc<Live>) -> Self {
        self.live = Some(live);
        self
    }

    /// Records that `launch` works for `lease`'s attempt.
    fn hold(&self, launch: &Launch, lease: &Lease) {
        let id = launch.session_id.to_string();
        if let Some(live) = &self.live {
            let held = LiveLaunch {
                role: launch_calls::Role::Implementer,
                task: launch.suggestion.task.clone(),
                session: id.clone(),
                lease: lease.clone(),
                base: self.host.base(launch),
            };
            live.hold(&id, held);
        }
        if let Some(authority) = &self.authority {
            authority.hold(&id, held(launch, lease));
        }
    }

    /// Forgets `launch` in both records, so nothing more is published or
    /// called for it.
    fn forget(&self, launch: &Launch) {
        let id = launch.session_id.to_string();
        self.written.borrow_mut().remove(&launch.session_id);
        if let Some(authority) = &self.authority {
            authority.forget(&id);
        }
        if let Some(live) = &self.live {
            live.forget(&id);
        }
    }
}

/// What the authority record holds for `launch` working for `lease`'s
/// attempt.
fn held(launch: &Launch, lease: &Lease) -> Held {
    Held {
        task: launch.suggestion.task.clone(),
        attempt: lease.attempt.clone(),
        generation: lease.generation,
    }
}

impl<H: HostRuntime, W: Work, P: Pace> Driver for LoopDriver<H, W, P> {
    /// The work source's project; launch records carry its name.
    fn project(&self) -> &str {
        self.work.project()
    }

    /// Implementer work from the source; this host runs no reviews.
    fn next(&mut self, role: Role, exclude: &[String]) -> Result<Value> {
        match role {
            Role::Implementer => self.work.next(exclude),
            Role::Reviewer => Ok(json!({ "action": null })),
        }
    }

    fn free_bytes(&self) -> Result<u64> {
        self.pace.free_bytes()
    }

    fn host(&mut self) -> &mut dyn HostRuntime {
        &mut self.host
    }

    /// No repository is cloned on the supervisor's side.
    fn instructions(&mut self, _launch: &Launch) -> Vec<(String, String)> {
        Vec::new()
    }

    /// The reviewer side the service was built with, if any.
    fn reviewer(&mut self) -> Option<&mut dyn ReviewDriver> {
        match &mut self.reviewer {
            Some(reviewer) => Some(reviewer.as_mut()),
            None => None,
        }
    }

    /// What the service was given for the reviewer launches that were left.
    fn left_reviews(&mut self) -> Option<&mut dyn LeftReviews> {
        match &mut self.left {
            Some(left) => Some(left.as_mut()),
            None => None,
        }
    }

    /// A launch on this host holds no coordinator credential and hands
    /// its work in through the host, so it reads the Windows contract.
    fn contract(&self) -> &'static str {
        crate::run_loop::WINDOWS_IMPLEMENTER_CONTRACT
    }

    /// The host places the prompt, when the launch's harness reads one:
    /// the supervisor cannot write a launch's files itself.
    fn install_prompt(&mut self, launch: &Launch, prompt: &str) -> Result<()> {
        self.host.stage_prompt(launch, prompt)
    }

    /// Claims, and holds the launch's attempt for the broker's questions.
    fn claim(&mut self, launch: &Launch) -> Result<Lease> {
        let lease = self.work.claim(launch)?;
        self.hold(launch, &lease);
        Ok(lease)
    }

    /// There is no checkout to register.
    fn register(&mut self, _launch: &Launch, _lease: &Lease) -> Result<()> {
        Ok(())
    }

    /// When the launch's harness last wrote, as far as the host can say:
    /// when its output was last seen longer than before. A launch whose
    /// output the host does not read (a fixture's) counts as active while
    /// it runs; `[run] budget_minutes` still bounds it.
    fn last_event_ms(&self, launch: &Launch) -> Option<i64> {
        let now = self.pace.now_ms();
        let Some(size) = self.host.output_size(launch) else {
            return Some(now);
        };
        let mut written = self.written.borrow_mut();
        let seen = written.entry(launch.session_id).or_insert((size, now));
        if seen.0 != size {
            *seen = (size, now);
        }
        Some(seen.1)
    }

    /// Renews, holding the attempt as the renewal describes it.
    fn renew(&mut self, launch: &Launch, lease: &Lease) -> Result<Lease> {
        let renewed = self.work.renew(launch, lease)?;
        self.hold(launch, &renewed);
        Ok(renewed)
    }

    /// The attempt's state as the work source reads it.
    fn attempt_state(&mut self, launch: &Launch, lease: &Lease) -> Option<String> {
        self.work.attempt_state(launch, lease)
    }

    /// Forgets the launch's attempt first, so nothing is published or
    /// called for it once its release is under way, then releases it.
    fn release(&mut self, launch: &Launch, lease: &Lease, summary: &str) -> Result<()> {
        self.forget(launch);
        self.work.release(launch, lease, summary)
    }

    /// No harness writes state markers on this host.
    fn has_marker(&self, _launch: &Launch, _name: &str) -> bool {
        false
    }

    fn now_ms(&self) -> i64 {
        self.pace.now_ms()
    }

    fn pause(&mut self, duration: Duration) {
        self.pace.pause(duration);
    }

    fn stopping(&self) -> bool {
        self.signal.ending()
    }

    /// Refused in quiet hours and while the concurrency cap is reached;
    /// the ledger gets a line when that begins, changes or ends.
    fn admission(&mut self, held: usize) -> Option<String> {
        let reason = self.quiet().or_else(|| self.caps.refusal(held));
        self.note_admission(&reason);
        reason
    }

    /// A stop request, or the start of quiet hours: the launch is asked to
    /// stop and killed `[run] drain_seconds` later.
    fn drain_reason(&mut self) -> Option<String> {
        if self.stopping() {
            return Some("the host supervisor stopped".to_owned());
        }
        self.quiet().map(|quiet| format!("{quiet} began"))
    }

    fn harness_status(&mut self, _harness: Harness) -> Result<()> {
        self.work.available(self.pace.now_ms())
    }

    /// A harness launch's event stream, read by the host from where the
    /// launch's output is kept; a fixture's launch has none.
    fn events(&self, launch: &Launch) -> Option<Vec<u8>> {
        self.host.output(launch)
    }

    fn final_events(&self, launch: &Launch) -> Result<Option<Vec<u8>>> {
        self.host.final_output(launch)
    }

    fn stderr(&self, _launch: &Launch) -> Option<Vec<u8>> {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::super::lifecycle::Request;
    use super::super::stand_in::{Ledger, Recorded, judge};
    use super::*;
    use crate::config::Config;
    use crate::host_runtime::{LaunchIdentity, Observation, Recovery, Removed, StartIntent};
    use crate::run_loop::record::LaunchRecord;
    use crate::run_loop::{Outcome, heartbeat_path, iterate, run};
    use std::cell::Cell;
    use std::collections::BTreeSet;
    use std::path::Path;
    use std::rc::Rc;

    /// How a scripted launch behaves once started.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Behaviour {
        /// It exits by itself with code 0 at the first look.
        Exits,
        /// It runs until it is terminated.
        Runs,
        /// Looking at it kills the supervisor (a panic).
        KillsTheSupervisor,
        /// It can never be seen to end, terminated or not: a runner that
        /// cannot be asked.
        Unseen,
        /// The host no longer knows it at the first look: a runner that
        /// restarted and reclaimed it.
        Vanishes,
    }

    /// A host runtime that follows a script and counts what it was asked.
    struct Scripted {
        behaviour: Behaviour,
        terminated: BTreeSet<uuid::Uuid>,
        /// What `recover` says of every record.
        recovery: Recovery,
        cleaned: u32,
        /// The resource bounds every launch is said to have run into.
        exceeded: Vec<String>,
        /// How long each launch's output is said to be; a launch that is
        /// not named has none the host reads.
        outputs: Rc<RefCell<BTreeMap<Uuid, u64>>>,
        /// How many reads of an ended launch's output fail before one
        /// answers with [`PAID`]; `None`: there is no output.
        unread: Option<Cell<u32>>,
    }

    /// The output of a launch that cost a dollar and a half.
    const PAID: &[u8] = br#"{"type": "result", "total_cost_usd": 1.5}"#;

    impl Scripted {
        fn new(behaviour: Behaviour) -> Self {
            Self {
                behaviour,
                terminated: BTreeSet::new(),
                recovery: Recovery::Ended,
                cleaned: 0,
                exceeded: Vec::new(),
                outputs: Rc::default(),
                unread: None,
            }
        }

        /// Whose launches exit, with an output that cannot be read before
        /// the read after `failures` ones.
        fn unread(failures: u32) -> Self {
            Self {
                unread: Some(Cell::new(failures)),
                ..Self::new(Behaviour::Exits)
            }
        }
    }

    impl HostRuntime for Scripted {
        fn prepare(&mut self, _launch: &Launch) -> Result<StartIntent> {
            Ok(StartIntent::default())
        }

        fn start(&mut self, _launch: &Launch) -> Result<LaunchIdentity> {
            Ok(LaunchIdentity {
                pid: 4242,
                started: Some(1),
            })
        }

        fn observe(&mut self, launch: &Launch) -> Observation {
            match self.behaviour {
                Behaviour::Exits => Observation::Exited { code: 0 },
                Behaviour::KillsTheSupervisor => panic!("the supervisor died"),
                Behaviour::Runs if self.terminated.contains(&launch.session_id) => {
                    Observation::Exited { code: -1 }
                }
                Behaviour::Runs | Behaviour::Unseen => Observation::Running,
                Behaviour::Vanishes => Observation::Gone,
            }
        }

        fn exceeded(&mut self, _launch: &Launch) -> Vec<String> {
            self.exceeded.clone()
        }

        fn request_stop(&mut self, _launch: &Launch) {}

        fn terminate(&mut self, launch: &Launch) {
            self.terminated.insert(launch.session_id);
        }

        fn recover(&self, _record: &LaunchRecord, _now_ms: i64) -> Recovery {
            self.recovery
        }

        fn cleanup(&mut self, _launch: &Launch) -> Result<Removed> {
            self.cleaned += 1;
            Ok(Removed::Launch)
        }

        fn output_size(&self, launch: &Launch) -> Option<u64> {
            self.outputs.borrow().get(&launch.session_id).copied()
        }

        fn final_output(&self, _launch: &Launch) -> Result<Option<Vec<u8>>> {
            let Some(unread) = &self.unread else {
                return Ok(None);
            };
            let left = unread.get();
            unread.set(left.saturating_sub(1));
            anyhow::ensure!(left == 0, "the runner cannot be asked");
            Ok(Some(PAID.to_vec()))
        }
    }

    /// A clock that only moves when the loop waits, and that records a stop
    /// request after a set number of waits.
    struct Virtual {
        now: Rc<Cell<i64>>,
        stop_after: Option<u32>,
        waits: u32,
        signal: Arc<Signal>,
        /// How many waits happened while the service was stopping.
        stopping_waits: Rc<Cell<u32>>,
    }

    impl Pace for Virtual {
        fn now_ms(&self) -> i64 {
            self.now.get()
        }

        fn pause(&mut self, duration: Duration) {
            self.now.set(self.now.get() + duration.as_millis() as i64);
            self.waits += 1;
            if self.signal.ending() {
                self.stopping_waits.set(self.stopping_waits.get() + 1);
            }
            if self.stop_after == Some(self.waits) {
                self.signal.request(Request::Stop);
            }
        }

        fn free_bytes(&self) -> Result<u64> {
            Ok(u64::MAX)
        }

        /// The virtual clock read as a time of day: it starts at 00:16:40.
        fn local_minute(&self) -> u32 {
            ((self.now.get() / 60_000) % (24 * 60)) as u32
        }
    }

    /// A state directory, a queue of `items` and the settings of a loop
    /// that never holds claims for launches without a submission.
    fn fixture(items: &[&str]) -> (tempfile::TempDir, Config) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("queue")).unwrap();
        for item in items {
            std::fs::write(dir.path().join("queue").join(item), b"").unwrap();
        }
        let mut config = Config {
            state_dir: dir.path().join("state"),
            ..Config::default()
        };
        std::fs::create_dir(&config.state_dir).unwrap();
        (
            config.run.empty_exit_limit,
            config.run.empty_exit_total_limit,
        ) = (0, 0);
        config.run.drain_seconds = 5;
        (dir, config)
    }

    fn ledger(root: &Path) -> Ledger {
        Ledger::at(&root.join("ledger.jsonl"))
    }

    type StandInDriver = LoopDriver<Recorded<Scripted>, StandIn, Virtual>;

    /// A stand-in driver over `root` whose launches follow `behaviour`.
    fn driver(root: &Path, behaviour: Behaviour, stop_after: Option<u32>) -> StandInDriver {
        let signal = Arc::new(Signal::default());
        let pace = Virtual {
            now: Rc::new(Cell::new(1_000_000)),
            stop_after,
            waits: 0,
            signal: signal.clone(),
            stopping_waits: Rc::new(Cell::new(0)),
        };
        let host = Recorded::new(Scripted::new(behaviour), ledger(root));
        let work = StandIn::new(&root.join("queue"), ledger(root));
        LoopDriver::new(host, work, pace, signal)
    }

    /// The ledger's events named `name`.
    fn events(root: &Path, name: &str) -> Vec<Value> {
        let all = ledger(root).events();
        all.into_iter().filter(|e| e["event"] == name).collect()
    }

    #[test]
    fn the_stand_in_and_a_coordinator_are_never_both_the_source_of_work() {
        let mut settings = SupervisorSettings {
            runner_sid: "S-1-5-80-1".into(),
            ..SupervisorSettings::default()
        };
        settings.validate().unwrap();
        settings.stand_in.enabled = true;
        settings.stand_in.fixture = vec!["probe.exe".into()];
        settings.coordinator = CoordinatorSettings {
            enabled: true,
            service_url: "https://agents.example.com".into(),
            project_id: "p1".into(),
            fixture: vec!["probe.exe".into()],
            ..CoordinatorSettings::default()
        };
        let error = settings.validate().unwrap_err().to_string();
        assert!(error.contains("both enabled"), "{error}");
        settings.stand_in.enabled = false;
        settings.validate().unwrap();
    }

    #[test]
    fn the_tool_round_runs_alone_and_needs_a_reviewer_runner_only_for_a_candidate() {
        let mut settings = SupervisorSettings {
            runner_sid: "S-1-5-80-1".into(),
            ..SupervisorSettings::default()
        };
        settings.tool_probe.enabled = true;
        settings.validate().unwrap();
        settings.tool_probe.candidate_ref = "r".into();
        settings.tool_probe.candidate_revision = "c".into();
        let refused = settings.validate().unwrap_err().to_string();
        assert!(refused.contains("no reviewer runner"), "{refused}");
        settings.reviewer_runner_sid = "S-1-5-80-2".into();
        settings.validate().unwrap();
        settings.harness.git_dir = r"C:\git".into();
        assert!(
            settings.validate().is_err(),
            "a Git outside the pinned tools"
        );
        settings.harness = HarnessSettings::default();
        settings.stand_in.enabled = true;
        settings.stand_in.fixture = vec!["x.exe".into()];
        let refused = settings.validate().unwrap_err().to_string();
        assert!(refused.contains("runs alone"), "{refused}");
    }

    #[test]
    fn the_probe_runs_alone_and_needs_a_reviewer_runner_of_its_own() {
        let mut settings = SupervisorSettings {
            runner_sid: "S-1-5-80-1".into(),
            ..SupervisorSettings::default()
        };
        settings.probe.enabled = true;
        settings.probe.fixture = vec!["fixture.exe".into()];
        let error = settings.validate().unwrap_err().to_string();
        assert!(error.contains("needs a reviewer runner"), "{error}");
        settings.reviewer_runner_sid = "S-1-5-80-2".into();
        settings.validate().unwrap();
        settings.stand_in.enabled = true;
        settings.stand_in.fixture = vec!["probe.exe".into()];
        let error = settings.validate().unwrap_err().to_string();
        assert!(error.contains("runs alone"), "{error}");
        settings.stand_in.enabled = false;
        settings.reviewer_runner_sid = "S-1-5-80-1".into();
        let error = settings.validate().unwrap_err().to_string();
        assert!(error.contains("implementer runner's account"), "{error}");
        settings.reviewer_runner_sid = "S-1-5-80-2".into();
        settings.reviewer_runner_pipe = settings.runner_pipe.clone();
        let error = settings.validate().unwrap_err().to_string();
        assert!(error.contains("implementer runner's pipe"), "{error}");
    }

    #[test]
    fn without_a_harness_the_service_claims_nothing_and_still_writes_its_heartbeat() {
        let (_dir, config) = fixture(&[]);
        let signal = Arc::new(Signal::default());
        let pace = Virtual {
            now: Rc::new(Cell::new(1_000_000)),
            stop_after: None,
            waits: 0,
            signal: signal.clone(),
            stopping_waits: Rc::new(Cell::new(0)),
        };
        let host = crate::host_runtime::Refusing::new(NO_HARNESS);
        let mut driver = LoopDriver::new(host, NoHarness, pace, signal);
        let outcome = iterate(&mut driver, &config);
        assert!(
            matches!(&outcome, Outcome::Refused(why) if why.contains("supported on Windows")),
            "{outcome:?}"
        );
        run(&mut driver, &config, true).unwrap();
        let beat = std::fs::read_to_string(heartbeat_path(&config)).unwrap();
        let beat: Value = serde_json::from_str(&beat).unwrap();
        assert_eq!(beat["state"], "stopped");
        assert!(
            beat["stop"]
                .as_str()
                .unwrap()
                .contains("supported on Windows")
        );
    }

    #[test]
    fn a_launch_has_authority_from_its_claim_until_its_release_begins() {
        use super::super::authority::Verdict;
        let (dir, config) = fixture(&["item-a"]);
        let authority = Arc::new(Authority::new(Box::new(ledger(dir.path()))));
        let mut driver = driver(dir.path(), Behaviour::Exits, None);
        driver = driver.with_authority(authority.clone());
        let suggestion = crate::run_loop::Suggestion {
            task: "item-a".into(),
            revision: 1,
            title: String::new(),
        };
        let launch = Launch::plan(&config, "local", suggestion);
        let id = launch.session_id.to_string();
        assert!(matches!(
            authority.judge(&id, "item-a"),
            Verdict::Refused(_)
        ));
        let lease = driver.claim(&launch).unwrap();
        assert_eq!(authority.judge(&id, "item-a"), Verdict::Current);
        let renewed = driver.renew(&launch, &lease).unwrap();
        assert_eq!(authority.judge(&id, "item-a"), Verdict::Current);
        driver.release(&launch, &renewed, "done").unwrap();
        let after = authority.judge(&id, "item-a");
        assert!(matches!(&after, Verdict::Refused(why) if why.contains("holds no")));
        // Held again by mistake, the released attempt is still refused.
        let held = Held {
            task: "item-a".into(),
            attempt: renewed.attempt.clone(),
            generation: 1,
        };
        authority.hold(&id, held);
        let reread = authority.judge(&id, "item-a");
        assert!(matches!(&reread, Verdict::Refused(why) if why.contains("released")));
    }

    /// A launch of `config`'s loop working on `item-a`.
    fn item_a(config: &Config) -> Launch {
        let suggestion = crate::run_loop::Suggestion {
            task: "item-a".into(),
            revision: 1,
            title: String::new(),
        };
        Launch::plan(config, "local", suggestion)
    }

    #[test]
    fn a_launch_may_call_the_coordinator_from_its_claim_until_its_release_begins() {
        use super::super::coordinator::launch_calls::LiveLaunches;
        let (dir, config) = fixture(&["item-a"]);
        let live = Arc::new(Live::default());
        let mut driver = driver(dir.path(), Behaviour::Exits, None).with_live(live.clone());
        let launch = item_a(&config);
        let id = launch.session_id.to_string();
        assert_eq!(live.live(&id), None, "nothing is held before the claim");
        let lease = driver.claim(&launch).unwrap();
        let held = live.live(&id).unwrap();
        assert_eq!(held.role, launch_calls::Role::Implementer);
        let (task, session) = (held.task.as_str(), held.session.as_str());
        assert_eq!((task, session), ("item-a", id.as_str()));
        assert_eq!(held.lease, lease);
        let renewed = driver.renew(&launch, &lease).unwrap();
        assert_eq!(live.live(&id).unwrap().lease, renewed);
        driver.release(&launch, &renewed, "done").unwrap();
        assert_eq!(live.live(&id), None, "forgotten once its release began");
    }

    #[test]
    fn the_launch_calls_pipe_has_a_default_of_its_own_and_serves_both_runners() {
        let mut settings = SupervisorSettings {
            runner_sid: "S-1-5-80-1".into(),
            ..SupervisorSettings::default()
        };
        assert_eq!(settings.launch_calls_pipe, "agentc-supervisor-launch-calls");
        settings.validate().unwrap();
        assert_eq!(
            settings.launch_callers().unwrap().accounts(),
            ["S-1-5-80-1"]
        );
        settings.reviewer_runner_sid = "S-1-5-80-2".into();
        let callers = settings.launch_callers().unwrap();
        assert_eq!(callers.accounts(), ["S-1-5-80-1", "S-1-5-80-2"]);
        settings.launch_calls_pipe = settings.authority_pipe.clone();
        let error = settings.validate().unwrap_err().to_string();
        assert!(error.contains("is the authority pipe"), "{error}");
        settings.launch_calls_pipe = r"..\x".into();
        assert!(settings.validate().is_err());
    }

    /// A change made to valid settings.
    type Change = fn(&mut SupervisorSettings);

    /// Changes that give a pipe already named to a second setting, each
    /// with the refusal it gets.
    const SAME_PIPE: [(Change, &str); 4] = [
        (
            |s| s.launch_calls_pipe = s.authority_pipe.to_uppercase(),
            "launch_calls_pipe is the authority pipe",
        ),
        (
            |s| s.launch_calls_pipe = s.runner_pipe.clone(),
            "launch_calls_pipe is the implementer runner's pipe",
        ),
        (
            |s| s.authority_pipe = s.reviewer_runner_pipe.to_uppercase(),
            "authority_pipe is the reviewer runner's pipe",
        ),
        (
            |s| s.reviewer_runner_pipe = s.runner_pipe.to_uppercase(),
            "reviewer_runner_pipe is the implementer runner's pipe",
        ),
    ];

    #[test]
    fn no_two_of_the_supervisors_pipes_are_one_pipe_whatever_their_case() {
        let named = SupervisorSettings {
            runner_sid: "S-1-5-80-1".into(),
            ..SupervisorSettings::default()
        };
        named.validate().unwrap();
        for (change, refusal) in SAME_PIPE {
            let mut settings = named.clone();
            change(&mut settings);
            let error = settings.validate().unwrap_err().to_string();
            assert!(error.contains(refusal), "{error}");
        }
        let mut other = named.clone();
        other.launch_calls_pipe = "agentc-other".into();
        other.validate().unwrap();
    }

    #[test]
    fn the_stand_in_feeds_the_loop_one_item_at_a_time_and_the_ledger_is_clean() {
        let (dir, config) = fixture(&["item-a", "item-b"]);
        let mut driver = driver(dir.path(), Behaviour::Exits, None);
        for expected in ["item-a", "item-b"] {
            let outcome = iterate(&mut driver, &config);
            let launched = Outcome::Launched {
                task: expected.into(),
                exit_code: 0,
            };
            assert_eq!(outcome, launched);
        }
        assert_eq!(iterate(&mut driver, &config), Outcome::Idle);
        assert_eq!(judge(&ledger(dir.path()).events()), Vec::<String>::new());
        for name in ["claim", "start", "exited", "release", "cleanup"] {
            assert_eq!(events(dir.path(), name).len(), 2, "{name}");
        }
    }

    #[test]
    fn a_stop_ends_admission_and_drains_the_running_launch() {
        let (dir, config) = fixture(&["item-a", "item-b"]);
        let mut driver = driver(dir.path(), Behaviour::Runs, Some(3));
        let stopping_waits = driver.pace.stopping_waits.clone();
        run(&mut driver, &config, false).unwrap();
        // The launch was asked to stop, then ended at the drain's deadline.
        assert_eq!(events(dir.path(), "stop_requested").len(), 1);
        assert_eq!(events(dir.path(), "terminate").len(), 1);
        let released = events(dir.path(), "release");
        assert_eq!(released.len(), 1);
        let summary = released[0]["summary"].as_str().unwrap();
        assert!(summary.contains("the host supervisor stopped"), "{summary}");
        // The second item was never claimed, and the loop returned.
        assert_eq!(events(dir.path(), "claim").len(), 1);
        assert!(stopping_waits.get() >= config.run.drain_seconds as u32);
        assert_eq!(judge(&ledger(dir.path()).events()), Vec::<String>::new());
    }

    #[test]
    fn a_stop_ends_within_the_drain_while_the_launch_cannot_be_seen_and_releases_nothing() {
        let (dir, config) = fixture(&["item-a", "item-b"]);
        let mut driver = driver(dir.path(), Behaviour::Unseen, Some(3));
        let stopping_waits = driver.pace.stopping_waits.clone();
        run(&mut driver, &config, false).unwrap();
        // Asked to stop, terminated at the drain's deadline, then waited for
        // no longer than the settle window.
        assert_eq!(events(dir.path(), "stop_requested").len(), 1);
        assert_eq!(events(dir.path(), "terminate").len(), 1);
        let settle = crate::run_loop::lease::SETTLE_AFTER_TERMINATE.as_secs();
        let most = config.run.drain_seconds + settle + 2;
        assert!(
            u64::from(stopping_waits.get()) <= most,
            "{} waits",
            stopping_waits.get()
        );
        // It may still run: nothing is released, its record stays for
        // recovery, and the judge says so.
        assert!(events(dir.path(), "release").is_empty());
        let records = LaunchRecord::load_all(&config);
        assert_eq!(records.len(), 1);
        assert!(!records[0].released);
        // Nor is its cost recorded, since it may still spend.
        assert!(!records[0].cost_recorded);
        assert!(!crate::run_loop::cost::ledger(&config).exists());
        let problems = judge(&ledger(dir.path()).events());
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].ends_with("was started and never released"));
        assert_eq!(events(dir.path(), "claim").len(), 1);
    }

    /// The rows of the cost ledger.
    fn costs(config: &Config) -> Vec<Value> {
        let text = std::fs::read_to_string(crate::run_loop::cost::ledger(config));
        let text = text.unwrap_or_default();
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }

    #[test]
    fn a_launchs_cost_is_what_its_runner_says_once_it_can_be_asked() {
        let (dir, config) = fixture(&["item-a"]);
        let mut driver = driver(dir.path(), Behaviour::Exits, None);
        driver.host = Recorded::new(Scripted::unread(2), ledger(dir.path()));
        for expected in [0, 0, 1, 1] {
            iterate(&mut driver, &config);
            assert_eq!(costs(&config).len(), expected);
        }
        assert_eq!(costs(&config)[0]["usd"], 1.5);
        assert!(LaunchRecord::load_all(&config).is_empty());
        assert_eq!(events(dir.path(), "release").len(), 1);
        assert_eq!(events(dir.path(), "cleanup").len(), 1);
    }

    #[test]
    fn a_cost_that_stays_open_does_not_use_up_the_concurrency_cap() {
        let (dir, config) = fixture(&["item-a", "item-b"]);
        let mut driver = driver(dir.path(), Behaviour::Exits, None);
        driver.host = Recorded::new(Scripted::unread(u32::MAX), ledger(dir.path()));
        for item in ["item-a", "item-b"] {
            let outcome = iterate(&mut driver, &config);
            let launched = matches!(&outcome, Outcome::Launched { task, .. } if task == item);
            assert!(launched, "{item}: {outcome:?}");
        }
        let kept = LaunchRecord::load_all(&config);
        assert_eq!(kept.len(), 2);
        assert!(kept.iter().all(|record| !record.holds()), "{kept:?}");
        assert_eq!(events(dir.path(), "release").len(), 2);
        assert!(costs(&config).is_empty() && events(dir.path(), "cleanup").is_empty());
    }

    #[test]
    fn a_launch_the_host_no_longer_knows_is_released_and_cleaned_up() {
        let (dir, config) = fixture(&["item-a"]);
        let mut driver = driver(dir.path(), Behaviour::Exits, None);
        driver.host = Recorded::new(Scripted::new(Behaviour::Vanishes), ledger(dir.path()));
        let outcome = iterate(&mut driver, &config);
        let launched = Outcome::Launched {
            task: "item-a".into(),
            exit_code: crate::run_loop::UNSEEN_EXIT_CODE,
        };
        assert_eq!(outcome, launched);
        assert_eq!(events(dir.path(), "gone").len(), 1);
        assert_eq!(events(dir.path(), "release").len(), 1);
        assert_eq!(events(dir.path(), "cleanup").len(), 1);
        assert!(LaunchRecord::load_all(&config).is_empty());
        assert_eq!(judge(&ledger(dir.path()).events()), Vec::<String>::new());
    }

    #[test]
    fn an_interrupted_run_is_settled_without_a_second_launch_or_a_false_release() {
        let (dir, config) = fixture(&["item-a", "item-b"]);
        // The supervisor dies while its first launch runs.
        let died = std::panic::catch_unwind(|| {
            let mut driver = driver(dir.path(), Behaviour::KillsTheSupervisor, None);
            iterate(&mut driver, &config)
        });
        assert!(died.is_err());
        assert_eq!(events(dir.path(), "start").len(), 1);
        assert!(
            events(dir.path(), "release").is_empty(),
            "nothing was released yet"
        );

        // Restarted while the launch may still run: nothing is claimed,
        // nothing is released, nothing is started.
        let mut waiting = driver(dir.path(), Behaviour::Exits, None);
        waiting.host = Recorded::new(
            Scripted {
                recovery: Recovery::MayBeRunning,
                ..Scripted::new(Behaviour::Exits)
            },
            ledger(dir.path()),
        );
        let outcome = iterate(&mut waiting, &config);
        assert!(matches!(&outcome, Outcome::Refused(why) if why.contains("may still run")));
        assert_eq!(events(dir.path(), "start").len(), 1);

        // Once the earlier launch is judged ended, its attempt is released
        // and only the other item is launched.
        let mut restarted = driver(dir.path(), Behaviour::Exits, None);
        let outcome = iterate(&mut restarted, &config);
        let second = Outcome::Launched {
            task: "item-b".into(),
            exit_code: 0,
        };
        assert_eq!(outcome, second);
        assert_eq!(iterate(&mut restarted, &config), Outcome::Idle);
        let starts = events(dir.path(), "start");
        let tasks: Vec<&str> = starts.iter().map(|e| e["task"].as_str().unwrap()).collect();
        assert_eq!(tasks, ["item-a", "item-b"]);
        assert_eq!(events(dir.path(), "release").len(), 2);
        assert!(LaunchRecord::load_all(&config).is_empty());
        assert_eq!(judge(&ledger(dir.path()).events()), Vec::<String>::new());
        // The first item's release came only after it was judged ended.
        let all = ledger(dir.path()).events();
        let at = |name: &str, verdict: Option<&str>| {
            let wanted =
                |e: &Value| e["event"] == name && verdict.is_none_or(|v| e["verdict"] == v);
            all.iter().position(wanted).unwrap()
        };
        assert!(at("recover", Some("may_be_running")) < at("recover", Some("ended")));
        assert!(at("recover", Some("ended")) < at("release", None));
    }

    #[test]
    fn the_settings_default_to_a_supervisor_that_names_no_runner_and_no_stand_in() {
        let settings = SupervisorSettings::default();
        assert!(!settings.stand_in.enabled);
        let refused = settings.validate().unwrap_err().to_string();
        assert!(refused.contains("runner_sid"), "{refused}");
        let named = SupervisorSettings {
            runner_sid: "S-1-5-21-1-2-3-1001".into(),
            ..settings
        };
        named.validate().unwrap();
        let broken: [fn(&mut SupervisorSettings); 7] = [
            |s| s.runner_sid = "everyone".into(),
            |s| s.runner_pipe = r"..\x".into(),
            |s| s.reviewer_runner_pipe = r"..\x".into(),
            |s| s.reviewer_runner_sid = "S-1-5-80-1)(A;;GA;;;WD".into(),
            |s| s.name.clear(),
            |s| s.status_interval_seconds = 0,
            |s| s.stand_in.enabled = true,
        ];
        for (index, change) in broken.iter().enumerate() {
            let mut settings = named.clone();
            change(&mut settings);
            assert!(settings.validate().is_err(), "case {index}");
        }
    }

    /// Settings whose quiet hours are `window` and whose other entries are
    /// the defaults.
    fn quiet_during(window: &str) -> SupervisorSettings {
        let mut settings = SupervisorSettings::default();
        settings.quiet_hours.window = window.into();
        settings
    }

    #[test]
    fn quiet_hours_refuse_admission_with_one_ledger_line_until_they_end() {
        let (dir, config) = fixture(&["item-a"]);
        let quiet = quiet_during("00:00-00:20");
        let mut driver = driver(dir.path(), Behaviour::Exits, None).with_limits(&quiet);
        for _ in 0..3 {
            let outcome = iterate(&mut driver, &config);
            let refused = Outcome::Refused("quiet hours (00:00-00:20)".into());
            assert_eq!(outcome, refused);
        }
        assert!(events(dir.path(), "claim").is_empty());
        let refused = events(dir.path(), "admission_refused");
        assert_eq!(refused.len(), 1, "one line, not one per poll");
        assert_eq!(refused[0]["reason"], "quiet hours (00:00-00:20)");
        // 00:20 is the first minute after the span.
        driver.pace.now.set(20 * 60_000);
        let launched = Outcome::Launched {
            task: "item-a".into(),
            exit_code: 0,
        };
        assert_eq!(iterate(&mut driver, &config), launched);
        assert_eq!(events(dir.path(), "admission_resumed").len(), 1);
        assert_eq!(judge(&ledger(dir.path()).events()), Vec::<String>::new());
    }

    #[test]
    fn quiet_hours_drain_the_running_launch_by_the_drain_deadline() {
        let (dir, mut config) = fixture(&["item-a", "item-b"]);
        // Polled again soon after the drain, before the stop at wait 60.
        config.run.poll_seconds = 5;
        // The clock starts at 00:16:40; the quiet span starts 20 s later.
        let quiet = quiet_during("00:17-01:00");
        let mut driver = driver(dir.path(), Behaviour::Runs, Some(60)).with_limits(&quiet);
        run(&mut driver, &config, false).unwrap();
        let all = ledger(dir.path()).events();
        let at = |name: &str| {
            let found = all.iter().find(|e| e["event"] == name);
            found.unwrap_or_else(|| panic!("no {name}"))["at_ms"].clone()
        };
        let _ = (at("stop_requested"), at("terminate"));
        let released = events(dir.path(), "release");
        assert_eq!(released.len(), 1);
        let summary = released[0]["summary"].as_str().unwrap();
        assert!(
            summary.contains("quiet hours (00:17-01:00) began"),
            "{summary}"
        );
        // Nothing more was admitted in quiet hours, and the ledger says why.
        assert_eq!(events(dir.path(), "claim").len(), 1);
        assert_eq!(events(dir.path(), "admission_refused").len(), 1);
        assert_eq!(judge(&all), Vec::<String>::new());
    }

    #[test]
    fn the_drain_for_quiet_hours_kills_no_earlier_than_the_drain_seconds() {
        let (dir, config) = fixture(&["item-a"]);
        let quiet = quiet_during("00:17-01:00");
        let mut driver = driver(dir.path(), Behaviour::Runs, Some(60)).with_limits(&quiet);
        let now = driver.pace.now.clone();
        let started = now.get();
        run(&mut driver, &config, false).unwrap();
        // 20 s to the span, then `drain_seconds` (5) to the kill: the loop
        // had ended the launch no earlier.
        let waited_ms = now.get() - started;
        assert!(waited_ms >= 25_000, "{waited_ms}");
        assert_eq!(events(dir.path(), "terminate").len(), 1);
    }

    #[test]
    fn a_concurrency_cap_of_none_admits_nothing_and_the_ledger_says_so() {
        let (dir, config) = fixture(&["item-a"]);
        let mut settings = SupervisorSettings::default();
        settings.caps.concurrent_launches = 0;
        let mut driver = driver(dir.path(), Behaviour::Exits, None).with_limits(&settings);
        let outcome = iterate(&mut driver, &config);
        assert!(
            matches!(&outcome, Outcome::Refused(why) if why.contains("concurrency cap")),
            "{outcome:?}"
        );
        iterate(&mut driver, &config);
        assert!(events(dir.path(), "claim").is_empty());
        assert_eq!(events(dir.path(), "admission_refused").len(), 1);
    }

    #[test]
    fn a_launch_the_host_stopped_for_a_bound_is_recorded_before_its_exit() {
        let (dir, config) = fixture(&["item-a"]);
        let mut driver = driver(dir.path(), Behaviour::Exits, None);
        let scripted = Scripted {
            exceeded: vec!["job_memory".into()],
            ..Scripted::new(Behaviour::Exits)
        };
        driver.host = Recorded::new(scripted, ledger(dir.path()));
        iterate(&mut driver, &config);
        let all = ledger(dir.path()).events();
        let position = |name: &str| all.iter().position(|e| e["event"] == name).unwrap();
        assert!(position("limit_exceeded") < position("exited"));
        let exceeded = events(dir.path(), "limit_exceeded");
        assert_eq!(exceeded.len(), 1);
        assert_eq!(exceeded[0]["limits"], json!(["job_memory"]));
        assert_eq!(judge(&all), Vec::<String>::new());
    }

    #[test]
    fn a_launch_past_its_budget_is_drained_and_released_saying_so() {
        let (dir, mut config) = fixture(&["item-a"]);
        config.run.budget_minutes = 1;
        let mut driver = driver(dir.path(), Behaviour::Runs, Some(400));
        run(&mut driver, &config, false).unwrap();
        assert_eq!(events(dir.path(), "terminate").len(), 1);
        let released = events(dir.path(), "release");
        let summary = released[0]["summary"].as_str().unwrap();
        assert!(summary.contains("the budget is spent"), "{summary}");
    }

    #[test]
    fn each_launch_is_idle_since_its_own_output_last_changed() {
        let dir = tempfile::tempdir().unwrap();
        let (host, now) = (Scripted::new(Behaviour::Runs), Rc::new(Cell::new(1_000)));
        let (outputs, signal) = (host.outputs.clone(), Arc::new(Signal::default()));
        let pace = Virtual {
            now: now.clone(),
            stop_after: None,
            waits: 0,
            signal: signal.clone(),
            stopping_waits: Rc::default(),
        };
        let work = StandIn::new(&dir.path().join("queue"), ledger(dir.path()));
        let driver = LoopDriver::new(host, work, pace, signal);
        let plan = |task: &str| {
            let suggestion = crate::run_loop::Suggestion {
                task: task.into(),
                revision: 1,
                title: String::new(),
            };
            Launch::plan(&Config::default(), "p", suggestion)
        };
        let (quiet, busy, fixture) = (plan("a"), plan("b"), plan("c"));
        outputs.borrow_mut().insert(quiet.session_id, 10);
        outputs.borrow_mut().insert(busy.session_id, 10);
        assert_eq!(driver.last_event_ms(&quiet), Some(1_000), "first seen");
        assert_eq!(driver.last_event_ms(&busy), Some(1_000));
        now.set(5_000);
        outputs.borrow_mut().insert(busy.session_id, 11);
        assert_eq!(driver.last_event_ms(&busy), Some(5_000), "it wrote");
        assert_eq!(driver.last_event_ms(&quiet), Some(1_000), "it did not");
        assert_eq!(
            driver.last_event_ms(&fixture),
            Some(5_000),
            "no output is read"
        );
        driver.forget(&quiet);
        assert_eq!(driver.last_event_ms(&quiet), Some(5_000), "seen anew");
    }

    #[test]
    fn caps_and_quiet_hours_are_checked_with_the_other_settings() {
        let named = SupervisorSettings {
            runner_sid: "S-1-5-21-1-2-3-1001".into(),
            ..SupervisorSettings::default()
        };
        named.validate().unwrap();
        let broken: [fn(&mut SupervisorSettings); 3] = [
            |s| s.caps.concurrent_launches = 2,
            |s| s.caps.cpu_percent = 200,
            |s| s.quiet_hours.window = "late".into(),
        ];
        for (index, change) in broken.iter().enumerate() {
            let mut settings = named.clone();
            change(&mut settings);
            assert!(settings.validate().is_err(), "case {index}");
        }
    }

    #[test]
    fn a_reviewer_runner_is_named_only_by_its_account() {
        let settings = SupervisorSettings {
            runner_sid: "S-1-5-21-1-2-3-1001".into(),
            ..SupervisorSettings::default()
        };
        assert_eq!(settings.reviewer_runner_pipe, "agentc-runner-reviewer");
        assert_eq!(settings.reviewer_runner(), None);
        let reviewer = SupervisorSettings {
            reviewer_runner_sid: "S-1-5-21-1-2-3-1002".into(),
            ..settings
        };
        reviewer.validate().unwrap();
        assert_eq!(
            reviewer.reviewer_runner(),
            Some(("agentc-runner-reviewer", "S-1-5-21-1-2-3-1002"))
        );
    }

    /// A left review launch that may still run at the first look.
    struct LeftOnce(bool);

    impl LeftReviews for LeftOnce {
        fn recover(&mut self) -> Option<String> {
            std::mem::take(&mut self.0).then(|| "review launch r1 may still run".to_owned())
        }
    }

    #[test]
    fn a_service_without_a_reviewer_side_starts_nothing_beside_a_left_review_launch() {
        let (dir, config) = fixture(&["item-a"]);
        let driver = driver(dir.path(), Behaviour::Exits, None);
        let mut driver = driver.with_left(Box::new(LeftOnce(true)));
        let refused = crate::run_loop::iterate(&mut driver, &config);
        assert!(
            matches!(&refused, crate::run_loop::Outcome::Refused(why) if why.contains("r1")),
            "{refused:?}"
        );
        assert!(events(dir.path(), "claim").is_empty());
        crate::run_loop::iterate(&mut driver, &config);
        assert_eq!(events(dir.path(), "claim").len(), 1);
    }

    #[test]
    fn a_left_implementer_launch_nobody_can_judge_keeps_no_left_review_from_being_settled() {
        use crate::host_runtime::Refusing;
        let (dir, config) = fixture(&[]);
        save_a_left_launch(&config);
        let looks = Rc::new(Cell::new(0));
        let pace = driver(dir.path(), Behaviour::Exits, None).pace;
        let refusing = Refusing::new(NO_HARNESS);
        let driver = LoopDriver::new(refusing, NoHarness, pace, Arc::default());
        let mut driver = driver.with_left(Box::new(Counted(looks.clone())));
        for _ in 0..3 {
            let outcome = crate::run_loop::iterate(&mut driver, &config);
            let refused = matches!(&outcome, crate::run_loop::Outcome::Refused(why)
                if why.contains("an earlier launch may still run"));
            assert!(refused, "{outcome:?}");
        }
        assert_eq!(looks.get(), 3);
    }

    /// Counts how often left reviews are looked for; none is there.
    struct Counted(Rc<Cell<u32>>);

    impl LeftReviews for Counted {
        fn recover(&mut self) -> Option<String> {
            self.0.set(self.0.get() + 1);
            None
        }
    }

    /// Writes down an implementer's launch that an earlier supervisor left.
    fn save_a_left_launch(config: &Config) {
        let suggestion = crate::run_loop::Suggestion {
            task: "item-a".into(),
            revision: 1,
            title: String::new(),
        };
        let launch = Launch::plan(config, "local", suggestion);
        let lease = Lease {
            attempt: "a1".into(),
            generation: 1,
            renew_after_seconds: 60,
            progress_age_ms: 0,
        };
        let record = LaunchRecord::new(&launch, &lease, &StartIntent::default(), 0);
        record.save(config).unwrap();
    }
}
