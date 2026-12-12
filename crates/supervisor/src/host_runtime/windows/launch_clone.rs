//! The clone a harness launch works in (phase 8, step 8d), made by the
//! launch's runner: a launch has no network, and only its runner may write
//! its directories.
//!
//! The runner clones from the one repository its own settings name, never
//! from a URL a request carries, and hardens the clone as a Linux launch's
//! is ([`crate::clone`]): no hooks, no file-system monitor, a dead push
//! URL. It sets the commit identity, because a launch's rules deny
//! `git config`, and records the commit the clone was made at as
//! [`BASE_REF`], which the launch's hand-in leaves out of its bundle.
//!
//! This is the unpinned minimum step 8d needs: Git is whatever `git` the
//! runner's `PATH` holds, and a repository that needs a credential to read
//! is not supported. Pinning and hardening beyond this are step 8g's.
use super::launch_submit::BASE_REF;
use crate::clone;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::Path;

use crate::service::coordinator::launch_calls::submit::CANDIDATE_REFS;

/// The name of an implementer launch's clone in its working directory.
pub const CLONE_DIR: &str = "clone";

/// The ref a candidate is fetched to in a reviewer's source tree.
const CANDIDATE_REF: &str = "refs/agentc/candidate";

/// What a clone is made at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum At {
    /// A branch's newest commit: an implementer's clone.
    Branch(String),
    /// A published candidate, which must still be the commit `revision`:
    /// a reviewer's source tree.
    Candidate { reference: String, revision: String },
}

/// One clone to make: `origin` at `at`, in `dest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub origin: Origin,
    pub at: At,
    pub dest: std::path::PathBuf,
}

/// Makes the clone `wanted` describes and returns the commit it was made
/// at: what the `windows-launch-clone` subcommand prints.
pub fn run(wanted: &Wanted) -> Result<String> {
    match &wanted.at {
        At::Branch(branch) => {
            let head = head_of(&wanted.origin, branch)?;
            create(&wanted.origin, &head, &wanted.dest)?;
            Ok(head)
        }
        At::Candidate {
            reference,
            revision,
        } => {
            candidate(&wanted.origin, (reference, revision), &wanted.dest)?;
            Ok(revision.clone())
        }
    }
}

/// Whether `reference` is a candidate ref of plain path characters.
fn plain_candidate(reference: &str) -> bool {
    let rest = reference.strip_prefix(CANDIDATE_REFS);
    let rest = rest.and_then(|rest| rest.strip_prefix('/'));
    rest.is_some_and(|rest| plain_branch(rest) && !rest.contains(".."))
}

/// Checks out the candidate at `reference`, which must be the commit
/// `revision`, in `dest`: a reviewer's source tree, which exists and is
/// empty. Only that ref's history is fetched, and nothing is configured:
/// the tree is read, never committed in. What is checked out is not yet
/// judged, so no filter, hook or setting of the host's Git is applied to
/// it ([`check_out`]).
pub fn candidate(origin: &Origin, (reference, revision): (&str, &str), dest: &Path) -> Result<()> {
    ensure!(
        plain_candidate(reference),
        "{reference:?} is not a candidate ref"
    );
    ensure!(is_commit_id(revision), "{revision:?} is not a commit id");
    std::fs::create_dir_all(dest).context("make the source tree")?;
    clone::git_output(dest, &["init", "--quiet", "."])?;
    let fetch = format!("+{reference}:{CANDIDATE_REF}");
    let quiet = ["fetch", "--no-tags", "--quiet", "--", &origin.url, &fetch];
    clone::git_output(dest, &quiet).context("fetch the candidate")?;
    let fetched = clone::git_output(dest, &["rev-parse", "--verify", CANDIDATE_REF])?;
    ensure!(
        fetched == revision,
        "the candidate ref moved from {revision} to {fetched}"
    );
    check_out(dest, revision)
}

/// Checks `revision` out in `tree` with the repository's own settings
/// only: the system's and the account's Git settings are not read, so a
/// filter the candidate's attributes name (Git LFS, which the system's
/// settings define and which would go to a server the candidate chose)
/// does not exist, and no hook runs.
fn check_out(tree: &Path, revision: &str) -> Result<()> {
    let mut git = std::process::Command::new("git");
    let quiet = ["-c", "core.hooksPath=", "-c", "core.fsmonitor=false"];
    git.current_dir(tree).args(quiet);
    git.args(["checkout", "--quiet", "--detach", revision]);
    git.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "NUL");
    let run = git.env("GIT_TERMINAL_PROMPT", "0").output();
    let output = run.context("run git")?;
    let said = String::from_utf8_lossy(&output.stderr);
    ensure!(output.status.success(), "git checkout: {}", said.trim());
    Ok(())
}

/// The repository a runner clones from and the identity its launches
/// commit as, all from the runner's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Origin {
    pub url: String,
    pub name: String,
    pub email: String,
}

/// Whether `text` is a full commit id: 40 or 64 lowercase hex digits.
pub fn is_commit_id(text: &str) -> bool {
    let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
    [40, 64].contains(&text.len()) && text.bytes().all(hex)
}

/// Whether `name` is a branch name this module passes to Git: letters,
/// digits and `-`, `_`, `.`, `/`, not starting with a dash.
fn plain_branch(name: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "-_./".contains(c);
    !name.is_empty() && !name.starts_with('-') && name.chars().all(allowed)
}

