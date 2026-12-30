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
use crate::run_loop::unanswered::{self, Unanswered};
use crate::service::interrupt::Limit;
use crate::shadow::ReadRefused;
use anyhow::{Context, Result};
use serde_json::{Value, json};

/// The service's code for a call on an attempt whose lease ran out. It
/// answers the same about one that was released, so the task's own detail
/// decides ([`standing`]).
pub(super) const LAPSED: &str = "lease_expired";
/// The CLI's code for a request it refused by itself.
const NOT_SENT: &str = "invalid_client_input";
/// The CLI's code when the service wants another build of it. Nothing was
/// sent, and a restart with the right CLI can go on.
const OTHER_CLI: &str = "client_upgrade_required";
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

/// A final answer of the service: what was asked for, or its refusal. An
/// `Err` around it means that there was none yet.
type Answer<T> = std::result::Result<T, String>;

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
        let mut fields = match &settled {
            Ok(Ok(recovery)) => json!({"ok": true, "recovery": recovery}),
            Ok(Err(why)) => json!({"ok": false, "error": why}),
            Err(error) => json!({"ok": false, "again": true, "error": format!("{error:#}")}),
        };
        fields["summary"] = json!(summary);
        self.record("lapse_recovery", launch, lease, fields)?;
        settled
            .map(drop)
            .context("the lapsed attempt is not settled yet")
    }

    /// Takes the recovery of `lease`'s attempt, or the one an earlier try
    /// took, and finishes it: the recovery attempt's id.
    fn recover(
        &self,
        limit: &Limit,
        launch: &Launch,
        lease: &Lease,
        summary: &str,
    ) -> Result<Answer<String>> {
        let detail = match self.api.task(&self.project, &launch.suggestion.task) {
            Err(error) if error.is::<ReadRefused>() => return Ok(Err(format!("{error:#}"))),
            read => read.map_err(|error| Unanswered(format!("{error:#}")))?,
        };
        let taken = match standing(&detail, lease) {
            Standing::Settled(why) => Err(why.to_owned()),
            Standing::Recovering { lease, resolved } => Ok((lease, resolved)),
            Standing::Lapsed(revision) => {
                (self.take_recovery(launch, lease, revision)?).map(|recovery| (recovery, false))
            }
        };
        match taken {
            Ok((recovery, resolved)) => self.finish(limit, launch, &recovery, resolved, summary),
            Err(refusal) => Ok(Err(refusal)),
        }
    }

    /// Claims the recovery at `revision` in the launch's session, which is
    /// connected again first: the service refuses a claim made under an
    /// older policy. Like every claim it is not sent after a stop.
    fn take_recovery(
        &self,
        launch: &Launch,
        lease: &Lease,
        revision: u64,
    ) -> Result<Answer<Lease>> {
        let connecting = self.interrupt.at_once();
        let connected = self.asked(&connecting, launch, lease, &self.connect_args(), b"")?;
        if let Err(refusal) = connected {
            return Ok(Err(refusal));
        }
        let claiming = self.interrupt.letting_end(LATE_CLAIM);
        let args = recovery_claim(&launch.suggestion.task, revision);
        match self.asked(&claiming, launch, lease, &args, b"")? {
            Ok(claimed) => Lease::parse(&claimed).map(Ok),
            Err(refusal) => Ok(Err(refusal)),
        }
    }

    /// Resolves `recovery` unless that was `resolved` before, and releases
    /// it.
    fn finish(
        &self,
        limit: &Limit,
        launch: &Launch,
        recovery: &Lease,
        resolved: bool,
        summary: &str,
    ) -> Result<Answer<String>> {
        let steps = [resolution(recovery), handoff(recovery, summary)];
        for (args, body) in steps.into_iter().skip(usize::from(resolved)) {
            let input = serde_json::to_vec(&body)?;
            if let Err(refusal) = self.asked(limit, launch, recovery, &args, &input)? {
                return Ok(Err(refusal));
            }
        }
        Ok(Ok(recovery.attempt.clone()))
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
    ) -> Result<Answer<Value>> {
        let output = self.change(limit, launch, lease, args, input)?;
        if not_final(&output) {
            return Err(unanswered::failed(&args[0], &output.failure()));
        }
        Ok(reply(&args[0], &output).map_err(|refusal| format!("{refusal:#}")))
    }
}

/// `recovery resolve` of `recovery` and its input: nothing of the launch is
/// kept, so the work starts again.
fn resolution(recovery: &Lease) -> (Vec<String>, Value) {
    let mut args = vec!["recovery".to_owned()];
    args.extend(attempt_args("resolve", recovery, true));
    let body = json!({"saved_work_checked": true, "running_jobs_checked": true,
                      "disposition": "restart", "summary": INSPECTED});
    (args, body)
}

/// `release` of `recovery` and its input, with the first release's `summary`.
fn handoff(recovery: &Lease, summary: &str) -> (Vec<String>, Value) {
    let args = attempt_args("release", recovery, true);
    (args, json!({"summary": bounded(summary)}))
}

/// Whether `output` says nothing final about what was asked: the answer was
/// lost, the service was unavailable, or the CLI did not send it
/// ([`NOT_SENT`], [`OTHER_CLI`]). Any other answer is a refusal by the
/// service. What the CLI did not send stays one of the counted tries, since
/// waiting for the network does not change it.
fn not_final(output: &CliOutput) -> bool {
    match output.code {
        None | Some(LOST_EXIT) => true,
        Some(LOCAL_EXIT) => output.failure().code == NOT_SENT,
        Some(_) => output.failure().code == OTHER_CLI,
    }
}

/// How the task in `detail` stands for the host, whose attempt `lease` was
/// refused with [`LAPSED`]. A detail that does not say it settles the
/// attempt: asking again would show the same.
fn standing(detail: &Value, lease: &Lease) -> Standing {
    let Some((newest, first)) = own_newest(detail, lease) else {
        return Standing::Settled("another holder has taken the task since");
    };
    let holding = !first && detail["work_status"] != "recovery_required";
    let known = match newest["state"].as_str() {
        Some("active") if holding => held(newest).map(|lease| Standing::Recovering {
            lease,
            resolved: newest["mode"] != "recovery",
        }),
        Some("active" | "expired") => detail["revision"].as_u64().map(Standing::Lapsed),
        Some(_) => Some(Standing::Settled("the attempt has ended already")),
        None => None,
    };
    known.unwrap_or(Standing::Settled(
        "the task's detail does not say how it stands",
    ))
}

/// The task's newest attempt when it is the host's, and whether it is
/// `lease`'s own. It is the host's, too, when it belongs to the same
/// session, which only this launch uses.
fn own_newest<'a>(detail: &'a Value, lease: &Lease) -> Option<(&'a Value, bool)> {
    let attempts = detail["attempts"].as_array()?;
    let newest = attempts.iter().max_by_key(|a| a["generation"].as_u64())?;
    let mine = attempts
        .iter()
        .find(|a| a["id"] == lease.attempt.as_str())?;
    let first = newest["id"] == mine["id"];
    let session = mine["session_id"].as_str();
    let ours = session.is_some() && session == newest["session_id"].as_str();
    (first || ours).then_some((newest, first))
}

/// The lease of `attempt`, which the host holds, as a task's detail shows
/// it. It is only released, so nothing here says when to renew it.
fn held(attempt: &Value) -> Option<Lease> {
    Some(Lease {
        attempt: attempt["id"].as_str()?.to_owned(),
        generation: attempt["generation"].as_u64()?,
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
