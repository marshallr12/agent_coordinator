//! The runner: one launcher process driven by typed requests, one JSON
//! object per line on standard input, each answered by one line on standard
//! output. A request names an operation and its typed arguments; none of
//! them is a command line for a shell. The runner offers no way to start a
//! process outside the boundary.
//!
//! Every launch is journaled before it starts ([`super::journal`]). When the
//! runner's input ends, the runner exits, its job handles close and Windows
//! ends every launch it held.
use super::broker::{Role, checked_digests, credential_digest};
use super::candidate::{self, Candidate, CandidateSpec, Tuning};
use super::candidate_pipe::{self, Server};
use super::clones::{Clones, Going};
use super::desktop::StationNotOurs;
use super::egress_admission::{Admissions, BrokerRoute, EgressRoute};
use super::journal::{CandidateRecord, Entry, Journal, Stage};
use super::launch_clone::{At, CLONE_DIR};
use super::launch_coordinator_pipe::{self as coordinator_pipe, Caller, Route};
use super::launcher::{LaunchSpec, Launcher, Prepared, Seen, Staged, job_owner};
use super::process::Command;
use super::provider_credential::Store;
use super::reader::{Missing, Part, PathRefused, validated_read, validated_read_some};
use super::recovery;
use super::text::wide;
use super::tree_state;
use super::wfp::guard::{Guard, PolicyNotInPlace};
use crate::candidate::capability::Runner as Readiness;
use crate::host_runtime::Recovery;
use crate::service::drain::Fleet;
use crate::service::lifecycle::{Kind, Refused};
use crate::service::pipe_policy::pipe_path;
use crate::service::settings::Serves;
use crate::service::startup::{Judged, Ledger, Verdict};
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use windows_sys::Win32::Security::Isolation::DeleteAppContainerProfile;

/// The name a launch role has in settings and messages.
fn role_name(role: Role) -> &'static str {
    match role {
        Role::Implementer => "implementer",
        Role::Reviewer => "reviewer",
    }
}

/// The variables that carry a coordinator credential, which no launch's
/// environment may name in any case.
const CREDENTIAL_VARIABLES: [&str; 3] = [
    "AGENT_COORDINATOR_TOKEN",
    "AGENT_COORDINATOR_MCP_TOKEN",
    "AGENT_COORDINATOR_MCP_SESSION_PROOF",
];

/// Refuses to start `launch` with an `environment` that names a variable
/// of [`CREDENTIAL_VARIABLES`], compared without regard to case as Windows
/// compares them, or holds a value whose digest ([`credential_digest`]) is
/// one of `known_digests`. The refusal names the variable, never its value.
fn refuse_credentials(
    launch: &str,
    environment: &BTreeMap<String, String>,
    known_digests: &[String],
) -> Result<()> {
    for (name, value) in environment {
        ensure!(
            !names_credential(name),
            "launch {launch} is not started: its environment names {name}, a coordinator \
             credential variable"
        );
        ensure!(
            !known_digests.contains(&credential_digest(value)),
            "launch {launch} is not started: its environment's {name} holds a coordinator \
             credential"
        );
    }
    Ok(())
}

/// Whether `name` is one of [`CREDENTIAL_VARIABLES`], compared without
/// regard to case as Windows compares variable names.
fn names_credential(name: &str) -> bool {
    (CREDENTIAL_VARIABLES.iter()).any(|v| v.eq_ignore_ascii_case(name))
}

/// The caller of `launch`'s coordinator pipe when the launch asks for one
/// (`wanted`), with its journaled `role`; a launch without a role is
/// refused one.
fn coordinator_caller(launch: &str, wanted: bool, role: Option<Role>) -> Result<Option<Caller>> {
    if !wanted {
        return Ok(None);
    }
    let role = role.with_context(|| {
        format!("launch {launch} asks for a coordinator pipe and has no role; it is not prepared")
    })?;
    Ok(Some(Caller::new(launch, role)))
}

/// One request to the runner.
#[derive(Debug, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
    /// Who the runner is: its account and the owner identity of its jobs.
    Identity,
    /// Create a launch's profile, directories and desktop.
    Prepare {
        launch: String,
        spec: LaunchSpec,
        #[serde(default)]
        source: Option<String>,
        #[serde(default)]
        attempt: Option<String>,
        #[serde(default)]
        generation: Option<u64>,
        /// The side of the review the launch works on, journaled with it.
        #[serde(default)]
        role: Option<Role>,
        /// The coordinator task the launch works on, journaled with it.
        #[serde(default)]
        task: Option<String>,
        /// Digests of the coordinator credentials the host holds for the
        /// launch, journaled with it for the publication broker's secret
        /// scan; a `start` whose environment holds one is refused.
        #[serde(default)]
        known_digests: Vec<String>,
        /// A reviewer launch's candidate, prepared with it.
        #[serde(default)]
        candidate: Option<Box<CandidateSpec>>,
        /// Whether the launch gets a coordinator pipe of its own
        /// ([`coordinator_pipe`]); it must then have a role. A request
        /// that leaves it out asks for none.
        #[serde(default)]
        coordinator: bool,
    },
    /// Open a file with an inheritable handle held for the launch.
    HoldFile { launch: String, path: PathBuf },
    /// Start a process for the prepared launch.
    Start {
        launch: String,
        argv: Vec<String>,
        directory: PathBuf,
        environment: BTreeMap<String, String>,
        output: PathBuf,
        #[serde(default)]
        listed: Vec<u64>,
        /// Whether the process gets the role's provider credential from
        /// this runner's state ([`provider_credential`]). The request
        /// itself carries no token; one that leaves this out asks for none.
        #[serde(default)]
        provider_credential: bool,
    },
    /// Wait up to `wait_ms` for the launch's root process to end.
    Observe { launch: String, wait_ms: u64 },
    /// Put the stop marker in the launch's control directory.
    RequestStop { launch: String },
    /// Give a prepared probe launch the targets it attacks, once, as the
    /// spec file in its control directory.
    PutProbeSpec { launch: String, text: String },
    /// Give a prepared harness launch one of the files it reads, once, in
    /// its control directory. `file` chooses among the launcher's fixed
    /// names; the caller names no file.
    Stage {
        launch: String,
        file: Staged,
        text: String,
    },
    /// Start cloning the runner's own repository for a prepared launch
    /// ([`super::clones`]): at a branch's newest commit into an
    /// implementer's working directory, or at a published candidate into
    /// the source tree of a reviewer's candidate.
    Clone { launch: String, at: At },
    /// How the launch's clone goes: `done` and, once, the commit it was
    /// made at as `base`.
    Cloned { launch: String },
    /// End every process of the launch.
    Terminate { launch: String },
    /// Watch a process the launch reported, if it is in the launch's job.
    Watch { launch: String, pid: u32 },
    /// Whether the watched process ended within `wait_ms`.
    WatchedEnded { launch: String, wait_ms: u64 },
    /// End the launch and delete its desktop and profile; with
    /// `remove_directories`, also its control and working directories.
    Cleanup {
        launch: String,
        #[serde(default)]
        remove_directories: bool,
    },
    /// Read a worker-written file by handle ([`validated_read`]): at most
    /// `limit` bytes from byte `offset`, or from its start when the file
    /// is now shorter than `offset`. More is refused; a `limit` of 0 reads
    /// nothing and is never refused for the file's length. The answer
    /// ([`read_answer`]) carries the bytes and the file's length.
    Read {
        root: PathBuf,
        relative: PathBuf,
        /// Where the read begins; a request that leaves it out reads from
        /// the file's first byte.
        #[serde(default)]
        offset: u64,
        limit: usize,
        /// Read at most `limit` bytes and refuse nothing for what follows
        /// them: for a file its reader follows as it grows.
        #[serde(default)]
        partial: bool,
    },
    /// Whether the launch's candidate runner can run commands now: the
    /// readiness check of the capability record.
    CandidateReady { launch: String },
    /// Judge every journaled launch without starting anything.
    Recover,
    /// Delete what an ended launch of an earlier runner left behind.
    Reclaim {
        launch: String,
        #[serde(default)]
        remove_directories: bool,
    },
}

