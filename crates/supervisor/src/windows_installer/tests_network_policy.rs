//! The launch network policy in the installer (step 8e): install adds it
//! before any service, status reports it missing or damaged, install puts
//! it back, a second install changes nothing, and uninstall removes it.
use super::control::Services;
use super::fake::{FakeHost, FakeServices};
use super::install::{install, status};
use super::journal::Journal;
use super::model::{Desired, Inputs, Layout, Role, Sids};
use super::network_policy::{Keys, State};
use super::plan::Action;
use super::uninstall::uninstall;

/// The running binary of an uninstall, outside the program directory.
const SOURCE: &str = r"C:\build\agentc-supervisor.exe";

/// The desired state of a host laid out as `layout`, with a remote only.
fn desired_at(layout: Layout) -> Desired {
    let inputs = Inputs {
        remote: "https://github.com/example/project.git".into(),
        ..Inputs::default()
    };
    Desired::new(layout, inputs, "a".repeat(64), None).unwrap()
}

/// The desired state of a default host.
fn desired() -> Desired {
    desired_at(Layout::default())
}

/// Installs `desired` on `host` and returns the actions the run applied.
fn install_on(host: &mut FakeHost, desired: &Desired) -> anyhow::Result<Vec<Action>> {
    let dir = tempfile::tempdir().unwrap();
    let mut journal = Journal::at(dir.path().join("journal.jsonl"));
    let report = install(host, desired, &mut journal)?;
    assert!(report.clean(), "{report:?}");
    Ok(report.applied.into_iter().map(|c| c.action).collect())
}

#[test]
fn the_policy_names_both_runner_accounts_under_the_keys_of_the_hosts_prefix() {
    let desired = desired();
    let sids = Sids::of(&desired.layout);
    let policy = &desired.network_policy;
    assert_eq!(policy.accounts, [sids.runner, sids.reviewer_runner]);
    assert_eq!(policy.keys, Keys::of("agentc"));
    assert_eq!(
        policy.package, None,
        "the installed policy is never narrowed"
    );
    let beside = Layout {
        prefix: "agentc-t0123456789".into(),
        ..Layout::default()
    };
    let other = desired_at(beside).network_policy;
    assert_ne!(other.keys, policy.keys, "a test host has its own policy");
    assert_ne!(other.accounts, policy.accounts);
}

#[test]
fn each_runner_is_told_to_ask_for_exactly_the_policy_the_installer_installs() {
    let desired = desired();
    for runner in [&desired.settings.runner, &desired.settings.reviewer_runner] {
        let asked = runner.launch_policy().unwrap();
        assert_eq!(asked.as_ref(), Some(&desired.network_policy));
    }
}

#[test]
fn install_adds_the_policy_once_and_a_second_install_changes_nothing() {
    let (mut host, desired) = (FakeHost::clean(), desired());
    assert_eq!(host.network_policy, State::Absent);
    let applied = install_on(&mut host, &desired).unwrap();
    let added = |a: &&Action| **a == Action::ApplyNetworkPolicy;
    assert_eq!(applied.iter().filter(added).count(), 1);
    assert_eq!(host.network_policy, State::Present);
    assert_eq!(install_on(&mut host, &desired).unwrap(), []);
}

#[test]
fn an_install_that_fails_at_the_policy_has_registered_no_service() {
    let (mut host, desired) = (FakeHost::clean(), desired());
    let planned = install_on(&mut host.clone(), &desired).unwrap();
    let at = planned
        .iter()
        .position(|a| *a == Action::ApplyNetworkPolicy);
    host.fail_at = at;
    assert!(install_on(&mut host, &desired).is_err());
    assert!(host.services.is_empty(), "{:?}", host.services);
    assert_eq!(host.network_policy, State::Absent);
    let rest = install_on(&mut host, &desired).unwrap();
    assert_eq!(rest[0], Action::ApplyNetworkPolicy, "{rest:?}");
}

#[test]
fn status_reports_a_missing_or_damaged_policy_and_install_repairs_only_it() {
    let (mut host, desired) = (FakeHost::clean(), desired());
    install_on(&mut host, &desired).unwrap();
    let fault = "no connect v6 filter".to_owned();
    for (broken, said) in [
        (State::Absent, "holds none of it"),
        (State::Damaged(vec![fault.clone()]), fault.as_str()),
    ] {
        host.network_policy = broken.clone();
        let report = status(&host, &desired).unwrap();
        assert!(!report.clean() && report.pending.len() == 1, "{report:?}");
        assert_eq!(report.pending[0].action, Action::ApplyNetworkPolicy);
        assert!(report.pending[0].detail.contains(said), "{report:?}");
        assert_eq!(host.network_policy, broken, "status changes nothing");
        let repaired = install_on(&mut host, &desired).unwrap();
        assert_eq!(repaired, [Action::ApplyNetworkPolicy]);
        assert!(status(&host, &desired).unwrap().clean());
    }
}

#[test]
fn uninstall_removes_the_policy_after_the_services_and_only_once() {
    let (mut host, desired) = (FakeHost::clean(), desired());
    install_on(&mut host, &desired).unwrap();
    let mut services = FakeServices::of(&host, &desired.layout);
    let runner = desired.layout.service(Role::Runner);
    services.start(&runner).unwrap();
    let report = uninstall(&mut host, &mut services, &desired.layout, SOURCE).unwrap();
    assert_eq!(host.network_policy, State::Absent);
    let place = |what: &str| report.removed.iter().position(|r| r == what);
    let (policy, service) = (
        place("the launch network policy"),
        place(&format!("service {runner}")),
    );
    assert!(policy.is_some() && service < policy, "{report:?}");
    let again = uninstall(&mut host, &mut services, &desired.layout, SOURCE).unwrap();
    assert!(again.clean() && again.removed.is_empty(), "{again:?}");
}

#[test]
fn uninstall_removes_a_policy_left_by_a_host_whose_trees_are_already_gone() {
    let (mut host, layout) = (FakeHost::clean(), Layout::default());
    host.network_policy = State::Damaged(vec!["no provider".into()]);
    let mut services = FakeServices::of(&host, &layout);
    let report = uninstall(&mut host, &mut services, &layout, SOURCE).unwrap();
    assert_eq!(report.removed, ["the launch network policy"]);
    assert_eq!(host.network_policy, State::Absent);
}
