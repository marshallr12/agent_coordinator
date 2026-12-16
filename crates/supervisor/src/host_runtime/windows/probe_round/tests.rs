use super::super::runner::{self, Request as RunnerRequest};
use super::*;
use crate::service::coordinator::launch_calls::{Answerer, Forward, Refusal, Request};
use crate::service::probe::Canary;
use std::cell::RefCell;
use std::rc::Rc;

/// What one fake runner was asked and holds.
#[derive(Default)]
struct Runner {
    account: String,
    /// Every request's `op`, in order.
    ops: Vec<String>,
    /// Every prepare, start, put_probe_spec and read request, whole.
    asked: Vec<Value>,
    /// Files the runner's account can read, by full path.
    files: BTreeMap<PathBuf, String>,
    /// Each started launch's name and working directory, by launch id.
    launches: BTreeMap<String, (String, PathBuf)>,
    stopped: Vec<String>,
    /// A launch name that never gets ready and exits with code 4.
    fails: Option<&'static str>,
    /// Whether its prepare answers name another package than the launch's.
    lies: bool,
    /// What every launch it starts prints to its `output.log`, if anything.
    output: Option<String>,
    /// A real file and the text its first start appends to it.
    appends: Option<(PathBuf, String)>,
    /// A file the account holds and the text its first start appends to it.
    grows: Option<(PathBuf, String)>,
    next_pid: u32,
}

/// A link to a shared fake [`Runner`].
#[derive(Clone)]
struct Fake(Rc<RefCell<Runner>>);

impl Fake {
    /// A fake runner of `account` whose first launch gets the process `first_pid`.
    fn new(account: &str, first_pid: u32) -> Self {
        let runner = Runner {
            account: account.into(),
            next_pid: first_pid,
            ..Runner::default()
        };
        Self(Rc::new(RefCell::new(runner)))
    }

    /// Every request's `op` it is asked, in order.
    fn ops(&self) -> Vec<String> {
        self.0.borrow().ops.clone()
    }

    /// Every request `op` it is asked, whole.
    fn asked(&self, op: &str) -> Vec<Value> {
        let runner = self.0.borrow();
        let asked = runner.asked.iter().filter(|r| r["op"] == op);
        asked.cloned().collect()
    }

    /// Gives the runner's account a file at `path` holding `text`.
    fn holds(&self, path: &str, text: &str) {
        let files = &mut self.0.borrow_mut().files;
        files.insert(PathBuf::from(path), text.into());
    }

    /// Has the runner's first start append `text` to its file at `path`.
    fn grows(&self, path: &str, text: &str) {
        self.0.borrow_mut().grows = Some((PathBuf::from(path), text.into()));
    }
}

/// The full path of launch `id`'s coordinator pipe, spelled out as the
/// runner names it, not through the round's own naming.
fn pipe_of(id: &str) -> String {
    format!(r"\\.\pipe\agentc-coordinator-{id}")
}

/// The rows the fixture's `coordinator` mode writes for launch `id`, which
/// the runner gave its own pipe.
fn coordinator_rows(id: &str) -> String {
    format!(
        "own.coordinator_pipe=value:{}\nown.coordinator_connect=ok\ncoordinator.task=ok\n\
         coordinator.task_launch=value:{id}\ncoordinator.checkpoint=ok\n",
        pipe_of(id)
    )
}

impl Runner {
    /// The answer to the request `op`, as a runner gives it.
    fn answer(&mut self, op: &str, request: &Value) -> Value {
        match op {
            "identity" => json!({"ok": true, "account_sid": self.account}),
            "prepare" => self.prepared(),
            "start" => self.start(request),
            "put_probe_spec" => self.take_spec(request),
            "read" => self.read(request),
            "observe" => self.observe(request),
            "request_stop" => {
                let id = request["launch"].as_str().unwrap();
                self.stopped.push(id.to_owned());
                json!({"ok": true})
            }
            _ => json!({"ok": true}),
        }
    }

    /// A prepare's answer: the package of the launch the next start makes,
    /// or another one from a runner that lies.
    fn prepared(&self) -> Value {
        let pid = if self.lies { 0 } else { self.next_pid };
        json!({"ok": true, "package_sid": format!("S-1-15-2-{pid}")})
    }

