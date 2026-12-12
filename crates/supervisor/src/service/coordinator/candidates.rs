//! Reading a launch's published candidate from the remote (phase 8, step
//! 8d), for the host's recording of a submission
//! ([`super::launch_calls::submit`]).
//!
//! The host never takes a commit or a tree from a launch. It fetches the
//! launch's own candidate ref from the project's repository into a bare
//! repository of its own, reads the commit and its tree there, and checks
//! that the commit is built on the commit the launch's clone was made at.
//! The fetched ref is removed again; its objects stay, so the next fetch
//! brings only what is new.
//!
//! Git is whatever `git` the supervisor's `PATH` holds, and the repository
//! must be readable without a credential: the unpinned minimum of step 8d.
use super::launch_calls::submit::CANDIDATE_REFS;
use super::launch_calls::{Candidates, Published};
use crate::clone::git_output;
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};

/// The ref a candidate is fetched to in the host's repository.
const FETCHED: &str = "refs/agentc/fetched";

/// Candidates read from the repository at `url` into the bare repository
/// `store`, which is made when first needed.
#[derive(Debug, Clone)]
pub struct RemoteCandidates {
    url: String,
    store: PathBuf,
}

impl RemoteCandidates {
    /// A reader of `url`'s candidates keeping what it fetches in `store`.
    pub fn new(url: &str, store: &Path) -> Self {
        Self {
            url: url.to_owned(),
            store: store.to_owned(),
        }
    }

    /// Makes the bare repository unless it is there.
    fn prepared(&self) -> Result<&Path> {
        if !self.store.join("HEAD").is_file() {
            std::fs::create_dir_all(&self.store).context("make the candidate store")?;
            git_output(&self.store, &["init", "--bare", "--quiet", "."])?;
        }
        Ok(&self.store)
    }

    /// Fetches `reference` and reads what it names, built on `base`.
    fn read(&self, reference: &str, base: &str) -> Result<Published> {
        let store = self.prepared()?;
        let fetch = format!("+{reference}:{FETCHED}");
        let quiet = [
            "fetch",
            "--no-tags",
            "--no-write-fetch-head",
            "--quiet",
            "--",
        ];
        git_output(store, &[&quiet[..], &[&self.url, &fetch]].concat())?;
        let id = |what: &str| git_output(store, &["rev-parse", "--verify", what]);
        let revision = id(&format!("{FETCHED}^{{commit}}"))?;
        let tree = id(&format!("{FETCHED}^{{tree}}"))?;
        ensure!(revision != base, "the candidate is the clone's own commit");
        let built_on = ["merge-base", "--is-ancestor", base, &revision];
        git_output(store, &built_on).context("the candidate is not built on the clone's commit")?;
        Ok(Published { revision, tree })
    }
}

/// Whether `reference` is a candidate ref made of plain path characters,
/// so that it can be passed to Git as a refspec.
fn plain_candidate(reference: &str) -> bool {
    let allowed = |c: char| c.is_ascii_alphanumeric() || "-_./".contains(c);
    let rest = reference
        .strip_prefix(CANDIDATE_REFS)
        .and_then(|r| r.strip_prefix('/'));
    rest.is_some_and(|rest| !rest.is_empty() && !rest.contains("..") && rest.chars().all(allowed))
}

impl Candidates for RemoteCandidates {
    /// Reads `reference` from the remote; the fetched ref is removed
    /// whether or not the read succeeds.
    fn published(&self, reference: &str, base: &str) -> Result<Published> {
        ensure!(
            plain_candidate(reference),
            "{reference:?} is not a candidate ref"
        );
        let hex = |b: u8| b.is_ascii_digit() || (b'a'..=b'f').contains(&b);
        ensure!(
            base.len() >= 40 && base.bytes().all(hex),
            "{base:?} is not a commit id"
        );
        let read = self.read(reference, base);
        let _ = git_output(&self.store, &["update-ref", "-d", FETCHED]);
        read
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    /// Runs Git in `directory` with a fixed identity and returns its
    /// trimmed output.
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

    /// Commits a file named `name` in `checkout` and returns the commit.
    fn commit(checkout: &Path, name: &str) -> String {
        std::fs::write(checkout.join(name), name).unwrap();
        git(checkout, &["add", name]);
        git(checkout, &["commit", "--quiet", "-m", name]);
        git(checkout, &["rev-parse", "HEAD"])
    }

    /// A remote with a base commit, a candidate built on it at
    /// `<refs>/t1/l1`, and an unrelated commit at `<refs>/t1/l2`. Returns
    /// the remote, the base, and the candidate with its tree.
    fn remote(root: &Path) -> (PathBuf, String, Published) {
        let (bare, work) = (root.join("remote.git"), root.join("work"));
        std::fs::create_dir_all(&work).unwrap();
        git(root, &["init", "--bare", "--quiet", "remote.git"]);
        git(&work, &["init", "--quiet", "."]);
        let base = commit(&work, "base.txt");
        let revision = commit(&work, "feature.txt");
        let tree = git(&work, &["rev-parse", "HEAD^{tree}"]);
        git(&work, &["checkout", "--quiet", "--orphan", "other"]);
        let other = commit(&work, "other.txt");
        let url = bare.to_str().unwrap();
        let pushed = [
            format!("{revision}:{CANDIDATE_REFS}/t1/l1"),
            format!("{other}:{CANDIDATE_REFS}/t1/l2"),
        ];
        git(&work, &["push", "--quiet", url, &pushed[0], &pushed[1]]);
        (bare, base, Published { revision, tree })
    }

    #[test]
    fn a_candidate_is_read_from_its_ref_only_when_it_is_built_on_the_base() {
        let dir = tempfile::tempdir().unwrap();
        let (bare, base, candidate) = remote(dir.path());
        let reader = RemoteCandidates::new(bare.to_str().unwrap(), &dir.path().join("store"));
        let own = format!("{CANDIDATE_REFS}/t1/l1");
        assert_eq!(reader.published(&own, &base).unwrap(), candidate);
        assert_eq!(
            reader.published(&own, &base).unwrap(),
            candidate,
            "a second read"
        );
        let unrelated = reader.published(&format!("{CANDIDATE_REFS}/t1/l2"), &base);
        assert!(unrelated.unwrap_err().to_string().contains("not built on"));
        assert!(
            reader
                .published(&format!("{CANDIDATE_REFS}/t1/none"), &base)
                .is_err()
        );
        assert!(
            reader.published(&own, &candidate.revision).is_err(),
            "its own base"
        );
        let left = git(&dir.path().join("store"), &["for-each-ref"]);
        assert!(left.is_empty(), "the store keeps refs: {left}");
    }

    #[test]
    fn only_a_plain_candidate_ref_and_a_commit_id_reach_git() {
        let reader = RemoteCandidates::new("unused", Path::new("unused"));
        let base = "a".repeat(40);
        for reference in [
            "refs/heads/main",
            "--upload-pack=x",
            &format!("{CANDIDATE_REFS}/"),
            &format!("{CANDIDATE_REFS}/t/../x"),
            &format!("{CANDIDATE_REFS}/t:refs/heads/main"),
        ] {
            assert!(
                reader.published(reference, &base).is_err(),
                "{reference} was read"
            );
        }
        let own = format!("{CANDIDATE_REFS}/t1/l1");
        assert!(
            reader.published(&own, "main").is_err(),
            "a branch name was taken"
        );
    }
}
