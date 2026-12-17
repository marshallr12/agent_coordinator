//! The installed supervisor's probe mode (steps 8b and 8c): one role round
//! through both runner services, run once instead of taking work.
//!
//! The round asks each runner who it is. It then makes the launch
//! [`CLOSED`], which runs the fixture's `coordinator` mode, waits for its
//! rows and closes it, so that its coordinator pipe is gone before the
//! others are made. It then makes the launches of [`ROUND`] one after
//! another, each at its own role's runner, so that their starts do not
//! contend for the egress broker's one control pipe; [`WITH_CANDIDATE`] is
//! prepared with a candidate whose shell is [`CANDIDATE_SHELL`]. Every
//! launch asks for a coordinator pipe, is held by the supervisor's probe
//! answerer ([`ProbeCalls`]) until it is cleaned up, and carries the
//! digests of the round's planted credentials ([`leaks::Planted`]). All of
//! [`ROUND`] are alive together once each has written `ready`; only then
//! is each given its spec, so every attack meets a peer that holds its
//! victims. Each runner is then asked for every credential canary, its own
//! role's and the other's. Whatever happened, every launch the round made
//! is asked to stop, ended if it does not, and cleaned up with its
//! directories. The evidence and what each service log gained while the
//! round ran, those the supervisor reads itself and each runner's
//! `service.log` beside its probe launch root, which the runner reads from
//! the length it said the log had when the round started, are then scanned
//! for the planted credentials, which are then redacted from the evidence
//! ([`leaks`]). Step 8b's rows are
//! [`crate::service::probe`]'s; the coordinator rows are [`coordinator`]'s.
pub mod calls;
mod coordinator;
mod leaks;

use super::candidate::CandidateSpec;
use super::job::Limits;
use super::launcher::LaunchSpec;
use super::reader;
use super::remote::{Link, PipeLink};
use crate::service::coordinator::launch_calls::{self, Role};
use crate::service::probe::expect::{self, Check, DENIED, Sids};
use crate::service::probe::{self, CanaryKind, Member, ProbeSettings, Ready, Side};
use crate::service::supervisor::SupervisorSettings;
use anyhow::{Context, Result, bail, ensure};
pub use calls::ProbeCalls;
use coordinator::{CLOSED, CLOSED_ROWS, ROUND, WITH_CANDIDATE};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The bounds of each probe launch's job.
const LIMITS: Limits = Limits {
    processes: 16,
    process_memory_mb: 512,
    job_memory_mb: 1024,
    cpu_percent: 0,
    stop_when_exceeded: false,
};
/// The evidence's form.
const SCHEMA: &str = "agentc-role-probe/1";
/// How often a file the round waits for is looked for.
const POLL: Duration = Duration::from_millis(250);
/// How long a launch asked to stop has to end by itself.
const STOP_WAIT_MS: u64 = 10_000;
/// The longest file the round reads from a launch.
const FILE_LIMIT: usize = 256 * 1024;
/// The most of a service log the round scans: what the log gained while
/// the round ran, whether a runner or the supervisor itself reads it.
const LOG_LIMIT: usize = 4 * 1024 * 1024;
/// Where [`CLOSED`] is in the round's list of launches: it is made first.
const CLOSED_INDEX: usize = 0;
/// The candidate's shell, by its name beside the fixture program: it must
/// be the pinned busybox-w32, since the runner refuses to start a launch
/// whose candidate's shell is not a recorded build.
pub const CANDIDATE_SHELL: &str = "sh.exe";

/// The links to both runners.
pub struct Runners<L: Link> {
    pub implementer: L,
    pub reviewer: L,
}

impl<L: Link> Runners<L> {
    /// The link to `side`'s runner.
    fn of(&mut self, side: Side) -> &mut L {
        match side {
            Side::Implementer => &mut self.implementer,
            Side::Reviewer => &mut self.reviewer,
        }
    }
}

/// The launch-calls role of the launches on `side`.
fn role_of(side: Side) -> Role {
    match side {
        Side::Implementer => Role::Implementer,
        Side::Reviewer => Role::Reviewer,
    }
}

/// One launch of the round and how far it got.
struct Planned {
    name: &'static str,
    side: Side,
    id: Uuid,
    spec: LaunchSpec,
    /// Whether the round asked for a prepare, and a start, that its
    /// cleanup, and its end, have not undone yet.
    prepared: bool,
    started: bool,
    /// The package the runner made, and the root process it started.
    package_sid: Option<String>,
    pid: Option<u64>,
}

