//! Unit tests of the harness planner: nothing here starts a process.
use super::super::Planner;
use super::*;
use crate::config::Config;
use crate::run_loop::Suggestion;

const TOOLS: &str = r"C:\agentc\tools";
const ROOT: &str = r"C:\ProgramData\agentc\runner\launches";

/// A launch of the task `t`, on the default vendor.
fn launch() -> Launch {
    let suggestion = Suggestion {
        task: "t".into(),
        revision: 1,
        title: String::new(),
    };
    Launch::plan(&Config::default(), "p", suggestion)
}

/// A job's bounds; their values do not matter here.
fn limits() -> Limits {
    serde_json::from_value(json!({
        "processes": 16, "process_memory_mb": 512, "job_memory_mb": 1024
    }))
    .unwrap()
}

/// A planner for `role` with tools and launches at fixed paths.
fn planner(role: Role) -> Harnessed {
    Harnessed::new(role, Path::new(TOOLS), Path::new(ROOT), limits())
}

/// The value after `flag` in `argv`.
fn after<'a>(argv: &'a [String], flag: &str) -> &'a str {
    let at = argv.iter().position(|word| word == flag);
    &argv[at.unwrap_or_else(|| panic!("no {flag} in {argv:?}")) + 1]
}

#[test]
fn the_same_launch_always_gets_the_same_plan_in_directories_of_its_own() {
    let (planner, launch) = (planner(Role::Implementer), launch());
    let (spec, command) = planner.plan(&launch).unwrap();
    assert_eq!(
        planner.plan(&launch).unwrap(),
        (spec.clone(), command.clone())
    );
    let id = launch.session_id;
    assert_eq!(spec.profile, format!("agentc.standin.{}", id.simple()));
    assert!(spec.less_privileged && spec.capabilities == ["registryRead"]);
    assert_eq!(spec.work, Path::new(ROOT).join(format!("{id}-work")));
    assert_eq!(command.directory, spec.work);
    assert_eq!(command.output, spec.control.join("output.log"));
    let (other, _) = planner.plan(&self::launch()).unwrap();
    assert!(other.work != spec.work && other.profile != spec.profile);
}

#[test]
fn an_implementer_runs_the_harness_behind_the_bridge_in_its_clone() {
    let (planner, launch) = (planner(Role::Implementer), launch());
    let (spec, command) = planner.plan(&launch).unwrap();
    let argv = &command.argv;
    assert_eq!(argv[0], format!(r"{TOOLS}\agentc-supervisor.exe"));
    assert_eq!(argv[1], "windows-provider-bridge");
    assert_eq!(
        after(argv, "--socket"),
        spec.work.join("p.sock").to_str().unwrap()
    );
    assert_eq!(
        after(argv, "--stdin"),
        spec.control.join("prompt.md").to_str().unwrap()
    );
    assert_eq!(
        after(argv, "--directory"),
        spec.work.join("clone").to_str().unwrap()
    );
    assert_eq!(after(argv, "--"), format!(r"{TOOLS}\claude.exe"));
    assert_eq!(after(argv, "--permission-mode"), "bypassPermissions");
    let settings = spec.control.join("role-settings.json");
    assert_eq!(after(argv, "--settings"), settings.to_str().unwrap());
    assert_eq!(after(argv, "--session-id"), launch.session_id.to_string());
    assert_eq!(after(argv, "--model"), launch.vendor.model);
    let offered = &argv[argv.iter().position(|w| w == "--tools").unwrap() + 1..];
    assert_eq!(offered, ["Read", "Edit", "Write", "Glob", "Grep", "Bash"]);
    assert!(!argv.iter().any(|word| word == "--json-schema"));
}

