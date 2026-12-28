//! The Windows host runtime: the launch boundary of the containment
//! prototype (`deploy/agentc/windows-probe-native.py`), reproduced layer by
//! layer.
//!
//! 1. **Role identity.** A launch runs as the account the launcher runs as.
//!    That must be a dedicated role account: this module does not switch
//!    accounts, and it records which account it ran as.
//! 2. **Package identity** ([`profile`]). A disposable AppContainer profile
//!    per launch; a less-privileged token; no network capability.
//! 3. **Job Object** ([`job`]). Assigned atomically at creation; kills on
//!    close, forbids breakaway, bounds processes and memory, restricts the
//!    user interface.
//! 4. **Private desktop** ([`desktop`]) in a window station the launcher
//!    made, or one Windows made for the launcher's process alone
//!    ([`adoption`]); any other station is refused.
//! 5. **Explicit inheritance** ([`process`]). An exact environment and an
//!    explicit handle list.
//!
//! [`process::start`] creates the process suspended and resumes it only
//! after Windows confirms the job, the AppContainer flag, the package SID
//! and the less-privileged opt-out. [`reader`] reads worker-written files by
//! handle. [`runner`] serves all of it to a driver as typed requests and
//! journals each launch before it starts ([`journal`], [`recovery`]).
//!
//! [`runner_service`] hosts the runner as a Windows service: [`scm`] binds it
//! to the Service Control Manager, [`pipe`] serves it over a named pipe that
//! admits one configured client, and the platform-neutral
//! [`crate::service`] decides its life. [`supervisor_service`] hosts the
//! supervisor's own loop as a second service, which reaches launches only
//! through that pipe ([`pipe_client`], [`remote`]). A launch reaches a host
//! broker over a pipe of its own that admits only the launch's token
//! ([`broker`]). The supervisor's launch-calls pipe admits only the two
//! runner accounts and answers each launch call forwarded on it
//! ([`launch_calls_pipe`]). A launch reaches it only through a coordinator
//! pipe of its own, which its runner serves to the launch's token alone and
//! forwards from ([`launch_coordinator_pipe`]).
//!
//! [`WindowsHost`] is the [`HostRuntime`] over one [`launcher::Launcher`].
//! What a launch runs comes from a [`Planner`] the caller supplies: a
//! fixture's ([`supervisor_service::Fixture`]) or a provider harness's
//! ([`harness::Harnessed`]), which runs a recorded Claude Code build behind
//! the provider bridge ([`provider_bridge`]). The services do not use the
//! harness planner yet.
pub mod adoption;
pub mod authority_pipe;
pub mod broker;
pub mod broker_control;
pub mod broker_service;
pub mod candidate;
pub mod candidate_pipe;
pub mod candidate_shell;
pub mod clone_progress;
pub mod clones;
pub mod crt_streams;
pub mod desktop;
pub mod egress_admission;
pub mod egress_broker;
pub mod followed;
pub mod harness;
pub mod harness_launches;
pub mod inspection;
pub mod installer;
pub mod job;
pub mod journal;
pub mod launch_call;
pub mod launch_calls_pipe;
pub mod launch_clone;
pub mod launch_coordinator_pipe;
pub mod launch_shell;
pub mod launch_submit;
pub mod launcher;
pub mod pinned;
pub mod pipe;
pub mod pipe_client;
pub mod probe_round;
pub mod process;
pub mod profile;
pub mod provider_bridge;
pub mod provider_credential;
pub mod publication_broker;
pub mod publication_credentials;
pub mod reader;
pub mod recovery;
pub mod remote;
pub mod runner;
pub mod runner_service;
pub mod scm;
pub mod sddl;
pub mod state_directory;
pub mod supervisor_service;
pub mod sys;
pub mod text;
pub mod token;
pub mod token_inventory;
pub mod tool_round;
pub mod tree_state;
pub mod unix_socket;
pub mod wfp;

use super::{HostRuntime, LaunchIdentity, Observation, Recovery, Removed, StartIntent};
use crate::run_loop::Launch;
use crate::run_loop::record::LaunchRecord;
use anyhow::{Context, Result};
use launcher::{LaunchSpec, Launcher, Seen};
use process::Command;
use std::collections::BTreeMap;
use std::time::Duration;
use uuid::Uuid;

