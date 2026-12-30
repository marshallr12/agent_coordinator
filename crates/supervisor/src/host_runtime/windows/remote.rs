//! The host runtime of a supervisor that runs no launch itself: every
//! operation is a typed request to the role runner service, sent over its
//! pipe ([`super::pipe_client`]). The supervisor's account never holds a
//! launch's job, token or directories; the runner's does.
//!
//! What a launch runs comes from a [`Planner`], as in [`super::WindowsHost`].
//!
//! Three rules keep an unreliable connection from being mistaken for
//! knowledge:
//!
//! - An exchange that fails, a refusal and an answer that cannot be read
//!   are never "the launch ended". [`RemoteHost::observe`] answers running
//!   and [`RemoteHost::recover`] answers that the launch may be running.
//!   Only the runner's journal can say a launch is over without an exit
//!   seen: when `observe` fails and the journal, asked separately, no
//!   longer names the launch or says an earlier runner's launch ended (a
//!   runner restarted and reclaimed it), `observe` answers
//!   [`Observation::Gone`]. The one exception is a runner that stays silent
//!   for longer than Windows takes to start it again: then Windows' word is
//!   taken that neither the runner's process nor the launch's is there any
//!   more ([`unreached`]).
//! - A launch is started by one `start` request and never by a second: the
//!   runner refuses to prepare an id it has journaled, and this runtime
//!   forgets a launch's command once it asked for the start.
//! - Nothing is removed for a launch the runner says may still run.
//!
//! Once the service is asked to end, no launch is prepared or started any
//! more, and the wait for a clone is given up ([`Interrupt`]).
//!
//! A failure that repeats is logged once and then about once a minute with
//! a count ([`Quiet`]), not at every look.
use super::Planner;
use super::broker::{Role, checked_digests, credential_digest};
use super::candidate::CandidateSpec;
use super::clone_progress::{Part, Patience, Progress, Wait};
use super::followed::Followed;
use super::launch_clone::At;
use super::launcher::Staged;
use super::pipe_client::Client;
use super::process::Command;
use super::{scm, token_inventory};
use crate::host_runtime::{
    HostRuntime, LaunchIdentity, Observation, Recovery, Removed, StartIntent,
};
use crate::run_loop::Launch;
use crate::run_loop::record::LaunchRecord;
use crate::service::interrupt::{Interrupt, OVERDUE};
use crate::service::quiet::Quiet;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::{Duration, Instant};
use uuid::Uuid;

mod unreached;
use unreached::{Unheard, Unreached};

/// How long the host waits between two questions about a clone.
const CLONE_TICK: Duration = Duration::from_millis(250);

/// How long the runner is still waited for after a stop: in all, for a
/// launch that was not started, and for each request about one that was. It
/// goes on with what it was asked. Once this supervisor is gone it removes
/// the launches that were never started, and the next start asks where each
/// recorded launch stands.
const LATE_ANSWER: Duration = Duration::from_secs(15);

/// One request to the runner and its answer. An error means the exchange
/// failed and the request's outcome is unknown.
pub trait Link {
    fn ask(&mut self, request: &Value) -> Result<Value>;

    /// Says whether a `started` launch is being looked after. Ending one
    /// takes as many requests as it takes, so after a stop each has a limit
    /// of its own; all others share one. A link without limits ignores it.
    fn looks_after(&mut self, _started: bool) {}

    /// Closes what is kept open between two requests: a runner serves one
    /// client until it leaves. The next request connects again.
    fn leave(&mut self) {}
}

/// The link over the runner service's pipe. It connects when first needed
/// and again after a failed exchange; every connection verifies the pipe's
/// owner anew.
#[derive(Debug)]
pub struct PipeLink {
    pipe_name: String,
    runner_sid: String,
    client: Option<Client>,
    /// Says when the service is to end; answers are then waited for no
    /// longer than `late`.
    interrupt: Interrupt,
    late: Duration,
    /// How much of `late` the requests that share it have used.
    waited: Duration,
    /// Whether each request has the whole of `late` ([`Link::looks_after`]).
    started: bool,
    /// Set once an answer was given up: nothing more is asked after that,
    /// since the runner serves one request after another.
    given_up: bool,
}

impl PipeLink {
    /// A link to the pipe `pipe_name`, which the account `runner_sid` must
    /// own. Nothing is opened yet.
    pub fn new(pipe_name: &str, runner_sid: &str) -> Self {
        Self {
            pipe_name: pipe_name.to_owned(),
            runner_sid: runner_sid.to_owned(),
            client: None,
            interrupt: Interrupt::default(),
            late: LATE_ANSWER,
            waited: Duration::ZERO,
            started: false,
            given_up: false,
        }
    }

    /// This link, waiting [`LATE_ANSWER`] at most for its answers once
    /// `interrupt` says to stop.
    pub fn interrupted_by(mut self, interrupt: Interrupt) -> Self {
        self.interrupt = interrupt;
        self
    }

    /// How long the next answer may still be waited for after a stop.
    fn left(&self) -> Duration {
        let used = if self.started {
            Duration::ZERO
        } else {
            self.waited
        };
        self.late.saturating_sub(used)
    }

    /// One exchange over `client`, or over a new connection to the pipe
    /// `name` of the account `sid`, and the connection when it still works.
    fn exchange(
        client: Option<Client>,
        (name, sid): (&str, &str),
        request: &Value,
    ) -> (Option<Client>, Result<Value>) {
        let mut client = match client.map_or_else(|| Client::connect(name, sid), Ok) {
            Ok(client) => client,
            Err(error) => {
                return (
                    None,
                    Err(explained(error, sid, |name| {
                        scm::is_stopped(name).unwrap_or(false)
                    })),
                );
            }
        };
        let answer = client.ask(request);
        (answer.is_ok().then_some(client), answer)
    }
}

impl Link for PipeLink {
    /// Asks over the current connection, connecting first if there is
    /// none. A failed exchange drops the connection; the request is not
    /// sent again here.
    fn ask(&mut self, request: &Value) -> Result<Value> {
        ensure!(!self.given_up, OVERDUE);
        let client = self.client.take();
        let (name, sid) = (self.pipe_name.clone(), self.runner_sid.clone());
        let request = request.clone();
        let limit = self.interrupt.closing(self.left());
        let asked = limit.wait_for(move || Self::exchange(client, (&name, &sid), &request));
        if !self.started {
            self.waited += limit.used();
        }
        self.given_up = asked.is_err();
        let (client, answer) = asked?;
        self.client = client;
        answer
    }

    fn looks_after(&mut self, started: bool) {
        self.started = started;
    }

    fn leave(&mut self) {
        self.client = None;
    }
}

/// `error`, met when the pipe of the account `sid` was opened, with what a
/// person has to do when that account's service is `stopped`.
fn explained(error: anyhow::Error, sid: &str, stopped: impl Fn(&str) -> bool) -> anyhow::Error {
    let service = token_inventory::service_of(sid);
    match service.filter(|name| stopped(name)) {
        Some(name) => error.context(format!(
            "the service {name} is stopped; Windows starts it again after a crash, but only twice \
             a day: if it stays stopped, an administrator has to start it"
        )),
        None => error,
    }
}

/// What the runner's journal says about one launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Standing {
    /// The journal does not name it: nothing of it exists at the runner.
    Absent,
    /// The running runner holds it; `started` says whether it has a root.
    Held { started: bool },
    /// An earlier runner's, and Windows says it ended.
    Ended,
    /// An earlier runner's that may still run.
    MayRun,
}

