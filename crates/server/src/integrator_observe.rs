//! Integrator observations and revises (planning p4-design §2 "Observations"
//! and "Revise", step S2; plan-final §2.4 roll-forward reconciliation).
//!
//! The integrator attests what it saw at the target after (or instead of) a
//! push: R `contained` in the tip, the tip still `equal_t0`, or the tip
//! `moved` elsewhere. The service cannot reach GitHub (p4-design §0), so it
//! trusts that attestation and records it. A revise that arrives while push
//! authority is outstanding is deferred: it applies if the push did not land
//! and becomes a follow-up task if it did ("revise loses to a landed push"),
//! an urgent revert when the revise is an `author_withdraw` and the
//! observation is `published`; it is moot once a human reopen superseded its
//! submission. Only the result holding push authority can end it, and only
//! a result that holds it can be observed `published`. Observations are
//! never refused for reverted history; a no-op result over a reverted
//! landing is refused when it is pinned instead.
use crate::{
    auth::Auth,
    error::AppError,
    integrator::{require_integrator_project, result_value},
    integrator_authority::{FAILING, FailureRecord, RosterCheck, failure_records, parse_roster},
    integrator_serialize::{self, Admission, ReviseCase},
    mutation::Mutation,
    response,
    state::AppState,
    workflow::{Supersede, bounded, payload, revision, supersede_submission},
};
use axum::{
    Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::HeaderMap,
    routing::post,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};

type Reply = Result<Json<Value>, AppError>;

/// Revise reasons the integrator itself may give; `reverted_in_history`
/// sends back a candidate that re-lands commits a revert undid.
const INTEGRATOR_REASONS: &[&str] = &["conflict", "check_failed", "reverted_in_history"];
/// Failed attempts of one roster check on R, its deciding one included,
/// that make a failure reproduced.
const REPRODUCED_FAILURES: i64 = 2;

/// The observation and integrator revise routes.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/projects/{p}/integrator/observations",
            post(observe),
        )
        .route("/api/v1/projects/{p}/integrator/revise", post(revise))
}

/// The result holding outstanding push authority for `submission`, if any.
pub(crate) async fn outstanding_authority(
    c: &mut SqliteConnection,
    submission: &str,
) -> Result<Option<String>, AppError> {
    Ok(sqlx::query_scalar(
        "SELECT id FROM integrator_results WHERE submission_id=? AND authority_issued_at IS NOT NULL LIMIT 1",
    )
    .bind(submission)
    .fetch_optional(&mut *c)
    .await?)
}

/// An agent revise that may have to wait for an outstanding push.
pub(crate) struct ReviseDeferral<'a> {
    pub submission: &'a str,
    pub requested_by: &'a str,
    pub reason: &'a str,
    pub reason_code: &'a str,
    pub evidence: Option<&'a str>,
}

/// Records the revise for later when push authority is outstanding and returns
/// the response body; `None` when the revise may apply now.
pub(crate) async fn defer_revise(
    c: &mut SqliteConnection,
    d: &ReviseDeferral<'_>,
    now: i64,
) -> Result<Option<Value>, AppError> {
    let Some(result) = outstanding_authority(c, d.submission).await? else {
        return Ok(None);
    };
    let pending: i64 =
        sqlx::query_scalar("SELECT count(*) FROM integrator_revise_requests WHERE submission_id=?")
            .bind(d.submission)
            .fetch_one(&mut *c)
            .await?;
    if pending > 0 {
        return Err(AppError::conflict(
            "revise_already_pending",
            "A revise already waits for this submission's outstanding push.",
        ));
    }
    sqlx::query("INSERT INTO integrator_revise_requests(submission_id,result_id,requested_by,reason,reason_code,evidence,requested_at) VALUES(?,?,?,?,?,?,?)")
        .bind(d.submission).bind(&result).bind(d.requested_by).bind(d.reason)
        .bind(d.reason_code).bind(d.evidence).bind(now).execute(&mut *c).await?;
    Ok(Some(json!({
        "revise_deferred": true,
        "result_id": result,
        "reason_code": d.reason_code,
        "message": "Push authority is outstanding: the revise applies if the push does not land, and becomes a follow-up task if it does.",
    })))
}

