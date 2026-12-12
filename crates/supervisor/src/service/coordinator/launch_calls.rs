//! The coordinator calls a launch makes through the host (step 8c).
//!
//! No launch holds a coordinator token. This module defines what a launch
//! may ask ([`Request`]); the forward that carries it to the supervisor
//! ([`Forward`]), whose launch and role are the forwarding runner's own
//! records, never the launch's word; and the answer. The supervisor
//! answers through an [`Answerer`]: with a coordinator, the
//! [`Judge`], which answers only for a launch its loop holds in that role
//! ([`LiveLaunches`]) and makes the call with that role's credential in the
//! launch's own coordinator session. A Windows supervisor in probe mode
//! answers through the probe round's answerer instead
//! (`host_runtime::windows::probe_round::calls`), which calls no
//! coordinator. Both refuse in the order [`gate`] fixes.
//!
//! The wire protocol, one JSON object per line:
//!
//! - A launch's request ([`Request`]): `{"op":"task"}`,
//!   `{"op":"checkpoint","summary":"<text>"}` with a summary of 1 to
//!   [`MAX_SUMMARY`] bytes, or `{"op":"submit","submission":{...}}` with
//!   the launch's account of its work ([`submit`]). Any other operation or
//!   field is refused.
//! - The runner's forward ([`Forward`]):
//!   `{"launch":"<launch id>","role":"implementer"|"reviewer","request":<request>}`.
//! - The answer ([`Answer`]): `{"ok":true,"data":<value>}` with the
//!   service's data, or `{"ok":false,"error":"<code>","message":"<text>"}`
//!   with a [`Refusal`]'s code and fixed text. An answer never carries a
//!   token, a session proof or a path.
//!
//! A line longer than [`MAX_LINE`] bytes is refused unread. A call whose
//! answering panics is answered `coordinator_unavailable` ([`respond`]).
use super::{Api, Cli, CliOutput, LOST_EXIT, MAX_SUMMARY, attempt_args};
use crate::run_loop::lease::Lease;
use crate::service::pipe_policy::checked_sid;
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use submit::Submitter;
pub use submit::{Candidates, Published, candidate_ref};

/// The launch-calls pipe's name below `\\.\pipe\` unless configured
/// otherwise.
pub const DEFAULT_PIPE: &str = "agentc-supervisor-launch-calls";
/// The longest line, request or forward, that is read: room for a
/// summary of [`MAX_SUMMARY`] bytes with every byte escaped.
pub const MAX_LINE: usize = 64 * 1024;
/// The longest service error code an answer passes on.
const MAX_CODE: usize = 64;

/// Which side of a review a launch works on, as the protocol spells it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    /// `implementer`: may read its task and checkpoint its attempt.
    Implementer,
    /// `reviewer`: may only read its task.
    Reviewer,
}

/// What a launch asks of the coordinator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// The detail of the launch's own task.
    Task {},
    /// A checkpoint of the launch's own attempt saying `summary`;
    /// implementer launches only.
    Checkpoint { summary: String },
    /// The submission of the launch's own attempt, for the candidate it
    /// published: `submission` holds its summary, acceptance evidence and
    /// handoff. Implementer launches only.
    Submit { submission: Map<String, Value> },
}

impl Request {
    /// The request a launch's line holds, or [`Refusal::BadRequest`].
    pub fn parse(line: &[u8]) -> Result<Self, Refusal> {
        parse_line(line)
    }

    /// The operation's name, for the log.
    pub fn op(&self) -> &'static str {
        match self {
            Self::Task {} => "task",
            Self::Checkpoint { .. } => "checkpoint",
            Self::Submit { .. } => "submit",
        }
    }

    /// Whether the request changes something, which a reviewer may not.
    pub fn changes(&self) -> bool {
        !matches!(self, Self::Task {})
    }
}

/// A launch's request as its runner passes it on: the launch and its role
/// must come from the runner's own records.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Forward {
    /// The launch's id, which is its coordinator session's id.
    pub launch: String,
    /// The role of the launch, which must be the forwarding runner's.
    pub role: Role,
    /// What the launch asked, as it wrote it.
    pub request: Request,
}

impl Forward {
    /// The forward a runner's line holds, or [`Refusal::BadRequest`].
    pub fn parse(line: &[u8]) -> Result<Self, Refusal> {
        parse_line(line)
    }
}