impl Request {
    /// Whether the request begins a launch or acts on one that exists. A
    /// service that is ending refuses what begins one. Every request is
    /// named, so a new one cannot be added without deciding which it is.
    pub fn kind(&self) -> Kind {
        match self {
            Self::Prepare { .. }
            | Self::HoldFile { .. }
            | Self::Start { .. }
            | Self::PutProbeSpec { .. }
            | Self::Stage { .. }
            | Self::Clone { .. } => Kind::Begins,
            Self::Identity
            | Self::Observe { .. }
            | Self::RequestStop { .. }
            | Self::Terminate { .. }
            | Self::Watch { .. }
            | Self::WatchedEnded { .. }
            | Self::Cleanup { .. }
            | Self::Cloned { .. }
            | Self::Read { .. }
            | Self::CandidateReady { .. }
            | Self::Recover
            | Self::Reclaim { .. } => Kind::Continues,
        }
    }

    /// Shortens a wait the request asks for to at most `most_ms`, so a
    /// service that is ending keeps its own time. The driver sees the
    /// launch still running and asks again.
    pub fn limit_wait(&mut self, most_ms: u64) {
        if let Self::Observe { wait_ms, .. } | Self::WatchedEnded { wait_ms, .. } = self {
            *wait_ms = (*wait_ms).min(most_ms);
        }
    }
}

/// What the caller of `prepare` says a launch is for: the exact source
/// revision, the coordinator attempt and generation, the side of the
/// review, the task and the digests of the credentials the host holds for
/// it. Journaled; at `prepare` only the digests' form is checked.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Purpose {
    source: Option<String>,
    attempt: Option<String>,
    generation: Option<u64>,
    role: Option<Role>,
    task: Option<String>,
    known_digests: Vec<String>,
}

impl Purpose {
    /// The journal entry of `launch`, just `prepared` in the AppContainer
    /// profile `profile` for this purpose, with no directories, candidate
    /// or start recorded yet.
    fn entry(self, launch: &str, profile: String, prepared: &Prepared) -> Entry {
        Entry {
            launch: launch.to_owned(),
            stage: Stage::Prepared,
            profile,
            package_sid: prepared.package_sid.clone(),
            job_owner: prepared.job_owner.clone(),
            executable: None,
            source: self.source,
            attempt: self.attempt,
            generation: self.generation,
            role: self.role,
            task: self.task,
            known_digests: self.known_digests,
            pid: None,
            created: None,
            control: None,
            work: None,
            candidate: None,
        }
    }
}

/// A launcher, its journal and the launches this run prepared.
pub struct Runner {
    launcher: Launcher,
    journal: Journal,
    mine: BTreeSet<String>,
    /// The candidates of this run's reviewer launches.
    candidates: BTreeMap<String, Served>,
    /// The egress broker every launch must be admitted by, if any, and
    /// the launches it admitted.
    egress: Admissions,
    /// The publication broker every implementer launch must be admitted
    /// by, if any, and the launches it admitted.
    publication: Admissions,
    /// The launches this runner prepares, by role.
    serves: Serves,
    /// The coordinator pipes of this run's launches that asked for one.
    coordinators: BTreeMap<String, coordinator_pipe::Server>,
    /// The supervisor's launch-calls pipe the coordinator pipes forward
    /// to; `None` has them answer every call `coordinator_unavailable`.
    launch_calls: Option<Route>,
    /// The launch network policy that must be in the filter engine before
    /// a launch is prepared or started; a new runner asks for none.
    network: Guard,
    /// Where this runner's role keeps its provider credential.
    provider: Store,
    /// The clones being made for this run's launches.
    clones: Clones,
    /// Each made clone's place and what its Git files were when it was
    /// made, which its launch's start compares.
    trees: BTreeMap<String, (PathBuf, tree_state::State)>,
}

/// A reviewer launch's candidate and the threads that serve its pipe.
struct Served {
    candidate: Arc<Candidate>,
    /// `None` once the threads were stopped and the candidate could not be
    /// retired yet.
    server: Option<Server>,
}

impl Served {
    /// Stops the pipe's threads, which ends a running command, and hands
    /// the candidate back alone when nothing else holds it.
    fn into_candidate(mut self) -> Result<Candidate, Self> {
        if let Some(server) = self.server.take() {
            server.stop();
        }
        Arc::try_unwrap(self.candidate).map_err(|candidate| Self {
            candidate,
            server: None,
        })
    }
}

impl Runner {
    /// A runner journaling into `state`.
    pub fn new(state: &Path) -> Result<Self> {
        Ok(Self {
            launcher: Launcher::new()?,
            journal: Journal::open(state)?,
            mine: BTreeSet::new(),
            candidates: BTreeMap::new(),
            egress: Admissions::default(),
            publication: Admissions::default(),
            serves: Serves::Any,
            coordinators: BTreeMap::new(),
            launch_calls: None,
            network: Guard::default(),
            provider: Store::below(state),
            clones: Clones::new(None)?,
            trees: BTreeMap::new(),
        })
    }

    /// This runner, making its launches' clones through `clones`.
    pub fn with_clones(mut self, clones: Clones) -> Self {
        self.clones = clones;
        self
    }

    /// Starts the clone at `at` for the prepared launch `launch`: an
    /// implementer's in its working directory, a reviewer's in its
    /// candidate's source tree.
    fn clone_for(&mut self, launch: &str, at: &At) -> Result<Value> {
        let entry = self.entry(launch)?;
        let prepared = entry.stage == Stage::Prepared;
        ensure!(prepared, "launch {launch} is not newly prepared");
        let dest = Self::tree(launch, entry, at)?;
        self.clones.start(launch, at, &dest)?;
        self.trees
            .insert(launch.to_owned(), (dest, BTreeMap::new()));
        Ok(json!({}))
    }

    /// Where the clone at `at` of the launch `entry` is made. An
    /// implementer gets a base, a reviewer a candidate, never the other.
    fn tree(launch: &str, entry: Entry, at: &At) -> Result<PathBuf> {
        Ok(match (entry.role, at) {
            (Some(Role::Implementer), At::Base { .. }) => {
                let work = entry.work.context("the launch has no working directory")?;
                work.join(CLONE_DIR)
            }
            (Some(Role::Reviewer), At::Candidate { .. }) => {
                let candidate = entry.candidate.context("the launch has no candidate")?;
                candidate.source
            }
            _ => bail!("launch {launch} is not of the role that clone is for"),
        })
    }

    /// How the clone of `launch` goes: how far it is, then the commit and
    /// how long the check of the tools and Git took. Once it is made, what its Git files
    /// are is kept for the launch's start.
    fn cloned(&mut self, launch: &str) -> Result<Value> {
        self.entry(launch)?;
        let going = self.clones.poll(launch)?;
        if matches!(going, Going::Made(_))
            && let Some((tree, state)) = self.trees.get_mut(launch)
        {
            *state = tree_state::state(tree)?;
        }
        Ok(going.answer())
    }

    /// This runner, preparing and starting a launch only while the filter
    /// engine holds the whole of the launch network policy `guard` asks for.
    pub fn with_network_policy(mut self, guard: Guard) -> Self {
        self.network = guard;
        self
    }

    /// This runner, forwarding its launches' coordinator calls on `route`;
    /// a new runner forwards them nowhere.
    pub fn with_launch_calls(mut self, route: Option<Route>) -> Self {
        self.launch_calls = route;
        self
    }

    /// This runner, preparing only the launches `serves` admits; a new
    /// runner prepares every launch.
    pub fn serving(mut self, serves: Serves) -> Self {
        self.serves = serves;
        self
    }

    /// This runner, having every launch admitted by the egress broker
    /// `route` before it starts; `None` offers no launch brokered egress.
    pub fn with_egress(mut self, route: Option<EgressRoute>) -> Self {
        self.egress = Admissions::new(route);
        self
    }

    /// This runner, having every implementer launch admitted by the
    /// publication broker `route` before it starts; `None` offers no launch
    /// brokered publication.
    pub fn with_publication(mut self, route: Option<BrokerRoute>) -> Self {
        self.publication = Admissions::new(route);
        self
    }

    /// The runner's egress admissions, for a caller that reports on them.
    pub fn egress(&self) -> &Admissions {
        &self.egress
    }