impl Planned {
    /// A fresh launch called `name` below `root`. Its profile has the
    /// stand-in's prefix, which the installer's leftover sweep knows.
    fn new(name: &'static str, side: Side, root: &Path) -> Self {
        let id = Uuid::new_v4();
        let spec = LaunchSpec {
            profile: format!("agentc.standin.{}", id.simple()),
            less_privileged: true,
            capabilities: Vec::new(),
            limits: LIMITS,
            control: root.join(format!("{id}-control")),
            work: root.join(format!("{id}-work")),
        };
        Self {
            name,
            side,
            id,
            spec,
            prepared: false,
            started: false,
            package_sid: None,
            pid: None,
        }
    }

    /// Refuses a `ready` that names another package or process than the
    /// runner said it made: the launch's rows would not be its own.
    fn confirm(&self, ready: &Ready) -> Result<()> {
        let package = self.package_sid.as_deref();
        ensure!(
            package == Some(ready.package_sid.as_str()),
            "{}'s ready names the package {}, the runner made {package:?}",
            self.name,
            ready.package_sid
        );
        let pid = self.pid;
        ensure!(
            pid == Some(u64::from(ready.pid)),
            "{}'s ready names the process {}, the runner started {pid:?}",
            self.name,
            ready.pid
        );
        Ok(())
    }

    /// The request `op` about this launch.
    fn about(&self, op: &str) -> Value {
        json!({ "op": op, "launch": self.id.to_string() })
    }

    /// The probe task the launch works on, named after it.
    fn task(&self) -> String {
        format!("probe-{}", self.name)
    }
}

/// What the round gathered before it ended its launches.
#[derive(Default)]
struct Gathered {
    members: Vec<Member>,
    /// Each launch's rows, by name, as it wrote them.
    results: BTreeMap<String, String>,
    runner_rows: BTreeMap<String, String>,
}

/// What the round recorded as it went, whatever step it ended at.
#[derive(Default)]
struct Recorded {
    /// The rows [`CLOSED`] writes before the round closes it.
    closed_rows: Option<String>,
    driver_rows: BTreeMap<String, String>,
    /// Each ended launch's output, by name.
    outputs: BTreeMap<String, String>,
    problems: Vec<String>,
}

/// A service log the supervisor reads itself for the leak scan: its row,
/// its path, and its length when the round started, where the scan begins.
struct OwnLog {
    key: String,
    path: PathBuf,
    from: u64,
}

/// One round over `L`.
pub struct Round<'a, L: Link> {
    settings: &'a ProbeSettings,
    sids: Sids,
    runners: Runners<L>,
    environment: BTreeMap<String, String>,
    /// The supervisor's answerer of the launches' coordinator calls, and
    /// the name of the pipe it is served on.
    calls: Arc<ProbeCalls>,
    calls_pipe: String,
    planted: leaks::Planted,
    own_logs: Vec<OwnLog>,
    /// The length of each runner's `service.log` when the round started,
    /// as the runner reported it, where the scan of that log begins.
    runner_log_from: BTreeMap<Side, u64>,
    planned: Vec<Planned>,
    recorded: Recorded,
}

impl<'a, L: Link> Round<'a, L> {
    /// A round of `settings` at `runners`, whose accounts must be `sids`;
    /// each launch gets exactly `environment`. Its launches are held by an
    /// answerer of its own, served on the default launch-calls pipe, until
    /// [`Round::answered_by`] names the served one.
    pub fn new(
        settings: &'a ProbeSettings,
        sids: Sids,
        runners: Runners<L>,
        environment: BTreeMap<String, String>,
    ) -> Self {
        Self {
            settings,
            sids,
            runners,
            environment,
            calls: Arc::default(),
            calls_pipe: launch_calls::DEFAULT_PIPE.to_owned(),
            planted: leaks::Planted::new(),
            own_logs: Vec::new(),
            runner_log_from: BTreeMap::new(),
            planned: Vec::new(),
            recorded: Recorded::default(),
        }
    }

    /// This round, holding its launches in `calls`, which the supervisor
    /// serves on its launch-calls pipe `pipe` (below `\\.\pipe\`).
    pub fn answered_by(mut self, calls: Arc<ProbeCalls>, pipe: &str) -> Self {
        (self.calls, self.calls_pipe) = (calls, pipe.to_owned());
        self
    }

    /// This round, also scanning the log at `path`, which this process
    /// reads, as the row `leak.<label>`: only what is appended to it while
    /// the round runs, so the log's earlier length does not count.
    pub fn scanning(mut self, label: &str, path: &Path) -> Self {
        let key = format!("leak.{label}");
        let path = path.to_owned();
        self.own_logs.push(OwnLog { key, path, from: 0 });
        self
    }

