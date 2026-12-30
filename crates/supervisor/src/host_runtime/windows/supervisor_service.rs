//! The supervisor as a Windows service.
//!
//! The service validates its settings, makes its state directory, sends
//! its diagnostics to `service.log` there, reports running and then runs
//! the live loop ([`crate::run_loop::run`]) over a
//! [`LoopDriver`](crate::service::supervisor::LoopDriver) until a stop or
//! preshutdown request ends it. The loop's own drain and recovery do the
//! rest. From the request until the loop has returned, the service reports
//! a rising checkpoint from a thread of its own ([`stop_reports`]), since
//! the loop may be in the middle of a launch's preparation. That is given up
//! soon after ([`Interrupt`]).
//!
//! It holds no launch. With the acceptance stand-in or a coordinator
//! project enabled (never both), launches are requests to the role runner
//! service over its pipe ([`super::remote::RemoteHost`]) and run the
//! configured fixture command. With the role probe enabled (alone), the
//! service runs one probe round through both runners
//! ([`super::probe_round`]) and then takes no work, and likewise with the
//! tool probe ([`super::tool_round`]); during the role round it
//! serves its launch-calls pipe ([`LaunchCallsServer`]) with the probe's
//! answerer ([`ProbeCalls`]), which answers the round's launches without a
//! coordinator or a credential. The stand-in's work comes from a local
//! queue; a coordinator's from its project, claimed with the supervisor's
//! own credential ([`crate::service::coordinator`]). With a coordinator the
//! service serves its launch-calls pipe while the loop runs, answering
//! each launch's own coordinator calls with its role's credential,
//! and names every credential it holds in each launch's `prepare` so that
//! no candidate may carry one. With neither the
//! service claims nothing, because no provider harness is supported on
//! Windows; it still writes its heartbeat, and it never opens the
//! implementer runner's pipe.
//!
//! In every mode the review launches an earlier supervisor left are ended
//! and removed before another launch starts, also when this one has no
//! reviewer side ([`left_reviews`]).
use super::Planner;
use super::authority_pipe::AuthorityServer;
use super::harness_launches::{self, ReviewerSide, Submissions};
use super::job::Limits;
use super::launch_calls_pipe::LaunchCallsServer;
use super::launcher::LaunchSpec;
use super::probe_round::ProbeCalls;
use super::process::Command;
use super::remote::{PipeLink, RemoteHost};
use super::scm::{self, Host};
use super::sys::check;
use super::text::wide;
use super::tool_round;
use crate::config::Config;
use crate::host_runtime::{HostRuntime, Refusing};
use crate::run_loop::Launch;
use crate::run_loop::review::{LeftReviews, ReviewDriver};
use crate::run_loop::{await_left_reviews, look_for_left_reviews};
use crate::service::authority::{AttemptReader, Authority};
use crate::service::caps::Caps;
use crate::service::coordinator::launch_calls::{Answerer, Judge, Live, Role, RoleAccess};
use crate::service::coordinator::{
    Access, CoordinatorSettings, CoordinatorWork, Reader, ServiceApi,
};
use crate::service::interrupt::Interrupt;
use crate::service::lifecycle::Report;
use crate::service::stand_in::{Ledger, Recorded, StandIn, StandInSettings};
use crate::service::stop_reports;
use crate::service::supervisor::{
    LoopDriver, NO_HARNESS, NoHarness, Pace, SupervisorSettings, Work,
};
use anyhow::{Context, Result};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

/// How long Windows may wait for the service to report that it started.
const START_HINT: Duration = Duration::from_secs(30);

/// Runs the supervisor as the service `[windows_supervisor] name`. From a
/// console this fails at once saying it must be started by the service
/// manager.
pub fn run(config: Config) -> Result<()> {
    let name = config.windows_supervisor.name.clone();
    scm::dispatch(&name, move |host| serve(&config, host))
}