/// What the integrator saw at the target for one result.
#[derive(Deserialize, Serialize)]
struct ObservationInput {
    result_id: String,
    tip: String,
    ancestry: String,
    evidence: String,
    /// Why the remote refused the push, how often, and the wait before the
    /// next try: `{reason, attempts, retry_after_seconds}`. Read leniently
    /// by [`ObservationInput::refusal`]; it never refuses an observation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    push_refusal: Option<Value>,
}

/// The longest refusal reason kept, in characters.
const MAX_REFUSAL_REASON: usize = 1024;
/// The longest wait a refusal can report, in seconds (one day).
const MAX_RETRY_SECONDS: f64 = 86_400.0;

/// A refused push as stored: reason, attempts and the earliest retry.
struct Refusal {
    reason: String,
    attempts: i64,
    retry_at: i64,
}

impl ObservationInput {
    /// The refusal the observation reports, bounded, or `None` when it has
    /// none, is not an `equal_t0` observation (nothing was refused on the
    /// observed tip) or carries no usable reason. Over-long reasons are
    /// truncated and waits and counts clamped, never refused. The retry time
    /// is `now` plus the wait.
    fn refusal(&self, now: i64) -> Option<Refusal> {
        let given = self.push_refusal.as_ref()?;
        if self.ancestry != "equal_t0" {
            return None;
        }
        let reason: String = given["reason"]
            .as_str()?
            .chars()
            .take(MAX_REFUSAL_REASON)
            .collect();
        if reason.trim().is_empty() {
            return None;
        }
        let number = |name: &str| given[name].as_f64().filter(|n| n.is_finite());
        let attempts = number("attempts").map_or(1.0, |n| n.clamp(1.0, 1e9));
        let seconds =
            number("retry_after_seconds").map_or(0.0, |n| n.clamp(0.0, MAX_RETRY_SECONDS));
        Some(Refusal {
            reason,
            attempts: attempts as i64,
            retry_at: now.saturating_add((seconds * 1000.0) as i64),
        })
    }

    /// Checks every identity and bound before any state is read.
    fn validate(&self) -> Result<(), AppError> {
        bounded(&self.result_id, "result_id", 100, true)?;
        revision(&self.tip, "tip")?;
        bounded(&self.evidence, "evidence", 16384, true)?;
        if !["contained", "equal_t0", "moved"].contains(&self.ancestry.as_str()) {
            return Err(AppError::bad_request(
                "ancestry must be contained, equal_t0 or moved.",
            ));
        }
        Ok(())
    }
}

/// A result joined with its subject's current state.
macro_rules! observed_sql {
    () => {
        "SELECT r.*,s.task_id,s.superseded_at,ws.phase,ws.current_submission_id \
         FROM integrator_results r JOIN submissions s ON s.id=r.submission_id \
         JOIN workflow_subjects ws ON ws.task_id=s.task_id WHERE r.id=? AND r.project_id=?"
    };
}

/// Loads the observed result, refusing one whose subject is already done.
async fn observed_result(
    c: &mut SqliteConnection,
    p: &str,
    id: &str,
) -> Result<SqliteRow, AppError> {
    let row = sqlx::query(observed_sql!())
        .bind(id)
        .bind(p)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(AppError::not_found)?;
    if row.get::<String, _>("phase") == "done" {
        return Err(AppError::conflict(
            "result_already_published",
            "This subject is already integrated; nothing is left to observe.",
        ));
    }
    Ok(row)
}

/// True while the result's submission is still its subject's current one.
fn still_current(row: &SqliteRow) -> bool {
    row.get::<Option<i64>, _>("superseded_at").is_none()
        && row.get::<String, _>("current_submission_id") == row.get::<String, _>("submission_id")
}

