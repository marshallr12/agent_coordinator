//! The clones a runner makes for its harness launches (phase 8, step 8d).
//!
//! A clone copies a whole repository, which takes seconds or minutes,
//! and the runner service serves its pipe on one thread that may never
//! wait that long. So the runner starts each clone as a process of its
//! own, this program's `windows-launch-clone` ([`super::launch_clone`]),
//! and a client asks how it goes. The process runs as the runner's
//! account, outside every launch: it may read the mirror and write the
//! launch's directories, which the launch's own processes then work in.
//!
//! The repository and the commit identity come from the runner's own
//! configuration ([`CloneSettings`]); a request names only the launch and
//! one commit of the host's mirror.
use super::launch_clone::{At, Origin, is_commit_id};
use super::pinned::Pinned;
use crate::service::coordinator::candidates::path_with;
use anyhow::{Context, Result, bail, ensure};
use std::collections::BTreeMap;
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// The process creation flag that gives a console program no window.
const NO_WINDOW: u32 = 0x0800_0000;

/// What a runner clones and with which Git.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloneSettings {
    /// The repository and the identity launches commit as.
    pub origin: Origin,
    /// The directory holding `git.exe`, put first on the clone's `PATH`;
    /// `None` leaves the runner's own `PATH`.
    pub git_dir: Option<PathBuf>,
    /// The host's mirror of the repository, which the clones are made from.
    pub mirror: PathBuf,
    /// The pinned tools Git is one of, checked before it runs; `None`
    /// checks nothing, which only a test does.
    pub tools: Option<Pinned>,
}

/// The clones of one runner: at most one being made for each launch.
pub struct Clones {
    settings: Option<CloneSettings>,
    program: PathBuf,
    running: BTreeMap<String, Child>,
}

impl Clones {
    /// A runner's clones made as `settings` say by this program; with
    /// `None`, every clone is refused.
    pub fn new(settings: Option<CloneSettings>) -> Result<Self> {
        let program = std::env::current_exe().context("find this program")?;
        Ok(Self::run_by(settings, &program))
    }

    /// As [`Clones::new`], the clones made by `program`: a test's process
    /// is not the supervisor program.
    pub fn run_by(settings: Option<CloneSettings>, program: &Path) -> Self {
        Self {
            settings,
            program: program.to_owned(),
            running: BTreeMap::new(),
        }
    }

    /// Starts cloning the repository at `at` into `dest` for `launch`.
    pub fn start(&mut self, launch: &str, at: &At, dest: &Path) -> Result<()> {
        let settings = self
            .settings
            .as_ref()
            .context("this runner has no repository to clone")?;
        ensure!(
            !self.running.contains_key(launch),
            "launch {launch} is being cloned for"
        );
        let mut command = command(&self.program, settings, at, dest);
        let child = command.spawn().context("start the clone")?;
        self.running.insert(launch.to_owned(), child);
        Ok(())
    }

    /// How `launch`'s clone goes: `None` while it is being made, then,
    /// once, the commit it was made at. A clone that failed is an error
    /// saying why, also once.
    pub fn poll(&mut self, launch: &str) -> Result<Option<String>> {
        let child = self.running.get_mut(launch);
        let child = child.with_context(|| format!("no clone was started for launch {launch}"))?;
        if child.try_wait().context("ask after the clone")?.is_none() {
            return Ok(None);
        }
        let child = self
            .running
            .remove(launch)
            .expect("the clone was just found");
        let output = child
            .wait_with_output()
            .context("read the clone's answer")?;
        let said = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
        if !output.status.success() {
            bail!("the clone failed: {}", said(&output.stderr));
        }
        let base = said(&output.stdout);
        ensure!(is_commit_id(&base), "the clone named no commit");
        Ok(Some(base))
    }