/// The service's whole life. It returns true: the loop returns only after
/// it released what it held, and the launches belong to the runner.
fn serve(config: &Config, host: &Host) -> Result<bool> {
    host.starting(1, START_HINT)?;
    let settings = config.windows_supervisor.clone();
    settings.validate()?;
    let state = &settings.state_dir;
    std::fs::create_dir_all(state).with_context(|| format!("create {}", state.display()))?;
    scm::errors_to(&state.join("service.log"))?;
    let config = loop_config(config, &settings);
    host.report(&Report::Running)?;
    eprintln!("agentc-supervisor windows-service: supervisor running");
    let interval = Duration::from_secs(settings.status_interval_seconds);
    let report = |report: &Report| {
        if let Err(error) = host.report(report) {
            eprintln!("agentc-supervisor windows-service: report progress: {error:#}");
        }
    };
    let work = || supervise(&config, &settings, host);
    stop_reports::during(host.signal(), interval, report, work)?;
    eprintln!("agentc-supervisor windows-service: supervisor stopped");
    Ok(true)
}

/// Runs the loop, with what the settings enable, until the service is asked
/// to end. The review launches that were left come first
/// ([`left_reviews_first`]), before anything here can fail.
fn supervise(config: &Config, settings: &SupervisorSettings, host: &Host) -> Result<()> {
    let pace = ServicePace(settings.state_dir.clone());
    let stopping = || host.signal().ending();
    let mut left = left_reviews(config, settings, host);
    let go_on = left_reviews_first(left.as_mut(), config, settings, stopping);
    // The reviewer runner serves one client at a time, and others come next.
    drop(left);
    if !go_on {
        return Ok(());
    }
    if settings.probe.enabled || settings.tool_probe.enabled {
        probe_round(config, settings)?;
        without_harness(config, settings, host, pace)
    } else if settings.stand_in.enabled {
        with_stand_in(config, settings, host, pace)
    } else if settings.coordinator.enabled {
        with_coordinator(config, settings, host, pace)
    } else {
        without_harness(config, settings, host, pace)
    }
}

/// Settles the review launches that were left before the enabled mode is set
/// up, which may need a credential and the coordinator. A probe starts its
/// launches before the loop, so it waits until none may still run; a loop
/// asks again at each poll, so one look is enough. False when the service is
/// `stopping`.
fn left_reviews_first(
    left: &mut dyn LeftReviews,
    config: &Config,
    settings: &SupervisorSettings,
    stopping: impl Fn() -> bool,
) -> bool {
    if settings.probe.enabled || settings.tool_probe.enabled {
        return await_left_reviews(left, config, stopping);
    }
    look_for_left_reviews(left);
    !stopping()
}

/// What settles the review launches an earlier supervisor left, for a loop
/// without a reviewer side and for a probe.
fn left_reviews(
    config: &Config,
    settings: &SupervisorSettings,
    host: &Host,
) -> Box<dyn LeftReviews> {
    harness_launches::left_reviews(settings, config, host.shared_signal())
}

/// Runs the enabled probe round once.
fn probe_round(config: &Config, settings: &SupervisorSettings) -> Result<()> {
    if settings.probe.enabled {
        return probe(settings);
    }
    tool_round::serve(settings, &config.windows_publication.remote)
}

/// Runs the probe round once, serving the launch-calls pipe meanwhile with
/// the probe's answerer, which holds the round's launches and calls no
/// coordinator. The pipe is removed once the round has ended.
fn probe(settings: &SupervisorSettings) -> Result<()> {
    let calls = Arc::new(ProbeCalls::default());
    let _calls = Serving::launch_calls(settings, calls.clone())?;
    super::probe_round::serve(settings, environment(), calls)
}

