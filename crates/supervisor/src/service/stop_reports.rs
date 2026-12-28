//! Telling the operating system that a service is still ending, whatever
//! its one worker is doing.
//!
//! The supervisor's loop does its work on one thread, and a step of it may
//! take a while to notice a stop. So the reports come from a thread of
//! their own: from the request until the work has returned, one every
//! interval, each with a higher checkpoint. They say that the service has
//! seen the request and is ending, not how far it has come. The time the
//! system gives a service at preshutdown is a fixed limit, which no report
//! extends.
use super::lifecycle::{Report, Signal};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// How often the request and the end of the work are looked for.
const LOOK: Duration = Duration::from_millis(100);

/// Says the work is over when it is dropped, so also after a panic.
struct Over<'a>(&'a AtomicBool);

impl Drop for Over<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Runs `work` and returns what it returned. Once `signal` holds a request,
/// `report` is given a [`Report::Stopping`] at once and then every
/// `interval` until the work is over; none comes after this returned.
pub fn during<T>(
    signal: &Signal,
    interval: Duration,
    report: impl Fn(&Report) + Send,
    work: impl FnOnce() -> T,
) -> T {
    let over = AtomicBool::new(false);
    std::thread::scope(|scope| {
        scope.spawn(|| report_until(&over, signal, interval, report));
        let _over = Over(&over);
        work()
    })
}

/// Reports as [`during`] says until `over` is set. Each report allows twice
/// the interval until the next.
fn report_until(over: &AtomicBool, signal: &Signal, interval: Duration, report: impl Fn(&Report)) {
    let (mut checkpoint, mut last) = (0, None::<Instant>);
    while !over.load(Ordering::SeqCst) {
        let due = last.is_none_or(|at| at.elapsed() >= interval);
        if signal.ending() && due {
            (checkpoint, last) = (checkpoint + 1, Some(Instant::now()));
            let wait_hint = interval * 2;
            report(&Report::Stopping {
                checkpoint,
                wait_hint,
            });
        }
        std::thread::sleep(LOOK);
    }
}

#[cfg(test)]
mod tests {
    use super::super::lifecycle::Request;
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn a_worker_that_is_busy_is_reported_ending_with_rising_checkpoints() {
        let (signal, seen) = (Signal::default(), Mutex::new(Vec::new()));
        let interval = Duration::from_millis(200);
        let report = |report: &Report| seen.lock().unwrap().push(*report);
        let answer = during(&signal, interval, report, || {
            std::thread::sleep(interval * 2);
            assert!(seen.lock().unwrap().is_empty(), "reported before a stop");
            signal.request(Request::Stop);
            std::thread::sleep(interval * 6);
            7
        });
        assert_eq!(answer, 7);
        let seen = seen.into_inner().unwrap();
        assert!(seen.len() >= 3, "{seen:?}");
        for (report, checkpoint) in seen.iter().zip(1..) {
            let wait_hint = interval * 2;
            let expected = Report::Stopping {
                checkpoint,
                wait_hint,
            };
            assert_eq!(*report, expected);
        }
    }

    #[test]
    fn work_that_panics_ends_the_reports_too() {
        let signal = Signal::default();
        signal.request(Request::Preshutdown);
        let work = || during(&signal, LOOK, |_| {}, || panic!("the work failed"));
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)).is_err());
    }
}