    /// The candidate of this run's reviewer launch `launch`, if it has one.
    pub fn candidate(&self, launch: &str) -> Option<Arc<Candidate>> {
        let served = self.candidates.get(launch)?;
        Some(served.candidate.clone())
    }

    /// Carries out one request; the answer's fields depend on the request.
    pub fn handle(&mut self, request: Request) -> Result<Value> {
        match request {
            Request::Identity => self.identity(),
            Request::Prepare {
                launch,
                spec,
                source,
                attempt,
                generation,
                role,
                task,
                known_digests,
                candidate,
                coordinator,
            } => {
                checked_digests(&known_digests)?;
                let caller = coordinator_caller(&launch, coordinator, role)?;
                let purpose = Purpose {
                    source,
                    attempt,
                    generation,
                    role,
                    task,
                    known_digests,
                };
                let candidate = candidate.map(|spec| *spec);
                self.prepare(&launch, spec, purpose, (candidate, caller))
            }
            Request::HoldFile { launch, path } => {
                let handle = self.launcher.hold_file(&launch, &path)?;
                Ok(json!({ "handle": handle }))
            }
            Request::Start {
                launch,
                argv,
                directory,
                environment,
                output,
                listed,
                provider_credential,
            } => {
                let command = Command {
                    argv,
                    directory,
                    environment,
                    output,
                };
                let provider = provider_credential.then_some(&self.provider).cloned();
                self.start(&launch, &command, &listed, provider)
            }
            other => self.handle_running(other),
        }
    }

    /// The requests that act on a launch already prepared or journaled.
    fn handle_running(&mut self, request: Request) -> Result<Value> {
        match request {
            Request::Observe { launch, wait_ms } => self.observe(&launch, wait_ms),
            Request::RequestStop { launch } => {
                self.launcher.request_stop(&launch)?;
                Ok(json!({}))
            }
            Request::Terminate { launch } => self.terminate(&launch),
            Request::PutProbeSpec { launch, text } => {
                self.launcher.put_probe_spec(&launch, &text)?;
                Ok(json!({}))
            }
            Request::Stage { launch, file, text } => {
                self.launcher.stage(&launch, file, &text)?;
                Ok(json!({}))
            }
            Request::Watch { launch, pid } => {
                let member = self.launcher.watch(&launch, pid)?;
                Ok(json!({ "alive_in_job": member }))
            }
            Request::WatchedEnded { launch, wait_ms } => {
                let patience = Duration::from_millis(wait_ms);
                let ended = self.launcher.watched_ended(&launch, patience)?;
                Ok(json!({ "ended": ended }))
            }
            Request::Cleanup {
                launch,
                remove_directories,
            } => self.cleanup(&launch, remove_directories),
            Request::Read {
                root,
                relative,
                offset,
                limit,
                partial,
            } => {
                let read = if partial {
                    validated_read_some
                } else {
                    validated_read
                };
                Ok(read_answer(&read(&root, &relative, offset, limit)?))
            }
            Request::CandidateReady { launch } => Ok(ready_answer(&self.readiness(&launch))),
            Request::Clone { launch, at } => self.clone_for(&launch, &at),
            Request::Cloned { launch } => self.cloned(&launch),
            Request::Recover => self.recover(),
            Request::Reclaim {
                launch,
                remove_directories,
            } => self.reclaim(&launch, remove_directories),
            _ => bail!("the request is not handled here"),
        }
    }

    /// The runner's account and the owner identity of its jobs.
    fn identity(&self) -> Result<Value> {
        Ok(
            json!({ "account_sid": self.launcher.owner(), "job_owner": job_owner()?,
                   "pid": std::process::id() }),
        )
    }

    /// Prepares a launch, and a reviewer launch's candidate with it, and
    /// journals both; a launch `caller` names gets its coordinator pipe.
    /// An id an earlier runner journaled is refused: that launch is judged
    /// by `recover`, never started again.
    fn prepare(
        &mut self,
        launch: &str,
        spec: LaunchSpec,
        purpose: Purpose,
        (candidate, caller): (Option<CandidateSpec>, Option<Caller>),
    ) -> Result<Value> {
        let role = purpose.role.map(role_name);
        ensure!(
            self.serves.admits(role),
            "this runner serves {:?} launches, and launch {launch} has {}",
            self.serves,
            role.map_or("no role".to_owned(), |r| format!("the role {r}")),
        );
        self.network.check()?;
        ensure!(
            self.journal.load(launch).is_none(),
            "launch {launch} is already journaled; recover it instead of preparing it again"
        );
        let profile = spec.profile.clone();
        let (control, work) = (spec.control.clone(), spec.work.clone());
        let prepared = self.launcher.prepare(launch, spec)?;
        let candidate = match candidate {
            Some(spec) => {
                let dirs = (control.as_path(), work.as_path());
                let reviewer = prepared.package_sid.as_str();
                let candidate = self.prepare_candidate(launch, spec, reviewer, dirs)?;
                Some(self.serve_candidate(launch, candidate, reviewer, dirs)?)
            }
            None => None,
        };
        let record = candidate
            .as_ref()
            .map(|served| record_of(&served.candidate));
        let entry = Entry {
            control: Some(control),
            work: Some(work),
            candidate: record,
            ..purpose.entry(launch, profile, &prepared)
        };
        self.journal_or_undo(&entry, candidate, caller)?;
        let mut answer = serde_json::to_value(prepared)?;
        if let Some(candidate) = &entry.candidate {
            answer["candidate_package_sid"] = json!(candidate.package_sid);
        }
        Ok(answer)
    }

    /// Prepares `launch`'s candidate for the reviewer package `reviewer`;
    /// if that fails the reviewer launch is undone as well.
    fn prepare_candidate(
        &mut self,
        launch: &str,
        spec: CandidateSpec,
        reviewer: &str,
        (control, work): (&Path, &Path),
    ) -> Result<Candidate> {
        let prepared = candidate::prepare(
            &mut self.launcher,
            launch,
            spec,
            reviewer,
            Tuning::default(),
        );
        if prepared.is_err() {
            let _ = self.launcher.cleanup(launch);
            for directory in [control, work] {
                let _ = std::fs::remove_dir_all(directory);
            }
        }
        prepared
    }

    /// Writes the reviewer launch's prefix script into its control
    /// directory and starts the threads of its candidate pipe, which admits
    /// only the package `reviewer`. If either fails, the candidate and the
    /// reviewer launch are undone, directories included.
    fn serve_candidate(
        &mut self,
        launch: &str,
        candidate: Candidate,
        reviewer: &str,
        (control, work): (&Path, &Path),
    ) -> Result<Served> {
        let candidate = Arc::new(candidate);
        let owner = self.launcher.owner().to_owned();
        let served = write_script(launch, candidate.spec(), control)
            .and_then(|()| Server::start(launch, &owner, reviewer, candidate.clone()));
        match served {
            Ok(server) => Ok(Served {
                candidate,
                server: Some(server),
            }),
            Err(error) => {
                self.undo_candidate(launch, candidate, &[control, work]);
                Err(error)
            }
        }
    }

    /// Retires a candidate nothing serves yet, removes its trees, and ends
    /// its reviewer launch and removes `directories`.
    fn undo_candidate(&mut self, launch: &str, candidate: Arc<Candidate>, directories: &[&Path]) {
        let spec = candidate.spec().clone();
        if let Ok(candidate) = Arc::try_unwrap(candidate) {
            let _ = candidate.retire(&mut self.launcher);
        }
        candidate::remove_trees(&spec);
        let _ = self.launcher.cleanup(launch);
        for directory in directories {
            let _ = std::fs::remove_dir_all(directory);
        }
    }

    /// Starts the coordinator pipe of a just prepared launch when `caller`
    /// asks for one, then journals the launch; if either fails the launch,
    /// its candidate and its pipe are undone, directories included, so
    /// nothing exists that the journal does not name.
    fn journal_or_undo(
        &mut self,
        entry: &Entry,
        candidate: Option<Served>,
        caller: Option<Caller>,
    ) -> Result<()> {
        let pipe = match self.start_coordinator(entry, caller) {
            Ok(pipe) => pipe,
            Err(error) => return Err(self.undo_prepared(entry, candidate, error)),
        };
        if let Err(error) = self.journal.save(entry) {
            if let Some(pipe) = pipe {
                pipe.stop();
            }
            return Err(self.undo_prepared(entry, candidate, error));
        }
        self.keep(&entry.launch, candidate, pipe);
        Ok(())
    }