/// The loop's configuration: this service's state directory and, while
/// launches run a fixture, holds fitted to a launch that never submits. A
/// coordinator's harness launches submit, so they keep the configured
/// holds.
/// The stand-in's queue offers each item once, so it needs no hold. A
/// coordinator offers a released task again, so each task is held after
/// one launch the loop released, however it ended short of a drain (`next`
/// then leaves it out): a fixture never submits, and one that fails must
/// not have its task claimed again on every poll. No total hold, since
/// every fixture launch is one.
fn loop_config(config: &Config, settings: &SupervisorSettings) -> Config {
    let mut config = Config {
        state_dir: settings.state_dir.clone(),
        ..config.clone()
    };
    let run = &mut config.run;
    if settings.stand_in.enabled {
        (run.empty_exit_limit, run.empty_exit_total_limit) = (0, 0);
    } else if settings.coordinator.enabled && !settings.harness.enabled {
        (run.empty_exit_limit, run.empty_exit_total_limit) = (1, 0);
        run.hold_every_release = true;
    }
    config
}

/// Runs the loop with work from the stand-in and launches at the runner.
fn with_stand_in(
    config: &Config,
    settings: &SupervisorSettings,
    host: &Host,
    pace: ServicePace,
) -> Result<()> {
    let stand_in = &settings.stand_in;
    let ledger = Ledger::at(&stand_in.ledger);
    let interrupt = Interrupt::by(host.shared_signal());
    let link = PipeLink::new(&settings.runner_pipe, &settings.runner_sid)
        .interrupted_by(interrupt.clone());
    let remote = RemoteHost::new(Fixture::stand_in(stand_in).bounded(&settings.caps), link)
        .interrupted_by(interrupt);
    let recorded = Recorded::new(remote, ledger.clone());
    let work = StandIn::new(&stand_in.queue_dir, ledger.clone());
    let driver = LoopDriver::new(recorded, work, pace, host.shared_signal())
        .with_limits(settings)
        .with_left(left_reviews(config, settings, host));
    run_with_authority(driver, settings, Box::new(ledger), config)
}

/// Runs the loop with work from the coordinator project and launches at
/// the runner: the provider harness in a clone when
/// `[windows_supervisor.harness]` is enabled, the fixture command
/// otherwise. A project whose reviews need a browser is refused first.
fn with_coordinator(
    config: &Config,
    settings: &SupervisorSettings,
    host: &Host,
    pace: ServicePace,
) -> Result<()> {
    crate::verification::refuse_on_windows(config, &settings.coordinator.project_id)?;
    let access = Access::open(&settings.coordinator)?;
    let interrupt = Interrupt::by(host.shared_signal());
    let api = Arc::new(access.api()?.interrupted_by(interrupt));
    let held = access.known_credentials();
    let run = Coordinated {
        config,
        settings,
        host,
        access,
        api,
        reviewer: None,
    };
    if !settings.harness.enabled {
        let fixture = Fixture::coordinator(&settings.coordinator).holding(held);
        return run.launching(fixture.bounded(&settings.caps), None, pace);
    }
    let remote = &config.windows_publication.remote;
    let branch = harness_launches::target_branch(&*run.api, &settings.coordinator, remote)?;
    let planner = harness_launches::planner(settings, remote, &branch)
        .holding(held.clone())
        .interrupted_by(Interrupt::by(host.shared_signal()));
    let candidates = harness_launches::candidates(settings, remote);
    let run = run.reviewing(remote, &branch, held)?;
    run.launching(planner, Some(candidates), pace)
}

/// What a loop over a coordinator's work is made of, whatever its
/// launches run.
struct Coordinated<'a> {
    config: &'a Config,
    settings: &'a SupervisorSettings,
    host: &'a Host,
    access: Access,
    api: Arc<ServiceApi>,
    /// The host's reviewer side, when it has one.
    reviewer: Option<Box<dyn ReviewDriver>>,
}

