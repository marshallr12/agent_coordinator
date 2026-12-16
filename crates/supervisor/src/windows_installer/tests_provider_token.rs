//! The provider tokens' part of `install`, `status`, `update` and
//! `uninstall` (phase 8, step 8d) against a host in memory. These run on
//! every platform. The host in memory holds no file's bytes, so what these
//! tests show about a report is that it names no token file; the Windows
//! host's own tests show that copying a secret returns none of its bytes.
use super::access::{
    ADMINISTRATORS, AccessList, Entry, FULL, Kind, MODIFY, READ, READ_EXECUTE, SYSTEM, USERS,
};
use super::control::RunState;
use super::coordinator;
use super::fake::{FakeHost, FakeServices};
use super::install::{Report, install_from, recorded_inputs, status_from};
use super::journal::Journal;
use super::model::{Desired, Inputs, Layout, Overrides, Role, Sids};
use super::observed::{KeySource, PathState};
use super::plan::Action;
use super::provider_token;
use super::release::Release;
use super::uninstall::{UninstallReport, uninstall};
use super::update::{Request, Run, UpdateReport, update};
use crate::service::harness_settings::HarnessSettings;

/// The remote the publication broker is given.
const REMOTE: &str = "https://github.com/example/project.git";
/// The implementer's token file the owner made, in a folder of its own so
/// a report that named it would be found.
const IMPLEMENTER: &str = r"C:\Users\owner\ImplementerTokens\claude-token";
/// The reviewer's token file the owner made, in a folder of its own too.
const REVIEWER: &str = r"C:\Users\owner\ReviewerTokens\claude-token";
/// Where a new build runs from: outside the program directory.
const SOURCE: &str = r"C:\build\agentc-supervisor.exe";

/// The digest of the binary being installed.
fn binary() -> String {
    "a".repeat(64)
}

/// The owner's token file for the runner `role`.
fn source(role: Role) -> &'static str {
    match role {
        Role::ReviewerRunner => REVIEWER,
        _ => IMPLEMENTER,
    }
}

/// What the runner `role`'s role is called in a refusal and in its flag.
fn name(role: Role) -> &'static str {
    match role {
        Role::ReviewerRunner => "reviewer",
        _ => "implementer",
    }
}

/// The change that copies the token of the runner `role`.
fn install_action(role: Role) -> Action {
    match role {
        Role::ReviewerRunner => Action::InstallReviewerProviderToken,
        _ => Action::InstallImplementerProviderToken,
    }
}

/// The other runner.
fn other(role: Role) -> Role {
    match role {
        Role::ReviewerRunner => Role::Runner,
        _ => Role::ReviewerRunner,
    }
}

/// The token files a run gives for each of `roles`.
fn files(roles: &[Role]) -> provider_token::Overrides {
    let given = |role: Role| roles.contains(&role).then(|| source(role).to_owned());
    provider_token::Overrides {
        implementer_source: given(Role::Runner),
        reviewer_source: given(Role::ReviewerRunner),
    }
}

/// A run that gives only the token file of the runner `role`.
fn token_run(role: Role) -> Overrides {
    Overrides {
        provider: files(&[role]),
        ..Overrides::default()
    }
}

/// What a first install with no push App and no coordinator is told, with
/// the token files of `roles`.
fn first_run(roles: &[Role]) -> Overrides {
    Overrides {
        remote: Some(REMOTE.into()),
        provider: files(roles),
        ..Overrides::default()
    }
}

/// Runs `install` on `host` as `overrides` says, and returns its report
/// with the text of the journal it wrote.
fn journaled(host: &mut FakeHost, overrides: &Overrides) -> (Report, String) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("journal.jsonl");
    let journal = &mut Journal::at(&path);
    let report = install_from(host, Layout::default(), overrides, binary(), journal).unwrap();
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    (report, text)
}

