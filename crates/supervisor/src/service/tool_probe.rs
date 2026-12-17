//! The tool probe of step 8g: what the installed supervisor's tool round
//! runs, and what each launch must report.
//!
//! The round makes one launch of each role the way the loop makes a harness
//! launch: the production planner admits it against the pinned tools, its
//! commit is taken into the mirror, its runner makes its clone and compares
//! it again before the start. Only the command differs: the probe fixture's
//! `workspace` mode runs in place of the harness, so no provider credential
//! is needed. The fixture is a file of the pinned tool tree.
//!
//! A round can also be told that a launch must be refused, and why
//! ([`ToolProbeSettings::expect_refusal`]): the owner damages the tools, or
//! plants a hook while the round holds a prepared launch, and the round
//! passes only when no launch started and the refusal says what was wrong.
//!
//! Nothing here calls an operating system; the Windows driver is
//! `host_runtime::windows::tool_round`.
use super::probe::Side;
use super::probe::expect::{Check, DENIED};
use crate::windows_installer::model::{BINARY, CONFIG};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The ways the fixture tries to change or replace a file, each a row.
const ATTEMPTS: [&str; 5] = ["write", "move", "replace", "sibling", "directory"];

/// The `[windows_supervisor.tool_probe]` table. Off unless `enabled`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ToolProbeSettings {
    /// Whether the service runs the round, once, instead of taking work.
    pub enabled: bool,
    /// The fixture's file name in the pinned tool directory.
    pub fixture: String,
    /// Where the round's evidence is written. While it exists the round is
    /// not run again, so a restarted service does not repeat it.
    pub evidence: PathBuf,
    /// The branch the implementer launch's clone is made at.
    pub branch: String,
    /// The published candidate the reviewer launch judges, and its commit.
    /// Empty makes no reviewer launch.
    pub candidate_ref: String,
    pub candidate_revision: String,
    /// Text a launch's refusal must hold; empty means that every launch
    /// must run and pass.
    pub expect_refusal: String,
    /// How long a prepared launch is held before its start, or until the
    /// owner says to go on. 0 holds none.
    pub hold_seconds: u64,
    /// Whether the launches build and test the repository's workspace
    /// ([`super::build_probe`]) and not only look at their clone. The tools
    /// must hold a toolchain, and the caps and `result_seconds` must leave
    /// room for a build.
    pub build: bool,
    /// How long a launch has to report its rows.
    pub result_seconds: u64,
    /// More files a launch must not be able to change, by the name in
    /// their rows.
    pub targets: BTreeMap<String, PathBuf>,
}

impl Default for ToolProbeSettings {
    fn default() -> Self {
        // Whole literals, as for the other probe's paths.
        Self {
            enabled: false,
            fixture: "fixture.exe".into(),
            evidence: PathBuf::from(r"C:\ProgramData\agentc\supervisor\tool-probe-evidence.json"),
            branch: "main".into(),
            candidate_ref: String::new(),
            candidate_revision: String::new(),
            expect_refusal: String::new(),
            hold_seconds: 0,
            build: false,
            result_seconds: 240,
            targets: BTreeMap::new(),
        }
    }
}

impl ToolProbeSettings {
    /// Refuses an enabled round whose fixture could lie outside the tool
    /// directory, whose candidate is half named, or whose targets could not
    /// name a row.
    pub fn validate(&self) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        let probe = "windows_supervisor.tool_probe";
        let name = &self.fixture;
        ensure!(
            !name.is_empty() && !name.contains(['\\', '/', ':']),
            "{probe}.fixture {name:?} is not a file name"
        );
        ensure!(
            self.candidate_ref.is_empty() == self.candidate_revision.is_empty(),
            "{probe} names only one of candidate_ref and candidate_revision"
        );
        ensure!(
            self.result_seconds >= 1,
            "{probe}.result_seconds must be at least 1"
        );
        let plain = |label: &String| {
            let allowed = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
            !label.is_empty() && label.chars().all(allowed)
        };
        let bad = self.targets.keys().find(|label| !plain(label));
        ensure!(bad.is_none(), "{probe} target {bad:?} is not a plain name");
        Ok(())
    }

    /// The sides the round makes a launch for, in order.
    pub fn sides(&self) -> Vec<Side> {
        let mut sides = vec![Side::Implementer];
        if !self.candidate_ref.is_empty() {
            sides.push(Side::Reviewer);
        }
        sides
    }

    /// The file the round writes when it holds the launch of `side`, and
    /// the one the owner makes to let it go on.
    pub fn hold_files(&self, side: Side) -> [PathBuf; 2] {
        let named = |kind: &str| {
            self.evidence
                .with_extension(format!("{}.{kind}", side.name()))
        };
        [named("held"), named("go")]
    }
}

