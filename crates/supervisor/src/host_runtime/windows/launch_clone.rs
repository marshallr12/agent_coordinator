//! The clone a harness launch works in (phase 8, step 8d), made by the
//! launch's runner: a launch has no network, and only its runner may write
//! its directories.
//!
//! The runner takes one commit from the host's mirror
//! ([`crate::service::coordinator::mirror`], step 8g), never from the
//! remote and never from a place a request names: the request names the
//! commit, and the tree holds that commit and what it is built on, nothing
//! else. The objects are copied into the tree, so it borrows none of the
//! mirror's. It is hardened as a Linux launch's is ([`crate::clone`]): no
//! hooks, no file-system monitor, a dead push URL. An implementer's clone
//! also gets the commit identity, because a launch's rules deny `git
//! config`, and the commit as [`BASE_REF`], which the launch's hand-in
//! leaves out of its bundle.
//!
//! Before Git runs, the tools are held to their pins ([`super::pinned`]),
//! and Git reads neither the system's settings nor the account's.
use super::clone_progress::Teller;
use super::launch_submit::BASE_REF;
use super::pinned::Pinned;
use crate::clone;
use crate::service::coordinator::candidates::SENDER;
use crate::service::coordinator::mirror::{commit_ref, plain_branch};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// The name of an implementer launch's clone in its working directory.
pub const CLONE_DIR: &str = "clone";

/// The ref a candidate is fetched to in a reviewer's source tree.
pub const CANDIDATE_REF: &str = "refs/agentc/candidate";

/// What a clone is made at: always one commit of the mirror.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum At {
    /// The commit `branch` named when the supervisor took it into the
    /// mirror: an implementer's clone.
    Base { branch: String, revision: String },
    /// A published candidate, which the supervisor saw to be the commit
    /// `revision`: a reviewer's source tree.
    Candidate { reference: String, revision: String },
}

impl At {
    /// The commit.
    pub fn revision(&self) -> &str {
        match self {
            Self::Base { revision, .. } | Self::Candidate { revision, .. } => revision,
        }
    }
}

/// One tree to make: the commit `revision` of `mirror`, in `dest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub origin: Origin,
    /// The host's mirror of the origin.
    pub mirror: PathBuf,
    /// The tools Git is one of; `None` runs whatever `git` the `PATH` has,
    /// which only a test does.
    pub tools: Option<Pinned>,
    /// The branch an implementer's clone is made for; `None` makes a
    /// reviewer's source tree.
    pub branch: Option<String>,
    pub revision: String,
    pub dest: PathBuf,
}

/// Makes the tree `wanted` describes and returns the commit it was made
/// at: what the `windows-launch-clone` subcommand prints, after the lines
/// that say how far it is ([`super::clone_progress`]).
pub fn run(wanted: &Wanted) -> Result<String> {
    let teller = Rc::new(Teller::default());
    if let Some(tools) = &wanted.tools {
        let steps = teller.clone();
        let step = move || {
            steps.step();
            Ok(())
        };
        tools.check_stepping(step).context("Git is not run")?;
    }
    teller.git();
    let (from, at) = ((&wanted.origin, &*wanted.mirror), &*wanted.revision);
    match &wanted.branch {
        Some(branch) => create(from, (branch, at), &wanted.dest)?,
        None => candidate(from, at, &wanted.dest)?,
    }
    Ok(wanted.revision.clone())
}

/// Checks out the candidate `revision` in `dest`: a reviewer's source
/// tree, which exists and is empty. It is read, never committed in, so it
/// gets no identity.
pub fn candidate(from: (&Origin, &Path), revision: &str, dest: &Path) -> Result<()> {
    take(from, revision, CANDIDATE_REF, dest)
}

/// Makes the repository in `dest`, hardened, with the one commit
/// `revision` of the mirror at the ref `to`, and checks it out.
fn take((origin, mirror): (&Origin, &Path), revision: &str, to: &str, dest: &Path) -> Result<()> {
    ensure!(is_commit_id(revision), "{revision:?} is not a commit id");
    std::fs::create_dir_all(dest).context("make the tree")?;
    // No template: the host's own would bring files nobody asked for.
    git(dest, &["init", "--quiet", "--template=", "."])?;
    configure(origin, dest)?;
    fetch(mirror, revision, to, dest).context("take the commit from the mirror")?;
    git(dest, &["checkout", "--quiet", "--detach", revision])?;
    let head = git(dest, &["rev-parse", "HEAD"])?;
    ensure!(head == revision, "the tree is at {head}, not {revision}");
    Ok(())
}

/// Copies the commit `revision` and what it is built on from `mirror` to
/// the ref `to` of the repository in `dest`. The mirror belongs to the
/// supervisor's account and not to this one, so Git is told to trust it.
fn fetch(mirror: &Path, revision: &str, to: &str, dest: &Path) -> Result<()> {
    let mirror = mirror.to_str().context("the mirror's path is not text")?;
    let trusted = format!("safe.directory={}", mirror.replace('\\', "/"));
    let fetched = format!("+{}:{to}", commit_ref(revision));
    let quiet = ["fetch", "--no-tags", "--no-write-fetch-head", "--quiet"];
    let from = [SENDER, "--", mirror, &fetched];
    git(dest, &[&["-c", &trusted], &quiet[..], &from].concat()).map(drop)
}