    /// The coordinator pipe of the just prepared launch `entry` describes,
    /// for the runner's account and the launch's package, started when
    /// `caller` asks for one.
    fn start_coordinator(
        &self,
        entry: &Entry,
        caller: Option<Caller>,
    ) -> Result<Option<coordinator_pipe::Server>> {
        let package = (self.launcher.owner(), entry.package_sid.as_str());
        let route = self.launch_calls.as_ref();
        let started = caller.map(|caller| coordinator_pipe::Server::start(caller, package, route));
        started.transpose()
    }

    /// Undoes a just prepared launch that is not journaled, and its
    /// candidate, directories included; returns `error`, the reason.
    fn undo_prepared(
        &mut self,
        entry: &Entry,
        candidate: Option<Served>,
        error: anyhow::Error,
    ) -> anyhow::Error {
        if let Some(Ok(candidate)) = candidate.map(Served::into_candidate) {
            let _ = candidate.retire(&mut self.launcher);
        }
        let _ = self.launcher.cleanup(&entry.launch);
        let _ = remove_directories(entry);
        error
    }

    /// Holds a journaled launch of this run, with its candidate and its
    /// coordinator pipe when it has them.
    fn keep(
        &mut self,
        launch: &str,
        candidate: Option<Served>,
        pipe: Option<coordinator_pipe::Server>,
    ) {
        if let Some(served) = candidate {
            self.candidates.insert(launch.to_owned(), served);
        }
        if let Some(pipe) = pipe {
            self.coordinators.insert(launch.to_owned(), pipe);
        }
        self.mine.insert(launch.to_owned());
    }

    /// Stops `launch`'s coordinator pipe, if this run serves one, so its
    /// name is gone and the launch's calls go nowhere.
    fn close_coordinator(&mut self, launch: &str) {
        if let Some(pipe) = self.coordinators.remove(launch) {
            pipe.stop();
        }
    }

    /// `command` with the full path of `launch`'s coordinator pipe in
    /// [`coordinator_pipe::VARIABLE`], when the launch has one, in place of
    /// any variable of that name in another case.
    fn with_coordinator_pipe(&self, launch: &str, command: &Command) -> Result<Command> {
        let mut command = command.clone();
        if self.coordinators.contains_key(launch) {
            let variable = coordinator_pipe::VARIABLE;
            let path = pipe_path(&coordinator_pipe::pipe_name(launch))?;
            let environment = &mut command.environment;
            environment.retain(|name, _| !name.eq_ignore_ascii_case(variable));
            environment.insert(variable.to_owned(), path);
        }
        Ok(command)
    }

    /// Retires this run's candidate of `launch`, if it has one: its pipe's
    /// threads end, a command still running is ended, and the candidate
    /// goes. A candidate something else still holds is refused, and kept
    /// with its pipe closed.
    fn retire_candidate(&mut self, launch: &str) -> Result<()> {
        let Some(served) = self.candidates.remove(launch) else {
            return Ok(());
        };
        match served.into_candidate() {
            Ok(candidate) => candidate.retire(&mut self.launcher),
            Err(served) => {
                self.candidates.insert(launch.to_owned(), served);
                bail!("launch {launch}'s candidate is still in use")
            }
        }
    }

    /// Whether `launch`'s candidate runner can run commands now. A launch
    /// prepared without a candidate has none; one whose pipe is no longer
    /// served, or whose shell does not answer, is broken.
    fn readiness(&self, launch: &str) -> Readiness {
        match self.candidates.get(launch) {
            None => Readiness::Missing,
            Some(served) if served.server.is_none() => {
                Readiness::Broken("its pipe is no longer served".into())
            }
            Some(served) => served.candidate.ready(),
        }
    }

    /// Refuses to start a launch whose candidate runner is broken: a
    /// reviewer must never run where its commands cannot reach a candidate.
    /// A launch without a candidate is not a reviewer launch to the runner;
    /// the driver's capability record refuses a reviewer without one.
    fn refuse_broken_candidate(&self, launch: &str) -> Result<()> {
        if let Readiness::Broken(why) = self.readiness(launch) {
            bail!("the candidate runner is broken ({why}); launch {launch} is refused");
        }
        Ok(())
    }

    /// This run's journal entry for `launch`.
    fn entry(&self, launch: &str) -> Result<Entry> {
        ensure!(
            self.mine.contains(launch),
            "launch {launch} was not prepared by this runner"
        );
        (self.journal.load(launch)).with_context(|| format!("launch {launch} has no journal entry"))
    }

    /// Starts a prepared launch once its environment holds no coordinator
    /// credential ([`refuse_credentials`]), its clone is as it was made
    /// ([`tree_state`]), and its candidate runner and,
    /// when they are configured, the egress and publication brokers allow
    /// it. A launch with a coordinator pipe is told its path. A start that
    /// fails gives up the brokers' admissions again. With `provider`, the
    /// process also gets the role's provider credential from that store,
    /// read last, so nothing but the start itself can fail after it.
    fn start(
        &mut self,
        launch: &str,
        command: &Command,
        listed: &[u64],
        provider: Option<Store>,
    ) -> Result<Value> {
        let entry = self.entry(launch)?;
        self.network.check()?;
        refuse_credentials(launch, &command.environment, &entry.known_digests)?;
        ensure!(!self.launcher.runs(launch)?, "launch {launch} already runs");
        self.refuse_broken_candidate(launch)?;
        if let Some((tree, made)) = self.trees.get(launch) {
            tree_state::unchanged(tree, made).context("the launch is refused before it starts")?;
        }
        let command = self.with_coordinator_pipe(launch, command)?;
        let command = self.egress.admit(&entry, &command)?;
        let admitted = self.publication.admit(&entry, &command);
        let credentialed = admitted.and_then(|command| match &provider {
            Some(store) => store.given(launch, &command),
            None => Ok(command),
        });
        let started = credentialed.and_then(|command| self.start_admitted(entry, &command, listed));
        if started.is_err() {
            self.give_up_admissions(launch);
        }
        started
    }

    /// Asks both brokers to stop serving `launch`, whose start failed. A
    /// launch whose release fails stays kept: its cleanup asks again.
    fn give_up_admissions(&mut self, launch: &str) {
        let released = [
            ("egress", self.egress.release(launch)),
            ("publication", self.publication.release(launch)),
        ];
        for (broker, error) in released {
            if let Some(error) = error {
                eprintln!("agentc-supervisor: {broker} of {launch}: {error}");
            }
        }
    }

    /// Journals the intent to start, starts, then journals the identity
    /// Windows gave the launch. A refused start leaves nothing running.
    fn start_admitted(
        &mut self,
        mut entry: Entry,
        command: &Command,
        listed: &[u64],
    ) -> Result<Value> {
        entry.stage = Stage::Starting;
        entry.executable = command.argv.first().cloned();
        (entry.pid, entry.created) = (None, None);
        self.journal.save(&entry)?;
        let started = match self.launcher.start(&entry.launch, command, listed) {
            Ok(started) => started,
            Err(error) => {
                entry.stage = Stage::Prepared;
                self.journal.save(&entry)?;
                return Err(error);
            }
        };
        entry.stage = Stage::Started;
        (entry.pid, entry.created) = (Some(started.pid), Some(started.created));
        self.journal.save(&entry)?;
        Ok(serde_json::to_value(started)?)
    }

    /// Whether the launch's root process ended within `wait_ms`, the
    /// bounds of its job it ran into (`exceeded`, by name; empty for a
    /// launch within them) and the processor time its job has used
    /// (`cpu_ms`; null when unknown). A launch that ran into a bound was
    /// killed by the launcher's look.
    fn observe(&mut self, launch: &str, wait_ms: u64) -> Result<Value> {
        let seen = (self.launcher).observe(launch, Duration::from_millis(wait_ms))?;
        let exceeded = self.launcher.exceeded(launch)?;
        let mut answer = match seen {
            Seen::Running => json!({ "state": "running" }),
            Seen::Exited(code) => json!({ "state": "exited", "code": code }),
        };
        answer["exceeded"] = json!(exceeded);
        answer["cpu_ms"] = json!(self.launcher.cpu_ms(launch)?);
        Ok(answer)
    }

