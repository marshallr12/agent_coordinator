//! Reviews on a host whose launches hold no coordinator credential
//! (phase 8, step 8d): the Windows side of
//! [`crate::run_loop::review::ReviewDriver`].
//!
//! The supervisor does every coordinator step itself, with the reviewer's
//! credential: it reads the offered review, connects a new session and
//! claims through the coordinator CLI, which verifies the candidate in a
//! clean clone the host makes for it ([`Checkouts`]) and removes again;
//! it posts the verdict, or releases the review when there is none. The
//! reviewer launch between the two only judges: its runner checks the
//! candidate out into the source tree of the launch's candidate boundary
//! (the launch is told which through `name`), the launch reads its prompt
//! and the tree, runs commands in that boundary and ends with the verdict
//! in its output, which the host reads back.
//!
//! Only a submission whose candidate the host's own publication broker
//! could have written is reviewed: one that names another ref, or none,
//! is refused before anything is claimed and then left out of what the
//! reviewer asks for, until the supervisor starts again.
//!
//! What a Linux review has and this one does not:
//! - the submission's artifacts are not staged for the launch;
//! - the repository's instruction files are not added to the prompt (the
//!   launch reads them in the tree, at the candidate, as data);
//! - the launch makes no coordinator call, so the judge is told nothing
//!   of it.
//!
//! A launch left by a supervisor that stopped is ended and removed before
//! any other launch starts ([`recovery`]); its review's lease runs out.
//!
//! The host keeps the first 64 MiB of a launch's output. A review that
//! wrote more has lost its verdict, which is at the end, and is released.
use super::Cli;
use super::launch_calls::submit::CANDIDATE_REFS;
use crate::config::Config;
use crate::host_runtime::{HostRuntime, Observation, stopped_for};
use crate::run_loop::review::{self, Review, ReviewClaim, ReviewDriver, Strikes};
use crate::run_loop::review_cost::ReviewLaunch;
use crate::run_loop::select::Choice;
use crate::run_loop::{Launch, Suggestion};
use crate::service::interrupt::{Interrupt, Limit};
use anyhow::{Context, Result, bail, ensure};
use coordinator_core::workflow::ReviewInput;
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use uuid::Uuid;

mod recovery;

/// The harness name a review's session connects with.
pub const HARNESS: &str = "agentc-supervisor-windows-reviewer";
/// The longest a review's launch may take, its preparation included, before
/// it is ended and its review released: well inside the one-hour review
/// lease, which is not renewed. A preparation is not ended at this limit; one
/// that took longer starts no launch.
pub const MAX_REVIEW: Duration = Duration::from_secs(45 * 60);
/// The most refused submissions remembered; one more forgets them all,
/// so each is looked at again.
const MAX_UNSUPPORTED: usize = 64;
/// What a review is released with when its claim cannot be read back.
const UNREAD: &str = "agentc-supervisor could not read its claim; the review is queued again.";

/// The reviewer's reads of one project.
pub trait ReviewApi {
    /// `next` for the reviewer role, leaving the submissions `exclude` out.
    fn next_review(&self, project: &str, exclude: &[String]) -> Result<Value>;
    /// The `data` of a GET of `path` below the project.
    fn read(&self, project: &str, path: &str) -> Result<Value>;
}

/// Makes the clean clone the CLI verifies a candidate in.
pub trait Checkouts {
    /// Clones the project's repository into `dest`, which does not exist.
    fn make(&self, dest: &Path) -> Result<()>;
}

/// Tells the reviewer's planner which candidate a launch judges: the
/// session with a candidate ref and commit, or with `None` to forget it.
pub type Naming = Box<dyn Fn(Uuid, Option<(&str, &str)>)>;

/// What a waiting review does between two looks at its launch: it waits
/// one tick and says whether the host is still to go on.
pub type Tick = Box<dyn FnMut() -> bool>;

/// What a [`HostReviewer`] is made of besides its host and its CLI.
pub struct Parts {
    pub project: String,
    pub api: Arc<dyn ReviewApi>,
    pub checkouts: Box<dyn Checkouts>,
    /// Where the clean clones are made; each is removed after its claim.
    pub work: PathBuf,
    /// The workstation review sessions connect from.
    pub workstation: String,
    pub name: Naming,
    pub tick: Tick,
    /// Refuses a claim once the host is to end.
    pub interrupt: Interrupt,
    pub config: Config,
}