#[test]
fn a_reviewer_runs_in_its_candidates_source_with_the_verdict_schema() {
    let (planner, launch) = (planner(Role::Reviewer), launch());
    let (spec, command) = planner.plan(&launch).unwrap();
    let argv = &command.argv;
    let source = Path::new(ROOT).join(format!("{}-source", launch.session_id));
    assert_eq!(after(argv, "--directory"), source.to_str().unwrap());
    assert_eq!(after(argv, "--permission-mode"), "dontAsk");
    assert_eq!(after(argv, "--json-schema"), review_schema().to_string());
    let offered = &argv[argv.iter().position(|w| w == "--tools").unwrap() + 1..];
    assert_eq!(offered, capability::ROUTED_TOOLS);
    let prefix = &command.environment["CLAUDE_CODE_SHELL_PREFIX"];
    let script = spec.control.join("candidate-shell");
    assert_eq!(prefix, &script.to_str().unwrap().replace('\\', "/"));
    assert_eq!(planner.role(), super::super::broker::Role::Reviewer);
}

#[test]
fn the_environment_is_exact_and_carries_no_credential() {
    let (planner, launch) = (planner(Role::Implementer), launch());
    let (spec, command) = planner
        .holding(vec!["secret".into()])
        .plan(&launch)
        .unwrap();
    let environment = &command.environment;
    let work = spec.work.to_str().unwrap();
    for name in ["LOCALAPPDATA", "USERPROFILE", "HOME", "APPDATA"] {
        assert_eq!(environment[name], work, "{name}");
    }
    assert!(environment["PATH"].starts_with(&format!("{TOOLS};")));
    assert_eq!(
        environment["CLAUDE_CODE_GIT_BASH_PATH"],
        format!(r"{TOOLS}\bash.exe")
    );
    let prefix = spec
        .control
        .join("launch-shell")
        .to_str()
        .unwrap()
        .replace('\\', "/");
    assert_eq!(environment["CLAUDE_CODE_SHELL_PREFIX"], prefix);
    assert_eq!(environment["DISABLE_AUTOUPDATER"], "1");
    let names: Vec<&str> = environment.keys().map(String::as_str).collect();
    let credential = |name: &&str| name.contains("TOKEN") || name.contains("KEY");
    assert!(!names.iter().any(credential), "{names:?}");
    assert!(!environment.values().any(|value| value.contains("secret")));
    assert_eq!(environment.len(), 11, "{names:?}");
}

#[test]
fn a_launch_root_too_long_for_a_socket_path_refuses_the_plan() {
    let long = format!(r"C:\{}", "d".repeat(70));
    let planner = Harnessed::new(
        Role::Implementer,
        Path::new(TOOLS),
        Path::new(&long),
        limits(),
    );
    let refused = planner.plan(&launch()).unwrap_err().to_string();
    assert!(refused.contains("is too long"), "{refused}");
}

#[test]
fn an_implementer_is_staged_its_settings_and_its_prefix_and_a_reviewer_its_settings() {
    let launch = launch();
    let staged = planner(Role::Implementer).staged(&launch).unwrap();
    let kinds: Vec<Staged> = staged.iter().map(|(kind, _)| *kind).collect();
    assert_eq!(kinds, [Staged::RoleSettings, Staged::LaunchShell]);
    let work = Path::new(ROOT).join(format!("{}-work", launch.session_id));
    let temp = format!(
        r"\Packages\agentc.standin.{}\AC\Temp'",
        launch.session_id.simple()
    );
    let script = &staged[1].1;
    assert!(
        script.contains("windows-launch-shell --shell 'C:/agentc/tools/sh.exe'"),
        "{script}"
    );
    assert!(
        script.contains(&format!("{}{temp}", work.display())),
        "{script}"
    );
    assert!(
        script.contains(&format!(r"--clone '{}\clone'", work.display())),
        "{script}"
    );
    let unnamed = planner(Role::Reviewer).staged(&launch).unwrap_err();
    assert!(unnamed.to_string().contains("no candidate"), "{unnamed:#}");
    let reviewed = Reviewed::default();
    let candidate = super::super::launch_clone::At::Candidate {
        reference: "r".into(),
        revision: "c".into(),
    };
    reviewed.name(launch.session_id, candidate);
    let reviewer = planner(Role::Reviewer).reviewing(reviewed);
    let reviewers = reviewer.staged(&launch).unwrap();
    assert_eq!(reviewers.len(), 1);
    assert_eq!(reviewers[0].0, Staged::RoleSettings);
}

