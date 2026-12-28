//! The repository's mirror on a Windows host (phase 8, step 8g): what the
//! runners make their launches' trees from.
//!
//! Only the supervisor's account may write the mirror, and only the
//! supervisor fetches from the remote. A fetch takes one branch or one
//! candidate ref, reads which commit it names, and keeps that commit under
//! a ref named after it ([`commit_ref`]). Such a ref never moves, and
//! nothing in the mirror is repacked or pruned, so what a runner is told to
//! take is there and stays what it was, whatever the remote does next. The
//! runner asks for the commit, not for a branch.
use super::candidates::{RemoteCandidates, plain_candidate};
use crate::service::interrupt::Interrupt;
use anyhow::{Context, Result, ensure};
use std::path::Path;
use uuid::Uuid;

/// The ref that keeps the commit `revision` in a mirror.
pub fn commit_ref(revision: &str) -> String {
    format!("refs/agentc/commits/{revision}")
}

/// Whether `name` is a branch name passed to Git: letters, digits and `-`,
/// `_`, `.`, `/`, not starting with a dash.
pub fn plain_branch(name: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "-_./".contains(c);
    !name.is_empty() && !name.starts_with('-') && !name.contains("..") && name.chars().all(allowed)
}

/// The mirror of one repository.
#[derive(Debug, Clone)]
pub struct Mirror {
    store: RemoteCandidates,
}

impl Mirror {
    /// The mirror at `path` of the repository at `url`, made when first
    /// needed. On an installed host the directory is the installer's and
    /// its owner is not the supervisor's account; its access list, not its
    /// owner, says who may write it.
    pub fn new(url: &str, path: &Path) -> Self {
        Self {
            store: RemoteCandidates::new(url, path).of_any_owner(),
        }
    }

    /// This mirror, running the Git program `git`.
    pub fn with_git(mut self, git: &Path) -> Self {
        self.store = self.store.with_git(git);
        self
    }

    /// This mirror, whose Git also looks for programs in `directory`.
    pub fn with_tools(mut self, directory: &Path) -> Self {
        self.store = self.store.with_tools(directory);
        self
    }

    /// This mirror, whose Git is killed once `interrupt` says to stop.
    pub fn interrupted_by(mut self, interrupt: Interrupt) -> Self {
        self.store = self.store.interrupted_by(interrupt);
        self
    }

    /// Takes `branch`'s newest commit from the remote and returns it.
    pub fn branch(&self, branch: &str) -> Result<String> {
        ensure!(
            plain_branch(branch),
            "{branch:?} is not a plain branch name"
        );
        let taken = self.take(&format!("refs/heads/{branch}"));
        taken.with_context(|| format!("take the branch {branch} into the mirror"))
    }

    /// Takes the candidate at `reference`, which must still be the commit
    /// `revision`.
    pub fn candidate(&self, reference: &str, revision: &str) -> Result<()> {
        ensure!(
            plain_candidate(reference),
            "{reference:?} is not a candidate ref"
        );
        let taken = self.take(reference);
        let taken = taken.context("take the candidate into the mirror")?;
        ensure!(
            taken == revision,
            "the candidate ref moved from {revision} to {taken}"
        );
        Ok(())
    }

    /// Fetches `reference` and keeps the commit it names. The ref it is
    /// fetched to is this fetch's own, so two at once do not meet, and is
    /// removed again.
    fn take(&self, reference: &str) -> Result<String> {
        self.prepare()?;
        let incoming = format!("refs/agentc/incoming/{}", Uuid::new_v4().simple());
        let kept = self.keep(reference, &incoming);
        let _ = self.store.git(&["update-ref", "-d", &incoming]);
        kept
    }

    /// Fetches `reference` to `incoming` and gives its commit its own ref.
    fn keep(&self, reference: &str, incoming: &str) -> Result<String> {
        self.store.fetch(reference, incoming)?;
        let named = format!("{incoming}^{{commit}}");
        let commit = self.store.git(&["rev-parse", "--verify", &named])?;
        let kept = commit_ref(&commit);
        self.store.git(&["update-ref", &kept, &commit])?;
        Ok(commit)
    }

