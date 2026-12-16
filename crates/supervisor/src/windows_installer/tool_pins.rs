//! The pinned tool tree (phase 8, step 8g): which programs a launch and the
//! services run, and why nobody but an administrator can change them.
//!
//! One tree, `tools` in the program directory, holds everything: the
//! harness, the shells, this program's copy and Git with its libraries.
//! `windows-host pin-tools` records the SHA-256 of every file in it as the
//! [`Pins`], a file beside the tree. Before a launch is admitted, and again
//! before a runner runs Git, [`problems`] holds the tree to that record:
//!
//! - every file is there with the recorded bytes, and nothing else is;
//! - nothing in the tree is a link, belongs to anyone but the system or the
//!   administrators, or may be written by anyone else;
//! - no directory above the tree is a link, and none lets anyone else
//!   replace what is below it. A drive's root lets every account make new
//!   directories, which replaces nothing and is not refused.
//!
//! A version is never asked of a program: running an unchecked file to learn
//! whether it may run is the mistake to avoid. A build is its bytes.
//!
//! Nothing here calls Windows; a [`Machine`] answers the questions.
use super::access::{ADMINISTRATORS, AccessList, Entry, Kind, SYSTEM};
use super::install::Machine;
use super::observed::PathState;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The tool tree's name in the program directory.
pub const TOOLS: &str = "tools";
/// The pins' name in the program directory.
pub const PINS: &str = "tool-pins.json";
/// The form of the pins this build writes and reads.
const SCHEMA: &str = "agentc-tool-pins/1";

/// Windows' own installer, which owns `C:\` and `C:\Program Files`.
const TRUSTED_INSTALLER: &str = "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464";

/// The flag of an entry that applies only to what is below its directory.
const INHERIT_ONLY: u8 = 0x8;
/// Rights that change a file or what a directory holds: write or append
/// data, write attributes of either kind, delete a child.
const CHANGE: u32 = 0x0000_0002 | 0x0000_0004 | 0x0000_0010 | 0x0000_0100 | 0x0000_0040;
/// Rights that replace an object or its protection: delete it, write its
/// access list, take it over; and the generic rights that include them.
const REPLACE: u32 = 0x0001_0000 | 0x0004_0000 | 0x0008_0000 | 0x1000_0000 | 0x4000_0000;
/// The right to delete what is in a directory, whoever owns it.
const DELETE_CHILD: u32 = 0x0000_0040;

/// The recorded tree: each file's SHA-256, in lower-case hex, by its path
/// below the tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pins {
    schema: String,
    pub files: BTreeMap<String, String>,
}

impl Pins {
    /// Pins of `files`.
    pub fn of(files: BTreeMap<String, String>) -> Self {
        Self {
            schema: SCHEMA.to_owned(),
            files,
        }
    }

    /// The pins `text` holds. Pins of another form, or of no file, are
    /// refused: they would admit anything.
    pub fn parse(text: &str) -> Result<Self> {
        let pins: Self = serde_json::from_str(text).context("the tool pins cannot be read")?;
        ensure!(
            pins.schema == SCHEMA,
            "the tool pins are of the form {:?}, not {SCHEMA:?}",
            pins.schema
        );
        ensure!(!pins.files.is_empty(), "the tool pins name no file");
        Ok(pins)
    }

    /// The pins' file text.
    pub fn text(&self) -> Result<String> {
        Ok(serde_json::to_string_pretty(self)? + "\n")
    }
}

/// Who may own and write the tools.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Trusted(Vec<String>);

impl Trusted {
    /// The system, the administrators and Windows' own installer: an
    /// installed host's answer.
    pub fn administrators() -> Self {
        Self(
            [SYSTEM, ADMINISTRATORS, TRUSTED_INSTALLER]
                .map(str::to_owned)
                .into(),
        )
    }

    /// These and `sid`. A development tree belongs to the developer; only
    /// tests have a reason to call it.
    pub fn and(mut self, sid: &str) -> Self {
        self.0.push(sid.to_owned());
        self
    }

    /// Whether `sid` is one of them.
    fn holds(&self, sid: &str) -> bool {
        self.0.iter().any(|known| known.eq_ignore_ascii_case(sid))
    }

    /// Who else `access` grants one of `rights`. An entry of a kind this
    /// module does not know counts, since what it grants is not known. One
    /// that applies only further down does not: what it handed down is
    /// looked at where it arrived.
    fn others<'a>(&self, access: &'a AccessList, rights: u32) -> Vec<&'a str> {
        let grants = |entry: &&Entry| match entry.kind {
            Kind::Allow => entry.inheritance & INHERIT_ONLY == 0 && entry.mask & rights != 0,
            Kind::Deny => false,
            Kind::Other(_) => true,
        };
        let entries = access.entries.iter().filter(grants);
        let mut found: Vec<&str> = entries
            .map(|entry| entry.sid.as_str())
            .filter(|sid| !self.holds(sid))
            .collect();
        found.dedup();
        found
    }
}