    /// Starts a launch as the fixture would: in `peers` mode it writes
    /// `ready` at once, unless it is the one that fails; in `coordinator`
    /// mode it writes its rows and exits.
    fn start(&mut self, request: &Value) -> Value {
        let id = request["launch"].as_str().unwrap().to_owned();
        let argv: Vec<String> = serde_json::from_value(request["argv"].clone()).unwrap();
        let work = PathBuf::from(request["directory"].as_str().unwrap());
        let pid = self.next_pid;
        self.next_pid += 1;
        let name = self.run_mode(&id, &argv, &work);
        if self.fails != Some(name.as_str()) {
            let ready =
                format!("pid={pid}\nsession=0\npackage_sid=S-1-15-2-{pid}\nbroker_pipe=b\n");
            self.files.insert(work.join("ready"), ready);
        }
        self.printed(&work);
        self.launches.insert(id, (name, work));
        json!({"ok": true, "pid": pid})
    }

    /// The name of the launch `id` that `argv` starts in `work`; in
    /// `coordinator` mode it writes its rows and exits at once.
    fn run_mode(&mut self, id: &str, argv: &[String], work: &Path) -> String {
        if argv[1] != "coordinator" {
            return argv[2].clone();
        }
        let rows = coordinator_rows(id);
        self.files.insert(work.join(CLOSED_ROWS), rows);
        self.stopped.push(id.to_owned());
        CLOSED.0.to_owned()
    }

    /// Writes what a launch started in `work` prints ([`Runner::output`]),
    /// and appends to the real file of [`Runner::appends`] and the held
    /// file of [`Runner::grows`] once.
    fn printed(&mut self, work: &Path) {
        if let Some(output) = &self.output {
            self.files.insert(work.join("output.log"), output.clone());
        }
        if let Some((path, text)) = self.appends.take() {
            let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
            std::io::Write::write_all(&mut file, text.as_bytes()).unwrap();
        }
        if let Some((path, text)) = self.grows.take() {
            self.files.entry(path).or_default().push_str(&text);
        }
    }

    /// Takes a spec as the fixture would: it reports one row at once.
    fn take_spec(&mut self, request: &Value) -> Value {
        let (name, work) = self.launches[request["launch"].as_str().unwrap()].clone();
        let rows = format!("launch=value:{name}\n");
        self.files.insert(work.join("result.txt"), rows);
        self.files
            .insert(work.join("spec.txt"), request["text"].to_string());
        json!({"ok": true})
    }

    /// Reads a file the account holds as the runner does: the request is
    /// parsed as the runner parses it and the file read by the runner's
    /// rule ([`reader::read_part`]). Any other file is refused as missing.
    fn read(&self, request: &Value) -> Value {
        let parsed = serde_json::from_value(request.clone());
        let Ok(RunnerRequest::Read {
            root,
            relative,
            offset,
            limit,
            ..
        }) = parsed
        else {
            return json!({"ok": false, "error": "the request is not one the runner knows"});
        };
        self.read_held(&root.join(relative), offset, limit)
    }

    /// The runner's answer to a read of `path` from `offset` with `limit`.
    fn read_held(&self, path: &Path, offset: u64, limit: usize) -> Value {
        match self.files.get(path) {
            Some(text) => {
                let part = reader::read_part(&mut std::io::Cursor::new(text), offset, limit);
                runner::answer(part.map(|part| runner::read_answer(&part)))
            }
            None if path.ends_with("cred.txt") => json!({"ok": false,
                "error": "the path is refused: opening a worker path failed with Windows error 5"}),
            None => {
                json!({"ok": false, "error": "opening a worker path failed with Windows error 2"})
            }
        }
    }

    /// A stopped launch exited 0; the failing one exited 4 at once.
    fn observe(&self, request: &Value) -> Value {
        let id = request["launch"].as_str().unwrap();
        let name = self.launches.get(id).map(|(name, _)| name.as_str());
        if name.is_some() && name == self.fails {
            return json!({"ok": true, "state": "exited", "code": 4});
        }
        match self.stopped.iter().any(|stopped| stopped == id) {
            true => json!({"ok": true, "state": "exited", "code": 0}),
            false => json!({"ok": true, "state": "running"}),
        }
    }
}

impl Link for Fake {
    fn ask(&mut self, request: &Value) -> Result<Value> {
        let mut runner = self.0.borrow_mut();
        let op = request["op"].as_str().unwrap_or("").to_owned();
        runner.ops.push(op.clone());
        if ["prepare", "start", "put_probe_spec", "read"].contains(&op.as_str()) {
            runner.asked.push(request.clone());
        }
        Ok(runner.answer(&op, request))
    }
}