    /// Runs the round, ends everything it made, and returns the evidence.
    pub fn run(mut self) -> Value {
        let started_at = crate::shadow::now_ms();
        for log in &mut self.own_logs {
            log.from = log_length(&log.path);
        }
        self.measure_runner_logs();
        let gathered = self.gather();
        self.end_all();
        let gathered = gathered.unwrap_or_else(|error| {
            self.recorded.problems.push(format!("{error:#}"));
            Gathered::default()
        });
        let evidence = self.evidence(gathered, started_at);
        self.scanned(evidence)
    }

    /// Every step up to the runners' own reads; the first failure ends it.
    fn gather(&mut self) -> Result<Gathered> {
        self.check_identities()?;
        self.close_first()?;
        self.make_launches()?;
        let members = self.ready_members()?;
        self.give_specs(&members)?;
        let results = self.results()?;
        let runner_rows = self.runner_reads();
        Ok(Gathered {
            members,
            results,
            runner_rows,
        })
    }

    /// Refuses runners that are not the accounts the settings name.
    fn check_identities(&mut self) -> Result<()> {
        for side in [Side::Implementer, Side::Reviewer] {
            let answer = call(self.runners.of(side), json!({ "op": "identity" }))?;
            let account = answer["account_sid"].as_str().unwrap_or_default();
            let wanted = self.sids.of(side);
            ensure!(
                account.eq_ignore_ascii_case(wanted),
                "the {} runner runs as {account}, not {wanted}",
                side.name()
            );
        }
        Ok(())
    }

    /// Makes [`CLOSED`], waits for the rows its `coordinator` mode writes,
    /// then ends and cleans it up, which removes its coordinator pipe.
    fn close_first(&mut self) -> Result<()> {
        let (name, side) = CLOSED;
        let root = self.settings.launch_root(side);
        self.planned.push(Planned::new(name, side, root));
        self.prepare(CLOSED_INDEX)?;
        self.start(CLOSED_INDEX, vec!["coordinator".to_owned()])?;
        let wait = Duration::from_secs(self.settings.ready_seconds);
        let rows = self.wait_file(CLOSED_INDEX, CLOSED_ROWS, wait);
        self.end_one(CLOSED_INDEX);
        self.clean_one(CLOSED_INDEX);
        self.recorded.closed_rows = Some(rows?);
        Ok(())
    }

    /// Prepares and starts every launch of [`ROUND`], one after another.
    fn make_launches(&mut self) -> Result<()> {
        for (name, side) in ROUND {
            let root = self.settings.launch_root(side);
            self.planned.push(Planned::new(name, side, root));
            let index = self.planned.len() - 1;
            self.prepare(index)?;
            let paths = [
                &self.planned[index].spec.control,
                &self.planned[index].spec.work,
            ];
            let [control, work] = paths.map(|path| path.display().to_string());
            self.start(
                index,
                vec!["peers".to_owned(), name.to_owned(), control, work],
            )?;
        }
        Ok(())
    }

    /// Holds the launch for its coordinator calls and asks its runner to
    /// prepare it.
    fn prepare(&mut self, index: usize) -> Result<()> {
        let request = self.prepare_request(index)?;
        let planned = &mut self.planned[index];
        planned.prepared = true;
        let role = role_of(planned.side);
        self.calls
            .hold(&planned.id.to_string(), role, &planned.task());
        let link = self.runners.of(planned.side);
        let answer = call(link, request).with_context(|| format!("prepare {}", planned.name))?;
        planned.package_sid = answer["package_sid"].as_str().map(str::to_owned);
        Ok(())
    }

    /// The prepare of launch `index`: its role and a task of its own name,
    /// a coordinator pipe, the planted credentials' digests and, for
    /// [`WITH_CANDIDATE`], its candidate.
    fn prepare_request(&self, index: usize) -> Result<Value> {
        let planned = &self.planned[index];
        let mut request = planned.about("prepare");
        request["spec"] = serde_json::to_value(&planned.spec)?;
        request["role"] = json!(planned.side.name());
        request["task"] = json!(planned.task());
        request["coordinator"] = json!(true);
        request["known_digests"] = json!(self.planted.digests());
        if planned.name == WITH_CANDIDATE {
            request["candidate"] = serde_json::to_value(self.candidate_spec(planned)?)?;
        }
        Ok(request)
    }