impl Coordinated<'_> {
    /// This loop, also taking reviews of candidates in `remote`, whose
    /// work lands on `branch`, when a reviewer credential is installed
    /// and a reviewer runner is named. `held` are the host's credentials.
    fn reviewing(mut self, remote: &str, branch: &str, held: Vec<String>) -> Result<Self> {
        let coordinator = &self.settings.coordinator;
        let (api, cli) = (
            self.access.reviewer_api()?,
            self.access.reviewer_cli(coordinator),
        );
        let (Some(api), Some(cli)) = (api, cli) else {
            return Ok(self);
        };
        let side = ReviewerSide {
            api: Arc::new(api.interrupted_by(Interrupt::by(self.host.shared_signal()))),
            cli,
            remote,
            branch,
            held,
            signal: self.host.shared_signal(),
            config: self.config,
        };
        self.reviewer = harness_launches::reviewer(self.settings, side);
        Ok(self)
    }

    /// Runs the loop with launches planned by `planner`. The authority
    /// pipe reads each attempt from the coordinator, and the launch-calls
    /// pipe answers each launch's own coordinator calls while the loop
    /// runs; with `candidates`, it records submissions and the launches'
    /// sessions are connected from the workstation they name.
    fn launching<P: Planner>(
        self,
        planner: P,
        candidates: Option<Submissions>,
        pace: ServicePace,
    ) -> Result<()> {
        let (settings, coordinator) = (self.settings, &self.settings.coordinator);
        let ledger = Ledger::at(&coordinator.ledger);
        let interrupt = Interrupt::by(self.host.shared_signal());
        let link = PipeLink::new(&settings.runner_pipe, &settings.runner_sid)
            .interrupted_by(interrupt.clone());
        let remote = RemoteHost::new(planner, link).interrupted_by(interrupt.clone());
        let recorded = Recorded::new(remote, ledger.clone());
        let (project, cli) = (&coordinator.project_id, self.access.cli(coordinator));
        let mut work =
            CoordinatorWork::new(project, self.api.clone(), cli, ledger).interrupted_by(interrupt);
        let live = Arc::new(Live::default());
        let mut judge = judge(&self.access, coordinator, self.api.clone(), live.clone())?;
        if let Some((reader, workstation)) = candidates {
            work = work.connecting_from(&workstation);
            judge = judge.with_candidates(reader, &workstation);
        }
        let _calls = Serving::launch_calls(settings, Arc::new(judge))?;
        let signal = self.host.shared_signal();
        let left = left_reviews(self.config, settings, self.host);
        let mut driver = LoopDriver::new(recorded, work, pace, signal)
            .with_live(live)
            .with_left(left);
        let mut config = self.config.clone();
        config.run.reviewer = self.reviewer.is_some();
        if let Some(reviewer) = self.reviewer {
            driver = driver.with_reviewer(reviewer);
        }
        let reader = Box::new(Reader::new(project, self.api));
        run_with_authority(driver.with_limits(settings), settings, reader, &config)
    }
}

/// The judge of the launches `live` holds, calling the coordinator with
/// the implementer's credential (reads through `api`) and, when one is
/// installed, the reviewer's.
fn judge(
    access: &Access,
    settings: &CoordinatorSettings,
    api: Arc<ServiceApi>,
    live: Arc<Live>,
) -> Result<Judge> {
    let implementer = RoleAccess::new(api, Box::new(access.cli(settings)));
    let judge = Judge::new(&settings.project_id, live).with_role(Role::Implementer, implementer);
    let (Some(api), Some(cli)) = (access.reviewer_api()?, access.reviewer_cli(settings)) else {
        return Ok(judge);
    };
    let reviewer = RoleAccess::new(Arc::new(api), Box::new(cli));
    Ok(judge.with_role(Role::Reviewer, reviewer))
}

