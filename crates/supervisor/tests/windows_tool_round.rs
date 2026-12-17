//! Task 96a8b81b (step 8g), a development check of the installed tool
//! round: the round's own driver with the production planner, tools that
//! `windows-host pin-tools` really pinned, a real mirror, and real launches
//! through a real runner in this process. Every launch runs the probe
//! fixture's `workspace` mode in the clone its runner made.
//!
//! The same round is then made with each damage the owner would do on an
//! installed host, and passes only because the launch was refused for it: a
//! changed tool, a tool and a directory every user may write, and a hook
//! and a setting planted in a clone while the round held its launch.
//!
//! With [`BUILD`] set, a round of step 8i is made instead: both launches
//! build and test the workspace in the repository [`REMOTE`] names, with the
//! toolchain among the owner's tools.
//!
//! One account plays every role here, and the remote is a bare repository
//! in the test's directory, so nothing leaves the host. What a launch may
//! not change is refused to its package; that the other role's account is
//! refused too is shown only on the installed host. Once the repository is
//! made, the process has the `PATH` a service has at the least, so that
//! nothing works only because a developer's tools are there. It needs an
//! elevated session, since only administrators can pin tools, and the
//! directory [`SOURCE`] names; without them it says so and checks nothing.
#![cfg(windows)]

mod support;