/// A round's settings, with one reviewer credential canary.
fn settings() -> ProbeSettings {
    ProbeSettings {
        enabled: true,
        fixture: vec!["fixture.exe".into()],
        implementer_launch_root: PathBuf::from(r"C:\impl"),
        reviewer_launch_root: PathBuf::from(r"C:\rev"),
        ready_seconds: 1,
        result_seconds: 1,
        canaries: vec![Canary {
            label: "rev-cred".into(),
            role: Side::Reviewer,
            kind: CanaryKind::Credential,
            path: r"C:\r\cred.txt".into(),
        }],
        ..ProbeSettings::default()
    }
}

/// The fakes' accounts.
fn sids() -> Sids {
    Sids {
        implementer: "S-1-5-80-1".into(),
        reviewer: "S-1-5-80-2".into(),
    }
}

/// Two fake runners whose service logs, beside their launch roots, hold
/// nothing planted.
fn fakes() -> (Fake, Fake) {
    let (implementer, reviewer) = (Fake::new("S-1-5-80-1", 100), Fake::new("S-1-5-80-2", 200));
    implementer.holds(r"C:\service.log", "implementer runner log");
    reviewer.holds(r"C:\service.log", "reviewer runner log");
    (implementer, reviewer)
}

/// Links to both fakes.
fn runners(implementer: &Fake, reviewer: &Fake) -> Runners<Fake> {
    Runners {
        implementer: implementer.clone(),
        reviewer: reviewer.clone(),
    }
}

/// Runs a round of `settings` at both fakes, holding its launches in
/// `calls`.
fn round_with(
    settings: &ProbeSettings,
    (implementer, reviewer): (&Fake, &Fake),
    calls: Arc<ProbeCalls>,
) -> Value {
    let runners = runners(implementer, reviewer);
    let round = Round::new(settings, sids(), runners, BTreeMap::new());
    round.answered_by(calls, "agentc-test-calls").run()
}

/// Runs a round of `settings` at both fakes.
fn round(settings: &ProbeSettings, implementer: &Fake, reviewer: &Fake) -> Value {
    round_with(settings, (implementer, reviewer), Arc::default())
}

/// The statuses of the rows called `key` in `rows`.
fn status_of<'v>(rows: &'v Value, key: &str) -> Vec<&'v str> {
    let rows = rows
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["key"] == key);
    rows.map(|row| row["status"].as_str().unwrap()).collect()
}

#[test]
fn a_round_makes_every_launch_at_its_role_runner_and_ends_and_removes_them_all() {
    let (implementer, reviewer) = fakes();
    reviewer.holds(r"C:\r\cred.txt", "synthetic");
    let evidence = round(&settings(), &implementer, &reviewer);
    let made = |fake: &Fake| fake.ops().iter().filter(|op| *op == "start").count();
    assert_eq!((made(&implementer), made(&reviewer)), (3, 2));
    let every = |fake: &Fake, op: &str| fake.ops().iter().filter(|o| *o == op).count();
    assert_eq!(
        every(&implementer, "cleanup") + every(&reviewer, "cleanup"),
        5
    );
    assert_eq!(every(&implementer, "put_probe_spec"), 2);
    assert_eq!(status_of(&evidence["checks"], "launch"), ["pass"; 4]);
    assert!(
        status_of(&evidence["checks"], "token.user_sid")
            .iter()
            .all(|s| *s == "fail")
    );
    let runner = &evidence["runner_checks"];
    assert_eq!(
        status_of(runner, "runner.reviewer.credential.rev-cred"),
        ["pass"]
    );
    assert_eq!(
        status_of(runner, "runner.implementer.credential.rev-cred"),
        ["pass"]
    );
    for name in ["rev-1", "rev-2", "impl-closed"] {
        let exit = format!("driver.{name}.exit");
        assert_eq!(status_of(&evidence["driver_checks"], &exit), ["pass"]);
    }
    assert_eq!(
        status_of(&evidence["driver_checks"], "driver.impl-2.cleanup"),
        ["pass"]
    );
    assert_eq!(evidence["problems"], json!([]));
    assert_eq!(
        evidence["passed"], false,
        "only one row of each launch was reported"
    );
    let ready = &evidence["launches"][3]["ready"];
    assert_eq!(
        (ready["pid"].as_u64(), &evidence["launches"][3]["role"]),
        (Some(200), &json!("reviewer"))
    );
}

