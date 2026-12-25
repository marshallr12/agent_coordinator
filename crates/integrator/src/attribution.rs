//! Step 6 of an integration (p4-design §3; plan-final "Reproducible flake
//! attribution"), acting on the verdicts of `flake.rs`. The latest attempt
//! of each required check on R decides, as it does for push authority:
//! a failure or an attempt without a result is rerun (only failed and
//! cancelled jobs rerun), a pass after a failure is `flaky` and R proceeds,
//! and a failure is reproduced once the deciding attempt and at least one
//! other attempt failed. A reproduced failure goes back to the author only
//! when the same check passed on the target tip X (a mechanical revert,
//! which has no author, is then reported not mechanical, see `reverts.rs`); when it fails on X too
//! (`fix_target`, verdict `target_failing`) or X has no result for it
//! (`fix_target`, verdict `target_unverified`) the subject is skipped until
//! X moves or X's check passes, and while X's run is still going the gate
//! waits. X's pass counts only when it started after R's first failure of
//! the check: an older one may predate a change outside the commit (an
//! advisory database, a toolchain or runner image), so that job is rerun on
//! X (at most [`MAX_RERUNS`] times per result; a refused rerun leaves X
//! unverified, one that only means the run is going waits) and the fresh
//! result attributes. The report names the X result relied on. A check that [`MAX_RERUNS`] reruns leave undecided, or a rerun
//! request the checks source refuses, skips the subject with a `flaky`
//! report; a refusal that only means the run is still going waits instead.
//! A failure that is `target_failing` on a fresh X result is still exempt
//! when the service roster declares the check's inputs and they are
//! identical in R and X (`exempt.rs`): R then proceeds.
//! A job CI never started is neither a failure nor a pass, on R or on X: it
//! is asked for again until CI runs it (`unstarted.rs`).
//! A cycle polls R's checks once (and X's only for a reproduced failure)
//! and never waits for a rerun: a requested rerun keeps the gate at
//! `ChecksPending` until a newer attempt of its run appears and completes.
use crate::checks::{CheckRun, ChecksSource};
use crate::exempt::Exempt;
use crate::flake::{
    Blame, CheckAttempts, MAX_RERUNS, OnTarget, Verdict, blame, latest_attempts, on_target,
};
use crate::gates::{short_digest, target_report};
use crate::integrate::{Integrator, Job, Step};
use crate::service::{Cite, NewReport, ResultRecord};
use crate::unstarted::still_running;
use anyhow::Result;
use serde_json::{Value, json};

/// Checks paired with their verdicts.
type Judged<'a> = Vec<(&'a CheckAttempts, Verdict)>;

/// What attributing one reproduced failure found.
enum Found {
    /// The check passed on X: the candidate broke it; the evidence text.
    Author(String),
    /// X's run is going or was rerun; a later cycle decides.
    Wait,
    /// Not the author's and not exempt: the reason the subject is skipped.
    Target(String),
    /// Exempt: the declared inputs are unchanged and X fails it too.
    Exempt,
}

impl<C: ChecksSource> Integrator<C> {
    /// True while a rerun requested for `result` has not produced a newer
    /// attempt of its run yet.
    pub(crate) fn rerun_in_flight(&self, result: &ResultRecord, checks: &[CheckAttempts]) -> bool {
        let runs = checks.iter().flat_map(|check| &check.attempts);
        latest_attempts(runs).into_iter().any(|(run_id, attempt)| {
            let rerun = self.state.rerun_of(&result.id, run_id);
            rerun.count > 0 && rerun.attempt >= attempt
        })
    }

    /// Judges every check once all latest attempts completed: reruns what
    /// needs another attempt, reports flaky and undecided checks, and
    /// attributes reproduced failures. `None` lets R proceed.
    pub(crate) async fn attribute(
        &mut self,
        job: &Job,
        result: &ResultRecord,
        checks: &[CheckAttempts],
    ) -> Result<Option<Step>> {
        let judged = self.judge(result, checks);
        let rerun = pick(&judged, Verdict::Rerun);
        if !rerun.is_empty() {
            return self.rerun(job, result, &rerun).await.map(Some);
        }
        self.report_flaky(job, result, &pick(&judged, Verdict::Flaky), "flaky")
            .await;
        let undecided = pick(&judged, Verdict::Undecided);
        self.report_flaky(job, result, &undecided, "no_result")
            .await;
        let reproduced = pick(&judged, Verdict::Reproduced);
        if !reproduced.is_empty()
            && let Some(step) = self.attribute_reproduced(job, result, &reproduced).await?
        {
            return Ok(Some(step));
        }
        let unstarted = pick(&judged, Verdict::Unstarted);
        if !unstarted.is_empty() {
            let reason = self.unstarted_result(job, result, &unstarted).await?;
            return Ok(Some(Step::Blocked(reason)));
        }
        Ok((!undecided.is_empty()).then(|| Step::Blocked(undecided_reason(result, &undecided))))
    }

