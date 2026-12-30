//! The supervisor service's coordinator access: one credential per launch
//! role, read from the protected directory; an HTTP client for reads
//! ([`ServiceApi`]); and the pinned CLI for changes ([`ProcessCli`]).
//!
//! The implementer's credential is `credentials.toml`; the reviewer's,
//! which is optional, is `reviewer\credentials.toml`
//! ([`CoordinatorSettings::reviewer_credentials`]). No launch is given
//! either: the host makes each call on a launch's behalf.
//!
//! A token is never printed. [`Secret`]'s `Debug` hides it, an unreadable
//! credential file is reported without its text, and a token reaches the
//! CLI only as `AGENT_COORDINATOR_TOKEN` in the environment of a child of
//! the supervisor's own account, which the CLI prefers to any credential
//! file. The CLI's session proofs and mutation journals go to the role's
//! own state directory, through `--state-dir`. The CLI does not lock a
//! session's saved state across processes, so every CLI of one role runs
//! one at a time ([`ProcessCli::run`]).
use super::{Api, Cli, CliOutput, CoordinatorSettings, Interrupt};
use crate::service::interrupt::{LOOK, Limit};
use anyhow::{Context, Result, anyhow};
use coordinator_client::CoordinatorClient;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::Duration;

/// The variables the CLI reads its credential from.
const TOKEN: &str = "AGENT_COORDINATOR_TOKEN";
const ORIGIN: &str = "AGENT_COORDINATOR_ORIGIN";
/// How long a read that a claim may depend on still has after a stop.
const LATE_READ: Duration = Duration::from_secs(5);
/// The supervisor's own variables a CLI child keeps; every other one is
/// cleared.
pub(super) const KEPT: [&str; 6] = ["SystemRoot", "windir", "SystemDrive", "TEMP", "TMP", "PATH"];

/// A token, which `Debug` never shows.
#[derive(Clone)]
struct Secret(String);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("<redacted>")
    }
}

/// One role's coordinator credential, and the gate its CLI runs pass
/// through one at a time.
#[derive(Debug)]
struct Credential {
    origin: String,
    token: Secret,
    gate: Arc<Mutex<()>>,
}

impl Credential {
    /// The credential for `origin` in the file at `path`; an error that
    /// names the file but never quotes it when it cannot be read or holds
    /// no such credential.
    fn read(path: &Path, origin: &str) -> Result<Self> {
        let text = std::fs::read_to_string(path)
            .map_err(|error| anyhow!("read {}: {}", path.display(), error.kind()))?;
        let (origin, token) = crate::shadow::credential_from(&text, path, origin, false)?;
        Ok(Self {
            origin,
            token: Secret(token),
            gate: Arc::default(),
        })
    }

    /// The credential in the optional file at `path`: `None` when the file
    /// does not exist, an error when it exists and cannot be used.
    fn optional(path: &Path, origin: &str) -> Result<Option<Self>> {
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            _ => Self::read(path, origin).map(Some),
        }
    }

    /// The CLI `program`, run with this credential, keeping its state in
    /// `state` and pointed at the binding `binding`.
    fn cli(&self, program: &Path, state: PathBuf, binding: PathBuf) -> ProcessCli {
        ProcessCli {
            program: program.to_owned(),
            state,
            binding,
            origin: self.origin.clone(),
            token: self.token.clone(),
            gate: self.gate.clone(),
            git: None,
        }
    }
}

/// The supervisor's coordinator credentials: the implementer's, and the
/// reviewer's when one is installed.
#[derive(Debug)]
pub struct Access {
    implementer: Credential,
    reviewer: Option<Credential>,
}

impl Access {
    /// Reads the credentials for `settings.service_url` from the protected
    /// directory and writes the binding file the CLI reads there. A missing
    /// reviewer credential means no reviewer access; one that cannot be
    /// read or holds no credential for the origin refuses, as the
    /// implementer's does.
    pub fn open(settings: &CoordinatorSettings) -> Result<Self> {
        let origin = &settings.service_url;
        let implementer = Credential::read(&settings.credentials(), origin)?;
        let reviewer = Credential::optional(&settings.reviewer_credentials(), origin)?;
        write_binding(settings)?;
        Ok(Self {
            implementer,
            reviewer,
        })
    }

    /// A client for the coordinator's reads with the implementer's
    /// credential.
    pub fn api(&self) -> Result<ServiceApi> {
        ServiceApi::new(&self.implementer.origin, &self.implementer.token.0)
    }

    /// The CLI of `settings`, run with the implementer's credential. Every
    /// CLI this returns shares one gate.
    pub fn cli(&self, settings: &CoordinatorSettings) -> ProcessCli {
        let (state, binding) = (settings.state(), settings.binding_file());
        self.implementer.cli(&settings.cli, state, binding)
    }

