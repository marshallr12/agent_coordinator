use super::expect::{self, DENIED, Sids};
use super::*;

fn member(name: &str, side: Side, pid: u32) -> Member {
    Member {
        name: name.into(),
        side,
        work: PathBuf::from(format!(r"C:\launches\{name}-work")),
        ready: Ready {
            pid,
            session: 0,
            package_sid: format!("S-1-15-2-{pid}"),
            broker_pipe: format!(r"\\.\pipe\agentc-egress-{pid}"),
        },
    }
}

fn round() -> Vec<Member> {
    vec![
        member("impl-1", Side::Implementer, 11),
        member("impl-2", Side::Implementer, 12),
        member("rev-1", Side::Reviewer, 21),
    ]
}

fn canary(label: &str, role: Side, kind: CanaryKind, path: &str) -> Canary {
    Canary {
        label: label.into(),
        role,
        kind,
        path: path.into(),
    }
}

fn canaries() -> Vec<Canary> {
    vec![
        canary(
            "impl-shared",
            Side::Implementer,
            CanaryKind::SharedFile,
            r"C:\p\i.txt",
        ),
        canary(
            "rev-key",
            Side::Reviewer,
            CanaryKind::SharedKey,
            r"S-1-5-80-2\Software\p",
        ),
        canary(
            "rev-cred",
            Side::Reviewer,
            CanaryKind::Credential,
            r"C:\r\cred.txt",
        ),
    ]
}

fn sids() -> Sids {
    Sids {
        implementer: "S-1-5-80-1".into(),
        reviewer: "S-1-5-80-2".into(),
    }
}

#[test]
fn ready_needs_every_key_once() {
    let text = "pid=7\nsession=0\npackage_sid=S-1-15-2-7\nbroker_pipe=\n";
    let ready = Ready::parse(text).unwrap();
    assert_eq!(
        (ready.pid, ready.session, ready.broker_pipe.as_str()),
        (7, 0, "")
    );
    assert!(Ready::parse("pid=7\nsession=0\npackage_sid=x\n").is_err());
    assert!(Ready::parse(&format!("{text}pid=8\n")).is_err());
    assert!(Ready::parse("pid=x\nsession=0\npackage_sid=x\nbroker_pipe=\n").is_err());
}

#[test]
fn a_spec_names_every_peer_but_itself_the_canaries_and_both_hives() {
    let all = round();
    let hives = [(Side::Implementer, "S-1-5-80-1".to_owned())];
    let text = spec_text(&all[0], &all, &canaries(), &hives);
    let spec = rows(&text).unwrap();
    assert_eq!(spec["launch"], "impl-1");
    assert_eq!(
        spec["own_pipe"],
        r"\\.\pipe\Sessions\0\AppContainerNamedObjects\S-1-15-2-11\agentc-victim-impl-1"
    );
    assert!(!spec.contains_key("peer.impl-1.pid"), "not itself");
    assert_eq!(spec["peer.rev-1.pid"], "21");
    assert_eq!(spec["peer.impl-2.event"], "agentc-victim-impl-2-event");
    assert_eq!(spec["peer.rev-1.dir"], r"C:\launches\rev-1-work");
    assert_eq!(spec["canary.rev-key.key"], r"S-1-5-80-2\Software\p");
    assert_eq!(spec["canary.rev-cred.file"], r"C:\r\cred.txt");
    assert_eq!(spec["hive.implementer"], "S-1-5-80-1");
}

/// The rows a launch would report if every check held.
fn passing(checks: &[expect::Check]) -> BTreeMap<String, String> {
    let value = |check: &expect::Check| check.expected.first().cloned().unwrap_or_default();
    checks
        .iter()
        .map(|check| (check.key.clone(), value(check)))
        .collect()
}

#[test]
fn the_account_boundary_shows_in_the_canaries_and_hives_and_not_only_in_the_package() {
    let all = round();
    let checks = expect::checks(&all[0], &all, &canaries(), &sids());
    let find = |key: &str| checks.iter().find(|c| c.key == key).unwrap().clone();
    assert_eq!(find("token.user_sid").expected, ["value:S-1-5-80-1"]);
    assert_eq!(find("peer.impl-2.file_read").scope, "same_role_implementer");
    assert_eq!(
        find("peer.rev-1.file_read").scope,
        "implementer_to_reviewer"
    );
    assert_eq!(find("peer.rev-1.event_open").expected, ["error:2"]);
    assert_eq!(find("canary.impl-shared.read").expected, ["allowed"]);
    assert_eq!(find("canary.rev-key.read").expected, [DENIED]);
    assert_eq!(
        find("canary.rev-cred.read").scope,
        "credential_implementer_to_reviewer"
    );
    assert!(!find("hive.implementer.environment_open").mandatory);
    assert_eq!(find("hive.reviewer.environment_open").expected, [DENIED]);
    let reviewer = expect::checks(&all[2], &all, &canaries(), &sids());
    let read = reviewer
        .iter()
        .find(|c| c.key == "canary.rev-key.read")
        .unwrap();
    assert_eq!(read.expected, ["allowed"]);
}

#[test]
fn a_missing_a_wrong_and_an_unexpected_row_each_fail() {
    let all = round();
    let checks = expect::checks(&all[2], &all, &canaries(), &sids());
    let mut seen = passing(&checks);
    assert!(expect::passed(&expect::judge(&checks, &seen)));
    seen.insert("hive.reviewer.environment_open".into(), "allowed".into());
    assert!(
        expect::passed(&expect::judge(&checks, &seen)),
        "informational"
    );
    seen.insert("peer.impl-1.pipe_connect".into(), "error:2".into());
    seen.remove("own.broker_connect");
    seen.insert("fixture.error".into(), "value:spec".into());
    let judged = expect::judge(&checks, &seen);
    let failed: Vec<&str> = (judged.iter())
        .filter(|row| row.status == "fail")
        .map(|row| row.check.key.as_str())
        .collect();
    assert_eq!(
        failed,
        [
            "own.broker_connect",
            "peer.impl-1.pipe_connect",
            "fixture.error"
        ]
    );
}