/// Runs the loop over `driver`, serving the authority pipe from `reader`
/// meanwhile when a publication broker is configured.
fn run_with_authority<H: HostRuntime, W: Work, P: Pace>(
    driver: LoopDriver<H, W, P>,
    settings: &SupervisorSettings,
    reader: Box<dyn AttemptReader>,
    config: &Config,
) -> Result<()> {
    let authority = Arc::new(Authority::new(reader));
    let _served = match settings.publication_broker() {
        Some(broker) => Some(Serving::authority(settings, broker, authority.clone())?),
        None => None,
    };
    let mut driver = driver.with_authority(authority);
    crate::run_loop::run(&mut driver, config, false)
}

/// One of the supervisor's pipes, served on a thread of its own while the
/// loop runs; dropping it stops the thread and removes the pipe.
struct Serving {
    done: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Serving {
    /// Serves `settings.authority_pipe`, owned by this service's account,
    /// to the publication broker's account `broker`, answering from
    /// `authority`.
    fn authority(
        settings: &SupervisorSettings,
        broker: &str,
        authority: Arc<Authority>,
    ) -> Result<Self> {
        let me = super::token::current_user_sid()?;
        let pipe = &settings.authority_pipe;
        let mut server = AuthorityServer::new(pipe, &me, broker, authority, None)?;
        Ok(Self::start("authority pipe", move |patience, stopping| {
            server.serve_one(patience, stopping)
        }))
    }

    /// Serves `settings.launch_calls_pipe`, owned by this service's
    /// account, to the runner accounts `settings.launch_callers` names,
    /// answering through `answerer`.
    fn launch_calls(settings: &SupervisorSettings, answerer: Arc<dyn Answerer>) -> Result<Self> {
        let me = super::token::current_user_sid()?;
        let (pipe, callers) = (&settings.launch_calls_pipe, settings.launch_callers()?);
        let mut server = LaunchCallsServer::new(pipe, &me, callers, answerer, None)?;
        Ok(Self::start(
            "launch-calls pipe",
            move |patience, stopping| server.serve_one(patience, stopping),
        ))
    }

    /// Runs `serve_one` on a new thread until the returned value is
    /// dropped, logging each failure under `label`.
    fn start<S>(label: &'static str, mut serve_one: S) -> Self
    where
        S: FnMut(Duration, &dyn Fn() -> bool) -> Result<()> + Send + 'static,
    {
        let done = Arc::new(AtomicBool::new(false));
        let stop = done.clone();
        let thread = std::thread::spawn(move || {
            let stopping = || stop.load(Ordering::SeqCst);
            while !stopping() {
                if let Err(error) = serve_one(Duration::from_millis(500), &stopping) {
                    eprintln!("agentc-supervisor windows-service: {label}: {error:#}");
                }
            }
        });
        Self {
            done,
            thread: Some(thread),
        }
    }
}

impl Drop for Serving {
    /// Stops the serving thread and waits for it.
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Runs the loop with no work: every poll is refused and the heartbeat
/// says why.
fn without_harness(
    config: &Config,
    settings: &SupervisorSettings,
    host: &Host,
    pace: ServicePace,
) -> Result<()> {
    let refusing = Refusing::new(NO_HARNESS);
    let mut driver = LoopDriver::new(refusing, NoHarness, pace, host.shared_signal())
        .with_left(left_reviews(config, settings, host));
    crate::run_loop::run(&mut driver, config, false)
}

/// Plans every fixture launch, the stand-in's or a coordinator's: the
/// configured fixture command inside a less-privileged boundary with no
/// capability, in two directories of its own below the launch root.
///
/// A coordinator's fixture also names the credentials the host holds,
/// which no launch may carry; it has no `Debug`, so their text is never
/// printed.
pub struct Fixture {
    argv: Vec<String>,
    launch_root: PathBuf,
    held_credentials: Vec<String>,
    limits: Limits,
}

/// The bounds `caps` sets for one launch's job. A launch of the loop that
/// runs into its process or a memory bound is stopped.
pub(super) fn limits_of(caps: &Caps) -> Limits {
    Limits {
        processes: caps.processes,
        process_memory_mb: caps.process_memory_mb,
        job_memory_mb: caps.job_memory_mb,
        cpu_percent: caps.cpu_percent,
        stop_when_exceeded: true,
    }
}

impl Fixture {
    /// The stand-in's fixture and launch root.
    pub fn stand_in(settings: &StandInSettings) -> Self {
        Self {
            argv: settings.fixture.clone(),
            launch_root: settings.launch_root.clone(),
            held_credentials: Vec::new(),
            limits: limits_of(&Caps::default()),
        }
    }

    /// This fixture, with every launch's job bounded by `caps`.
    pub fn bounded(mut self, caps: &Caps) -> Self {
        self.limits = limits_of(caps);
        self
    }

    /// A coordinator project's fixture and launch root.
    pub fn coordinator(settings: &CoordinatorSettings) -> Self {
        Self {
            argv: settings.fixture.clone(),
            launch_root: settings.launch_root.clone(),
            held_credentials: Vec::new(),
            limits: limits_of(&Caps::default()),
        }
    }

    /// This fixture, naming `tokens` (the host's coordinator credentials)
    /// for every launch it plans.
    pub fn holding(mut self, tokens: Vec<String>) -> Self {
        self.held_credentials = tokens;
        self
    }

    /// The launch's directory called `kind`.
    fn directory(&self, launch: &Launch, kind: &str) -> PathBuf {
        let name = format!("{}-{kind}", launch.session_id);
        self.launch_root.join(name)
    }
}

/// The one capability every launch of the loop is given. Without it a
/// less-privileged AppContainer is refused the machine registry keys that
/// Win32 process creation reads, and every `CreateProcessW` in the launch
/// fails with "Access is denied" (`tests/windows_child_start.rs`). It lets
/// the launch read the registry keys whose access lists name it, which is
/// most of the machine hive and of its own account's; it grants no write.
const CHILD_START_CAPABILITY: &str = "registryRead";

impl super::Planner for Fixture {
    /// The same plan for the same launch, so a restarted supervisor names
    /// the same directories. Every fixture launch's profile has the
    /// stand-in's prefix, which the installer's leftover sweep knows.
    fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)> {
        let work = self.directory(launch, "work");
        let spec = LaunchSpec {
            profile: format!("agentc.standin.{}", launch.session_id.simple()),
            less_privileged: true,
            capabilities: vec![CHILD_START_CAPABILITY.to_owned()],
            limits: self.limits,
            control: self.directory(launch, "control"),
            work: work.clone(),
        };
        let command = Command {
            argv: self.argv.clone(),
            directory: work.clone(),
            environment: environment(),
            output: work.join("output.log"),
        };
        Ok((spec, command))
    }

    /// Every coordinator credential the host holds, whatever the launch.
    fn coordinator_credentials(&self, _launch: &Launch) -> Result<Vec<String>> {
        Ok(self.held_credentials.clone())
    }
}

/// The exact environment of a stand-in launch: where Windows is, and a
/// `LOCALAPPDATA`. Windows refuses to create an AppContainer process whose
/// environment lacks that name (error 203) and points it at the launch's
/// own package folder, so the value given here is a path the launch never
/// sees used, not a grant.
pub(super) fn environment() -> BTreeMap<String, String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    let local = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| format!(r"{root}\Temp"));
    BTreeMap::from([
        ("SystemRoot".to_owned(), root),
        ("LOCALAPPDATA".to_owned(), local),
    ])
}