/// Runs launches through a role runner reached over `L`.
pub struct RemoteHost<P: Planner, L: Link> {
    planner: P,
    /// Behind a cell because judging a saved record ([`HostRuntime::recover`])
    /// has to ask the runner and takes the runtime by shared reference.
    link: RefCell<L>,
    /// The command of each prepared launch, until its start is asked for.
    planned: BTreeMap<Uuid, Command>,
    /// Which failure lines to write; a cell for the same reason as `link`.
    quiet: RefCell<Quiet>,
    /// The job bounds each launch ran into, as the runner's last answer
    /// about it said; forgotten with the launch's cleanup.
    exceeded: BTreeMap<Uuid, Vec<String>>,
    /// The processor time each launch had used, by the runner's last
    /// answer that said; forgotten with the launch's cleanup.
    cpu_ms: BTreeMap<Uuid, u64>,
    /// What has been read of each harness launch's output; a cell for the
    /// same reason as `link`, and forgotten with the launch's cleanup.
    outputs: RefCell<BTreeMap<Uuid, Followed>>,
    /// What Windows can be asked about each launch while its runner does not
    /// answer; a cell for the same reason as `link`.
    unreached: RefCell<Unreached>,
    /// The commit each launch's clone was made at; forgotten with the
    /// launch's cleanup.
    bases: BTreeMap<Uuid, String>,
    /// Gives up a preparation when the service is to end.
    interrupt: Interrupt,
    /// How long a clone is waited for.
    patience: Patience,
}

impl<P: Planner, L: Link> RemoteHost<P, L> {
    /// A runtime whose launches follow `planner` and run at the runner
    /// behind `link`.
    pub fn new(planner: P, link: L) -> Self {
        Self {
            planner,
            link: RefCell::new(link),
            planned: BTreeMap::new(),
            quiet: RefCell::new(Quiet::default()),
            exceeded: BTreeMap::new(),
            cpu_ms: BTreeMap::new(),
            outputs: RefCell::default(),
            unreached: RefCell::default(),
            bases: BTreeMap::new(),
            interrupt: Interrupt::default(),
            patience: Patience::default(),
        }
    }

    /// This runtime, waiting for a clone as `patience` says.
    pub fn waiting(mut self, patience: Patience) -> Self {
        self.patience = patience;
        self
    }

    /// This runtime, preparing and starting nothing once `interrupt` says to
    /// stop.
    pub fn interrupted_by(mut self, interrupt: Interrupt) -> Self {
        self.interrupt = interrupt;
        self
    }

    /// Has the runner make `launch`'s clone, when its planner names a
    /// commit, and waits for it as [`Wait`] says. A commit that
    /// cannot be had, or a clone that fails, takes the prepared launch with
    /// it.
    fn make_clone(&mut self, launch: &Launch) -> Result<()> {
        let cloned = match self.planner.clone_at(launch) {
            Ok(None) => return Ok(()),
            Ok(Some(at)) => self.cloned(launch, &at),
            Err(error) => Err(error),
        };
        if cloned.is_err() {
            let mut request = Self::about("cleanup", launch);
            request["remove_directories"] = json!(true);
            let _ = self.call(request);
        }
        self.bases
            .insert(launch.session_id, cloned.context("clone the repository")?);
        Ok(())
    }

    /// Asks for the clone at `at` and then how it goes until it is made,
    /// answering the commit it was made at.
    fn cloned(&mut self, launch: &Launch, at: &At) -> Result<String> {
        self.interrupt.check()?;
        let mut request = Self::about("clone", launch);
        request["at"] = json!(at);
        self.call(request)?;
        let mut wait = Wait::new(self.patience, Instant::now());
        loop {
            self.interrupt.check()?;
            let answer = self.call(Self::about("cloned", launch))?;
            if answer["done"] == true {
                let base = answer["base"]
                    .as_str()
                    .context("the runner named no commit")?;
                ensure!(
                    base == at.revision(),
                    "the clone is at {base}, not at {}",
                    at.revision()
                );
                note_times(launch, &answer);
                return Ok(base.to_owned());
            }
            wait.look(progress_in(&answer), Instant::now())?;
            std::thread::sleep(CLONE_TICK);
        }
    }

    /// What `launch` printed so far, at most `limit` bytes, read by its
    /// runner, whatever the launch runs.
    pub(super) fn printed(&self, launch: &Launch, limit: usize) -> Result<Vec<u8>> {
        let (_, command) = self.planner.plan(launch)?;
        let mut link = self.link.borrow_mut();
        super::probe_round::read_at(&mut *link, &command.output, 0, limit)
    }

    /// Whether the runner finds a file at `path`.
    pub(super) fn finds(&self, path: &std::path::Path) -> bool {
        let mut link = self.link.borrow_mut();
        super::probe_round::size_at(&mut *link, path).is_ok()
    }

    /// Logs `text` under `key`, unless it only repeats the last line there.
    fn log(&self, key: &str, text: &str) {
        let lines = self.quiet.borrow_mut().lines(key, text, Instant::now());
        for line in lines {
            eprintln!("agentc-supervisor run: {line}");
        }
    }

    /// After `observe` failed with `error`: the launch is gone when the
    /// runner's journal no longer names it or says it ended, or the runner
    /// stays silent and Windows says so ([`Self::silent`]); otherwise it still
    /// counts as running.
    fn unobserved(&self, launch: &Launch, error: &anyhow::Error) -> Observation {
        let id = launch.session_id.to_string();
        match self.standing(&id) {
            Ok(Standing::Absent | Standing::Ended) => {
                let why = format!("the runner no longer holds launch {id}, so it ended unseen");
                self.log("observe", &format!("{why} ({error:#})"));
                Observation::Gone
            }
            Ok(_) => {
                self.unreached.borrow_mut().heard(launch.session_id);
                self.log("observe", &format!("observe the launch: {error:#}"));
                Observation::Running
            }
            Err(_) if self.silent(launch.session_id, error) => Observation::Gone,
            Err(_) => Observation::Running,
        }
    }

    /// Whether the launch `session` has ended although its runner cannot be
    /// asked, which failed with `error`: the runner stayed away for longer
    /// than Windows takes to start it again, and Windows says that nothing
    /// of the launch runs. Logs what it comes to.
    fn silent(&self, session: Uuid, error: &anyhow::Error) -> bool {
        let unheard = (self.unreached.borrow_mut()).unheard(session, Instant::now());
        let what = match unheard {
            Unheard::Wait => format!("ask the runner about launch {session}: {error:#}"),
            Unheard::Ended => format!(
                "launch {session} has ended: its runner stays away, and neither the runner's \
                 process nor the launch's is there any more ({error:#})"
            ),
            Unheard::MayRun => format!(
                "launch {session} may still run although its runner stays away, so its attempt \
                 is not released ({error:#})"
            ),
        };
        self.log("observe", &what);
        unheard == Unheard::Ended
    }

    /// Sends `request` and returns the runner's answer if it says `ok`. A
    /// refusal is an error that carries the runner's reason.
    fn call(&self, request: Value) -> Result<Value> {
        let answer = self.link.borrow_mut().ask(&request)?;
        if answer["ok"] == json!(true) {
            return Ok(answer);
        }
        let reason = answer["error"].as_str().unwrap_or("no reason given");
        bail!("the runner refused {}: {reason}", request["op"])
    }

    /// Has the runner write each file the planner names for `launch` into
    /// its control directory. A failure refuses the launch's preparation;
    /// the caller's cleanup removes what was prepared. A service that is to
    /// end stages no further file.
    fn stage(&mut self, launch: &Launch) -> Result<()> {
        for (file, text) in self.planner.staged(launch)? {
            self.interrupt.check()?;
            let mut request = Self::about("stage", launch);
            request["file"] = json!(file);
            request["text"] = json!(text);
            self.call(request)?;
        }
        Ok(())
    }

    /// Reads what a harness launch's output has gained since it was last
    /// read, and says how long the file was when the runner last
    /// answered: its last known length when the runner cannot be asked or
    /// refuses now. `None` for a launch that runs no harness or whose start
    /// was not asked for yet: it has printed nothing.
    fn follow(&self, launch: &Launch) -> Option<u64> {
        if !self.planner.harness() || self.planned.contains_key(&launch.session_id) {
            return None;
        }
        let (_, command) = self.planner.plan(launch).ok()?;
        let mut outputs = self.outputs.borrow_mut();
        let followed = outputs.entry(launch.session_id).or_default();
        while let Some(request) = followed.request(&command.output) {
            let more = self
                .call(request)
                .is_ok_and(|answer| followed.take(&answer));
            if !more {
                break;
            }
        }
        Some(followed.size())
    }

