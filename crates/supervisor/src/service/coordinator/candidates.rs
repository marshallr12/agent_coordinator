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
//! Git is the program the reader is given (`git` on the supervisor's
//! `PATH` unless a setting names one), and the repository must be readable
//! without a credential: the unpinned minimum of step 8d. Git may neither
//! prompt nor ask a credential helper, and gives up on a transfer that
//! stalls for [`STALL_SECONDS`], so that an unreachable remote ends as a
//! refusal while the launch still waits for its answer.
use super::launch_calls::submit::CANDIDATE_REFS;
use super::launch_calls::{Candidates, Published};
use crate::service::interrupt::{Interrupt, Limit};
use anyhow::{Context, Result, bail, ensure};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

/// Clean clones of one repository at `branch`, for the CLI's check of a
/// candidate before a review is claimed.
#[derive(Debug, Clone)]
pub struct CleanClones {
    pub reader: RemoteCandidates,
    pub branch: String,
}

impl super::reviews::Checkouts for CleanClones {
    fn make(&self, dest: &Path) -> Result<()> {
        self.reader.clean_clone(&self.branch, dest)
    }
}

/// The ref a candidate is fetched to in the host's repository.
const FETCHED: &str = "refs/agentc/fetched";
/// How long a short step inside the store may still take after a stop.
const LOCAL_GIT: Duration = Duration::from_secs(5);
/// How long a transfer may stall before Git gives up on it.
const STALL_SECONDS: &str = "30";

/// Candidates read from the repository at `url` into the bare repository
/// `store`, which is made when first needed.
#[derive(Debug, Clone)]
pub struct RemoteCandidates {
    url: String,
    store: PathBuf,
    git: PathBuf,
    /// Directories Git finds its own helpers' libraries and a shell in,
    /// before the `PATH` of this process.
    path: Vec<PathBuf>,
    /// Whether the store may belong to another account.
    any_owner: bool,
    /// Ends a running Git when the service is to end.
    interrupt: Interrupt,
}

/// What a fetch from a directory runs at the other end: Git itself, since
/// the host's tools have no program of that side's own name.
pub(crate) const SENDER: &str = "--upload-pack=git upload-pack";

/// This process's `PATH` with `first` before everything else.
pub(crate) fn path_with(first: &[PathBuf]) -> Option<OsString> {
    let rest = std::env::var_os("PATH").unwrap_or_default();
    let all = first.iter().cloned().chain(std::env::split_paths(&rest));
    std::env::join_paths(all).ok()
}

impl RemoteCandidates {
    /// A reader of `url`'s candidates keeping what it fetches in `store`.
    pub fn new(url: &str, store: &Path) -> Self {
        Self {
            url: url.to_owned(),
            store: store.to_owned(),
            git: PathBuf::from("git"),
            path: Vec::new(),
            any_owner: false,
            interrupt: Interrupt::default(),
        }
    }

    /// This reader, whose Git is killed once `interrupt` says to stop. What
    /// a killed fetch had written stays in the store as a file no ref names.
    pub fn interrupted_by(mut self, interrupt: Interrupt) -> Self {
        self.interrupt = interrupt;
        self
    }

    /// This reader, running the Git program `git` with its directory first
    /// on its `PATH`: the program that fetches over HTTPS is in another
    /// directory and finds its libraries only there. A service's own `PATH`
    /// names neither.
    pub fn with_git(mut self, git: &Path) -> Self {
        self.git = git.to_owned();
        let directory = git.parent().filter(|d| !d.as_os_str().is_empty());
        self.path = directory.into_iter().map(Path::to_owned).collect();
        self
    }

    /// This reader, whose Git also looks for programs in `directory`: the
    /// shell a fetch from a directory needs.
    pub fn with_tools(mut self, directory: &Path) -> Self {
        self.path.push(directory.to_owned());
        self
    }

    /// This reader, whose store may belong to another account. Git works in
    /// no such repository that it finds for itself, so it is told which one
    /// it works in and looks for none.
    pub(super) fn of_any_owner(mut self) -> Self {
        self.any_owner = true;
        self
    }