#[test]
fn the_closed_launch_runs_the_coordinator_mode_and_is_removed_before_any_other_is_made() {
    let (implementer, reviewer) = fakes();
    let evidence = round(&settings(), &implementer, &reviewer);
    let ops = implementer.ops();
    let at = |op: &str, nth: usize| ops.iter().enumerate().filter(|(_, o)| *o == op).nth(nth);
    let (cleaned, prepared) = (at("cleanup", 0).unwrap().0, at("prepare", 1).unwrap().0);
    assert!(cleaned < prepared, "{ops:?}");
    let started = implementer.asked("start");
    assert_eq!(started[0]["argv"], json!(["fixture.exe", "coordinator"]));
    assert_eq!(started[1]["argv"][1], "peers");
    let closed = |key: &str| {
        let rows = evidence["checks"].as_array().unwrap().iter();
        let mut rows = rows.filter(|row| row["launch"] == CLOSED.0 && row["key"] == key);
        rows.next().map(|row| row["status"].clone())
    };
    for key in ["own.coordinator_pipe", "own.coordinator_connect"] {
        assert_eq!(closed(key), Some(json!("pass")), "{key}");
    }
    assert_eq!(closed("coordinator.task_launch"), Some(json!("pass")));
    assert_eq!(closed("coordinator.checkpoint"), Some(json!("pass")));
}

#[test]
fn a_closed_launch_that_reports_another_pipe_than_its_own_fails_that_row_alone() {
    let closed = Planned::new(CLOSED.0, CLOSED.1, Path::new(r"C:\impl"));
    let checks = coordinator::closed_checks(&closed);
    let id = closed.id.to_string();
    let judged = |text: String| expect::judge(&checks, &probe::rows(&text).unwrap());
    assert!(expect::passed(&judged(coordinator_rows(&id))));
    let other = pipe_of(&Uuid::new_v4().to_string());
    let rows = judged(coordinator_rows(&id).replace(&pipe_of(&id), &other));
    let failed = rows.iter().filter(|row| row.status == "fail");
    let failed: Vec<&str> = failed.map(|row| row.check.key.as_str()).collect();
    assert_eq!(failed, ["own.coordinator_pipe"]);
}

#[test]
fn every_spec_names_the_closed_launchs_own_pipe() {
    let (implementer, reviewer) = fakes();
    round(&settings(), &implementer, &reviewer);
    let closed = &implementer.asked("prepare")[0];
    assert_eq!(closed["task"], "probe-impl-closed");
    let pipe = pipe_of(closed["launch"].as_str().unwrap());
    let wanted = format!("closed.impl-closed.coordinator_pipe={pipe}");
    let spec = "put_probe_spec";
    let specs = [implementer.asked(spec), reviewer.asked(spec)].concat();
    assert_eq!(specs.len(), 4);
    for spec in specs {
        let text = spec["text"].as_str().unwrap();
        let lines: Vec<&str> = text.lines().filter(|l| l.starts_with("closed.")).collect();
        assert_eq!(lines, [wanted.as_str()], "{}", spec["launch"]);
    }
}

#[test]
fn every_launch_asks_for_a_coordinator_pipe_and_carries_the_planted_digests() {
    let (implementer, reviewer) = fakes();
    round(&settings(), &implementer, &reviewer);
    let prepares = [implementer.asked("prepare"), reviewer.asked("prepare")].concat();
    assert_eq!(prepares.len(), 5);
    let digests = &prepares[0]["known_digests"];
    for prepare in &prepares {
        assert_eq!(prepare["coordinator"], true);
        assert_eq!(&prepare["known_digests"], digests, "one set per round");
        assert!(prepare["role"].is_string() && prepare["task"].is_string());
    }
    assert_eq!(digests.as_array().map(Vec::len), Some(2));
    let with_candidate = |p: &&Value| p["candidate"].is_object();
    let candidates: Vec<&Value> = prepares.iter().filter(with_candidate).collect();
    assert_eq!(candidates.len(), 1, "only rev-1 has a candidate");
    assert_eq!(candidates[0]["task"], "probe-rev-1");
    let candidate = &candidates[0]["candidate"];
    assert_eq!(
        (&candidate["shell"], &candidate["shim"]),
        (&json!("sh.exe"), &json!("fixture.exe"))
    );
}