/// The tree's own settings: the hardening, files checked out as they were
/// committed, and the origin's real address, which the build and the
/// coordinator's CLI read.
fn configure(origin: &Origin, dest: &Path) -> Result<()> {
    let url = origin.url.as_str();
    ensure!(
        !url.is_empty() && !url.starts_with('-'),
        "{url:?} is not a repository"
    );
    let own = [("core.autocrlf", "false"), ("remote.origin.url", url)];
    for (key, value) in clone::hardening().into_iter().chain(own) {
        git(dest, &["config", "--local", key, value])?;
    }
    Ok(())
}

/// Runs Git in `tree` with the repository's own settings only: the
/// system's and the account's are not read, so a filter the candidate's
/// attributes name (Git LFS, which the system's settings define and which
/// would go to a server the candidate chose) does not exist, and no hook
/// runs. Returns its trimmed output.
fn git(tree: &Path, arguments: &[&str]) -> Result<String> {
    let mut git = std::process::Command::new("git");
    let quiet = ["-c", "core.hooksPath=", "-c", "core.fsmonitor=false"];
    git.current_dir(tree).args(quiet).args(arguments);
    git.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "NUL")
        .env("GIT_TERMINAL_PROMPT", "0");
    let output = git.output().context("run git")?;
    let said = String::from_utf8_lossy(&output.stderr);
    ensure!(
        output.status.success(),
        "git {}: {}",
        arguments.join(" "),
        said.trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// The repository a runner's clones name as their origin and the identity
/// its launches commit as, all from the runner's settings.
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

/// Makes an implementer's clone in `dest`, which must not exist, at the
/// commit `revision` that `branch` named: the branch is the clone's
/// `origin/<branch>`, the identity is the origin's, and [`BASE_REF`] is the
/// commit.
pub fn create(from: (&Origin, &Path), (branch, revision): (&str, &str), dest: &Path) -> Result<()> {
    ensure!(
        plain_branch(branch),
        "{branch:?} is not a plain branch name"
    );
    ensure!(!dest.exists(), "{} already exists", dest.display());
    let to = format!("refs/remotes/origin/{branch}");
    take(from, revision, &to, dest)?;
    let origin = from.0;
    clone::set_identity(dest, &origin.name, &origin.email)?;
    git(dest, &["update-ref", BASE_REF, revision])?;
    clone::exclude_checkout(dest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::coordinator::mirror::Mirror;

    /// Runs Git in `directory`, with an identity and no hardening of this
    /// module's, and returns its trimmed output.
    fn plain(directory: &Path, arguments: &[&str]) -> String {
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

    /// A remote whose `main` has two commits, and the host's mirror of its
    /// newest: the origin, the mirror and the two commits.
    fn mirrored(root: &Path) -> (Origin, PathBuf, [String; 2]) {
        let work = root.join("work");
        plain(root, &["init", "--bare", "--quiet", "remote.git"]);
        plain(root, &["init", "--quiet", "work"]);
        let to = "+HEAD:refs/heads/main";
        let commits = ["base.txt", "change.txt"].map(|name| {
            std::fs::write(work.join(name), "line\n").unwrap();
            plain(&work, &["add", name]);
            plain(&work, &["commit", "--quiet", "-m", name]);
            plain(&work, &["push", "--quiet", "../remote.git", to]);
            plain(&work, &["rev-parse", "HEAD"])
        });
        let origin = Origin {
            url: root.join("remote.git").display().to_string(),
            name: "n".into(),
            email: "e@example.invalid".into(),
        };
        let mirror = root.join("mirror.git");
        let taken = Mirror::new(&origin.url, &mirror).branch("main").unwrap();
        assert_eq!(taken, commits[1]);
        (origin, mirror, commits)
    }

    /// What the runner's child is asked for.
    fn wanted(root: &Path, branch: Option<&str>) -> Wanted {
        let (origin, mirror, commits) = mirrored(root);
        Wanted {
            origin,
            mirror,
            tools: None,
            branch: branch.map(str::to_owned),
            revision: commits[1].clone(),
            dest: root.join("tree"),
        }
    }

    #[test]
    fn only_full_lowercase_hex_ids_and_plain_branches_are_cloned() {
        assert!(is_commit_id(&"a1".repeat(20)) && is_commit_id(&"0f".repeat(32)));
        let (upper, other, long) = ("A1".repeat(20), "g1".repeat(20), "a".repeat(41));
        for bad in ["", "abc", &upper, &other, &long] {
            assert!(!is_commit_id(bad), "{bad:?} was taken");
        }
        let dir = tempfile::tempdir().unwrap();
        let (origin, mirror, commits) = mirrored(dir.path());
        let (from, dest) = ((&origin, &*mirror), dir.path().join("x"));
        assert!(create(from, ("main", "main"), &dest).is_err());
        assert!(create(from, ("-x", &commits[1]), &dest).is_err());
        assert!(!dest.exists());
    }

    #[test]
    fn an_implementers_clone_holds_the_base_revision_and_nothing_else_of_the_remote() {
        let dir = tempfile::tempdir().unwrap();
        let wanted = wanted(dir.path(), Some("main"));
        assert_eq!(run(&wanted).unwrap(), wanted.revision);
        let tree = &wanted.dest;
        for name in ["HEAD", BASE_REF, "refs/remotes/origin/main"] {
            assert_eq!(plain(tree, &["rev-parse", name]), wanted.revision, "{name}");
        }
        let refs = plain(tree, &["for-each-ref", "--format=%(refname)"]);
        assert_eq!(refs.lines().count(), 2, "{refs}");
        assert_eq!(plain(tree, &["status", "--porcelain"]), "");
        let held = std::fs::read(tree.join("change.txt")).unwrap();
        assert_eq!(held, b"line\n", "the file is not as it was committed");
        let url = plain(tree, &["config", "--local", "remote.origin.url"]);
        assert_eq!(url, wanted.origin.url);
        let email = plain(tree, &["config", "--local", "user.email"]);
        assert_eq!(email, "e@example.invalid");
        assert!(clone::hardening_problems(tree).unwrap().is_empty());
        super::super::tree_state::state(tree).unwrap();
        assert!(run(&wanted).is_err(), "a second clone in the same place");
    }

    #[test]
    fn a_planted_hook_does_not_run_and_a_raw_push_fails_at_its_address() {
        let dir = tempfile::tempdir().unwrap();
        let wanted = wanted(dir.path(), Some("main"));
        run(&wanted).unwrap();
        let hooks = wanted.dest.join(r".git\hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let hook = "#!/bin/sh\necho ran > hook-ran\n";
        std::fs::write(hooks.join("post-commit"), hook).unwrap();
        let commit = ["commit", "--quiet", "--allow-empty", "-m", "x"];
        let ran = wanted.dest.join("hook-ran");
        plain(&wanted.dest, &commit);
        assert!(!ran.exists(), "the planted hook ran");
        let theirs = ["-c", "core.hooksPath=.git/hooks"];
        plain(&wanted.dest, &[&theirs[..], &commit].concat());
        assert!(ran.exists(), "the control: this hook can run at all");
        let mut push = std::process::Command::new("git");
        push.current_dir(&wanted.dest);
        let pushed = push.args(["push", "origin", "HEAD:refs/heads/x"]).output();
        let pushed = pushed.unwrap();
        let said = String::from_utf8_lossy(&pushed.stderr);
        assert!(
            !pushed.status.success() && said.contains("'disabled'"),
            "{said}"
        );
    }

    #[test]
    fn a_reviewers_tree_is_the_candidate_commit_alone() {
        let dir = tempfile::tempdir().unwrap();
        let wanted = wanted(dir.path(), None);
        std::fs::create_dir(&wanted.dest).unwrap();
        assert_eq!(run(&wanted).unwrap(), wanted.revision);
        let refs = plain(&wanted.dest, &["for-each-ref", "--format=%(refname)"]);
        assert_eq!(refs, CANDIDATE_REF);
        assert!(wanted.dest.join("change.txt").is_file());
        super::super::tree_state::state(&wanted.dest).unwrap();
    }

    #[test]
    fn a_commit_the_mirror_was_never_told_to_take_is_not_cloned() {
        let dir = tempfile::tempdir().unwrap();
        let (origin, mirror, commits) = mirrored(dir.path());
        let from = (&origin, &*mirror);
        // The older commit's objects are in the mirror; no ref names it.
        for revision in [&commits[0], &"a".repeat(40)] {
            let refused = candidate(from, revision, &dir.path().join("t"));
            let refused = format!("{:#}", refused.unwrap_err());
            assert!(refused.contains("from the mirror"), "{refused}");
        }
    }

    #[test]
    fn a_tool_tree_that_is_not_pinned_stops_the_clone_before_git_runs() {
        let dir = tempfile::tempdir().unwrap();
        let mut wanted = wanted(dir.path(), Some("main"));
        wanted.tools = Some(Pinned {
            tools: dir.path().join("tools"),
            pins: dir.path().join("tool-pins.json"),
        });
        let refused = format!("{:#}", run(&wanted).unwrap_err());
        let named = refused.contains("Git is not run") && refused.contains("not pinned");
        assert!(named, "{refused}");
        assert!(!wanted.dest.exists());
    }

    #[test]
    fn a_clone_request_names_one_commit() {
        let text = r#"{"base":{"branch":"main","revision":"c"}}"#;
        let base: At = serde_json::from_str(text).unwrap();
        assert_eq!(base.revision(), "c");
        let text = r#"{"candidate":{"reference":"r","revision":"d"}}"#;
        let named: At = serde_json::from_str(text).unwrap();
        assert_eq!(named.revision(), "d");
        for bad in [r#"{"branch":"main"}"#, r#"{"url":"x"}"#] {
            assert!(serde_json::from_str::<At>(bad).is_err(), "{bad}");
        }
    }
}