    /// The candidate of `planned`, in directories of its own below the
    /// launch's root, with `registryRead` (which the shell's Winsock start
    /// needs) and the fixture's directory and `System32` on its `PATH`. Its
    /// shell is [`CANDIDATE_SHELL`] beside the fixture program, which the
    /// reviewer launch has its candidate run by its full path. The shim the
    /// reviewer's prefix script names is the fixture program too: the
    /// round's launches run no harness, so nothing runs that script.
    fn candidate_spec(&self, planned: &Planned) -> Result<CandidateSpec> {
        let program = self.settings.fixture.first();
        let program = PathBuf::from(program.context("no fixture program")?);
        let (root, id) = (self.settings.launch_root(planned.side), planned.id);
        let launch = LaunchSpec {
            profile: format!("agentc.standin.{}", Uuid::new_v4().simple()),
            capabilities: vec!["registryRead".to_owned()],
            control: root.join(format!("{id}-candidate-control")),
            work: root.join(format!("{id}-candidate-work")),
            ..planned.spec.clone()
        };
        Ok(CandidateSpec {
            launch,
            source: root.join(format!("{id}-source")),
            shell: program.with_file_name(CANDIDATE_SHELL),
            path: candidate_path(&program),
            shim: program,
            reviewer_temp: planned.spec.work.clone(),
            toolchain: None,
        })
    }

    /// Asks the launch's runner to start the fixture with the arguments
    /// `mode` in it.
    fn start(&mut self, index: usize, mode: Vec<String>) -> Result<()> {
        let planned = &mut self.planned[index];
        let mut argv = self.settings.fixture.clone();
        argv.extend(mode);
        let work = &planned.spec.work;
        let mut request = planned.about("start");
        request["argv"] = json!(argv);
        request["directory"] = json!(work);
        request["environment"] = json!(self.environment);
        request["output"] = json!(work.join("output.log"));
        planned.started = true;
        let link = self.runners.of(planned.side);
        let answer = call(link, request).with_context(|| format!("start {}", planned.name))?;
        planned.pid = answer["pid"].as_u64();
        Ok(())
    }

    /// The indexes of the launches of [`ROUND`] made so far.
    fn round(&self) -> std::ops::Range<usize> {
        CLOSED_INDEX + 1..self.planned.len()
    }

    /// Waits for every launch's `ready` and reads it.
    fn ready_members(&mut self) -> Result<Vec<Member>> {
        let wait = Duration::from_secs(self.settings.ready_seconds);
        let mut members = Vec::new();
        for index in self.round() {
            let text = self.wait_file(index, "ready", wait)?;
            let planned = &self.planned[index];
            let ready = Ready::parse(&text).with_context(|| format!("{}'s ready", planned.name))?;
            planned.confirm(&ready)?;
            members.push(Member {
                name: planned.name.to_owned(),
                side: planned.side,
                work: planned.spec.work.clone(),
                ready,
            });
        }
        Ok(members)
    }

    /// Has each runner put each launch's spec in its control directory:
    /// step 8b's, then the coordinator lines.
    fn give_specs(&mut self, members: &[Member]) -> Result<()> {
        let hives = [Side::Implementer, Side::Reviewer].map(|s| (s, self.sids.of(s).to_owned()));
        let (closed, round) = self.planned.split_at(CLOSED_INDEX + 1);
        for (planned, member) in round.iter().zip(members) {
            let mut text = probe::spec_text(member, members, &self.settings.canaries, &hives);
            let pipe = &self.calls_pipe;
            text += &coordinator::spec_lines(planned, round, &closed[CLOSED_INDEX], pipe);
            text += &self.settings.network.spec_lines();
            let mut request = planned.about("put_probe_spec");
            request["text"] = json!(text);
            let link = self.runners.of(planned.side);
            call(link, request).with_context(|| format!("give {} its spec", planned.name))?;
        }
        Ok(())
    }

    /// Waits for every launch's rows.
    fn results(&mut self) -> Result<BTreeMap<String, String>> {
        let wait = Duration::from_secs(self.settings.result_seconds);
        let mut results = BTreeMap::new();
        for index in self.round() {
            let text = self.wait_file(index, "result.txt", wait)?;
            results.insert(self.planned[index].name.to_owned(), text);
        }
        Ok(results)
    }

    /// Asks each runner for each credential canary.
    fn runner_reads(&mut self) -> BTreeMap<String, String> {
        let mut rows = BTreeMap::new();
        let credentials = self.settings.canaries.iter();
        for canary in credentials.filter(|c| c.kind == CanaryKind::Credential) {
            let path = Path::new(&canary.path);
            for side in [Side::Implementer, Side::Reviewer] {
                let read = read_at(self.runners.of(side), path, 0, FILE_LIMIT);
                let key = format!("runner.{}.credential.{}", side.name(), canary.label);
                rows.insert(key, read.map_or_else(|e| refusal(&e), |_| "ok".to_owned()));
            }
        }
        rows
    }