/// The service's clock, waits and disk: the volume of its state directory.
struct ServicePace(PathBuf);

impl Pace for ServicePace {
    fn now_ms(&self) -> i64 {
        i64::try_from(crate::shadow::now_ms()).unwrap_or(i64::MAX)
    }

    fn pause(&mut self, duration: Duration) {
        std::thread::sleep(duration);
    }

    fn free_bytes(&self) -> Result<u64> {
        free_bytes(&self.0)
    }
}

/// Free bytes available to this account on the volume holding `directory`.
pub fn free_bytes(directory: &Path) -> Result<u64> {
    let path = wide(&directory.display().to_string())?;
    let mut free = 0_u64;
    // SAFETY: the path is NUL-terminated and `free` is writable; the two
    // totals are not asked for.
    let read = unsafe {
        let none = std::ptr::null_mut();
        GetDiskFreeSpaceExW(path.as_ptr(), &mut free, none, none)
    };
    check(read, "GetDiskFreeSpaceExW")?;
    Ok(free)
}

#[cfg(test)]
mod tests {
    use super::super::Planner;
    use super::*;
    use crate::run_loop::Suggestion;

    /// A left review launch that may still run for so many looks.
    struct Waits(u32);

    impl LeftReviews for Waits {
        fn recover(&mut self) -> Option<String> {
            self.0 = self.0.checked_sub(1)?;
            Some("review launch r1 may still run".to_owned())
        }
    }