    /// Each check's verdict, given the reruns requested for its deciding run.
    fn judge<'a>(&self, result: &ResultRecord, checks: &'a [CheckAttempts]) -> Judged<'a> {
        let judge = |check: &'a CheckAttempts| {
            let reruns = self.state.rerun_of(&result.id, check.deciding().run_id);
            (check, check.verdict(reruns.counted()))
        };
        checks.iter().map(judge).collect()
    }

    /// Posts one `flaky` report per check with the given report verdict.
    async fn report_flaky(
        &self,
        job: &Job,
        result: &ResultRecord,
        checks: &[&CheckAttempts],
        verdict: &str,
    ) {
        for check in checks {
            let report = flaky_report(job, result, check, verdict);
            self.report_best_effort(&job.project, report).await;
        }
    }

    /// Reruns the failed jobs of each deciding run, once per run, and
    /// records each request; a refused request skips the subject instead,
    /// except one that only means the run is still going, which waits.
    async fn rerun(
        &mut self,
        job: &Job,
        result: &ResultRecord,
        checks: &[&CheckAttempts],
    ) -> Result<Step> {
        let deciding = checks.iter().map(|check| check.deciding());
        for (run_id, attempt) in latest_attempts(deciding) {
            let request = self.checks.rerun_failed_jobs(job.repo.as_ref(), run_id);
            if let Err(error) = request.await {
                if still_running(&error) {
                    eprintln!(
                        "agentc-integrator: {}: run {run_id} of R {} is still running: {error:#}",
                        job.project, result.r
                    );
                    return Ok(Step::ChecksPending);
                }
                return Ok(self
                    .rerun_refused(job, result, (run_id, attempt), &error)
                    .await);
            }
            self.state.record_rerun(&result.id, run_id, attempt)?;
        }
        Ok(Step::ChecksPending)
    }

    /// Logs and reports a refused rerun request and skips the subject for
    /// this cycle; the next cycle asks again.
    pub(crate) async fn rerun_refused(
        &self,
        job: &Job,
        result: &ResultRecord,
        (run_id, attempt): (i64, i64),
        error: &anyhow::Error,
    ) -> Step {
        let reason = format!("rerun_refused: run {run_id} of R {}: {error:#}", result.r);
        eprintln!("agentc-integrator: {}: {reason}", job.project);
        let report = NewReport {
            kind: "flaky",
            dedupe_key: format!("{}:{run_id}:rerun_refused", result.id),
            task_id: Some(job.item.subject_task_id.clone()),
            submission_id: Some(result.submission_id.clone()),
            result_id: Some(result.id.clone()),
            details: json!({"verdict": "rerun_refused", "r": result.r, "run_id": run_id,
                "run_attempt": attempt, "error": format!("{error:#}"), "blocks_subject": true}),
        };
        self.report_best_effort(&job.project, report).await;
        Step::Blocked(reason)
    }

    /// Blames the author when any reproduced failure passed on X; waits
    /// while X's run is going; otherwise reports target problems and skips.
    /// `None` when every reproduced failure is exempt (`exempt.rs`) and R
    /// may proceed.
    async fn attribute_reproduced(
        &mut self,
        job: &Job,
        result: &ResultRecord,
        reproduced: &[&CheckAttempts],
    ) -> Result<Option<Step>> {
        let (mut author, mut target, mut waiting) = (Vec::new(), Vec::new(), false);
        for check in reproduced {
            match self.attribute_one(job, result, check).await? {
                Found::Author(evidence) => author.push(evidence),
                Found::Target(reason) => target.push(reason),
                Found::Wait => waiting = true,
                Found::Exempt => {}
            }
        }
        if !author.is_empty() {
            return self
                .author_failed(job, result, &author.join("; "))
                .await
                .map(Some);
        }
        Ok(match (waiting, target.is_empty()) {
            (true, _) => Some(Step::ChecksPending),
            (false, false) => Some(Step::Blocked(target.join("; "))),
            (false, true) => None,
        })
    }

    /// Attributes one reproduced failure from the same check on X. A failure
    /// that also fails on X is exempt when the check declares inputs that
    /// are identical in R and X (`exempt.rs`).
    async fn attribute_one(
        &mut self,
        job: &Job,
        result: &ResultRecord,
        check: &CheckAttempts,
    ) -> Result<Found> {
        let x = self.target_state(job, check).await?;
        let blamed = match blame(&x) {
            Blame::Refresh => self.refresh_target(job, result, &x).await?,
            blamed => blamed,
        };
        Ok(match blamed {
            Blame::Author => Found::Author(author_evidence(job, result, check, &x)),
            Blame::Wait => Found::Wait,
            Blame::Unstarted => match &x {
                OnTarget::Unstarted(latest) => {
                    let asked = self.unstarted_target(job, result, check, latest).await?;
                    asked.map_or(Found::Wait, Found::Target)
                }
                _ => Found::Wait,
            },
            Blame::Target => match self.exempt_failure(job, result, check, &x).await? {
                Exempt::Yes => Found::Exempt,
                Exempt::Wait => Found::Wait,
                Exempt::No => {
                    Found::Target(self.target_failure(job, result, check, &x, blamed).await)
                }
            },
            blamed => Found::Target(self.target_failure(job, result, check, &x, blamed).await),
        })
    }

    /// A reproduced failure that passes on X: the author gets a
    /// `check_failed` revise citing the result, except that a mechanical
    /// revert has no author and is reported not mechanical instead.
    async fn author_failed(
        &self,
        job: &Job,
        result: &ResultRecord,
        evidence: &str,
    ) -> Result<Step> {
        if let Some(revert) = &job.item.revert_task_id {
            return self.revert_check_failed(job, revert, evidence).await;
        }
        let cite = Cite {
            result_id: Some(&result.id),
            ..Cite::default()
        };
        self.revise(job, ("check_failed", evidence), cite).await
    }

    /// The same check on the target tip X (one poll of X), whose pass
    /// counts only when it started after R's first failure of the check.
    async fn target_state(&self, job: &Job, check: &CheckAttempts) -> Result<OnTarget> {
        let wanted = std::slice::from_ref(&check.check);
        let runs = self
            .checks
            .check_runs(job.repo.as_ref(), &job.x, wanted)
            .await?;
        let since = check.first_failure_started();
        Ok(on_target(&runs, &check.check, &job.x, since))
    }

    /// Asks for a fresh result of a check whose only pass on X is stale:
    /// reruns its newest job on X once per attempt, at most [`MAX_RERUNS`]
    /// times per result, and waits for the new attempt. A refused rerun
    /// leaves X unverified unless it only means the run is going.
    async fn refresh_target(
        &mut self,
        job: &Job,
        result: &ResultRecord,
        x: &OnTarget,
    ) -> Result<Blame> {
        let OnTarget::Stale { latest, .. } = x else {
            return Ok(Blame::Wait);
        };
        self.rerun_target(job, result, latest).await
    }

    /// Reruns X's job `latest` once per attempt, at most [`MAX_RERUNS`]
    /// times per result, and waits for the new attempt (see
    /// [`Self::refresh_target`]).
    pub(crate) async fn rerun_target(
        &mut self,
        job: &Job,
        result: &ResultRecord,
        latest: &CheckRun,
    ) -> Result<Blame> {
        let rerun = self.state.rerun_of(&result.id, latest.run_id);
        if rerun.count > 0 && rerun.attempt >= latest.run_attempt {
            return Ok(Blame::Wait);
        }
        if rerun.counted() >= MAX_RERUNS {
            return Ok(Blame::Unverified);
        }
        if let Err(error) = self.checks.rerun_job(job.repo.as_ref(), latest).await {
            eprintln!(
                "agentc-integrator: {}: rerun of run {} on target {} for R {}: {error:#}",
                job.project, latest.run_id, job.x, result.r
            );
            return Ok(if still_running(&error) {
                Blame::Wait
            } else {
                Blame::Unverified
            });
        }
        self.state
            .record_rerun(&result.id, latest.run_id, latest.run_attempt)?;
        Ok(Blame::Wait)
    }

    /// Reports a reproduced failure that is not the author's and returns
    /// the reason the subject is skipped.
    async fn target_failure(
        &self,
        job: &Job,
        result: &ResultRecord,
        check: &CheckAttempts,
        x: &OnTarget,
        blame: Blame,
    ) -> String {
        let (verdict, on_target) = target_verdict(x, blame);
        let report = fix_target_report(job, result, check, x, verdict);
        self.report_best_effort(&job.project, report).await;
        format!(
            "{verdict}: {} failed on R {} and {on_target} on target {}",
            check.check.check_name, result.r, job.x
        )
    }
}