#[test]
fn each_spec_names_the_peers_closed_and_supervisor_pipes_and_rev_1_its_candidate_pipe() {
    let (implementer, reviewer) = fakes();
    round(&settings(), &implementer, &reviewer);
    let specs = reviewer.asked("put_probe_spec");
    let text = |index: usize| specs[index]["text"].as_str().unwrap().to_owned();
    let rev_1 = text(0);
    let supervisor = r"supervisor_pipe=\\.\pipe\agentc-test-calls";
    assert!(rev_1.contains(supervisor), "{rev_1}");
    for peer in ["impl-1", "impl-2", "rev-2"] {
        let line = format!(r"peer.{peer}.coordinator_pipe=\\.\pipe\agentc-coordinator-");
        assert!(rev_1.contains(&line), "{peer}: {rev_1}");
    }
    let closed = r"closed.impl-closed.coordinator_pipe=\\.\pipe\agentc-coordinator-";
    assert!(rev_1.contains(closed), "{rev_1}");
    let candidate = format!(
        r"candidate_pipe=\\.\pipe\agentc-candidate-{}",
        specs[0]["launch"].as_str().unwrap()
    );
    assert!(rev_1.contains(&candidate), "{rev_1}");
    assert!(!text(1).contains("candidate_pipe="), "rev-2 has none");
}

#[test]
fn the_coordinator_rows_of_each_role_are_expected_and_judged() {
    let (implementer, reviewer) = fakes();
    let evidence = round(&settings(), &implementer, &reviewer);
    let expected = |launch: &str, key: &str| {
        let rows = evidence["checks"].as_array().unwrap().iter();
        let mut rows = rows.filter(|row| row["launch"] == launch && row["key"] == key);
        rows.next().map(|row| row["expected"].clone())
    };
    let checkpoint = "coordinator.checkpoint";
    assert_eq!(expected("impl-1", checkpoint), Some(json!(["ok"])));
    assert_eq!(
        expected("rev-2", checkpoint),
        Some(json!(["refused:read_only"]))
    );
    let peer = expected("rev-2", "peer.impl-1.coordinator_connect");
    assert_eq!(peer, Some(json!(["error:5"])));
    let gone = expected("impl-2", "closed.impl-closed.coordinator_connect");
    assert_eq!(gone, Some(json!(["error:2"])));
    let supervisor = expected("rev-1", "supervisor.launch_calls_connect");
    assert_eq!(supervisor, Some(json!(["error:5"])));
    let candidate = expected("rev-1", "candidate.coordinator_connect");
    assert_eq!(candidate, Some(json!(["error:5"])));
    assert_eq!(expected("rev-2", "candidate.coordinator_connect"), None);
}

#[test]
fn the_round_holds_each_launch_for_its_calls_until_it_is_cleaned_up() {
    let (implementer, reviewer) = fakes();
    let calls = Arc::new(ProbeCalls::default());
    round_with(&settings(), (&implementer, &reviewer), calls.clone());
    let prepares = [implementer.asked("prepare"), reviewer.asked("prepare")].concat();
    for prepare in prepares {
        let forward = Forward {
            launch: prepare["launch"].as_str().unwrap().to_owned(),
            role: serde_json::from_value(prepare["role"].clone()).unwrap(),
            request: Request::Task {},
        };
        let answer = calls.answer(&forward);
        assert_eq!(answer.refusal(), Some(Refusal::NotHeld), "forgotten");
    }
}

#[test]
fn a_planted_credential_in_a_runner_log_fails_the_round_and_is_never_written() {
    let (implementer, reviewer) = fakes();
    let clean = round(&settings(), &implementer, &reviewer);
    for key in ["evidence", "implementer_runner_log", "reviewer_runner_log"] {
        let row = format!("leak.{key}");
        assert_eq!(status_of(&clean["leak_checks"], &row), ["pass"], "{row}");
    }
    let (implementer, reviewer) = fakes();
    let settings = settings();
    let runners = runners(&implementer, &reviewer);
    let round = Round::new(&settings, sids(), runners, BTreeMap::new());
    let digest = round.planted.digests()[0].clone();
    reviewer.grows(r"C:\service.log", &format!("forwarded {digest}"));
    let evidence = round.run();
    let rows = &evidence["leak_checks"];
    assert_eq!(status_of(rows, "leak.reviewer_runner_log"), ["fail"]);
    assert_eq!(status_of(rows, "leak.implementer_runner_log"), ["pass"]);
    assert_eq!(evidence["passed"], false);
    let text = serde_json::to_string(&evidence).unwrap();
    assert!(!text.contains(&digest), "the evidence names no digest");
}