    /// The Git command every call starts from: in the store, unable to
    /// prompt, run a hook or ask a credential helper, and giving up on a
    /// transfer that stalls.
    fn command(&self) -> Command {
        let settings = [
            "credential.helper=",
            "core.hooksPath=",
            "core.fsmonitor=false",
            "http.lowSpeedLimit=1000",
            &format!("http.lowSpeedTime={STALL_SECONDS}"),
        ];
        let mut command = Command::new(&self.git);
        command
            .current_dir(&self.store)
            .args(settings.iter().flat_map(|setting| ["-c", setting]))
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GCM_INTERACTIVE", "never");
        if let Some(path) = path_with(&self.path) {
            command.env("PATH", path);
        }
        if self.any_owner {
            command.env("GIT_DIR", &self.store);
        }
        command
    }

    /// Runs Git in the store and returns its trimmed output. A stop kills
    /// it at once: right for what waits for the remote.
    pub(super) fn git(&self, arguments: &[&str]) -> Result<String> {
        self.run(&self.interrupt.at_once(), arguments)
    }

    /// As [`Self::git`] for a short step inside the store. One that is
    /// running when the stop comes may end by itself: a Git that is killed
    /// while it writes a setting or a ref leaves its lock file, and nothing
    /// could write that setting or ref again.
    pub(super) fn local(&self, arguments: &[&str]) -> Result<String> {
        self.run(&self.interrupt.letting_end(LOCAL_GIT), arguments)
    }

    /// Removes the ref `name`, after a stop too: nothing else would.
    pub(super) fn drop_ref(&self, name: &str) {
        let limit = self.interrupt.closing(LOCAL_GIT);
        if let Err(error) = self.run(&limit, &["update-ref", "-d", name]) {
            eprintln!("agentc-supervisor: remove the fetched ref {name}: {error:#}");
        }
    }