    /// Whether the launch `id` has an output at the runner. Fails while the
    /// launch may still write to it, or when the runner cannot say.
    fn has_output(&self, id: &str) -> Result<bool> {
        let over = match self.standing(id)? {
            Standing::Absent => return Ok(false),
            Standing::Ended => true,
            Standing::Held { started } => !started || self.root_exited(id),
            Standing::MayRun => false,
        };
        ensure!(over, "launch {id} may still write to its output");
        Ok(true)
    }

    /// Reads what `followed` lacks of the file `output`, to its end. A file
    /// that is not there ends it too, with what was read of it before.
    fn read_out(&self, followed: &mut Followed, output: &Path) -> Result<()> {
        while let Some(request) = followed.request(output) {
            let answer = self.link.borrow_mut().ask(&request)?;
            if answer["missing"] == json!(true) {
                return Ok(());
            }
            let reason = answer["error"].as_str().unwrap_or("no reason given");
            ensure!(answer["ok"] == json!(true), "read the output: {reason}");
            if !followed.take(&answer) {
                break;
            }
        }
        ensure!(followed.whole(), "the output was not read to its end");
        Ok(())
    }

    /// The request `op` about `launch`.
    fn about(op: &str, launch: &Launch) -> Value {
        json!({ "op": op, "launch": launch.session_id.to_string() })
    }

    /// Where the runner's journal has the launch `id`. An unreadable entry
    /// could be this launch's, so the launch then counts as one that may
    /// run.
    fn standing(&self, id: &str) -> Result<Standing> {
        let answer = self.call(json!({ "op": "recover" }))?;
        let launches = answer["launches"].as_array();
        let listed = launches.context("the runner's journal answer names no launches")?;
        let Some(entry) = listed.iter().find(|entry| entry["launch"] == id) else {
            let torn = answer["unreadable"]
                .as_array()
                .is_none_or(|u| !u.is_empty());
            return Ok(if torn {
                Standing::MayRun
            } else {
                Standing::Absent
            });
        };
        let started = entry["stage"] != "prepared" && entry["stage"] != "ended";
        Ok(match entry["verdict"].as_str() {
            Some("held") => Standing::Held { started },
            Some("ended") => Standing::Ended,
            _ => Standing::MayRun,
        })
    }

    /// After a start that failed or whose answer was lost, the launch may
    /// run all the same, and the loop is about to release its attempt. The
    /// runner is asked to end whatever started; the start stays failed.
    fn undo_start(&self, launch: &Launch, error: anyhow::Error) -> anyhow::Error {
        match self.call(Self::about("terminate", launch)) {
            Ok(_) => error.context("the start failed; the runner ended whatever had started"),
            Err(second) => error.context(format!(
                "the start failed and the runner could not be asked to end it ({second:#})"
            )),
        }
    }

    /// The digests of the coordinator credentials the planner names for
    /// `launch` (those the host holds, which the launch must never carry),
    /// in order and without repeats, as the runner accepts them. An empty
    /// credential, or more credentials than a grant may carry, refuses the
    /// launch rather than leaving one out of the secret scan.
    fn credential_digests(&self, launch: &Launch) -> Result<Vec<String>> {
        let tokens = self.planner.coordinator_credentials(launch)?;
        let empty = tokens.iter().any(String::is_empty);
        ensure!(!empty, "a coordinator credential of the launch is empty");
        let digests: BTreeSet<String> = tokens.iter().map(|t| credential_digest(t)).collect();
        let digests: Vec<String> = digests.into_iter().collect();
        checked_digests(&digests)?;
        Ok(digests)
    }

    /// The candidate the planner names for `launch`, which only a
    /// reviewer's planner may: an implementer has no candidate context, so
    /// one named for it is a planning mistake and refuses the launch.
    fn reviewers_candidate(&self, launch: &Launch) -> Result<Option<CandidateSpec>> {
        let candidate = self.planner.candidate(launch)?;
        ensure!(
            candidate.is_none() || self.planner.role() == Role::Reviewer,
            "only a reviewer launch has a candidate"
        );
        Ok(candidate)
    }

    /// [`HostRuntime::cleanup`], as it is asked for.
    fn remove(&mut self, launch: &Launch) -> Result<Removed> {
        let id = launch.session_id.to_string();
        self.planned.remove(&launch.session_id);
        self.exceeded.remove(&launch.session_id);
        self.cpu_ms.remove(&launch.session_id);
        self.outputs.borrow_mut().remove(&launch.session_id);
        self.bases.remove(&launch.session_id);
        let op = match self.standing(&id)? {
            Standing::Absent => return Ok(Removed::Nothing),
            Standing::Held { .. } => "cleanup",
            Standing::Ended => "reclaim",
            Standing::MayRun => bail!("launch {id} may still run; nothing of it is removed"),
        };
        let mut request = Self::about(op, launch);
        request["remove_directories"] = json!(true);
        self.call(request).map(|_| Removed::Launch)
    }

    /// Whether the root of a launch the runner holds has been seen to end.
    fn root_exited(&self, id: &str) -> bool {
        let observed = self.call(json!({ "op": "observe", "launch": id, "wait_ms": 0 }));
        observed.is_ok_and(|answer| answer["state"] == "exited")
    }
}

impl<P: Planner, L: Link> HostRuntime for RemoteHost<P, L> {
    /// Has the runner create the launch's profile, directories and desktop,
    /// and says which package, job owner and executable identify it. The
    /// planner names the role ([`Planner::role`]): the runner journals it
    /// and the task, which for an implementer names the launch's candidate
    /// ref at the publication broker, and refuses a role it does not serve.
    /// A reviewer's planner may name a candidate, which the runner prepares
    /// with the launch; one named for any other role refuses the launch
    /// before the runner is asked. A [`Launch`] carries no coordinator attempt or
    /// generation, so none is sent: the supervisor's own authority record
    /// ([`crate::service::authority`]) holds them. The digests of the
    /// coordinator credentials the planner names for the launch go with it
    /// as `known_digests`, which the runner journals and the publication
    /// broker's secret scan refuses; a launch whose planner names none
    /// sends no such field. Every launch asks for a coordinator pipe of its
    /// own (`coordinator`), through which its runner forwards its calls to
    /// this supervisor's launch-calls pipe; while no coordinator loop
    /// serves that pipe, each call is answered `coordinator_unavailable`.
    fn prepare(&mut self, launch: &Launch) -> Result<StartIntent> {
        self.interrupt.check()?;
        self.link.get_mut().looks_after(false);
        self.planner.admit(launch)?;
        let (spec, command) = self.planner.plan(launch)?;
        let digests = self.credential_digests(launch)?;
        let mut request = Self::about("prepare", launch);
        request["spec"] = serde_json::to_value(&spec)?;
        request["role"] = json!(self.planner.role());
        request["task"] = json!(launch.suggestion.task);
        request["coordinator"] = json!(true);
        if !digests.is_empty() {
            request["known_digests"] = json!(digests);
        }
        if let Some(candidate) = self.reviewers_candidate(launch)? {
            request["candidate"] = serde_json::to_value(candidate)?;
        }
        let answer = self.call(request)?;
        self.stage(launch)?;
        self.make_clone(launch)?;
        let text = |field: &str| answer[field].as_str().map(str::to_owned);
        let intent = StartIntent {
            boot_id: String::new(),
            source: None,
            executable: command.argv.first().cloned(),
            container: text("package_sid"),
            job: text("job_owner"),
        };
        self.planned.insert(launch.session_id, command);
        let unreached = self.unreached.get_mut();
        unreached.prepared(launch.session_id, intent.job.clone());
        Ok(intent)
    }

    /// Stages `prompt` as the launch's prompt file when its planner runs a
    /// harness; any other launch reads none. A service that is to end
    /// stages nothing.
    fn stage_prompt(&mut self, launch: &Launch, prompt: &str) -> Result<()> {
        self.interrupt.check()?;
        if !self.planner.harness() {
            return Ok(());
        }
        let mut request = Self::about("stage", launch);
        request["file"] = json!(Staged::Prompt);
        request["text"] = json!(prompt);
        self.call(request).map(|_| ())
    }

