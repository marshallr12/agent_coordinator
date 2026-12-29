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
//! A recovery is an attempt too, and the host may be cut off in the middle
//! of one. The launch's record therefore stays until the service has given a
//! final answer, and the next try goes on where the last one ended: an
//! attempt of the launch's own session is the host's ([`standing`]).
//!
//! It never recovers another holder's attempt, and a project whose recovery
//! is manual refuses the claim: the task then waits for a person, as before.
use super::{Api, Cli, CliOutput, CoordinatorWork, LATE_CLAIM, LOCAL_EXIT, LOST_EXIT};
use super::{attempt_args, bounded, reply};
use crate::run_loop::Launch;
use crate::run_loop::lease::Lease;
use crate::service::interrupt::Limit;
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

/// The service's code for a call on an attempt whose lease ran out. It
/// answers the same about one that was released, so the task's own detail
/// decides ([`standing`]).
pub(super) const LAPSED: &str = "lease_expired";
/// The CLI's code for a request it refused by itself.
const NOT_SENT: &str = "invalid_client_input";
/// What the host says of the attempt it recovers.
const INSPECTED: &str = "agentc-supervisor recovered its own attempt after its lease ran out: \
     the launch has ended, its files are not kept and it registered no job.";

/// How the task stands, seen from a lapsed attempt of the host.
#[derive(Debug, PartialEq)]
enum Standing {
    /// Its lease ran out and nobody took the task: to be recovered at this
    /// revision.
    Lapsed(u64),
    /// The host claimed the recovery in an earlier try and still holds it;
    /// `resolved` says whether it was resolved already.
    Recovering { lease: Lease, resolved: bool },
    /// Nothing is left for the host to do, and why.
    Settled(&'static str),
}

/// What a recovery that got its final answer came to: the attempt that was
/// released, or why there was none.
type Outcome = std::result::Result<String, String>;

impl<A: Api, C: Cli> CoordinatorWork<A, C> {
    /// Recovers and releases `lease`'s lapsed attempt, with the `summary`
    /// its own release would have carried, within `limit`. What came of it is
    /// recorded and logged. It fails only while the service has given no
    /// final answer; the launch's record must then stay for another try.
    pub(super) fn settle_lapse(
        &self,
        limit: &Limit,
        launch: &Launch,
        lease: &Lease,
        summary: &str,
    ) -> Result<()> {
        let settled = self.recover(limit, launch, lease, summary);
        let fields = match &settled {
            Ok(Ok(recovery)) => json!({"ok": true, "recovery": recovery}),
            Ok(Err(why)) => json!({"ok": false, "error": why}),
            Err(error) => json!({"ok": false, "again": true, "error": format!("{error:#}")}),
        };
        self.record("lapse_recovery", launch, lease, fields)?;
        settled
            .map(drop)
            .context("the lapsed attempt is not settled yet")
    }

    /// Takes the recovery of `lease`'s attempt, or the one an earlier try
    /// took, resolves it and releases it.
    fn recover(
        &self,
        limit: &Limit,
        launch: &Launch,
        lease: &Lease,
        summary: &str,
    ) -> Result<Outcome> {
        let detail = self.api.task(&self.project, &launch.suggestion.task)?;
        let (recovery, resolved) = match standing(&detail, lease)? {
            Standing::Settled(why) => return Ok(Err(why.to_owned())),
            Standing::Recovering { lease, resolved } => (lease, resolved),
            Standing::Lapsed(revision) => match self.take_recovery(launch, lease, revision)? {
                Ok(taken) => (taken, false),
                Err(refusal) => return Ok(Err(refusal)),
            },
        };
        let resolve = json!({"saved_work_checked": true, "running_jobs_checked": true,
                             "disposition": "restart", "summary": INSPECTED});
        let mut resolving = vec!["recovery".to_owned()];
        resolving.extend(attempt_args("resolve", &recovery, true));
        let releasing = attempt_args("release", &recovery, true);
        let steps = [
            (resolving, resolve),
            (releasing, json!({"summary": bounded(summary)})),
        ];
        for (args, body) in steps.into_iter().skip(usize::from(resolved)) {
            let input = serde_json::to_vec(&body)?;
            if let Err(refusal) = self.asked(limit, launch, lease, &args, &input)? {
                return Ok(Err(refusal));
            }
        }
        Ok(Ok(recovery.attempt))
    }