/// Classifies the attested ancestry, refusing tips that contradict it.
fn disposition(row: &SqliteRow, input: &ObservationInput) -> Result<&'static str, AppError> {
    let (t0, r) = (row.get::<String, _>("t0"), row.get::<String, _>("r"));
    let contradicts = match input.ancestry.as_str() {
        "equal_t0" => input.tip != t0,
        "moved" => input.tip == t0 || input.tip == r,
        _ => false,
    };
    if contradicts {
        return Err(AppError::bad_request(
            "tip contradicts ancestry: equal_t0 needs tip == t0; moved needs a tip other than t0 and r.",
        ));
    }
    Ok(match input.ancestry.as_str() {
        "contained" if !still_current(row) => "published_after_reopen",
        "contained" if r == t0 => "already_contained",
        "contained" => "published",
        "equal_t0" => "not_published",
        _ => "target_moved",
    })
}

/// Stores the observation row.
async fn insert_observation(
    m: &mut Mutation,
    input: &ObservationInput,
    disposition: &str,
) -> Result<(), AppError> {
    let refusal = input.refusal(m.now);
    sqlx::query("INSERT INTO integrator_observations(id,result_id,tip,ancestry,disposition,evidence,observed_by,observed_at,refusal_reason,refusal_attempts,refusal_retry_at) VALUES(?,?,?,?,?,?,?,?,?,?,?)")
        .bind(uuid::Uuid::new_v4().to_string()).bind(&input.result_id).bind(&input.tip)
        .bind(&input.ancestry).bind(disposition).bind(&input.evidence)
        .bind(&m.actor.id).bind(m.now)
        .bind(refusal.as_ref().map(|r| r.reason.as_str()))
        .bind(refusal.as_ref().map(|r| r.attempts))
        .bind(refusal.as_ref().map(|r| r.retry_at))
        .execute(&mut *m.tx).await?;
    Ok(())
}

/// Refuses an observation that would end or claim push authority the
/// observed result does not hold: another result of the submission holds it
/// (`observation_required`), or R is reported `published` for a result
/// that holds no push authority (`authority_not_issued`).
async fn ensure_observable(
    c: &mut SqliteConnection,
    row: &SqliteRow,
    disposition: &str,
) -> Result<(), AppError> {
    let (id, submission): (String, String) = (row.get("id"), row.get("submission_id"));
    if outstanding_authority(c, &submission)
        .await?
        .is_some_and(|held| held != id)
    {
        return Err(AppError::conflict(
            "observation_required",
            "Another result of this submission holds push authority; observe that result first.",
        ));
    }
    let issued = row.get::<Option<i64>, _>("authority_issued_at").is_some();
    if disposition == "published" && !issued {
        return Err(AppError::conflict(
            "authority_not_issued",
            "R is reported published, but this result holds no push authority.",
        ));
    }
    Ok(())
}

/// Ends push authority on the observed result and releases the submission's
/// hold.
async fn end_authority(m: &mut Mutation, row: &SqliteRow, why: &str) -> Result<(), AppError> {
    let submission: String = row.get("submission_id");
    sqlx::query("UPDATE integrator_results SET authority_issued_at=NULL,authority_expires_at=NULL WHERE id=?")
        .bind(row.get::<String, _>("id")).execute(&mut *m.tx).await?;
    sqlx::query("UPDATE integration_holds SET state='released',released_by=?,released_at=?,release_reason=? WHERE activity_id IN (SELECT id FROM workflow_activities WHERE submission_id=?) AND state='held'")
        .bind(&m.actor.id).bind(m.now).bind(why).bind(&submission).execute(&mut *m.tx).await?;
    Ok(())
}

/// Marks the subject and its integration activity done and readies dependents.
async fn complete_subject(m: &mut Mutation, row: &SqliteRow) -> Result<(), AppError> {
    let (task, submission): (String, String) = (row.get("task_id"), row.get("submission_id"));
    sqlx::query("UPDATE tasks SET lifecycle='done',current_attempt_id=NULL,blocked_reason=NULL WHERE id=? OR id IN (SELECT activity_task_id FROM workflow_activities WHERE submission_id=? AND kind='integration')")
        .bind(&task).bind(&submission).execute(&mut *m.tx).await?;
    sqlx::query("UPDATE workflow_activities SET state='completed',completed_at=? WHERE submission_id=? AND kind='integration' AND state IN ('queued','active')")
        .bind(m.now).bind(&submission).execute(&mut *m.tx).await?;
    sqlx::query("UPDATE workflow_subjects SET phase='done',updated_at=? WHERE task_id=?")
        .bind(m.now)
        .bind(&task)
        .execute(&mut *m.tx)
        .await?;
    let project: String = row.get("project_id");
    crate::integrator_reports::close_stale_rerun_reports(&mut m.tx, &project, &m.actor.id, m.now)
        .await?;
    crate::workflow::ready_dependents(&mut m.tx, &task, m.now).await
}

