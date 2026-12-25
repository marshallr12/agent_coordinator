//! A required check whose job CI never started (a billing or spending limit,
//! no runner). GitHub completes such a job as `failure`, but it says nothing
//! about the commit, so `flake.rs` counts it as no result and no receipt
//! records it. Here it is asked for again, on R or on the target tip X, for
//! as long as it takes: the wait between requests starts at
//! `unstarted_rerun_wait_seconds` and doubles up to two hours, and these
//! reruns do not count against `MAX_RERUNS`, so the subject proceeds on its
//! own once CI runs jobs again. Meanwhile it is skipped, and the block
//! reason and a `flaky` report with verdict `ci_not_started` say that CI did
//! not start the job, with the job's annotation when it can be read.
use crate::checks::{CheckRun, ChecksSource};
use crate::flake::CheckAttempts;
use crate::integrate::{Integrator, Job};
use crate::service::{NewReport, ResultRecord};
use anyhow::Result;
use serde_json::json;

/// Where the never-started job is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    /// On R: the run's failed jobs are rerun.
    Result,
    /// On the target tip X: only that job is rerun.
    Target,
}

/// What asking CI for a never-started job again came to.
pub(crate) enum Asked {
    /// The new attempt is requested but not shown yet, or the run is going.
    InFlight,
    /// The request was made.
    Requested,
    /// The next request is due in this many seconds.
    Later(u64),
    /// The checks source refused the request.
    Refused(anyhow::Error),
}

impl Asked {
    /// The end of the block reason.
    fn next(&self) -> String {
        match self {
            Self::InFlight => "awaiting the rerun".into(),
            Self::Requested => "rerun requested".into(),
            Self::Later(seconds) => format!("next rerun request in {seconds}s"),
            Self::Refused(error) => format!("rerun refused: {error:#}"),
        }
    }
}

impl<C: ChecksSource> Integrator<C> {
    /// Asks again for every check on R whose job never started, and returns
    /// why the subject is skipped.
    pub(crate) async fn unstarted_result(
        &mut self,
        job: &Job,
        result: &ResultRecord,
        checks: &[&CheckAttempts],
    ) -> Result<String> {
        let mut reasons = Vec::with_capacity(checks.len());
        for check in checks {
            let run = check.deciding();
            let said = self.report_unstarted(job, result, check, run, Side::Result);
            let said = said.await;
            let asked = self.ask_again(job, result, run, Side::Result).await?;
            if let Asked::Refused(error) = &asked {
                let refused = (run.run_id, run.run_attempt);
                self.rerun_refused(job, result, refused, error).await;
            }
            reasons.push(format!("{said}; {}", asked.next()));
        }
        Ok(reasons.join("; "))
    }

    /// Asks again for the job of `check` that never started on X. `None`
    /// while the requested attempt is awaited; else why the subject is
    /// skipped.
    pub(crate) async fn unstarted_target(
        &mut self,
        job: &Job,
        result: &ResultRecord,
        check: &CheckAttempts,
        latest: &CheckRun,
    ) -> Result<Option<String>> {
        let asked = self.ask_again(job, result, latest, Side::Target).await?;
        if matches!(asked, Asked::InFlight) {
            return Ok(None);
        }
        let said = self.report_unstarted(job, result, check, latest, Side::Target);
        Ok(Some(format!("{}; {}", said.await, asked.next())))
    }

    /// Requests a rerun of the never-started `run` when one is due, and
    /// records the request.
    async fn ask_again(
        &mut self,
        job: &Job,
        result: &ResultRecord,
        run: &CheckRun,
        side: Side,
    ) -> Result<Asked> {
        let record = self.state.rerun_of(&result.id, run.run_id);
        if record.count > 0 && record.attempt >= run.run_attempt {
            return Ok(Asked::InFlight);
        }
        let now = chrono::Utc::now().timestamp_millis();
        let left = record.unstarted_wait(self.config.unstarted_rerun_wait_seconds, now);
        if left > 0 {
            return Ok(Asked::Later(left));
        }
        let repo = job.repo.as_ref();
        let request = match side {
            Side::Result => self.checks.rerun_failed_jobs(repo, run.run_id).await,
            Side::Target => self.checks.rerun_job(repo, run).await,
        };
        let (accepted, asked) = match request {
            Ok(()) => (Some(run.run_attempt), Asked::Requested),
            Err(error) if still_running(&error) => return Ok(Asked::InFlight),
            Err(error) => (None, Asked::Refused(error)),
        };
        self.state
            .record_unstarted(&result.id, run.run_id, accepted, now)?;
        Ok(asked)
    }

    /// Reports that CI did not start `run` and returns the same in words.
    /// An annotation that cannot be read is only logged.
    async fn report_unstarted(
        &self,
        job: &Job,
        result: &ResultRecord,
        check: &CheckAttempts,
        run: &CheckRun,
        side: Side,
    ) -> String {
        let annotation = self.checks.annotation(job.repo.as_ref(), run).await;
        let annotation = annotation.unwrap_or_else(|error| {
            eprintln!(
                "agentc-integrator: {}: annotation of run {}: {error:#}",
                job.project, run.run_id
            );
            None
        });
        let report = unstarted_report(job, result, check, run, (side, annotation.as_deref()));
        self.report_best_effort(&job.project, report).await;
        let place = match side {
            Side::Result => format!("R {}", result.r),
            Side::Target => format!("target {}", job.x),
        };
        let said = annotation
            .map(|text| format!(": {text}"))
            .unwrap_or_default();
        format!(
            "ci_not_started: CI did not start {} on {place} (run {} attempt {}){said}",
            check.check.check_name, run.run_id, run.run_attempt
        )
    }
}

/// True when a refused rerun only means the run still has jobs going (GitHub
/// answers `403 This workflow is already running`, or says the run is not
/// completed), so asking again once it finishes is expected to work.
pub(crate) fn still_running(error: &anyhow::Error) -> bool {
    let message = format!("{error:#}").to_lowercase();
    ["already running", "not completed", "still in progress"]
        .iter()
        .any(|phrase| message.contains(phrase))
}

/// The `flaky` report for a never-started job. On R it is keyed by result,
/// check and the attempts that did start, so a later outage is a new report;
/// on the target by result, check and X.
fn unstarted_report(
    job: &Job,
    result: &ResultRecord,
    check: &CheckAttempts,
    run: &CheckRun,
    (side, annotation): (Side, Option<&str>),
) -> NewReport {
    let name = &check.check.check_name;
    let started = check.attempts.iter().filter(|a| !a.never_started()).count();
    let (key, x) = match side {
        Side::Result => (started.to_string(), None),
        Side::Target => (job.x.clone(), Some(&job.x)),
    };
    let mut details = json!({"verdict": "ci_not_started", "check_name": name,
        "identity": check.check.identity, "r": result.r, "run_id": run.run_id,
        "run_attempt": run.run_attempt, "annotation": annotation,
        "reason": "CI did not start the job; check billing, the spending limit and \
            runner availability",
        "blocks_subject": true});
    if let Some(x) = x {
        details["x"] = json!(x);
    }
    NewReport {
        kind: "flaky",
        dedupe_key: format!("{}:{name}:ci_not_started:{key}", result.id),
        task_id: Some(job.item.subject_task_id.clone()),
        submission_id: Some(result.submission_id.clone()),
        result_id: Some(result.id.clone()),
        details,
    }
}