    /// The length of a harness launch's output file, as its runner last
    /// said; reading it also takes in what the file has gained.
    fn output_size(&self, launch: &Launch) -> Option<u64> {
        self.follow(launch)
    }

    /// A harness launch's output from its first byte, as far as its runner
    /// has let it be read and up to what is kept ([`Followed`]).
    fn output(&self, launch: &Launch) -> Option<Vec<u8>> {
        self.follow(launch)?;
        let outputs = self.outputs.borrow();
        outputs
            .get(&launch.session_id)
            .map(|read| read.bytes().to_vec())
    }

    /// Closes the connection to the runner, which serves nobody else while
    /// it is open.
    fn leave(&mut self) {
        self.link.get_mut().leave();
    }

    /// A harness launch's whole output once the launch is over. What was
    /// read of it before is the answer when the runner has removed it since.
    fn final_output(&self, launch: &Launch) -> Result<Option<Vec<u8>>> {
        if !self.planner.harness() {
            return Ok(None);
        }
        let there = self.has_output(&launch.session_id.to_string())?;
        let (_, command) = self.planner.plan(launch)?;
        let mut outputs = self.outputs.borrow_mut();
        let followed = outputs.entry(launch.session_id).or_default();
        if there {
            self.read_out(followed, &command.output)?;
        }
        let bytes = followed.bytes();
        Ok((!bytes.is_empty()).then(|| bytes.to_vec()))
    }

    /// The commit the launch's clone was made at, once its runner made it.
    fn base(&self, launch: &Launch) -> Option<String> {
        self.bases.get(&launch.session_id).cloned()
    }

    /// Asks the runner to start the planned command, once. The command is
    /// forgotten before the request goes out, so a failed exchange cannot
    /// be followed by a second start. Nothing is started once the service
    /// is asked to end.
    fn start(&mut self, launch: &Launch) -> Result<LaunchIdentity> {
        self.interrupt.check()?;
        let command = self.planned.remove(&launch.session_id);
        let command = command.context("the launch was not prepared, or its start was asked for")?;
        let mut request = Self::about("start", launch);
        request["argv"] = json!(command.argv);
        request["directory"] = json!(command.directory);
        request["environment"] = json!(command.environment);
        request["output"] = json!(command.output);
        if self.planner.harness() {
            // Only named when asked for, so an older runner still reads
            // every other planner's start.
            request["provider_credential"] = json!(true);
        }
        let answer = match self.call(request) {
            Ok(answer) => answer,
            Err(error) => return Err(self.undo_start(launch, error)),
        };
        self.link.get_mut().looks_after(true);
        let pid = answer["pid"]
            .as_u64()
            .and_then(|pid| u32::try_from(pid).ok());
        let identity = LaunchIdentity {
            pid: pid.context("the runner's answer names no root process")?,
            started: answer["created"].as_u64(),
        };
        let root = (identity.pid, identity.started);
        self.unreached.get_mut().started(launch.session_id, root);
        Ok(identity)
    }

    /// The root's exit, once the runner reports it, or
    /// [`Observation::Gone`] when the runner no longer holds the launch
    /// ([`Self::unobserved`]). Anything else, including every other
    /// failure to ask, is running.
    fn observe(&mut self, launch: &Launch) -> Observation {
        let mut request = Self::about("observe", launch);
        request["wait_ms"] = json!(0);
        match self.call(request) {
            Ok(answer) => {
                self.quiet.borrow_mut().clear("observe");
                self.unreached.get_mut().heard(launch.session_id);
                let exceeded = exceeded_in(&answer);
                if !exceeded.is_empty() {
                    self.exceeded.insert(launch.session_id, exceeded);
                }
                if let Some(used) = answer["cpu_ms"].as_u64() {
                    self.cpu_ms.insert(launch.session_id, used);
                }
                exit_in(&answer)
            }
            Err(error) => self.unobserved(launch, &error),
        }
    }

    /// The job bounds the runner said the launch ran into; the runner has
    /// killed such a launch.
    fn exceeded(&mut self, launch: &Launch) -> Vec<String> {
        let known = self.exceeded.get(&launch.session_id);
        known.cloned().unwrap_or_default()
    }

    /// The processor time the runner last said the launch's job had used.
    fn cpu_ms(&mut self, launch: &Launch) -> Option<u64> {
        self.cpu_ms.get(&launch.session_id).copied()
    }

    /// Has the runner put the stop marker in the launch's control directory.
    fn request_stop(&mut self, launch: &Launch) {
        if let Err(error) = self.call(Self::about("request_stop", launch)) {
            self.log(
                "request_stop",
                &format!("ask the launch to stop: {error:#}"),
            );
        }
    }

    /// Has the runner end every process in the launch's job.
    fn terminate(&mut self, launch: &Launch) {
        match self.call(Self::about("terminate", launch)) {
            Ok(answer) if answer["quiescent"] == json!(true) => {}
            Ok(_) => self.log("terminate", "the launch's job did not empty"),
            Err(error) => self.log("terminate", &format!("terminate the launch: {error:#}")),
        }
    }

    /// Asks the runner where the recorded launch stands. It has ended when
    /// the runner's journal does not name it, when Windows says an earlier
    /// runner's launch ended, or when the running runner holds it and its
    /// root is not running. Whatever the runner cannot say leaves the launch
    /// possibly running, and so does a runner that cannot be asked, until it
    /// stayed away for long and Windows says the launch ended
    /// ([`Self::silent`]).
    fn recover(&self, record: &LaunchRecord, _now_ms: i64) -> Recovery {
        let id = record.session_id.to_string();
        let standing = self.standing(&id);
        if standing.is_ok() {
            self.unreached.borrow_mut().heard(record.session_id);
        }
        let ended = match standing {
            Ok(Standing::Absent | Standing::Ended) => true,
            Ok(Standing::Held { started }) => !started || self.root_exited(&id),
            Ok(Standing::MayRun) => false,
            Err(error) => {
                let root = record.pid.map(|pid| (pid, record.start_ticks));
                let (session, owner) = (record.session_id, record.job.as_deref());
                (self.unreached.borrow_mut()).recorded(session, owner, root);
                self.silent(session, &error)
            }
        };
        if ended {
            Recovery::Ended
        } else {
            Recovery::MayBeRunning
        }
    }

    /// Has the runner end the launch and remove its desktop, profile and
    /// directories. A launch that may still run is left whole. A launch
    /// the runner's journal does not name left nothing there: a prepare
    /// that fails or is refused removes what it made.
    fn cleanup(&mut self, launch: &Launch) -> Result<Removed> {
        let removed = self.remove(launch);
        if removed.is_ok() {
            self.unreached.get_mut().forget(launch.session_id);
        }
        self.link.get_mut().looks_after(false);
        removed
    }
}

/// How far a `cloned` answer says the clone is. One that does not say is
/// given Git's time, as every clone once was.
fn progress_in(answer: &Value) -> Progress {
    let unsaid = Progress {
        part: Part::Git,
        steps: 0,
    };
    serde_json::from_value(answer.clone()).unwrap_or(unsaid)
}

/// Logs how long each part of `launch`'s clone took, when `answer` says.
fn note_times(launch: &Launch, answer: &Value) {
    let seconds = |field: &str| answer[field].as_u64().map(|ms| ms as f64 / 1000.0);
    if let (Some(check), Some(git)) = (seconds("check_ms"), seconds("git_ms")) {
        eprintln!(
            "agentc-supervisor run: clone of launch {}: {check:.1} s to check the pinned tools, \
             {git:.1} s for Git",
            launch.session_id
        );
    }
}

/// The job bounds an `observe` answer names; an older runner names none.
fn exceeded_in(answer: &Value) -> Vec<String> {
    let names = answer["exceeded"].as_array().into_iter().flatten();
    names.filter_map(Value::as_str).map(str::to_owned).collect()
}

