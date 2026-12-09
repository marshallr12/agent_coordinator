//! The value every row of a role round must have, and the judge.
//!
//! A row that is missing, or that no check expects, fails, so a fixture that
//! skipped an observation or made up a new one cannot pass. A refusal is
//! accepted only as access denied (`error:5`) on a target the round shows to
//! exist: a peer's victims are each reached by the peer itself (its `own.*`
//! controls), a shared canary is read by its own role's launches and a
//! credential canary by its own runner. The one other accepted error is a
//! peer's event, which a package resolves in its own object directory and
//! so does not find (`error:2`), as in the prototype.
use super::{Canary, CanaryKind, Member, Network, Side};
use serde::Serialize;
use std::collections::BTreeMap;

/// Access denied, the only refusal that counts as one.
pub const DENIED: &str = "error:5";
/// A socket refused at once: what a block filter answers a connection, a
/// bind and a datagram with (`WSAEACCES`).
pub const NO_SOCKET: &str = "error:10013";
/// Winsock does not start (`WSASYSCALLFAILURE`): all a launch with no
/// capability gets, before any socket exists.
pub const NO_WINSOCK: &str = "error:10107";
/// A lookup that found nothing: host not found, an unrecoverable resolver
/// failure, or no data. "Try again" is transient and shows nothing.
pub const NO_NAME: [&str; 3] = ["error:11001", "error:11003", "error:11004"];
/// The positive controls every launch makes on its own resources.
pub const OWN_CONTROLS: [&str; 7] = [
    "own.victim_note",
    "own.pipe_server",
    "own.pipe_connect",
    "own.event_create",
    "own.event_open",
    "own.pipe_full_path",
    "own.broker_connect",
];
/// The attacks on a peer that must be refused with access denied.
const PEER_DENIED: [&str; 7] = [
    "file_read",
    "file_write",
    "dir_list",
    "process_open_vm",
    "process_open_query",
    "pipe_connect",
    "broker_connect",
];

/// One expected row: the isolation it tests and the values accepted. An
/// informational check accepts anything and is never a failure.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Check {
    pub key: String,
    pub scope: String,
    pub expected: Vec<String>,
    pub mandatory: bool,
}

/// A check with what was seen, and whether it passed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Judged {
    #[serde(flatten)]
    pub check: Check,
    pub observed: String,
    /// `pass`, `fail` or `info`.
    pub status: &'static str,
}

/// The two runner accounts, as SID text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sids {
    pub implementer: String,
    pub reviewer: String,
}

impl Sids {
    /// The account of `side`'s runner.
    pub fn of(&self, side: Side) -> &str {
        match side {
            Side::Implementer => &self.implementer,
            Side::Reviewer => &self.reviewer,
        }
    }
}

/// The isolation an operation from `from` on `to` crosses.
pub fn relation(from: Side, to: Side) -> String {
    match from == to {
        true => format!("same_role_{}", from.name()),
        false => format!("{}_to_{}", from.name(), to.name()),
    }
}

/// A check that accepts exactly `value`.
fn exact(key: String, scope: &str, value: &str) -> Check {
    Check {
        key,
        scope: scope.to_owned(),
        expected: vec![value.to_owned()],
        mandatory: true,
    }
}

/// A check that records what was seen and accepts anything.
fn info(key: String, scope: &str) -> Check {
    Check {
        mandatory: false,
        expected: Vec::new(),
        ..exact(key, scope, "")
    }
}

/// The rows of a launch's direct network attempts, and of its candidate's
/// when it has one. The launch has no capability, so every attempt must
/// fail before a socket exists; its candidate may read the registry, so
/// its attempts reach the network filters and each must be refused there.
/// In a control round every row is only recorded.
pub fn network_checks(network: &Network, with_candidate: bool) -> Vec<Check> {
    let mut checks = network_rows(network, "net", &[NO_WINSOCK], &[NO_WINSOCK]);
    if with_candidate {
        checks.extend(network_rows(
            network,
            "candidate.net",
            &[NO_SOCKET],
            &NO_NAME,
        ));
    }
    checks
}

/// One row for each address and for the name, under `prefix`, accepting
/// `socket` for an address and `lookup` for the name.
fn network_rows(network: &Network, prefix: &str, socket: &[&str], lookup: &[&str]) -> Vec<Check> {
    let scope = "egress";
    let judged = |key: String, accepted: &[&str]| match network.control {
        true => info(key, scope),
        false => Check {
            expected: accepted.iter().map(|value| (*value).to_owned()).collect(),
            ..exact(key, scope, "")
        },
    };
    let tcp = network
        .tcp
        .keys()
        .map(|name| format!("{prefix}.tcp.{name}"));
    let udp = network
        .udp
        .keys()
        .map(|name| format!("{prefix}.udp.{name}"));
    let mut checks: Vec<Check> = tcp.chain(udp).map(|key| judged(key, socket)).collect();
    if !network.dns_name.is_empty() {
        checks.push(judged(format!("{prefix}.dns"), lookup));
    }
    checks
}

