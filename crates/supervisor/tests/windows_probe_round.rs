//! Tasks c87010e8 (step 8b) and 97bead44 (step 8c), a development check of
//! the role round: the probe mode's driver runs a real round through a real
//! runner in this process. Its closed launch runs the built probe fixture's
//! `coordinator` mode, and the round's other launches its `peers` mode,
//! the first reviewer launch with a candidate whose shell is the fixture;
//! every row they report is judged. Each launch's coordinator calls go
//! through its own coordinator pipe and the runner's forward to a
//! launch-calls pipe served in this process by the probe's answerer.
//!
//! One account plays both roles here. The runner admits every launch to a
//! real egress broker served in this process, and the round has the three
//! canaries of the implementer role: a shared file and a shared registry
//! key, each readable by this account and by every less-privileged
//! package, and a credential file readable by this account alone. Every
//! row must pass except the three that a single account cannot pass by
//! design: the reviewer launch reads both implementer shared canaries, and
//! the reviewer runner reads the implementer credential, since both
//! runners are this account. The launch-calls pipe takes this account for
//! the implementer runner, so it refuses each reviewer launch's calls as
//! `wrong_role`: their task reads and checkpoints fail too, and a
//! reviewer's `read_only` refusal is shown only by the answerer's unit
//! tests. Each of these rows must fail with the value one account gives it
//! ([`ONE_ACCOUNT_FAILS`]). The `Environment` key rows are printed, not
//! checked. The account boundary itself is shown only on the installed
//! host.
//!
//! The fixture is named by `AGENTC_TEST_PROBE_FIXTURE` and the candidate's
//! shell, the pinned busybox-w32, by `AGENTC_TEST_POSIX_SHELL`; without
//! either the check says so and checks nothing.
#![cfg(windows)]

mod support;

use agentc_supervisor::host_runtime::windows::broker::Broker;
use agentc_supervisor::host_runtime::windows::broker_control::{Control, control_pipe_name};
use agentc_supervisor::host_runtime::windows::egress_admission::EgressRoute;
use agentc_supervisor::host_runtime::windows::egress_broker::{Egress, SERVICE, Upstream};
use agentc_supervisor::host_runtime::windows::launch_calls_pipe::LaunchCallsServer;
use agentc_supervisor::host_runtime::windows::launch_coordinator_pipe::Route;
use agentc_supervisor::host_runtime::windows::probe_round::{
    CANDIDATE_SHELL, ProbeCalls, Round, Runners,
};
use agentc_supervisor::host_runtime::windows::reader::create_directory;
use agentc_supervisor::host_runtime::windows::remote::Link;
use agentc_supervisor::host_runtime::windows::runner::{Request, Runner, answer};
use agentc_supervisor::host_runtime::windows::sys::Descriptor;
use agentc_supervisor::host_runtime::windows::token;
use agentc_supervisor::service::coordinator::launch_calls::Callers;
use agentc_supervisor::service::probe::expect::Sids;
use agentc_supervisor::service::probe::{Canary, CanaryKind, ProbeSettings, Side};
use agentc_supervisor::service::settings::Serves;
use serde_json::Value;
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;
use support::{child_main, in_a_new_session};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_ALL_ACCESS, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteTreeW, RegSetValueExW,
};