/// Decides what a launch runs and inside which boundary. The same launch
/// must always get the same plan, so a restarted host finds its directories.
pub trait Planner {
    /// The boundary and the command for `launch`.
    fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)>;

    /// The coordinator credentials (token text) the host holds, which
    /// `launch` must never carry. No launch is given one: a launch's
    /// coordinator calls are made by the host on its behalf. The remote
    /// host sends their digests with the launch's `prepare` ([`remote`]),
    /// so the publication broker's secret scan refuses a candidate that
    /// carries one of them. None by default, for a host that holds no
    /// coordinator credential.
    fn coordinator_credentials(&self, _launch: &Launch) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// The side of the review every launch of this planner works on. A
    /// remote host sends it with each `prepare`, and the runner it speaks
    /// to refuses a role it does not serve, so a planner is paired with the
    /// runner of its role. An implementer by default.
    fn role(&self) -> broker::Role {
        broker::Role::Implementer
    }

    /// The candidate of a reviewer `launch`: the second, less-privileged
    /// boundary its commands run in ([`candidate`]). The runner prepares it
    /// with the launch. None by default; only a reviewer's planner may
    /// name one.
    fn candidate(&self, _launch: &Launch) -> Result<Option<candidate::CandidateSpec>> {
        Ok(None)
    }

    /// Whether `launch` may be prepared at all, decided from what is on
    /// this host now. A harness planner refuses here a build that is not
    /// in the capability record ([`harness`]); [`Planner::plan`] stays
    /// cheap and repeatable. Admitted by default, for a planner whose
    /// launches run no harness.
    fn admit(&self, _launch: &Launch) -> Result<()> {
        Ok(())
    }

    /// The files `launch` reads from its control directory, which only its
    /// runner can write: a harness's role settings and shell prefix. The
    /// remote host sends each to the runner after the launch's `prepare`.
    /// None by default.
    fn staged(&self, _launch: &Launch) -> Result<Vec<(launcher::Staged, String)>> {
        Ok(Vec::new())
    }

    /// What `launch`'s clone is made at, for a launch that works in a
    /// clone its runner makes: the newest commit of a branch for an
    /// implementer, a published candidate for a reviewer. The planner
    /// takes the commit into the host's mirror, where the runner finds it,
    /// before it answers. The remote host asks for the clone once the
    /// launch is prepared, and waits for it. None by default.
    fn clone_at(&self, _launch: &Launch) -> Result<Option<launch_clone::At>> {
        Ok(None)
    }

    /// Whether this planner's launches run a provider harness. Such a
    /// launch gets its role's provider credential, which the runner holds
    /// and adds at the start ([`provider_credential`]); it reads a prompt
    /// from its control directory; and its output is its event stream.
    /// Not by default.
    fn harness(&self) -> bool {
        false
    }
}

/// Runs launches on Windows through one [`Launcher`].
pub struct WindowsHost<P: Planner> {
    launcher: Launcher,
    planner: P,
    /// The command of each prepared launch, kept for its start.
    planned: BTreeMap<Uuid, Command>,
}

impl<P: Planner> WindowsHost<P> {
    /// A runtime for the calling account whose launches follow `planner`.
    pub fn new(planner: P) -> Result<Self> {
        Ok(Self {
            launcher: Launcher::new()?,
            planner,
            planned: BTreeMap::new(),
        })
    }

    /// The account every launch runs as.
    pub fn account_sid(&self) -> &str {
        self.launcher.owner()
    }
}

impl<P: Planner> HostRuntime for WindowsHost<P> {
    /// Creates the launch's profile, directories and desktop, and says
    /// which package, job owner and executable identify it. A process is
    /// told apart for good by its pid and creation time, so there is no
    /// boot id.
    fn prepare(&mut self, launch: &Launch) -> Result<StartIntent> {
        let (spec, command) = self.planner.plan(launch)?;
        let id = launch.session_id.to_string();
        let prepared = self.launcher.prepare(&id, spec)?;
        let executable = command.argv.first().cloned();
        self.planned.insert(launch.session_id, command);
        Ok(StartIntent {
            boot_id: String::new(),
            source: None,
            executable,
            container: Some(prepared.package_sid),
            job: Some(prepared.job_owner),
        })
    }