/// Runs `install` on `host` as `overrides` says.
fn install(host: &mut FakeHost, overrides: &Overrides) -> Report {
    journaled(host, overrides).0
}

/// A clean machine on which a first run installed a host with the tokens
/// of `roles`.
fn installed(roles: &[Role]) -> FakeHost {
    let mut host = FakeHost::clean();
    let report = install(&mut host, &first_run(roles));
    assert!(report.clean(), "{report:?}");
    host
}

/// The inputs `host`'s manifest records.
fn recorded(host: &FakeHost) -> Inputs {
    recorded_inputs(host, &Layout::default()).unwrap().unwrap()
}

/// What `status` reports of `host`.
fn status(host: &FakeHost) -> Report {
    status_from(host, Layout::default(), binary()).unwrap()
}

/// The actions of the changes a report lists.
fn actions(changes: &[super::plan::Change]) -> Vec<Action> {
    changes.iter().map(|c| c.action.clone()).collect()
}

/// `access` with Users granted read, as a hand-made change would.
fn widened(access: &AccessList) -> AccessList {
    let mut wider = access.clone();
    wider.entries.insert(Entry {
        kind: Kind::Allow,
        sid: USERS.into(),
        mask: READ,
        inheritance: 0,
        inherited: false,
    });
    wider
}

/// The access list of what `host` has at `path`.
fn access_at<'a>(host: &'a mut FakeHost, path: &str) -> &'a mut AccessList {
    match host.paths.get_mut(path) {
        Some(PathState::Directory { access, .. } | PathState::File { access, .. }) => access,
        other => panic!("{path} is {other:?}"),
    }
}

/// Whether a refusal of `report` holds every one of `parts`.
fn refuses(report: &Report, parts: &[&str]) -> bool {
    let holds = |refusal: &String| parts.iter().all(|part| refusal.contains(part));
    report.refusals.iter().any(holds)
}

#[test]
fn each_roles_provider_token_is_installed_from_its_file_and_a_second_run_changes_nothing() {
    let layout = Layout::default();
    for role in Role::RUNNERS {
        let mut host = installed(&[]);
        let report = install(&mut host, &token_run(role));
        assert!(report.clean(), "{report:?}");
        let made = |path| Action::CreateDirectory { path };
        let wanted = [
            made(layout.provider_dir(role)),
            made(layout.mirror()),
            made(layout.harness_launches()),
            Action::WriteManifest,
            install_action(role),
        ];
        assert_eq!(actions(&report.applied), wanted, "{report:?}");
        let token = &host.paths[&layout.provider_token(role)];
        assert!(matches!(token, PathState::File { .. }), "{token:?}");
        assert!(status(&host).clean(), "{:?}", status(&host));
        let before = host.clone();
        let again = install(&mut host, &Overrides::default());
        assert!(again.clean() && again.applied.is_empty(), "{again:?}");
        assert_eq!(host, before);
    }
}

#[test]
fn a_host_may_enroll_one_role_only_and_a_first_install_may_enroll_both() {
    let layout = Layout::default();
    for role in Role::RUNNERS {
        let host = installed(&[role]);
        let inputs = recorded(&host);
        let enrolled = [
            inputs.implementer_provider_token,
            inputs.reviewer_provider_token,
        ];
        assert_eq!(enrolled, [role == Role::Runner, role != Role::Runner]);
        let unasked = other(role);
        for path in [layout.provider_dir(unasked), layout.provider_token(unasked)] {
            assert!(!host.paths.contains_key(&path), "{path}");
        }
        assert!(status(&host).clean(), "{:?}", status(&host));
    }
    let mut both = FakeHost::clean();
    let report = install(&mut both, &first_run(&Role::RUNNERS));
    let done = actions(&report.applied);
    assert!(report.clean(), "{report:?}");
    for role in Role::RUNNERS {
        assert!(done.contains(&install_action(role)), "{done:?}");
    }
    let second = install(
        &mut installed(&[Role::Runner]),
        &token_run(Role::ReviewerRunner),
    );
    assert_eq!(actions(&second.applied).len(), 3, "{second:?}");
}