/// The checks with verdict `wanted`.
fn pick<'a>(judged: &Judged<'a>, wanted: Verdict) -> Vec<&'a CheckAttempts> {
    let matching = judged.iter().filter(|(_, v)| *v == wanted);
    matching.map(|(check, _)| *check).collect()
}

/// Why the subject is skipped when checks stay without a decision.
fn undecided_reason(result: &ResultRecord, checks: &[&CheckAttempts]) -> String {
    let names: Vec<&str> = checks
        .iter()
        .map(|check| check.check.check_name.as_str())
        .collect();
    format!(
        "no_result: {} on R {} after {MAX_RERUNS} reruns",
        names.join(", "),
        result.r
    )
}

/// The report verdict for a failure that is not the author's, and what the
/// check did on X.
fn target_verdict(x: &OnTarget, blame: Blame) -> (&'static str, &'static str) {
    match (blame, x) {
        (Blame::Unverified, OnTarget::Stale { .. }) => {
            ("target_unverified", "has no pass since R first failed")
        }
        (Blame::Unverified, _) => ("target_unverified", "has no result"),
        _ => ("target_failing", "fails too"),
    }
}

/// "run N attempt M completed T" for evidence text.
fn result_label(run: &CheckRun) -> String {
    let completed = run.completed_at.as_deref().unwrap_or("at an unknown time");
    format!("{} completed {completed}", run_label(run))
}