    /// Runs Git in the store within `limit`.
    fn run(&self, limit: &Limit, arguments: &[&str]) -> Result<String> {
        let output = limit.output(self.command().args(arguments), b"");
        let output = output.context("run git")?;
        if !output.status.success() {
            bail!(
                "git {}: {}",
                arguments[0],
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    /// Clones `branch`'s newest commit, and nothing older, into `dest`:
    /// the clean clone the coordinator CLI verifies a candidate in before
    /// a review is claimed. No filter of the host's Git runs on what is
    /// checked out.
    fn clean_clone(&self, branch: &str, dest: &Path) -> Result<()> {
        self.prepare()?;
        let dest = dest.to_str().context("the clone's path is not text")?;
        let plain = [
            "-c",
            "filter.lfs.smudge=",
            "-c",
            "filter.lfs.process=",
            "-c",
            "filter.lfs.required=false",
        ];
        let clone = [
            "clone",
            "--quiet",
            "--no-tags",
            "--depth=1",
            "--branch",
            branch,
            "--",
            &self.url,
            dest,
        ];
        self.git(&[&plain[..], &clone[..]].concat()).map(drop)
    }

    /// Makes the bare repository unless it is there.
    pub(super) fn prepare(&self) -> Result<()> {
        if !self.store.join("HEAD").is_file() {
            std::fs::create_dir_all(&self.store).context("make the candidate store")?;
            self.local(&["init", "--bare", "--quiet", "."])?;
        }
        Ok(())
    }

    /// Fetches the remote's `reference` to the store's ref `to`, and
    /// nothing else.
    pub(super) fn fetch(&self, reference: &str, to: &str) -> Result<()> {
        let fetch = format!("+{reference}:{to}");
        let quiet = ["fetch", "--no-tags", "--no-write-fetch-head", "--quiet"];
        // A server chooses its own sending side; a directory has none.
        let sender: &[&str] = match self.url.contains("://") {
            true => &[],
            false => &[SENDER],
        };
        let all = [&quiet[..], sender, &["--", &self.url, &fetch]].concat();
        self.git(&all).map(drop)
    }

    /// Fetches `reference` and reads what it names, built on `base`.
    fn read(&self, reference: &str, base: &str) -> Result<Published> {
        self.prepare()?;
        self.fetch(reference, FETCHED)?;
        let id = |what: &str| self.local(&["rev-parse", "--verify", what]);
        let revision = id(&format!("{FETCHED}^{{commit}}"))?;
        let tree = id(&format!("{FETCHED}^{{tree}}"))?;
        ensure!(revision != base, "the candidate is the clone's own commit");
        let built_on = ["merge-base", "--is-ancestor", base, &revision];
        self.local(&built_on)
            .context("the candidate is not built on the clone's commit")?;
        Ok(Published { revision, tree })
    }
}

/// Whether `reference` is a candidate ref made of plain path characters,
/// so that it can be passed to Git as a refspec.
pub(super) fn plain_candidate(reference: &str) -> bool {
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
        self.drop_ref(FETCHED);
        read
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::service::lifecycle::{Request, Signal};
    use std::process::Command;
    use std::sync::Arc;
    use std::time::Instant;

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

    /// A Git in `dir` that notes that it began, takes about two seconds and
    /// notes that it ended.
    fn unhurried(dir: &Path) -> PathBuf {
        let file = |name: &str| dir.join(name).display().to_string();
        let (began, ended) = (file("began"), file("ended"));
        let (name, script) = if cfg!(windows) {
            let wait = "@ping -n 3 127.0.0.1 >nul";
            let line = format!("@echo x>\"{began}\"\r\n{wait}\r\n@echo x>\"{ended}\"\r\n");
            ("git.cmd", line)
        } else {
            let line = format!("echo x >'{began}'\nsleep 2\necho x >'{ended}'\n");
            ("git.sh", format!("#!/bin/sh\n{line}"))
        };
        let program = dir.join(name);
        std::fs::write(&program, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let all = std::fs::Permissions::from_mode(0o755);
            std::fs::set_permissions(&program, all).unwrap();
        }
        program
    }

    /// Runs `step` with a Git during which the service is asked to stop, and
    /// says whether that Git came to its own end.
    fn stopped_during(step: impl Fn(&RemoteCandidates) -> Result<String>) -> bool {
        let dir = tempfile::tempdir().unwrap();
        let signal = Arc::new(Signal::default());
        let store = RemoteCandidates::new("unused", dir.path())
            .with_git(&unhurried(dir.path()))
            .interrupted_by(Interrupt::by(signal.clone()));
        let began = dir.path().join("began");
        let asker = std::thread::spawn(move || {
            let since = Instant::now();
            while !began.exists() && since.elapsed() < Duration::from_secs(30) {
                std::thread::sleep(Duration::from_millis(20));
            }
            signal.request(Request::Stop);
        });
        let ran = step(&store);
        asker.join().unwrap();
        let ended = dir.path().join("ended").exists();
        assert_eq!(ran.is_ok(), ended, "{ran:?}");
        assert!(step(&store).is_err(), "nothing more begins after the stop");
        ended
    }

    #[test]
    fn a_stop_lets_a_step_inside_the_store_end_but_not_a_transfer() {
        assert!(stopped_during(|store| store.local(&["config"])));
        assert!(!stopped_during(|store| store.git(&["fetch"])));
    }

    #[test]
    fn a_fetched_ref_is_removed_after_a_stop_too() {
        let dir = tempfile::tempdir().unwrap();
        let (_, base, _) = remote(dir.path());
        let work = dir.path().join("work");
        git(&work, &["update-ref", FETCHED, &base]);
        let signal = Arc::new(Signal::default());
        let store =
            RemoteCandidates::new("unused", &work).interrupted_by(Interrupt::by(signal.clone()));
        signal.request(Request::Stop);
        assert!(store.local(&["rev-parse", FETCHED]).is_err());
        store.drop_ref(FETCHED);
        assert_eq!(git(&work, &["for-each-ref", FETCHED]), "");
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