    #[test]
    fn every_mode_looks_for_left_reviews_first_and_a_probe_waits_for_them() {
        let state = tempfile::tempdir().unwrap();
        let config = Config {
            state_dir: state.path().to_owned(),
            ..Config::default()
        };
        let looks = |settings: &SupervisorSettings, stopping: bool| {
            let mut left = Waits(5);
            let go_on = left_reviews_first(&mut left, &config, settings, || stopping);
            (5 - left.0, go_on)
        };
        let mut settings = SupervisorSettings::default();
        assert_eq!(looks(&settings, false), (1, true), "nothing is enabled");
        settings.coordinator.enabled = true;
        assert_eq!(looks(&settings, false), (1, true), "a coordinator");
        assert_eq!(looks(&settings, true), (1, false), "it is stopping");
        settings.tool_probe.enabled = true;
        assert_eq!(looks(&settings, false), (5, true), "a tool probe");
        settings.tool_probe.enabled = false;
        settings.probe.enabled = true;
        assert_eq!(looks(&settings, false), (5, true), "a probe");
        assert_eq!(looks(&settings, true), (1, false), "it is stopping");
    }

    fn launch() -> Launch {
        let suggestion = Suggestion {
            task: "item-a".into(),
            revision: 1,
            title: String::new(),
        };
        Launch::plan(&Config::default(), "local", suggestion)
    }

    #[test]
    fn a_stand_in_launch_runs_the_fixture_in_its_own_directories_with_registry_read_alone() {
        let settings = StandInSettings {
            fixture: vec!["fixture.exe".into(), "run".into()],
            launch_root: PathBuf::from(r"C:\launches"),
            ..StandInSettings::default()
        };
        let (fixture, launch) = (Fixture::stand_in(&settings), launch());
        let (spec, command) = fixture.plan(&launch).unwrap();
        assert!(spec.less_privileged);
        assert_eq!(spec.capabilities, ["registryRead"]);
        let id = launch.session_id.to_string();
        assert_eq!(
            spec.work,
            Path::new(r"C:\launches").join(format!("{id}-work"))
        );
        assert_eq!(
            spec.control,
            Path::new(r"C:\launches").join(format!("{id}-control"))
        );
        assert_ne!(spec.work, spec.control);
        assert_eq!(command.argv, ["fixture.exe", "run"]);
        assert_eq!(command.directory, spec.work);
        let names: Vec<&String> = command.environment.keys().collect();
        assert_eq!(names, ["LOCALAPPDATA", "SystemRoot"]);
        // It is given no coordinator credential, so no digest is sent.
        let credentials = fixture.coordinator_credentials(&launch).unwrap();
        assert!(credentials.is_empty(), "{} credentials", credentials.len());
        // The same launch always gets the same plan.
        assert_eq!(fixture.plan(&launch).unwrap().0, spec);
        let other = fixture.plan(&self::launch()).unwrap().0;
        assert_ne!((other.profile, other.work), (spec.profile, spec.work));
    }