/// `line` as a `T`, refused when it is too long or does not parse.
fn parse_line<T: serde::de::DeserializeOwned>(line: &[u8]) -> Result<T, Refusal> {
    if line.len() > MAX_LINE {
        return Err(Refusal::BadRequest);
    }
    serde_json::from_slice(line).map_err(|_| Refusal::BadRequest)
}

/// Why a call is refused. Each has a fixed code and text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// The line is too long, is not JSON, or names an unknown operation or
    /// field, or a summary that is empty or too long.
    BadRequest,
    /// The supervisor holds no attempt for the launch.
    NotHeld,
    /// The role named is not the launch's, or not the caller's.
    WrongRole,
    /// A reviewer launch asked to change something.
    ReadOnly,
    /// The host holds no coordinator credential for the role.
    NoCredential,
    /// The coordinator refused the call.
    CoordinatorRefused,
    /// The coordinator could not be asked, or its answer not read.
    CoordinatorUnavailable,
    /// The host can read no candidate the launch published: it has no
    /// clone, or its ref on the remote is missing, unreadable or not
    /// built on the clone's commit.
    NoCandidate,
}

impl Refusal {
    /// The code an answer carries.
    pub fn code(self) -> &'static str {
        match self {
            Self::BadRequest => "bad_request",
            Self::NotHeld => "not_held",
            Self::WrongRole => "wrong_role",
            Self::ReadOnly => "read_only",
            Self::NoCredential => "no_credential",
            Self::CoordinatorRefused => "coordinator_refused",
            Self::CoordinatorUnavailable => "coordinator_unavailable",
            Self::NoCandidate => "no_candidate",
        }
    }

    /// The fixed text an answer carries.
    fn message(self) -> &'static str {
        match self {
            Self::BadRequest => "the request is not one the host answers",
            Self::NotHeld => "the host holds no attempt for this launch",
            Self::WrongRole => "the launch does not work in that role",
            Self::ReadOnly => "a reviewer launch may only read",
            Self::NoCredential => "the host holds no coordinator credential for this role",
            Self::CoordinatorRefused => "the coordinator refused the call",
            Self::CoordinatorUnavailable => "the coordinator could not be asked",
            Self::NoCandidate => "the host found no candidate this launch published on its base",
        }
    }
}

/// The answer to one call.
#[derive(Debug, Clone, PartialEq)]
pub enum Answer {
    /// The service's data.
    Data(Value),
    /// A refusal, with the text sent along.
    Refused { error: Refusal, message: String },
}

impl Answer {
    /// A refusal with `error`'s fixed text.
    pub fn refused(error: Refusal) -> Self {
        let message = error.message().to_owned();
        Self::Refused { error, message }
    }

    /// The answer as it goes on the wire, without its newline.
    pub fn to_json(&self) -> Value {
        match self {
            Self::Data(data) => json!({"ok": true, "data": data}),
            Self::Refused { error, message } => {
                json!({"ok": false, "error": error.code(), "message": message})
            }
        }
    }

    /// The refusal, if this is one.
    pub fn refusal(&self) -> Option<Refusal> {
        match self {
            Self::Data(_) => None,
            Self::Refused { error, .. } => Some(*error),
        }
    }
}

/// What the supervisor's loop holds for one live launch.
#[derive(Debug, Clone, PartialEq)]
pub struct LiveLaunch {
    /// The side of a review the launch works on.
    pub role: Role,
    /// The coordinator task the launch works on.
    pub task: String,
    /// The launch's own coordinator session.
    pub session: String,
    /// The launch's attempt, as its last claim or renewal described it.
    pub lease: Lease,
    /// The commit the launch's clone was made at; `None` for a launch
    /// with no clone, which can submit nothing.
    pub base: Option<String>,
}

/// The launches a supervisor's loop holds attempts for now.
pub trait LiveLaunches: Send + Sync {
    /// What the loop holds for `launch`; `None` for a launch it does not
    /// hold, including one whose release has begun.
    fn live(&self, launch: &str) -> Option<LiveLaunch>;
}

/// The loop's record of its live launches, by launch id.
#[derive(Debug, Default)]
pub struct Live {
    launches: Mutex<BTreeMap<String, LiveLaunch>>,
}