/// Claims, runs and decides reviews through the host `H` and the
/// reviewer's CLI `C`.
pub struct HostReviewer<H: HostRuntime, C: Cli> {
    host: H,
    cli: C,
    parts: Parts,
    limit: Duration,
    strikes: Strikes,
    /// The submissions refused as not this host's to review.
    unsupported: BTreeSet<String>,
    /// The launches it was said of that no cost is recorded for them.
    uncosted: BTreeSet<Uuid>,
}

impl<H: HostRuntime, C: Cli> HostReviewer<H, C> {
    /// A reviewer launching at `host` and calling the coordinator through
    /// `cli`, both with the reviewer's side of the host.
    pub fn new(host: H, cli: C, parts: Parts) -> Self {
        Self {
            host,
            cli,
            parts,
            limit: MAX_REVIEW,
            strikes: Strikes::default(),
            unsupported: BTreeSet::new(),
            uncosted: BTreeSet::new(),
        }
    }

    /// This reviewer, ending a launch `limit` after its preparation began.
    pub fn within(mut self, limit: Duration) -> Self {
        self.limit = limit;
        self
    }

    /// Runs the CLI within `limit` in `session` and parses its JSON,
    /// failing with the CLI's own error when it did not succeed.
    fn call(&self, limit: &Limit, session: Uuid, args: &[String], input: &[u8]) -> Result<Value> {
        let output = (self.cli).run_within(limit, &session.to_string(), args, input)?;
        super::reply(&args[..2.min(args.len())].join(" "), &output)
    }

    /// Connects `session` and claims `review` with its pinned revisions,
    /// the candidate verified in `checkout`.
    fn claim_in(&self, review: &Review, session: Uuid, checkout: &Path) -> Result<Value> {
        let workstation = format!("--workstation={}", self.parts.workstation);
        let connect = [
            "connect".to_owned(),
            format!("--harness={HARNESS}"),
            workstation,
        ];
        let interrupt = &self.parts.interrupt;
        self.call(&interrupt.at_once(), session, &connect, b"")?;
        let claiming = interrupt.letting_end(super::LATE_CLAIM);
        self.call(&claiming, session, &claim_args(review, checkout), b"")
    }

    /// Releases `attempt` of `activity` in `session` with the handoff
    /// `summary`. After a stop it has [`super::LATE_RELEASE`]. A decision
    /// that got no answer is sent again first ([`super::pending`]); once it
    /// stands, the service refuses the release.
    fn release(
        &self,
        session: Uuid,
        activity: &str,
        attempt: (&str, u64),
        summary: &str,
    ) -> Result<()> {
        let mut args = activity_args("release", activity, attempt);
        args.push("--input=-".into());
        let body = serde_json::to_vec(&json!({"summary": summary}))?;
        let limit = self.parts.interrupt.closing(super::LATE_RELEASE);
        let session = session.to_string();
        let note = |ok: bool, exit: Option<i32>| {
            eprintln!(
                "agentc-supervisor windows-service: sent the review session's earlier request \
                 again: ok={ok} exit={exit:?}"
            );
            Ok(())
        };
        let output = super::pending::change(&self.cli, &limit, &session, &args, &body, note)?;
        super::reply("reviews release", &output).map(drop)
    }

    /// The attempt a claim `reply` names. A reply that names none may
    /// still have claimed: the activity's current attempt is then
    /// released, so the review is not held for its whole lease, and the
    /// claim fails.
    fn held_attempt(&self, review: &Review, session: Uuid, reply: &Value) -> Result<(String, u64)> {
        if let Some(found) = attempt_of(&reply["data"]["attempt"]) {
            return Ok(found);
        }
        let path = format!("workflow-activities/{}", review.activity);
        let activity = self.parts.api.read(&self.parts.project, &path)?;
        let record = activity.get("activity").unwrap_or(&activity);
        let (attempt, generation) = attempt_of(&record["current_attempt"])
            .context("neither the claim reply nor the activity names an attempt")?;
        self.release(session, &review.activity, (&attempt, generation), UNREAD)?;
        bail!("the claim reply named no attempt; attempt {attempt} was released")
    }

    /// The launch of `claim`'s session, with the claim's vendor.
    fn launch_of(&self, review: &Review, claim: &ReviewClaim) -> Launch {
        let suggestion = Suggestion {
            task: review.subject.clone(),
            revision: 0,
            title: review.title.clone(),
        };
        let mut launch = Launch::at(
            &self.parts.config,
            &self.parts.project,
            suggestion,
            claim.session,
        );
        launch.vendor = claim.choice.vendor.clone();
        launch
    }

