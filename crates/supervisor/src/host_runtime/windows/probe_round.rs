//! The installed supervisor's probe mode (step 8b): one role round through
//! both runner services, run once instead of taking work.
//!
//! The round asks each runner who it is, then makes the launches of
//! [`LAUNCHES`] one after another, each at its own role's runner, so that
//! their starts do not contend for the egress broker's one control pipe.
//! All of them are alive together once each has written `ready`; only then
//! is each given its spec, so every attack meets a peer that holds its
//! victims. Each runner is then asked for every credential canary, its own
//! role's and the other's. Whatever happened, every launch the round made
//! is asked to stop, ended if it does not, and cleaned up with its
//! directories, before the evidence is written. What the rows must be is
//! [`crate::service::probe`]'s; this module only gathers them.
use super::job::Limits;
use super::launcher::LaunchSpec;
use super::remote::{Link, PipeLink};
use crate::service::probe::expect::{self, DENIED, Sids};
use crate::service::probe::{self, CanaryKind, LAUNCHES, Member, ProbeSettings, Ready, Side};
use crate::service::supervisor::SupervisorSettings;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use uuid::Uuid;

/// The bounds of each probe launch's job.
const LIMITS: Limits = Limits {
    processes: 16,
    process_memory_mb: 512,
    job_memory_mb: 1024,
};
/// How often a file the round waits for is looked for.
const POLL: Duration = Duration::from_millis(250);
/// How long a launch asked to stop has to end by itself.
const STOP_WAIT_MS: u64 = 10_000;
/// The longest file the round reads from a launch.
const FILE_LIMIT: usize = 256 * 1024;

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

/// One launch of the round and how far it got.
struct Planned {
    name: &'static str,
    side: Side,
    id: Uuid,
    spec: LaunchSpec,
    /// Whether a prepare, and a start, were asked for.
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
}

/// What the round gathered before it ended its launches.
#[derive(Default)]
struct Gathered {
    members: Vec<Member>,
    /// Each launch's rows, by name, as it wrote them.
    results: BTreeMap<String, String>,
    runner_rows: BTreeMap<String, String>,
}

/// One round over `L`.
pub struct Round<'a, L: Link> {
    settings: &'a ProbeSettings,
    sids: Sids,
    runners: Runners<L>,
    environment: BTreeMap<String, String>,
    planned: Vec<Planned>,
    driver_rows: BTreeMap<String, String>,
    logs: BTreeMap<String, String>,
    problems: Vec<String>,
}