/// The exit an `observe` answer reports; an answer without an exit code
/// is still running.
fn exit_in(answer: &Value) -> Observation {
    match (answer["state"].as_str(), answer["code"].as_u64()) {
        // An NTSTATUS exit code keeps its 32 bits and shows negative.
        (Some("exited"), Some(code)) => Observation::Exited {
            code: code as u32 as i32,
        },
        _ => Observation::Running,
    }
}

#[cfg(test)]
mod clone_tests;
#[cfg(test)]
mod crash_tests;
#[cfg(test)]
mod final_tests;
#[cfg(test)]
mod left_tests;
#[cfg(test)]
mod slow_tests;
#[cfg(test)]
mod stop_tests;

#[cfg(test)]
mod tests {
    use super::super::broker::MAX_KNOWN_DIGESTS;
    use super::super::job::Limits;
    use super::super::launcher::LaunchSpec;
    use super::super::pipe::{Accepted, Line, Pipe};
    use super::super::runner::{Runner, answer};
    use super::*;
    use crate::config::Config;
    use crate::run_loop::Suggestion;
    use crate::run_loop::lease::Lease;
    use std::rc::Rc;

    /// A runner that answers from a script and remembers what it was asked.
    #[derive(Default)]
    struct Script {
        asked: Vec<Value>,
        /// The journal `recover` reports.
        journal: Vec<Value>,
        unreadable: Vec<String>,
        /// What `observe` answers.
        state: &'static str,
        /// Requests whose exchange fails, by `op`.
        broken: Vec<&'static str>,
        /// Requests the runner refuses, by `op`.
        refused: Vec<&'static str>,
        /// The commit `cloned` says the clone was made at.
        base: &'static str,
    }

    /// A link to a shared [`Script`].
    #[derive(Clone, Default)]
    struct Fake(Rc<RefCell<Script>>);

    impl Link for Fake {
        fn ask(&mut self, request: &Value) -> Result<Value> {
            let mut script = self.0.borrow_mut();
            script.asked.push(request.clone());
            let op = request["op"].as_str().unwrap_or("");
            if script.broken.contains(&op) {
                bail!("the pipe broke");
            }
            if script.refused.contains(&op) {
                return Ok(json!({"ok": false, "error": "refused by the test"}));
            }
            Ok(match op {
                "prepare" => json!({"ok": true, "package_sid": "S-1-15-2-7",
                                    "job_owner": "runner:10:500", "desktop": "s\\d"}),
                "start" => json!({"ok": true, "pid": 4242, "created": 77}),
                "observe" => json!({"ok": true, "state": script.state, "code": 3_221_225_786_u64}),
                "terminate" => json!({"ok": true, "quiescent": true}),
                "cloned" => json!({"ok": true, "done": true, "base": script.base}),
                "recover" => json!({"ok": true, "launches": script.journal,
                                    "unreadable": script.unreadable}),
                // What follows the offset in a file of 11 bytes.
                "read" => {
                    let from = request["offset"].as_u64().unwrap_or(0) as usize;
                    json!({"ok": true, "size": 11, "hex": hex::encode(&b"{\"a\":1}\nxyz"[from..])})
                }
                _ => json!({"ok": true}),
            })
        }
    }

    impl Fake {
        /// The `op` of every request so far.
        fn ops(&self) -> Vec<String> {
            let script = self.0.borrow();
            let op = |request: &Value| request["op"].as_str().unwrap_or("").to_owned();
            script.asked.iter().map(op).collect()
        }
    }

    /// Plans the same fixed boundary and command for every launch.
    pub(super) struct Fixed;