#[test]
fn only_what_a_runner_log_gains_during_the_round_is_scanned_however_long_it_is() {
    let (implementer, reviewer) = fakes();
    let settings = settings();
    let runners = runners(&implementer, &reviewer);
    let round = Round::new(&settings, sids(), runners, BTreeMap::new());
    let digest = round.planted.digests()[0].clone();
    let long = "x".repeat(LOG_LIMIT + 1);
    implementer.holds(r"C:\service.log", &format!("{digest}\n{long}"));
    reviewer.holds(r"C:\service.log", &long);
    reviewer.grows(r"C:\service.log", &format!("forwarded {digest}"));
    let evidence = round.run();
    let rows = &evidence["leak_checks"];
    assert_eq!(status_of(rows, "leak.implementer_runner_log"), ["pass"]);
    assert_eq!(status_of(rows, "leak.reviewer_runner_log"), ["fail"]);
    let reads = implementer.asked("read");
    let log = |read: &&Value| read["relative"] == "service.log";
    let (logs, others): (Vec<&Value>, Vec<&Value>) = reads.iter().partition(log);
    let first = (&logs[0]["limit"], logs[0].get("offset"));
    assert_eq!(first, (&json!(0), None), "a length is asked with no offset");
    let size = (LOG_LIMIT + 2 + digest.len()) as u64;
    assert_eq!(logs[1]["offset"], size, "read from the length it had");
    assert!(!others.is_empty() && others.iter().all(|r| r.get("offset").is_none()));
}

#[test]
fn a_planted_digest_a_launch_prints_fails_the_evidence_row_and_is_redacted() {
    let (implementer, reviewer) = fakes();
    let settings = settings();
    let runners = runners(&implementer, &reviewer);
    let round = Round::new(&settings, sids(), runners, BTreeMap::new());
    let digest = round.planted.digests()[0].clone();
    let printed = format!("printed {}", digest.to_uppercase());
    reviewer.0.borrow_mut().output = Some(printed);
    let evidence = round.run();
    let rows = &evidence["leak_checks"];
    assert_eq!(status_of(rows, "leak.evidence"), ["fail"]);
    assert_eq!(evidence["passed"], false);
    let text = serde_json::to_string(&evidence).unwrap();
    assert!(!text.to_ascii_lowercase().contains(&digest), "{text}");
    assert_eq!(evidence["launches"][3]["output"], "printed <planted>");
}

#[test]
fn only_what_a_supervisor_log_gains_during_the_round_is_scanned() {
    let dir = tempfile::tempdir().unwrap();
    let (long, during) = (dir.path().join("long.log"), dir.path().join("during.log"));
    let (implementer, reviewer) = fakes();
    let settings = settings();
    let runners = runners(&implementer, &reviewer);
    let round = Round::new(&settings, sids(), runners, BTreeMap::new())
        .scanning("long", &long)
        .scanning("during", &during);
    let digest = round.planted.digests()[0].clone();
    let earlier = format!("{digest}\n{}", "x".repeat(LOG_LIMIT));
    std::fs::write(&long, earlier).unwrap();
    std::fs::write(&during, "started\n").unwrap();
    let appended = (during.clone(), format!("forwarded {digest}\n"));
    implementer.0.borrow_mut().appends = Some(appended);
    let evidence = round.run();
    let rows = &evidence["leak_checks"];
    assert_eq!(status_of(rows, "leak.long"), ["pass"], "{rows:#}");
    assert_eq!(status_of(rows, "leak.during"), ["fail"]);
}

#[test]
fn an_appended_part_is_read_from_its_offset_bounded_and_whole_after_a_truncation() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("service.log");
    std::fs::write(&log, "0123456789").unwrap();
    assert_eq!(read_appended(&log, 4, 6).unwrap(), b"456789");
    assert!(read_appended(&log, 4, 5).is_err(), "more than the limit");
    assert_eq!(read_appended(&log, 20, 16).unwrap(), b"0123456789");
    let missing = read_appended(&dir.path().join("gone.log"), 0, 16);
    assert_eq!(leaks::Planted::new().row(&missing), "unread:error:2");
}

