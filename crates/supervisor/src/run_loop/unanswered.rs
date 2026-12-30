//! A change the service gave no final answer to.
//!
//! The coordinator CLI saves a change to its session's file before it sends
//! it, and forgets it once the service has answered. While there is no
//! network the change stays there, and the CLI refuses every other change of
//! that session with [`LOCAL_EXIT`] until `retry` has sent the saved one
//! again under its own key. [`change`] does that step for both hosts.
//!
//! A failure without an answer says nothing about the attempt, only about
//! the network, so it is an [`Unanswered`] and does not use up one of the
//! tries of [`super::record::MAX_RELEASE_TRIES`].
use super::renewal::CliError;
use anyhow::{Result, anyhow};
use std::fmt;

/// The CLI's exit code for a local failure, such as a saved request in the
/// way of another one.
pub const LOCAL_EXIT: i32 = 2;
/// The CLI's exit code for a transport failure, whose response may have
/// been lost, and for a service that is unavailable for now.
pub const LOST_EXIT: i32 = 7;

/// The service gave no final answer: asking again later may get one.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unanswered(pub String);

impl fmt::Display for Unanswered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unanswered {}

/// Whether a CLI run that ended with `code` got no final answer. A run
/// ended by a signal has no code.
pub fn lost(code: Option<i32>) -> bool {
    matches!(code, None | Some(LOST_EXIT))
}

/// The error of the command `name` that failed with `failure`: an
/// [`Unanswered`] when the service gave no final answer.
pub fn failed(name: &str, failure: &CliError) -> anyhow::Error {
    let text = format!("{name} failed: {failure}");
    if lost(failure.exit) {
        return Unanswered(text).into();
    }
    anyhow!(text)
}

/// Makes a change with `run`. When the CLI refuses it by itself, an earlier
/// request of the session may be in the way: `retry` sends that one, then
/// `run` is asked once more. `note` is told whether the session is free then
/// and how `retry` ended; `code` reads a run's exit code.
///
/// While the earlier request stays unanswered its own outcome is returned,
/// not the refusal: the network is what stands in the way.
pub fn change<O>(
    code: impl Fn(&O) -> Option<i32>,
    run: impl Fn() -> Result<O>,
    retry: impl FnOnce() -> Result<O>,
    note: impl FnOnce(bool, Option<i32>) -> Result<()>,
) -> Result<O> {
    let first = run()?;
    if code(&first) != Some(LOCAL_EXIT) {
        return Ok(first);
    }
    let retried = retry()?;
    // Exit 2 of `retry` says either that nothing was held or that the
    // service refused the request for good: the session is free after both.
    let held = lost(code(&retried));
    note(!held, code(&retried))?;
    if held { Ok(retried) } else { run() }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// What was noted of a retry: whether the session is free, and its exit.
    type Noted = Option<(bool, Option<i32>)>;

    /// Makes a change whose runs end with `runs` in turn and whose retry
    /// ends with `retried`: the exit it came to, what was noted
    /// and how many runs there were.
    fn changed(runs: &[i32], retried: i32) -> (Option<i32>, Noted, usize) {
        let (at, noted) = (Cell::new(0), RefCell::new(None));
        let run = || Ok(Some(runs[at.replace(at.get() + 1)]));
        let note = |free, exit| {
            *noted.borrow_mut() = Some((free, exit));
            Ok(())
        };
        let came_to = change(|o: &Option<i32>| *o, run, || Ok(Some(retried)), note).unwrap();
        (came_to, noted.into_inner(), at.get())
    }

    #[test]
    fn a_saved_request_is_sent_first_and_an_unanswered_one_is_what_failed() {
        // Nothing in the way: no retry.
        assert_eq!(changed(&[0], 0), (Some(0), None, 1));
        assert_eq!(changed(&[7], 0), (Some(7), None, 1));
        // The saved request was answered, whatever the answer.
        for answer in [0, 2, 5] {
            let noted = Some((true, Some(answer)));
            assert_eq!(changed(&[2, 0], answer), (Some(0), noted, 2));
        }
        // It still has no answer: the change is not tried, and not refused.
        let noted = Some((false, Some(7)));
        assert_eq!(changed(&[2], 7), (Some(7), noted, 1));
    }

    #[test]
    fn only_a_failure_without_an_answer_is_unanswered() {
        let of = |exit| failed("release", &CliError::parse(exit, b"", "why"));
        assert!(of(None).is::<Unanswered>() && of(Some(7)).is::<Unanswered>());
        assert!(of(Some(7)).context("later").is::<Unanswered>());
        for exit in [2, 3, 4, 5, 6] {
            assert!(!of(Some(exit)).is::<Unanswered>(), "exit {exit}");
        }
        assert_eq!(
            of(Some(4)).to_string(),
            "release failed: exit 4, no error code: why"
        );
    }
}