impl Live {
    /// Records `live` for `launch`, replacing what was held for it.
    pub fn hold(&self, launch: &str, live: LiveLaunch) {
        self.lock().insert(launch.to_owned(), live);
    }

    /// Forgets `launch`, so its calls are refused from now on.
    pub fn forget(&self, launch: &str) {
        self.lock().remove(launch);
    }

    /// The record, even if a thread panicked while holding it: each change
    /// to it is a single insert or remove.
    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, LiveLaunch>> {
        self.launches.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl LiveLaunches for Live {
    fn live(&self, launch: &str) -> Option<LiveLaunch> {
        self.lock().get(launch).cloned()
    }
}

/// Answers forwarded calls. The [`Judge`] answers from the coordinator; a
/// host without one supplies its own.
pub trait Answerer: Send + Sync {
    /// The answer to `forward`, whose caller's role is already checked.
    fn answer(&self, forward: &Forward) -> Answer;
}

/// One role's way to the coordinator: reads and the CLI.
pub struct RoleAccess {
    api: Arc<dyn Api>,
    cli: Box<dyn Cli + Send + Sync>,
}

impl RoleAccess {
    /// Reads through `api` and changes through `cli`, both with the role's
    /// credential.
    pub fn new(api: Arc<dyn Api>, cli: Box<dyn Cli + Send + Sync>) -> Self {
        Self { api, cli }
    }
}

/// Answers each call from a launch the loop holds, with its role's
/// credential, in its own session.
pub struct Judge {
    project: String,
    live: Arc<dyn LiveLaunches>,
    implementer: Option<RoleAccess>,
    reviewer: Option<RoleAccess>,
    /// How published candidates are read, and the workstation the
    /// launches' sessions are connected from; without them no submission
    /// is recorded.
    candidates: Option<(Arc<dyn Candidates>, String)>,
}

impl Judge {
    /// A judge of calls from `live`'s launches in `project`, holding no
    /// credential yet: every call is refused until a role gets one.
    pub fn new(project: &str, live: Arc<dyn LiveLaunches>) -> Self {
        Self {
            project: project.to_owned(),
            live,
            implementer: None,
            reviewer: None,
            candidates: None,
        }
    }

    /// This judge, recording submissions of candidates read through
    /// `candidates`, for sessions connected from `workstation`.
    pub fn with_candidates(mut self, candidates: Arc<dyn Candidates>, workstation: &str) -> Self {
        self.candidates = Some((candidates, workstation.to_owned()));
        self
    }

    /// Records the submission of `launch`, which `live` describes, for
    /// the candidate the remote holds at the launch's own ref.
    fn submit(
        &self,
        access: &RoleAccess,
        (launch, live): (&str, &LiveLaunch),
        submission: &Map<String, Value>,
    ) -> Answer {
        let Some(evidence) = submit::evidence(submission) else {
            return Answer::refused(Refusal::BadRequest);
        };
        let (Some(base), Some((candidates, workstation))) = (&live.base, &self.candidates) else {
            return Answer::refused(Refusal::NoCandidate);
        };
        let reference = submit::candidate_ref(&live.task, launch);
        let published = match candidates.published(&reference, base) {
            Ok(published) => published,
            Err(error) => {
                eprintln!("agentc-supervisor launch calls: read {reference}: {error:#}");
                return Answer::refused(Refusal::NoCandidate);
            }
        };
        let (project, workstation) = (self.project.as_str(), workstation.as_str());
        let submitter = Submitter {
            project,
            workstation,
            access,
            launch,
            live,
        };
        submitter.submit(evidence, (&reference, &published, base))
    }

    /// This judge, making `role`'s calls through `access`.
    pub fn with_role(mut self, role: Role, access: RoleAccess) -> Self {
        match role {
            Role::Implementer => self.implementer = Some(access),
            Role::Reviewer => self.reviewer = Some(access),
        }
        self
    }

    /// `role`'s way to the coordinator, when the host holds its credential.
    fn access(&self, role: Role) -> Option<&RoleAccess> {
        match role {
            Role::Implementer => self.implementer.as_ref(),
            Role::Reviewer => self.reviewer.as_ref(),
        }
    }

    /// The detail of `live`'s task, read with `access`'s credential.
    fn read_task(&self, access: &RoleAccess, live: &LiveLaunch) -> Answer {
        match access.api.task(&self.project, &live.task) {
            Ok(detail) => Answer::Data(detail),
            Err(error) => {
                eprintln!("agentc-supervisor launch calls: read the task: {error:#}");
                Answer::refused(Refusal::CoordinatorUnavailable)
            }
        }
    }

    /// Saves a checkpoint of `live`'s attempt saying `summary`, in its own
    /// session.
    fn checkpoint(&self, access: &RoleAccess, live: &LiveLaunch, summary: &str) -> Answer {
        if !summary_fits(summary) {
            return Answer::refused(Refusal::BadRequest);
        }
        match run_checkpoint(access, live, summary) {
            Ok(output) if output.succeeded() => data_of(&output.stdout),
            Ok(output) => refused_by_service(&output.failure().code),
            Err(error) => {
                eprintln!("agentc-supervisor launch calls: run the CLI: {error:#}");
                Answer::refused(Refusal::CoordinatorUnavailable)
            }
        }
    }
}

impl Answerer for Judge {
    /// Refuses a launch the loop does not hold, a role that is not the
    /// launch's, a change asked by a reviewer and a role whose credential
    /// is not installed, in that order; otherwise makes the call.
    fn answer(&self, forward: &Forward) -> Answer {
        let live = self.live.live(&forward.launch);
        if let Some(refusal) = gate(live.as_ref().map(|live| live.role), forward) {
            return Answer::refused(refusal);
        }
        let Some(live) = live else {
            return Answer::refused(Refusal::NotHeld);
        };
        let Some(access) = self.access(forward.role) else {
            return Answer::refused(Refusal::NoCredential);
        };
        match &forward.request {
            Request::Task {} => self.read_task(access, &live),
            Request::Checkpoint { summary } => self.checkpoint(access, &live, summary),
            Request::Submit { submission } => {
                self.submit(access, (&forward.launch, &live), submission)
            }
        }
    }
}

/// The refusal `forward` gets before any call is made for it, from a host
/// that holds its launch in the role `held` (`None`: a launch it does not
/// hold): [`Refusal::NotHeld`], then [`Refusal::WrongRole`] for a role that
/// is not the launch's, then [`Refusal::ReadOnly`] for a change a reviewer
/// asks for. `None` when the call may be made. Every answerer applies
/// these in this order, so a refusal means the same whoever answers.
pub fn gate(held: Option<Role>, forward: &Forward) -> Option<Refusal> {
    let Some(role) = held else {
        return Some(Refusal::NotHeld);
    };
    if role != forward.role {
        return Some(Refusal::WrongRole);
    }
    (forward.request.changes() && role == Role::Reviewer).then_some(Refusal::ReadOnly)
}

/// Whether `summary` is a checkpoint summary the host passes on: 1 to
/// [`MAX_SUMMARY`] bytes.
pub fn summary_fits(summary: &str) -> bool {
    !summary.is_empty() && summary.len() <= MAX_SUMMARY
}

/// Runs the CLI's `checkpoint` of `live`'s attempt in its session, and the
/// same command once more when the first run's response is lost. A lost
/// response leaves the mutation unresolved in the session, and the CLI
/// refuses any other write in that session until the identical command
/// completes it.
fn run_checkpoint(access: &RoleAccess, live: &LiveLaunch, summary: &str) -> Result<CliOutput> {
    let args = attempt_args("checkpoint", &live.lease, true);
    let input = json!({"summary": summary}).to_string();
    let run = || access.cli.run(&live.session, &args, input.as_bytes());
    let first = run()?;
    if first.code == Some(LOST_EXIT) {
        return run();
    }
    Ok(first)
}

/// The `data` of the CLI's JSON output, or a refusal when it printed no
/// JSON object holding `data`. It reads with `get_mut`, never by index:
/// indexing a value that is not an object to change it panics.
fn data_of(stdout: &[u8]) -> Answer {
    let body = serde_json::from_slice::<Value>(stdout);
    let data = body
        .ok()
        .and_then(|mut body| body.get_mut("data").map(Value::take));
    match data {
        Some(data) => Answer::Data(data),
        None => Answer::refused(Refusal::CoordinatorUnavailable),
    }
}

/// The refusal for a call the service refused with `code`, which is passed
/// on only when it is a plain error code.
fn refused_by_service(code: &str) -> Answer {
    let plain = !code.is_empty()
        && code.len() <= MAX_CODE
        && (code.bytes()).all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
    let error = Refusal::CoordinatorRefused;
    if !plain {
        return Answer::refused(error);
    }
    let message = format!("{} ({code})", error.message());
    Answer::Refused { error, message }
}

/// The runner accounts the launch-calls pipe serves, each with the role of
/// the launches it runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Callers {
    implementer: String,
    reviewer: Option<String>,
}

impl Callers {
    /// The implementer runner's account and, when there is one, the
    /// reviewer runner's, as SID text; the two must differ.
    pub fn new(implementer: &str, reviewer: Option<&str>) -> Result<Self> {
        let implementer = checked_sid(implementer)?.to_owned();
        let reviewer = reviewer.map(checked_sid).transpose()?.map(str::to_owned);
        let same = (reviewer.as_ref()).is_some_and(|r| r.eq_ignore_ascii_case(&implementer));
        ensure!(
            !same,
            "the reviewer runner's account is the implementer runner's"
        );
        Ok(Self {
            implementer,
            reviewer,
        })
    }

