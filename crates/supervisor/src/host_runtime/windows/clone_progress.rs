//! How far a launch's clone has come, and how long to wait for it.
//!
//! A clone has two parts: its process holds the pinned tools to their record
//! and only then runs Git. The first reads the whole tool tree, which on a
//! cold file cache or beside a busy virus scanner takes many minutes and is
//! still not stuck. So the process says all along how far it is, one line at
//! a time on its standard output ([`Teller`]); the runner passes the newest
//! on ([`Progress`]), and the supervisor waits by it ([`Wait`]): for the
//! check as long as it advances, for Git a fixed time.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use std::cell::Cell;
use std::io::Write;
use std::time::{Duration, Instant};

/// How long the check of the tools may stand still. One step is a file
/// looked at or 64 KiB of one read, so nothing healthy takes this long.
pub const CHECK_STALL: Duration = Duration::from_secs(120);
/// How long Git may take once the check is over.
pub const GIT_PATIENCE: Duration = Duration::from_secs(300);
/// What each progress line begins with; no commit id does.
const MARK: &str = "progress";
/// How often the process says how far its check is.
const TELL: Duration = Duration::from_secs(1);

/// A part of a clone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Part {
    /// The check of the pinned tools.
    Tools,
    /// Git, which takes the commit from the mirror and checks it out.
    Git,
}

/// How far a clone is: its part, and how many steps of the check are done.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub part: Part,
    pub steps: u64,
}

impl Progress {
    /// A clone whose process has said nothing yet.
    pub const START: Self = Self {
        part: Part::Tools,
        steps: 0,
    };

    /// The line that says this.
    fn line(self) -> String {
        let part = match self.part {
            Part::Tools => "tools",
            Part::Git => "git",
        };
        format!("{MARK} {part} {}", self.steps)
    }

    /// What `line` says, when it is a progress line.
    pub fn parse(line: &str) -> Option<Self> {
        let mut words = line.split_whitespace();
        let (mark, part, steps) = (words.next()?, words.next()?, words.next()?);
        let part = match part {
            "tools" => Part::Tools,
            "git" => Part::Git,
            _ => return None,
        };
        let steps = steps.parse().ok()?;
        (mark == MARK && words.next().is_none()).then_some(Self { part, steps })
    }
}

/// The clone process's side: counts the steps of the check and writes the
/// lines to its standard output.
#[derive(Debug, Default)]
pub struct Teller {
    steps: Cell<u64>,
    told: Cell<Option<Instant>>,
}

impl Teller {
    /// Counts one step of the check, saying so about once a second.
    pub fn step(&self) {
        self.steps.set(self.steps.get() + 1);
        if self.told.get().is_none_or(|at| at.elapsed() >= TELL) {
            self.told.set(Some(Instant::now()));
            self.tell(Part::Tools);
        }
    }

    /// Says that Git runs from now on.
    pub fn git(&self) {
        self.tell(Part::Git);
    }

    /// Writes one line. A runner that is gone is no reason to fail: it ends
    /// this process itself when it gives the clone up.
    fn tell(&self, part: Part) {
        let steps = self.steps.get();
        let line = Progress { part, steps }.line();
        let _ = writeln!(std::io::stdout(), "{line}");
    }
}

/// How long the supervisor waits for each part.
#[derive(Debug, Clone, Copy)]
pub struct Patience {
    pub check_stall: Duration,
    pub git: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Self {
            check_stall: CHECK_STALL,
            git: GIT_PATIENCE,
        }
    }
}

/// One wait for a clone.
#[derive(Debug)]
pub struct Wait {
    patience: Patience,
    seen: Progress,
    /// When the check last advanced, or Git began.
    since: Instant,
}

impl Wait {
    /// A wait that begins at `now`.
    pub fn new(patience: Patience, now: Instant) -> Self {
        let (seen, since) = (Progress::START, now);
        Self {
            patience,
            seen,
            since,
        }
    }

    /// Takes in how far the clone is at `now`; fails, naming the part, once
    /// the check has stood still or Git has run for too long.
    pub fn look(&mut self, progress: Progress, now: Instant) -> Result<()> {
        if progress != self.seen {
            (self.seen, self.since) = (progress, now);
        }
        let waited = now.duration_since(self.since);
        let Patience { check_stall, git } = self.patience;
        match progress.part {
            Part::Tools => ensure!(
                waited < check_stall,
                "the clone took too long: its check of the pinned tools did not advance \
                 for {} s, after {} steps",
                check_stall.as_secs(),
                progress.steps
            ),
            Part::Git => ensure!(
                waited < git,
                "the clone took too long: its Git was not done after {} s; the check of the \
                 pinned tools before it was",
                git.as_secs()
            ),
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `steps` steps into the check.
    fn checked(steps: u64) -> Progress {
        let part = Part::Tools;
        Progress { part, steps }
    }

    #[test]
    fn each_progress_line_reads_back_and_nothing_else_is_one() {
        let git = Progress {
            part: Part::Git,
            steps: 9,
        };
        for progress in [Progress::START, checked(41), git] {
            assert_eq!(Progress::parse(&progress.line()), Some(progress));
        }
        let commit = "a".repeat(40);
        for other in [
            commit.as_str(),
            "",
            "progress",
            "progress tools",
            "progress tools x",
            "progress push 1",
            "progress git 1 2",
            "tools 1",
        ] {
            assert_eq!(Progress::parse(other), None, "{other:?}");
        }
    }

    #[test]
    fn a_check_that_advances_is_waited_for_however_long_it_takes() {
        let began = Instant::now();
        let mut wait = Wait::new(Patience::default(), began);
        let mut now = began;
        for steps in 1..60 {
            now += CHECK_STALL - Duration::from_secs(1);
            wait.look(checked(steps), now).unwrap();
        }
        assert!(now.duration_since(began) > GIT_PATIENCE * 10);
    }

    #[test]
    fn a_check_that_stands_still_is_given_up_by_name() {
        let began = Instant::now();
        let mut wait = Wait::new(Patience::default(), began);
        wait.look(checked(5), began + CHECK_STALL / 2).unwrap();
        wait.look(checked(5), began + CHECK_STALL).unwrap();
        let late = began + CHECK_STALL / 2 + CHECK_STALL;
        let given_up = wait.look(checked(5), late).unwrap_err().to_string();
        assert!(given_up.contains("check of the pinned tools"), "{given_up}");
        assert!(given_up.contains("did not advance for 120 s"), "{given_up}");
    }

    #[test]
    fn git_is_given_up_at_its_own_limit_counted_from_the_checks_end() {
        let began = Instant::now();
        let mut wait = Wait::new(Patience::default(), began);
        let git = Progress {
            part: Part::Git,
            steps: 5,
        };
        let checked_at = began + CHECK_STALL - Duration::from_secs(1);
        wait.look(git, checked_at).unwrap();
        let almost = checked_at + GIT_PATIENCE - Duration::from_secs(1);
        wait.look(git, almost).unwrap();
        let given_up = wait.look(git, checked_at + GIT_PATIENCE).unwrap_err();
        let given_up = given_up.to_string();
        assert!(
            given_up.contains("its Git was not done after 300 s"),
            "{given_up}"
        );
    }
}
