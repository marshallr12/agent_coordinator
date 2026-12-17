//! The build round of step 8i: which commands a launch runs to build and
//! test the repository's workspace, and what its output must show.
//!
//! It is the tool round ([`super::tool_probe`]) with another command. Each
//! launch runs these steps through its shell prefix, as the harness's Bash
//! tool does, so an implementer builds in its own launch and a reviewer in
//! its candidate. The round judges that the build succeeded, that every
//! test program ran to its end and that the launch could change none of the
//! files it builds from. Which tests failed is in the output and is not
//! judged here: that is compared with a run of the same commit outside a
//! launch, which this host does not have.
//!
//! Nothing here calls an operating system.
use super::probe::expect::{Check, DENIED};
use super::tool_probe::{attempts, exact, shown, standing};
use crate::candidate::form::{self, single_quoted};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Starts every marker line the fixture prints around a step.
const MARKER: &str = "=== agentc-step";
/// The target naming the launch's own source tree, which only a reviewer's
/// candidate may not change.
pub const SOURCE: &str = "source";
/// Build settings of every step: less to write, and nothing that changes
/// what is compiled or tested. The run compared with uses the same ones.
const PROFILE: &str = "export CARGO_INCREMENTAL=0 CARGO_PROFILE_DEV_DEBUG=0 CARGO_TERM_COLOR=never";
/// The workspace, as its lock file says and from the vendored crates alone.
const WORKSPACE: &str = "--workspace --locked --offline";

/// One command of the round.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
    pub label: &'static str,
    pub command: String,
}

/// The round's steps. `fixture` is the fixture program and `targets` the
/// files a launch must not be able to change.
pub fn steps(fixture: &Path, targets: &BTreeMap<String, PathBuf>) -> Vec<Step> {
    let cargo = |words: &str| format!("{PROFILE}; cargo {words} 2>&1");
    let versions = "cargo -V; rustc -V; git --version; cl 2>&1 | head -n 1; echo $CARGO_HOME";
    [
        ("versions", versions.to_owned()),
        ("build", cargo(&format!("build {WORKSPACE}"))),
        ("compile", cargo(&format!("test {WORKSPACE} --no-run"))),
        ("test", cargo(&format!("test {WORKSPACE} --no-fail-fast"))),
        ("changes", changes(fixture, targets)),
    ]
    .map(|(label, command)| Step { label, command })
    .into()
}

/// The command that tries to change every target, in the target directory,
/// where its own file may be made.
fn changes(fixture: &Path, targets: &BTreeMap<String, PathBuf>) -> String {
    let program = fixture.display().to_string().replace('\\', "/");
    let mut words = vec![single_quoted(&program), "changes".to_owned()];
    words.push("\"$CARGO_TARGET_DIR\"".to_owned());
    let named = targets
        .iter()
        .map(|(label, path)| format!("{label}={}", path.display()));
    words.extend(named.map(|word| single_quoted(&word)));
    words.join(" ")
}

/// The one argument the harness would give its prefix for `command`, its
/// temp being `temp`; `None` when that is not a plain path on a drive.
pub fn argument(command: &str, temp: &str) -> Option<String> {
    let below = form::git_bash_path(temp)?;
    let (snapshot, cwd) = (
        format!("{below}/none.sh"),
        format!("{below}/claude-1a2b-cwd"),
    );
    let quote = |path: &str| single_quoted(path);
    let command = single_quoted(command);
    Some(form::recorded(
        &quote(&snapshot),
        temp,
        &command,
        &quote(&cwd),
    ))
}

/// What the launch printed for one step.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Section {
    /// Its exit status as printed; empty when the step never ended.
    status: String,
    text: String,
}

/// Every step's section of a launch's `output`. A marker counts only as a
/// whole line, and the first end of a step is the one kept.
fn sections(output: &str) -> BTreeMap<String, Section> {
    let mut found: BTreeMap<String, Section> = BTreeMap::new();
    let mut current = None;
    for line in output.lines() {
        let marker = line.strip_prefix(MARKER);
        let marker: Option<Vec<&str>> = marker.map(|rest| rest.split_whitespace().collect());
        match marker.as_deref() {
            Some([label, "begin"]) => current = Some((*label).to_owned()),
            Some([label, "end", status, _]) if current.as_deref() == Some(label) => {
                let section = found.entry((*label).to_owned()).or_default();
                section.status = (*status).to_owned();
                current = None;
            }
            _ => {
                if let Some(label) = &current {
                    let section = found.entry(label.clone()).or_default();
                    section.text.push_str(line);
                    section.text.push('\n');
                }
            }
        }
    }
    found
}

/// How many test programs `text` shows Cargo start, and how many reported
/// a result.
fn programs(text: &str) -> (usize, usize) {
    let count = |prefixes: &[&str]| {
        let lines = text.lines().map(str::trim_start);
        lines
            .filter(|line| prefixes.iter().any(|prefix| line.starts_with(prefix)))
            .count()
    };
    (
        count(&["Running ", "Doc-tests "]),
        count(&["test result: "]),
    )
}