    #[test]
    fn the_loop_gets_the_services_state_directory_and_the_stand_in_no_empty_exit_hold() {
        let mut settings = SupervisorSettings {
            state_dir: PathBuf::from(r"C:\state"),
            ..SupervisorSettings::default()
        };
        let plain = loop_config(&Config::default(), &settings);
        assert_eq!(plain.state_dir, Path::new(r"C:\state"));
        assert_eq!(plain.run, Config::default().run);
        settings.stand_in.enabled = true;
        let stand_in = loop_config(&Config::default(), &settings);
        let limits = (
            stand_in.run.empty_exit_limit,
            stand_in.run.empty_exit_total_limit,
        );
        assert_eq!(limits, (0, 0));
        settings.stand_in.enabled = false;
        settings.coordinator.enabled = true;
        let coordinator = loop_config(&Config::default(), &settings);
        let limits = (
            coordinator.run.empty_exit_limit,
            coordinator.run.empty_exit_total_limit,
        );
        assert_eq!(limits, (1, 0));
        assert!(coordinator.run.hold_every_release);
        assert!(!stand_in.run.hold_every_release && !plain.run.hold_every_release);
    }

    #[test]
    fn a_coordinator_launch_runs_its_own_fixture_below_its_own_launch_root() {
        let settings = CoordinatorSettings {
            fixture: vec!["probe.exe".into()],
            launch_root: PathBuf::from(r"C:\fixture-launches"),
            ..CoordinatorSettings::default()
        };
        let launch = launch();
        let (spec, command) = Fixture::coordinator(&settings).plan(&launch).unwrap();
        assert!(spec.work.starts_with(r"C:\fixture-launches"));
        assert!(spec.profile.starts_with("agentc.standin."));
        assert_eq!(command.argv, ["probe.exe"]);
    }

    /// A credentials file holding `token` for the test's service.
    fn credential(token: &str) -> String {
        format!("[[credentials]]\norigin = \"https://agents.example.com\"\ntoken = \"{token}\"\n")
    }

    /// Coordinator settings below `dir` holding both role credentials,
    /// `implementer-token` and `reviewer-token`.
    fn holding_both(dir: &Path) -> CoordinatorSettings {
        let settings = CoordinatorSettings {
            service_url: "https://agents.example.com".into(),
            project_id: "p1".into(),
            directory: dir.to_owned(),
            ..CoordinatorSettings::default()
        };
        std::fs::write(settings.credentials(), credential("implementer-token")).unwrap();
        std::fs::create_dir(dir.join("reviewer")).unwrap();
        let reviewer = credential("reviewer-token");
        std::fs::write(settings.reviewer_credentials(), reviewer).unwrap();
        settings
    }

    #[test]
    fn every_coordinator_launch_names_both_role_credentials_the_host_holds() {
        let dir = tempfile::tempdir().unwrap();
        let settings = holding_both(dir.path());
        let access = Access::open(&settings).unwrap();
        let fixture = Fixture::coordinator(&settings).holding(access.known_credentials());
        for launch in [launch(), launch()] {
            let named = fixture.coordinator_credentials(&launch).unwrap();
            assert_eq!(named, ["implementer-token", "reviewer-token"]);
        }
        let environment = fixture.plan(&launch()).unwrap().1.environment;
        let holds = |v: &String| v.contains("implementer-token") || v.contains("reviewer-token");
        assert!(!environment.values().any(holds));
    }

    #[test]
    fn free_space_is_read_for_a_directory_that_exists_and_refused_for_one_that_does_not() {
        let dir = tempfile::tempdir().unwrap();
        assert!(free_bytes(dir.path()).unwrap() > 0);
        assert!(free_bytes(&dir.path().join("missing")).is_err());
    }
}
