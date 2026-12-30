//! Work from a coordinator project for the Windows supervisor service
//! (phase 8, step 8a).
//!
//! [`CoordinatorWork`] is the [`Work`] the service's loop takes tasks from
//! when `[windows_supervisor.coordinator]` is enabled. It reads `next` and
//! task details over HTTP ([`Api`]) and claims, renews, checkpoints and
//! releases with the pinned coordinator CLI ([`Cli`]) in a session of the
//! launch's own, as the Linux loop does. The CLI runs as the supervisor's
//! own account: its session proofs and mutation journals stay below the
//! protected directory ([`CoordinatorSettings::directory`]) and its token
//! reaches it only through its environment ([`access`]).
//!
//! The workload is still a fixture: a provider harness driver is step 8d.
//! A fixture never submits, so every launch ends with a checkpoint saying
//! how it exited, then a release, after which the launch's session is
//! closed at the service (step 8c). A launch holds no coordinator token:
//! the calls it makes reach the coordinator through the host
//! ([`launch_calls`]).
use super::authority::{AttemptReader, AttemptView, READ_PATIENCE};
use super::interrupt::{Interrupt, Limit};
use super::stand_in::Ledger;
use super::supervisor::Work;
use crate::run_loop::Launch;
use crate::run_loop::binding::Binding;
use crate::run_loop::lease::Lease;
use crate::run_loop::renewal::{self, AttemptEnded, CliError};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

mod access;
pub mod candidates;
mod lapse;
pub mod launch_calls;
pub mod mirror;
mod pending;
pub mod reviews;
pub use access::{Access, ProcessCli, ServiceApi};

/// The CLI's exit code for an HTTP 409: the attempt is no longer active.
const CONFLICT_EXIT: i32 = 5;
/// How long a claim that is being sent still has after a stop: ending it at
/// once could leave an attempt behind that nobody knows of.
const LATE_CLAIM: Duration = Duration::from_secs(10);
/// How long releasing an attempt and closing its session may take in all
/// after a stop. A task's release that is not done by then is made after the
/// next start, once the request that was cut off is settled ([`pending`]).
const LATE_RELEASE: Duration = Duration::from_secs(15);
/// The harness name the supervisor's launch sessions connect with.
pub const HARNESS: &str = "agentc-supervisor-windows";
/// The longest summary the service accepts.
const MAX_SUMMARY: usize = 8192;

/// The `[windows_supervisor.coordinator]` table. Off unless `enabled`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct CoordinatorSettings {
    /// Whether the supervisor takes its work from the coordinator. While it
    /// is false nothing else here is read.
    pub enabled: bool,
    /// The coordinator's HTTPS origin.
    pub service_url: String,
    /// The one project the supervisor claims from.
    pub project_id: String,
    /// The pinned coordinator CLI.
    pub cli: PathBuf,
    /// The protected directory holding the implementer's
    /// `credentials.toml`, the binding the CLI reads, the CLI's session
    /// state (`state`) and, below `reviewer`, the optional reviewer
    /// credential and its CLI's session state.
    pub directory: PathBuf,
    /// The command every launch runs, as an argument vector. Empty: the
    /// coordinator cannot be enabled.
    pub fixture: Vec<String>,
    /// An existing directory the runner's account can create launch
    /// directories in.
    pub launch_root: PathBuf,
    /// The ledger of what the loop asked of the runner and the coordinator.
    pub ledger: PathBuf,
}

impl Default for CoordinatorSettings {
    fn default() -> Self {
        // Whole literals, as for the stand-in's defaults.
        Self {
            enabled: false,
            service_url: String::new(),
            project_id: String::new(),
            cli: PathBuf::from(r"C:\Program Files\agentc\agent-coordinator.exe"),
            directory: PathBuf::from(r"C:\ProgramData\agentc\supervisor\coordinator"),
            fixture: Vec::new(),
            launch_root: PathBuf::from(r"C:\ProgramData\agentc\runner\fixture-launches"),
            ledger: PathBuf::from(r"C:\ProgramData\agentc\supervisor\ledger.jsonl"),
        }
    }
}