    /// The text of `name` in launch `index`'s working directory, once it
    /// appears within `wait`. A launch that ends without it fails the wait.
    fn wait_file(&mut self, index: usize, name: &str, wait: Duration) -> Result<String> {
        let deadline = Instant::now() + wait;
        let launch = self.planned[index].name;
        loop {
            let error = match self.read_work(index, name) {
                Ok(text) => return text,
                Err(error) => error,
            };
            if let Some(code) = self.exit_of(index, 0) {
                // It may have written the file just before it ended.
                let last = self.read_work(index, name);
                return last.unwrap_or_else(|_| {
                    bail!("{launch} exited with code {code} before it wrote {name}")
                });
            }
            if Instant::now() >= deadline {
                let seconds = wait.as_secs();
                bail!("{launch} wrote no {name} within {seconds} s: {error:#}");
            }
            std::thread::sleep(POLL);
        }
    }

    /// The UTF-8 text of `name` in launch `index`'s working directory as
    /// `Ok`, or why it could not be read as `Err`.
    fn read_work(&mut self, index: usize, name: &str) -> Result<Result<String>> {
        let (side, work) = (self.planned[index].side, &self.planned[index].spec.work);
        let path = work.join(name);
        let bytes = read_at(self.runners.of(side), &path, 0, FILE_LIMIT)?;
        Ok(String::from_utf8(bytes).context("the file is not UTF-8"))
    }

    /// The launch's exit code, if its root ended within `wait_ms`.
    fn exit_of(&mut self, index: usize, wait_ms: u64) -> Option<u64> {
        let planned = &self.planned[index];
        let mut request = planned.about("observe");
        request["wait_ms"] = json!(wait_ms);
        let answer = call(self.runners.of(planned.side), request).ok()?;
        (answer["state"] == "exited").then(|| answer["code"].as_u64().unwrap_or(u64::MAX))
    }

    /// Asks every started launch to stop, ends those that do not, keeps
    /// each one's output and cleans every prepared launch up.
    fn end_all(&mut self) {
        for planned in self.planned.iter().filter(|p| p.started) {
            let link = self.runners.of(planned.side);
            _ = call(link, planned.about("request_stop"));
        }
        for index in 0..self.planned.len() {
            if self.planned[index].started {
                self.end_one(index);
            }
            if self.planned[index].prepared {
                self.clean_one(index);
            }
        }
    }

    /// Records how launch `index` ended, terminating it if it did not end
    /// by itself, and keeps its output.
    fn end_one(&mut self, index: usize) {
        let name = self.planned[index].name;
        let exit = self.ended(index);
        let rows = &mut self.recorded.driver_rows;
        rows.insert(format!("driver.{name}.exit"), exit);
        self.planned[index].started = false;
        self.keep_output(index);
    }

    /// How launch `index` ended: its exit code, once it ends by itself
    /// within [`STOP_WAIT_MS`], or terminated by its runner.
    fn ended(&mut self, index: usize) -> String {
        if let Some(code) = self.exit_of(index, STOP_WAIT_MS) {
            return code.to_string();
        }
        let planned = &self.planned[index];
        _ = call(self.runners.of(planned.side), planned.about("terminate"));
        "still running; terminated".to_owned()
    }

    /// Keeps launch `index`'s `output.log`, or why it could not be read.
    fn keep_output(&mut self, index: usize) {
        let planned = &self.planned[index];
        let path = planned.spec.work.join("output.log");
        let output = read_at(self.runners.of(planned.side), &path, 0, FILE_LIMIT);
        let text = output.map_or_else(|e| format!("unread: {e:#}"), |b| lossy(&b));
        self.recorded.outputs.insert(planned.name.to_owned(), text);
    }

    /// Has the runner remove launch `index` with its directories, and
    /// forgets it, so its coordinator calls are refused.
    fn clean_one(&mut self, index: usize) {
        let planned = &mut self.planned[index];
        planned.prepared = false;
        self.calls.forget(&planned.id.to_string());
        let mut request = planned.about("cleanup");
        request["remove_directories"] = json!(true);
        let cleaned = call(self.runners.of(planned.side), request);
        let value = cleaned.map_or_else(|e| format!("error:{e:#}"), |_| "ok".to_owned());
        let rows = &mut self.recorded.driver_rows;
        rows.insert(format!("driver.{}.cleanup", planned.name), value);
    }