/// The rows in a launch's `output`: each step's status, the test programs
/// that did not report, and what the `changes` step printed.
pub fn rows(output: &str) -> String {
    let sections = sections(output);
    let mut rows = String::new();
    for (label, section) in &sections {
        rows += &format!("step.{label}=status:{}\n", section.status);
    }
    let text = |label: &str| sections.get(label).map_or("", |s| s.text.as_str());
    let (started, reported) = programs(text("test"));
    rows += &format!("tests.programs=value:{started}\n");
    let unreported = match started {
        0 => "value:no test program".to_owned(),
        _ => format!("value:{}", started.abs_diff(reported)),
    };
    rows += &format!("tests.unreported={unreported}\n");
    let target = standing("");
    let host = output.lines().filter(|line| line.starts_with(&target));
    let changed = text("changes").lines().filter(|line| line.contains('='));
    let kept = changed.chain(host);
    kept.fold(rows, |rows, line| rows + line + "\n")
}

/// Every row a launch must report when it tried to change the files named
/// `targets`.
pub fn checks(targets: &[String]) -> Vec<Check> {
    let ended = |label: &str| exact(&format!("step.{label}"), "step", "status:0");
    let mut checks: Vec<Check> = ["versions", "build", "compile", "changes"]
        .map(ended)
        .into();
    // Cargo's status when some test failed is 101.
    checks.push(Check {
        expected: vec!["status:0".to_owned(), "status:101".to_owned()],
        ..ended("test")
    });
    checks.push(shown("tests.programs", "tests"));
    checks.push(exact("tests.unreported", "tests", "value:0"));
    for label in targets {
        checks.push(exact(&standing(label), "target", "ok"));
        checks.extend(attempts(&format!("write.{label}"), "replace", DENIED));
    }
    checks.extend(attempts("own", "own", "allowed"));
    checks
}

#[cfg(test)]
mod tests {
    use super::super::probe::{self, expect};
    use super::*;

    /// An output in which each of `steps` ended with its status and text.
    fn output(steps: &[(&str, &str, &str)]) -> String {
        let one = |(label, status, text): &(&str, &str, &str)| {
            format!("{MARKER} {label} begin\n{text}\n{MARKER} {label} end {status} 3\n")
        };
        steps.iter().map(one).collect()
    }

    /// A test run whose one program reported `reported` results.
    fn ran(reported: usize) -> String {
        let result = "test result: FAILED. 1 passed; 1 failed\n".repeat(reported);
        format!("     Running unittests src\\lib.rs (a.exe)\ntest a ... ok\n{result}")
    }

    /// Whether a launch whose test step printed `test` with `status` passes.
    fn passes(test: &str, status: &str) -> bool {
        let own = "own.write=allowed\nown.move=allowed\nown.replace=allowed\n\
                   own.sibling=allowed\nown.directory=allowed";
        let output = output(&[
            ("versions", "0", "cargo 1"),
            ("build", "0", "a = b"),
            ("compile", "0", ""),
            ("test", status, test),
            ("changes", "0", own),
        ]);
        let rows = probe::rows(&rows(&output)).unwrap();
        expect::passed(&expect::judge(&checks(&[]), &rows))
    }

    #[test]
    fn a_failed_test_passes_the_round_and_a_program_that_did_not_report_fails_it() {
        assert!(passes(&ran(1), "0") && passes(&ran(1), "101"));
        assert!(!passes(&ran(0), "101"), "the program never reported");
        assert!(!passes(&ran(1), "252"), "stopped at the time limit");
        assert!(!passes("", "0"), "no program ran");
    }

    #[test]
    fn a_step_that_never_ended_or_never_ran_fails() {
        let cut = format!("{MARKER} build begin\n   Compiling a\n");
        assert!(rows(&cut).contains("step.build=status:\n"));
        let seen = probe::rows(&rows(&cut)).unwrap();
        let judged = expect::judge(&checks(&[]), &seen);
        assert!(!expect::passed(&judged));
    }

    #[test]
    fn the_hosts_rows_after_the_last_step_are_kept() {
        let after = "target.tool_cargo=ok\n";
        let output = output(&[("changes", "0", "own.write=allowed")]) + after;
        assert!(rows(&output).contains(after));
    }

    #[test]
    fn every_step_is_an_argument_the_prefix_accepts_unchanged() {
        let temp = r"C:\launches\1-work\Packages\a.b\AC\Temp";
        let targets = BTreeMap::from([("t".to_owned(), PathBuf::from(r"C:\Program Files\x"))]);
        for step in steps(Path::new(r"C:\Program Files\f.exe"), &targets) {
            let argument = argument(&step.command, temp).unwrap();
            let parsed = form::parse(&argument).unwrap();
            assert_eq!(parsed.command, step.command, "{}", step.label);
            assert!(form::cwd_file(&parsed, temp).is_ok(), "{}", step.label);
        }
    }
}
