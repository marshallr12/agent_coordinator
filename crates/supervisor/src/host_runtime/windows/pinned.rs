//! This host's pinned tools (phase 8, step 8g): the tool tree and its
//! record, held to each other before a launch is admitted and before a
//! runner's clone runs Git. What is checked is
//! [`crate::windows_installer::tool_pins`]'s.
use super::installer::WindowsHost;
use crate::windows_installer::tool_pins::{Trusted, check_recorded};
use anyhow::{Context, Result};
use std::path::PathBuf;

/// The tool tree and the file that records it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pinned {
    pub tools: PathBuf,
    pub pins: PathBuf,
}

impl Pinned {
    /// Refuses unless the tree is the recorded one and only the system and
    /// the administrators can change it.
    pub fn check(&self) -> Result<()> {
        self.check_stepping(|| Ok(()))
    }

    /// As [`Pinned::check`], calling `step` before each object is looked at
    /// and each piece of a file is hashed. An error of `step` ends the
    /// check, which then refuses; nothing it says can admit a tree.
    pub fn check_stepping(&self, step: impl Fn() -> Result<()> + 'static) -> Result<()> {
        let tools = self.tools.to_str().context("the tools' path is not text")?;
        let pins = self.pins.to_str().context("the pins' path is not text")?;
        let trusted = Trusted::administrators();
        let host = WindowsHost::new()?.stepping(step);
        check_recorded(&host, tools, pins, &trusted)
    }
}

#[cfg(test)]
mod tests {
    use super::super::installer::reclaim;
    use super::super::installer::tokens::elevated;
    use super::*;
    use crate::windows_installer::pin_tools::tools_access;
    use crate::windows_installer::tool_pins::{problems, record};

    /// A tree below the program files' directory, which only administrators
    /// may replace, with the access list `pin-tools` gives it.
    fn secured() -> (tempfile::TempDir, Pinned) {
        let files = std::env::var("ProgramFiles").unwrap();
        let mut builder = tempfile::Builder::new();
        let dir = builder.prefix("agentc-pins-").tempdir_in(files).unwrap();
        let tools = dir.path().join("tools");
        std::fs::create_dir_all(tools.join("git")).unwrap();
        for name in ["sh.exe", r"git\git.exe"] {
            std::fs::write(tools.join(name), name).unwrap();
        }
        let left = reclaim::secure_tree(dir.path().to_str().unwrap(), &tools_access()).unwrap();
        assert!(left.is_empty(), "{left:?}");
        let pins = dir.path().join("tool-pins.json");
        (dir, Pinned { tools, pins })
    }

    /// Grants every user write access to `path` with Windows' own tool.
    fn open(path: &std::path::Path) {
        let mut icacls = std::process::Command::new("icacls");
        let grant = ["/grant", "*S-1-5-32-545:(W,DC)"];
        let granted = icacls.arg(path).args(grant).output().unwrap();
        assert!(granted.status.success(), "{granted:?}");
    }

    /// Does one kind of damage to `pinned`'s tree.
    fn damage(kind: &str, pinned: &Pinned) {
        let shell = pinned.tools.join("sh.exe");
        match kind {
            "bytes" => std::fs::write(&shell, "other").unwrap(),
            "file" => open(&shell),
            "directory" => open(&pinned.tools.join("git")),
            "above" => open(pinned.tools.parent().unwrap()),
            "extra" => std::fs::write(pinned.tools.join("x.dll"), "x").unwrap(),
            _ => {}
        }
    }

    #[test]
    fn a_real_tree_is_admitted_until_a_file_or_a_list_in_or_above_it_changes() {
        if !elevated().unwrap() {
            eprintln!("skipped: securing a tree needs elevation");
            return;
        }
        let (host, trusted) = (WindowsHost::new().unwrap(), Trusted::administrators());
        for kind in ["none", "bytes", "file", "directory", "above", "extra"] {
            let (_dir, pinned) = secured();
            let unpinned = pinned.check().unwrap_err().to_string();
            assert!(unpinned.contains("not pinned"), "{unpinned}");
            let tools = pinned.tools.to_str().unwrap();
            let pins = record(&host, tools, &trusted).unwrap();
            std::fs::write(&pinned.pins, pins.text().unwrap()).unwrap();
            pinned.check().unwrap();
            damage(kind, &pinned);
            let found = problems(&host, tools, &pins, &trusted).unwrap();
            assert_eq!(found.is_empty(), kind == "none", "{kind}: {found:?}");
            assert_eq!(pinned.check().is_ok(), kind == "none", "{kind}");
        }
    }
}
