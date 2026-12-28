//! Giving up a long step of a launch's preparation once the service is
//! asked to end.
//!
//! Preparing a launch reads the whole pinned tool tree, fetches from the
//! remote and waits for a clone, which takes minutes on a busy machine.
//! Each of those steps asks its [`Interrupt`] again and again, so a stop is
//! acted on in the middle of one and not after the last.
use super::lifecycle::Signal;
use anyhow::{Result, ensure};
use std::io::Read;
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

/// Why a step that was given up failed.
pub const STOPPING: &str = "the service is stopping, so the preparation was given up";
/// How often a program that runs for a step is looked at.
const LOOK: Duration = Duration::from_millis(50);

/// Whether to go on with a long step. The default never says to stop, which
/// is right for everything outside a service.
#[derive(Debug, Clone, Default)]
pub struct Interrupt(Option<Arc<Signal>>);

impl Interrupt {
    /// Says to stop once `signal` holds a stop or preshutdown request.
    pub fn by(signal: Arc<Signal>) -> Self {
        Self(Some(signal))
    }

    /// Fails with [`STOPPING`] once the service was asked to end.
    pub fn check(&self) -> Result<()> {
        let ending = self.0.as_ref().is_some_and(|signal| signal.ending());
        ensure!(!ending, STOPPING);
        Ok(())
    }

    /// Runs `command` as [`Command::output`] does, and kills it once the
    /// service was asked to end. What the program itself started then ends
    /// by itself, as a Git helper does when its Git is gone; nothing here
    /// waits for it.
    pub fn output(&self, command: &mut Command) -> Result<Output> {
        self.check()?;
        if self.0.is_none() {
            return Ok(command.output()?);
        }
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = command.spawn()?;
        let (stdout, stderr) = (read(child.stdout.take()), read(child.stderr.take()));
        let status = self.wait(&mut child)?;
        Ok(Output {
            status,
            stdout: stdout.join().unwrap_or_default(),
            stderr: stderr.join().unwrap_or_default(),
        })
    }

    /// Waits for `child` to end, or kills it and fails.
    fn wait(&self, child: &mut Child) -> Result<ExitStatus> {
        loop {
            if let Some(status) = child.try_wait()? {
                return Ok(status);
            }
            if let Err(stopping) = self.check() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(stopping);
            }
            std::thread::sleep(LOOK);
        }
    }
}

/// Reads all of `pipe` on a thread of its own, so a program that prints a
/// lot never waits for its reader.
pub(crate) fn read(pipe: Option<impl Read + Send + 'static>) -> JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut bytes);
        }
        bytes
    })
}

#[cfg(test)]
mod tests {
    use super::super::lifecycle::Request;
    use super::*;
    use std::time::Instant;

    /// A program that runs for half a minute.
    fn slow() -> Command {
        let line = if cfg!(windows) {
            ["ping", "-n", "30", "127.0.0.1"].as_slice()
        } else {
            &["sleep", "30"]
        };
        let mut command = Command::new(line[0]);
        command.args(&line[1..]);
        command
    }

    #[test]
    fn a_program_is_killed_soon_after_either_request_and_none_is_started_later() {
        for request in [Request::Stop, Request::Preshutdown] {
            let signal = Arc::new(Signal::default());
            let interrupt = Interrupt::by(signal.clone());
            let asker = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(300));
                signal.request(request);
            });
            let began = Instant::now();
            let given_up = interrupt.output(&mut slow()).unwrap_err();
            assert_eq!(given_up.to_string(), STOPPING);
            assert!(began.elapsed() < Duration::from_secs(10));
            asker.join().unwrap();
            let missing = interrupt.output(&mut Command::new("agentc-no-such-program"));
            assert_eq!(missing.unwrap_err().to_string(), STOPPING);
        }
    }

    #[test]
    fn a_program_nobody_interrupts_gives_its_whole_output_and_status() {
        let watched = Interrupt::by(Arc::new(Signal::default()));
        for interrupt in [Interrupt::default(), watched] {
            let output = interrupt.output(Command::new("git").arg("--version"));
            let output = output.unwrap();
            assert!(output.status.success());
            assert!(output.stdout.starts_with(b"git version"));
            let failed = interrupt.output(Command::new("git").arg("no-such-command"));
            let failed = failed.unwrap();
            assert!(!failed.status.success() && !failed.stderr.is_empty());
        }
    }
}