    /// Stops the launch's coordinator pipe, empties the launch's job and
    /// journals the end once Windows reports the job empty.
    fn terminate(&mut self, launch: &str) -> Result<Value> {
        let mut entry = self.entry(launch)?;
        self.clones.forget(launch);
        self.close_coordinator(launch);
        let quiescent = self.launcher.terminate(launch)?;
        if quiescent {
            entry.stage = Stage::Ended;
            self.journal.save(&entry)?;
        }
        Ok(json!({ "quiescent": quiescent }))
    }

    /// Ends the launch, deletes its desktop and profile, then its entry.
    /// With `remove`, its two directories go first, and only once the
    /// launcher no longer holds the launch: a launch that could not be
    /// ended keeps its directories and its entry, and the request fails.
    /// The launch's coordinator pipe is stopped first, before its candidate
    /// is retired.
    fn cleanup(&mut self, launch: &str, remove: bool) -> Result<Value> {
        let entry = self.entry(launch)?;
        self.clones.forget(launch);
        self.close_coordinator(launch);
        self.retire_candidate(launch)?;
        let egress = self.egress.release(launch);
        let publication = self.publication.release(launch);
        let deleted = self.launcher.cleanup(launch);
        let profile_deleted = deleted.is_ok();
        let detail = deleted.err().map(|error| format!("{error:#}"));
        if remove {
            let held = self.launcher.held().iter().any(|id| id == launch);
            ensure!(!held, "launch {launch} was not ended: {detail:?}");
            remove_directories(&entry)?;
        }
        self.journal.remove(launch)?;
        self.mine.remove(launch);
        self.trees.remove(launch);
        Ok(
            json!({ "profile_deleted": profile_deleted, "detail": detail,
                   "directories_removed": remove, "egress_detail": egress,
                   "publication_detail": publication }),
        )
    }

    /// Removes every launch this run prepared and never started, and says
    /// for the log what came of each. Called once the client that prepared
    /// them is gone: nobody will start them, and a client that gave up
    /// waiting for its `prepare` or `clone` never asked for their removal.
    /// One that cannot be removed stays journaled, for the next client's
    /// leaving or the next runner's start.
    pub fn remove_unstarted(&mut self) -> Vec<String> {
        let unstarted = |launch: &&String| {
            let entry = self.journal.load(launch);
            entry.is_some_and(|entry| entry.stage == Stage::Prepared)
        };
        let launches: Vec<String> = self.mine.iter().filter(unstarted).cloned().collect();
        let removed = launches.iter().map(|id| match self.cleanup(id, true) {
            Ok(_) => format!("removed {id}, which its client left without a start"),
            Err(error) => format!("could not remove {id}, which its client left: {error:#}"),
        });
        removed.collect()
    }

    /// Judges every journaled launch. This run's launches are reported as
    /// held; an earlier runner's are judged from their saved identities.
    fn recover(&self) -> Result<Value> {
        let (entries, unreadable) = self.journal.load_all()?;
        let mut launches = Vec::new();
        for entry in entries {
            let verdict = if self.mine.contains(&entry.launch) {
                "held"
            } else {
                verdict(&entry)
            };
            launches.push(json!({ "launch": entry.launch, "stage": entry.stage,
                                  "verdict": verdict, "pid": entry.pid }));
        }
        Ok(json!({ "launches": launches, "unreadable": unreadable }))
    }

    /// Deletes the profile and the entry of an earlier runner's launch,
    /// only once that launch is judged ended; with `remove`, also the
    /// directories its entry names.
    fn reclaim(&mut self, launch: &str, remove: bool) -> Result<Value> {
        ensure!(
            !self.mine.contains(launch),
            "launch {launch} is held; clean it up"
        );
        let entry = self
            .journal
            .load(launch)
            .context("no such journaled launch")?;
        ensure!(
            verdict(&entry) == "ended",
            "launch {launch} may still run; nothing of it is removed"
        );
        let mut deleted = delete_profile(&entry.profile)?;
        if let Some(candidate) = &entry.candidate {
            deleted &= delete_profile(&candidate.profile)?;
        }
        if remove {
            remove_directories(&entry)?;
        }
        self.journal.remove(launch)?;
        let egress = self.egress.release_earlier(launch);
        let publication = self.publication.release_earlier(launch);
        Ok(
            json!({ "profile_deleted": deleted, "directories_removed": remove,
                   "egress_detail": egress, "publication_detail": publication }),
        )
    }
}

/// Deletes the AppContainer profile `name`; true when Windows did.
fn delete_profile(name: &str) -> Result<bool> {
    let name = wide(name)?;
    // SAFETY: `name` is NUL-terminated.
    Ok(unsafe { DeleteAppContainerProfile(name.as_ptr()) } == 0)
}

/// Writes `launch`'s prefix script ([`shim::script`]) into the reviewer's
/// control directory `control`, which the reviewer may read and not change.
fn write_script(launch: &str, spec: &CandidateSpec, control: &Path) -> Result<()> {
    use crate::candidate::shim;
    let text = shim::script(
        &spec.shim.display().to_string(),
        &candidate_pipe::pipe_name(launch),
        &spec.reviewer_temp.display().to_string(),
        &spec.source.display().to_string(),
    );
    let script = control.join(shim::SCRIPT_NAME);
    std::fs::write(&script, text).with_context(|| format!("write {}", script.display()))
}

/// The answer to a readiness request: `ready`, `missing` or `broken`, and
/// for a broken runner why.
fn ready_answer(readiness: &Readiness) -> Value {
    match readiness {
        Readiness::Ready => json!({ "runner": "ready" }),
        Readiness::Missing => json!({ "runner": "missing" }),
        Readiness::Broken(why) => json!({ "runner": "broken", "detail": why }),
    }
}

/// What the journal keeps of a prepared candidate.
fn record_of(candidate: &Candidate) -> CandidateRecord {
    let spec = candidate.spec();
    CandidateRecord {
        profile: spec.launch.profile.clone(),
        package_sid: candidate.package_sid().to_owned(),
        control: spec.launch.control.clone(),
        work: spec.launch.work.clone(),
        source: spec.source.clone(),
    }
}

/// Removes the control and working directories `entry` names, and its
/// candidate's three trees. One that is already gone counts as removed.
fn remove_directories(entry: &Entry) -> Result<()> {
    let candidate = entry
        .candidate
        .iter()
        .flat_map(|c| [&c.control, &c.work, &c.source]);
    let own = [&entry.control, &entry.work].into_iter().flatten();
    for directory in own.chain(candidate) {
        remove_tree(directory, std::thread::sleep)
            .with_context(|| format!("remove {}", directory.display()))?;
    }
    Ok(())
}

/// A sharing violation can outlast an empty job. Allow up to 630 ms of
/// backoff per tree, then return the last error so the journal stays intact.
fn remove_tree(path: &Path, mut wait: impl FnMut(Duration)) -> std::io::Result<()> {
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

    let mut delays = [10, 20, 40, 80, 160, 320].into_iter();
    loop {
        let Err(error) = std::fs::remove_dir_all(path) else {
            return Ok(());
        };
        if error.kind() == std::io::ErrorKind::NotFound {
            return Ok(());
        }
        if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32)
            && let Some(ms) = delays.next()
        {
            wait(Duration::from_millis(ms));
            continue;
        }
        return Err(error);
    }
}

impl Ledger for Runner {
    /// Every journaled launch with its verdict. A launch this run holds may
    /// run; any other is judged from its saved identities.
    fn judge_all(&self) -> Result<(Vec<Judged>, Vec<String>)> {
        let (entries, unreadable) = self.journal.load_all()?;
        let judged = entries.into_iter().map(|entry| {
            let ended = !self.mine.contains(&entry.launch) && verdict(&entry) == "ended";
            Judged {
                verdict: if ended {
                    Verdict::Ended
                } else {
                    Verdict::MayRun
                },
                launch: entry.launch,
            }
        });
        Ok((judged.collect(), unreadable))
    }

