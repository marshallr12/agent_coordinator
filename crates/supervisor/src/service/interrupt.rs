//! Giving up a long step of a launch's preparation once the service is
//! asked to end.
//!
//! Preparing a launch reads the whole pinned tool tree, fetches from the
//! remote and waits for a clone, which takes minutes on a busy machine.
//! Each of those steps asks its [`Interrupt`] again and again, so a stop is
//! acted on in the middle of one and not after the last.
//!
//! A step whose outcome matters even then, such as a claim that is already
//! being sent, is given a [`Limit`] instead: some time to end by itself.
use super::lifecycle::Signal;
use super::tree::{Tree, spawn};
use anyhow::{Context, Result, bail, ensure};
use std::cell::Cell;
use std::io::{Read, Write};
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Why a step that was given up failed.
pub const STOPPING: &str = "the service is stopping, so the preparation was given up";
/// Why a step that was given time to end failed.
pub const OVERDUE: &str = "the service is stopping, and this took longer than it may then";
/// How often something that runs for a step is looked at.
pub(crate) const LOOK: Duration = Duration::from_millis(50);

/// Whether to go on with a long step. The default never says to stop, which
/// is right for everything outside a service.
#[derive(Debug, Clone, Default)]
pub struct Interrupt(Option<Arc<Signal>>);

impl Interrupt {
    /// Says to stop once `signal` holds a stop or preshutdown request.
    pub fn by(signal: Arc<Signal>) -> Self {
        Self(Some(signal))
    }

    /// Whether the service was asked to end.
    fn stopping(&self) -> bool {
        self.0.as_ref().is_some_and(|signal| signal.ending())
    }

    /// Fails with [`STOPPING`] once the service was asked to end.
    pub fn check(&self) -> Result<()> {
        ensure!(!self.stopping(), STOPPING);
        Ok(())
    }

    /// Nothing begins after a stop, and what runs then is given up at once.
    pub fn at_once(&self) -> Limit {
        self.limit(false, Duration::ZERO)
    }

    /// Nothing begins after a stop, but what runs then has `grace` left.
    pub fn letting_end(&self, grace: Duration) -> Limit {
        self.limit(false, grace)
    }

    /// What must also be done after a stop, all of it within `grace` of the
    /// stop or, when the stop came first, of its own beginning.
    pub fn closing(&self, grace: Duration) -> Limit {
        self.limit(true, grace)
    }

    fn limit(&self, begins_late: bool, grace: Duration) -> Limit {
        Limit {
            interrupt: self.clone(),
            begins_late,
            grace,
            seen: Cell::default(),
        }
    }

    /// Runs `command` as [`Command::output`] does, and ends it, with
    /// everything it started, once the service was asked to end.
    pub fn output(&self, command: &mut Command) -> Result<Output> {
        if self.0.is_none() {
            return Ok(command.output()?);
        }
        self.at_once().output(command, b"")
    }
}

/// How long one step, or several that share this, may still take once the
/// service was asked to end.
#[derive(Debug)]
pub struct Limit {
    interrupt: Interrupt,
    /// Whether something may begin after the stop.
    begins_late: bool,
    grace: Duration,
    /// When this first saw that the service is to end.
    seen: Cell<Option<Instant>>,
}

impl Limit {
    /// Fails when nothing more may begin.
    pub fn begin(&self) -> Result<()> {
        if !self.begins_late {
            self.interrupt.check()?;
        }
        self.check()
    }

    /// Fails when what runs is to be given up.
    pub fn check(&self) -> Result<()> {
        if !self.interrupt.stopping() {
            return Ok(());
        }
        let seen = self.seen.get().unwrap_or_else(Instant::now);
        self.seen.set(Some(seen));
        ensure!(!self.grace.is_zero(), STOPPING);
        ensure!(seen.elapsed() < self.grace, OVERDUE);
        Ok(())
    }

    /// How much of its time this has used: how long ago it first saw that
    /// the service is to end.
    pub fn used(&self) -> Duration {
        self.seen.get().map_or(Duration::ZERO, |at| at.elapsed())
    }

    /// Whether this can ever end anything.
    pub(super) fn is_none(&self) -> bool {
        self.interrupt.0.is_none()
    }

    /// Runs `command` with `input` on its standard input and returns what
    /// it wrote. Once this limit is over it is ended, with everything it
    /// started, and the run fails.
    pub fn output(&self, command: &mut Command, input: &[u8]) -> Result<Output> {
        self.begin()?;
        command.stdin(Stdio::piped());
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        if self.is_none() {
            return to_the_end(command, input);
        }
        let mut tree = Tree::start(command)?;
        write(tree.child.stdin.take(), input);
        let readers = [
            read(tree.child.stdout.take()),
            read(tree.child.stderr.take()),
        ];
        let status = self.wait(&mut tree, &readers)?;
        let [stdout, stderr] = readers.map(|reader| reader.join().unwrap_or_default());
        Ok(Output {
            status,
            stdout,
            stderr,
        })
    }

    /// Waits until `tree`'s program has ended and `readers` have all it
    /// wrote, or ends the tree and fails. A program it started may hold the
    /// pipes open for longer than it runs itself.
    fn wait(&self, tree: &mut Tree, readers: &[JoinHandle<Vec<u8>>]) -> Result<ExitStatus> {
        loop {
            if let Some(status) = tree.child.try_wait()?
                && readers.iter().all(JoinHandle::is_finished)
            {
                return Ok(status);
            }
            if let Err(over) = self.check() {
                tree.end();
                return Err(over);
            }
            std::thread::sleep(LOOK);
        }
    }