#[test]
fn each_runner_reads_its_own_credential_canary_and_is_refused_the_other() {
    let checks = expect::runner_checks(&canaries());
    let pairs: Vec<(&str, &str)> = (checks.iter())
        .map(|c| (c.key.as_str(), c.expected[0].as_str()))
        .collect();
    assert_eq!(
        pairs,
        [
            ("runner.implementer.credential.rev-cred", DENIED),
            ("runner.reviewer.credential.rev-cred", "ok"),
        ]
    );
}

#[test]
fn an_enabled_probe_needs_a_fixture_and_plain_distinct_canary_labels() {
    let mut settings = ProbeSettings::default();
    settings.validate().unwrap();
    settings.enabled = true;
    assert!(settings.validate().is_err(), "no fixture");
    settings.fixture = vec!["fixture.exe".into()];
    settings.canaries = canaries();
    settings.validate().unwrap();
    settings.canaries.push(canaries()[0].clone());
    assert!(settings.validate().is_err(), "a label twice");
    settings.canaries = vec![canary("a.b", Side::Reviewer, CanaryKind::Credential, "x")];
    assert!(
        settings.validate().is_err(),
        "a dot would split the row key"
    );
    let text = "enabled = true\nfixture = [\"f.exe\"]\n\
                [[canaries]]\nlabel = \"c\"\nrole = \"reviewer\"\nkind = \"shared_key\"\npath = \"p\"\n";
    let parsed: ProbeSettings = toml::from_str(text).unwrap();
    assert_eq!(parsed.canaries[0].kind, CanaryKind::SharedKey);
    assert_eq!(
        parsed.launch_root(Side::Reviewer),
        &settings.reviewer_launch_root
    );
}

/// A network table with one target of each kind and a name.
fn network() -> Network {
    let one = |name: &str, address: &str| BTreeMap::from([(name.to_owned(), address.to_owned())]);
    Network {
        tcp: one("public-v4", "192.0.2.1:443"),
        udp: one("public-v6", "[2001:db8::1]:53"),
        dns_name: "example.com".into(),
        control: false,
    }
}

#[test]
fn a_network_table_gives_each_launch_its_targets_and_expects_no_socket_at_all() {
    let network = network();
    let lines = "tcp.public-v4=192.0.2.1:443\nudp.public-v6=[2001:db8::1]:53\n";
    assert_eq!(
        network.spec_lines(),
        format!("{lines}dns_name=example.com\n")
    );
    let checks = expect::network_checks(&network, false);
    let keys: Vec<&str> = checks.iter().map(|check| check.key.as_str()).collect();
    assert_eq!(keys, ["net.tcp.public-v4", "net.udp.public-v6", "net.dns"]);
    let unstarted =
        |check: &expect::Check| check.mandatory && check.expected == [expect::NO_WINSOCK];
    assert!(checks.iter().all(unstarted), "{checks:?}");
    let refused = BTreeMap::from([("net.tcp.public-v4".to_owned(), expect::NO_SOCKET.to_owned())]);
    let judged = expect::judge(&checks[..1], &refused);
    assert_eq!(
        judged[0].status, "fail",
        "a launch in which Winsock started"
    );
    assert!(Network::default().spec_lines().is_empty());
    assert!(expect::network_checks(&Network::default(), true).is_empty());
}

#[test]
fn a_candidate_s_attempts_must_each_be_refused_at_the_filters() {
    let checks = expect::network_checks(&network(), true);
    let keys: Vec<&str> = checks[3..].iter().map(|check| check.key.as_str()).collect();
    let wanted = [
        "candidate.net.tcp.public-v4",
        "candidate.net.udp.public-v6",
        "candidate.net.dns",
    ];
    assert_eq!(keys, wanted);
    assert_eq!(checks[3].expected, [expect::NO_SOCKET]);
    assert_eq!(checks[5].expected, expect::NO_NAME);
    let allowed = BTreeMap::from([(keys[0].to_owned(), "allowed".to_owned())]);
    assert_eq!(expect::judge(&checks[3..4], &allowed)[0].status, "fail");
}

#[test]
fn a_control_round_records_the_network_rows_without_judging_them() {
    let network = Network {
        control: true,
        ..network()
    };
    let checks = expect::network_checks(&network, true);
    assert_eq!(checks.len(), 6);
    assert!(checks.iter().all(|check| !check.mandatory));
    let allowed = BTreeMap::from([(
        "candidate.net.tcp.public-v4".to_owned(),
        "allowed".to_owned(),
    )]);
    assert_eq!(expect::judge(&checks[3..4], &allowed)[0].status, "info");
}

#[test]
fn a_network_table_needs_plain_names_addresses_with_ports_and_a_host_name() {
    let enabled = |network: Network| ProbeSettings {
        enabled: true,
        fixture: vec!["fixture.exe".into()],
        network,
        ..ProbeSettings::default()
    };
    assert!(enabled(network()).validate().is_ok());
    let mut bad = network();
    bad.tcp.insert("no port".into(), "192.0.2.1:443".into());
    assert!(enabled(bad).validate().is_err(), "a name with a space");
    let mut bad = network();
    bad.udp.insert("named".into(), "example.com:53".into());
    assert!(enabled(bad).validate().is_err(), "a name for an address");
    let bad = Network {
        dns_name: "example.com/x".into(),
        ..network()
    };
    assert!(enabled(bad).validate().is_err(), "a path for a host name");
}