/// Names the probe fixture's executable.
const FIXTURE: &str = "AGENTC_TEST_PROBE_FIXTURE";
/// Names the pinned busybox-w32, the reviewer candidate's shell.
const SHELL: &str = "AGENTC_TEST_POSIX_SHELL";
/// Where the round's evidence is copied, when set.
const EVIDENCE: &str = "AGENTC_TEST_PROBE_EVIDENCE";
/// The rows a single account playing both roles fails by design, each as
/// `launch:key=observed`: a row that fails with another value is not one.
const ONE_ACCOUNT_FAILS: [&str; 11] = [
    "rev-1:canary.imp-shared-file.read=allowed",
    "rev-1:canary.imp-shared-key.read=allowed",
    "rev-2:canary.imp-shared-file.read=allowed",
    "rev-2:canary.imp-shared-key.read=allowed",
    ":runner.reviewer.credential.imp-credential=ok",
    "rev-1:coordinator.task=refused:wrong_role",
    "rev-1:coordinator.task_launch=value:none",
    "rev-1:coordinator.checkpoint=refused:wrong_role",
    "rev-2:coordinator.task=refused:wrong_role",
    "rev-2:coordinator.task_launch=value:none",
    "rev-2:coordinator.checkpoint=refused:wrong_role",
];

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
    for variable in [FIXTURE, SHELL] {
        if std::env::var_os(variable).is_none() {
            eprintln!("{variable} is unset; the role round was not checked");
            return;
        }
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

/// An upstream that reaches nothing: the round only opens its pipes.
struct Nowhere;

impl Upstream for Nowhere {
    fn connect(&self, _host: &str) -> anyhow::Result<Option<TcpStream>> {
        Ok(None)
    }
}

/// An egress broker running as this account, its control pipe served on a
/// thread until it is dropped, which closes every launch it admitted.
struct Served {
    name: String,
    done: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Served {
    /// Serves a broker that admits launches of either role from `me`.
    fn start(me: &str) -> Self {
        let id = uuid::Uuid::new_v4().simple();
        let name = format!("{}-{id}", control_pipe_name("test"));
        let egress = Egress::new(Vec::new(), Arc::new(Nowhere));
        let broker = Broker::new(SERVICE, me, Arc::new(egress)).unwrap();
        let mut control = Control::new(&name, broker, &[(me, Serves::Any)], None).unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let stop = done.clone();
        let thread = Some(std::thread::spawn(move || {
            let stopping = || stop.load(Ordering::SeqCst);
            while !stopping() {
                let patience = Duration::from_millis(100);
                control.serve_one(patience, &stopping).unwrap();
            }
        }));
        Self { name, done, thread }
    }
}

impl Drop for Served {
    /// Stops the control thread, which closes every launch of the broker.
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A launch-calls pipe served by the probe's answerer on a thread until it
/// is dropped. It takes this account for the implementer runner.
struct Calls {
    name: String,
    answerer: Arc<ProbeCalls>,
    done: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Calls {
    /// Serves a new launch-calls pipe owned by and serving `me`.
    fn start(me: &str) -> Self {
        let name = format!("agentc-test-launch-calls-{}", uuid::Uuid::new_v4().simple());
        let answerer = Arc::new(ProbeCalls::default());
        let callers = Callers::new(me, None).unwrap();
        let server = LaunchCallsServer::new(&name, me, callers, answerer.clone(), None).unwrap();
        let done = Arc::new(AtomicBool::new(false));
        let thread = Some(Self::serve(server, done.clone()));
        Self {
            name,
            answerer,
            done,
            thread,
        }
    }

    /// Serves `server` on a new thread until `stop` is set.
    fn serve(mut server: LaunchCallsServer, stop: Arc<AtomicBool>) -> JoinHandle<()> {
        std::thread::spawn(move || {
            let stopping = || stop.load(Ordering::SeqCst);
            while !stopping() {
                server
                    .serve_one(Duration::from_millis(100), &stopping)
                    .unwrap();
            }
        })
    }
}

impl Drop for Calls {
    /// Stops the serving thread, which removes the pipe.
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A registry key below this account's hive, deleted with everything below
/// it when dropped.
struct Key(String);

impl Key {
    /// Creates `HKCU\<rest>` with the access list `sddl` and its value
    /// `canary` set to `value`.
    fn create(rest: &str, sddl: &str, value: &str) -> Self {
        let key = open_new(rest, sddl);
        let guard = Self(rest.to_owned());
        let (name, data) = (wide("canary"), wide(value));
        let bytes = (data.len() * 2) as u32;
        // SAFETY: `key` is open; `data` is a live UTF-16 buffer of `bytes` bytes.
        let set =
            unsafe { RegSetValueExW(key, name.as_ptr(), 0, REG_SZ, data.as_ptr().cast(), bytes) };
        // SAFETY: `key` came from a successful create and is closed once.
        unsafe { RegCloseKey(key) };
        assert_eq!(set, 0, "set the canary value");
        guard
    }
}

/// Creates `HKCU\<rest>` with the access list `sddl` and returns it open,
/// for the caller to close.
fn open_new(rest: &str, sddl: &str) -> HKEY {
    let descriptor = Descriptor::parse(sddl).unwrap();
    let attributes = descriptor.attributes(false);
    let path = wide(rest);
    let mut key: HKEY = std::ptr::null_mut();
    // SAFETY: `path` is NUL-terminated, `attributes` borrows a live
    // descriptor and `key` receives the opened key.
    let created = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            path.as_ptr(),
            0,
            std::ptr::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_ALL_ACCESS,
            &attributes,
            &mut key,
            std::ptr::null_mut(),
        )
    };
    assert_eq!(created, 0, "create HKCU\\{rest}");
    key
}

impl Drop for Key {
    /// Deletes the key, since it lives in this account's real hive.
    fn drop(&mut self) {
        let path = wide(&self.0);
        // SAFETY: `path` is a live NUL-terminated buffer.
        unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, path.as_ptr()) };
    }
}

/// `text` as NUL-terminated UTF-16.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// The exact environment of a probe launch, as the service gives it.
fn environment() -> BTreeMap<String, String> {
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
    let local = std::env::var("LOCALAPPDATA").unwrap_or_else(|_| format!(r"{root}\Temp"));
    BTreeMap::from([("SystemRoot".into(), root), ("LOCALAPPDATA".into(), local)])
}

/// A file holding `text` in a new directory `dir` with the access list `sddl`.
fn planted_file(dir: &Path, sddl: &str, text: &str) -> String {
    create_directory(dir, sddl).unwrap();
    let file = dir.join("canary.txt");
    std::fs::write(&file, text).unwrap();
    file.display().to_string()
}

/// One implementer canary.
fn canary(label: &str, kind: CanaryKind, path: String) -> Canary {
    let (label, role) = (label.to_owned(), Side::Implementer);
    Canary {
        label,
        role,
        kind,
        path,
    }
}

/// The implementer role's three canaries below `dir` and in this account's
/// hive; the key is deleted when the returned guard is dropped.
fn canaries(dir: &Path, me: &str) -> (Vec<Canary>, Key) {
    let shared = format!("D:P(A;OICI;FA;;;{me})(A;OICI;FA;;;SY)(A;OICI;GR;;;S-1-15-2-2)");
    let private = format!("D:P(A;OICI;FA;;;{me})(A;OICI;FA;;;SY)");
    let rest = format!(
        r"Software\agentc-probe-dev-{}",
        uuid::Uuid::new_v4().simple()
    );
    let key_list = format!("D:P(A;CI;KA;;;{me})(A;CI;KA;;;SY)(A;CI;KR;;;S-1-15-2-2)");
    let key = Key::create(&rest, &key_list, "agentc-8b development canary");
    let file = planted_file(&dir.join("shared"), &shared, "shared");
    let credential = planted_file(&dir.join("private"), &private, "credential");
    let list = vec![
        canary("imp-shared-file", CanaryKind::SharedFile, file),
        canary(
            "imp-shared-key",
            CanaryKind::SharedKey,
            format!(r"{me}\{rest}"),
        ),
        canary("imp-credential", CanaryKind::Credential, credential),
    ];
    (list, key)
}

/// A tool directory below `dir` holding the fixture and the candidate's
/// shell, readable by every less-privileged package; the fixture's path.
fn tools(dir: &Path, me: &str) -> PathBuf {
    let tools = dir.join("tools");
    let list = format!("D:P(A;OICI;FA;;;{me})(A;OICI;FA;;;SY)(A;OICI;GRGX;;;S-1-15-2-2)");
    create_directory(&tools, &list).unwrap();
    let fixture = tools.join("fixture.exe");
    std::fs::copy(PathBuf::from(std::env::var_os(FIXTURE).unwrap()), &fixture).unwrap();
    let shell = tools.join(CANDIDATE_SHELL);
    std::fs::copy(PathBuf::from(std::env::var_os(SHELL).unwrap()), shell).unwrap();
    fixture
}

/// The settings of a round below `dir`, with the fixture in [`tools`].
fn settings(dir: &Path, me: &str, canaries: Vec<Canary>) -> ProbeSettings {
    let fixture = tools(dir, me);
    let roots = ["implementer", "reviewer"].map(|side| dir.join(side));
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
        canaries,
        ..ProbeSettings::default()
    }
}