#[test]
fn a_provider_directory_and_token_grant_their_own_runner_read_and_nobody_else() {
    let layout = Layout::default();
    let inputs = recorded(&installed(&Role::RUNNERS));
    let desired = Desired::new(layout.clone(), inputs, binary(), None).unwrap();
    let sids = Sids::of(&layout);
    let grants = [(SYSTEM, FULL), (ADMINISTRATORS, FULL)];
    for role in Role::RUNNERS {
        let runner = sids.get(role);
        let directory = desired.directory(&layout.provider_dir(role)).unwrap();
        let traverse = (runner, READ_EXECUTE);
        let wanted = AccessList::directory(&[grants[0], grants[1], traverse]);
        assert_eq!(directory.access, wanted);
        assert!(directory.owners.is_empty(), "{directory:?}");
        let file = desired.provider_token(role).unwrap();
        assert_eq!(file.path, layout.provider_token(role));
        let read = (runner, READ);
        assert_eq!(file.access, AccessList::file(&[grants[0], grants[1], read]));
        let others = [
            sids.get(other(role)),
            &*sids.supervisor,
            &*sids.egress,
            &*sids.publication,
            USERS,
        ];
        for list in [&directory.access, &file.access] {
            let named: Vec<&str> = list.entries.iter().map(|e| &*e.sid).collect();
            assert!(named.iter().all(|sid| !others.contains(sid)), "{list:?}");
            assert_eq!(named.len(), 3, "{list:?}");
            assert!(list.protected && list.entries.iter().all(|e| !e.inherited));
        }
    }
}

#[test]
fn a_provider_token_is_where_its_runner_reads_it_below_its_own_state_directory() {
    let layout = Layout::default();
    let implementer = layout.provider_token(Role::Runner);
    let reviewer = layout.provider_token(Role::ReviewerRunner);
    let state = r"C:\ProgramData\agentc";
    assert_eq!(
        implementer,
        format!(r"{state}\runner-implementer\provider\claude-token")
    );
    assert_eq!(
        reviewer,
        format!(r"{state}\runner-reviewer\provider\claude-token")
    );
    let inputs = recorded(&installed(&Role::RUNNERS));
    let desired = Desired::new(layout.clone(), inputs, binary(), None).unwrap();
    let position = |path: String| desired.directories.iter().position(|d| d.path == path);
    for role in Role::RUNNERS {
        let parent = position(layout.role_state(role)).unwrap();
        assert!(parent < position(layout.provider_dir(role)).unwrap());
    }
    let plain = Desired::new(layout.clone(), recorded(&installed(&[])), binary(), None).unwrap();
    for role in Role::RUNNERS {
        assert!(plain.provider_token(role).is_none());
        assert!(plain.directory(&layout.provider_dir(role)).is_none());
    }
    for service in [Role::Egress, Role::Publication, Role::Supervisor] {
        assert!(desired.provider_token(service).is_none(), "{service:?}");
    }
}

#[test]
fn the_mirror_is_the_supervisors_to_write_and_the_runners_to_read() {
    let layout = Layout::default();
    let asked = Overrides {
        harness_directories: true,
        ..first_run(&[])
    };
    let mut host = FakeHost::clean();
    assert!(install(&mut host, &asked).clean());
    let desired = Desired::new(layout.clone(), recorded(&host), binary(), None).unwrap();
    let spec = desired.directory(&layout.mirror()).unwrap();
    let sids = Sids::of(&layout);
    let wanted = AccessList::directory(&[
        (SYSTEM, FULL),
        (ADMINISTRATORS, FULL),
        (&*sids.supervisor, MODIFY),
        (&*sids.runner, READ_EXECUTE),
        (&*sids.reviewer_runner, READ_EXECUTE),
    ]);
    assert_eq!(spec.access, wanted);
    assert!(desired.directory(&layout.harness_launches()).is_some());
    let again = install(&mut host, &Overrides::default());
    assert!(again.clean() && again.applied.is_empty(), "{again:?}");
    assert!(!installed(&[]).paths.contains_key(&layout.mirror()));
}