    /// Removes the ended launch's profile, its control and working
    /// directories and its entry. The directories go too because the entry
    /// is the only record of them: once it is removed, a supervisor that
    /// asks to clean the launch up is told nothing of it exists, and
    /// nothing reads a launch's directories after it ended.
    fn reclaim(&mut self, launch: &str) -> Result<()> {
        Runner::reclaim(self, launch, true).map(|_| ())
    }
}

impl Fleet for Runner {
    /// The launches this run prepared whose end is not journaled.
    fn unconfirmed(&self) -> Vec<String> {
        let open = |launch: &&String| {
            let entry = self.journal.load(launch);
            entry.is_none_or(|entry| entry.stage != Stage::Ended)
        };
        self.mine.iter().filter(open).cloned().collect()
    }

    fn ask_stop(&mut self, launch: &str) -> Result<()> {
        self.launcher.request_stop(launch)
    }

    /// A launch never started has no root to wait for.
    fn root_ended(&mut self, launch: &str) -> bool {
        let unstarted = self
            .journal
            .load(launch)
            .is_some_and(|e| e.stage == Stage::Prepared);
        unstarted
            || matches!(
                self.launcher.observe(launch, Duration::ZERO),
                Ok(Seen::Exited(_))
            )
    }

    /// Stops the launch's coordinator pipe and ends every process of it.
    fn kill(&mut self, launch: &str) -> Result<()> {
        self.close_coordinator(launch);
        self.launcher.kill(launch)
    }

    /// Confirmed only when Windows reports the launch's job empty; the end
    /// is journaled before it is confirmed.
    fn emptied(&mut self, launch: &str) -> Result<bool> {
        if !self.launcher.emptied(launch)? {
            return Ok(false);
        }
        let mut entry = self.entry(launch)?;
        entry.stage = Stage::Ended;
        self.journal.save(&entry)?;
        Ok(true)
    }
}

/// `ended` or `may_be_running` for an entry this run does not hold.
fn verdict(entry: &Entry) -> &'static str {
    let root = entry.pid.map(|pid| (pid, entry.created));
    match recovery::judge(root, Some(&entry.job_owner), recovery::lookup) {
        Recovery::Ended => "ended",
        Recovery::MayBeRunning => "may_be_running",
    }
}

/// The answer to a `read`: the bytes read as `hex` and the file's length
/// when the read began, in bytes, as `size`.
pub fn read_answer(part: &Part) -> Value {
    json!({ "hex": hex::encode(&part.bytes), "size": part.size })
}

/// The answer line for a request's outcome: `ok` with the answer's fields,
/// or the error, whether it is that a path does not exist, and, when it is
/// one of the launcher's typed refusals, which.
pub fn answer(outcome: Result<Value>) -> Value {
    match outcome {
        Ok(Value::Object(mut fields)) => {
            fields.insert("ok".into(), json!(true));
            Value::Object(fields)
        }
        Ok(other) => json!({ "ok": true, "value": other }),
        Err(error) => {
            let refusal = if error.downcast_ref::<StationNotOurs>().is_some() {
                Some("station_not_ours")
            } else if error.downcast_ref::<PathRefused>().is_some() {
                Some("path_refused")
            } else if error.downcast_ref::<Refused>().is_some() {
                Some("service_stopping")
            } else if error.downcast_ref::<PolicyNotInPlace>().is_some() {
                Some("network_policy_not_in_place")
            } else {
                None
            };
            let missing = error.downcast_ref::<Missing>().is_some();
            json!({ "ok": false, "error": format!("{error:#}"), "refusal": refusal,
                    "missing": missing })
        }
    }
}

/// Serves requests from `input` until it ends, answering each on `output`.
pub fn serve(input: impl BufRead, mut output: impl Write, state: &Path) -> Result<()> {
    let mut runner = Runner::new(state)?;
    for line in input.lines() {
        let line = line.context("read a request")?;
        if line.trim().is_empty() {
            continue;
        }
        let outcome = serde_json::from_str::<Request>(&line)
            .context("the request is not one the runner knows")
            .and_then(|request| runner.handle(request));
        writeln!(output, "{}", answer(outcome))?;
        output.flush()?;
    }
    Ok(())
}

#[cfg(test)]
pub(super) mod tests {
    use super::super::broker::MAX_KNOWN_DIGESTS;
    use super::*;

    /// A `prepare` request with `extra` fields besides the required ones,
    /// as the runner parses it.
    fn parsed(extra: Value) -> serde_json::Result<Request> {
        let mut request = json!({"op": "prepare", "launch": "l1",
            "spec": {"profile": "agentc.test", "less_privileged": true, "capabilities": [],
                     "limits": {"processes": 4, "process_memory_mb": 64, "job_memory_mb": 128},
                     "control": "c", "work": "w"}});
        for (name, value) in extra.as_object().unwrap() {
            request[name] = value.clone();
        }
        serde_json::from_value(request)
    }

    /// [`parsed`], which must succeed.
    fn prepare(extra: Value) -> Request {
        parsed(extra).unwrap()
    }

    /// The role a `prepare` request carries.
    fn role_of(request: Request) -> Option<Role> {
        let Request::Prepare { role, .. } = request else {
            panic!("not a prepare request");
        };
        role
    }

    #[test]
    fn a_policy_that_is_not_in_place_is_answered_with_its_own_refusal() {
        let missing = PolicyNotInPlace("no bind v6 filter".into());
        let line = answer(Err(anyhow::Error::new(missing).context("prepare l1")));
        assert_eq!(line["ok"], false);
        assert_eq!(line["refusal"], "network_policy_not_in_place");
        assert!(
            line["error"]
                .as_str()
                .unwrap()
                .contains("no bind v6 filter")
        );
    }

    #[test]
    fn a_probe_spec_is_a_request_that_begins_work_and_names_its_launch_and_text() {
        let request = json!({"op": "put_probe_spec", "launch": "l1", "text": "launch=a\n"});
        let parsed: Request = serde_json::from_value(request).unwrap();
        assert_eq!(parsed.kind(), Kind::Begins, "an ending runner refuses it");
        let Request::PutProbeSpec { launch, text } = parsed else {
            panic!("not a probe spec request");
        };
        assert_eq!((launch.as_str(), text.as_str()), ("l1", "launch=a\n"));
        let named = json!({"op": "put_probe_spec", "launch": "l1", "text": "", "name": "go"});
        let refused = serde_json::from_value::<Request>(named);
        assert!(refused.is_err(), "the file's name is not the caller's");
    }

    #[test]
    fn a_start_asks_for_the_provider_credential_by_a_flag_and_carries_no_token() {
        let start = |extra: Value| {
            let mut request = json!({"op": "start", "launch": "l1", "argv": ["a.exe"],
                "directory": "C:\\w", "environment": {}, "output": "C:\\c\\o.log"});
            request
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            serde_json::from_value::<Request>(request)
        };
        let asks = |request: Request| match request {
            Request::Start {
                provider_credential,
                ..
            } => provider_credential,
            other => panic!("not a start: {other:?}"),
        };
        assert!(
            !asks(start(json!({})).unwrap()),
            "an older request asks for none"
        );
        assert!(asks(start(json!({"provider_credential": true})).unwrap()));
        let carried = start(json!({"provider_token": "x"}));
        assert!(carried.is_err(), "no field carries a token");
    }

    #[test]
    fn a_staged_file_is_chosen_among_fixed_names_and_never_named() {
        let request = json!({"op": "stage", "launch": "l1", "file": "prompt", "text": "do it\n"});
        let parsed: Request = serde_json::from_value(request).unwrap();
        assert_eq!(parsed.kind(), Kind::Begins, "an ending runner refuses it");
        let Request::Stage { file, text, .. } = parsed else {
            panic!("not a staging request");
        };
        assert_eq!((file.name(), text.as_str()), ("prompt.md", "do it\n"));
        for file in ["spec.txt", "candidate-shell", "..\\x", "prompt.md"] {
            let other = json!({"op": "stage", "launch": "l1", "file": file, "text": ""});
            assert!(serde_json::from_value::<Request>(other).is_err(), "{file}");
        }
        let names = [Staged::RoleSettings, Staged::LaunchShell, Staged::Prompt].map(Staged::name);
        assert_eq!(names, ["role-settings.json", "launch-shell", "prompt.md"]);
    }