    /// Prepares, prompts, starts and waits for `launch`, and returns what
    /// its harness wrote. What identifies the launch is added to `recorded`.
    fn run(
        &mut self,
        launch: &Launch,
        review: &Review,
        claim: &ReviewClaim,
        recorded: &mut ReviewLaunch,
    ) -> Result<String> {
        let began = Instant::now();
        let intent = (self.host.prepare(launch)).context("prepare the reviewer launch")?;
        recorded.job = intent.job;
        self.note(recorded);
        ensure!(
            began.elapsed() <= self.limit,
            "its preparation left the reviewer launch no time"
        );
        let prompt = review::render_contract(
            review::WINDOWS_REVIEWER_CONTRACT,
            &self.parts.project,
            review,
            claim,
        );
        self.host.stage_prompt(launch, &prompt).context("prompt")?;
        self.note_start(recorded)?;
        let root = (self.host.start(launch)).context("start the reviewer launch")?;
        recorded.root = Some(root);
        self.note(recorded);
        self.wait(launch, began)?;
        let output = self
            .host
            .output(launch)
            .context("the launch's output cannot be read")?;
        Ok(String::from_utf8_lossy(&output).into_owned())
    }

    /// Waits until `launch` ended. It is ended here, and the review
    /// fails, when the limit since `began` passes or the host is stopping.
    fn wait(&mut self, launch: &Launch, began: Instant) -> Result<()> {
        while self.host.observe(launch) == Observation::Running {
            let go_on = (self.parts.tick)();
            if !go_on || began.elapsed() > self.limit {
                self.host.terminate(launch);
                bail!("the reviewer launch was stopped before it finished");
            }
        }
        Ok(())
    }

    /// Remembers that `submission` is not this host's to review.
    fn pass_over(&mut self, submission: &str) {
        if self.unsupported.len() >= MAX_UNSUPPORTED {
            self.unsupported.clear();
        }
        self.unsupported.insert(submission.to_owned());
    }

    /// Removes the launch, forgets what was held for it and says whether it
    /// is gone.
    fn discard(&mut self, launch: &Launch) -> bool {
        let removed = self.host.cleanup(launch);
        if let Err(error) = &removed {
            eprintln!("agentc-supervisor run: review cleanup: {error:#}");
        }
        (self.parts.name)(launch.session_id, None);
        removed.is_ok()
    }
}

/// Removes every clean clone in `work`. One review is claimed at a time,
/// so any that is there is done with, or was left by a service that ended
/// in the middle of a claim. One that cannot be removed is reported, and
/// tried again with the next review.
fn clear(work: &Path) {
    for clone in std::fs::read_dir(work).into_iter().flatten().flatten() {
        if let Err(error) = std::fs::remove_dir_all(clone.path()) {
            let clone = clone.path();
            eprintln!("agentc-supervisor run: remove {}: {error}", clone.display());
        }
    }
}

/// The `id` and `generation` of an attempt object.
fn attempt_of(attempt: &Value) -> Option<(String, u64)> {
    Some((
        attempt["id"].as_str()?.to_owned(),
        attempt["generation"].as_u64()?,
    ))
}

/// `reviews <subcommand>` arguments naming a claimed attempt.
fn activity_args(
    subcommand: &str,
    activity: &str,
    (attempt, generation): (&str, u64),
) -> Vec<String> {
    vec![
        "reviews".into(),
        subcommand.into(),
        format!("--activity={activity}"),
        format!("--attempt={attempt}"),
        format!("--generation={generation}"),
    ]
}

/// `reviews claim` arguments for `review` with its pinned revisions,
/// asserting the supervisor's independence so the service checks it.
fn claim_args(review: &Review, checkout: &Path) -> Vec<String> {
    vec![
        "reviews".into(),
        "claim".into(),
        format!("--activity={}", review.activity),
        format!("--submission={}", review.submission),
        format!(
            "--project-policy-revision={}",
            review.project_policy_revision
        ),
        format!(
            "--workflow-policy-revision={}",
            review.workflow_policy_revision
        ),
        format!("--candidate-checkout={}", checkout.display()),
        format!("--review-independence={}", review::INDEPENDENCE),
    ]
}

/// The subject's current submission, refused unless it is the one `next`
/// offered: checked before the claim, so nothing is held on a mismatch.
fn current_submission(review: &Review, workflow: &Value) -> Result<Value> {
    let submission = &workflow["submission"];
    let offered = submission["id"].as_str() == Some(review.submission.as_str());
    ensure!(
        offered,
        "the subject's submission is no longer {}",
        review.submission
    );
    Ok(submission.clone())
}