/// The launch root's whole access list on a host laid out as `layout`.
fn launch_root_access(layout: &Layout) -> AccessList {
    let sids = Sids::of(layout);
    let runners = [&*sids.runner, &*sids.reviewer_runner].map(|sid| (sid, MODIFY));
    let grants = [
        (SYSTEM, FULL),
        (ADMINISTRATORS, FULL),
        runners[0],
        runners[1],
    ];
    let mut wanted = AccessList::directory(&grants);
    wanted.entries.insert(Entry {
        kind: Kind::Allow,
        sid: provider_token::RESTRICTED_PACKAGES.into(),
        mask: provider_token::READ_ATTRIBUTES,
        inheritance: 0,
        inherited: false,
    });
    wanted
}

#[test]
fn a_host_with_a_token_has_a_launch_root_at_the_drive_root_and_one_without_has_none() {
    let layout = Layout::default();
    let root = layout.harness_launches();
    assert_eq!(root, r"C:\agentc-launches");
    let default = HarnessSettings::default().launch_root;
    assert_eq!(default.to_str(), Some(&*root), "the harness's default");
    let enrolments: [&[Role]; 3] = [&[Role::Runner], &[Role::ReviewerRunner], &Role::RUNNERS];
    for roles in enrolments {
        let host = installed(roles);
        let desired = Desired::new(layout.clone(), recorded(&host), binary(), None).unwrap();
        let spec = desired.directory(&root).unwrap();
        assert_eq!(spec.access, launch_root_access(&layout), "{roles:?}");
        assert!(spec.owners.is_empty(), "{spec:?}");
        assert_eq!(desired.directories.last(), Some(spec), "it comes last");
        let made = &host.paths[&root];
        assert!(matches!(made, PathState::Directory { .. }), "{made:?}");
        assert!(status(&host).clean(), "{:?}", status(&host));
    }
    let plain = installed(&[]);
    assert!(!plain.paths.contains_key(&root));
    let desired = Desired::new(layout, recorded(&plain), binary(), None).unwrap();
    assert!(desired.directory(&root).is_none());
}

#[test]
fn the_launch_root_hands_a_contained_process_its_own_attributes_and_nothing_below() {
    let access = launch_root_access(&Layout::default());
    let packages = |e: &&Entry| e.sid == provider_token::RESTRICTED_PACKAGES;
    let granted: Vec<&Entry> = access.entries.iter().filter(packages).collect();
    assert_eq!(granted.len(), 1, "{access:?}");
    assert_eq!((granted[0].mask, granted[0].inheritance), (0x80, 0));
    let sddl = access.sddl().unwrap();
    assert!(sddl.contains("(A;;0x80;;;S-1-15-2-2)"), "{sddl}");
    assert!(!access.entries.iter().any(|e| e.sid == USERS), "{access:?}");
}

#[test]
fn the_launch_root_follows_the_state_trees_drive_and_the_prefix() {
    let layout = Layout {
        state_root: r"D:\hosts\second".into(),
        prefix: "agentc2".into(),
        ..Layout::default()
    };
    assert_eq!(layout.harness_launches(), r"D:\agentc2-launches");
}