/// What a walk of the tree found.
#[derive(Debug, Default)]
struct Walked {
    /// Every plain file's digest, by its path below the tree.
    files: BTreeMap<String, String>,
    problems: Vec<String>,
}

/// Every reason the tree at `tools` is not the one `pins` record, or is one
/// that somebody outside `trusted` could change. Empty: it may be used.
pub fn problems(
    host: &dyn Machine,
    tools: &str,
    pins: &Pins,
    trusted: &Trusted,
) -> Result<Vec<String>> {
    let mut problems = ancestor_problems(host, tools, trusted)?;
    let walked = walk(host, tools, trusted)?;
    problems.extend(walked.problems);
    problems.extend(differences(&walked.files, &pins.files));
    Ok(problems)
}

/// Refuses the tree at `tools` unless [`problems`] finds none. The refusal
/// names the first few.
pub fn check(host: &dyn Machine, tools: &str, pins: &Pins, trusted: &Trusted) -> Result<()> {
    let found = problems(host, tools, pins, trusted)?;
    let more = found.len().saturating_sub(5);
    let tail = if more > 0 {
        format!("; and {more} more")
    } else {
        String::new()
    };
    ensure!(
        found.is_empty(),
        "the tool tree {tools} is refused: {}{tail}",
        found[..found.len() - more].join("; ")
    );
    Ok(())
}

/// Reads the pins at `path` and [`check`]s the tree at `tools` against
/// them. No pins is a refusal: an unpinned tree is never used.
pub fn check_recorded(
    host: &dyn Machine,
    tools: &str,
    path: &str,
    trusted: &Trusted,
) -> Result<()> {
    let text = host.text(path)?;
    let text = text.with_context(|| {
        format!("the tools are not pinned: there is no {path} (windows-host pin-tools)")
    })?;
    check(host, tools, &Pins::parse(&text)?, trusted)
}

/// Pins for the tree at `tools` as it is, refused while anything in or
/// above it is a link or could be changed by somebody outside `trusted`.
pub fn record(host: &dyn Machine, tools: &str, trusted: &Trusted) -> Result<Pins> {
    let mut problems = ancestor_problems(host, tools, trusted)?;
    let walked = walk(host, tools, trusted)?;
    problems.extend(walked.problems);
    ensure!(
        problems.is_empty(),
        "{tools} cannot be pinned: {}",
        problems.join("; ")
    );
    ensure!(!walked.files.is_empty(), "{tools} holds no file to pin");
    Ok(Pins::of(walked.files))
}