/// The unresolved revise request waiting on this submission, if any.
async fn pending_revise(
    c: &mut SqliteConnection,
    submission: &str,
) -> Result<Option<SqliteRow>, AppError> {
    Ok(sqlx::query(
        "SELECT * FROM integrator_revise_requests WHERE submission_id=? AND resolved_at IS NULL",
    )
    .bind(submission)
    .fetch_optional(&mut *c)
    .await?)
}

/// Resolves a revise request whose submission is not its subject's current
/// one (a human reopen superseded it): it is neither applied nor followed up. The
/// request is left with `resolved_at` set and no `resolution`, which is how
/// a moot request is stored.
async fn moot_revise(m: &mut Mutation, submission: &str) -> Result<Value, AppError> {
    sqlx::query("UPDATE integrator_revise_requests SET resolved_at=? WHERE submission_id=?")
        .bind(m.now)
        .bind(submission)
        .execute(&mut *m.tx)
        .await?;
    Ok(json!({"resolution": "moot"}))
}

/// Marks a revise request resolved.
async fn resolve_revise(
    m: &mut Mutation,
    submission: &str,
    resolution: &str,
    follow_up: Option<&str>,
) -> Result<(), AppError> {
    sqlx::query("UPDATE integrator_revise_requests SET resolved_at=?,resolution=?,follow_up_task_id=? WHERE submission_id=?")
        .bind(m.now).bind(resolution).bind(follow_up).bind(submission)
        .execute(&mut *m.tx).await?;
    Ok(())
}

/// Title, priority and description of the follow-up for a revise that lost.
fn follow_up_fields(subject: &SqliteRow, request: &SqliteRow, r: &str) -> (String, i64, String) {
    let title = format!("Follow up: {}", subject.get::<String, _>("title"));
    let (code, priority): (String, i64) = (request.get("reason_code"), subject.get("priority"));
    let description = format!(
        "A {code} revise arrived while {r} was being pushed, and the push landed. Reason: {}\n\nEvidence: {}",
        request.get::<String, _>("reason"),
        request
            .get::<Option<String>, _>("evidence")
            .unwrap_or_default()
    );
    (title.chars().take(300).collect(), priority, description)
}

/// Creates the follow-up task for a revise that lost to a landed push. An
/// `author_withdraw` follow-up of a `published` result is an urgent revert
/// of it; a no-op (`already_contained`) landed nothing new to revert, so its
/// follow-up stays an ordinary task.
async fn create_follow_up(
    m: &mut Mutation,
    p: &str,
    (row, published): (&SqliteRow, bool),
    request: &SqliteRow,
) -> Result<String, AppError> {
    if published && request.get::<String, _>("reason_code") == "author_withdraw" {
        let result: String = row.get("id");
        return crate::reverts::create_automatic(m, p, &result, request).await;
    }
    let subject = sqlx::query("SELECT title,priority,kind FROM tasks WHERE id=?")
        .bind(row.get::<String, _>("task_id"))
        .fetch_one(&mut *m.tx)
        .await?;
    let (title, priority, description) = follow_up_fields(&subject, request, row.get("r"));
    let id = uuid::Uuid::new_v4().to_string();
    let acceptance = json!(["The revise request that lost to the landed push is addressed"]);
    sqlx::query("INSERT INTO tasks(id,project_id,title,description,acceptance_json,kind,priority,lifecycle,created_at,ready_since,opened_at) VALUES(?,?,?,?,?,?,?,'open',?,?,?)")
        .bind(&id).bind(p).bind(&title).bind(&description).bind(acceptance.to_string())
        .bind(subject.get::<String, _>("kind")).bind(priority).bind(m.now).bind(m.now).bind(m.now)
        .execute(&mut *m.tx).await?;
    crate::admission::record_service(m, &id, Some("fix_target")).await?;
    crate::coordination::save_task_revision(m, p, &id).await?;
    Ok(id)
}