#[test]
fn a_launch_root_somebody_else_made_or_a_link_there_is_refused_by_install_and_uninstall() {
    let layout = Layout::default();
    let root = layout.harness_launches();
    let strangers = PathState::Directory {
        owner: "S-1-5-21-1-2-3-1001".into(),
        access: launch_root_access(&layout),
    };
    let cases = [
        (PathState::Link, "is a link or reparse point"),
        (strangers, "is owned by"),
    ];
    for (state, why) in cases {
        let mut host = installed(&[]);
        host.paths.insert(root.clone(), state);
        let before = host.clone();
        let refused = install(&mut host, &token_run(Role::Runner));
        assert!(refuses(&refused, &[&root, why]), "{refused:?}");
        assert!(refused.applied.is_empty(), "{refused:?}");
        let mut services = FakeServices::of(&host, &layout);
        let report = uninstall(&mut host, &mut services, &layout, SOURCE).unwrap();
        let named = |r: &String| r.contains(&root) && r.contains(why);
        assert!(report.refusals.iter().any(named), "{report:?}");
        assert_eq!(host, before, "nothing is removed");
    }
}

/// The names the runner reads its token by are the ones the installer
/// writes it under.
#[cfg(windows)]
#[test]
fn the_installed_names_are_the_ones_the_runner_reads() {
    use crate::host_runtime::windows::provider_credential::{DIRECTORY, FILE, Store};
    assert_eq!(provider_token::DIRECTORY, DIRECTORY);
    assert_eq!(provider_token::FILE, FILE);
    let layout = Layout::default();
    for role in Role::RUNNERS {
        let state = layout.role_state(role);
        let read = Store::below(std::path::Path::new(&state)).file();
        assert_eq!(read.display().to_string(), layout.provider_token(role));
    }
}

#[test]
fn only_a_manifest_with_a_provider_token_names_it_and_an_earlier_manifest_reads_unchanged() {
    let plain = recorded(&installed(&[]));
    assert!(!plain.manifest().unwrap().contains("provider"));
    let earlier = format!(
        r#"{{"remote": "{REMOTE}", "app_id": 0, "installation_id": 0, "start": "demand",
            "stand_in_fixture": [], "push_key": false}}"#
    );
    assert_eq!(Inputs::from_manifest(&earlier).unwrap(), plain);
    let with = recorded(&installed(&[Role::Runner]));
    let text = with.manifest().unwrap();
    let entry = r#""implementer_provider_token": true"#;
    assert!(text.contains(entry), "{text}");
    assert!(!text.contains("reviewer_provider_token"), "{text}");
    assert_eq!(Inputs::from_manifest(&text).unwrap(), with);
    let later = with.clone().with(&Overrides::default());
    assert_eq!(
        later, with,
        "a run without the flag keeps wanting the token"
    );
    let off = Overrides {
        coordinator: coordinator::Overrides {
            off: true,
            ..coordinator::Overrides::default()
        },
        ..Overrides::default()
    };
    assert!(with.with(&off).implementer_provider_token);
}

#[test]
fn a_missing_provider_token_needs_its_file_and_a_widened_one_is_set_back() {
    let layout = Layout::default();
    for role in Role::RUNNERS {
        let mut host = installed(&[role]);
        host.paths.remove(&layout.provider_token(role));
        let missing = format!("no {} provider token is installed", name(role));
        let flag = format!("--{}-provider-token-source", name(role));
        let report = status(&host);
        assert!(refuses(&report, &[&missing, &flag]), "{report:?}");
        let refused = install(&mut host, &Overrides::default());
        assert!(refused.applied.is_empty(), "{refused:?}");
        let repaired = install(&mut host, &token_run(role));
        let done = actions(&repaired.applied);
        assert_eq!(done, [install_action(role)], "{repaired:?}");
        for path in [layout.provider_token(role), layout.provider_dir(role)] {
            let mut host = installed(&[role]);
            let access = access_at(&mut host, &path);
            let wider = widened(access);
            *access = wider;
            let set = Action::SetAccessList { path: path.clone() };
            let pending = actions(&status(&host).pending);
            assert_eq!(pending, std::slice::from_ref(&set), "{path}");
            let report = install(&mut host, &Overrides::default());
            assert_eq!(actions(&report.applied), [set], "{report:?}");
        }
    }
}