/// The directories above `path`, the drive's root last.
fn ancestors(path: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = path.trim_end_matches('\\');
    while let Some((parent, _)) = rest.rsplit_once('\\') {
        let root = parent.ends_with(':');
        found.push(if root {
            format!(r"{parent}\")
        } else {
            parent.to_owned()
        });
        rest = parent;
    }
    found
}

/// Why somebody outside `trusted` could swap the tree by changing a
/// directory above it.
fn ancestor_problems(host: &dyn Machine, tools: &str, trusted: &Trusted) -> Result<Vec<String>> {
    let mut problems = Vec::new();
    for path in ancestors(tools) {
        match host.path(&path)? {
            PathState::Directory { owner, access } => {
                problems.extend(hold(
                    &path,
                    &owner,
                    &access,
                    trusted,
                    REPLACE | DELETE_CHILD,
                ));
            }
            PathState::Link => problems.push(format!("{path}, above the tools, is a link")),
            _ => problems.push(format!("{path}, above the tools, is not a directory")),
        }
    }
    Ok(problems)
}

/// Why `path`, owned by `owner` with the list `access`, is in somebody
/// else's hands: its owner, or whoever holds one of `rights`.
fn hold(
    path: &str,
    owner: &str,
    access: &AccessList,
    trusted: &Trusted,
    rights: u32,
) -> Vec<String> {
    let mut problems = Vec::new();
    if !trusted.holds(owner) {
        problems.push(format!("{path} belongs to {owner}"));
    }
    let others = trusted.others(access, rights);
    if !others.is_empty() {
        problems.push(format!("{path} can be changed by {}", others.join(", ")));
    }
    problems
}

/// Walks the tree at `tools`, never through a link, hashing its files.
fn walk(host: &dyn Machine, tools: &str, trusted: &Trusted) -> Result<Walked> {
    let mut walked = Walked::default();
    let mut waiting = vec![String::new()];
    while let Some(below) = waiting.pop() {
        let path = join(tools, &below);
        match host.path(&path)? {
            PathState::Directory { owner, access } => {
                let held = hold(&path, &owner, &access, trusted, CHANGE | REPLACE);
                walked.problems.extend(held);
                let names = host.entries(&path)?;
                waiting.extend(names.iter().map(|name| join(&below, name)));
            }
            PathState::File { owner, access } => {
                let held = hold(&path, &owner, &access, trusted, CHANGE | REPLACE);
                walked.problems.extend(held);
                let digest = host.sha256(&path)?;
                let digest = digest.with_context(|| format!("{path} went away"))?;
                walked.files.insert(below, digest);
            }
            PathState::Link => walked.problems.push(format!("{path} is a link")),
            PathState::Missing => walked.problems.push(format!("{path} is missing")),
        }
    }
    Ok(walked)
}

/// `name` below `directory`; `name` alone when `directory` is empty, and
/// the other way round.
fn join(directory: &str, name: &str) -> String {
    match (directory.is_empty(), name.is_empty()) {
        (true, _) => name.to_owned(),
        (_, true) => directory.to_owned(),
        _ => format!(r"{directory}\{name}"),
    }
}

/// How the files `found` differ from the pinned ones.
fn differences(found: &BTreeMap<String, String>, pinned: &BTreeMap<String, String>) -> Vec<String> {
    let mut problems = Vec::new();
    for (name, digest) in pinned {
        match found.get(name) {
            None => problems.push(format!("the pinned {name} is missing")),
            Some(other) if !other.eq_ignore_ascii_case(digest) => problems.push(format!(
                "{name} is not the pinned build: its SHA-256 is {other}, the pin says {digest}"
            )),
            Some(_) => {}
        }
    }
    let extra = found.keys().filter(|name| !pinned.contains_key(*name));
    problems.extend(extra.map(|name| format!("{name} is not pinned")));
    problems
}

#[cfg(test)]
mod tests {
    use super::super::access::{FULL, MODIFY, READ_EXECUTE, USERS};
    use super::super::fake::FakeHost;
    use super::*;

    const ROOT: &str = r"C:\Program Files\agentc\tools";

    /// A list granting administrators everything and `sid` the rights `mask`.
    fn granting(sid: &str, mask: u32) -> AccessList {
        AccessList::directory(&[(ADMINISTRATORS, FULL), (sid, mask)])
    }

    /// A directory of `owner`'s with the list `access`.
    fn directory(owner: &str, access: AccessList) -> PathState {
        let owner = owner.to_owned();
        PathState::Directory { owner, access }
    }

    /// A host with a sound tree of two files below sound ancestors.
    fn host() -> FakeHost {
        let mut host = FakeHost::clean();
        let readable = || granting(USERS, READ_EXECUTE);
        for path in ancestors(ROOT) {
            host.paths
                .insert(path, directory(TRUSTED_INSTALLER, readable()));
        }
        for path in [ROOT.to_owned(), join(ROOT, "git")] {
            host.paths
                .insert(path, directory(ADMINISTRATORS, readable()));
        }
        for (name, digest) in [("sh.exe", "aa"), (r"git\git.exe", "bb")] {
            let (owner, access) = (SYSTEM.to_owned(), readable());
            let path = join(ROOT, name);
            host.paths
                .insert(path.clone(), PathState::File { owner, access });
            host.digests.insert(path, digest.to_owned());
        }
        host
    }

    /// The problems of `host` against the pins of the sound tree.
    fn found(host: &FakeHost) -> String {
        let trusted = Trusted::administrators();
        let pins = record(&self::host(), ROOT, &trusted).unwrap();
        problems(host, ROOT, &pins, &trusted).unwrap().join("; ")
    }

    #[test]
    fn the_recorded_tree_is_admitted_and_its_pins_read_back() {
        assert_eq!(found(&host()), "");
        let pins = record(&host(), ROOT, &Trusted::administrators()).unwrap();
        assert_eq!(pins.files.len(), 2);
        assert_eq!(pins.files[r"git\git.exe"], "bb");
        assert_eq!(Pins::parse(&pins.text().unwrap()).unwrap(), pins);
    }

    #[test]
    fn another_build_a_missing_file_and_an_extra_one_are_each_named() {
        let mut other = host();
        other.digests.insert(join(ROOT, "sh.exe"), "cc".into());
        assert!(found(&other).contains("sh.exe is not the pinned build"));
        let mut missing = host();
        missing.paths.remove(&join(ROOT, "sh.exe"));
        missing.digests.remove(&join(ROOT, "sh.exe"));
        assert!(found(&missing).contains("the pinned sh.exe is missing"));
        let mut extra = host();
        let like = extra.paths[&join(ROOT, "sh.exe")].clone();
        extra.paths.insert(join(ROOT, r"git\evil.dll"), like);
        extra
            .digests
            .insert(join(ROOT, r"git\evil.dll"), "dd".into());
        assert_eq!(found(&extra), r"git\evil.dll is not pinned");
    }

    #[test]
    fn a_file_or_directory_somebody_else_may_write_or_owns_is_refused() {
        let mut written = host();
        let (owner, access) = (SYSTEM.to_owned(), granting(USERS, MODIFY));
        let path = join(ROOT, "sh.exe");
        written
            .paths
            .insert(path, PathState::File { owner, access });
        assert!(found(&written).contains("sh.exe can be changed by S-1-5-32-545"));
        let mut parent = host();
        let open = directory(ADMINISTRATORS, granting(USERS, 0x2));
        parent.paths.insert(join(ROOT, "git"), open);
        assert!(found(&parent).contains(r"git can be changed by S-1-5-32-545"));
        let mut owned = host();
        let theirs = directory("S-1-5-21-7", granting(USERS, READ_EXECUTE));
        owned.paths.insert(ROOT.to_owned(), theirs);
        assert!(found(&owned).contains("tools belongs to S-1-5-21-7"));
    }

    #[test]
    fn a_link_in_or_above_the_tree_is_refused_and_not_followed() {
        let mut inside = host();
        inside.paths.insert(join(ROOT, "git"), PathState::Link);
        assert!(found(&inside).contains(r"git is a link"));
        assert!(found(&inside).contains(r"the pinned git\git.exe is missing"));
        let mut above = host();
        above
            .paths
            .insert(r"C:\Program Files\agentc".into(), PathState::Link);
        assert!(found(&above).contains("above the tools, is a link"));
    }

    #[test]
    fn an_ancestor_may_let_others_add_directories_but_not_replace_the_tree() {
        let mut adds = host();
        adds.paths.insert(
            r"C:\".into(),
            directory(TRUSTED_INSTALLER, granting(USERS, 0x4)),
        );
        assert_eq!(found(&adds), "");
        for mask in [DELETE_CHILD, 0x0001_0000, 0x0004_0000, MODIFY, 0x1000_0000] {
            let mut replaces = host();
            let open = directory(TRUSTED_INSTALLER, granting(USERS, mask));
            replaces.paths.insert(r"C:\Program Files".into(), open);
            let said = found(&replaces);
            assert!(
                said.contains("Program Files can be changed"),
                "{mask:x}: {said}"
            );
        }
    }

    #[test]
    fn a_grant_only_for_what_is_below_is_judged_where_it_arrives() {
        let mut host = host();
        let mut access = granting(USERS, READ_EXECUTE);
        let below = Entry {
            kind: Kind::Allow,
            sid: USERS.into(),
            mask: FULL,
            inheritance: INHERIT_ONLY | 0x3,
            inherited: false,
        };
        access.entries.insert(below);
        host.paths
            .insert(r"C:\".into(), directory(TRUSTED_INSTALLER, access));
        assert_eq!(found(&host), "");
    }

    #[test]
    fn an_unpinned_tree_and_pins_of_nothing_or_another_form_are_refused() {
        let trusted = Trusted::administrators();
        let pins = r"C:\Program Files\agentc\tool-pins.json";
        let none = check_recorded(&host(), ROOT, pins, &trusted).unwrap_err();
        assert!(none.to_string().contains("not pinned"), "{none}");
        let empty = Pins::of(BTreeMap::new()).text().unwrap();
        assert!(Pins::parse(&empty).is_err());
        let other = r#"{"schema":"x/2","files":{"a":"b"}}"#;
        assert!(Pins::parse(other).unwrap_err().to_string().contains("form"));
    }

    #[test]
    fn a_refusal_names_the_first_problems_and_counts_the_rest() {
        let trusted = Trusted::administrators();
        let many = (0..9).map(|n| (format!("f{n}"), "aa".to_owned()));
        let pins = Pins::of(many.collect());
        let refused = check(&host(), ROOT, &pins, &trusted)
            .unwrap_err()
            .to_string();
        assert!(refused.contains("the pinned f4 is missing"), "{refused}");
        assert!(refused.ends_with("and 6 more"), "{refused}");
    }
}