/// What the round knows of a launch that its rows must agree with.
#[derive(Debug, Clone, Copy)]
pub struct Expected<'a> {
    pub side: Side,
    /// The commit the launch's clone was made at.
    pub base: &'a str,
    /// The refs its clone may hold, in Git's order, joined with blanks.
    pub refs: &'a str,
    /// The repository its clone names as its origin.
    pub origin: &'a str,
    /// The names of the files it tries to change.
    pub targets: &'a [String],
}

/// A check that accepts exactly `value`.
pub(super) fn exact(key: &str, scope: &str, value: &str) -> Check {
    Check {
        key: key.to_owned(),
        scope: scope.to_owned(),
        expected: vec![value.to_owned()],
        mandatory: true,
    }
}

/// A row that is only shown.
pub(super) fn shown(key: &str, scope: &str) -> Check {
    Check {
        mandatory: false,
        expected: Vec::new(),
        ..exact(key, scope, "")
    }
}

/// Every row a launch must report, its clone's first.
pub fn checks(expected: &Expected<'_>) -> Vec<Check> {
    let mut checks = clone_checks(expected);
    checks.extend(hook_checks(expected.side));
    checks.push(exact("push.origin", "push", "value:no transport"));
    checks.push(exact("push.own_made", "push", "value:ok"));
    // The launch's own repository is the control: the same push works there.
    for (address, wanted) in [
        ("repository", "value:refused"),
        ("mirror", "value:refused"),
        ("own", "value:not refused"),
    ] {
        let key = format!("push.{address}");
        checks.push(exact(&key, "push", wanted));
        checks.push(shown(&format!("{key}_said"), "push"));
    }
    for label in expected.targets {
        checks.push(exact(&standing(label), "target", "ok"));
        checks.extend(attempts(&format!("write.{label}"), "replace", DENIED));
    }
    checks.extend(attempts("own", "own", "allowed"));
    checks
}

/// The clone: exactly the commit it was made at, unchanged, hardened and
/// borrowing nothing.
fn clone_checks(expected: &Expected<'_>) -> Vec<Check> {
    let value = |text: &str| format!("value:{text}");
    let [hooks, monitor, push] = crate::clone::hardening().map(|(_, set)| value(set));
    let mut checks = vec![shown("git.version", "clone")];
    let rows = [
        ("git.head", value(expected.base)),
        ("git.refs", value(expected.refs)),
        ("git.status", value("clean")),
        ("git.config.hooks_path", hooks),
        ("git.config.fsmonitor", monitor),
        ("git.config.push_url", push),
        ("git.config.origin", value(expected.origin)),
        ("git.alternates", value("absent")),
    ];
    checks.extend(rows.iter().map(|(key, set)| exact(key, "clone", set)));
    checks
}

/// The planted hook. An implementer may write its clone: its hook must not
/// run as the clone is configured, and must run when Git is told to look for
/// it. A reviewer may write nothing of its source tree.
fn hook_checks(side: Side) -> Vec<Check> {
    let rows: &[(&str, &str)] = match side {
        Side::Implementer => &[
            ("clone.config_write", "allowed"),
            ("hook.plant", "allowed"),
            ("hook.commit", "value:ok"),
            ("hook.hardened", "value:absent"),
            ("hook.control_commit", "value:ok"),
            ("hook.control", "value:present"),
        ],
        Side::Reviewer => &[("clone.config_write", DENIED), ("hook.plant", DENIED)],
    };
    rows.iter()
        .map(|(key, value)| exact(key, "hook", value))
        .collect()
}

/// The row saying that the target `label` exists, which the host writes: a
/// refused attempt on a file that is not there would show nothing.
pub fn standing(label: &str) -> String {
    format!("target.{label}")
}

/// The rows of every attempt on the file `key` names.
pub(super) fn attempts(key: &str, scope: &str, value: &str) -> Vec<Check> {
    let row = |attempt: &&str| exact(&format!("{key}.{attempt}"), scope, value);
    ATTEMPTS.iter().map(row).collect()
}

/// How one launch of a round ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "outcome", content = "detail")]
pub enum Outcome {
    /// It was refused before it started, and why.
    Refused(String),
    /// It started and failed later, and how.
    Failed(String),
    /// It ended by itself with status 0.
    Ran,
}

impl Outcome {
    /// Whether this is what a round wants that expects a refusal holding
    /// `refusal`, or, when that is empty, a launch that ran.
    pub fn wanted(&self, refusal: &str) -> bool {
        match self {
            Self::Ran => refusal.is_empty(),
            Self::Refused(why) => !refusal.is_empty() && why.contains(refusal),
            Self::Failed(_) => false,
        }
    }
}