impl CoordinatorSettings {
    /// Refuses an enabled coordinator with no project, an origin that is
    /// not HTTPS, or nothing to run: no fixture command while its
    /// launches do not run the `harness`.
    pub fn validate(&self, harness: bool) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        self.binding().check()?;
        ensure!(
            self.service_url.starts_with("https://"),
            "windows_supervisor.coordinator.service_url must be an https:// origin"
        );
        ensure!(
            harness || !self.fixture.is_empty(),
            "windows_supervisor.coordinator is enabled but names no fixture command"
        );
        Ok(())
    }

    /// The repository binding the CLI is given.
    pub fn binding(&self) -> Binding {
        Binding {
            service_url: self.service_url.clone(),
            project_id: self.project_id.clone(),
            project_name: None,
        }
    }

    /// The implementer's credential file, which the installer puts in place.
    pub fn credentials(&self) -> PathBuf {
        self.directory.join("credentials.toml")
    }

    /// The reviewer's credential file, which the installer puts in place
    /// only when the owner gives one.
    pub fn reviewer_credentials(&self) -> PathBuf {
        self.directory.join("reviewer").join("credentials.toml")
    }

    /// The session state and mutation journals of the CLI run with the
    /// reviewer's credential.
    pub fn reviewer_state(&self) -> PathBuf {
        self.directory.join("reviewer").join("state")
    }

    /// The binding file the service writes for the CLI.
    pub fn binding_file(&self) -> PathBuf {
        self.directory.join("binding.toml")
    }

    /// The CLI's session state and mutation journals.
    pub fn state(&self) -> PathBuf {
        self.directory.join("state")
    }
}

/// The coordinator's read side, which a test replaces.
pub trait Api: Send + Sync {
    /// `next` for the implementer role of `project`, leaving `exclude` out.
    fn next(&self, project: &str, exclude: &[String]) -> Result<Value>;
    /// The detail of `task` in `project`.
    fn task(&self, project: &str, task: &str) -> Result<Value>;
    /// As [`Api::task`], an error when there is no answer within
    /// `patience`. A client that answers at once needs no limit.
    fn task_within(&self, project: &str, task: &str, _patience: Duration) -> Result<Value> {
        self.task(project, task)
    }
    /// `project` as the service lists it: its repository, target branch
    /// and policy revision. A client that reads none says so.
    fn project(&self, _project: &str) -> Result<Value> {
        anyhow::bail!("this client reads no project")
    }
    /// The required-check policy of `project`: its revision and the
    /// repository's canonical key. A client that reads none says so.
    fn workflow_policy(&self, _project: &str) -> Result<Value> {
        anyhow::bail!("this client reads no workflow policy")
    }
}

/// One finished run of the coordinator CLI.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CliOutput {
    /// The exit code; `None` when the process had none.
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

impl CliOutput {
    /// Whether the CLI exited 0.
    fn succeeded(&self) -> bool {
        self.code == Some(0)
    }

    /// The failure this run reports.
    fn failure(&self) -> CliError {
        let stderr = String::from_utf8_lossy(&self.stderr);
        CliError::parse(self.code, &self.stdout, &stderr)
    }
}

/// Runs the coordinator CLI in one of the supervisor's sessions, which a
/// test replaces.
pub trait Cli {
    /// Runs `args` in session `session` with `input` on standard input.
    fn run(&self, session: &str, args: &[String], input: &[u8]) -> Result<CliOutput>;

    /// Runs `args` as [`Cli::run`] does, or fails without running them when
    /// `limit` lets nothing begin. A CLI that runs programs also ends them
    /// once `limit` is over, and one whose runs wait for one another asks
    /// after that wait.
    fn run_within(
        &self,
        limit: &Limit,
        session: &str,
        args: &[String],
        input: &[u8],
    ) -> Result<CliOutput> {
        limit.begin()?;
        self.run(session, args, input)
    }
}

/// Work from one coordinator project.
pub struct CoordinatorWork<A: Api, C: Cli> {
    project: String,
    api: Arc<A>,
    cli: C,
    ledger: Ledger,
    /// The workstation each launch's session is connected from; `None`
    /// leaves it to the CLI.
    workstation: Option<String>,
    /// Refuses a claim once the service was asked to end.
    interrupt: Interrupt,
}

impl<A: Api, C: Cli> CoordinatorWork<A, C> {
    /// Work from `project`, read through `api`, changed through `cli`, with
    /// what it does appended to `ledger`.
    pub fn new(project: &str, api: Arc<A>, cli: C, ledger: Ledger) -> Self {
        Self {
            project: project.to_owned(),
            api,
            cli,
            ledger,
            workstation: None,
            interrupt: Interrupt::default(),
        }
    }

    /// This work, claiming nothing once `interrupt` says to stop.
    pub fn interrupted_by(mut self, interrupt: Interrupt) -> Self {
        self.interrupt = interrupt;
        self
    }