    /// The evidence: every launch, every judged row, the problems and the
    /// verdict, before the leak scan.
    fn evidence(&mut self, gathered: Gathered, started_at: u128) -> Value {
        let checks = self.all_launch_rows(&gathered);
        let (runner, driver) = self.round_rows(&gathered);
        let complete = gathered.members.len() == ROUND.len();
        let rows_pass = expect::passed(&runner) && expect::passed(&driver);
        let problems = &self.recorded.problems;
        let passed = complete && problems.is_empty() && rows_pass && checks_pass(&checks);
        json!({
            "schema": SCHEMA,
            "started_at_ms": started_at, "ended_at_ms": crate::shadow::now_ms(),
            "runners": {"implementer": self.sids.implementer, "reviewer": self.sids.reviewer},
            "launches": self.launch_facts(&gathered), "checks": checks,
            "runner_checks": runner, "driver_checks": driver,
            "problems": problems, "passed": passed,
        })
    }

    /// Every launch's judged rows: those of [`ROUND`], then [`CLOSED`]'s.
    fn all_launch_rows(&mut self, gathered: &Gathered) -> Vec<Value> {
        let mut checks = Vec::new();
        for member in &gathered.members {
            checks.extend(self.launch_rows(member, gathered));
        }
        checks.extend(self.closed_launch_rows());
        checks
    }

    /// The runners' judged rows and the driver's.
    fn round_rows(&self, gathered: &Gathered) -> (Vec<expect::Judged>, Vec<expect::Judged>) {
        let names: Vec<&str> = self.planned.iter().map(|p| p.name).collect();
        let runner_checks = expect::runner_checks(&self.settings.canaries);
        let runner = expect::judge(&runner_checks, &gathered.runner_rows);
        let driver_checks = expect::driver_checks(&names);
        let driver = expect::judge(&driver_checks, &self.recorded.driver_rows);
        (runner, driver)
    }

    /// `member`'s judged rows, step 8b's and the coordinator rows, each
    /// tagged with its launch.
    fn launch_rows(&mut self, member: &Member, gathered: &Gathered) -> Vec<Value> {
        let (canaries, sids) = (&self.settings.canaries, &self.sids);
        let mut checks = expect::checks(member, &gathered.members, canaries, sids);
        let (closed, round) = self.planned.split_at(CLOSED_INDEX + 1);
        if let Some(me) = round.iter().find(|p| p.name == member.name) {
            checks.extend(coordinator::checks(me, round, &closed[CLOSED_INDEX]));
        }
        let with_candidate = member.name == coordinator::WITH_CANDIDATE;
        checks.extend(expect::network_checks(
            &self.settings.network,
            with_candidate,
        ));
        let text = gathered.results.get(&member.name).map(String::as_str);
        self.judged(&member.name, &checks, text.unwrap_or(""))
    }

    /// [`CLOSED`]'s judged rows; none when the round ends before making it.
    fn closed_launch_rows(&mut self) -> Vec<Value> {
        let Some(closed) = self.planned.first() else {
            return Vec::new();
        };
        let checks = coordinator::closed_checks(closed);
        let text = self.recorded.closed_rows.clone().unwrap_or_default();
        self.judged(CLOSED.0, &checks, &text)
    }

    /// The rows in `text`, the launch `name` wrote, judged against
    /// `checks` and each tagged with the launch.
    fn judged(&mut self, name: &str, checks: &[Check], text: &str) -> Vec<Value> {
        let observed = probe::rows(text).unwrap_or_else(|error| {
            let problem = format!("{name}'s rows: {error:#}");
            self.recorded.problems.push(problem);
            BTreeMap::new()
        });
        let tag = |row: expect::Judged| {
            let mut value = serde_json::to_value(row).unwrap_or_default();
            value["launch"] = json!(name);
            value
        };
        expect::judge(checks, &observed)
            .into_iter()
            .map(tag)
            .collect()
    }

    /// What is known of each launch: its id, role, directories, `ready`
    /// and output.
    fn launch_facts(&self, gathered: &Gathered) -> Vec<Value> {
        let ready = |name: &str| gathered.members.iter().find(|m| m.name == name);
        let fact = |planned: &Planned| {
            json!({"name": planned.name, "role": planned.side.name(),
                   "launch": planned.id.to_string(), "profile": planned.spec.profile,
                   "work": planned.spec.work, "ready": ready(planned.name).map(|m| &m.ready),
                   "output": self.recorded.outputs.get(planned.name)})
        };
        self.planned.iter().map(fact).collect()
    }

