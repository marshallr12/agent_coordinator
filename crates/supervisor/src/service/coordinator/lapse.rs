//! The host's own attempt after its lease ran out.
//!
//! When a network loss outlasts the lease, the service refuses the release
//! of the ended launch with [`LAPSED`] and the task waits for a recovery.
//! The loop takes ordinary work only, because a recovery of somebody's
//! attempt needs evidence of what they left. Of its own attempt the host
//! has that evidence: it releases only a launch that has ended, whose
//! files are removed whatever became of the attempt, and it registers no
//! job. So it recovers that one attempt at once and releases it, which
//! makes the task ready for the next launch.
//!
//! It never recovers another holder's attempt ([`newest`]), and a project
//! whose recovery is manual refuses the claim: the task then waits for a
//! person, as before.
use super::{Api, Cli, CoordinatorWork, LATE_CLAIM, attempt_args, bounded};
use crate::run_loop::Launch;
use crate::run_loop::lease::Lease;
use crate::run_loop::renewal;
use crate::service::interrupt::Limit;
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

/// The service's code for a call on an attempt whose lease ran out. It
/// answers the same about one that was released, so the attempt's own state
/// decides ([`CoordinatorWork::recover`]).
pub(super) const LAPSED: &str = "lease_expired";
/// What the host says of the attempt it recovers.
const INSPECTED: &str = "agentc-supervisor recovered its own attempt after its lease ran out: \
     the launch has ended, its files are not kept and it registered no job.";

impl<A: Api, C: Cli> CoordinatorWork<A, C> {
    /// Recovers and releases `lease`'s lapsed attempt, with the `summary`
    /// its own release would have carried, within `limit`. What came of it is
    /// recorded and logged, never returned: the launch is settled either way.
    pub(super) fn settle_lapse(
        &self,
        limit: &Limit,
        launch: &Launch,
        lease: &Lease,
        summary: &str,
    ) {
        let settled = self.recover(limit, launch, lease, summary);
        let fields = match &settled {
            Ok(recovery) => json!({"ok": true, "recovery": recovery}),
            Err(error) => json!({"ok": false, "error": format!("{error:#}")}),
        };
        if let Err(error) = self.record("lapse_recovery", launch, lease, fields) {
            eprintln!("agentc-supervisor windows-service: record the lapse recovery: {error:#}");
        }
    }

    /// Claims the recovery of `lease`'s attempt in the launch's session,
    /// resolves it and releases it; returns the recovery attempt's id. The
    /// claim names the task's revision, so a task that changed since it was
    /// read is refused by the service. Like every claim it is not sent after
    /// a stop.
    fn recover(
        &self,
        limit: &Limit,
        launch: &Launch,
        lease: &Lease,
        summary: &str,
    ) -> Result<String> {
        let detail = self.api.task(&self.project, &launch.suggestion.task)?;
        let held = newest(&detail) == Some(lease.attempt.as_str());
        ensure!(held, "the task's newest attempt is not the lapsed one");
        let state = renewal::attempt_state(&detail, &lease.attempt);
        ensure!(
            state.as_deref() != Some("released"),
            "the attempt was released before"
        );
        let revision = detail["revision"].as_u64().context("no task revision")?;
        let args = recovery_claim(&launch.suggestion.task, revision);
        let claiming = self.interrupt.letting_end(LATE_CLAIM);
        let recovery = Lease::parse(&self.call(&claiming, launch, &args, b"")?)?;
        let resolve = json!({"saved_work_checked": true, "running_jobs_checked": true,
                             "disposition": "restart", "summary": INSPECTED});
        let mut args = vec!["recovery".to_owned()];
        args.extend(attempt_args("resolve", &recovery, true));
        self.call(limit, launch, &args, &serde_json::to_vec(&resolve)?)?;
        let release = serde_json::to_vec(&json!({"summary": bounded(summary)}))?;
        let args = attempt_args("release", &recovery, true);
        self.call(limit, launch, &args, &release)?;
        Ok(recovery.attempt)
    }
}

/// The id of the attempt with the highest generation in a task's detail.
fn newest(detail: &Value) -> Option<&str> {
    let attempts = detail["attempts"].as_array()?;
    let last = attempts.iter().max_by_key(|a| a["generation"].as_u64())?;
    last["id"].as_str()
}

/// `claim` of `task`'s recovery at `revision`.
fn recovery_claim(task: &str, revision: u64) -> Vec<String> {
    vec![
        "claim".to_owned(),
        format!("--task={task}"),
        format!("--revision={revision}"),
        "--mode=recovery".to_owned(),
    ]
}

#[cfg(test)]
mod tests;