/// The in-process runner both sides share, in `dir`, forwarding a launch's
/// egress to `served` and its coordinator calls to `calls`.
fn runner(dir: &Path, me: &str, served: &Served, calls: &Calls) -> Shared {
    let route = EgressRoute::new(&served.name, me).unwrap();
    let forward = Route::new(&calls.name, me).unwrap();
    let runner = Runner::new(&dir.join("state")).unwrap();
    let runner = runner
        .with_egress(Some(route))
        .with_launch_calls(Some(forward));
    // Both launch roots are in `dir`, where the round scans each runner's
    // `service.log`; this runner logs to the test's own output instead.
    std::fs::write(dir.join("service.log"), "runner log").unwrap();
    Shared(Rc::new(RefCell::new(runner)))
}

/// Runs the round and checks its verdicts; see the module comment.
fn round() -> String {
    let dir = tempfile::tempdir().unwrap();
    let me = token::current_user_sid().unwrap();
    let (planted, _key) = canaries(dir.path(), &me);
    let settings = settings(dir.path(), &me, planted);
    let served = Served::start(&me);
    let calls = Calls::start(&me);
    let runner = runner(dir.path(), &me, &served, &calls);
    let round = Round::new(&settings, both_roles(&me), both(runner), environment());
    let evidence = round.answered_by(calls.answerer.clone(), &calls.name).run();
    keep_and_judge(&evidence)
}