/// Applies a deferred revise now that the push did not land.
async fn apply_revise(
    m: &mut Mutation,
    p: &str,
    row: &SqliteRow,
    request: &SqliteRow,
) -> Result<(), AppError> {
    let (task, submission): (String, String) = (row.get("task_id"), row.get("submission_id"));
    let (actor, reason): (String, String) = (request.get("requested_by"), request.get("reason"));
    let code: String = request.get("reason_code");
    let evidence: Option<String> = request.get("evidence");
    let target = Supersede {
        project: p,
        task: &task,
        submission: &submission,
        actor: &actor,
        reason: &reason,
        code: Some(&code),
        moved_by: None,
        evidence: evidence.as_deref(),
    };
    supersede_submission(&mut m.tx, &target, m.now).await?;
    resolve_revise(m, &submission, "applied", None).await
}

/// Settles a deferred revise after an observation with `disposition`: moot
/// when the submission is not the current one, a follow-up task when R is in
/// the target (`published` or `already_contained`), the revise itself
/// otherwise. Returns what happened.
async fn settle_revise(
    m: &mut Mutation,
    p: &str,
    row: &SqliteRow,
    disposition: &str,
) -> Result<Value, AppError> {
    let landed = matches!(disposition, "published" | "already_contained");
    let submission: String = row.get("submission_id");
    let Some(request) = pending_revise(&mut m.tx, &submission).await? else {
        return Ok(Value::Null);
    };
    if !still_current(row) {
        return moot_revise(m, &submission).await;
    }
    if !landed {
        apply_revise(m, p, row, &request).await?;
        return Ok(json!({"resolution": "applied"}));
    }
    let published = disposition == "published";
    let task = create_follow_up(m, p, (row, published), &request).await?;
    resolve_revise(m, &submission, "follow_up", Some(&task)).await?;
    Ok(json!({"resolution": "follow_up", "follow_up_task_id": task}))
}

/// Applies the state change a disposition implies and returns the revise
/// outcome. A published `defect` revert also proposes its re-land task.
async fn apply_disposition(
    m: &mut Mutation,
    p: &str,
    row: &SqliteRow,
    disposition: &str,
) -> Result<Value, AppError> {
    end_authority(m, row, &format!("Integrator observation: {disposition}.")).await?;
    match disposition {
        "published" | "already_contained" => {
            complete_subject(m, row).await?;
            if disposition == "published" {
                let task: String = row.get("task_id");
                crate::integrator_reverts::propose_reland(m, p, &task).await?;
            }
            settle_revise(m, p, row, disposition).await
        }
        _ => settle_revise(m, p, row, disposition).await,
    }
}

/// `POST …/integrator/observations`: records an attested tip observation.
async fn observe(
    State(s): State<AppState>,
    auth: Auth,
    Path(p): Path<String>,
    headers: HeaderMap,
    body: Result<Json<ObservationInput>, JsonRejection>,
) -> Reply {
    let input = payload(body)?;
    input.validate()?;
    let op = format!("POST /api/v1/projects/{p}/integrator/observations");
    let mut m = Mutation::begin(&s, &auth, &headers, &op, &input).await?;
    if let Some(v) = m.replay.take() {
        return Ok(response(v));
    }
    require_integrator_project(&mut m.tx, &p).await?;
    let row = observed_result(&mut m.tx, &p, &input.result_id).await?;
    let disposition = disposition(&row, &input)?;
    ensure_observable(&mut m.tx, &row, disposition).await?;
    insert_observation(&mut m, &input, disposition).await?;
    let revise = apply_disposition(&mut m, &p, &row, disposition).await?;
    let value = json!({"result": result_value(&row)?, "tip": input.tip,
        "disposition": disposition, "revise": revise});
    Ok(response(
        m.finish(value, Some(&p), "integrator.observed", &input.result_id)
            .await?,
    ))
}

