//! Keeps a review's lease while its reviewer launch runs. The launch may take
//! longer than one lease ([`MAX_REVIEW`]), so the loop renews the lease at the
//! service's `renew_after_seconds` cadence. A renewal that fails is tried
//! again after [`RETRY_EVERY`]; the launch is stopped while some of the lease
//! the service last granted, at the claim or at a renewal, is left to release
//! the review ([`MARGIN`]), and at once when the service says the attempt is
//! no longer this reviewer's.
use super::renewal::CliError;
use serde_json::Value;
use std::process::Output;
use std::time::{Duration, Instant};

/// How long a reviewer launch may run before it is stopped and its review
/// released. Its lease is renewed meanwhile.
pub const MAX_REVIEW: Duration = Duration::from_secs(90 * 60);
/// How much of the lease is kept for posting the verdict or releasing the
/// review once the launch has ended.
pub const MARGIN: Duration = Duration::from_secs(10 * 60);
/// The wait after a failed renewal.
const RETRY_EVERY: Duration = Duration::from_secs(60);

/// How much of a lease with `left` to run a launch may use. A short lease
/// keeps a quarter, so it can still be used.
fn usable(left: Duration) -> Duration {
    left.saturating_sub(MARGIN.min(left / 4))
}

/// The lease a review's claim granted.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ClaimedLease {
    /// When the claim was sent: the lease runs from no earlier than this.
    pub asked: Instant,
    pub left: Duration,
}

impl ClaimedLease {
    /// What the claim reply, asked for at `asked`, grants. A reply that names
    /// no lease grants none: only a renewal then lets the launch go on.
    pub fn of(reply: &Value, asked: Instant) -> Self {
        let left = reply["data"]["lease_remaining_ms"].as_u64().unwrap_or(0);
        let left = Duration::from_millis(left);
        Self { asked, left }
    }
}

/// What one renewal came to.
#[derive(Debug, Clone, PartialEq)]
pub enum Renewal {
    /// The service extended the lease: what is left of it, and when to renew.
    Held { left: Duration, again: Duration },
    /// The attempt is no longer this reviewer's, and why.
    Lost(String),
    /// It may work next time; what went wrong.
    Failed(String),
}

impl Renewal {
    /// What the CLI's finished `renew --json` says.
    pub fn of(output: &Output) -> Self {
        if output.status.success() {
            return Self::held(&output.stdout);
        }
        let failure = CliError::of(output);
        if failure.ends_attempt() {
            Self::Lost(failure.to_string())
        } else {
            Self::Failed(failure.to_string())
        }
    }

    /// The lease in a successful reply; one that names none counts as failed.
    fn held(stdout: &[u8]) -> Self {
        let body: Value = serde_json::from_slice(stdout).unwrap_or(Value::Null);
        let data = &body["data"];
        let Some(left) = data["lease_remaining_ms"].as_u64() else {
            return Self::Failed("the renewal reply names no lease".into());
        };
        let again = data["renew_after_seconds"].as_u64().unwrap_or(60).max(1);
        Self::Held {
            left: Duration::from_millis(left),
            again: Duration::from_secs(again),
        }
    }
}

/// The lease of a review whose launch runs. Every time is measured from the
/// launch's start.
#[derive(Debug)]
pub struct ReviewLease {
    renew_at: Duration,
    /// When the launch must have ended, unless a renewal moves it.
    end_by: Duration,
}

impl ReviewLease {
    /// The lease as the claim left it, `since` after the claim was sent, with
    /// `left` granted then. It is renewed at once; until a renewal succeeds
    /// the launch ends before the claim's lease does.
    pub fn claimed(left: Duration, since: Duration) -> Self {
        Self {
            renew_at: Duration::ZERO,
            end_by: usable(left).saturating_sub(since),
        }
    }

    /// Renews through `renew` when it is due at `now`. The error says why the
    /// launch must stop.
    pub fn keep(
        &mut self,
        now: Duration,
        renew: &mut impl FnMut() -> Renewal,
    ) -> Result<(), String> {
        if now >= self.renew_at {
            self.settle(now, renew())?;
        }
        if now >= self.end_by {
            return Err("its review's lease could not be renewed in time".into());
        }
        Ok(())
    }