/// The commit `branch` names at `origin` now.
pub fn head_of(origin: &Origin, branch: &str) -> Result<String> {
    ensure!(
        plain_branch(branch),
        "{branch:?} is not a plain branch name"
    );
    let name = format!("refs/heads/{branch}");
    let listed = clone::git_output(Path::new("."), &["ls-remote", "--", &origin.url, &name]);
    let listed = listed.context("ask the repository for the branch")?;
    let commit = listed.split_whitespace().next().unwrap_or_default();
    ensure!(
        is_commit_id(commit),
        "the repository has no branch {branch}"
    );
    Ok(commit.to_owned())
}

/// Clones `origin` into `dest`, which must not exist, at the commit
/// `revision`, hardened, with the origin's identity and [`BASE_REF`].
pub fn create(origin: &Origin, revision: &str, dest: &Path) -> Result<()> {
    ensure!(is_commit_id(revision), "{revision:?} is not a commit id");
    clone::create(&origin.url, None, revision, dest)?;
    clone::set_identity(dest, &origin.name, &origin.email)?;
    clone::git_output(dest, &["update-ref", BASE_REF, revision]).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_full_lowercase_hex_ids_and_plain_branch_names_are_taken() {
        assert!(is_commit_id(&"a1".repeat(20)) && is_commit_id(&"0f".repeat(32)));
        for bad in [
            "",
            "abc",
            &"A1".repeat(20),
            &"g1".repeat(20),
            &"a".repeat(41),
        ] {
            assert!(!is_commit_id(bad), "{bad:?} was taken");
        }
        assert!(plain_branch("main") && plain_branch("release/1.2_x"));
        for bad in ["", "-x", "a b", "a;b", "a\nb", "a~1"] {
            assert!(!plain_branch(bad), "{bad:?} was taken");
        }
        let origin = Origin {
            url: "u".into(),
            name: "n".into(),
            email: "e".into(),
        };
        assert!(head_of(&origin, "--upload-pack=x").is_err());
        assert!(create(&origin, "main", Path::new("nowhere")).is_err());
    }
    /// Runs Git in `directory` and returns its trimmed output.
    fn git(directory: &Path, arguments: &[&str]) -> String {
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
        let mut command = std::process::Command::new("git");
        command
            .current_dir(directory)
            .args(identity)
            .args(arguments);
        let output = command.output().unwrap();
        assert!(output.status.success(), "git {arguments:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// A remote holding one commit at the candidate ref `<prefix>t1/l1`;
    /// returns its origin and the commit.
    fn published(root: &Path) -> (Origin, String) {
        let work = root.join("work");
        std::fs::create_dir_all(&work).unwrap();
        git(root, &["init", "--bare", "--quiet", "remote.git"]);
        git(&work, &["init", "--quiet", "."]);
        std::fs::write(work.join("change.txt"), "change").unwrap();
        git(&work, &["add", "change.txt"]);
        git(&work, &["commit", "--quiet", "-m", "change"]);
        let url = root.join("remote.git").display().to_string();
        let pushed = format!("HEAD:{CANDIDATE_REFS}/t1/l1");
        git(&work, &["push", "--quiet", &url, &pushed]);
        let origin = Origin {
            url,
            name: "n".into(),
            email: "e@example.invalid".into(),
        };
        (origin, git(&work, &["rev-parse", "HEAD"]))
    }

    #[test]
    fn a_reviewers_tree_is_the_candidate_only_while_its_ref_names_that_commit() {
        let dir = tempfile::tempdir().unwrap();
        let (origin, revision) = published(dir.path());
        let reference = format!("{CANDIDATE_REFS}/t1/l1");
        let tree = dir.path().join("source");
        std::fs::create_dir(&tree).unwrap();
        let at = At::Candidate {
            reference: reference.clone(),
            revision: revision.clone(),
        };
        let wanted = Wanted {
            origin: origin.clone(),
            at,
            dest: tree.clone(),
        };
        assert_eq!(run(&wanted).unwrap(), revision);
        assert_eq!(git(&tree, &["rev-parse", "HEAD"]), revision);
        assert!(
            tree.join("change.txt").is_file(),
            "the tree is not checked out"
        );
        let other = dir.path().join("other");
        let moved = candidate(&origin, (&reference, &"a".repeat(40)), &other).unwrap_err();
        assert!(moved.to_string().contains("moved"), "{moved:#}");
        for bad in [
            "refs/heads/main",
            "--upload-pack=x",
            &format!("{CANDIDATE_REFS}/a/../b"),
        ] {
            let refused = candidate(&origin, (bad, &revision), &dir.path().join("bad"));
            assert!(refused.is_err(), "{bad} was fetched");
        }
    }

    #[test]
    fn a_clone_request_names_a_branch_or_a_candidate() {
        let branch: At = serde_json::from_str(r#"{"branch":"main"}"#).unwrap();
        assert_eq!(branch, At::Branch("main".into()));
        let text = r#"{"candidate":{"reference":"r","revision":"c"}}"#;
        let named: At = serde_json::from_str(text).unwrap();
        let wanted = At::Candidate {
            reference: "r".into(),
            revision: "c".into(),
        };
        assert_eq!(named, wanted);
        assert!(serde_json::from_str::<At>(r#"{"url":"x"}"#).is_err());
    }
}