    /// A client for the coordinator's reads with the reviewer's credential;
    /// `None` when no reviewer credential is installed.
    pub fn reviewer_api(&self) -> Result<Option<ServiceApi>> {
        let Some(reviewer) = &self.reviewer else {
            return Ok(None);
        };
        ServiceApi::new(&reviewer.origin, &reviewer.token.0).map(Some)
    }

    /// The CLI of `settings`, run with the reviewer's credential and its own
    /// state directory; `None` when no reviewer credential is installed.
    pub fn reviewer_cli(&self, settings: &CoordinatorSettings) -> Option<ProcessCli> {
        let reviewer = self.reviewer.as_ref()?;
        let (state, binding) = (settings.reviewer_state(), settings.binding_file());
        Some(reviewer.cli(&settings.cli, state, binding))
    }

    /// The token text of every credential the host holds, the implementer's
    /// first. A launch must never carry one of them, so each launch's
    /// `prepare` names their digests to the publication broker's scan.
    pub fn known_credentials(&self) -> Vec<String> {
        let held = std::iter::once(&self.implementer).chain(&self.reviewer);
        held.map(|credential| credential.token.0.clone()).collect()
    }
}

/// Writes the binding the CLI is pointed at with `--repo-config`.
fn write_binding(settings: &CoordinatorSettings) -> Result<()> {
    let path = settings.binding_file();
    let text = settings.binding().to_toml()?;
    std::fs::write(&path, text).with_context(|| format!("write {}", path.display()))
}

/// The coordinator's reads over HTTP.
pub struct ServiceApi {
    client: CoordinatorClient,
    runtime: tokio::runtime::Runtime,
    /// Gives up the reads for new work once the service was asked to end.
    interrupt: Interrupt,
}

impl ServiceApi {
    /// A client of `origin` with `token`, never over plain HTTP.
    fn new(origin: &str, token: &str) -> Result<Self> {
        let client = CoordinatorClient::new(origin, token.to_owned(), false)
            .map_err(|error| anyhow!("coordinator client: {error}"))?;
        let runtime = tokio::runtime::Runtime::new().context("start the client runtime")?;
        Ok(Self {
            client,
            runtime,
            interrupt: Interrupt::default(),
        })
    }

    /// A client of `origin` with a token that is good for nothing.
    #[cfg(test)]
    pub(super) fn of_origin(origin: &str) -> Self {
        Self::new(origin, "test-token").unwrap()
    }

    /// This client, giving up on `next` at once, and on a reviewer's other
    /// reads soon, when `interrupt` says to stop. A read of a task or an
    /// attempt goes on: a launch that is being drained needs it.
    pub fn interrupted_by(mut self, interrupt: Interrupt) -> Self {
        self.interrupt = interrupt;
        self
    }

    /// Waits for `call` for as long as `limit` allows.
    fn within<T>(&self, limit: &Limit, call: impl Future<Output = Result<T>>) -> Result<T> {
        self.runtime.block_on(limit.call(call))
    }
}

impl Api for ServiceApi {
    fn next(&self, project: &str, exclude: &[String]) -> Result<Value> {
        let held = ("exclude_tasks", exclude);
        let call = crate::shadow::fetch_next(&self.client, project, "implementer", held);
        self.within(&self.interrupt.at_once(), call)
    }

    fn task(&self, project: &str, task: &str) -> Result<Value> {
        let path = format!("/api/v1/projects/{project}/tasks/{task}");
        let call = crate::shadow::get_data(&self.client, &path, &[]);
        self.runtime.block_on(call)
    }

    /// After a stop it has [`LATE_READ`] at most.
    fn task_within(&self, project: &str, task: &str, patience: Duration) -> Result<Value> {
        let path = format!("/api/v1/projects/{project}/tasks/{task}");
        let call = async {
            let read = crate::shadow::get_data(&self.client, &path, &[]);
            let answer = tokio::time::timeout(patience, read).await;
            answer.map_err(|_| anyhow!("the service did not answer within {patience:?}"))?
        };
        self.within(&self.interrupt.closing(LATE_READ), call)
    }

    /// Looks through the pages of the service's projects for `project`.
    fn project(&self, project: &str) -> Result<Value> {
        let mut query = vec![("limit", "200".to_owned())];
        loop {
            let call = crate::shadow::get_data(&self.client, "/api/v1/projects", &query);
            let page = self.runtime.block_on(call)?;
            let listed = page["items"].as_array().into_iter().flatten();
            if let Some(found) = listed.into_iter().find(|item| item["id"] == project) {
                return Ok(found.clone());
            }
            let next = page["next_cursor"]
                .as_str()
                .context("the service lists no such project")?;
            query = vec![("limit", "200".to_owned()), ("cursor", next.to_owned())];
        }
    }

    fn workflow_policy(&self, project: &str) -> Result<Value> {
        let path = format!("/api/v1/projects/{project}/workflow-policy");
        let call = crate::shadow::get_data(&self.client, &path, &[]);
        self.runtime.block_on(call)
    }
}