    /// Claims the recovery at `revision` in the launch's session, which is
    /// connected again first: the service refuses a claim made under an
    /// older policy. Like every claim it is not sent after a stop.
    fn take_recovery(
        &self,
        launch: &Launch,
        lease: &Lease,
        revision: u64,
    ) -> Result<std::result::Result<Lease, String>> {
        self.connect(launch)?;
        let claiming = self.interrupt.letting_end(LATE_CLAIM);
        let args = recovery_claim(&launch.suggestion.task, revision);
        match self.asked(&claiming, launch, lease, &args, b"")? {
            Ok(claimed) => Lease::parse(&claimed).map(Ok),
            Err(refusal) => Ok(Err(refusal)),
        }
    }

    /// Runs one step of the recovery: its answer or the service's refusal.
    /// It fails when there was no final answer.
    fn asked(
        &self,
        limit: &Limit,
        launch: &Launch,
        lease: &Lease,
        args: &[String],
        input: &[u8],
    ) -> Result<std::result::Result<Value, String>> {
        let output = self.change(limit, launch, lease, args, input)?;
        let answer = reply(&args[0], &output);
        if unanswered(&output) {
            bail!("{:#}", answer.err().context("the CLI had no exit code")?);
        }
        Ok(answer.map_err(|refusal| format!("{refusal:#}")))
    }
}

/// Whether `output` says nothing final about what was asked: the answer was
/// lost, the service was unavailable, or the CLI did not send it
/// ([`NOT_SENT`]). Any other [`LOCAL_EXIT`] is a refusal by the service.
fn unanswered(output: &CliOutput) -> bool {
    match output.code {
        None | Some(LOST_EXIT) => true,
        Some(LOCAL_EXIT) => output.failure().code == NOT_SENT,
        Some(_) => false,
    }
}

/// How the task in `detail` stands for the host, whose attempt `lease` was
/// refused with [`LAPSED`]. The newest attempt is the host's when it is that
/// one or belongs to the same session, which only this launch uses.
fn standing(detail: &Value, lease: &Lease) -> Result<Standing> {
    let attempts = detail["attempts"]
        .as_array()
        .context("the task names no attempts")?;
    let newest = (attempts.iter().max_by_key(|a| a["generation"].as_u64()))
        .context("the task has no attempt")?;
    let mine = attempts.iter().find(|a| a["id"] == lease.attempt.as_str());
    let same = newest["id"] == lease.attempt.as_str();
    let ours = mine.is_some_and(|mine| {
        mine["session_id"].is_string() && mine["session_id"] == newest["session_id"]
    });
    if !(same || ours) {
        return Ok(Standing::Settled("another holder has taken the task since"));
    }
    match newest["state"].as_str() {
        Some("active") if !same && detail["work_status"] != "recovery_required" => {
            let lease = held(newest)?;
            let resolved = newest["mode"] != "recovery";
            Ok(Standing::Recovering { lease, resolved })
        }
        Some("active" | "expired") => {
            let revision = detail["revision"].as_u64();
            Ok(Standing::Lapsed(revision.context("no task revision")?))
        }
        Some(_) => Ok(Standing::Settled("the attempt has ended already")),
        None => bail!("the task's newest attempt has no state"),
    }
}

/// The lease of `attempt`, which the host holds, as a task's detail shows
/// it. It is only released, so nothing here says when to renew it.
fn held(attempt: &Value) -> Result<Lease> {
    Ok(Lease {
        attempt: attempt["id"].as_str().context("no attempt id")?.to_owned(),
        generation: attempt["generation"].as_u64().context("no generation")?,
        renew_after_seconds: 60,
        progress_age_ms: 0,
    })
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