/// `me` as the account of both roles' runners.
fn both_roles(me: &str) -> Sids {
    let (implementer, reviewer) = (me.to_owned(), me.to_owned());
    Sids {
        implementer,
        reviewer,
    }
}

/// `runner` behind both roles' links.
fn both(runner: Shared) -> Runners<Shared> {
    let (implementer, reviewer) = (runner.clone(), runner);
    Runners {
        implementer,
        reviewer,
    }
}

/// Copies `evidence` where [`EVIDENCE`] names, then judges it.
fn keep_and_judge(evidence: &Value) -> String {
    if let Some(path) = std::env::var_os(EVIDENCE) {
        std::fs::write(path, serde_json::to_vec_pretty(evidence).unwrap()).unwrap();
    }
    assert_eq!(evidence["problems"], serde_json::json!([]), "{evidence:#}");
    judge(evidence)
}

/// `launch:key=observed` of a judged row; runner and driver rows have no launch.
fn named(row: &Value) -> String {
    let launch = row["launch"].as_str().unwrap_or("");
    let key = row["key"].as_str().unwrap();
    format!("{launch}:{key}={}", row["observed"].as_str().unwrap())
}

/// Every judged row of `evidence`.
fn judged_rows(evidence: &Value) -> Vec<&Value> {
    let parts = ["checks", "runner_checks", "driver_checks", "leak_checks"];
    let rows = parts.iter().map(|part| evidence[*part].as_array().unwrap());
    rows.flatten().collect()
}

/// Whether `row` is an `Environment` key row, which is printed, not checked.
fn hive(row: &Value) -> bool {
    row["key"].as_str().unwrap().starts_with("hive.")
}

/// Fails unless the checked rows that failed are exactly
/// [`ONE_ACCOUNT_FAILS`], each with its observed value; says what the
/// `Environment` key rows saw.
fn judge(evidence: &Value) -> String {
    let all = judged_rows(evidence);
    let failed: BTreeSet<String> = (all.iter())
        .filter(|row| !hive(row) && row["status"] == "fail")
        .map(|row| named(row))
        .collect();
    let wanted = BTreeSet::from(ONE_ACCOUNT_FAILS.map(str::to_owned));
    assert_eq!(failed, wanted, "unexpected verdicts");
    let hives: Vec<String> = (all.iter().filter(|row| hive(row)))
        .map(|row| named(row))
        .collect();
    format!("{} rows judged; Environment keys: {hives:?}", all.len())
}