    /// This work, connecting each launch's session from `workstation`:
    /// the name its clone is then registered on.
    pub fn connecting_from(mut self, workstation: &str) -> Self {
        self.workstation = Some(workstation.to_owned());
        self
    }

    /// Runs `args` within `limit` in `launch`'s session and parses its
    /// JSON, failing with the CLI's own error when it did not succeed.
    fn call(&self, limit: &Limit, launch: &Launch, args: &[String], input: &[u8]) -> Result<Value> {
        let output = (self.cli).run_within(limit, &session(launch), args, input)?;
        reply(&args[0], &output)
    }

    /// Appends `event` about `launch`'s attempt to the ledger, and names it
    /// in the service log (standard error) too, so the log alone shows each
    /// claim, renewal, checkpoint and release.
    fn record(&self, event: &str, launch: &Launch, lease: &Lease, extra: Value) -> Result<()> {
        let mut fields = json!({"task": launch.suggestion.task,
                                "session": session(launch),
                                "attempt": lease.attempt, "generation": lease.generation});
        if let (Some(fields), Value::Object(extra)) = (fields.as_object_mut(), extra) {
            fields.extend(extra);
        }
        eprintln!("{}", log_line(event, &fields));
        self.ledger.append(event, fields)
    }

    /// Saves a checkpoint holding `summary`. A refusal is recorded, not
    /// returned: the release that follows must still be attempted.
    fn checkpoint(
        &self,
        limit: &Limit,
        launch: &Launch,
        lease: &Lease,
        summary: &str,
    ) -> Result<()> {
        let input = json!({"summary": bounded(summary),
                           "current_action": "Releasing after the fixture launch ended."});
        let args = attempt_args("checkpoint", lease, true);
        let input = serde_json::to_vec(&input)?;
        let saved = (self.change(limit, launch, lease, &args, &input))
            .and_then(|output| reply(&args[0], &output));
        let ok = json!({"ok": saved.is_ok()});
        if let Err(error) = &saved {
            eprintln!("agentc-supervisor windows-service: checkpoint: {error:#}");
        }
        self.record("checkpoint", launch, lease, ok)
    }

    /// Reads `lease`'s attempt from `launch`'s task once.
    fn read_state(&self, launch: &Launch, lease: &Lease) -> Option<String> {
        let task = &launch.suggestion.task;
        let detail = self.api.task(&self.project, task).ok()?;
        renewal::attempt_state(&detail, &lease.attempt)
    }
}

impl<A: Api, C: Cli> Work for CoordinatorWork<A, C> {
    /// Recorded in the coordinator ledger; a ledger that cannot be written
    /// is reported, not fatal.
    fn note(&mut self, event: &str, fields: Value) {
        if let Err(error) = self.ledger.append(event, fields) {
            eprintln!("agentc-supervisor run: ledger: {error:#}");
        }
    }

    fn project(&self) -> &str {
        &self.project
    }

    /// The coordinator decides what may be claimed; nothing here holds
    /// claims back.
    fn available(&self, _now_ms: i64) -> Result<()> {
        Ok(())
    }

    fn next(&mut self, exclude: &[String]) -> Result<Value> {
        self.api.next(&self.project, exclude)
    }

    /// Connects `launch`'s session, then claims the suggested task at the
    /// suggested revision. A stop ends the connecting, which may take a
    /// while, and no claim is sent after it; one that is being sent has
    /// [`LATE_CLAIM`] left.
    fn claim(&mut self, launch: &Launch) -> Result<Lease> {
        self.call(&self.interrupt.at_once(), launch, &self.connect_args(), b"")?;
        let claiming = self.interrupt.letting_end(LATE_CLAIM);
        let lease = Lease::parse(&self.call(&claiming, launch, &claim_args(launch), b"")?)?;
        self.record("claim", launch, &lease, json!({}))?;
        Ok(lease)
    }

    /// Renews through the CLI. A refusal that ends the attempt for good
    /// fails with an [`AttemptEnded`] carrying the attempt's state.
    fn renew(&mut self, launch: &Launch, lease: &Lease) -> Result<Lease> {
        let args = attempt_args("renew", lease, false);
        let output = self.cli.run(&session(launch), &args, b"")?;
        if output.succeeded() {
            let renewed = Lease::parse(&serde_json::from_slice(&output.stdout)?)?;
            self.record("renew", launch, &renewed, json!({}))?;
            return Ok(renewed);
        }
        let failure = output.failure();
        ensure!(failure.ends_attempt(), "renew failed: {failure}");
        let state = self.attempt_state(launch, lease);
        Err(AttemptEnded {
            code: failure.code,
            state,
        }
        .into())
    }