/// The X result an attribution relied on, for report details: the run id,
/// attempt, conclusion and completion time, and whether it is a stale pass.
pub(crate) fn target_result(x: &OnTarget) -> Value {
    let (run, stale) = match x {
        OnTarget::Passed(run) | OnTarget::Failed(run) => (run, false),
        OnTarget::Stale { passed, .. } => (passed, true),
        OnTarget::Running | OnTarget::Unknown | OnTarget::Unstarted(_) => return Value::Null,
    };
    json!({"run_id": run.run_id, "run_attempt": run.run_attempt,
        "conclusion": run.conclusion, "started_at": run.started_at,
        "completed_at": run.completed_at, "stale": stale})
}

/// The run id, attempt and conclusion of each run, for report details.
fn attempt_list<'a>(runs: impl Iterator<Item = &'a CheckRun>) -> Value {
    let list: Vec<Value> = runs
        .map(|run| {
            json!({"run_id": run.run_id, "run_attempt": run.run_attempt,
                "conclusion": run.conclusion})
        })
        .collect();
    Value::Array(list)
}

/// "run N attempt M" for evidence text.
fn run_label(run: &CheckRun) -> String {
    format!("run {} attempt {}", run.run_id, run.run_attempt)
}

/// The `check_failed` evidence for one check: the failed attempts on R that
/// reproduce it and the passing run on X it relied on.
fn author_evidence(
    job: &Job,
    result: &ResultRecord,
    check: &CheckAttempts,
    x: &OnTarget,
) -> String {
    let failed: Vec<String> = check.failures().map(run_label).collect();
    let passing = match x {
        OnTarget::Passed(run) => result_label(run),
        _ => String::new(),
    };
    format!(
        "{} failed on R {} ({}) and passed on target {} ({passing})",
        check.check.check_name,
        result.r,
        failed.join(", "),
        job.x
    )
}

/// A `flaky` report for one check of one result, with its attempts, keyed
/// by result, check and report verdict (`flaky` or `no_result`).
fn flaky_report(
    job: &Job,
    result: &ResultRecord,
    check: &CheckAttempts,
    verdict: &str,
) -> NewReport {
    let name = &check.check.check_name;
    NewReport {
        kind: "flaky",
        dedupe_key: format!("{}:{name}:{verdict}", result.id),
        task_id: Some(job.item.subject_task_id.clone()),
        submission_id: Some(result.submission_id.clone()),
        result_id: Some(result.id.clone()),
        details: json!({"verdict": verdict, "check_name": name,
            "identity": check.check.identity, "r": result.r,
            "attempts": attempt_list(check.attempts.iter()),
            "blocks_subject": verdict != "flaky"}),
    }
}

/// The `fix_target` report for one check on target tip X, keyed by target,
/// X, verdict and check so every subject blocked on it shares one report.
pub(crate) fn fix_target_report(
    job: &Job,
    result: &ResultRecord,
    check: &CheckAttempts,
    x: &OnTarget,
    verdict: &str,
) -> NewReport {
    let target = job.target_key();
    let key = format!(
        "{}:{}:{verdict}:{}",
        short_digest(&target),
        job.x,
        check.check.check_name
    );
    let details = json!({"verdict": verdict, "repository_url": job.item.repository_url,
        "target_branch": job.item.target_branch, "x": job.x,
        "check_name": check.check.check_name, "identity": check.check.identity,
        "result_id": result.id, "r": result.r, "failed_on_r": attempt_list(check.failures()),
        "target_result": target_result(x), "blocks_subject": true});
    target_report("fix_target", key, details)
}