    /// Waits for what `work` answers, or fails once this limit is over.
    /// Nothing can end `work` then: it goes on, on a thread of its own, and
    /// what it answers is dropped.
    pub fn wait_for<T: Send + 'static>(
        &self,
        work: impl FnOnce() -> T + Send + 'static,
    ) -> Result<T> {
        self.begin()?;
        if self.is_none() {
            return Ok(work());
        }
        let (tell, told) = channel();
        std::thread::spawn(move || tell.send(work()));
        loop {
            match told.recv_timeout(LOOK) {
                Ok(answer) => return Ok(answer),
                Err(RecvTimeoutError::Timeout) => self.check()?,
                Err(RecvTimeoutError::Disconnected) => bail!("the work ended without an answer"),
            }
        }
    }

    /// Waits for `call`, or drops it and fails once this limit is over.
    pub async fn call<T>(&self, call: impl Future<Output = Result<T>>) -> Result<T> {
        self.begin()?;
        tokio::select! {
            answer = call => answer,
            over = self.over() => Err(over),
        }
    }

    /// Waits until this limit is over and says why.
    async fn over(&self) -> anyhow::Error {
        loop {
            if let Err(over) = self.check() {
                return over;
            }
            tokio::time::sleep(LOOK).await;
        }
    }
}

/// Runs `command` with `input` to its end, however long that takes.
fn to_the_end(command: &mut Command, input: &[u8]) -> Result<Output> {
    let mut child = spawn(command)?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input)
            .context("write the program's input")?;
    }
    child.wait_with_output().context("wait for the program")
}

/// Writes `input` to `pipe` and closes it, on a thread of its own: a
/// program that never reads must not keep a stop waiting. One that ended
/// without reading all of it says so itself.
fn write(pipe: Option<impl Write + Send + 'static>, input: &[u8]) {
    let input = input.to_vec();
    std::thread::spawn(move || pipe.map(|mut pipe| pipe.write_all(&input)));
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
    use std::path::{Path, PathBuf};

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

    /// A program in `dir` that starts another one, which writes `late` two
    /// seconds after it wrote `started`, and waits for it.
    fn with_a_helper(dir: &Path) -> Command {
        let (program, helper) = if cfg!(windows) {
            let wait = "@ping -n 3 127.0.0.1 >nul\r\n@echo x>late\r\n";
            std::fs::write(dir.join("helper.cmd"), format!("@echo x>started\r\n{wait}")).unwrap();
            ("cmd", ["/c", r"cmd /c .\helper.cmd & rem"])
        } else {
            let line = "(echo x >started; sleep 2; echo x >late) & wait";
            ("sh", ["-c", line])
        };
        let mut command = Command::new(program);
        command.args(helper).current_dir(dir);
        command
    }

    /// Asks `signal` to stop once `path` is there, or after half a minute:
    /// a program that never began must fail its test and not hold it up.
    fn stop_when_there(signal: Arc<Signal>, path: PathBuf) -> JoinHandle<()> {
        std::thread::spawn(move || {
            let asked = Instant::now();
            while !path.exists() && asked.elapsed() < Duration::from_secs(30) {
                std::thread::sleep(LOOK);
            }
            signal.request(Request::Stop);
        })
    }

    #[test]
    fn what_a_program_started_is_ended_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let late = dir.path().join("late");
        let undisturbed = Interrupt::by(Arc::default());
        undisturbed.output(&mut with_a_helper(dir.path())).unwrap();
        assert!(late.exists(), "the control: the helper writes the file");
        std::fs::remove_file(&late).unwrap();
        std::fs::remove_file(dir.path().join("started")).unwrap();
        let signal = Arc::new(Signal::default());
        let asker = stop_when_there(signal.clone(), dir.path().join("started"));
        let given_up = Interrupt::by(signal).output(&mut with_a_helper(dir.path()));
        assert_eq!(given_up.unwrap_err().to_string(), STOPPING);
        asker.join().unwrap();
        assert!(dir.path().join("started").exists());
        std::thread::sleep(Duration::from_secs(4));
        assert!(!late.exists(), "the helper went on after its program");
    }

    #[test]
    fn a_run_that_may_end_by_itself_does_and_one_that_takes_longer_is_ended() {
        let dir = tempfile::tempdir().unwrap();
        let run = |grace| {
            let _ = std::fs::remove_file(dir.path().join("started"));
            let signal = Arc::new(Signal::default());
            let asker = stop_when_there(signal.clone(), dir.path().join("started"));
            let limit = Interrupt::by(signal).letting_end(grace);
            let ended = limit.output(&mut with_a_helper(dir.path()), b"");
            asker.join().unwrap();
            let refused = limit.begin().unwrap_err();
            assert_eq!(refused.to_string(), STOPPING, "nothing begins later");
            ended
        };
        assert!(run(Duration::from_secs(60)).unwrap().status.success());
        let overdue = run(Duration::from_millis(200)).unwrap_err();
        assert_eq!(overdue.to_string(), OVERDUE);
    }

    #[test]
    fn what_must_be_done_after_a_stop_begins_and_shares_one_limit() {
        let signal = Arc::new(Signal::default());
        let limit = Interrupt::by(signal.clone()).closing(Duration::from_secs(5));
        std::thread::sleep(Duration::from_millis(5500));
        limit.begin().expect("no time counts before the stop");
        signal.request(Request::Stop);
        let git = || limit.output(Command::new("git").arg("--version"), b"");
        assert!(git().unwrap().status.success());
        std::thread::sleep(Duration::from_millis(5500));
        assert_eq!(git().unwrap_err().to_string(), OVERDUE);
    }
}
