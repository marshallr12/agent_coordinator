use super::*;
use crate::service::probe::Canary;
use std::cell::RefCell;
use std::rc::Rc;

/// What one fake runner was asked and holds.
#[derive(Default)]
struct Runner {
    account: String,
    /// Every request's `op`, in order.
    ops: Vec<String>,
    /// Files the runner's account can read, by full path.
    files: BTreeMap<PathBuf, String>,
    /// Each started launch's name and working directory, by launch id.
    launches: BTreeMap<String, (String, PathBuf)>,
    stopped: Vec<String>,
    /// A launch name that never gets ready and exits with code 4.
    fails: Option<&'static str>,
    /// Whether its prepare answers name another package than the launch's.
    lies: bool,
    next_pid: u32,
}

/// A link to a shared fake [`Runner`].
#[derive(Clone)]
struct Fake(Rc<RefCell<Runner>>);

impl Fake {
    fn new(account: &str, first_pid: u32) -> Self {
        let runner = Runner {
            account: account.into(),
            next_pid: first_pid,
            ..Runner::default()
        };
        Self(Rc::new(RefCell::new(runner)))
    }

    fn ops(&self) -> Vec<String> {
        self.0.borrow().ops.clone()
    }
}

impl Runner {
    /// Starts a launch as the fixture would: it writes `ready` at once,
    /// unless it is the one that fails.
    fn start(&mut self, request: &Value) -> Value {
        let id = request["launch"].as_str().unwrap().to_owned();
        let argv: Vec<String> = serde_json::from_value(request["argv"].clone()).unwrap();
        let (name, work) = (argv[2].clone(), PathBuf::from(&argv[4]));
        let pid = self.next_pid;
        self.next_pid += 1;
        if self.fails != Some(name.as_str()) {
            let ready =
                format!("pid={pid}\nsession=0\npackage_sid=S-1-15-2-{pid}\nbroker_pipe=b\n");
            self.files.insert(work.join("ready"), ready);
        }
        self.launches.insert(id, (name, work));
        json!({"ok": true, "pid": pid})
    }

    /// Takes a spec as the fixture would: it reports one row at once.
    fn take_spec(&mut self, request: &Value) -> Value {
        let (name, work) = self.launches[request["launch"].as_str().unwrap()].clone();
        let rows = format!("launch=value:{name}\n");
        self.files.insert(work.join("result.txt"), rows);
        json!({"ok": true})
    }