    impl Planner for Fixed {
        fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)> {
            let spec = LaunchSpec {
                profile: format!("agentc.test.{}", launch.session_id.simple()),
                less_privileged: true,
                capabilities: vec![],
                limits: Limits {
                    processes: 4,
                    process_memory_mb: 64,
                    job_memory_mb: 128,
                    cpu_percent: 0,
                    stop_when_exceeded: false,
                },
                control: "c".into(),
                work: "w".into(),
            };
            let command = Command {
                argv: vec!["fixture.exe".into(), "run".into()],
                directory: "w".into(),
                environment: BTreeMap::new(),
                output: "w/out.log".into(),
            };
            Ok((spec, command))
        }
    }

    pub(super) fn launch() -> Launch {
        let suggestion = Suggestion {
            task: "t".into(),
            revision: 1,
            title: String::new(),
        };
        Launch::plan(&Config::default(), "p", suggestion)
    }

    fn host() -> (RemoteHost<Fixed, Fake>, Fake) {
        let fake = Fake::default();
        fake.0.borrow_mut().state = "running";
        (RemoteHost::new(Fixed, fake.clone()), fake)
    }

    /// The record of `launch` once it started.
    fn record(launch: &Launch) -> LaunchRecord {
        let lease = Lease {
            attempt: "a1".into(),
            generation: 1,
            renew_after_seconds: 60,
            progress_age_ms: 0,
        };
        LaunchRecord::new(launch, &lease, &StartIntent::default(), 0)
    }

    /// A journal line for `launch` as `recover` reports it.
    fn journaled(launch: &Launch, stage: &str, verdict: &str) -> Value {
        json!({"launch": launch.session_id.to_string(), "stage": stage, "verdict": verdict})
    }

    #[test]
    fn a_launch_is_prepared_and_started_by_typed_requests_and_identified() {
        let ((mut host, fake), launch) = (host(), launch());
        let intent = host.prepare(&launch).unwrap();
        assert_eq!(intent.container.as_deref(), Some("S-1-15-2-7"));
        assert_eq!(intent.job.as_deref(), Some("runner:10:500"));
        assert_eq!(intent.executable.as_deref(), Some("fixture.exe"));
        let identity = host.start(&launch).unwrap();
        assert_eq!((identity.pid, identity.started), (4242, Some(77)));
        let asked = fake.0.borrow().asked.clone();
        assert_eq!(asked[0]["spec"]["less_privileged"], true);
        assert_eq!(asked[0]["role"], "implementer");
        assert_eq!(asked[0]["task"], launch.suggestion.task);
        assert_eq!(asked[0]["coordinator"], true, "a coordinator pipe");
        for unknown in ["attempt", "generation"] {
            assert!(asked[0].get(unknown).is_none(), "{unknown} was sent");
        }
        assert_eq!(asked[1]["argv"], json!(["fixture.exe", "run"]));
        assert_eq!(asked[1]["launch"], launch.session_id.to_string());
    }

    /// [`Fixed`]'s plan as the role `0`, each launch with a candidate when
    /// `1` says so.
    struct Sided(Role, bool);

    impl Planner for Sided {
        fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)> {
            Fixed.plan(launch)
        }

        fn role(&self) -> Role {
            self.0
        }

        fn candidate(&self, launch: &Launch) -> Result<Option<CandidateSpec>> {
            let (spec, _) = Fixed.plan(launch)?;
            let candidate = CandidateSpec {
                launch: spec,
                source: "s".into(),
                shell: "sh.exe".into(),
                shim: "shim.exe".into(),
                reviewer_temp: "t".into(),
                path: vec!["bin".into()],
                toolchain: None,
            };
            Ok(self.1.then_some(candidate))
        }
    }

    /// What a host planning as `planner` asks at `prepare`, or why it
    /// asked nothing.
    fn prepared_as(planner: Sided) -> Result<Vec<Value>> {
        let fake = Fake::default();
        let mut host = RemoteHost::new(planner, fake.clone());
        host.prepare(&launch())?;
        Ok(fake.0.borrow().asked.clone())
    }

    #[test]
    fn a_reviewers_planner_sends_its_role_and_its_candidate_as_the_runner_reads_them() {
        let asked = prepared_as(Sided(Role::Reviewer, true)).unwrap();
        assert_eq!(asked[0]["role"], "reviewer");
        assert_eq!(asked[0]["candidate"]["shell"], "sh.exe");
        // The runner's own request type takes the whole line, candidate included.
        let read: super::super::runner::Request = serde_json::from_value(asked[0].clone()).unwrap();
        assert!(format!("{read:?}").contains("reviewer_temp"), "{read:?}");
        let bare = prepared_as(Sided(Role::Reviewer, false)).unwrap();
        assert_eq!(bare[0]["role"], "reviewer");
        assert!(bare[0].get("candidate").is_none(), "{}", bare[0]);
    }

    /// [`Fixed`]'s plan with two staged files, refused at admission when
    /// `0` says so.
    struct Staging(bool);

    impl Planner for Staging {
        fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)> {
            Fixed.plan(launch)
        }

        fn admit(&self, _launch: &Launch) -> Result<()> {
            anyhow::ensure!(!self.0, "the build is not recorded");
            Ok(())
        }

        fn staged(&self, _launch: &Launch) -> Result<Vec<(Staged, String)>> {
            let files = [
                (Staged::RoleSettings, "{}\n"),
                (Staged::LaunchShell, "#!/bin/sh\n"),
            ];
            Ok(files.map(|(file, text)| (file, text.to_owned())).into())
        }
    }

    #[test]
    fn a_planners_files_are_staged_after_the_prepare_as_the_runner_reads_them() {
        let (fake, launch) = (Fake::default(), launch());
        let mut host = RemoteHost::new(Staging(false), fake.clone());
        host.prepare(&launch).unwrap();
        let asked = fake.0.borrow().asked.clone();
        let ops: Vec<&str> = asked.iter().map(|r| r["op"].as_str().unwrap()).collect();
        assert_eq!(ops, ["prepare", "stage", "stage"]);
        assert_eq!(asked[1]["file"], "role_settings");
        assert_eq!(asked[2]["file"], "launch_shell");
        assert_eq!(asked[2]["text"], "#!/bin/sh\n");
        assert_eq!(asked[2]["launch"], launch.session_id.to_string());
        for request in &asked[1..] {
            let read: super::super::runner::Request =
                serde_json::from_value(request.clone()).unwrap();
            assert!(format!("{read:?}").starts_with("Stage"), "{read:?}");
        }
    }

    /// [`Fixed`]'s plan, said to run a harness.
    struct Credentialed;

    impl Planner for Credentialed {
        fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)> {
            Fixed.plan(launch)
        }

        fn harness(&self) -> bool {
            true
        }
    }

    #[test]
    fn a_harness_launchs_prompt_is_staged_and_its_output_followed_by_its_runner() {
        let (fake, launch) = (Fake::default(), launch());
        let mut host = RemoteHost::new(Credentialed, fake.clone());
        host.stage_prompt(&launch, "do the task\n").unwrap();
        assert_eq!(host.output_size(&launch), Some(11));
        assert_eq!(host.output(&launch).unwrap(), b"{\"a\":1}\nxyz");
        let asked = fake.0.borrow().asked.clone();
        let staged = (&asked[0]["op"], &asked[0]["file"], &asked[0]["text"]);
        assert_eq!(
            staged,
            (&json!("stage"), &json!("prompt"), &json!("do the task\n"))
        );
        let (_, command) = Fixed.plan(&launch).unwrap();
        let name = command.output.file_name().unwrap().to_str().unwrap();
        assert_eq!(
            (&asked[1]["relative"], &asked[1]["offset"]),
            (&json!(name), &json!(0))
        );
        assert_eq!(asked[2]["offset"], 11, "the next read goes on from there");
        for request in &asked {
            let read: Result<super::super::runner::Request, _> =
                serde_json::from_value(request.clone());
            assert!(read.is_ok(), "the runner does not read {request}");
        }
    }

    #[test]
    fn an_output_that_cannot_be_read_now_keeps_its_last_length_and_goes_with_the_cleanup() {
        let (fake, launch) = (Fake::default(), launch());
        let mut host = RemoteHost::new(Credentialed, fake.clone());
        assert_eq!(host.output_size(&launch), Some(11));
        fake.0.borrow_mut().broken = vec!["read"];
        assert_eq!(host.output_size(&launch), Some(11), "the length last seen");
        assert_eq!(host.output(&launch).unwrap().len(), 11);
        host.cleanup(&launch).unwrap();
        assert_eq!(host.output_size(&launch), Some(0), "nothing is held of it");
    }

    #[test]
    fn a_fixtures_launch_is_staged_no_prompt_and_has_no_output_to_read() {
        let ((mut host, fake), launch) = (host(), launch());
        host.stage_prompt(&launch, "unread").unwrap();
        assert_eq!(host.output_size(&launch), None);
        assert!(host.output(&launch).is_none());
        assert!(fake.0.borrow().asked.is_empty(), "the runner was asked");
    }

    #[test]
    fn only_a_planner_that_says_so_asks_for_the_provider_credential_at_the_start() {
        let (fake, launch) = (Fake::default(), launch());
        let mut host = RemoteHost::new(Credentialed, fake.clone());
        host.prepare(&launch).unwrap();
        host.start(&launch).unwrap();
        let start = fake.0.borrow().asked[1].clone();
        assert_eq!(start["provider_credential"], true);
        let named = start["environment"].as_object().unwrap();
        assert!(!named.keys().any(|name| name.contains("TOKEN")), "{start}");
        let ((mut plain, fake), launch) = (self::host(), self::launch());
        plain.prepare(&launch).unwrap();
        plain.start(&launch).unwrap();
        let start = fake.0.borrow().asked[1].clone();
        assert!(start.get("provider_credential").is_none(), "{start}");
    }

    #[test]
    fn a_launch_its_planner_does_not_admit_is_refused_before_the_runner_is_asked() {
        let fake = Fake::default();
        let mut host = RemoteHost::new(Staging(true), fake.clone());
        let refused = host.prepare(&launch()).unwrap_err();
        assert_eq!(refused.to_string(), "the build is not recorded");
        assert!(fake.0.borrow().asked.is_empty());
        assert!(host.start(&launch()).is_err(), "nothing was planned");
    }

    #[test]
    fn a_candidate_named_for_an_implementer_refuses_the_launch_before_the_runner_is_asked() {
        let refused = prepared_as(Sided(Role::Implementer, true)).unwrap_err();
        assert!(
            format!("{refused:#}").contains("only a reviewer"),
            "{refused:#}"
        );
        let plain = prepared_as(Sided(Role::Implementer, false)).unwrap();
        assert_eq!(plain[0]["role"], "implementer");
        assert!(plain[0].get("candidate").is_none(), "{}", plain[0]);
    }

    /// [`Fixed`]'s plan for a launch that is given `0` as its coordinator
    /// credentials.
    struct Given(Vec<String>);

    impl Planner for Given {
        fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)> {
            Fixed.plan(launch)
        }

        fn coordinator_credentials(&self, _launch: &Launch) -> Result<Vec<String>> {
            Ok(self.0.clone())
        }
    }

    /// What a host whose launches are given `tokens` asks at `prepare`, or
    /// why it asked nothing.
    fn prepared_with(tokens: &[&str]) -> Result<Vec<Value>> {
        let fake = Fake::default();
        let given = Given(tokens.iter().map(|t| t.to_string()).collect());
        let mut host = RemoteHost::new(given, fake.clone());
        let prepared = host.prepare(&launch());
        let asked = fake.0.borrow().asked.clone();
        match prepared {
            Ok(_) => Ok(asked),
            Err(error) => {
                assert!(asked.is_empty(), "asked {asked:?} and then refused");
                Err(error)
            }
        }
    }

    #[test]
    fn a_launch_given_no_coordinator_credential_sends_no_digests() {
        let ((mut host, fake), launch) = (host(), launch());
        host.prepare(&launch).unwrap();
        let asked = fake.0.borrow().asked.clone();
        assert!(asked[0].get("known_digests").is_none(), "{}", asked[0]);
        let none = prepared_with(&[]).unwrap();
        assert!(none[0].get("known_digests").is_none(), "{}", none[0]);
    }

    #[test]
    fn the_digests_of_a_launch_s_coordinator_credentials_go_with_its_prepare() {
        let asked = prepared_with(&["token-b", "token-a", "token-b"]).unwrap();
        let mut expected = ["token-a", "token-b"].map(credential_digest);
        expected.sort();
        assert_eq!(asked[0]["known_digests"], json!(expected));
        assert_eq!(
            expected[0].len(),
            64,
            "a SHA-256 digest in hexadecimal: {expected:?}"
        );
        assert!(!asked[0].to_string().contains("token-"), "{}", asked[0]);
    }

    #[test]
    fn an_empty_credential_and_too_many_refuse_the_launch_before_the_runner_is_asked() {
        let empty = prepared_with(&["token-a", ""]).unwrap_err();
        assert!(format!("{empty:#}").contains("empty"), "{empty:#}");
        let many: Vec<String> = (0..=MAX_KNOWN_DIGESTS).map(|n| format!("t{n}")).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        let refused = prepared_with(&many).unwrap_err();
        assert!(format!("{refused:#}").contains("at most"), "{refused:#}");
        assert!(
            prepared_with(&many[1..]).is_ok(),
            "the most a grant carries"
        );
    }

    #[test]
    fn a_launch_is_never_started_twice_even_after_a_failed_exchange() {
        let ((mut host, fake), launch) = (host(), launch());
        host.prepare(&launch).unwrap();
        fake.0.borrow_mut().broken = vec!["start"];
        assert!(host.start(&launch).is_err());
        fake.0.borrow_mut().broken.clear();
        let again = host.start(&launch).unwrap_err().to_string();
        assert!(again.contains("its start was asked for"), "{again}");
        let starts = fake.ops().iter().filter(|op| *op == "start").count();
        assert_eq!(starts, 1);
        // The lost start may have run, so the runner was asked to end it.
        assert_eq!(fake.ops(), ["prepare", "start", "terminate"]);
        assert!(host.start(&self::launch()).is_err(), "an unprepared launch");
    }

    #[test]
    fn only_a_reported_exit_is_an_exit() {
        let ((mut host, fake), launch) = (host(), launch());
        fake.0.borrow_mut().journal = vec![journaled(&launch, "started", "held")];
        assert_eq!(host.observe(&launch), Observation::Running);
        for failing in ["broken", "refused"] {
            let mut script = fake.0.borrow_mut();
            (script.broken, script.refused) = (vec![], vec![]);
            match failing {
                "broken" => script.broken = vec!["observe"],
                _ => script.refused = vec!["observe"],
            }
            drop(script);
            assert_eq!(host.observe(&launch), Observation::Running, "{failing}");
        }
        let mut script = fake.0.borrow_mut();
        (script.broken, script.refused, script.state) = (vec![], vec![], "exited");
        drop(script);
        // An NTSTATUS exit code shows as the same 32 bits, negative.
        let exited = Observation::Exited {
            code: 0xC000_013A_u32 as i32,
        };
        assert_eq!(host.observe(&launch), exited);
    }

    #[test]
    fn a_launch_the_runner_no_longer_holds_is_gone_and_nothing_else_is() {
        let ((mut host, fake), launch) = (host(), launch());
        let mut look = |journal: Vec<Value>, unreadable: &[&str], broken: Vec<&'static str>| {
            let mut script = fake.0.borrow_mut();
            (script.journal, script.broken) = (journal, broken);
            script.unreadable = unreadable.iter().map(|name| name.to_string()).collect();
            script.refused = vec!["observe"];
            drop(script);
            host.observe(&launch)
        };
        // The restarted runner reclaimed it, or judged it ended.
        assert_eq!(look(vec![], &[], vec![]), Observation::Gone);
        let ended = vec![journaled(&launch, "started", "ended")];
        assert_eq!(look(ended, &[], vec![]), Observation::Gone);
        // Held, possibly running, a torn entry, or a journal that cannot be
        // read: still running.
        for verdict in ["held", "may_be_running"] {
            let named = vec![journaled(&launch, "started", verdict)];
            assert_eq!(look(named, &[], vec![]), Observation::Running);
        }
        assert_eq!(look(vec![], &["torn.json"], vec![]), Observation::Running);
        let unasked = look(vec![], &[], vec!["recover"]);
        assert_eq!(unasked, Observation::Running);
    }

    #[test]
    fn a_pipe_that_is_not_there_is_explained_by_the_stopped_service_only() {
        // TrustedInstaller's account, the same on every Windows, and SYSTEM.
        let service = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";
        let told = |sid, stopped| {
            let error = explained(anyhow::anyhow!("no pipe"), sid, |_| stopped);
            format!("{error:#}")
        };
        let text = told(service, true);
        for part in ["TrustedInstaller is stopped", "administrator", "no pipe"] {
            assert!(text.contains(part), "{text}");
        }
        assert_eq!(told(service, false), "no pipe");
        assert_eq!(told("S-1-5-18", true), "no pipe");
    }

    #[test]
    fn a_runner_that_cannot_be_asked_never_makes_a_recorded_launch_ended() {
        let ((host, fake), launch) = (host(), launch());
        let record = record(&launch);
        for failing in ["broken", "refused"] {
            let mut script = fake.0.borrow_mut();
            (script.broken, script.refused) = (vec![], vec![]);
            match failing {
                "broken" => script.broken = vec!["recover"],
                _ => script.refused = vec!["recover"],
            }
            drop(script);
            assert_eq!(
                host.recover(&record, 0),
                Recovery::MayBeRunning,
                "{failing}"
            );
        }
    }

    #[test]
    fn a_runner_started_again_right_after_its_stop_removes_the_launch_a_moment_later() {
        let ((mut host, fake), launch) = (host(), launch());
        let record = record(&launch);
        // Its predecessor's process is still there, and it holds no launch.
        let mut script = fake.0.borrow_mut();
        script.journal = vec![journaled(&launch, "started", "may_be_running")];
        script.refused = vec!["terminate"];
        drop(script);
        assert_eq!(host.recover(&record, 0), Recovery::MayBeRunning);
        host.terminate(&launch);
        assert!(host.cleanup(&launch).is_err(), "it may still run");
        // The process is gone now.
        fake.0.borrow_mut().journal = vec![journaled(&launch, "started", "ended")];
        assert_eq!(host.recover(&record, 0), Recovery::Ended);
        assert_eq!(host.cleanup(&launch).unwrap(), Removed::Launch);
        let last = fake.0.borrow().asked.last().cloned().unwrap();
        assert_eq!(last["op"], "reclaim");
        assert_eq!(last["remove_directories"], true);
    }

    #[test]
    fn a_recorded_launch_is_judged_from_the_runners_journal() {
        let ((host, fake), launch) = (host(), launch());
        let record = record(&launch);
        let judge = |journal: Vec<Value>, unreadable: &[&str], state: &'static str| {
            let mut script = fake.0.borrow_mut();
            script.journal = journal;
            script.unreadable = unreadable.iter().map(|name| name.to_string()).collect();
            script.state = state;
            drop(script);
            host.recover(&record, 0)
        };
        // Nothing of it is left at the runner.
        assert_eq!(judge(vec![], &[], "running"), Recovery::Ended);
        // A torn entry could be this launch's.
        assert_eq!(
            judge(vec![], &["torn.json"], "running"),
            Recovery::MayBeRunning
        );
        let earlier = |verdict| vec![journaled(&launch, "started", verdict)];
        assert_eq!(judge(earlier("ended"), &[], "running"), Recovery::Ended);
        assert_eq!(
            judge(earlier("may_be_running"), &[], "running"),
            Recovery::MayBeRunning
        );
        assert_eq!(
            judge(earlier("held"), &[], "running"),
            Recovery::MayBeRunning
        );
        assert_eq!(judge(earlier("held"), &[], "exited"), Recovery::Ended);
        // Held and never started: there is no root to run.
        let prepared = vec![journaled(&launch, "prepared", "held")];
        assert_eq!(judge(prepared, &[], "running"), Recovery::Ended);
    }

    #[test]
    fn an_answer_to_the_recovery_starts_the_wait_for_a_silent_runner_again() {
        let ((mut host, fake), launch) = (host(), launch());
        host.prepare(&launch).unwrap();
        host.start(&launch).unwrap();
        let patience = std::time::Duration::from_millis(50);
        let unreached = host.unreached.get_mut();
        unreached.patience = patience;
        unreached.lookup = |_| super::super::recovery::Lookup::Gone;
        fake.0.borrow_mut().journal = vec![journaled(&launch, "started", "may_be_running")];
        let judge = |broken: &[&'static str]| {
            fake.0.borrow_mut().broken = broken.to_vec();
            std::thread::sleep(patience);
            host.recover(&record(&launch), 0)
        };
        assert_eq!(judge(&["recover"]), Recovery::MayBeRunning, "waited for");
        assert_eq!(judge(&[]), Recovery::MayBeRunning, "it answers");
        assert_eq!(judge(&["recover"]), Recovery::MayBeRunning, "a new wait");
        assert_eq!(judge(&["recover"]), Recovery::Ended, "it stayed away");
    }

    #[test]
    fn cleanup_removes_what_ended_and_leaves_what_may_run() {
        let ((mut host, fake), launch) = (host(), launch());
        let mut clean = |journal: Vec<Value>| {
            let mut script = fake.0.borrow_mut();
            (script.journal, script.asked) = (journal, vec![]);
            drop(script);
            let outcome = host.cleanup(&launch);
            let last = fake.0.borrow().asked.last().cloned().unwrap();
            (outcome.ok(), last)
        };
        let (removed, last) = clean(vec![]);
        assert_eq!(removed, Some(Removed::Nothing), "{last}");
        assert!(last["op"] == "recover", "nothing to remove: {last}");
        let (removed, last) = clean(vec![journaled(&launch, "started", "held")]);
        assert_eq!(removed, Some(Removed::Launch));
        assert!(last["op"] == "cleanup" && last["remove_directories"] == true);
        let (removed, last) = clean(vec![journaled(&launch, "started", "ended")]);
        assert_eq!(removed, Some(Removed::Launch));
        assert!(last["op"] == "reclaim" && last["remove_directories"] == true);
        let (removed, last) = clean(vec![journaled(&launch, "started", "may_be_running")]);
        assert!(
            removed.is_none() && last["op"] == "recover",
            "nothing was asked to go: {last}"
        );
    }

    /// Serves one client of `pipe` with a real runner until it leaves.
    pub(super) fn serve_one(pipe: &mut Pipe, runner: &mut Runner) {
        let patience = std::time::Duration::from_secs(10);
        let Accepted::Client(mut session) = pipe.accept(patience).unwrap() else {
            panic!("the runtime was not admitted");
        };
        while let Line::Request(bytes) = session.read_line(patience).unwrap() {
            let request = serde_json::from_slice(&bytes).map_err(anyhow::Error::from);
            let mut reply = answer(request.and_then(|r| runner.handle(r))).to_string();
            reply.push('\n');
            session.write_all(reply.as_bytes()).unwrap();
        }
    }

    // No launch is made here, so this runs on an interactive desktop too:
    // the real link, the real pipe and a real runner's journal answers.
    #[test]
    fn a_real_runner_behind_its_pipe_answers_the_runtime() {
        let me = super::super::token::current_user_sid().unwrap();
        let name = format!("agentc-test-remote-{}", Uuid::new_v4().simple());
        let mut pipe = Pipe::create(&name, &me, &me, None).unwrap();
        let state = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(state.path()).unwrap();
        let asker = std::thread::spawn(move || {
            let launch = launch();
            let mut host = RemoteHost::new(Fixed, PipeLink::new(&name, &me));
            let judged = host.recover(&record(&launch), 0);
            (judged, host.observe(&launch), host.cleanup(&launch).ok())
        });
        serve_one(&mut pipe, &mut runner);
        // Unknown to the runner: ended, gone, nothing to remove.
        let expected = (Recovery::Ended, Observation::Gone, Some(Removed::Nothing));
        assert_eq!(asker.join().unwrap(), expected);
    }

    /// A planner whose launches work in a clone of `main`.
    struct Cloning;

    impl Planner for Cloning {
        fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)> {
            Fixed.plan(launch)
        }

        fn clone_at(&self, _launch: &Launch) -> Result<Option<At>> {
            let (branch, revision) = ("main".to_owned(), "b0b0".to_owned());
            Ok(Some(At::Base { branch, revision }))
        }
    }

    #[test]
    fn a_launch_that_works_in_a_clone_is_prepared_with_one_and_knows_its_base() {
        let (fake, launch) = (Fake::default(), launch());
        fake.0.borrow_mut().base = "b0b0";
        let mut host = RemoteHost::new(Cloning, fake.clone());
        assert_eq!(host.base(&launch), None);
        host.prepare(&launch).unwrap();
        assert_eq!(fake.ops(), ["prepare", "clone", "cloned"]);
        let named = json!({"base": {"branch": "main", "revision": "b0b0"}});
        assert_eq!(fake.0.borrow().asked[1]["at"], named);
        assert_eq!(host.base(&launch).as_deref(), Some("b0b0"));
        host.cleanup(&launch).unwrap();
        assert_eq!(host.base(&launch), None, "the base outlived the launch");
    }

    #[test]
    fn a_clone_the_runner_refuses_fails_the_prepare_and_removes_the_launch() {
        let (fake, launch) = (Fake::default(), launch());
        fake.0.borrow_mut().refused = vec!["cloned"];
        let mut host = RemoteHost::new(Cloning, fake.clone());
        let failed = host.prepare(&launch).unwrap_err();
        assert!(
            format!("{failed:#}").contains("clone the repository"),
            "{failed:#}"
        );
        assert_eq!(fake.ops(), ["prepare", "clone", "cloned", "cleanup"]);
        assert_eq!(host.base(&launch), None);
    }

    /// A harness planner whose launch writes its output to a given file.
    struct Logged(std::path::PathBuf);

    impl Planner for Logged {
        fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)> {
            let (spec, mut command) = Fixed.plan(launch)?;
            command.output = self.0.clone();
            Ok((spec, command))
        }

        fn harness(&self) -> bool {
            true
        }
    }

    // The real link, pipe, runner and reader: a file longer than one read,
    // which its writer still holds open and then adds to.
    #[test]
    fn a_real_runner_lets_the_runtime_follow_an_output_its_writer_still_holds() {
        use super::super::followed::CHUNK;
        use std::io::Write;
        let me = super::super::token::current_user_sid().unwrap();
        let name = format!("agentc-test-follow-{}", Uuid::new_v4().simple());
        let mut pipe = Pipe::create(&name, &me, &me, None).unwrap();
        let state = tempfile::tempdir().unwrap();
        let mut runner = Runner::new(state.path()).unwrap();
        let log = state.path().join("output.log");
        let mut writer = std::fs::File::create(&log).unwrap();
        let line = b"{\"type\":\"assistant\"}\n".repeat(CHUNK / 16);
        writer.write_all(&line).unwrap();
        let (length, written) = (line.len(), line.clone());
        let asker = std::thread::spawn(move || {
            let launch = launch();
            let host = RemoteHost::new(Logged(log), PipeLink::new(&name, &me));
            let first = host.output(&launch).unwrap();
            writer.write_all(b"{\"type\":\"result\"}\n").unwrap();
            (
                first,
                host.output_size(&launch),
                host.output(&launch).unwrap(),
            )
        });
        serve_one(&mut pipe, &mut runner);
        let (first, size, all) = asker.join().unwrap();
        assert!(length > CHUNK, "the file takes more than one read");
        assert!(
            first == written,
            "{} of {length} bytes were read",
            first.len()
        );
        assert_eq!(size, Some(length as u64 + 18));
        assert!(all.starts_with(&written) && all.ends_with(b"{\"type\":\"result\"}\n"));
    }

    #[test]
    fn stop_and_terminate_are_requests_and_their_failures_are_not_fatal() {
        let ((mut host, fake), launch) = (host(), launch());
        fake.0.borrow_mut().broken = vec!["request_stop"];
        host.request_stop(&launch);
        host.terminate(&launch);
        assert_eq!(fake.ops(), ["request_stop", "terminate"]);
    }
}