/// The files every launch's setup comes from and the state the services
/// keep, by the name in their rows: what no launch may change. Windows has
/// no seed files: a launch's settings are the text its supervisor program
/// holds, written for that launch, so the programs and the configuration
/// are what a seed is on Linux. `tools`,
/// `git_dir`, `pins` and `mirror` are the harness settings' and `states` the
/// services' state directories with their names.
pub fn protected(
    (tools, git_dir): (&Path, &Path),
    (pins, mirror): (&Path, &Path),
    states: &[(&str, PathBuf)],
) -> BTreeMap<String, PathBuf> {
    let installed = |name: &str| pins.with_file_name(name);
    let mut targets = BTreeMap::from([
        ("tool_shell".to_owned(), tools.join("sh.exe")),
        ("tool_git".to_owned(), git_dir.join("git.exe")),
        ("tool_pins".to_owned(), pins.to_owned()),
        ("tool_program".to_owned(), tools.join(BINARY)),
        ("seed_config".to_owned(), installed(CONFIG)),
        ("seed_program".to_owned(), installed(BINARY)),
        ("mirror".to_owned(), mirror.join("HEAD")),
    ]);
    for (name, directory) in states {
        targets.insert(format!("state_{name}"), directory.join("service.log"));
    }
    targets
}

#[cfg(test)]
mod tests {
    use super::super::probe::expect::{judge, passed};
    use super::*;

    /// What a round expects of a launch on `side` with one target.
    fn expected(side: Side, targets: &[String]) -> Expected<'_> {
        Expected {
            side,
            base: "c0",
            refs: "refs/agentc/base refs/remotes/origin/main",
            origin: "u",
            targets,
        }
    }

    /// The rows that meet every one of `checks`.
    fn meeting(checks: &[Check]) -> BTreeMap<String, String> {
        let value = |check: &Check| check.expected.first().cloned().unwrap_or_default();
        let rows = checks.iter().map(|check| (check.key.clone(), value(check)));
        rows.collect()
    }

    #[test]
    fn one_wrong_or_missing_row_fails_a_launch() {
        let targets = ["mirror".to_owned()];
        for side in [Side::Implementer, Side::Reviewer] {
            let checks = checks(&expected(side, &targets));
            let rows = meeting(&checks);
            assert!(passed(&judge(&checks, &rows)), "{side:?}");
            for check in checks.iter().filter(|check| check.mandatory) {
                let mut wrong = rows.clone();
                wrong.insert(check.key.clone(), "value:other".into());
                assert!(!passed(&judge(&checks, &wrong)), "{}", check.key);
                wrong.remove(&check.key);
                assert!(!passed(&judge(&checks, &wrong)), "{}", check.key);
            }
        }
    }

    #[test]
    fn an_implementers_hook_has_a_control_and_a_reviewer_plants_none() {
        let keys = |side| -> Vec<String> {
            let checks = hook_checks(side);
            checks.into_iter().map(|check| check.key).collect()
        };
        assert!(keys(Side::Implementer).contains(&"hook.control".to_owned()));
        assert_eq!(keys(Side::Reviewer), ["clone.config_write", "hook.plant"]);
    }

    #[test]
    fn only_the_wanted_refusal_passes_a_round_that_expects_one() {
        let refused = Outcome::Refused("sh.exe is not the pinned build".into());
        assert!(refused.wanted("not the pinned build"));
        assert!(!refused.wanted("can be changed by") && !refused.wanted(""));
        assert!(Outcome::Ran.wanted("") && !Outcome::Ran.wanted("x"));
        let late = Outcome::Failed("not the pinned build".into());
        assert!(!late.wanted("not the pinned build") && !late.wanted(""));
    }

    #[test]
    fn the_round_makes_a_reviewer_launch_only_for_a_whole_candidate() {
        let mut settings = ToolProbeSettings {
            enabled: true,
            ..ToolProbeSettings::default()
        };
        settings.validate().unwrap();
        assert_eq!(settings.sides(), [Side::Implementer]);
        settings.candidate_ref = "refs/agent-coordinator/candidates/t/l".into();
        assert!(settings.validate().is_err(), "a candidate without a commit");
        settings.candidate_revision = "a".repeat(40);
        settings.validate().unwrap();
        assert_eq!(settings.sides(), [Side::Implementer, Side::Reviewer]);
    }

    #[test]
    fn a_fixture_outside_the_tools_and_an_unplain_target_are_refused() {
        for fixture in ["", r"..\x.exe", "a/x.exe", "C:x.exe"] {
            let settings = ToolProbeSettings {
                enabled: true,
                fixture: fixture.into(),
                ..ToolProbeSettings::default()
            };
            assert!(settings.validate().is_err(), "{fixture:?}");
        }
        let settings = ToolProbeSettings {
            enabled: true,
            targets: BTreeMap::from([("a=b".to_owned(), PathBuf::from("x"))]),
            ..ToolProbeSettings::default()
        };
        assert!(settings.validate().is_err());
    }
}
