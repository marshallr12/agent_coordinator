//! The resource caps and quiet hours of the Windows supervisor's loop
//! (step 8f): `[windows_supervisor.caps]` and
//! `[windows_supervisor.quiet_hours]`.
//!
//! The caps bound each launch's Job Object (processes, committed memory,
//! processor share) and how many launches the loop admits at once. The
//! Linux host sets none of the per-launch bounds, so the defaults here are
//! the bounds every Windows fixture launch already had, with no processor
//! cap. The loop runs one launch at a time on both hosts, so the only
//! concurrency caps it can honor are 1 and 0 (admit nothing).
//!
//! Quiet hours are a span of the host's local time in which the loop
//! admits nothing and drains a launch that is still running: it is asked
//! to stop and killed `[run] drain_seconds` later. Off by default, as on
//! Linux, where quiet hours are an optional cron job that holds the kill
//! switch and lets running launches finish.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

/// The most MiB a memory cap can name: its byte count must fit a `usize`.
const MOST_MB: usize = usize::MAX >> 20;
/// The minutes of one day.
const DAY: u32 = 24 * 60;

/// The `[windows_supervisor.caps]` table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct Caps {
    /// The most launches admitted at once: 1, or 0 to admit nothing.
    pub concurrent_launches: u32,
    /// The most processes alive in one launch at once.
    pub processes: u32,
    /// The most memory one process of a launch may commit, in MiB.
    pub process_memory_mb: usize,
    /// The most memory a whole launch may commit, in MiB.
    pub job_memory_mb: usize,
    /// The most processor time a launch gets, as a percentage of all the
    /// host's processors together; 0 sets no cap.
    pub cpu_percent: u32,
}

impl Default for Caps {
    fn default() -> Self {
        Self {
            concurrent_launches: 1,
            processes: 16,
            process_memory_mb: 512,
            job_memory_mb: 1024,
            cpu_percent: 0,
        }
    }
}

impl Caps {
    /// Refuses caps the host could not honor, before anything is opened.
    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.concurrent_launches <= 1,
            "windows_supervisor.caps.concurrent_launches must be 1 or 0: \
             the loop runs one launch at a time"
        );
        ensure!(
            self.processes >= 1,
            "windows_supervisor.caps.processes must be at least 1"
        );
        for (name, mb) in [
            ("process_memory_mb", self.process_memory_mb),
            ("job_memory_mb", self.job_memory_mb),
        ] {
            ensure!(
                (1..=MOST_MB).contains(&mb),
                "windows_supervisor.caps.{name} must be 1 to {MOST_MB}"
            );
        }
        ensure!(
            self.cpu_percent <= 100,
            "windows_supervisor.caps.cpu_percent must be 0 (no cap) to 100"
        );
        Ok(())
    }

    /// Why no further launch is admitted while `running` launches are
    /// held, if none is.
    pub fn refusal(&self, running: usize) -> Option<String> {
        let cap = self.concurrent_launches;
        let reached = running >= usize::try_from(cap).unwrap_or(usize::MAX);
        reached.then(|| {
            format!("the concurrency cap is reached: {running} of {cap} launches are held")
        })
    }
}

/// The `[windows_supervisor.quiet_hours]` table.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct QuietHours {
    /// The quiet span in the host's local time, `HH:MM-HH:MM`; it may pass
    /// midnight. Empty: there are no quiet hours.
    pub window: String,
}

impl QuietHours {
    /// Refuses a window that is not two different times of day.
    pub fn validate(&self) -> Result<()> {
        self.span().map(|_| ())
    }

    /// The span's first and first-later minute of the day; `None` when
    /// there are no quiet hours.
    fn span(&self) -> Result<Option<(u32, u32)>> {
        if self.window.is_empty() {
            return Ok(None);
        }
        let shape = "windows_supervisor.quiet_hours.window must be HH:MM-HH:MM";
        let (start, end) = self.window.split_once('-').context(shape)?;
        let (start, end) = (minute(start).context(shape)?, minute(end).context(shape)?);
        ensure!(start != end, "{shape} with two different times");
        Ok(Some((start, end)))
    }