    /// Takes in what a renewal sent at `now` came to.
    fn settle(&mut self, now: Duration, renewal: Renewal) -> Result<(), String> {
        match renewal {
            Renewal::Held { left, again } => {
                self.renew_at = now + again;
                self.end_by = now + usable(left);
            }
            Renewal::Lost(why) => return Err(format!("its review was lost: {why}")),
            Renewal::Failed(why) => {
                eprintln!("agentc-supervisor run: renew the review: {why}");
                self.renew_at = now + RETRY_EVERY;
            }
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;
    use std::process::ExitStatus;

    const MINUTE: Duration = Duration::from_secs(60);

    /// A one-hour lease to be renewed every minute.
    fn held() -> Renewal {
        Renewal::Held {
            left: 60 * MINUTE,
            again: MINUTE,
        }
    }

    /// A lease claimed for one hour, just now.
    fn an_hour() -> ReviewLease {
        ReviewLease::claimed(60 * MINUTE, Duration::ZERO)
    }

    /// Keeps `lease` every 10 seconds from `from` up to `to`; the renewals
    /// asked for and when the launch had to stop, if it had to.
    fn run(
        lease: &mut ReviewLease,
        (from, to): (Duration, Duration),
        mut answer: impl FnMut() -> Renewal,
    ) -> (u32, Option<Duration>) {
        let (mut asked, mut now) = (0, from);
        while now <= to {
            let mut renew = || {
                asked += 1;
                answer()
            };
            if lease.keep(now, &mut renew).is_err() {
                return (asked, Some(now));
            }
            now += Duration::from_secs(10);
        }
        (asked, None)
    }

    #[test]
    fn a_renewed_lease_lasts_the_longest_review_at_the_service_cadence() {
        let mut lease = an_hour();
        let (asked, stopped) = run(&mut lease, (Duration::ZERO, MAX_REVIEW), held);
        assert_eq!((asked, stopped), (91, None));
    }

    #[test]
    fn a_failed_renewal_is_tried_again_and_a_later_one_keeps_the_lease() {
        let mut lease = an_hour();
        let mut answers = 0;
        let flaky = || {
            answers += 1;
            if answers <= 3 {
                Renewal::Failed("timed out".into())
            } else {
                held()
            }
        };
        let (asked, stopped) = run(&mut lease, (Duration::ZERO, 5 * MINUTE), flaky);
        assert_eq!((asked, stopped), (6, None));
    }

    #[test]
    fn a_launch_stops_before_a_lease_that_cannot_be_renewed_runs_out() {
        let mut lease = an_hour();
        run(&mut lease, (Duration::ZERO, Duration::ZERO), held);
        let failing = || Renewal::Failed("timed out".into());
        let (_, stopped) = run(&mut lease, (MINUTE, MAX_REVIEW), failing);
        assert_eq!(stopped, Some(60 * MINUTE - MARGIN));
    }

    #[test]
    fn a_lease_never_renewed_stops_the_launch_before_the_claims_lease_runs_out() {
        let failing = || Renewal::Failed("timed out".into());
        // Each claim's lease, how long ago it was sent, and when to stop.
        for (left, since, stop) in [(60, 0, 50), (60, 20, 30), (20, 0, 15), (20, 2, 13)] {
            let mut lease = ReviewLease::claimed(left * MINUTE, since * MINUTE);
            let (_, stopped) = run(&mut lease, (Duration::ZERO, MAX_REVIEW), failing);
            assert_eq!(stopped, Some(stop * MINUTE), "{left} minutes, {since} ago");
        }
    }

    #[test]
    fn the_claim_reply_names_the_first_lease() {
        let asked = Instant::now();
        let reply = serde_json::json!({"data": {"lease_remaining_ms": 900_000}});
        let lease = ClaimedLease::of(&reply, asked);
        assert_eq!((lease.asked, lease.left), (asked, 15 * MINUTE));
        let unnamed = ClaimedLease::of(&Value::Null, asked);
        assert_eq!(unnamed.left, Duration::ZERO);
    }

    #[test]
    fn a_lost_review_stops_the_launch_at_once() {
        let mut lease = an_hour();
        run(&mut lease, (Duration::ZERO, Duration::ZERO), held);
        let lost = || Renewal::Lost("lease_expired".into());
        let (asked, stopped) = run(&mut lease, (MINUTE, MAX_REVIEW), lost);
        assert_eq!((asked, stopped), (1, Some(MINUTE)));
    }

    #[test]
    fn a_short_lease_still_leaves_the_launch_time() {
        let mut lease = an_hour();
        let mut short = || Renewal::Held {
            left: 4 * MINUTE,
            again: MINUTE,
        };
        assert!(lease.keep(Duration::ZERO, &mut short).is_ok());
        assert_eq!(lease.end_by, 3 * MINUTE);
    }

    /// What the CLI printed when it exited with `code`.
    fn output(code: i32, stdout: &str) -> Output {
        Output {
            status: ExitStatus::from_raw(code << 8),
            stdout: stdout.into(),
            stderr: Vec::new(),
        }
    }

    #[test]
    fn a_renewal_reply_is_held_lost_or_failed() {
        let reply = r#"{"data":{"lease_remaining_ms":3600000,"renew_after_seconds":60}}"#;
        assert_eq!(Renewal::of(&output(0, reply)), held());
        let unnamed = Renewal::of(&output(0, "{}"));
        assert!(matches!(unnamed, Renewal::Failed(_)));
        let expired = r#"{"error":{"code":"lease_expired","message":"m"}}"#;
        let expired = Renewal::of(&output(6, expired));
        assert!(matches!(expired, Renewal::Lost(_)));
        let busy = r#"{"error":{"code":"temporarily_unavailable","message":"m"}}"#;
        let busy = Renewal::of(&output(7, busy));
        assert!(matches!(busy, Renewal::Failed(_)));
    }
}