    /// A `read` request of the file `log` in `root`, with `extra` fields
    /// added or replacing the defaults, as the runner parses it.
    fn read_request(root: &Path, extra: Value) -> serde_json::Result<Request> {
        let mut request = json!({"op": "read", "root": root, "relative": "log", "limit": 4});
        for (name, value) in extra.as_object().unwrap() {
            request[name] = value.clone();
        }
        serde_json::from_value(request)
    }

    #[test]
    fn a_read_request_may_name_an_offset_and_older_ones_read_from_the_start() {
        let root = Path::new("r");
        let Ok(Request::Read { offset, .. }) = read_request(root, json!({})) else {
            panic!("an older read request is refused");
        };
        assert_eq!(offset, 0);
        let Ok(Request::Read { offset, .. }) = read_request(root, json!({"offset": 7})) else {
            panic!("a read request with an offset is refused");
        };
        assert_eq!(offset, 7);
        let unknown = read_request(root, json!({"from": 7}));
        assert!(unknown.is_err(), "an unknown field is still refused");
    }

    #[test]
    fn a_read_answers_what_follows_its_offset_and_the_files_size() {
        let (state, dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        std::fs::write(dir.path().join("log"), "earlier appended").unwrap();
        let mut runner = Runner::new(state.path()).unwrap();
        let mut ask = |extra| answer(runner.handle(read_request(dir.path(), extra).unwrap()));
        let read = ask(json!({"offset": 8, "limit": 8}));
        assert_eq!(read["hex"], hex::encode("appended"), "{read}");
        assert_eq!(read["size"], 16);
        let size = ask(json!({"limit": 0}));
        assert_eq!((&size["hex"], &size["size"]), (&json!(""), &json!(16)));
        let refused = ask(json!({"offset": 8, "limit": 7}));
        assert_eq!(refused["refusal"], "path_refused", "more than the limit");
        assert_eq!(refused["missing"], false, "it is there");
        for absent in ["other", "no/such"] {
            let absent = ask(json!({"relative": absent}));
            assert_eq!(absent["refusal"], "path_refused", "{absent}");
            assert_eq!(absent["missing"], true, "{absent}");
        }
    }

    #[test]
    fn a_prepare_request_may_name_a_role_and_older_ones_name_none() {
        assert_eq!(role_of(prepare(json!({}))), None);
        let named = prepare(json!({"role": "reviewer", "attempt": "a1", "generation": 2}));
        assert_eq!(role_of(named), Some(Role::Reviewer));
        assert!(parsed(json!({"role": "owner"})).is_err(), "an unknown role");
    }

    /// The credential digests a `prepare` request carries.
    fn digests_of(request: Request) -> Vec<String> {
        let Request::Prepare { known_digests, .. } = request else {
            panic!("not a prepare request");
        };
        known_digests
    }

    #[test]
    fn a_prepare_request_may_name_credential_digests_and_older_ones_name_none() {
        assert!(digests_of(prepare(json!({}))).is_empty());
        let digest = "ab".repeat(32);
        let named = prepare(json!({"known_digests": [digest]}));
        assert_eq!(digests_of(named), [digest]);
    }

    #[test]
    fn a_prepare_with_a_malformed_digest_is_refused_before_anything_is_made() {
        let state = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(state.path()).unwrap();
        for digest in ["AB".repeat(32), "ab".repeat(31), "zz".repeat(32)] {
            let request = prepare(json!({"known_digests": [digest]}));
            let refused = format!("{:#}", runner.handle(request).unwrap_err());
            assert!(refused.contains("credential digest"), "{refused}");
        }
        let too_many = vec!["ab".repeat(32); MAX_KNOWN_DIGESTS + 1];
        let refused = runner.handle(prepare(json!({ "known_digests": too_many })));
        assert!(refused.is_err(), "more digests than a grant may carry");
        assert_eq!(runner.journal.load("l1"), None, "nothing was journaled");
    }

    #[test]
    fn a_role_runner_refuses_the_other_role_before_anything_is_made() {
        let state = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(state.path())
            .unwrap()
            .serving(Serves::Implementer);
        for extra in [json!({"role": "reviewer"}), json!({})] {
            let refused = format!("{:#}", runner.handle(prepare(extra)).unwrap_err());
            assert!(
                refused.contains("this runner serves Implementer"),
                "{refused}"
            );
        }
        assert_eq!(runner.journal.load("l1"), None, "nothing was journaled");
    }

    #[test]
    fn the_purpose_of_a_launch_is_journaled_as_given() {
        let prepared = Prepared {
            package_sid: "S-1-15-2-1".into(),
            desktop: r"s\d".into(),
            job_owner: "runner:10:500".into(),
        };
        let purpose = Purpose {
            source: Some("6be041f".into()),
            attempt: Some("a1".into()),
            generation: Some(4),
            role: Some(Role::Implementer),
            task: Some("t-1".into()),
            known_digests: vec!["ab".repeat(32)],
        };
        let entry = purpose.entry("impl-1", "agentc.test".into(), &prepared);
        assert_eq!(entry.role, Some(Role::Implementer));
        assert_eq!(entry.task.as_deref(), Some("t-1"));
        assert_eq!(entry.known_digests, ["ab".repeat(32)]);
        let kept = (
            entry.source.as_deref(),
            entry.attempt.as_deref(),
            entry.generation,
        );
        assert_eq!(kept, (Some("6be041f"), Some("a1"), Some(4)));
        assert_eq!(
            (entry.launch.as_str(), entry.profile.as_str()),
            ("impl-1", "agentc.test")
        );
        assert_eq!(entry.package_sid, prepared.package_sid);
        assert_eq!(entry.stage, Stage::Prepared);
    }

    /// Whether a `prepare` request asks for a coordinator pipe.
    fn coordinator_of(request: Request) -> bool {
        let Request::Prepare { coordinator, .. } = request else {
            panic!("not a prepare request");
        };
        coordinator
    }

    #[test]
    fn a_coordinator_pipe_is_asked_for_only_with_a_role_and_older_requests_ask_for_none() {
        assert!(!coordinator_of(prepare(json!({}))));
        let asked = json!({"coordinator": true, "role": "implementer"});
        assert!(coordinator_of(prepare(asked)));
        // This runner also refuses a launch without a role, after the
        // coordinator check, so the launcher is never reached.
        let state = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(state.path())
            .unwrap()
            .serving(Serves::Implementer);
        let roleless = runner.handle(prepare(json!({"coordinator": true})));
        let refused = format!("{:#}", roleless.unwrap_err());
        assert!(
            refused.contains("coordinator pipe and has no role"),
            "{refused}"
        );
        assert_eq!(runner.journal.load("l1"), None, "nothing was journaled");
    }

    /// An environment of the variables `pairs` names.
    fn environment(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        let owned = pairs
            .iter()
            .map(|(n, v)| ((*n).to_owned(), (*v).to_owned()));
        owned.collect()
    }

    #[test]
    fn an_environment_naming_a_credential_variable_in_any_case_is_refused() {
        let names = [
            "AGENT_COORDINATOR_TOKEN",
            "AGENT_COORDINATOR_MCP_TOKEN",
            "AGENT_COORDINATOR_MCP_SESSION_PROOF",
            "agent_coordinator_token",
            "Agent_Coordinator_Mcp_Session_Proof",
        ];
        for name in names {
            let given = environment(&[("PATH", "x"), (name, "value-7")]);
            let refused = refuse_credentials("l1", &given, &[])
                .unwrap_err()
                .to_string();
            assert!(refused.contains(name), "{refused}");
            assert!(
                !refused.contains("value-7"),
                "the value is named: {refused}"
            );
        }
    }

    #[test]
    fn an_environment_holding_a_known_credential_is_refused_without_its_value() {
        let known = [credential_digest("other"), credential_digest("token-a")];
        let given = environment(&[("PATH", "x"), ("HARMLESS", "token-a")]);
        let refused = refuse_credentials("l1", &given, &known)
            .unwrap_err()
            .to_string();
        assert!(refused.contains("HARMLESS"), "{refused}");
        assert!(
            !refused.contains("token-a"),
            "the value is named: {refused}"
        );
    }

    #[test]
    fn a_clean_environment_is_accepted() {
        let known = [credential_digest("token-a")];
        let given = environment(&[
            ("PATH", "x"),
            ("AGENT_COORDINATOR_CANDIDATE_PUSH_SOCKET", r"\\.\pipe\p"),
            ("AGENT_COORDINATOR_TOKEN_DIR", "token-b"),
        ]);
        refuse_credentials("l1", &given, &known).unwrap();
        refuse_credentials("l1", &BTreeMap::new(), &known).unwrap();
    }

    /// A launch id no other test or run uses, starting with `kind`.
    fn unique(kind: &str) -> String {
        format!("{kind}-{}", uuid::Uuid::new_v4().simple())
    }

    /// Has `runner` hold `launch` as prepared, with nothing made for it, its
    /// credentials' digests `digests` journaled.
    fn held(runner: &mut Runner, launch: &str, digests: &[String]) {
        let prepared = Prepared {
            package_sid: "S-1-15-2-1".into(),
            desktop: r"s\d".into(),
            job_owner: "runner:10:500".into(),
        };
        let purpose = Purpose {
            role: Some(Role::Implementer),
            known_digests: digests.to_vec(),
            ..Purpose::default()
        };
        let entry = purpose.entry(launch, "agentc.test".into(), &prepared);
        runner.journal.save(&entry).unwrap();
        runner.mine.insert(launch.to_owned());
    }

    /// Has `runner` hold `launch` at `stage`, working in the directory
    /// `work`, with nothing else made for it.
    pub fn held_at(runner: &mut Runner, launch: &str, stage: Stage, work: &Path) {
        held(runner, launch, &[]);
        let mut entry = runner.entry(launch).unwrap();
        (entry.stage, entry.work) = (stage, Some(work.to_owned()));
        runner.journal.save(&entry).unwrap();
    }

    #[test]
    fn a_launch_left_without_a_start_that_cannot_be_removed_is_tried_again() {
        let state = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(state.path()).unwrap();
        let (launch, work) = (unique("left"), tempfile::tempdir().unwrap());
        held_at(&mut runner, &launch, Stage::Prepared, work.path());
        let lock = lock_directory(work.path());
        let said = runner.remove_unstarted();
        assert!(said[0].starts_with("could not remove"), "{said:?}");
        assert!(runner.journal.load(&launch).is_some(), "it was forgotten");
        drop(lock);
        let said = runner.remove_unstarted();
        assert!(said[0].starts_with("removed"), "{said:?}");
        assert!(runner.journal.load(&launch).is_none());
        assert!(!work.path().exists());
        assert!(runner.remove_unstarted().is_empty());
    }

    /// Hold a directory open without sharing delete access.
    fn lock_directory(path: &Path) -> std::fs::File {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };

        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .unwrap()
    }