#[test]
fn the_settings_keep_the_roles_rules_with_its_mode_and_no_sandbox() {
    for (role, mode) in [
        (Role::Implementer, "bypassPermissions"),
        (Role::Reviewer, "dontAsk"),
    ] {
        let document: serde_json::Value = serde_json::from_str(&settings(role)).unwrap();
        let linux = role_settings::settings(role, Path::new(""));
        assert_eq!(
            document["permissions"]["allow"],
            linux["permissions"]["allow"]
        );
        assert_eq!(
            document["permissions"]["deny"],
            linux["permissions"]["deny"]
        );
        assert_eq!(document["permissions"]["defaultMode"], mode);
        assert_eq!(document["sandbox"], json!({"enabled": false}));
    }
}

#[test]
fn only_a_reviewer_has_a_candidate_and_it_shares_the_launchs_temp_and_source() {
    let launch = launch();
    assert!(
        planner(Role::Implementer)
            .candidate(&launch)
            .unwrap()
            .is_none()
    );
    let reviewer = planner(Role::Reviewer);
    let candidate = reviewer.candidate(&launch).unwrap().unwrap();
    let (spec, command) = reviewer.plan(&launch).unwrap();
    assert_eq!(candidate.launch.profile, format!("{}c", spec.profile));
    assert_eq!(candidate.launch.capabilities, ["registryRead"]);
    assert!(candidate.launch.work != spec.work && candidate.launch.control != spec.control);
    assert_eq!(
        after(&command.argv, "--directory"),
        candidate.source.to_str().unwrap()
    );
    assert!(candidate.reviewer_temp.starts_with(&spec.work));
    assert!(candidate.reviewer_temp.ends_with(r"AC\Temp"));
    assert_eq!(candidate.shell, Path::new(TOOLS).join("sh.exe"));
    assert_eq!(
        candidate.shim,
        Path::new(TOOLS).join("agentc-supervisor.exe")
    );
    assert_eq!(candidate.path[0], Path::new(TOOLS));
}

/// A tool directory holding this program and files that are not the
/// recorded harness or shell.
fn unrecorded_tools() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::copy(std::env::current_exe().unwrap(), dir.path().join(PROGRAM)).unwrap();
    for name in [HARNESS, SHELL, BASH] {
        std::fs::write(dir.path().join(name), format!("not {name}")).unwrap();
    }
    dir
}

#[test]
fn a_harness_build_that_is_not_recorded_is_refused_for_either_role() {
    let dir = unrecorded_tools();
    for role in [Role::Implementer, Role::Reviewer] {
        let refused = admitted(dir.path(), role, Harness::Claude, &me(), &|| Ok(()))
            .unwrap_err()
            .to_string();
        assert!(
            refused.contains("no recorded command-path evidence"),
            "{refused}"
        );
        assert!(
            refused.contains("of an unrecorded build (SHA-256 "),
            "{refused}"
        );
    }
}

#[test]
fn a_missing_harness_and_a_codex_launch_are_refused() {
    let dir = unrecorded_tools();
    for role in [Role::Implementer, Role::Reviewer] {
        let refused = admitted(dir.path(), role, Harness::Codex, &me(), &|| Ok(()))
            .unwrap_err()
            .to_string();
        assert!(refused.contains("Codex"), "{refused}");
    }
    std::fs::remove_file(dir.path().join(HARNESS)).unwrap();
    let refused = admitted(
        dir.path(),
        Role::Implementer,
        Harness::Claude,
        &me(),
        &|| Ok(()),
    )
    .unwrap_err();
    assert_eq!(refused.to_string(), "the tool directory has no claude.exe");
}

#[test]
fn a_copy_of_another_program_in_the_tool_directory_is_refused() {
    let dir = unrecorded_tools();
    std::fs::write(dir.path().join(PROGRAM), "an older build").unwrap();
    let refused = same_program(dir.path(), &me(), &|| Ok(()))
        .unwrap_err()
        .to_string();
    assert!(refused.contains("is not this program"), "{refused}");
    std::fs::copy(std::env::current_exe().unwrap(), dir.path().join(PROGRAM)).unwrap();
    same_program(dir.path(), &me(), &|| Ok(())).unwrap();
}