    /// Starts the planned command inside the whole boundary, or fails.
    fn start(&mut self, launch: &Launch) -> Result<LaunchIdentity> {
        let command = self.planned.get(&launch.session_id);
        let command = command.context("the launch was not prepared")?;
        let id = launch.session_id.to_string();
        let started = self.launcher.start(&id, command, &[])?;
        Ok(LaunchIdentity {
            pid: started.pid,
            started: Some(started.created),
        })
    }

    /// The root process's exit, once Windows reports it. The exit code is
    /// the 32-bit value reinterpreted, so an NTSTATUS shows as negative.
    fn observe(&mut self, launch: &Launch) -> Observation {
        let id = launch.session_id.to_string();
        match self.launcher.observe(&id, Duration::ZERO) {
            Ok(Seen::Exited(code)) => Observation::Exited { code: code as i32 },
            Ok(Seen::Running) => Observation::Running,
            Err(error) => {
                eprintln!("agentc-supervisor run: observe the launch: {error:#}");
                Observation::Running
            }
        }
    }

    /// The bounds of its job the launch ran into; the launcher's look has
    /// killed such a launch.
    fn exceeded(&mut self, launch: &Launch) -> Vec<String> {
        let id = launch.session_id.to_string();
        let names = self.launcher.exceeded(&id).unwrap_or_default();
        names.into_iter().map(str::to_owned).collect()
    }

    /// The processor time the launch's job has used, as last read.
    fn cpu_ms(&mut self, launch: &Launch) -> Option<u64> {
        let id = launch.session_id.to_string();
        self.launcher.cpu_ms(&id).ok().flatten()
    }

    /// Puts the stop marker in the launch's control directory.
    fn request_stop(&mut self, launch: &Launch) {
        let id = launch.session_id.to_string();
        if let Err(error) = self.launcher.request_stop(&id) {
            eprintln!("agentc-supervisor run: ask the launch to stop: {error:#}");
        }
    }

    /// Ends every process in the launch's job.
    fn terminate(&mut self, launch: &Launch) {
        let id = launch.session_id.to_string();
        match self.launcher.terminate(&id) {
            Ok(true) => {}
            Ok(false) => eprintln!("agentc-supervisor run: the launch's job did not empty"),
            Err(error) => eprintln!("agentc-supervisor run: terminate the launch: {error:#}"),
        }
    }

    /// A launch this runtime holds may run. Any other is judged from its
    /// saved root process and job owner ([`recovery::judge`]).
    fn recover(&self, record: &LaunchRecord, _now_ms: i64) -> Recovery {
        if self
            .launcher
            .held()
            .contains(&record.session_id.to_string())
        {
            return Recovery::MayBeRunning;
        }
        let root = record.pid.map(|pid| (pid, record.start_ticks));
        recovery::judge(root, record.job.as_deref(), recovery::lookup)
    }

    /// Ends the launch, deletes its desktop and profile, and removes its
    /// two directories. A launch of an earlier runtime has only its
    /// directories left to remove here.
    fn cleanup(&mut self, launch: &Launch) -> Result<Removed> {
        let id = launch.session_id.to_string();
        let held = self.launcher.held().contains(&id);
        if held {
            self.launcher.cleanup(&id)?;
        }
        self.planned.remove(&launch.session_id);
        let (spec, _) = self.planner.plan(launch)?;
        let mut existed = held;
        for directory in [&spec.control, &spec.work] {
            existed |= remove_tree(directory)?;
        }
        Ok(Removed::when(existed))
    }
}

/// Removes `directory` and everything below it; false when it was not
/// there.
fn remove_tree(directory: &std::path::Path) -> Result<bool> {
    match std::fs::remove_dir_all(directory) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).with_context(|| format!("remove {}", directory.display())),
    }
}