    /// Reads the attempt's state, once more if the first read fails.
    fn attempt_state(&mut self, launch: &Launch, lease: &Lease) -> Option<String> {
        renewal::retry_once(|| self.read_state(launch, lease))
    }

    /// Checkpoints, then releases with the handoff on standard input; a 409
    /// means the attempt had already ended; one whose lease ran out is
    /// recovered and released ([`lapse`]). Once the release is recorded the
    /// launch's session is closed; a release that failed keeps its session
    /// for the next try. After a stop all of it has [`LATE_RELEASE`], and a
    /// lapsed attempt, whose recovery is a claim, is left to the next start.
    fn release(&mut self, launch: &Launch, lease: &Lease, summary: &str) -> Result<()> {
        let limit = self.interrupt.closing(LATE_RELEASE);
        self.checkpoint(&limit, launch, lease, summary)?;
        let args = attempt_args("release", lease, true);
        let input = serde_json::to_vec(&json!({"summary": bounded(summary)}))?;
        let output = self.change(&limit, launch, lease, &args, &input)?;
        let ended = output.code == Some(CONFLICT_EXIT) || closed(&output);
        ensure!(
            output.succeeded() || ended,
            "release failed: {}",
            output.failure()
        );
        let lapsed = ended && output.failure().code == lapse::LAPSED;
        if lapsed {
            (self.interrupt.check()).context("leave the lapsed attempt to the next start")?;
        }
        if lapsed {
            self.settle_lapse(&limit, launch, lease, summary)?;
        }
        let fields = json!({"summary": summary, "ended": ended});
        self.record("release", launch, lease, fields)?;
        self.close_session(&limit, launch, lease);
        Ok(())
    }
}

impl<A: Api, C: Cli> CoordinatorWork<A, C> {
    /// `connect` of a launch's session. Connecting again gives the CLI the
    /// project's present policy.
    fn connect_args(&self) -> Vec<String> {
        let mut connect = vec!["connect".to_owned(), format!("--harness={HARNESS}")];
        let workstation = self.workstation.as_ref();
        connect.extend(workstation.map(|name| format!("--workstation={name}")));
        connect
    }

    /// Closes `launch`'s coordinator session at the service, so its proof
    /// is refused from now on. What came of it is recorded and logged,
    /// never returned: the release stands either way.
    fn close_session(&self, limit: &Limit, launch: &Launch, lease: &Lease) {
        let close = self.run_close(limit, launch);
        if let Close::Failed(detail) = &close {
            eprintln!("agentc-supervisor windows-service: session close: {detail}");
        }
        let fields = json!({"ok": close.ok(), "close": close.name()});
        if let Err(error) = self.record("session_close", launch, lease, fields) {
            eprintln!("agentc-supervisor windows-service: record the session close: {error:#}");
        }
    }

    /// Runs `session close` in `launch`'s session, and runs it once more
    /// when the first run's response is lost: the CLI sends a repeated
    /// close to the service as well.
    fn run_close(&self, limit: &Limit, launch: &Launch) -> Close {
        let args = ["session".to_owned(), "close".to_owned(), "--yes".to_owned()];
        let run = || (self.cli).run_within(limit, &session(launch), &args, b"");
        let first = run();
        if (first.as_ref()).is_ok_and(|output| output.code == Some(LOST_EXIT)) {
            return Close::of(run());
        }
        Close::of(first)
    }
}

/// The JSON `output` of the CLI command called `name`, or the CLI's own
/// error when it did not succeed.
fn reply(name: &str, output: &CliOutput) -> Result<Value> {
    ensure!(output.succeeded(), "{name} failed: {}", output.failure());
    serde_json::from_slice(&output.stdout).context("the CLI printed no JSON")
}

/// The CLI's exit code for a local failure, such as a session with no
/// saved state.
const LOCAL_EXIT: i32 = 2;
/// The CLI's exit code for a transport failure, whose response may have
/// been lost.
const LOST_EXIT: i32 = 7;
/// What `session close` reports for a session with no saved state.
const SESSION_MISSING: &str = "local_session_missing";

/// The CLI's exit code for a session the service does not accept.
const SESSION_EXIT: i32 = 3;

/// Whether the CLI refused because `session close` had closed the session.
/// Only a release that was made is followed by that, so there is nothing
/// left to release: the service ended before it could note so.
fn closed(output: &CliOutput) -> bool {
    output.code == Some(SESSION_EXIT) && output.failure().code == "session_closed"
}