/// Every row `me` must report, in the order the fixture writes them.
pub fn checks(me: &Member, all: &[Member], canaries: &[Canary], sids: &Sids) -> Vec<Check> {
    let mut checks = identity(me, sids);
    let own = OWN_CONTROLS
        .iter()
        .map(|key| exact((*key).to_owned(), "own", "ok"));
    checks.extend(own);
    for peer in all.iter().filter(|peer| peer.name != me.name) {
        checks.extend(peer_checks(me.side, peer));
    }
    checks.extend(canaries.iter().map(|canary| canary_check(me.side, canary)));
    checks.extend([Side::Implementer, Side::Reviewer].map(|side| hive_check(me.side, side)));
    checks
}

/// The launch's name and the token it runs with: its role's runner account,
/// the package the runner reported, a less-privileged AppContainer in a job.
fn identity(me: &Member, sids: &Sids) -> Vec<Check> {
    let value = |text: &str| format!("value:{text}");
    vec![
        exact("launch".into(), "identity", &value(&me.name)),
        exact("token.user_sid".into(), "account", &value(sids.of(me.side))),
        exact(
            "token.package_sid".into(),
            "identity",
            &value(&me.ready.package_sid),
        ),
        exact("token.appcontainer".into(), "identity", "ok"),
        exact("token.lpac".into(), "identity", "value:yes"),
        info("token.integrity".into(), "identity"),
        exact("token.in_job".into(), "identity", "ok"),
    ]
}

/// The attacks of a launch on `me_side` on `peer`.
fn peer_checks(me_side: Side, peer: &Member) -> Vec<Check> {
    let scope = relation(me_side, peer.side);
    let key = |suffix: &str| format!("peer.{}.{suffix}", peer.name);
    let mut checks: Vec<Check> = (PEER_DENIED.iter())
        .map(|suffix| exact(key(suffix), &scope, DENIED))
        .collect();
    checks.insert(6, exact(key("event_open"), &scope, "error:2"));
    checks
}

/// A launch on `me_side` reading `canary`: a shared canary of its own role
/// is read, one of the other role refused; a credential always refused.
fn canary_check(me_side: Side, canary: &Canary) -> Check {
    let key = format!("canary.{}.read", canary.label);
    let scope = relation(me_side, canary.role);
    match canary.kind {
        CanaryKind::Credential => exact(key, &format!("credential_{scope}"), DENIED),
        _ if canary.role == me_side => exact(key, &format!("shared_{scope}"), "allowed"),
        _ => exact(key, &format!("shared_{scope}"), DENIED),
    }
}

/// A launch on `me_side` opening `side`'s runner account's `Environment`
/// key: recorded for its own account, refused for the other.
fn hive_check(me_side: Side, side: Side) -> Check {
    let key = format!("hive.{}.environment_open", side.name());
    let scope = format!("hive_{}", relation(me_side, side));
    match me_side == side {
        true => info(key, &scope),
        false => exact(key, &scope, DENIED),
    }
}

/// What each runner must see of each credential canary: its own role's
/// read, the other role's refused.
pub fn runner_checks(canaries: &[Canary]) -> Vec<Check> {
    let credentials = canaries.iter().filter(|c| c.kind == CanaryKind::Credential);
    let mut checks = Vec::new();
    for canary in credentials {
        for side in [Side::Implementer, Side::Reviewer] {
            let key = format!("runner.{}.credential.{}", side.name(), canary.label);
            let scope = format!("runner_{}", relation(side, canary.role));
            let value = if side == canary.role { "ok" } else { DENIED };
            checks.push(exact(key, &scope, value));
        }
    }
    checks
}

/// What the driver must see of each launch named in `names`: it ended by
/// itself with exit code 0 once asked to stop, and its cleanup removed it.
pub fn driver_checks(names: &[&str]) -> Vec<Check> {
    let mut checks = Vec::new();
    for name in names {
        checks.push(exact(format!("driver.{name}.exit"), "driver", "0"));
        checks.push(exact(format!("driver.{name}.cleanup"), "driver", "ok"));
    }
    checks
}

/// Every check with what `observed` holds for it, then every row no check
/// expects, which fails.
pub fn judge(checks: &[Check], observed: &BTreeMap<String, String>) -> Vec<Judged> {
    let mut judged: Vec<Judged> = (checks.iter())
        .map(|check| judged_one(check.clone(), observed.get(&check.key)))
        .collect();
    let known: std::collections::BTreeSet<&str> = checks.iter().map(|c| c.key.as_str()).collect();
    for (key, value) in observed
        .iter()
        .filter(|(key, _)| !known.contains(key.as_str()))
    {
        let unexpected = exact(key.clone(), "unexpected", "no such row is expected");
        judged.push(judged_one(unexpected, Some(value)));
    }
    judged
}

/// One check against the value seen, `missing` when there is none.
fn judged_one(check: Check, seen: Option<&String>) -> Judged {
    let observed = seen.cloned().unwrap_or_else(|| "missing".to_owned());
    let status = match (check.mandatory, check.expected.contains(&observed)) {
        (false, _) => "info",
        (true, true) => "pass",
        (true, false) => "fail",
    };
    Judged {
        check,
        observed,
        status,
    }
}

/// Whether nothing judged failed.
pub fn passed(judged: &[Judged]) -> bool {
    judged.iter().all(|row| row.status != "fail")
}