#[test]
fn a_link_a_directory_or_a_strangers_file_where_a_token_belongs_is_refused() {
    let layout = Layout::default();
    let sids = Sids::of(&layout);
    for role in Role::RUNNERS {
        let path = layout.provider_token(role);
        let clean = installed(&[role]);
        let access = clean.paths[&layout.provider_dir(role)].clone();
        let PathState::Directory { access, .. } = access else {
            panic!("the provider directory is {access:?}");
        };
        let owner = || sids.get(role).to_owned();
        let directory = PathState::Directory {
            owner: ADMINISTRATORS.into(),
            access: access.clone(),
        };
        let strangers = PathState::File {
            owner: owner(),
            access,
        };
        let cases = [
            (PathState::Link, "is a link or reparse point"),
            (directory, "is not a file"),
            (strangers, "is owned by"),
        ];
        for (state, why) in cases {
            let mut host = clean.clone();
            host.paths.insert(path.clone(), state);
            let before = host.clone();
            let refused = install(&mut host, &token_run(role));
            assert!(refuses(&refused, &[&path, why]), "{refused:?}");
            assert!(refused.applied.is_empty(), "{refused:?}");
            assert_eq!(host, before);
        }
    }
}

#[test]
fn a_provider_directory_its_runner_made_itself_is_refused() {
    let layout = Layout::default();
    let sids = Sids::of(&layout);
    for role in Role::RUNNERS {
        let made = installed(&[role]).paths[&layout.provider_dir(role)].clone();
        let PathState::Directory { access, .. } = made else {
            panic!("the provider directory is {made:?}");
        };
        let mut host = installed(&[]);
        let owner = sids.get(role).to_owned();
        let own = PathState::Directory { owner, access };
        host.paths.insert(layout.provider_dir(role), own);
        let before = host.clone();
        let refused = install(&mut host, &token_run(role));
        let path = layout.provider_dir(role);
        assert!(refuses(&refused, &[&path, "is owned by"]), "{refused:?}");
        assert!(refused.applied.is_empty(), "{refused:?}");
        assert_eq!(host, before);
    }
}

#[test]
fn a_token_file_that_is_a_link_no_file_or_missing_is_refused_and_nothing_is_changed() {
    let reasons = ["is a link", "is not a file", "does not exist"];
    for (role, why) in Role::RUNNERS
        .into_iter()
        .flat_map(|r| reasons.map(|w| (r, w)))
    {
        let mut host = installed(&[]);
        let unusable = KeySource::Unreadable(format!("{} {why}", source(role)));
        host.sources.insert(source(role).into(), unusable);
        let before = host.clone();
        let refused = install(&mut host, &token_run(role));
        let named = format!("the {} provider token file cannot be used", name(role));
        let holds = |r: &String| r.starts_with(&named) && r.ends_with(why);
        assert!(refused.refusals.iter().any(holds), "{refused:?}");
        assert!(refused.applied.is_empty());
        assert_eq!(host, before);
    }
}

#[test]
fn a_run_with_another_token_file_replaces_the_installed_token_and_nothing_else() {
    for role in Role::RUNNERS {
        let mut host = installed(&[role]);
        let another = KeySource::Readable { installed: false };
        host.sources.insert(source(role).into(), another);
        let pending = actions(&status(&host).pending);
        assert!(pending.is_empty(), "status is given no file: {pending:?}");
        let report = install(&mut host, &token_run(role));
        assert!(report.clean(), "{report:?}");
        assert_eq!(actions(&report.applied), [install_action(role)]);
    }
}