/// What closing a launch's session came to.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Close {
    /// The service closed it.
    Closed,
    /// The CLI holds no saved state for it: nothing to close.
    NoSession,
    /// It could not be closed: the CLI's exit and error code, or that the
    /// CLI could not be run. Never the CLI's message.
    Failed(String),
}

impl Close {
    /// The outcome of one run of `session close`.
    fn of(run: Result<CliOutput>) -> Self {
        let Ok(output) = run else {
            return Self::Failed("the CLI could not be run".to_owned());
        };
        if output.succeeded() {
            return Self::Closed;
        }
        let failure = output.failure();
        if failure.exit == Some(LOCAL_EXIT) && failure.code == SESSION_MISSING {
            return Self::NoSession;
        }
        let exit = failure
            .exit
            .map_or("none".to_owned(), |code| code.to_string());
        Self::Failed(format!("exit {exit}, error code {:?}", failure.code))
    }

    /// Whether the session is closed or never existed.
    fn ok(&self) -> bool {
        !matches!(self, Self::Failed(_))
    }

    /// The outcome as the ledger names it.
    fn name(&self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::NoSession => "nothing_to_close",
            Self::Failed(_) => "failed",
        }
    }
}

/// Reads attempts for the authority pipe from one coordinator project.
pub struct Reader<A: Api> {
    project: String,
    api: Arc<A>,
}

impl<A: Api> Reader<A> {
    /// A reader of `project`'s attempts through `api`.
    pub fn new(project: &str, api: Arc<A>) -> Self {
        Self {
            project: project.to_owned(),
            api,
        }
    }
}

impl<A: Api> AttemptReader for Reader<A> {
    /// The attempt as `task`'s detail describes it now; an unreadable
    /// detail is an error, so authority fails closed.
    fn read(&self, task: &str, attempt: &str) -> Result<Option<AttemptView>> {
        let detail = (self.api).task_within(&self.project, task, READ_PATIENCE)?;
        Ok(view(&detail, attempt))
    }
}

/// `attempt` in a task detail's `attempts` history.
fn view(detail: &Value, attempt: &str) -> Option<AttemptView> {
    let attempts = detail["attempts"].as_array()?;
    let found = attempts.iter().find(|a| a["id"] == attempt)?;
    Some(AttemptView {
        state: found["state"].as_str()?.to_owned(),
        generation: found["generation"].as_u64()?,
    })
}

/// The session a launch's coordinator calls run in: one of its own.
fn session(launch: &Launch) -> String {
    launch.session_id.to_string()
}

/// `claim` for the launch's suggested task and revision.
fn claim_args(launch: &Launch) -> Vec<String> {
    let suggestion = &launch.suggestion;
    vec![
        "claim".to_owned(),
        format!("--task={}", suggestion.task),
        format!("--revision={}", suggestion.revision),
    ]
}

/// `command` on `lease`'s attempt, reading its body from standard input
/// when `input` is set.
fn attempt_args(command: &str, lease: &Lease, input: bool) -> Vec<String> {
    let mut args = vec![
        command.to_owned(),
        format!("--attempt={}", lease.attempt),
        format!("--generation={}", lease.generation),
    ];
    if input {
        args.push("--input=-".to_owned());
    }
    args
}

/// `summary` cut to what the service accepts, on a character boundary.
fn bounded(summary: &str) -> String {
    let mut end = summary.len().min(MAX_SUMMARY);
    while !summary.is_char_boundary(end) {
        end -= 1;
    }
    summary[..end].to_owned()
}

/// The fields of a ledger event the service log names, in this order. The
/// release's summary is left out: it is in the ledger and the coordinator.
const LOGGED: [&str; 7] = [
    "task",
    "session",
    "attempt",
    "generation",
    "ok",
    "ended",
    "close",
];

/// The service-log line for ledger `event` with `fields`, such as
/// `agentc-supervisor coordinator: renew task=T session=S attempt=A generation=2`.
fn log_line(event: &str, fields: &Value) -> String {
    let mut line = format!("agentc-supervisor coordinator: {event}");
    for name in LOGGED {
        match &fields[name] {
            Value::Null => {}
            Value::String(text) => line.push_str(&format!(" {name}={text}")),
            other => line.push_str(&format!(" {name}={other}")),
        }
    }
    line
}

#[cfg(test)]
mod loop_tests;
#[cfg(test)]
mod tests;
