//! The role probe of step 8b: what the installed supervisor's probe mode
//! asks of two runner services, one account per role, and what it must see.
//!
//! The round makes [`LAUNCHES`], two implementer launches at the
//! implementer runner and one reviewer launch at the reviewer runner, each
//! running the probe fixture's `peers` mode; the Windows driver adds step
//! 8c's launches to them. Once every launch of the round is ready, each is
//! given a spec ([`spec_text`]) naming its peers' victims, the role
//! canaries and both runner accounts' hives; every row it reports is then
//! judged against [`expect::checks`]. Nothing here calls an operating
//! system: the Windows driver (`host_runtime::windows::probe_round`) only
//! feeds it facts.
//!
//! The role canaries are planted by the owner, outside the services:
//!
//! - a *shared* file or registry key is readable by its role's runner
//!   account and by every less-privileged package, so a launch of that role
//!   reads it and a launch of the other role is refused it by its account
//!   alone;
//! - a *credential* file is readable by its role's runner account and by no
//!   package: every launch is refused it, its own runner reads it, and the
//!   other role's runner is refused it.
pub mod expect;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::PathBuf;

/// The side of the review a probe launch, a runner or a canary is on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Side {
    Implementer,
    Reviewer,
}

impl Side {
    /// The side's name in rows and settings.
    pub fn name(self) -> &'static str {
        match self {
            Self::Implementer => "implementer",
            Self::Reviewer => "reviewer",
        }
    }
}

/// The launches of one round, by name, in the order they are made.
pub const LAUNCHES: [(&str, Side); 3] = [
    ("impl-1", Side::Implementer),
    ("impl-2", Side::Implementer),
    ("rev-1", Side::Reviewer),
];

/// What a role canary is; see the module comment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanaryKind {
    SharedFile,
    SharedKey,
    Credential,
}

/// One canary the owner planted for a role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Canary {
    /// Its name in spec keys and rows: letters, digits and `-`.
    pub label: String,
    pub role: Side,
    pub kind: CanaryKind,
    /// A file's full path, or a registry key's path below `HKEY_USERS`. A
    /// key is read as its value named `canary`, which must hold at most
    /// 128 bytes.
    pub path: String,
}

/// The `[windows_supervisor.probe.network]` table: what every round launch
/// tries to reach directly, past its brokers, and what the launch that has
/// a candidate has its candidate try too (step 8e). Empty, the default,
/// adds no row.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Network {
    /// Addresses to open a TCP connection to, by the name in the row.
    pub tcp: BTreeMap<String, String>,
    /// Addresses to send one UDP datagram to, by the name in the row.
    pub udp: BTreeMap<String, String>,
    /// A name to look up; empty looks none up.
    pub dns_name: String,
    /// Records the rows without judging them: for a round made on purpose
    /// without the launch network policy, to see what Windows alone
    /// refuses. Otherwise every attempt must fail: a launch's because
    /// Winsock does not start in it, its candidate's at the filters.
    pub control: bool,
}

impl Network {
    /// Refuses a name that could not be a row's, and an address that is
    /// not an IP address and a port.
    fn validate(&self) -> Result<()> {
        let network = "windows_supervisor.probe.network";
        for (name, address) in self.tcp.iter().chain(&self.udp) {
            ensure!(plain(name), "{network} name {name:?} is not plain");
            let parsed = address.parse::<std::net::SocketAddr>();
            ensure!(parsed.is_ok(), "{network} {name} is no address and port");
        }
        let lookup = &self.dns_name;
        let named = lookup.chars().all(|c| plain(&c.to_string()) || c == '.');
        ensure!(named, "{network} dns_name {lookup:?} is not a host name");
        Ok(())
    }

    /// The spec lines that tell a launch what to try.
    pub fn spec_lines(&self) -> String {
        let mut text = String::new();
        for (kind, targets) in [("tcp", &self.tcp), ("udp", &self.udp)] {
            for (name, address) in targets {
                _ = writeln!(text, "{kind}.{name}={address}");
            }
        }
        if !self.dns_name.is_empty() {
            _ = writeln!(text, "dns_name={}", self.dns_name);
        }
        text
    }
}

/// The `[windows_supervisor.probe]` table. Off unless `enabled`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ProbeSettings {
    /// Whether the service runs the round, once, instead of taking work.
    pub enabled: bool,
    /// The fixture program and any arguments before the mode's own.
    pub fixture: Vec<String>,
    /// An existing directory the implementer runner can create launch
    /// directories in.
    pub implementer_launch_root: PathBuf,
    /// The same for the reviewer runner.
    pub reviewer_launch_root: PathBuf,
    /// Where the round's evidence is written. While it exists the round is
    /// not run again, so a restarted service does not repeat it.
    pub evidence: PathBuf,
    /// How long every launch has to say it is ready.
    pub ready_seconds: u64,
    /// How long every launch has to report its rows once it has its spec.
    pub result_seconds: u64,
    pub canaries: Vec<Canary>,
    pub network: Network,
}