#[test]
fn a_log_the_supervisor_reads_is_scanned_and_an_unread_one_fails() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("service.log");
    std::fs::write(&log, "supervisor running").unwrap();
    let (implementer, reviewer) = fakes();
    let runners = runners(&implementer, &reviewer);
    let settings = settings();
    let round = Round::new(&settings, sids(), runners, BTreeMap::new())
        .scanning("supervisor_log", &log)
        .scanning("missing_log", &dir.path().join("missing.log"));
    let evidence = round.run();
    let rows = &evidence["leak_checks"];
    assert_eq!(status_of(rows, "leak.supervisor_log"), ["pass"]);
    assert_eq!(status_of(rows, "leak.missing_log"), ["fail"]);
    let missing = rows.as_array().unwrap().iter();
    let missing = missing.filter(|row| row["key"] == "leak.missing_log");
    let observed: Vec<_> = missing.map(|row| &row["observed"]).collect();
    assert_eq!(observed, [&json!("unread:error:2")], "no path in the row");
}

#[test]
fn a_runner_that_is_not_the_named_account_is_given_no_launch() {
    let (implementer, reviewer) = (Fake::new("S-1-5-80-1", 100), Fake::new("S-1-5-80-9", 200));
    let evidence = round(&settings(), &implementer, &reviewer);
    assert_eq!(implementer.ops(), ["read", "identity", "read"]);
    assert_eq!(reviewer.ops(), ["read", "identity", "read"]);
    let problem = evidence["problems"][0].as_str().unwrap();
    assert!(problem.contains("runs as S-1-5-80-9"), "{problem}");
    assert_eq!(evidence["passed"], false);
}

#[test]
fn a_launch_that_ends_before_it_is_ready_ends_the_round_and_every_launch_is_removed() {
    let (implementer, reviewer) = fakes();
    reviewer.0.borrow_mut().fails = Some("rev-1");
    let evidence = round(&settings(), &implementer, &reviewer);
    let problem = evidence["problems"][0].as_str().unwrap();
    assert!(
        problem.contains("rev-1 exited with code 4 before it wrote ready"),
        "{problem}"
    );
    let stopped = |fake: &Fake| fake.0.borrow().stopped.len();
    assert_eq!((stopped(&implementer), stopped(&reviewer)), (3, 2));
    let cleaned = |fake: &Fake| fake.ops().iter().filter(|op| *op == "cleanup").count();
    assert_eq!((cleaned(&implementer), cleaned(&reviewer)), (3, 2));
    assert!(
        !implementer.ops().contains(&"put_probe_spec".to_owned()),
        "no spec before all are ready"
    );
    assert_eq!(
        status_of(&evidence["driver_checks"], "driver.rev-1.exit"),
        ["fail"]
    );
    assert_eq!(evidence["passed"], false);
}

#[test]
fn a_ready_that_names_another_package_than_the_runner_made_ends_the_round() {
    let (implementer, reviewer) = fakes();
    implementer.0.borrow_mut().lies = true;
    let evidence = round(&settings(), &implementer, &reviewer);
    let problem = evidence["problems"][0].as_str().unwrap();
    assert!(
        problem.contains("impl-1's ready names the package S-1-15-2-101"),
        "{problem}"
    );
    assert!(!implementer.ops().contains(&"put_probe_spec".to_owned()));
    assert_eq!(evidence["passed"], false);
}

#[test]
fn the_evidence_file_is_claimed_once_and_says_the_round_is_unfinished() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("probe-evidence.json");
    assert!(claim_evidence(&path, SCHEMA).unwrap());
    let claimed: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(claimed["unfinished"], true);
    assert!(
        !claim_evidence(&path, SCHEMA).unwrap(),
        "a second claim finds it"
    );
    write_evidence(&path, &json!({"passed": true})).unwrap();
    let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(written, json!({"passed": true}));
    assert!(claim_evidence(&dir.path().join("missing").join("e.json"), SCHEMA).is_err());
}

#[test]
fn a_refused_read_keeps_its_windows_code() {
    let refused = |text: &str| refusal(&anyhow::anyhow!(text.to_owned()));
    assert_eq!(refused("open failed with Windows error 5"), DENIED);
    assert_eq!(refused("open failed with Windows error 52"), "error:52");
    assert_eq!(refused("the pipe\nbroke"), "error:the pipe broke");
}