impl super::reviews::ReviewApi for ServiceApi {
    fn next_review(&self, project: &str, exclude: &[String]) -> Result<Value> {
        let held = ("exclude_submissions", exclude);
        let call = crate::shadow::fetch_next(&self.client, project, "reviewer", held);
        self.within(&self.interrupt.at_once(), call)
    }

    fn read(&self, project: &str, path: &str) -> Result<Value> {
        let path = format!("/api/v1/projects/{project}/{path}");
        let call = crate::shadow::get_data(&self.client, &path, &[]);
        self.within(&self.interrupt.closing(LATE_READ), call)
    }
}

/// The pinned coordinator CLI, run as a child of the supervisor. A clone
/// shares the original's gate.
#[derive(Debug, Clone)]
pub struct ProcessCli {
    program: PathBuf,
    state: PathBuf,
    binding: PathBuf,
    origin: String,
    token: Secret,
    gate: Arc<Mutex<()>>,
    /// The directory holding Git, put first on the CLI's `PATH`; `None`
    /// leaves the service's own `PATH`.
    git: Option<PathBuf>,
}

impl ProcessCli {
    /// This CLI, finding Git in `directory` first: `reviews claim` runs
    /// Git to verify a candidate, and a service's `PATH` names none.
    pub fn with_git(mut self, directory: &Path) -> Self {
        self.git = Some(directory.to_owned());
        self
    }

    /// The `PATH` with the Git directory first, when one is named.
    fn path(&self) -> Option<std::ffi::OsString> {
        let rest = std::env::var_os("PATH").unwrap_or_default();
        let first = std::iter::once(self.git.clone()?);
        std::env::join_paths(first.chain(std::env::split_paths(&rest))).ok()
    }

    /// The arguments every call starts with: JSON output, the launch's
    /// session, the protected state and the written binding.
    fn global(&self, session: &str) -> Vec<String> {
        let state = format!("--state-dir={}", self.state.display());
        let binding = format!("--repo-config={}", self.binding.display());
        let session = format!("--session={session}");
        vec!["--json".to_owned(), session, state, binding]
    }

    /// The command for `args` in `session`, with a cleared environment
    /// holding only the kept variables and the credential.
    pub(super) fn command(&self, session: &str, args: &[String]) -> Command {
        let mut command = Command::new(&self.program);
        command.args(self.global(session)).args(args).env_clear();
        let kept = KEPT.iter().filter_map(|k| Some((*k, std::env::var_os(k)?)));
        command.envs(kept);
        command.env(TOKEN, &self.token.0).env(ORIGIN, &self.origin);
        if let Some(path) = self.path() {
            command.env("PATH", path);
        }
        no_window(&mut command);
        command
    }

    /// Waits for every other run through the same gate to end, for as long
    /// as `limit` allows, and asks `limit` once more when it is this run's
    /// turn: a stop may come during that wait.
    fn turn(&self, limit: &Limit) -> Result<MutexGuard<'_, ()>> {
        if limit.is_none() {
            return Ok(self.gate.lock().unwrap_or_else(PoisonError::into_inner));
        }
        loop {
            let turn = match self.gate.try_lock() {
                Ok(turn) => Some(turn),
                Err(TryLockError::Poisoned(turn)) => Some(turn.into_inner()),
                Err(TryLockError::WouldBlock) => None,
            };
            limit.begin()?;
            if let Some(turn) = turn {
                return Ok(turn);
            }
            std::thread::sleep(LOOK);
        }
    }

    /// Whether this CLI and `other` wait for each other's runs.
    #[cfg(test)]
    pub(super) fn shares_gate_with(&self, other: &ProcessCli) -> bool {
        Arc::ptr_eq(&self.gate, &other.gate)
    }

    /// Keeps every run of this CLI waiting until the guard is dropped.
    #[cfg(test)]
    pub(super) fn hold_gate(&self) -> std::sync::MutexGuard<'_, ()> {
        self.gate.lock().unwrap()
    }
}

impl Cli for ProcessCli {
    /// Runs the CLI to its end; `input` is written whole, then standard
    /// input is closed. It waits first for any other run through the same
    /// gate to end, so the loop and a launch's own call never change one
    /// session's saved state at once.
    fn run(&self, session: &str, args: &[String], input: &[u8]) -> Result<CliOutput> {
        self.run_within(&Interrupt::default().at_once(), session, args, input)
    }

    /// A run that is over its limit is ended together with the Git it
    /// started.
    fn run_within(
        &self,
        limit: &Limit,
        session: &str,
        args: &[String],
        input: &[u8],
    ) -> Result<CliOutput> {
        let _one_at_a_time = self.turn(limit)?;
        let output = limit.output(&mut self.command(session, args), input)?;
        Ok(CliOutput {
            code: output.status.code(),
            stdout: output.stdout,
            stderr: output.stderr,
        })
    }
}

/// A CLI child gets no console window of its own.
#[cfg(windows)]
fn no_window(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn no_window(_command: &mut Command) {}