#[test]
fn no_report_journal_or_manifest_names_a_token_file() {
    let mut host = installed(&[]);
    let both = Overrides {
        provider: files(&Role::RUNNERS),
        ..Overrides::default()
    };
    let (report, journal) = journaled(&mut host, &both);
    let report = serde_json::to_string(&report).unwrap();
    for text in [&report, &journal] {
        assert!(
            text.contains("install_implementer_provider_token"),
            "{text}"
        );
        assert!(text.contains("install_reviewer_provider_token"), "{text}");
        let detail = "implementer provider token file; its bytes are never shown";
        assert!(text.contains(detail), "{text}");
    }
    let status = serde_json::to_string(&status(&host)).unwrap();
    let manifest = &host.texts[&Layout::default().manifest()];
    for text in [&report, &journal, &status, manifest] {
        assert!(!text.contains("ImplementerTokens"), "{text}");
        assert!(!text.contains("ReviewerTokens"), "{text}");
    }
}

/// Runs `update` to the release `to` on `host`, whose services all run.
fn updated(host: &mut FakeHost, desired: &Desired, to: &Release) -> UpdateReport {
    let mut services = FakeServices::of(host, &desired.layout);
    let running = |state: &mut RunState| *state = RunState::Running;
    services.states.values_mut().for_each(running);
    let request = Request {
        to: to.clone(),
        dirty: false,
        built_from: to.commit.clone(),
        retry: false,
    };
    let mut run = Run {
        host,
        services: &mut services,
        desired,
        source: SOURCE.into(),
    };
    update(&mut run, &request).unwrap()
}

#[test]
fn an_update_refuses_a_missing_provider_token_and_otherwise_leaves_the_token_alone() {
    let layout = Layout::default();
    for role in Role::RUNNERS {
        let mut host = installed(&[role]);
        let to = Release {
            sha256: "b".repeat(64),
            commit: "b".repeat(40),
        };
        host.digests.insert(SOURCE.into(), to.sha256.clone());
        let inputs = recorded(&host);
        let desired = Desired::new(layout.clone(), inputs, to.sha256.clone(), None).unwrap();
        let path = layout.provider_token(role);
        let token = host.paths.remove(&path).unwrap();
        let refused = updated(&mut host, &desired, &to);
        assert_eq!(refused.outcome, "refused", "{refused:?}");
        let missing = format!("no {} provider token is installed", name(role));
        let named = |r: &String| r.contains(&missing);
        assert!(refused.refusals.iter().any(named), "{refused:?}");
        host.paths.insert(path.clone(), token.clone());
        let report = updated(&mut host, &desired, &to);
        assert_eq!(report.outcome, "updated", "{report:?}");
        assert_eq!(host.paths[&path], token);
    }
}

#[test]
fn uninstall_removes_each_provider_token_and_notes_that_it_stays_valid_at_the_provider() {
    let layout = Layout::default();
    let noted = |report: &UninstallReport, role: Role| {
        let note = format!("the {}'s provider token file is removed", name(role));
        let valid = "stays valid at the provider until it is revoked there";
        let holds = |n: &String| n.contains(&note) && n.contains(valid);
        report.notes.iter().any(holds)
    };
    for role in Role::RUNNERS {
        let mut host = installed(&[role]);
        let mut services = FakeServices::of(&host, &layout);
        let report = uninstall(&mut host, &mut services, &layout, SOURCE).unwrap();
        assert!(report.clean(), "{report:?}");
        assert!(!host.paths.contains_key(&layout.provider_token(role)));
        assert!(!host.paths.contains_key(&layout.provider_dir(role)));
        let launches = layout.harness_launches();
        assert!(!host.paths.contains_key(&launches), "{:?}", host.paths);
        assert!(report.removed.contains(&launches), "{report:?}");
        assert!(noted(&report, role), "{report:?}");
        assert!(!noted(&report, other(role)), "the control: {report:?}");
    }
    let mut plain = installed(&[]);
    let mut services = FakeServices::of(&plain, &layout);
    let report = uninstall(&mut plain, &mut services, &layout, SOURCE).unwrap();
    assert!(!report.notes.iter().any(|n| n.contains("provider")));
}
