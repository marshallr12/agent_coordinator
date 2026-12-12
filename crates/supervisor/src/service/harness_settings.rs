//! The `[windows_supervisor.harness]` table (phase 8, step 8d): whether a
//! coordinator's launches run the provider harness, and where its parts
//! are.
//!
//! Every entry has a default, so `enabled = true` alone turns the harness
//! on for an installation laid out as the defaults say. The table is the
//! owner's: the installer does not write it. Both the supervisor and the
//! runner services read it, the supervisor to plan launches and read
//! candidates, a runner to make its launches' clones.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// The `[windows_supervisor.harness]` table. Off unless `enabled`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct HarnessSettings {
    /// Whether a coordinator's launches run the provider harness and not
    /// the fixture command. While it is false nothing else here is read.
    pub enabled: bool,
    /// The directory holding the harness, the shells and a copy of this
    /// program, which every launch may read and run.
    pub tools_dir: PathBuf,
    /// Where the runners make launch directories. Git reads the
    /// attributes of every directory above a repository, and a launch may
    /// read those of nothing below `C:\ProgramData` or `C:\Users`, so this
    /// is a directory of the drive's root that less-privileged packages
    /// may read the attributes of.
    pub launch_root: PathBuf,
    /// The directory holding `git.exe` and the libraries it loads. It is
    /// on every launch's `PATH`, a runner clones with it and the
    /// supervisor reads candidates with it.
    pub git_dir: PathBuf,
    /// The workstation the launches' coordinator sessions are connected
    /// from, and their clones registered on. Empty: this computer's name.
    pub workstation: String,
    /// The name and email an implementer launch's commits carry.
    pub author_name: String,
    pub author_email: String,
}

impl Default for HarnessSettings {
    fn default() -> Self {
        // Whole literals, as for the other tables' defaults.
        Self {
            enabled: false,
            tools_dir: PathBuf::from(r"C:\Program Files\agentc\tools"),
            launch_root: PathBuf::from(r"C:\agentc-launches"),
            git_dir: PathBuf::from(r"C:\Program Files\agentc\tools\git\bin"),
            workstation: String::new(),
            author_name: "agentc implementer".into(),
            author_email: "agentc-implementer@agentc.invalid".into(),
        }
    }
}

impl HarnessSettings {
    /// Refuses an enabled harness whose directories are not absolute or
    /// whose identity Git would not take as one.
    pub fn validate(&self) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        for (name, path) in self.directories() {
            ensure!(
                absolute(path),
                "windows_supervisor.harness.{name} must be an absolute path"
            );
        }
        for (name, text) in [
            ("author_name", &self.author_name),
            ("author_email", &self.author_email),
        ] {
            let plain = !text.is_empty() && !text.starts_with('-') && !text.contains(['\n', '\r']);
            ensure!(
                plain,
                "windows_supervisor.harness.{name} is not a plain line of text"
            );
        }
        Ok(())
    }

    /// The table's directories, each with its entry's name.
    fn directories(&self) -> [(&'static str, &Path); 3] {
        [
            ("tools_dir", &self.tools_dir),
            ("launch_root", &self.launch_root),
            ("git_dir", &self.git_dir),
        ]
    }

    /// The Git program.
    pub fn git(&self) -> PathBuf {
        self.git_dir.join("git.exe")
    }

    /// The workstation name: the configured one, or this computer's.
    pub fn workstation(&self) -> String {
        if !self.workstation.is_empty() {
            return self.workstation.clone();
        }
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "windows-host".to_owned())
    }
}

/// Whether `path` is absolute on a Windows host. The table always names
/// Windows directories, and a Linux build (which parses the same file and
/// runs the same tests) does not take `C:\tools` as absolute, so the drive
/// form is recognized by its text there.
fn absolute(path: &Path) -> bool {
    let text = path.to_string_lossy();
    let drive =
        matches!(text.as_bytes(), [letter, b':', b'\\' | b'/', ..] if letter.is_ascii_alphabetic());
    path.is_absolute() || drive
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_defaults_are_valid_enabled_and_a_relative_directory_or_an_option_like_name_is_not() {
        let enabled = || HarnessSettings {
            enabled: true,
            ..HarnessSettings::default()
        };
        enabled().validate().unwrap();
        let relative = HarnessSettings {
            launch_root: "launches".into(),
            ..enabled()
        };
        assert!(
            relative
                .validate()
                .unwrap_err()
                .to_string()
                .contains("launch_root")
        );
        let option = HarnessSettings {
            author_name: "-c".into(),
            ..enabled()
        };
        assert!(
            option
                .validate()
                .unwrap_err()
                .to_string()
                .contains("author_name")
        );
        let off = HarnessSettings {
            launch_root: "launches".into(),
            ..HarnessSettings::default()
        };
        off.validate().unwrap();
    }

    #[test]
    fn the_workstation_is_the_configured_name_or_this_computers() {
        let named = HarnessSettings {
            workstation: "host-7".into(),
            ..HarnessSettings::default()
        };
        assert_eq!(named.workstation(), "host-7");
        assert!(!HarnessSettings::default().workstation().is_empty());
        // Compared as text: a Linux build joins with `/`.
        let git = HarnessSettings::default().git();
        assert!(git.starts_with(r"C:\Program Files\agentc\tools\git\bin"));
        assert_eq!(git.file_name().unwrap(), "git.exe");
    }
}
