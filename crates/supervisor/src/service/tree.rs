//! A program the service runs, together with everything that program
//! starts, so that ending it leaves nothing behind.
//!
//! Killing a program ends only that one process. Git does its work in
//! programs of its own (`git-remote-https`, `index-pack`), which would go
//! on downloading and writing. On Windows the program is put into a job
//! that ends all of its members; on Linux it leads a process group.
#[cfg(windows)]
use crate::host_runtime::windows::job::Job;
use anyhow::{Context, Result};
use std::process::{Child, Command};
#[cfg(windows)]
use std::time::Duration;

/// How long the programs of a tree may take to be gone once they are
/// ended, so that the files they held can be removed.
#[cfg(windows)]
const GONE: Duration = Duration::from_secs(5);

/// A running program and what it started.
pub(super) struct Tree {
    /// The program itself.
    pub(super) child: Child,
    #[cfg(windows)]
    job: Job,
}

impl Tree {
    /// Starts `command` in a job of its own. It is put there right after
    /// it was created: what it starts from then on is in the job too.
    #[cfg(windows)]
    pub(super) fn start(command: &mut Command) -> Result<Self> {
        let job = Job::holding()?;
        let mut child = spawn(command)?;
        if let Err(error) = job.take_live(&mut child) {
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        Ok(Self { child, job })
    }

    /// Starts `command` as the leader of a process group of its own.
    #[cfg(not(windows))]
    pub(super) fn start(command: &mut Command) -> Result<Self> {
        #[cfg(unix)]
        std::os::unix::process::CommandExt::process_group(command, 0);
        let child = spawn(command)?;
        Ok(Self { child })
    }

    /// Kills the program and everything it started. On Windows nothing
    /// waits for it beyond [`GONE`]: a process the system cannot end must
    /// not hold up a stop, and none has to be reaped there.
    pub(super) fn end(&mut self) {
        self.end_started();
        let _ = self.child.kill();
        #[cfg(not(windows))]
        let _ = self.child.wait();
    }

    /// Kills every process in the job and waits for them to be gone.
    #[cfg(windows)]
    fn end_started(&self) {
        self.job.terminate(GONE);
    }

    /// Kills the process group. Its number stays taken while its leader was
    /// not waited for or anything else is left in it.
    #[cfg(target_os = "linux")]
    fn end_started(&self) {
        // SAFETY: a plain call; the group was made by this program.
        unsafe { libc::killpg(self.child.id() as libc::pid_t, libc::SIGKILL) };
    }

    #[cfg(not(any(windows, target_os = "linux")))]
    fn end_started(&self) {}
}

/// Starts `command`, or says which program could not be started.
pub(super) fn spawn(command: &mut Command) -> Result<Child> {
    let started = command.spawn();
    started.with_context(|| format!("start {}", command.get_program().display()))
}