/// The candidate ref and commit `submission` names, refused unless the
/// ref is one the host's publication broker writes.
fn candidate_of(submission: &Value) -> Result<(&str, &str)> {
    let named = (
        submission["candidate_ref"].as_str(),
        submission["candidate_revision"].as_str(),
    );
    let (Some(reference), Some(revision)) = named else {
        bail!("the submission names no candidate to check out");
    };
    let ours = reference
        .strip_prefix(CANDIDATE_REFS)
        .is_some_and(|rest| rest.starts_with('/'));
    ensure!(
        ours,
        "the candidate ref {reference} is not one this host reviews"
    );
    Ok((reference, revision))
}

impl<H: HostRuntime, C: Cli> ReviewDriver for HostReviewer<H, C> {
    /// Asks without the loop's held submissions and those refused here.
    fn next_review(&mut self, exclude: &[String]) -> Result<Value> {
        let refused = self.unsupported.iter().cloned();
        let all: Vec<String> = exclude.iter().cloned().chain(refused).collect();
        self.parts.api.next_review(&self.parts.project, &all)
    }

    /// Reads the submission and the criteria, then connects a new session
    /// and claims through a clean clone, which is removed again.
    fn claim_review(&mut self, review: &Review, choice: &Choice) -> Result<ReviewClaim> {
        let (api, project) = (&self.parts.api, &self.parts.project);
        let workflow = api.read(project, &format!("tasks/{}/workflow", review.subject))?;
        let submission = current_submission(review, &workflow)?;
        if let Err(unsupported) = candidate_of(&submission) {
            self.pass_over(&review.submission);
            return Err(unsupported);
        }
        self.parts.interrupt.check()?;
        let task = api.read(project, &format!("tasks/{}", review.subject))?;
        let session = Uuid::new_v4();
        clear(&self.parts.work);
        let checkout = self.parts.work.join(session.to_string());
        let made = self
            .parts
            .checkouts
            .make(&checkout)
            .context("clone for the claim");
        let claimed = made.and_then(|()| self.claim_in(review, session, &checkout));
        clear(&self.parts.work);
        let (attempt, generation) = self.held_attempt(review, session, &claimed?)?;
        let criteria = task["acceptance_criteria"].as_array();
        let criteria = review::strings(criteria.map_or(&[], |listed| listed));
        Ok(ReviewClaim {
            attempt,
            generation,
            session,
            criteria,
            submission,
            choice: choice.clone(),
            lease: None,
        })
    }

    /// Writes the launch down, names its candidate, runs it to its end and
    /// settles it, whatever its end was. One stopped for a limit before it
    /// gave its verdict fails with that limit's name.
    fn run_reviewer(&mut self, review: &Review, claim: &ReviewClaim) -> Result<String> {
        let candidate = candidate_of(&claim.submission)?;
        let launch = self.launch_of(review, claim);
        let mut recorded = self.recorded(review, claim);
        (recorded.save(&self.parts.config)).context("record the review launch")?;
        (self.parts.name)(claim.session, Some(candidate));
        let output = self.run(&launch, review, claim, &mut recorded);
        let limits = stopped_for(&self.host.exceeded(&launch));
        self.settle(&launch, &recorded);
        let output = output?;
        if !limits.is_empty()
            && review::final_verdict(claim.choice.vendor.harness, &output).is_err()
        {
            bail!("the reviewer launch ended without a verdict{limits}");
        }
        Ok(output)
    }

    /// Ends and removes what an earlier supervisor's reviews left.
    fn recover(&mut self) -> Option<String> {
        self.settle_earlier()
    }

    /// Posts the decision; the CLI adds the generation and the submission.
    fn decide(&mut self, review: &Review, claim: &ReviewClaim, input: &ReviewInput) -> Result<()> {
        let mut body = serde_json::to_value(input)?;
        if let Some(fields) = body.as_object_mut() {
            fields.remove("generation");
            fields.remove("submission_id");
        }
        let attempt = (claim.attempt.as_str(), claim.generation);
        let mut args = activity_args("decide", &review.activity, attempt);
        args.extend([
            format!("--submission={}", review.submission),
            "--input=-".into(),
        ]);
        let limit = self.parts.interrupt.closing(super::LATE_RELEASE);
        let body = serde_json::to_vec(&body)?;
        self.call(&limit, claim.session, &args, &body).map(drop)
    }

    fn release_review(
        &mut self,
        review: &Review,
        claim: &ReviewClaim,
        summary: &str,
    ) -> Result<()> {
        let attempt = (claim.attempt.as_str(), claim.generation);
        self.release(claim.session, &review.activity, attempt, summary)
    }

    fn strikes(&mut self) -> &mut Strikes {
        &mut self.strikes
    }
}

#[cfg(test)]
mod tests;