    /// Ends the clone being made for `launch`, if one is.
    pub fn forget(&mut self, launch: &str) {
        if let Some(mut child) = self.running.remove(launch) {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

impl Drop for Clones {
    /// Ends every clone still being made.
    fn drop(&mut self) {
        for launch in self.running.keys().cloned().collect::<Vec<_>>() {
            self.forget(&launch);
        }
    }
}

/// The clone's command line: `program`'s `windows-launch-clone` with the
/// settings' repository and identity, no window and no input.
fn command(program: &Path, settings: &CloneSettings, at: &At, dest: &Path) -> Command {
    let origin = &settings.origin;
    let mut command = Command::new(program);
    command
        .arg("windows-launch-clone")
        .args(["--url", &origin.url]);
    command.args(["--name", &origin.name, "--email", &origin.email]);
    command.arg("--mirror").arg(&settings.mirror);
    if let Some(Pinned { tools, pins }) = &settings.tools {
        command.arg("--tools").arg(tools);
        command.arg("--tool-pins").arg(pins);
    }
    if let At::Base { branch, .. } = at {
        command.args(["--branch", branch]);
    }
    command.args(["--revision", at.revision()]);
    command.arg("--dest").arg(dest);
    if let Some(path) = path_with(&search(settings)) {
        command.env("PATH", path);
    }
    // Every Git call of the clone reads the repository's settings alone.
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "NUL");
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.creation_flags(NO_WINDOW);
    command
}

/// Where the clone looks for programs first: Git's directory, and the tools'
/// for the shell Git fetches from a directory through. A service's `PATH`
/// names neither.
fn search(settings: &CloneSettings) -> Vec<PathBuf> {
    let tools = settings.tools.as_ref().map(|pinned| pinned.tools.clone());
    settings.git_dir.iter().cloned().chain(tools).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What the tests' clones are made at.
    fn main() -> At {
        At::Base {
            branch: "main".into(),
            revision: "a".repeat(40),
        }
    }

    /// Settings naming a repository that is never reached.
    fn settings() -> CloneSettings {
        let origin = Origin {
            url: "https://example.invalid/r.git".into(),
            name: "n".into(),
            email: "e@example.invalid".into(),
        };
        CloneSettings {
            origin,
            git_dir: Some(PathBuf::from(r"C:\git\bin")),
            mirror: PathBuf::from(r"C:\m.git"),
            tools: Some(Pinned {
                tools: PathBuf::from(r"C:\t"),
                pins: PathBuf::from(r"C:\p.json"),
            }),
        }
    }

    #[test]
    fn the_command_names_the_settings_repository_and_puts_git_first() {
        let made = command(
            Path::new("p.exe"),
            &settings(),
            &main(),
            Path::new(r"C:\l\clone"),
        );
        let line: Vec<_> = made
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        let revision = "a".repeat(40);
        let wanted = [
            "windows-launch-clone",
            "--url",
            "https://example.invalid/r.git",
            "--name",
            "n",
            "--email",
            "e@example.invalid",
            "--mirror",
            r"C:\m.git",
            "--tools",
            r"C:\t",
            "--tool-pins",
            r"C:\p.json",
            "--branch",
            "main",
            "--revision",
            &revision,
            "--dest",
            r"C:\l\clone",
        ];
        assert_eq!(line, wanted);
        let path = made
            .get_envs()
            .find(|(name, _)| *name == "PATH")
            .unwrap()
            .1
            .unwrap();
        assert!(
            path.to_string_lossy().starts_with(r"C:\git\bin;"),
            "{path:?}"
        );
    }

    #[test]
    fn a_runner_without_a_repository_clones_nothing_and_knows_no_clone() {
        let mut none = Clones::run_by(None, Path::new("p.exe"));
        let refused = none.start("l1", &main(), Path::new("x")).unwrap_err();
        assert!(refused.to_string().contains("no repository"), "{refused}");
        assert!(
            none.poll("l1")
                .unwrap_err()
                .to_string()
                .contains("no clone was started")
        );
        none.forget("l1");
    }

    #[test]
    fn a_clone_that_fails_is_reported_once_with_what_it_said() {
        let shell = PathBuf::from(std::env::var("ComSpec").unwrap());
        let mut clones = Clones::run_by(Some(settings()), &shell);
        // The command interpreter takes the clone's arguments as a file to
        // run, finds none and exits with a failure.
        clones.start("l1", &main(), Path::new("x")).unwrap();
        assert!(
            clones.start("l1", &main(), Path::new("x")).is_err(),
            "two clones at once"
        );
        let failed = loop {
            match clones.poll("l1") {
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(50)),
                other => break other,
            }
        };
        assert!(failed.unwrap_err().to_string().contains("the clone failed"));
        assert!(clones.poll("l1").is_err(), "it was reported twice");
    }
}