    /// Reads a file the account holds; any other is refused as missing.
    fn read(&self, request: &Value) -> Value {
        let root = PathBuf::from(request["root"].as_str().unwrap());
        let path = root.join(request["relative"].as_str().unwrap());
        match self.files.get(&path) {
            Some(text) => json!({"ok": true, "hex": hex::encode(text)}),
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
        Ok(match op.as_str() {
            "identity" => json!({"ok": true, "account_sid": runner.account}),
            // The package of the launch the next start makes.
            "prepare" if runner.lies => json!({"ok": true, "package_sid": "S-1-15-2-0"}),
            "prepare" => {
                json!({"ok": true, "package_sid": format!("S-1-15-2-{}", runner.next_pid)})
            }
            "start" => runner.start(request),
            "put_probe_spec" => runner.take_spec(request),
            "read" => runner.read(request),
            "observe" => runner.observe(request),
            "request_stop" => {
                runner
                    .stopped
                    .push(request["launch"].as_str().unwrap().to_owned());
                json!({"ok": true})
            }
            _ => json!({"ok": true}),
        })
    }
}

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

fn sids() -> Sids {
    Sids {
        implementer: "S-1-5-80-1".into(),
        reviewer: "S-1-5-80-2".into(),
    }
}

/// Runs a round of `settings` at the two fakes.
fn round(settings: &ProbeSettings, implementer: &Fake, reviewer: &Fake) -> Value {
    let runners = Runners {
        implementer: implementer.clone(),
        reviewer: reviewer.clone(),
    };
    Round::new(settings, sids(), runners, BTreeMap::new()).run()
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
    let (implementer, reviewer) = (Fake::new("S-1-5-80-1", 100), Fake::new("S-1-5-80-2", 200));
    reviewer
        .0
        .borrow_mut()
        .files
        .insert(PathBuf::from(r"C:\r\cred.txt"), "synthetic".into());
    let evidence = round(&settings(), &implementer, &reviewer);
    let made = |fake: &Fake| fake.ops().iter().filter(|op| *op == "start").count();
    assert_eq!((made(&implementer), made(&reviewer)), (2, 1));
    let every = |fake: &Fake, op: &str| fake.ops().iter().filter(|o| *o == op).count();
    assert_eq!(
        every(&implementer, "cleanup") + every(&reviewer, "cleanup"),
        3
    );
    assert_eq!(every(&implementer, "put_probe_spec"), 2);
    assert_eq!(status_of(&evidence["checks"], "launch"), ["pass"; 3]);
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
    assert_eq!(
        status_of(&evidence["driver_checks"], "driver.rev-1.exit"),
        ["pass"]
    );
    assert_eq!(
        status_of(&evidence["driver_checks"], "driver.impl-2.cleanup"),
        ["pass"]
    );
    assert_eq!(evidence["problems"], json!([]));
    assert_eq!(
        evidence["passed"], false,
        "only one row of each launch was reported"
    );
    let ready = &evidence["launches"][2]["ready"];
    assert_eq!(
        (ready["pid"].as_u64(), &evidence["launches"][2]["role"]),
        (Some(200), &json!("reviewer"))
    );
}

#[test]
fn a_runner_that_is_not_the_named_account_is_given_no_launch() {
    let (implementer, reviewer) = (Fake::new("S-1-5-80-1", 100), Fake::new("S-1-5-80-9", 200));
    let evidence = round(&settings(), &implementer, &reviewer);
    assert_eq!(implementer.ops(), ["identity"]);
    assert_eq!(reviewer.ops(), ["identity"]);
    let problem = evidence["problems"][0].as_str().unwrap();
    assert!(problem.contains("runs as S-1-5-80-9"), "{problem}");
    assert_eq!(evidence["passed"], false);
}

#[test]
fn a_launch_that_ends_before_it_is_ready_ends_the_round_and_every_launch_is_removed() {
    let (implementer, reviewer) = (Fake::new("S-1-5-80-1", 100), Fake::new("S-1-5-80-2", 200));
    reviewer.0.borrow_mut().fails = Some("rev-1");
    let evidence = round(&settings(), &implementer, &reviewer);
    let problem = evidence["problems"][0].as_str().unwrap();
    assert!(
        problem.contains("rev-1 exited with code 4 before it wrote ready"),
        "{problem}"
    );
    let stopped = |fake: &Fake| fake.0.borrow().stopped.len();
    assert_eq!((stopped(&implementer), stopped(&reviewer)), (2, 1));
    let cleaned = |fake: &Fake| fake.ops().iter().filter(|op| *op == "cleanup").count();
    assert_eq!((cleaned(&implementer), cleaned(&reviewer)), (2, 1));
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
    let (implementer, reviewer) = (Fake::new("S-1-5-80-1", 100), Fake::new("S-1-5-80-2", 200));
    implementer.0.borrow_mut().lies = true;
    let evidence = round(&settings(), &implementer, &reviewer);
    let problem = evidence["problems"][0].as_str().unwrap();
    assert!(
        problem.contains("impl-1's ready names the package S-1-15-2-100"),
        "{problem}"
    );
    assert!(!implementer.ops().contains(&"put_probe_spec".to_owned()));
    assert_eq!(evidence["passed"], false);
}

#[test]
fn the_evidence_file_is_claimed_once_and_says_the_round_is_unfinished() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("probe-evidence.json");
    assert!(claim_evidence(&path).unwrap());
    let claimed: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(claimed["unfinished"], true);
    assert!(!claim_evidence(&path).unwrap(), "a second claim finds it");
    write_evidence(&path, &json!({"passed": true})).unwrap();
    let written: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(written, json!({"passed": true}));
    assert!(claim_evidence(&dir.path().join("missing").join("e.json")).is_err());
}

#[test]
fn a_refused_read_keeps_its_windows_code() {
    let refused = |text: &str| refusal(&anyhow::anyhow!(text.to_owned()));
    assert_eq!(refused("open failed with Windows error 5"), DENIED);
    assert_eq!(refused("open failed with Windows error 52"), "error:52");
    assert_eq!(refused("the pipe\nbroke"), "error:the pipe broke");
}