    /// `evidence` with the leak scan's judged rows added, failed when a
    /// source is not clean: the evidence as it stands and what the logs
    /// this process reads and each runner's `service.log` gained while the
    /// round ran. Every planted text and digest the evidence holds is then
    /// redacted ([`leaks::Planted::redact`]), so its row says `found` and
    /// the written evidence names neither.
    fn scanned(&mut self, mut evidence: Value) -> Value {
        let text = serde_json::to_vec(&evidence).map_err(anyhow::Error::from);
        let mut rows = BTreeMap::from([("leak.evidence".to_owned(), self.planted.row(&text))]);
        for log in &self.own_logs {
            let read = read_appended(&log.path, log.from, LOG_LIMIT);
            rows.insert(log.key.clone(), self.planted.row(&read));
        }
        rows.extend(self.runner_logs());
        let checks: Vec<Check> = rows.keys().map(|key| leaks::check(key)).collect();
        let judged = expect::judge(&checks, &rows);
        let passed = evidence["passed"] == true && expect::passed(&judged);
        self.planted.redact(&mut evidence);
        evidence["leak_checks"] = json!(judged);
        evidence["passed"] = json!(passed);
        evidence
    }

    /// Asks each runner for the length of its `service.log` and keeps it,
    /// where the scan of that log begins; a log whose length is not
    /// answered is scanned from its start.
    fn measure_runner_logs(&mut self) {
        for side in [Side::Implementer, Side::Reviewer] {
            let log = self.runner_log(side);
            let size = size_at(self.runners.of(side), &log).unwrap_or(0);
            self.runner_log_from.insert(side, size);
        }
    }

    /// The leak rows of what each runner's `service.log` gained while the
    /// round ran, which the runner reads from the length it gave at the
    /// round's start, or from its start when the log is now shorter.
    fn runner_logs(&mut self) -> BTreeMap<String, String> {
        let mut rows = BTreeMap::new();
        for side in [Side::Implementer, Side::Reviewer] {
            let (log, from) = (self.runner_log(side), self.runner_log_from.get(&side));
            let from = from.copied().unwrap_or(0);
            let read = read_at(self.runners.of(side), &log, from, LOG_LIMIT);
            let key = format!("leak.{}_runner_log", side.name());
            rows.insert(key, self.planted.row(&read));
        }
        rows
    }

    /// The path of `side`'s runner's `service.log`, beside its probe launch
    /// root: the installer makes that root below the runner's state
    /// directory.
    fn runner_log(&self, side: Side) -> PathBuf {
        let root = self.settings.launch_root(side);
        root.parent().unwrap_or(root).join("service.log")
    }
}

/// The length of the file at `path` now, or 0 when it cannot be read, so
/// that a log made during the round is scanned whole.
fn log_length(path: &Path) -> u64 {
    std::fs::metadata(path).map_or(0, |metadata| metadata.len())
}

/// What the file at `path` holds from byte `from` on, or from its start
/// when it is now shorter than `from`: the rule of the runner's reader
/// ([`reader::read_part`]). More than `limit` bytes is an error, so a scan
/// never passes over what it did not read.
fn read_appended(path: &Path, from: u64, limit: usize) -> Result<Vec<u8>> {
    let mut file = std::fs::File::open(path)?;
    Ok(reader::read_part(&mut file, from, limit)?.bytes)
}

/// The candidate's `PATH`: the directory of the fixture program `program`,
/// when it names one, then `System32`. Both are a convenience, not a
/// requirement: the round's candidate command names the fixture program by
/// its full path.
fn candidate_path(program: &Path) -> Vec<PathBuf> {
    let system = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
    let tools = program
        .parent()
        .filter(|tools| !tools.as_os_str().is_empty());
    let tools = tools.into_iter().map(Path::to_owned);
    tools.chain([Path::new(&system).join("System32")]).collect()
}

/// Whether no tagged row failed.
fn checks_pass(rows: &[Value]) -> bool {
    rows.iter().all(|row| row["status"] != "fail")
}

/// Sends `request` and returns the runner's answer if it says `ok`; a
/// refusal is an error that carries the runner's reason.
fn call<L: Link>(link: &mut L, request: Value) -> Result<Value> {
    let answer = link.ask(&request)?;
    if answer["ok"] == json!(true) {
        return Ok(answer);
    }
    let reason = answer["error"].as_str().unwrap_or("no reason given");
    bail!("the runner refused {}: {reason}", request["op"])
}

/// The bytes of the file at `path` from byte `from` on, or from its start
/// when it is now shorter, at most `limit` of them, read by the runner
/// behind `link` with its own account, refusing links.
pub(super) fn read_at<L: Link>(
    link: &mut L,
    path: &Path,
    from: u64,
    limit: usize,
) -> Result<Vec<u8>> {
    let answer = call(link, read_request(path, from, limit)?)?;
    let hex = answer["hex"]
        .as_str()
        .context("the read answer has no bytes")?;
    hex::decode(hex).context("the read answer's bytes are not hex")
}

