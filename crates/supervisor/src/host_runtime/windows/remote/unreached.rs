//! What becomes of a launch whose runner does not answer.
//!
//! A runner that cannot be asked proves nothing about its launch. But a
//! launch's job dies with the runner process that made it, and Windows can
//! say whether that process and the launch's root are still there
//! ([`judge`]). So while the runner stays silent, each look also asks
//! Windows. A process that is gone once stays gone, which is why one such
//! answer is kept: later its pid may be another process's.
//!
//! Windows starts a runner that crashed again by itself, a minute later,
//! and the runner then says what became of the launch and removes it. Only
//! after [`RESTART_PATIENCE`] is Windows' word taken instead.
use super::super::recovery::{Lookup, judge, lookup};
use crate::host_runtime::Recovery;
use crate::windows_installer::model::RESTART_DELAY_MS;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use uuid::Uuid;

/// How long a silent runner is waited for: the time after which Windows
/// starts its service again, as the installer sets it, and two minutes for
/// that start.
pub(super) const RESTART_PATIENCE: Duration =
    Duration::from_millis(RESTART_DELAY_MS as u64 + 120_000);

/// A launch's root process: its pid and, when known, its creation time.
type Root = (u32, Option<u64>);

/// What identifies one launch, and what was seen since its runner fell
/// silent.
#[derive(Debug, Default)]
struct Known {
    /// The runner process that owns its job, as the runner named it.
    owner: Option<String>,
    root: Option<Root>,
    /// When its runner first did not answer; `None` while it does.
    silent: Option<Instant>,
    /// Whether Windows has said that nothing of it runs any more.
    ended: bool,
}

/// What is to be made of a launch whose runner does not answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Unheard {
    /// Its runner may be back soon.
    Wait,
    /// Its runner stayed away, and the launch ended with it.
    Ended,
    /// Its runner stayed away, and the launch may still run.
    MayRun,
}

/// The launches by session, and how to judge them.
pub(super) struct Unreached {
    known: BTreeMap<Uuid, Known>,
    pub(super) patience: Duration,
    /// Looks a pid up; Windows', except in a test.
    pub(super) lookup: fn(u32) -> Lookup,
}

impl Default for Unreached {
    /// Nothing known yet.
    fn default() -> Self {
        Self {
            known: BTreeMap::new(),
            patience: RESTART_PATIENCE,
            lookup,
        }
    }
}

impl Unreached {
    /// Remembers which runner process owns the prepared launch's job.
    pub(super) fn prepared(&mut self, session: Uuid, owner: Option<String>) {
        let known = Known {
            owner,
            ..Known::default()
        };
        self.known.insert(session, known);
    }

    /// Remembers the root process of a launch that started.
    pub(super) fn started(&mut self, session: Uuid, root: Root) {
        self.known.entry(session).or_default().root = Some(root);
    }

    /// Takes a launch an earlier supervisor recorded, unless it is known.
    pub(super) fn recorded(&mut self, session: Uuid, owner: Option<&str>, root: Option<Root>) {
        self.known.entry(session).or_insert_with(|| Known {
            owner: owner.map(str::to_owned),
            root,
            ..Known::default()
        });
    }

    /// The launch's runner answered.
    pub(super) fn heard(&mut self, session: Uuid) {
        if let Some(known) = self.known.get_mut(&session) {
            known.silent = None;
        }
    }

    /// Forgets a launch that is cleaned up.
    pub(super) fn forget(&mut self, session: Uuid) {
        self.known.remove(&session);
    }

    /// The launch's runner did not answer at `now`: asks Windows about it
    /// and says what to make of it.
    pub(super) fn unheard(&mut self, session: Uuid, now: Instant) -> Unheard {
        let known = self.known.entry(session).or_default();
        let since = *known.silent.get_or_insert(now);
        known.ended = known.ended
            || judge(known.root, known.owner.as_deref(), self.lookup) == Recovery::Ended;
        match (now.duration_since(since) >= self.patience, known.ended) {
            (false, _) => Unheard::Wait,
            (true, true) => Unheard::Ended,
            (true, false) => Unheard::MayRun,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Nothing runs any more.
    fn all_gone(_pid: u32) -> Lookup {
        Lookup::Gone
    }

    /// Another process, which Windows does not show this account.
    fn reused(_pid: u32) -> Lookup {
        Lookup::Unknown
    }

    /// One launch of the runner 10 with the root 20, its pids looked up
    /// with `lookup`.
    fn one(lookup: fn(u32) -> Lookup) -> (Unreached, Uuid) {
        let mut unreached = Unreached {
            lookup,
            ..Unreached::default()
        };
        let session = Uuid::new_v4();
        unreached.prepared(session, Some("runner:10:500".into()));
        unreached.started(session, (20, Some(700)));
        (unreached, session)
    }

    #[test]
    fn a_silent_runner_is_waited_for_and_an_answer_starts_the_wait_again() {
        let ((mut unreached, session), begun) = (one(all_gone), Instant::now());
        let late = begun + RESTART_PATIENCE;
        assert_eq!(unreached.unheard(session, begun), Unheard::Wait);
        let before = late - Duration::from_secs(1);
        assert_eq!(unreached.unheard(session, before), Unheard::Wait);
        unreached.heard(session);
        assert_eq!(unreached.unheard(session, late), Unheard::Wait);
        let later = late + RESTART_PATIENCE;
        assert_eq!(unreached.unheard(session, later), Unheard::Ended);
    }

    #[test]
    fn an_end_seen_once_holds_when_the_pid_is_another_process_s_later() {
        let ((mut unreached, session), begun) = (one(all_gone), Instant::now());
        unreached.unheard(session, begun);
        unreached.lookup = reused;
        let late = begun + RESTART_PATIENCE;
        assert_eq!(unreached.unheard(session, late), Unheard::Ended);
    }

    #[test]
    fn what_windows_does_not_say_and_a_launch_nobody_identified_may_still_run() {
        let ((mut unreached, session), begun) = (one(reused), Instant::now());
        let late = begun + RESTART_PATIENCE;
        unreached.unheard(session, begun);
        assert_eq!(unreached.unheard(session, late), Unheard::MayRun);
        let ((mut unreached, _), unknown) = (one(all_gone), Uuid::new_v4());
        unreached.unheard(unknown, begun);
        assert_eq!(unreached.unheard(unknown, late), Unheard::MayRun);
    }

    #[test]
    fn a_root_that_is_gone_does_not_speak_for_a_job_whose_owner_is_not_known() {
        let (mut unreached, _) = one(all_gone);
        let (session, begun) = (Uuid::new_v4(), Instant::now());
        unreached.recorded(session, None, Some((20, Some(700))));
        unreached.unheard(session, begun);
        let late = begun + RESTART_PATIENCE;
        assert_eq!(unreached.unheard(session, late), Unheard::MayRun);
    }

    #[test]
    fn a_recorded_launch_is_judged_by_its_record() {
        let (mut unreached, _) = one(all_gone);
        let (session, begun) = (Uuid::new_v4(), Instant::now());
        unreached.recorded(session, Some("runner:10:500"), Some((20, Some(700))));
        unreached.unheard(session, begun);
        let late = begun + RESTART_PATIENCE;
        assert_eq!(unreached.unheard(session, late), Unheard::Ended);
    }
}
