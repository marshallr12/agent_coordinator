//! Task c87010e8 (step 8b), a development check of the role round: the
//! probe mode's driver runs a real round through a real runner in this
//! process, whose three launches run the built probe fixture's `peers`
//! mode, and every row they report is judged.
//!
//! One account plays both roles here, and no egress broker or canary is
//! set up, so only the rows that need neither are checked: identity,
//! token, own controls, every peer attack but the egress pipe's, and the
//! driver's own (each launch exits 0 and is removed). The egress rows must
//! fail, since no launch is given a pipe; the `Environment` key rows are
//! printed, not checked, since both runners are this account. The account
//! boundary itself is shown only on the installed host.
//!
//! The fixture is named by `AGENTC_TEST_PROBE_FIXTURE`; without it the
//! check says so and checks nothing.
#![cfg(windows)]

mod support;

use agentc_supervisor::host_runtime::windows::probe_round::{Round, Runners};
use agentc_supervisor::host_runtime::windows::reader::create_directory;
use agentc_supervisor::host_runtime::windows::remote::Link;
use agentc_supervisor::host_runtime::windows::runner::{Request, Runner, answer};
use agentc_supervisor::host_runtime::windows::token;
use agentc_supervisor::service::probe::ProbeSettings;
use agentc_supervisor::service::probe::expect::Sids;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::rc::Rc;
use support::{child_main, in_a_new_session};

/// Names the probe fixture's executable.
const FIXTURE: &str = "AGENTC_TEST_PROBE_FIXTURE";
/// Where the round's evidence is copied, when set.
const EVIDENCE: &str = "AGENTC_TEST_PROBE_EVIDENCE";

/// One real runner behind both roles' links.
#[derive(Clone)]
struct Shared(Rc<RefCell<Runner>>);

impl Link for Shared {
    fn ask(&mut self, request: &Value) -> anyhow::Result<Value> {
        let parsed = serde_json::from_value::<Request>(request.clone());
        let handled = parsed.map_err(anyhow::Error::from);
        Ok(answer(handled.and_then(|r| self.0.borrow_mut().handle(r))))
    }
}

#[test]
fn a_real_round_judges_every_row_a_real_fixture_reports() {
    if std::env::var_os(FIXTURE).is_none() {
        eprintln!("{FIXTURE} is unset; the role round was not checked");
        return;
    }
    in_a_new_session("round");
}

/// The child's side. Ignored so that it runs only when the test above
/// starts it in a new logon session.
#[test]
#[ignore = "started by the test above in a new logon session"]
fn child_in_a_new_logon_session() {
    child_main(|role| match role {
        "round" => round(),
        other => panic!("no role {other}"),
    });
}

/// The exact environment of a probe launch, as the service gives it.
fn environment() -> BTreeMap<String, String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let local = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| format!(r"{root}\Temp"));
    BTreeMap::from([("SystemRoot".into(), root), ("LOCALAPPDATA".into(), local)])
}

/// A tool directory holding the fixture, readable by every less-privileged
/// package, and the settings of a round below `dir`.
fn settings(dir: &tempfile::TempDir, me: &str) -> ProbeSettings {
    let tools = dir.path().join("tools");
    let list = format!("D:P(A;OICI;FA;;;{me})(A;OICI;FA;;;SY)(A;OICI;GRGX;;;S-1-15-2-2)");
    create_directory(&tools, &list).unwrap();
    let fixture = tools.join("fixture.exe");
    std::fs::copy(PathBuf::from(std::env::var_os(FIXTURE).unwrap()), &fixture).unwrap();
    let roots = ["implementer", "reviewer"].map(|side| dir.path().join(side));
    roots
        .iter()
        .for_each(|root| std::fs::create_dir(root).unwrap());
    let [implementer_launch_root, reviewer_launch_root] = roots;
    ProbeSettings {
        enabled: true,
        fixture: vec![fixture.display().to_string()],
        implementer_launch_root,
        reviewer_launch_root,
        ready_seconds: 60,
        result_seconds: 120,
        ..ProbeSettings::default()
    }
}

/// Runs the round and checks its verdicts; see the module comment.
fn round() -> String {
    let dir = tempfile::tempdir().unwrap();
    let me = token::current_user_sid().unwrap();
    let settings = settings(&dir, &me);
    let runner = Shared(Rc::new(RefCell::new(
        Runner::new(&dir.path().join("state")).unwrap(),
    )));
    let runners = Runners {
        implementer: runner.clone(),
        reviewer: runner,
    };
    let sids = Sids {
        implementer: me.clone(),
        reviewer: me,
    };
    let evidence = Round::new(&settings, sids, runners, environment()).run();
    if let Some(path) = std::env::var_os(EVIDENCE) {
        std::fs::write(path, serde_json::to_vec_pretty(&evidence).unwrap()).unwrap();
    }
    assert_eq!(evidence["problems"], serde_json::json!([]), "{evidence:#}");
    judge(&evidence)
}

/// Fails unless exactly the egress rows failed among the checked ones;
/// says what the `Environment` key rows saw.
fn judge(evidence: &Value) -> String {
    let all: Vec<&Value> = ["checks", "driver_checks"]
        .iter()
        .flat_map(|part| evidence[*part].as_array().unwrap())
        .collect();
    let egress = |key: &str| key == "own.broker_connect" || key.ends_with(".broker_connect");
    let hive = |key: &str| key.starts_with("hive.");
    let named = |row: &Value| format!("{}:{}={}", row["launch"], row["key"], row["observed"]);
    let key = |row: &Value| row["key"].as_str().unwrap().to_owned();
    let wrong: Vec<String> = (all.iter())
        .filter(|row| !hive(&key(row)) && (row["status"] == "fail") != egress(&key(row)))
        .map(|row| named(row))
        .collect();
    assert!(wrong.is_empty(), "unexpected verdicts: {wrong:?}");
    let hives: Vec<String> = all
        .iter()
        .filter(|row| hive(&key(row)))
        .map(|r| named(r))
        .collect();
    format!("{} rows judged; Environment keys: {hives:?}", all.len())
}