    /// Makes the bare repository unless it is there, with Git's own
    /// upkeep off: a repack could delete a file a runner is reading. The
    /// settings are written each time, so a first run that stopped between
    /// the two leaves nothing half made.
    fn prepare(&self) -> Result<()> {
        self.store.prepare()?;
        for (key, value) in [("gc.auto", "0"), ("maintenance.auto", "false")] {
            self.store.git(&["config", "--local", key, value])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::super::launch_calls::submit::CANDIDATE_REFS;
    use super::*;
    use std::process::Command;

    /// Runs Git in `directory` and returns its trimmed output.
    fn git(directory: &Path, arguments: &[&str]) -> String {
        let identity = ["-c", "user.name=t", "-c", "user.email=t@example.invalid"];
        let mut command = Command::new("git");
        command
            .current_dir(directory)
            .args(identity)
            .args(arguments);
        let output = command.output().unwrap();
        assert!(output.status.success(), "git {arguments:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }

    /// Commits once more in `work` and pushes it to `reference` of the
    /// remote beside it; returns the commit.
    fn push(root: &Path, reference: &str) -> String {
        let work = root.join("work");
        if !work.exists() {
            git(root, &["init", "--bare", "--quiet", "remote.git"]);
            git(root, &["init", "--quiet", "work"]);
        }
        git(&work, &["commit", "--quiet", "--allow-empty", "-m", "c"]);
        let to = format!("+HEAD:{reference}");
        git(&work, &["push", "--quiet", "../remote.git", &to]);
        git(&work, &["rev-parse", "HEAD"])
    }

    /// The mirror of the remote in `root`.
    fn mirror(root: &Path) -> Mirror {
        let url = root.join("remote.git").display().to_string();
        Mirror::new(&url, &root.join("mirror.git"))
    }

    #[test]
    fn a_taken_commit_stays_under_its_own_ref_when_the_branch_moves() {
        let dir = tempfile::tempdir().unwrap();
        let first = push(dir.path(), "refs/heads/main");
        let mirror = mirror(dir.path());
        assert_eq!(mirror.branch("main").unwrap(), first);
        let second = push(dir.path(), "refs/heads/main");
        assert_eq!(mirror.branch("main").unwrap(), second);
        let at = dir.path().join("mirror.git");
        for commit in [&first, &second] {
            assert_eq!(&git(&at, &["rev-parse", &commit_ref(commit)]), commit);
        }
        let refs = git(&at, &["for-each-ref", "--format=%(refname)"]);
        assert_eq!(refs.lines().count(), 2, "only the commits' refs: {refs}");
        assert_eq!(git(&at, &["config", "gc.auto"]), "0");
    }

    #[test]
    fn a_candidate_is_taken_only_while_its_ref_names_that_commit() {
        let dir = tempfile::tempdir().unwrap();
        let reference = format!("{CANDIDATE_REFS}/t1/l1");
        let commit = push(dir.path(), &reference);
        let mirror = mirror(dir.path());
        mirror.candidate(&reference, &commit).unwrap();
        let moved = mirror.candidate(&reference, &"a".repeat(40)).unwrap_err();
        assert!(moved.to_string().contains("moved"), "{moved:#}");
        for bad in ["refs/heads/main", "--upload-pack=x"] {
            assert!(mirror.candidate(bad, &commit).is_err(), "{bad} was taken");
        }
    }

    #[test]
    fn only_plain_branches_that_exist_are_taken() {
        let dir = tempfile::tempdir().unwrap();
        push(dir.path(), "refs/heads/main");
        let mirror = mirror(dir.path());
        for bad in ["", "-x", "a b", "a;b", "a\nb", "a~1", "a/../b", "absent"] {
            assert!(mirror.branch(bad).is_err(), "{bad:?} was taken");
        }
        assert!(plain_branch("release/1.2_x"));
    }
}