    /// Why nothing runs at `local_minute` (minutes since local midnight),
    /// if it is inside the quiet span. The span holds its first minute and
    /// not its last, and wraps past midnight when it ends before it starts.
    pub fn refusal(&self, local_minute: u32) -> Option<String> {
        let (start, end) = self.span().ok().flatten()?;
        let now = local_minute % DAY;
        let inside = if start < end {
            (start..end).contains(&now)
        } else {
            now >= start || now < end
        };
        inside.then(|| format!("quiet hours ({})", self.window))
    }
}

/// The minute of the day `text` (`HH:MM`, two digits each) names.
fn minute(text: &str) -> Option<u32> {
    let (hour, minute) = text.split_once(':')?;
    let two_digits = |part: &str| part.len() == 2 && part.bytes().all(|b| b.is_ascii_digit());
    if !two_digits(hour) || !two_digits(minute) {
        return None;
    }
    let (hour, minute): (u32, u32) = (hour.parse().ok()?, minute.parse().ok()?);
    (hour < 24 && minute < 60).then_some(hour * 60 + minute)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_default_caps_are_one_launch_with_the_fixture_bounds_and_no_processor_cap() {
        let caps = Caps::default();
        caps.validate().unwrap();
        let bounds = (caps.processes, caps.process_memory_mb, caps.job_memory_mb);
        assert_eq!(bounds, (16, 512, 1024));
        assert_eq!((caps.concurrent_launches, caps.cpu_percent), (1, 0));
    }

    #[test]
    fn caps_the_host_could_not_honor_are_refused() {
        let broken: [fn(&mut Caps); 6] = [
            |c| c.concurrent_launches = 2,
            |c| c.processes = 0,
            |c| c.process_memory_mb = 0,
            |c| c.job_memory_mb = MOST_MB + 1,
            |c| c.cpu_percent = 101,
            |c| c.job_memory_mb = 0,
        ];
        for (index, change) in broken.iter().enumerate() {
            let mut caps = Caps::default();
            change(&mut caps);
            assert!(caps.validate().is_err(), "case {index}");
        }
    }

    #[test]
    fn a_reached_concurrency_cap_refuses_and_a_cap_of_none_refuses_always() {
        let one = Caps::default();
        assert_eq!(one.refusal(0), None);
        let reached = one.refusal(1).unwrap();
        assert!(reached.contains("1 of 1 launches"), "{reached}");
        let none = Caps {
            concurrent_launches: 0,
            ..Caps::default()
        };
        none.validate().unwrap();
        assert!(none.refusal(0).unwrap().contains("0 of 0"));
    }

    /// Quiet hours over `window`.
    fn quiet(window: &str) -> QuietHours {
        QuietHours {
            window: window.into(),
        }
    }

    #[test]
    fn no_window_means_no_quiet_hours() {
        let off = QuietHours::default();
        off.validate().unwrap();
        for minute in [0, 12 * 60, DAY - 1] {
            assert_eq!(off.refusal(minute), None);
        }
    }

    #[test]
    fn a_window_holds_its_first_minute_and_not_its_last() {
        let day = quiet("09:00-17:30");
        day.validate().unwrap();
        let inside = [9 * 60, 12 * 60, 17 * 60 + 29];
        let outside = [0, 8 * 60 + 59, 17 * 60 + 30, DAY - 1];
        assert!(inside.iter().all(|m| day.refusal(*m).is_some()));
        assert!(outside.iter().all(|m| day.refusal(*m).is_none()));
        assert_eq!(day.refusal(9 * 60).unwrap(), "quiet hours (09:00-17:30)");
    }

    #[test]
    fn a_window_that_ends_before_it_starts_passes_midnight() {
        let night = quiet("22:00-06:00");
        night.validate().unwrap();
        let inside = [22 * 60, DAY - 1, 0, 5 * 60 + 59];
        let outside = [6 * 60, 12 * 60, 21 * 60 + 59];
        assert!(inside.iter().all(|m| night.refusal(*m).is_some()));
        assert!(outside.iter().all(|m| night.refusal(*m).is_none()));
    }

    #[test]
    fn a_malformed_window_is_refused() {
        for window in [
            "22:00",
            "22:00-22:00",
            "24:00-06:00",
            "9:00-17:00",
            "22:60-06:00",
            "a-b",
        ] {
            assert!(quiet(window).validate().is_err(), "{window}");
        }
    }
}