/// The integrator's own revise: a conflict, a reproduced check failure, or
/// `reverted_in_history` (a candidate whose commits a recorded revert undid,
/// which the service verifies; its evidence names the intersecting commits,
/// and like any non-`conflict` revise it never serializes).
/// A `check_failed` names the result whose receipts reproduce the failure;
/// a `conflict` may name the published result whose landing moved the
/// target (`moved_by_result_id`), which lets a revise past the limit
/// serialize the subject instead of parking it.
#[derive(Deserialize, Serialize)]
struct IntegratorReviseInput {
    submission_id: String,
    reason_code: String,
    evidence: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moved_by_result_id: Option<String>,
}

impl IntegratorReviseInput {
    /// Checks the reason code and evidence bounds.
    fn validate(&self) -> Result<(), AppError> {
        bounded(&self.submission_id, "submission_id", 100, true)?;
        bounded(&self.evidence, "evidence", 16384, true)?;
        for (value, field) in [
            (&self.result_id, "result_id"),
            (&self.moved_by_result_id, "moved_by_result_id"),
        ] {
            bounded(value.as_deref().unwrap_or_default(), field, 100, false)?;
        }
        if !INTEGRATOR_REASONS.contains(&self.reason_code.as_str()) {
            return Err(AppError::bad_request(
                "The integrator revises only with reason_code conflict, check_failed or reverted_in_history.",
            ));
        }
        Ok(())
    }
}

/// The subject task of a submission awaiting integration in this project.
async fn integrating_task(
    c: &mut SqliteConnection,
    p: &str,
    submission: &str,
) -> Result<String, AppError> {
    sqlx::query_scalar("SELECT ws.task_id FROM workflow_subjects ws JOIN submissions s ON s.id=ws.current_submission_id WHERE ws.project_id=? AND s.id=? AND ws.phase='integration' AND s.superseded_at IS NULL")
        .bind(p).bind(submission).fetch_optional(&mut *c).await?
        .ok_or_else(|| AppError::conflict("subject_not_integrable", "This submission is not a current candidate awaiting integration."))
}

/// Refuses an integrator revise that must first observe its own push, or
/// that the per-subject limit parks for a human (see
/// [`integrator_serialize::admit`]); returns what the limit admitted.
async fn ensure_revisable(
    c: &mut SqliteConnection,
    case: &ReviseCase<'_>,
    now: i64,
) -> Result<Admission, AppError> {
    if outstanding_authority(c, case.submission).await?.is_some() {
        return Err(AppError::conflict(
            "observation_required",
            "Push authority is outstanding for this submission; observe the target first.",
        ));
    }
    integrator_serialize::admit(c, case, now).await
}

/// The `check_failure_not_reproduced` refusal with its details.
fn not_reproduced(details: Value) -> AppError {
    AppError::conflict(
        "check_failure_not_reproduced",
        "check_failed needs a result of this submission on which one roster check's deciding attempt failed and at least two attempts failed.",
    )
    .with_details(details)
}

/// True when the check's deciding attempt failed and at least
/// [`REPRODUCED_FAILURES`] attempts failed.
fn reproduced(record: &FailureRecord) -> bool {
    let deciding = record.deciding.as_deref().unwrap_or_default();
    FAILING.contains(&deciding) && record.failures >= REPRODUCED_FAILURES
}

/// The roster of `result`, which must be a result of `submission` in `p`.
async fn cited_roster(
    c: &mut SqliteConnection,
    p: &str,
    submission: &str,
    result: &str,
) -> Result<Vec<RosterCheck>, AppError> {
    let roster: String = sqlx::query_scalar("SELECT roster_json FROM integrator_results WHERE id=? AND project_id=? AND submission_id=?")
        .bind(result).bind(p).bind(submission)
        .fetch_optional(&mut *c).await?.ok_or_else(AppError::not_found)?;
    parse_roster(&serde_json::from_str(&roster)?)
}