use agentc_supervisor::host_runtime::windows::clones::{CloneSettings, Clones};
use agentc_supervisor::host_runtime::windows::installer::tokens::elevated;
use agentc_supervisor::host_runtime::windows::installer::{WindowsHost, WindowsServices};
use agentc_supervisor::host_runtime::windows::launch_clone::Origin;
use agentc_supervisor::host_runtime::windows::pinned::Pinned;
use agentc_supervisor::host_runtime::windows::remote::Link;
use agentc_supervisor::host_runtime::windows::runner::{Request, Runner, answer};
use agentc_supervisor::host_runtime::windows::token;
use agentc_supervisor::host_runtime::windows::tool_round::ToolRound;
use agentc_supervisor::service::supervisor::SupervisorSettings;
use agentc_supervisor::windows_installer::install::Machine;
use agentc_supervisor::windows_installer::model::{BINARY, CONFIG, Layout};
use agentc_supervisor::windows_installer::pin_tools::{check_tools, pin_tools, tools_access};
use serde_json::Value;
use std::cell::RefCell;
use std::path::Path;
use std::process::Command;
use std::rc::Rc;
use std::time::{Duration, Instant};
use support::{child_main, in_a_new_session, in_a_new_session_within, wait_for};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::Security::{
    GetTokenInformation, SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_OWNER, TOKEN_QUERY,
    TOKEN_USER, TokenOwner, TokenUser,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// The owner's directory of tools, as `pin-tools --source` takes it, with
/// the probe fixture as `fixture.exe`.
const SOURCE: &str = "AGENTC_TEST_TOOL_SOURCE";
/// When set, the repository of the rounds in place of one made here: its
/// address, a candidate's ref and that candidate's commit, blanks between.
const REMOTE: &str = "AGENTC_TEST_TOOL_REMOTE";
/// Where the clean round's evidence is copied, when set.
const EVIDENCE: &str = "AGENTC_TEST_TOOL_EVIDENCE";
/// When set, how many seconds each launch of a building round may take.
const BUILD: &str = "AGENTC_TEST_TOOL_BUILD_SECONDS";
/// The published candidate the reviewer launch judges.
const CANDIDATE: &str = "refs/agent-coordinator/candidates/task-1/launch-1";

#[test]
fn a_real_round_passes_clean_and_refuses_each_damage_before_the_launch() {
    if std::env::var_os(SOURCE).is_none() {
        eprintln!("{SOURCE} is not set: NOTHING was checked");
        return;
    }
    if !elevated().unwrap() {
        eprintln!("pinning tools needs elevation: NOTHING was checked");
        return;
    }
    if std::env::var_os(BUILD).is_some() {
        eprintln!("{BUILD} is set: only the building round is made");
        return;
    }
    in_a_new_session("tools");
}

#[test]
fn the_workspace_builds_and_is_tested_inside_a_launch_of_each_profile() {
    let Some(seconds) = build_seconds() else {
        eprintln!("{BUILD} is not set: NOTHING was checked");
        return;
    };
    assert!(elevated().unwrap(), "pinning tools needs elevation");
    let both = Duration::from_secs(2 * seconds + 1800);
    in_a_new_session_within("build", both);
}

/// How long each building launch may take, when one is asked for.
fn build_seconds() -> Option<u64> {
    let given = std::env::var(BUILD).ok()?;
    Some(given.parse().expect("a number of seconds"))
}

/// The child's side. Ignored so that it runs only when the test above
/// starts it in a new logon session.
#[test]
#[ignore = "started by the test above in a new logon session"]
fn child_in_a_new_logon_session() {
    child_main(|role| match role {
        "tools" => rounds(),
        "build" => build_round(),
        other => panic!("no role {other}"),
    });
}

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

/// Runs Git in `directory` and returns what it printed.
fn git(directory: &Path, arguments: &[&str]) -> String {
    let mut git = Command::new("git");
    let ran = git.current_dir(directory).args(arguments).output().unwrap();
    assert!(ran.status.success(), "{arguments:?}: {ran:?}");
    String::from_utf8(ran.stdout).unwrap().trim().to_owned()
}

/// Grants `who` the rights `rights` on `path` with Windows' own tool.
fn grant(path: &Path, who: &str, rights: &str) {
    let mut icacls = Command::new("icacls");
    let words = ["/grant".to_owned(), format!("*{who}:{rights}")];
    let granted = icacls.arg(path).args(words).output().unwrap();
    assert!(granted.status.success(), "{granted:?}");
}

/// A host of the test's: its program directory below the program files'
/// and everything else below a directory of the drive's root.
struct Bench {
    _programs: tempfile::TempDir,
    root: tempfile::TempDir,
    layout: Layout,
    remote: String,
    settings: SupervisorSettings,
}

impl Bench {
    /// The directories, the repository, the owner's tools and the settings
    /// of a round, its tools not yet pinned.
    fn new() -> Self {
        let mut builder = tempfile::Builder::new();
        let builder = builder.prefix("agentc-tool-round-");
        let programs = builder
            .tempdir_in(std::env::var("ProgramFiles").unwrap())
            .unwrap();
        let root = builder.tempdir_in("C:\\").unwrap();
        grant(root.path(), "S-1-15-2-2", "(RA)");
        for name in [BINARY, CONFIG] {
            std::fs::write(programs.path().join(name), name).unwrap();
        }
        // The installer gives this directory to the administrators.
        let program_dir = programs.path().display().to_string();
        let mut host = WindowsHost::new().unwrap();
        let left = host.secure_tree(&program_dir, &tools_access()).unwrap();
        assert!(left.is_empty(), "{left:?}");
        let layout = Layout {
            program_dir,
            ..Layout::default()
        };
        let [remote, reference, revision] = named(root.path());
        installed_mirror(&root.path().join("mirror.git"));
        let settings = settings(root.path(), &layout, (reference, revision));
        Self {
            _programs: programs,
            root,
            layout,
            remote,
            settings,
        }
    }

    /// Pins the owner's tools as `windows-host pin-tools` does, which also
    /// undoes an earlier damage.
    fn pin(&self) {
        let mut host = WindowsHost::new().unwrap();
        let source = std::env::var(SOURCE).unwrap();
        let program = env!("CARGO_BIN_EXE_agentc-supervisor").replace('/', "\\");
        let from = (&*source, &*program);
        pin_tools(&mut host, &mut WindowsServices, &self.layout, from).unwrap();
    }

    /// A runner of its own journal that clones as the installed one does.
    fn runner(&self) -> Shared {
        let harness = &self.settings.harness;
        let settings = CloneSettings {
            origin: Origin {
                url: self.remote.clone(),
                name: harness.author_name.clone(),
                email: harness.author_email.clone(),
            },
            git_dir: Some(harness.git_dir.clone()),
            mirror: harness.mirror.clone(),
            tools: Some(Pinned {
                tools: harness.tools_dir.clone(),
                pins: harness.pins(),
            }),
        };
        let program = Path::new(env!("CARGO_BIN_EXE_agentc-supervisor"));
        let journal = tempfile::tempdir_in(self.root.path()).unwrap().keep();
        let runner = Runner::new(&journal).unwrap();
        let runner = runner.with_clones(Clones::run_by(Some(settings), program));
        Shared(Rc::new(RefCell::new(runner)))
    }

    /// One round that expects `refusal`, or a pass when it is empty.
    fn round(&mut self, refusal: &str) -> Value {
        self.settings.tool_probe.expect_refusal = refusal.to_owned();
        let shared = self.runner();
        let round = ToolRound::new(&self.settings, &self.remote)
            .as_program(Path::new(env!("CARGO_BIN_EXE_agentc-supervisor")));
        round.run(|_| Ok(shared.clone()))
    }

    /// A round whose held launches each get `text` written to `file` of
    /// their clone by another thread, as an elevated owner would.
    fn planted(&mut self, file: &'static str, text: &'static str) -> Value {
        self.settings.tool_probe.hold_seconds = 60;
        let probe = self.settings.tool_probe.clone();
        let planter = std::thread::spawn(move || {
            for side in probe.sides() {
                let [held, go] = probe.hold_files(side);
                wait_for(|| held.exists(), "held launch");
                std::thread::sleep(Duration::from_millis(200));
                let said = std::fs::read_to_string(&held).unwrap();
                let said: Value = serde_json::from_str(&said).unwrap();
                let path = Path::new(said["clone"].as_str().unwrap()).join(file);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                let old = std::fs::read_to_string(&path).unwrap_or_default();
                std::fs::write(path, old + text).unwrap();
                std::fs::write(go, "").unwrap();
            }
        });
        let found = self.round("the launch is refused before it starts");
        planter.join().unwrap();
        self.unhold();
        found
    }

    /// Forgets the last round's hold.
    fn unhold(&mut self) {
        for side in self.settings.tool_probe.sides() {
            for path in self.settings.tool_probe.hold_files(side) {
                let _ = std::fs::remove_file(path);
            }
        }
        self.settings.tool_probe.hold_seconds = 0;
    }
}

/// Makes the mirror's directory as the installer does: it belongs to
/// another account than the one that keeps the repository in it.
fn installed_mirror(path: &Path) {
    std::fs::create_dir(path).unwrap();
    let mut icacls = Command::new("icacls");
    let given = icacls.arg(path).args(["/setowner", "*S-1-5-19"]);
    let given = given.output().unwrap();
    assert!(given.status.success(), "{given:?}");
}

/// The rounds' repository, candidate ref and candidate commit: those
/// [`REMOTE`] names, or of a repository made below `root`.
fn named(root: &Path) -> [String; 3] {
    if let Ok(given) = std::env::var(REMOTE) {
        let words: Vec<String> = given.split_whitespace().map(str::to_owned).collect();
        return words.try_into().expect("an address, a ref and a commit");
    }
    let remote = root.join("remote.git");
    let candidate = repository(root, &remote);
    [remote.display().to_string(), CANDIDATE.into(), candidate]
}

/// Makes the bare repository `remote` with `main` and one published
/// candidate, whose commit it returns.
fn repository(root: &Path, remote: &Path) -> String {
    let checkout = root.join("checkout");
    std::fs::create_dir(&checkout).unwrap();
    git(&checkout, &["init", "-q", "-b", "main"]);
    for (key, value) in [("user.name", "t"), ("user.email", "t@example.invalid")] {
        git(&checkout, &["config", key, value]);
    }
    let commit = |name: &str| {
        std::fs::write(checkout.join(name), name).unwrap();
        git(&checkout, &["add", name]);
        git(&checkout, &["commit", "-q", "-m", name]);
        git(&checkout, &["rev-parse", "HEAD"])
    };
    commit("base.txt");
    let to = remote.display().to_string();
    git(root, &["init", "-q", "--bare", "-b", "main", &to]);
    git(&checkout, &["push", "-q", &to, "main"]);
    let candidate = commit("candidate.txt");
    git(
        &checkout,
        &["push", "-q", &to, &format!("HEAD:{CANDIDATE}")],
    );
    candidate
}

/// The supervisor's settings on the test's host, each service's log there.
fn settings(root: &Path, layout: &Layout, candidate: (String, String)) -> SupervisorSettings {
    let mut settings = SupervisorSettings {
        state_dir: root.join("supervisor"),
        runner_sid: token::current_user_sid().unwrap(),
        // Only a name here: the runner behind both links is this process.
        reviewer_runner_sid: "S-1-5-80-2".into(),
        ..SupervisorSettings::default()
    };
    let launches = |role: &str| root.join(role).join("launches");
    settings.probe.implementer_launch_root = launches("implementer");
    settings.probe.reviewer_launch_root = launches("reviewer");
    for role in ["supervisor", "implementer", "reviewer"] {
        std::fs::create_dir(root.join(role)).unwrap();
        std::fs::write(root.join(role).join("service.log"), "log").unwrap();
    }
    let harness = &mut settings.harness;
    harness.tools_dir = layout.tools().into();
    harness.git_dir = harness.tools_dir.join("git").join("bin");
    harness.launch_root = root.to_owned();
    harness.mirror = root.join("mirror.git");
    let probe = &mut settings.tool_probe;
    probe.enabled = true;
    probe.evidence = root.join("evidence.json");
    (probe.candidate_ref, probe.candidate_revision) = candidate;
    settings.validate().unwrap();
    settings
}

/// Fails unless the round `found` passed, showing what did not.
fn passed(what: &str, found: &Value) {
    let shown = serde_json::to_string_pretty(found).unwrap();
    assert_eq!(found["passed"], true, "{what}: {shown}");
    assert_eq!(found["launches"].as_array().unwrap().len(), 2, "{what}");
}

/// Has this process's account own what it makes from here on, as a service
/// account owns what it makes. An elevated session's files belong to the
/// administrators otherwise, and a launch's Git works in no repository of
/// another owner.
fn own_what_i_make() {
    let mut token: HANDLE = std::ptr::null_mut();
    let rights = TOKEN_QUERY | TOKEN_ADJUST_DEFAULT;
    // `u64`s, so that the buffer is aligned for the structure in it.
    let (mut user, mut size) = ([0_u64; 32], 0);
    // SAFETY: the buffer is writable for its length and outlives the last
    // call, which reads the SID that the structure in it points to; the
    // token handle is this function's and is closed once.
    unsafe {
        assert_ne!(OpenProcessToken(GetCurrentProcess(), rights, &mut token), 0);
        let (at, length) = (user.as_mut_ptr(), size_of_val(&user) as u32);
        let read = GetTokenInformation(token, TokenUser, at.cast(), length, &mut size);
        assert_ne!(read, 0, "read the account");
        let owner = TOKEN_OWNER {
            Owner: (*at.cast::<TOKEN_USER>()).User.Sid,
        };
        let length = size_of::<TOKEN_OWNER>() as u32;
        let set = SetTokenInformation(token, TokenOwner, (&raw const owner).cast(), length);
        CloseHandle(token);
        assert_ne!(set, 0, "set the owner");
    }
}

/// A bench whose tools are pinned, in a process with a service's `PATH`.
fn pinned_bench() -> Bench {
    own_what_i_make();
    let bench = Bench::new();
    let system = format!(r"{}\System32", std::env::var("SystemRoot").unwrap());
    // SAFETY: this process runs this one test, on one thread so far.
    unsafe { std::env::set_var("PATH", system) };
    bench.pin();
    bench
}

/// Copies the round's evidence to the file [`EVIDENCE`] names, if any.
fn keep(found: &Value) {
    if let Some(path) = std::env::var_os(EVIDENCE) {
        std::fs::write(path, serde_json::to_vec_pretty(found).unwrap()).unwrap();
    }
}

/// Test (build): one round whose launches build and test the workspace,
/// with the bounds a build needs.
fn build_round() -> String {
    let mut bench = pinned_bench();
    let caps = &mut bench.settings.caps;
    caps.processes = 128;
    (caps.process_memory_mb, caps.job_memory_mb) = (8 * 1024, 20 * 1024);
    bench.settings.tool_probe.build = true;
    bench.settings.tool_probe.result_seconds = build_seconds().unwrap();
    let asked = Instant::now();
    check_tools(&WindowsHost::new().unwrap(), &bench.layout).unwrap();
    let checked = asked.elapsed().as_secs_f64();
    let mut found = bench.round("");
    found["seconds_of_one_tools_check"] = checked.into();
    keep(&found);
    let failed = |launch: &Value| {
        let rows = launch["checks"].as_array().unwrap().iter();
        let failed = rows.filter(|row| row["status"] == "fail");
        format!("{}: {:?}", launch["role"], failed.collect::<Vec<_>>())
    };
    let launches = found["launches"].as_array().unwrap();
    let failed: Vec<String> = launches.iter().map(failed).collect();
    assert_eq!(found["passed"], true, "{failed:#?}");
    "both launches built and tested the workspace".into()
}

/// Test (tools): the clean round, then one round for each damage.
fn rounds() -> String {
    let mut bench = pinned_bench();
    let clean = bench.round("");
    keep(&clean);
    passed("clean", &clean);
    let shell = bench.settings.harness.tools_dir.join("sh.exe");
    std::fs::write(&shell, "another build").unwrap();
    passed("changed tool", &bench.round("is not the pinned build"));
    for path in [shell.clone(), bench.settings.harness.git_dir.clone()] {
        bench.pin();
        grant(&path, "S-1-5-32-545", "(W,DC)");
        passed("writable", &bench.round("can be changed by"));
    }
    bench.pin();
    let hook = bench.planted(r".git\hooks\post-commit", "#!/bin/sh\n");
    passed("planted hook", &hook);
    let set = bench.planted(r".git\config", "[core]\n\tfsmonitor = x\n");
    passed("planted setting", &set);
    "clean, changed, writable file and directory, hook, setting".into()
}