impl<'a, L: Link> Round<'a, L> {
    /// A round of `settings` at `runners`, whose accounts must be `sids`;
    /// each launch gets exactly `environment`.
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
            planned: Vec::new(),
            driver_rows: BTreeMap::new(),
            logs: BTreeMap::new(),
            problems: Vec::new(),
        }
    }

    /// Runs the round, ends everything it made, and returns the evidence.
    pub fn run(mut self) -> Value {
        let started_at = crate::shadow::now_ms();
        let gathered = self.gather();
        self.end_all();
        let gathered = gathered.unwrap_or_else(|error| {
            self.problems.push(format!("{error:#}"));
            Gathered::default()
        });
        self.evidence(gathered, started_at)
    }

    /// Every step up to the runners' own reads; the first failure ends it.
    fn gather(&mut self) -> Result<Gathered> {
        self.check_identities()?;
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

    /// Prepares and starts every launch, one after another.
    fn make_launches(&mut self) -> Result<()> {
        for (name, side) in LAUNCHES {
            let root = self.settings.launch_root(side);
            self.planned.push(Planned::new(name, side, root));
            let index = self.planned.len() - 1;
            self.prepare(index)?;
            self.start(index)?;
        }
        Ok(())
    }

    /// Asks the launch's runner to prepare it, for its role and a task of
    /// its own name.
    fn prepare(&mut self, index: usize) -> Result<()> {
        let planned = &mut self.planned[index];
        let mut request = planned.about("prepare");
        request["spec"] = serde_json::to_value(&planned.spec)?;
        request["role"] = json!(planned.side.name());
        request["task"] = json!(format!("probe-{}", planned.name));
        planned.prepared = true;
        let link = self.runners.of(planned.side);
        let answer = call(link, request).with_context(|| format!("prepare {}", planned.name))?;
        planned.package_sid = answer["package_sid"].as_str().map(str::to_owned);
        Ok(())
    }

    /// Asks the launch's runner to start the fixture's `peers` mode in it.
    fn start(&mut self, index: usize) -> Result<()> {
        let planned = &mut self.planned[index];
        let (control, work) = (&planned.spec.control, &planned.spec.work);
        let mut argv = self.settings.fixture.clone();
        let paths = [control, work].map(|path| path.display().to_string());
        argv.extend(
            ["peers".to_owned(), planned.name.to_owned()]
                .into_iter()
                .chain(paths),
        );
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

    /// Waits for every launch's `ready` and reads it.
    fn ready_members(&mut self) -> Result<Vec<Member>> {
        let wait = Duration::from_secs(self.settings.ready_seconds);
        let mut members = Vec::new();
        for index in 0..self.planned.len() {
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

    /// Has each runner put each launch's spec in its control directory.
    fn give_specs(&mut self, members: &[Member]) -> Result<()> {
        let hives = [Side::Implementer, Side::Reviewer].map(|s| (s, self.sids.of(s).to_owned()));
        for (planned, member) in self.planned.iter().zip(members) {
            let text = probe::spec_text(member, members, &self.settings.canaries, &hives);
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
        for index in 0..self.planned.len() {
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
                let read = read_at(self.runners.of(side), path);
                let key = format!("runner.{}.credential.{}", side.name(), canary.label);
                rows.insert(key, read.map_or_else(|e| refusal(&e), |_| "ok".to_owned()));
            }
        }
        rows
    }

    /// The text of `name` in launch `index`'s working directory, once it
    /// appears within `wait`. A launch that ends first fails the wait.
    fn wait_file(&mut self, index: usize, name: &str, wait: Duration) -> Result<String> {
        let deadline = Instant::now() + wait;
        let (side, work) = (
            self.planned[index].side,
            self.planned[index].spec.work.clone(),
        );
        loop {
            let error = match read_at(self.runners.of(side), &work.join(name)) {
                Ok(bytes) => return String::from_utf8(bytes).context("the file is not UTF-8"),
                Err(error) => error,
            };
            let launch = self.planned[index].name;
            if let Some(code) = self.exit_of(index, 0) {
                bail!("{launch} exited with code {code} before it wrote {name}");
            }
            if Instant::now() >= deadline {
                bail!(
                    "{launch} wrote no {name} within {} s: {error:#}",
                    wait.as_secs()
                );
            }
            std::thread::sleep(POLL);
        }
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
        let exit = match self.exit_of(index, STOP_WAIT_MS) {
            Some(code) => code.to_string(),
            None => {
                let planned = &self.planned[index];
                _ = call(self.runners.of(planned.side), planned.about("terminate"));
                "still running; terminated".to_owned()
            }
        };
        self.driver_rows.insert(format!("driver.{name}.exit"), exit);
        let planned = &self.planned[index];
        let output = read_at(
            self.runners.of(planned.side),
            &planned.spec.work.join("output.log"),
        );
        let text = output.map_or_else(|e| format!("unread: {e:#}"), |b| lossy(&b));
        self.logs.insert(name.to_owned(), text);
    }

    /// Has the runner remove launch `index` with its directories.
    fn clean_one(&mut self, index: usize) {
        let planned = &self.planned[index];
        let mut request = planned.about("cleanup");
        request["remove_directories"] = json!(true);
        let cleaned = call(self.runners.of(planned.side), request);
        let value = cleaned.map_or_else(|e| format!("error:{e:#}"), |_| "ok".to_owned());
        self.driver_rows
            .insert(format!("driver.{}.cleanup", planned.name), value);
    }

    /// The evidence: every launch, every judged row, the problems and the
    /// verdict.
    fn evidence(&mut self, gathered: Gathered, started_at: u128) -> Value {
        let mut checks = Vec::new();
        for member in &gathered.members {
            checks.extend(self.launch_rows(member, &gathered));
        }
        let names: Vec<&str> = self.planned.iter().map(|p| p.name).collect();
        let runner = expect::judge(
            &expect::runner_checks(&self.settings.canaries),
            &gathered.runner_rows,
        );
        let driver = expect::judge(&expect::driver_checks(&names), &self.driver_rows);
        let complete = gathered.members.len() == LAUNCHES.len();
        let rows_pass = [&runner, &driver].iter().all(|r| expect::passed(r));
        let passed = complete && self.problems.is_empty() && rows_pass && checks_pass(&checks);
        json!({
            "schema": "agentc-role-probe/1",
            "started_at_ms": started_at, "ended_at_ms": crate::shadow::now_ms(),
            "runners": {"implementer": self.sids.implementer, "reviewer": self.sids.reviewer},
            "launches": self.launch_facts(&gathered), "checks": checks,
            "runner_checks": runner, "driver_checks": driver,
            "problems": self.problems, "passed": passed,
        })
    }

    /// `member`'s judged rows, each tagged with its launch.
    fn launch_rows(&mut self, member: &Member, gathered: &Gathered) -> Vec<Value> {
        let (canaries, sids) = (&self.settings.canaries, &self.sids);
        let checks = expect::checks(member, &gathered.members, canaries, sids);
        let text = gathered
            .results
            .get(&member.name)
            .map_or("", String::as_str);
        let observed = probe::rows(text).unwrap_or_else(|error| {
            self.problems
                .push(format!("{}'s rows: {error:#}", member.name));
            BTreeMap::new()
        });
        let judged = expect::judge(&checks, &observed);
        let tag = |row: expect::Judged| {
            let mut value = serde_json::to_value(row).unwrap_or_default();
            value["launch"] = json!(member.name);
            value
        };
        judged.into_iter().map(tag).collect()
    }

    /// What is known of each launch: its id, role, directories, `ready`
    /// and output.
    fn launch_facts(&self, gathered: &Gathered) -> Vec<Value> {
        let ready = |name: &str| gathered.members.iter().find(|m| m.name == name);
        let fact = |planned: &Planned| {
            json!({"name": planned.name, "role": planned.side.name(),
                   "launch": planned.id.to_string(), "profile": planned.spec.profile,
                   "work": planned.spec.work, "ready": ready(planned.name).map(|m| &m.ready),
                   "output": self.logs.get(planned.name)})
        };
        self.planned.iter().map(fact).collect()
    }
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

/// The bytes of the file at `path`, read by the runner behind `link` with
/// its own account, refusing links.
fn read_at<L: Link>(link: &mut L, path: &Path) -> Result<Vec<u8>> {
    let root = path.parent().context("the path has no directory")?;
    let relative = path.file_name().context("the path names no file")?;
    let request = json!({"op": "read", "root": root, "relative": PathBuf::from(relative),
                         "limit": FILE_LIMIT});
    let answer = call(link, request)?;
    let hex = answer["hex"]
        .as_str()
        .context("the read answer has no bytes")?;
    hex::decode(hex).context("the read answer's bytes are not hex")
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
/// service then takes no work.
pub fn serve(settings: &SupervisorSettings, environment: BTreeMap<String, String>) -> Result<()> {
    let probe = &settings.probe;
    if !claim_evidence(&probe.evidence)? {
        let shown = probe.evidence.display();
        eprintln!("agentc-supervisor windows-service: probe: {shown} exists; not run again");
        return Ok(());
    }
    let (pipe, sid) = settings.reviewer_runner().context("no reviewer runner")?;
    let runners = Runners {
        implementer: PipeLink::new(&settings.runner_pipe, &settings.runner_sid),
        reviewer: PipeLink::new(pipe, sid),
    };
    let sids = Sids {
        implementer: settings.runner_sid.clone(),
        reviewer: sid.to_owned(),
    };
    let evidence = Round::new(probe, sids, runners, environment).run();
    write_evidence(&probe.evidence, &evidence)?;
    eprintln!(
        "agentc-supervisor windows-service: probe: passed={}",
        evidence["passed"]
    );
    Ok(())
}

/// Creates the evidence file at `path`, saying the round is unfinished;
/// false when it exists already.
fn claim_evidence(path: &Path) -> Result<bool> {
    let mut options = std::fs::OpenOptions::new();
    let file = match options.write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => return Ok(false),
        Err(error) => return Err(error).with_context(|| format!("create {}", path.display())),
    };
    let body = json!({"schema": "agentc-role-probe/1", "unfinished": true,
                      "started_at_ms": crate::shadow::now_ms()});
    serde_json::to_writer_pretty(&file, &body)?;
    file.sync_all().context("flush the evidence file")?;
    Ok(true)
}

/// Writes `evidence` whole at `path`: under a temporary name, then renamed.
fn write_evidence(path: &Path, evidence: &Value) -> Result<()> {
    let partial = path.with_extension("partial");
    let text = serde_json::to_vec_pretty(evidence)?;
    std::fs::write(&partial, text).with_context(|| format!("write {}", partial.display()))?;
    std::fs::rename(&partial, path).with_context(|| format!("rename to {}", path.display()))
}

#[cfg(test)]
mod tests;