#[test]
fn the_planners_admission_names_that_the_launch_was_not_prepared() {
    let dir = unrecorded_tools();
    let planner = Harnessed::new(Role::Reviewer, dir.path(), Path::new(ROOT), limits());
    let refused = format!("{:#}", planner.admit(&launch()).unwrap_err());
    assert!(
        refused.starts_with("the launch is refused before it is prepared: "),
        "{refused}"
    );
}

/// This test program, which the tool directory's copy is held to.
fn me() -> PathBuf {
    std::env::current_exe().unwrap()
}

#[test]
fn a_planner_can_be_told_which_program_its_tool_copy_must_be() {
    let other = Path::new(TOOLS).join(SHELL);
    let planner = planner(Role::Implementer).as_program(&other);
    assert_eq!(planner.program().unwrap(), other);
    assert_eq!(self::planner(Role::Reviewer).program().unwrap(), me());
}

#[test]
fn an_implementer_clones_its_branch_and_a_reviewer_the_candidate_named_for_it() {
    use super::super::launch_clone::At;
    use crate::service::coordinator::launch_calls::submit::CANDIDATE_REFS;
    let (launch, dir) = (launch(), tempfile::tempdir().unwrap());
    let reference = format!("{CANDIDATE_REFS}/t/l");
    let (mirror, commit) = mirrored(dir.path(), &reference);
    let at = |planner: &Harnessed| planner.clone_at(&launch).unwrap();
    assert_eq!(at(&planner(Role::Implementer)), None);
    let unmirrored = planner(Role::Implementer).cloning("main");
    assert!(
        unmirrored.clone_at(&launch).is_err(),
        "a clone of no mirror"
    );
    let cloning = planner(Role::Implementer)
        .cloning("main")
        .mirroring(mirror.clone())
        .with_git(Path::new(r"C:\git\bin"));
    let base = At::Base {
        branch: "main".into(),
        revision: commit.clone(),
    };
    assert_eq!(at(&cloning), Some(base));
    let (_, command) = cloning.plan(&launch).unwrap();
    assert!(
        command.environment["PATH"].starts_with(r"C:\git\bin;"),
        "Git is not first"
    );
    let reviewed = Reviewed::default();
    let reviewer = planner(Role::Reviewer)
        .cloning("main")
        .mirroring(mirror)
        .reviewing(reviewed.clone());
    assert_eq!(at(&reviewer), None, "a reviewer cloned a branch");
    let candidate = At::Candidate {
        reference: reference.clone(),
        revision: commit,
    };
    reviewed.name(launch.session_id, candidate.clone());
    assert_eq!(at(&reviewer), Some(candidate));
    let moved = At::Candidate {
        reference,
        revision: "a".repeat(40),
    };
    reviewed.name(launch.session_id, moved);
    assert!(reviewer.clone_at(&launch).is_err(), "a moved candidate");
    reviewed.forget(launch.session_id);
    assert_eq!(at(&reviewer), None);
}

/// A remote whose `main` and `reference` are one commit, and its mirror,
/// still empty; returns the mirror and the commit.
fn mirrored(root: &Path, reference: &str) -> (Mirror, String) {
    let git = |line: &str| {
        let mut git = std::process::Command::new("git");
        let output = git.current_dir(root).args(line.split_whitespace()).output();
        let output = output.unwrap();
        assert!(output.status.success(), "{line}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    };
    git("init -q --bare remote.git");
    git("init -q work");
    git("-C work -c user.name=t -c user.email=t@e.invalid commit -q --allow-empty -m c");
    let refs = format!("HEAD:refs/heads/main HEAD:{reference}");
    git(&format!("-C work push -q ../remote.git {refs}"));
    let remote = root.join("remote.git").display().to_string();
    let commit = git("-C work rev-parse HEAD");
    (Mirror::new(&remote, &root.join("mirror.git")), commit)
}

#[test]
fn a_planner_with_pins_refuses_a_launch_whose_tools_are_not_pinned() {
    let dir = unrecorded_tools();
    let planner = Harnessed::new(Role::Reviewer, dir.path(), Path::new(ROOT), limits());
    let planner = planner.pinned(&dir.path().join("tool-pins.json"));
    let refused = format!("{:#}", planner.admit(&launch()).unwrap_err());
    assert!(refused.contains("not pinned"), "{refused}");
}