    /// Every account served, the implementer runner's first.
    pub fn accounts(&self) -> Vec<&str> {
        let reviewer = self.reviewer.as_deref();
        std::iter::once(self.implementer.as_str())
            .chain(reviewer)
            .collect()
    }

    /// The role of the launches `account` runs; `None` for any other
    /// account.
    pub fn role_of(&self, account: &str) -> Option<Role> {
        if self.implementer.eq_ignore_ascii_case(account) {
            return Some(Role::Implementer);
        }
        let reviewer = self.reviewer.as_deref();
        reviewer
            .filter(|r| r.eq_ignore_ascii_case(account))
            .map(|_| Role::Reviewer)
    }
}

/// The answer to one forwarded line from a runner whose launches have the
/// role `caller` (`None`: an account that runs no launches). A forward
/// naming another role is refused before `answerer` sees it, so a runner
/// can speak only for its own role's launches; a panic in `answerer` is
/// answered [`Refusal::CoordinatorUnavailable`]. Each answer is logged as
/// one JSON line, without the request's text.
pub fn respond(answerer: &dyn Answerer, caller: Option<Role>, line: &[u8]) -> Answer {
    let forward = match Forward::parse(line) {
        Ok(forward) => forward,
        Err(refusal) => return logged(None, Answer::refused(refusal)),
    };
    let answer = if caller == Some(forward.role) {
        answered(answerer, &forward)
    } else {
        Answer::refused(Refusal::WrongRole)
    };
    logged(Some(&forward), answer)
}

/// `answerer`'s answer to `forward`, or [`Refusal::CoordinatorUnavailable`]
/// when answering panics. The pipe's one serving thread runs every answer,
/// so a panic that unwound it would end the pipe for every launch until
/// the service restarted. The panic's text never reaches the answer.
fn answered(answerer: &dyn Answerer, forward: &Forward) -> Answer {
    // Unwind safety: the service's answerer is the judge
    // (`supervisor_service::judge`), whose locks are the record of live
    // launches (`Live::lock`), each of whose changes is a single insert or
    // remove, and the CLI's one-at-a-time gate (`ProcessCli::run`), which
    // guards no data; both recover from poisoning, so no half-made change
    // outlives a panic. In probe mode it is the probe round's answerer,
    // whose one lock guards its record of held launches, changed the same
    // way and recovered the same way (`ProbeCalls::held`).
    let answering = std::panic::AssertUnwindSafe(|| answerer.answer(forward));
    std::panic::catch_unwind(answering).unwrap_or_else(|_| {
        eprintln!("agentc-supervisor launch calls: answering a call panicked");
        Answer::refused(Refusal::CoordinatorUnavailable)
    })
}

/// `answer`, after logging it with the launch, role and operation of
/// `forward`.
fn logged(forward: Option<&Forward>, answer: Answer) -> Answer {
    let line = json!({
        "launch_call": forward.map(|f| f.launch.as_str()),
        "role": forward.map(|f| f.role),
        "op": forward.map(|f| f.request.op()),
        "ok": answer.refusal().is_none(),
        "error": answer.refusal().map(Refusal::code),
    });
    eprintln!("{line}");
    answer
}

pub mod submit;

#[cfg(test)]
mod tests;