/// Refuses a `check_failed` revise unless, on its cited result of this
/// submission, one roster check's deciding receipt is a failure and at
/// least [`REPRODUCED_FAILURES`] of its receipts are (`failure` or
/// `timed_out`, under the roster's workflow blob).
async fn ensure_reproduced(
    c: &mut SqliteConnection,
    p: &str,
    input: &IntegratorReviseInput,
) -> Result<(), AppError> {
    if input.reason_code != "check_failed" {
        return Ok(());
    }
    let Some(result) = input.result_id.as_deref() else {
        return Err(not_reproduced(json!({"result_id": null})));
    };
    let roster = cited_roster(c, p, &input.submission_id, result).await?;
    let records = failure_records(c, result, &roster).await?;
    if records.iter().any(reproduced) {
        return Ok(());
    }
    let checks: serde_json::Map<String, Value> = records
        .into_iter()
        .map(|r| {
            (
                r.identity,
                json!({"deciding": r.deciding, "failures": r.failures}),
            )
        })
        .collect();
    Err(not_reproduced(
        json!({"result_id": result, "checks": checks}),
    ))
}

/// Supersedes the subject's submission and records the revise; a serialized
/// revise also makes the subject depend on the landing task.
async fn apply_integrator_revise(
    m: &mut Mutation,
    case: &ReviseCase<'_>,
    admission: &Admission,
    evidence: &str,
) -> Result<(), AppError> {
    let mut reason = format!("Integrator revise: {}", case.reason_code);
    if let Some(landing) = &admission.serialized_after {
        reason.push_str(&format!("; serialized after task {landing}"));
    }
    let target = Supersede {
        project: case.project,
        task: case.task,
        submission: case.submission,
        actor: &m.actor.id,
        reason: &reason,
        code: Some(case.reason_code),
        moved_by: case.moved_by,
        evidence: Some(evidence),
    };
    supersede_submission(&mut m.tx, &target, m.now).await?;
    integrator_serialize::record(m, case, admission).await
}

/// The integrator revise response: the subject, the revise with the landing
/// task it cited (when resolved), `serialized_after` (the landing task the
/// subject now depends on, or null) and `park_reason` (why the revise parked
/// the subject, or null).
fn revise_value(input: &IntegratorReviseInput, task: &str, admission: &Admission) -> Value {
    let landing = admission.landing.as_ref().map(|l| &l.task);
    json!({"subject_task_id": task, "submission_id": input.submission_id,
        "serialized_after": admission.serialized_after, "park_reason": admission.park_reason,
        "revise": {"reason_code": input.reason_code, "evidence": input.evidence,
            "moved_by_result_id": input.moved_by_result_id, "landing_task_id": landing}})
}

/// `POST …/integrator/revise`: sends a conflicting or check-failing candidate
/// back to its author.
async fn revise(
    State(s): State<AppState>,
    auth: Auth,
    Path(p): Path<String>,
    headers: HeaderMap,
    body: Result<Json<IntegratorReviseInput>, JsonRejection>,
) -> Reply {
    let input = payload(body)?;
    input.validate()?;
    let op = format!("POST /api/v1/projects/{p}/integrator/revise");
    let mut m = Mutation::begin(&s, &auth, &headers, &op, &input).await?;
    if let Some(v) = m.replay.take() {
        return Ok(response(v));
    }
    require_integrator_project(&mut m.tx, &p).await?;
    let task = integrating_task(&mut m.tx, &p, &input.submission_id).await?;
    let case = ReviseCase {
        project: &p,
        task: &task,
        submission: &input.submission_id,
        reason_code: &input.reason_code,
        moved_by: input.moved_by_result_id.as_deref(),
    };
    let admission = ensure_revisable(&mut m.tx, &case, m.now).await?;
    ensure_reproduced(&mut m.tx, &p, &input).await?;
    if input.reason_code == "reverted_in_history" {
        crate::integrator_reverts::ensure_reverted_in_history(&mut m.tx, &p, &input.submission_id)
            .await?;
    }
    apply_integrator_revise(&mut m, &case, &admission, &input.evidence).await?;
    let value = revise_value(&input, &task, &admission);
    Ok(response(
        m.finish(value, Some(&p), "submission.reopened", &input.submission_id)
            .await?,
    ))
}