    #[test]
    fn removal_retries_after_a_sharing_violation() {
        let tree = tempfile::tempdir().unwrap();
        let mut lock = Some(lock_directory(tree.path()));
        remove_tree(tree.path(), |_| drop(lock.take().unwrap())).unwrap();
        assert!(lock.is_none());
        assert!(!tree.path().try_exists().unwrap());
    }

    #[test]
    fn cleanup_reports_a_persistent_lock_and_keeps_the_entry_for_retry() {
        let state = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(state.path()).unwrap();
        let launch = unique("locked");
        held(&mut runner, &launch, &[]);
        let work = tempfile::tempdir().unwrap();
        let mut entry = runner.entry(&launch).unwrap();
        entry.work = Some(work.path().to_owned());
        runner.journal.save(&entry).unwrap();

        let lock = lock_directory(work.path());
        let failed = answer(runner.cleanup(&launch, true));
        assert_eq!(failed["ok"], false, "{failed}");
        assert!(
            failed["error"]
                .as_str()
                .unwrap()
                .contains(&work.path().display().to_string())
        );
        assert_eq!(runner.entry(&launch).unwrap(), entry);
        drop(lock);
        let cleaned = runner.cleanup(&launch, true).unwrap();
        assert_eq!(cleaned["directories_removed"], true);
        assert!(!work.path().try_exists().unwrap());
        assert!(runner.journal.load(&launch).is_none());
    }

    /// A `start` request for `launch` with `environment`.
    fn start_with(launch: &str, environment: &BTreeMap<String, String>) -> Request {
        let request = json!({"op": "start", "launch": launch, "argv": ["fixture.exe"],
                             "directory": "w", "environment": environment, "output": "w/o.log"});
        serde_json::from_value(request).unwrap()
    }

    #[test]
    fn a_start_with_a_credential_in_its_environment_is_refused_before_anything_is_made() {
        let state = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(state.path()).unwrap();
        held(&mut runner, "l1", &[credential_digest("token-a")]);
        for given in [[("AGENT_COORDINATOR_TOKEN", "t")], [("HOME_X", "token-a")]] {
            let request = start_with("l1", &environment(&given));
            let refused = format!("{:#}", runner.handle(request).unwrap_err());
            assert!(
                refused.contains("is not started: its environment"),
                "{refused}"
            );
            let entry = runner.journal.load("l1").unwrap();
            assert_eq!(entry.stage, Stage::Prepared, "the start was journaled");
        }
        let clean = start_with("l1", &environment(&[("PATH", "x")]));
        let failed = format!("{:#}", runner.handle(clean).unwrap_err());
        assert!(!failed.contains("its environment"), "{failed}");
    }

    /// Opens the pipe `name` as a launch would.
    fn open_pipe(name: &str) -> std::io::Result<std::fs::File> {
        use std::os::windows::fs::OpenOptionsExt;
        let mut options = std::fs::OpenOptions::new();
        options.access_mode(crate::service::pipe_policy::CLIENT_ACCESS);
        options.open(pipe_path(name).unwrap())
    }

    /// Gives `launch` at `runner` a coordinator pipe this account can open.
    fn serve_coordinator(runner: &mut Runner, launch: &str) {
        let me = super::super::token::current_user_sid().unwrap();
        let caller = Caller::new(launch, Role::Implementer);
        let pipe = coordinator_pipe::Server::for_account(caller, &me).unwrap();
        runner.coordinators.insert(launch.to_owned(), pipe);
    }

    #[test]
    fn only_a_launch_with_a_coordinator_pipe_is_told_its_path() {
        let state = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(state.path()).unwrap();
        let launch = unique("told");
        serve_coordinator(&mut runner, &launch);
        let command = Command {
            argv: vec!["fixture.exe".into()],
            directory: "w".into(),
            environment: environment(&[("agentc_coordinator_pipe", "forged"), ("PATH", "x")]),
            output: "w/o.log".into(),
        };
        let told = runner.with_coordinator_pipe(&launch, &command).unwrap();
        let path = format!(r"\\.\pipe\agentc-coordinator-{launch}");
        let expected = environment(&[("AGENTC_COORDINATOR_PIPE", path.as_str()), ("PATH", "x")]);
        assert_eq!(told.environment, expected);
        let other = runner.with_coordinator_pipe("other", &command).unwrap();
        assert_eq!(other, command, "a launch without a pipe is told nothing");
        runner.close_coordinator(&launch);
    }

    /// Has `runner` end `launch` by `op`: a `cleanup` or `terminate`
    /// request, or the drain's `kill`. What came of it is not looked at.
    fn end_by(runner: &mut Runner, op: &str, launch: &str) {
        if op == "kill" {
            let _ = Fleet::kill(runner, launch);
            return;
        }
        let request = json!({"op": op, "launch": launch});
        let _ = runner.handle(serde_json::from_value(request).unwrap());
    }

    #[test]
    fn cleanup_terminate_and_kill_remove_the_launch_s_coordinator_pipe() {
        let state = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(state.path()).unwrap();
        for op in ["cleanup", "terminate", "kill"] {
            let launch = unique(op);
            held(&mut runner, &launch, &[]);
            serve_coordinator(&mut runner, &launch);
            let name = coordinator_pipe::pipe_name(&launch);
            drop(open_pipe(&name).expect("the pipe is there before"));
            end_by(&mut runner, op, &launch);
            let gone = open_pipe(&name).unwrap_err();
            assert_eq!(gone.raw_os_error(), Some(2), "{op}: {gone}");
        }
    }
}