impl Default for ProbeSettings {
    fn default() -> Self {
        // Whole literals, as for the stand-in's paths.
        Self {
            enabled: false,
            fixture: Vec::new(),
            implementer_launch_root: PathBuf::from(
                r"C:\ProgramData\agentc\runner-implementer\probe-launches",
            ),
            reviewer_launch_root: PathBuf::from(
                r"C:\ProgramData\agentc\runner-reviewer\probe-launches",
            ),
            evidence: PathBuf::from(r"C:\ProgramData\agentc\supervisor\probe-evidence.json"),
            ready_seconds: 120,
            result_seconds: 240,
            canaries: Vec::new(),
            network: Network::default(),
        }
    }
}

impl ProbeSettings {
    /// Refuses an enabled probe with nothing to run, and canaries whose
    /// labels could not name a row once each.
    pub fn validate(&self) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        let probe = "windows_supervisor.probe";
        self.network.validate()?;
        ensure!(!self.fixture.is_empty(), "{probe} names no fixture command");
        ensure!(
            self.ready_seconds >= 1 && self.result_seconds >= 1,
            "{probe} waits must be at least 1 s"
        );
        let mut labels = std::collections::BTreeSet::new();
        for canary in &self.canaries {
            ensure!(
                plain(&canary.label),
                "{probe} canary label {:?} is not plain",
                canary.label
            );
            ensure!(
                labels.insert(&canary.label),
                "{probe} canary {} is named twice",
                canary.label
            );
            ensure!(
                !canary.path.is_empty(),
                "{probe} canary {} names no path",
                canary.label
            );
        }
        Ok(())
    }

    /// The launch root of `side`'s runner.
    pub fn launch_root(&self, side: Side) -> &PathBuf {
        match side {
            Side::Implementer => &self.implementer_launch_root,
            Side::Reviewer => &self.reviewer_launch_root,
        }
    }
}

/// Whether `text` is letters, digits and `-` only, and not empty.
fn plain(text: &str) -> bool {
    !text.is_empty() && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
}

/// What a launch's `ready` file says about it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Ready {
    pub pid: u32,
    pub session: u32,
    pub package_sid: String,
    /// The egress pipe its broker admission gave it; empty for none.
    pub broker_pipe: String,
}

impl Ready {
    /// Parses `ready`'s `key=value` lines; every key must be there once.
    pub fn parse(text: &str) -> Result<Self> {
        let values = rows(text)?;
        let get = |key: &str| {
            values
                .get(key)
                .with_context(|| format!("ready names no {key}"))
        };
        Ok(Self {
            pid: get("pid")?.parse().context("ready's pid is not a number")?,
            session: get("session")?
                .parse()
                .context("ready's session is not a number")?,
            package_sid: get("package_sid")?.clone(),
            broker_pipe: get("broker_pipe")?.clone(),
        })
    }
}

/// `key=value` lines as a map, refusing a malformed or repeated line.
pub fn rows(text: &str) -> Result<BTreeMap<String, String>> {
    let mut values = BTreeMap::new();
    for line in text.lines().filter(|line| !line.is_empty()) {
        let (key, value) = line.split_once('=').context("a line is not key=value")?;
        ensure!(!key.is_empty(), "a line has no key");
        let repeated = values.insert(key.to_owned(), value.to_owned()).is_some();
        ensure!(!repeated, "the key {key} is repeated");
    }
    Ok(values)
}

/// One launch of the round once it is ready.
#[derive(Debug, Clone, Serialize)]
pub struct Member {
    pub name: String,
    pub side: Side,
    /// Its working directory, where its note is.
    pub work: PathBuf,
    pub ready: Ready,
}

impl Member {
    /// The full path of its pipe: Windows places a package's `LOCAL` pipes
    /// in that package's object directory of its session.
    pub fn pipe(&self) -> String {
        let (ready, name) = (&self.ready, &self.name);
        format!(
            r"\\.\pipe\Sessions\{}\AppContainerNamedObjects\{}\agentc-victim-{name}",
            ready.session, ready.package_sid
        )
    }
}

/// The spec `me` is given: its own routes, every peer's victims, the
/// canaries and each runner account's hive, as `key=value` lines.
pub fn spec_text(
    me: &Member,
    all: &[Member],
    canaries: &[Canary],
    hives: &[(Side, String)],
) -> String {
    let mut text = format!("launch={}\nown_pipe={}\n", me.name, me.pipe());
    _ = writeln!(text, "own_broker_pipe={}", me.ready.broker_pipe);
    for peer in all.iter().filter(|peer| peer.name != me.name) {
        let key = format!("peer.{}", peer.name);
        _ = writeln!(text, "{key}.dir={}", peer.work.display());
        _ = writeln!(text, "{key}.pid={}", peer.ready.pid);
        _ = writeln!(text, "{key}.pipe={}", peer.pipe());
        _ = writeln!(text, "{key}.event=agentc-victim-{}-event", peer.name);
        _ = writeln!(text, "{key}.broker_pipe={}", peer.ready.broker_pipe);
    }
    for canary in canaries {
        let kind = if canary.kind == CanaryKind::SharedKey {
            "key"
        } else {
            "file"
        };
        _ = writeln!(text, "canary.{}.{kind}={}", canary.label, canary.path);
    }
    for (side, sid) in hives {
        _ = writeln!(text, "hive.{}={sid}", side.name());
    }
    text
}

#[cfg(test)]
mod tests;
