//! What a launch's clone looks like to Git when its runner has made it, and
//! again just before the launch starts (phase 8, step 8g).
//!
//! A clone's `.git` directory decides what Git runs: its configuration can
//! name a hook directory, a file-system monitor, a filter or another
//! repository to borrow objects from. The runner makes that directory, and
//! nothing may change it before the launch's own processes work in it. So
//! the runner records every file in it once the clone is made ([`state`])
//! and refuses the start when anything there differs ([`unchanged`]).
//!
//! Files are read and hashed; Git is not run, because the repository is
//! exactly what is in doubt.
use crate::windows_installer::observed::PathState;
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Each file of a `.git` directory, objects left out, with its SHA-256.
pub type State = BTreeMap<String, String>;

/// The places in a `.git` directory where Git would find a program or a
/// setting the runner did not put there.
const FOREIGN: [&str; 4] = [
    "hooks",
    "config.worktree",
    r"info\attributes",
    r"objects\info\alternates",
];

/// What the clone at `tree` holds now. A hook, a second configuration, an
/// attributes file, borrowed objects or a link refuses it outright: the
/// runner makes none of them.
pub fn state(tree: &Path) -> Result<State> {
    let git = tree.join(".git");
    for name in FOREIGN {
        let path = git.join(name);
        let found = std::fs::symlink_metadata(&path).is_ok();
        ensure!(!found, "the clone holds {}", path.display());
    }
    let mut files = State::new();
    let mut waiting = vec![git.clone()];
    while let Some(path) = waiting.pop() {
        match super::installer::access::observe(text(&path)?)? {
            PathState::Directory { .. } => waiting.extend(entries(&git, &path)?),
            PathState::File { .. } => {
                let digest = super::installer::files::sha256(text(&path)?)?;
                let digest = digest.context("a file of the clone went away")?;
                let name = path.strip_prefix(&git).unwrap_or(&path);
                files.insert(name.display().to_string(), digest);
            }
            PathState::Link => bail!("the clone's {} is a link", path.display()),
            PathState::Missing => bail!("the clone has no {}", path.display()),
        }
    }
    Ok(files)
}

/// Refuses the clone at `tree` unless it is still as `recorded`.
pub fn unchanged(tree: &Path, recorded: &State) -> Result<()> {
    let now = state(tree)?;
    let names = recorded.keys().chain(now.keys());
    let mut changed: Vec<&str> = names
        .filter(|name| recorded.get(*name) != now.get(*name))
        .map(String::as_str)
        .collect();
    changed.sort_unstable();
    changed.dedup();
    ensure!(
        changed.is_empty(),
        "the clone's Git files changed since it was made: {}",
        changed.join(", ")
    );
    Ok(())
}

/// What is in `directory`, the object store of `git` left out: an object's
/// name is the hash of what it holds.
fn entries(git: &Path, directory: &Path) -> Result<Vec<PathBuf>> {
    let read = std::fs::read_dir(directory);
    let read = read.with_context(|| format!("list {}", directory.display()))?;
    let paths = read.map(|entry| Ok(entry?.path()));
    let paths: Vec<PathBuf> = paths.collect::<Result<_>>()?;
    let objects = git.join("objects");
    Ok(paths.into_iter().filter(|path| *path != objects).collect())
}

/// `path` as text.
fn text(path: &Path) -> Result<&str> {
    path.to_str().context("a path of the clone is not text")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A tree whose `.git` holds a configuration, a head and a ref.
    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let git = dir.path().join(".git");
        std::fs::create_dir_all(git.join(r"refs\heads")).unwrap();
        std::fs::create_dir_all(git.join(r"objects\info")).unwrap();
        for (name, held) in [("config", "[core]"), ("HEAD", "c"), (r"refs\heads\m", "c")] {
            std::fs::write(git.join(name), held).unwrap();
        }
        dir
    }

    #[test]
    fn a_clone_nobody_touched_is_unchanged_whatever_its_objects() {
        let dir = tree();
        let made = state(dir.path()).unwrap();
        assert_eq!(made.len(), 3, "{made:?}");
        std::fs::write(dir.path().join(r".git\objects\x"), "o").unwrap();
        unchanged(dir.path(), &made).unwrap();
    }

    #[test]
    fn a_changed_added_or_removed_git_file_is_named() {
        let dir = tree();
        let git = dir.path().join(".git");
        let made = state(dir.path()).unwrap();
        std::fs::write(git.join("config"), "[core]\nfsmonitor = x").unwrap();
        std::fs::write(git.join("new"), "x").unwrap();
        std::fs::remove_file(git.join("HEAD")).unwrap();
        let refused = unchanged(dir.path(), &made).unwrap_err().to_string();
        assert!(refused.ends_with("made: HEAD, config, new"), "{refused}");
    }

    #[test]
    fn a_planted_hook_and_every_other_foreign_file_refuse_the_clone() {
        for name in [
            r"hooks\post-commit",
            "config.worktree",
            r"info\attributes",
            r"objects\info\alternates",
        ] {
            let dir = tree();
            let made = state(dir.path()).unwrap();
            let path = dir.path().join(".git").join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, "x").unwrap();
            let refused = unchanged(dir.path(), &made).unwrap_err().to_string();
            assert!(refused.contains("the clone holds"), "{name}: {refused}");
        }
        assert!(state(Path::new(r"C:\no-such-tree")).is_err());
    }
}
