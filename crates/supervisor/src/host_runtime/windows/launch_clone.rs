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
use std::path::Path;

/// The name of an implementer launch's clone in its working directory.
pub const CLONE_DIR: &str = "clone";

/// One clone to make: `branch`'s newest commit at `origin`, in `dest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Wanted {
    pub origin: Origin,
    pub branch: String,
    pub dest: std::path::PathBuf,
}

/// Makes the clone `wanted` describes and returns the commit it was made
/// at: what the `windows-launch-clone` subcommand prints.
pub fn run(wanted: &Wanted) -> Result<String> {
    let head = head_of(&wanted.origin, &wanted.branch)?;
    create(&wanted.origin, &head, &wanted.dest)?;
    Ok(head)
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
}