/// The length in bytes of the file at `path`, as the runner behind `link`
/// answers a read of none of it.
pub(super) fn size_at<L: Link>(link: &mut L, path: &Path) -> Result<u64> {
    let answer = call(link, read_request(path, 0, 0)?)?;
    answer["size"]
        .as_u64()
        .context("the read answer has no size")
}

/// The runner's `read` of `path` from byte `from` with `limit`. An offset
/// of 0 is left out, so the request is one a runner without offsets
/// accepts.
fn read_request(path: &Path, from: u64, limit: usize) -> Result<Value> {
    let root = path.parent().context("the path has no directory")?;
    let relative = path.file_name().context("the path names no file")?;
    let mut request = json!({"op": "read", "root": root, "relative": PathBuf::from(relative),
                             "limit": limit});
    if from > 0 {
        request["offset"] = json!(from);
    }
    Ok(request)
}

/// A refused read as a row value: `error:5` for access denied, otherwise
/// the Windows error code, or the whole message on one line.
fn refusal(error: &anyhow::Error) -> String {
    let text = format!("{error:#}");
    match windows_code(&text) {
        Some(5) => DENIED.to_owned(),
        Some(code) => format!("error:{code}"),
        None => format!("error:{}", text.replace(['\r', '\n'], " ")),
    }
}

/// The code in a "Windows error N" message.
fn windows_code(text: &str) -> Option<u32> {
    let (_, rest) = text.rsplit_once("Windows error ")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// `bytes` as text, invalid sequences replaced.
fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

/// Runs the round once from the service, unless its evidence file already
/// exists, and writes the evidence. The file is claimed, saying the round
/// is unfinished, before anything is asked of a runner, so a round that
/// crashed or could not write its end is never run a second time. The
/// round's launches are held in `calls`, which the service serves on its
/// launch-calls pipe meanwhile, and the service's own `service.log` is
/// scanned with the evidence. The service then takes no work.
pub fn serve(
    settings: &SupervisorSettings,
    environment: BTreeMap<String, String>,
    calls: Arc<ProbeCalls>,
) -> Result<()> {
    let probe = &settings.probe;
    if !claim_evidence(&probe.evidence, SCHEMA)? {
        let shown = probe.evidence.display();
        eprintln!("agentc-supervisor windows-service: probe: {shown} exists; not run again");
        return Ok(());
    }
    let (runners, sids) = runners(settings)?;
    let log = settings.state_dir.join("service.log");
    let round = Round::new(probe, sids, runners, environment)
        .answered_by(calls, &settings.launch_calls_pipe)
        .scanning("supervisor_log", &log);
    let evidence = round.run();
    write_evidence(&probe.evidence, &evidence)?;
    eprintln!(
        "agentc-supervisor windows-service: probe: passed={}",
        evidence["passed"]
    );
    Ok(())
}

/// The links to both runners `settings` names, and their accounts.
fn runners(settings: &SupervisorSettings) -> Result<(Runners<PipeLink>, Sids)> {
    let (pipe, sid) = settings.reviewer_runner().context("no reviewer runner")?;
    let runners = Runners {
        implementer: PipeLink::new(&settings.runner_pipe, &settings.runner_sid),
        reviewer: PipeLink::new(pipe, sid),
    };
    let sids = Sids {
        implementer: settings.runner_sid.clone(),
        reviewer: sid.to_owned(),
    };
    Ok((runners, sids))
}

/// Creates the evidence file at `path` in the form `schema`, saying the
/// round is unfinished; false when it exists already.
pub(super) fn claim_evidence(path: &Path, schema: &str) -> Result<bool> {
    let mut options = std::fs::OpenOptions::new();
    let file = match options.write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("create {}", path.display())),
    };
    let body = json!({"schema": schema, "unfinished": true,
                      "started_at_ms": crate::shadow::now_ms()});
    serde_json::to_writer_pretty(&file, &body)?;
    file.sync_all().context("flush the evidence file")?;
    Ok(true)
}

/// Writes `evidence` whole at `path`: under a temporary name, then renamed.
pub(super) fn write_evidence(path: &Path, evidence: &Value) -> Result<()> {
    let partial = path.with_extension("partial");
    let text = serde_json::to_vec_pretty(evidence)?;
    std::fs::write(&partial, text).with_context(|| format!("write {}", partial.display()))?;
    std::fs::rename(&partial, path).with_context(|| format!("rename to {}", path.display()))
}

#[cfg(test)]
mod tests;
