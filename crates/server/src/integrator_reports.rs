//! Integrator reports (planning p4-design §3 steps 1, 2, 4 and 6, step S4):
//! durable findings the integrator raises for the daily digest and, when a
//! human must act, for the human queue that `next` serves.
//!
//! A report is an attestation: the first write per (project, kind,
//! dedupe_key) wins, and a replay returns the stored row unchanged. The
//! service derives `requires_human` from the kind. Only a human resolves a
//! report; resolving a `privilege_gate` report records an `allow` or `deny`
//! decision, and `allow` lets the integrator push that report's result.
use crate::{
    auth::{Actor, Auth},
    credential_attributes::event_class,
    error::AppError,
    integrator::require_integrator_project,
    mutation::Mutation,
    response,
    state::AppState,
    workflow::{bounded, payload},
};
use axum::{
    Json, Router,
    extract::{Path, Query, State, rejection::JsonRejection},
    http::HeaderMap,
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection, sqlite::SqliteRow};
use std::collections::HashSet;

/// Days an open non-blocking `flaky` report may age, with no newer `flaky`
/// report for the same check, before the service closes it. `0` disables it.
pub const DEFAULT_FLAKY_REPORT_EXPIRY_DAYS: i64 = 14;
/// The most reports one bulk resolution names.
const MAX_BULK_REPORTS: usize = 100;
/// Reports closed per expiry sweep; the next sweep takes the rest.
const EXPIRY_BATCH: i64 = 100;
const DAY_MS: i64 = 24 * 3_600_000;

type Reply = Result<Json<Value>, AppError>;

/// Report kinds the integrator may raise.
const KINDS: &[&str] = &[
    "privilege_gate",
    "flaky",
    "fix_target",
    "unreviewed_landing",
    "target_rewritten",
    "ruleset_missing",
];
/// Kinds that stop the integrator until a human acts on them.
const HUMAN_KINDS: &[&str] = &["privilege_gate", "target_rewritten", "ruleset_missing"];
/// Upper bound on a report's serialized details.
const MAX_DETAILS_BYTES: usize = 65_536;
/// Reports returned per list call unless `limit` says otherwise.
const DEFAULT_LIST_LIMIT: i64 = 200;
/// The largest `limit` a list call accepts.
const MAX_LIST_LIMIT: i64 = 1000;
/// The longest `check_name` or `target_branch` filter value.
const MAX_FILTER_BYTES: usize = 512;
/// The longest `repository_url` filter value.
const MAX_URL_FILTER_BYTES: usize = 2048;
/// Open human-required reports listed per `next` call.
const HUMAN_QUEUE_LIMIT: i64 = 50;

/// The report routes: the integrator writes, readers list and show, humans
/// resolve.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/projects/{p}/integrator/reports",
            get(list_reports).post(record_report),
        )
        .route(
            "/api/v1/projects/{p}/integrator/reports/{id}",
            get(show_report),
        )
        .route(
            "/api/v1/projects/{p}/integrator/reports/{id}/resolve",
            post(resolve_report),
        )
        .route(
            "/api/v1/projects/{p}/integrator/reports/bulk-resolve",
            post(bulk_resolve_reports),
        )
}

/// One finding the integrator reports.
#[derive(Deserialize, Serialize)]
struct ReportInput {
    kind: String,
    dedupe_key: String,
    task_id: Option<String>,
    submission_id: Option<String>,
    result_id: Option<String>,
    details: Value,
}

impl ReportInput {
    /// Checks the kind, identities and bounds before any state is read.
    fn validate(&self) -> Result<(), AppError> {
        if !KINDS.contains(&self.kind.as_str()) {
            return Err(AppError::bad_request(
                "kind is not an integrator report kind.",
            ));
        }
        bounded(&self.dedupe_key, "dedupe_key", 512, true)?;
        for (id, name) in self.references() {
            bounded(id.unwrap_or_default(), name, 100, false)?;
        }
        if self.kind == "privilege_gate" && self.result_id.is_none() {
            return Err(AppError::bad_request(
                "A privilege_gate report must name the result_id it gates.",
            ));
        }
        if !self.details.is_object() || self.details.to_string().len() > MAX_DETAILS_BYTES {
            return Err(AppError::bad_request(
                "details must be a JSON object of at most 64 KiB.",
            ));
        }
        Ok(())
    }

    /// The optional record references with their field names.
    fn references(&self) -> [(Option<&str>, &'static str); 3] {
        [
            (self.task_id.as_deref(), "task_id"),
            (self.submission_id.as_deref(), "submission_id"),
            (self.result_id.as_deref(), "result_id"),
        ]
    }
}

/// Refuses a reference that does not name a record of project `p`.
async fn require_references(
    c: &mut SqliteConnection,
    p: &str,
    input: &ReportInput,
) -> Result<(), AppError> {
    let checks = [
        (
            input.task_id.as_deref(),
            "SELECT count(*) FROM tasks WHERE id=? AND project_id=?",
        ),
        (
            input.submission_id.as_deref(),
            "SELECT count(*) FROM submissions WHERE id=? AND project_id=?",
        ),
        (
            input.result_id.as_deref(),
            "SELECT count(*) FROM integrator_results WHERE id=? AND project_id=?",
        ),
    ];
    for (id, sql) in checks {
        let Some(id) = id else { continue };
        let found: i64 = sqlx::query_scalar(sql)
            .bind(id)
            .bind(p)
            .fetch_one(&mut *c)
            .await?;
        if found == 0 {
            return Err(AppError::not_found());
        }
    }
    Ok(())
}

/// Serializes one stored report. `allowed` is true only for a resolved
/// report whose human decision was `allow`. `requires_human` is the stored
/// flag, except for an open report in `automatic` (see
/// [`crate::integrator_fix::automatic_report_ids`]), whose own fix task an agent
/// can still finish. `resolution_kind` is `automatic`, `human` or null.
/// `bulk_resolvable` is true for an open report that is neither a
/// `privilege_gate` nor stored with `requires_human=1`: the stored column, not
/// the served flag, which the automatic-fix masking can turn false.
fn report_value(row: &SqliteRow, automatic: &HashSet<String>) -> Result<Value, AppError> {
    let decision: Option<String> = row.get("decision");
    let resolved_at: Option<i64> = row.get("resolved_at");
    Ok(json!({
        "id": row.get::<String, _>("id"),
        "project_id": row.get::<String, _>("project_id"),
        "kind": row.get::<String, _>("kind"),
        "task_id": row.get::<Option<String>, _>("task_id"),
        "submission_id": row.get::<Option<String>, _>("submission_id"),
        "result_id": row.get::<Option<String>, _>("result_id"),
        "dedupe_key": row.get::<String, _>("dedupe_key"),
        "details": serde_json::from_str::<Value>(row.get("details_json"))?,
        "requires_human": row.get::<i64, _>("requires_human") == 1
            && !automatic.contains(row.get::<&str, _>("id")),
        "created_at": coordinator_core::timestamp(row.get("created_at")),
        "resolved_at": resolved_at.map(coordinator_core::timestamp),
        "resolved_by": row.get::<Option<String>, _>("resolved_by"),
        "resolution_note": row.get::<Option<String>, _>("resolution_note"),
        "resolution_kind": row.get::<Option<String>, _>("resolution_kind"),
        "decision": decision,
        "allowed": resolved_at.is_some() && decision.as_deref() == Some("allow"),
        "bulk_resolvable": bulk_resolvable(row),
    }))
}

/// Whether an open report may be resolved in bulk: not a `privilege_gate`
/// (which takes a decision) and stored with `requires_human=0`.
fn bulk_resolvable(row: &SqliteRow) -> bool {
    row.get::<Option<i64>, _>("resolved_at").is_none()
        && row.get::<&str, _>("kind") != "privilege_gate"
        && row.get::<i64, _>("requires_human") == 0
}

/// Whether a report needs a human: its kind always does, or the integrator
/// marked it `blocks_subject` (a subject it cannot move on its own, such as a
/// failure on the target or a refused rerun), so it is never parked unseen.
fn needs_human(input: &ReportInput) -> bool {
    HUMAN_KINDS.contains(&input.kind.as_str()) || input.details["blocks_subject"] == true
}

/// Inserts the report unless its (project, kind, dedupe_key) is taken,
/// deriving `requires_human` from its kind or its `blocks_subject` detail. Returns the stored row and
/// whether this call created it.
async fn insert_report(
    m: &mut Mutation,
    p: &str,
    input: &ReportInput,
) -> Result<(SqliteRow, bool), AppError> {
    let id = uuid::Uuid::new_v4().to_string();
    let human = needs_human(input);
    sqlx::query("INSERT INTO integrator_reports(id,project_id,kind,task_id,submission_id,result_id,dedupe_key,details_json,requires_human,created_by,created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(project_id,kind,dedupe_key) DO NOTHING")
        .bind(&id).bind(p).bind(&input.kind).bind(&input.task_id).bind(&input.submission_id)
        .bind(&input.result_id).bind(&input.dedupe_key).bind(input.details.to_string())
        .bind(i64::from(human)).bind(&m.actor.id).bind(m.now).execute(&mut *m.tx).await?;
    let row = sqlx::query(
        "SELECT * FROM integrator_reports WHERE project_id=? AND kind=? AND dedupe_key=?",
    )
    .bind(p)
    .bind(&input.kind)
    .bind(&input.dedupe_key)
    .fetch_one(&mut *m.tx)
    .await?;
    let created = row.get::<String, _>("id") == id;
    Ok((row, created))
}

/// `POST …/integrator/reports`: records a finding once per dedupe key. A
/// replay returns the stored row (including any resolution) and changes
/// nothing, so it neither emits an event nor stores a mutation receipt. A new
/// failing run under the key of a `target_failing` report that resolved itself
/// is no replay: it reopens that report.
async fn record_report(
    State(s): State<AppState>,
    auth: Auth,
    Path(p): Path<String>,
    headers: HeaderMap,
    body: Result<Json<ReportInput>, JsonRejection>,
) -> Reply {
    let input = payload(body)?;
    input.validate()?;
    let op = format!("POST /api/v1/projects/{p}/integrator/reports");
    let mut m = Mutation::begin(&s, &auth, &headers, &op, &input).await?;
    if let Some(v) = m.replay.take() {
        return Ok(response(v));
    }
    require_integrator_project(&mut m.tx, &p).await?;
    require_references(&mut m.tx, &p, &input).await?;
    let (mut row, created) = insert_report(&mut m, &p, &input).await?;
    let mut event = "integrator.report_recorded";
    if !created
        && let Some(reopened) =
            crate::integrator_fix::reopen_for_new_failure(&mut m, &row, &input.details).await?
    {
        (row, event) = (reopened, "integrator.report_reopened");
    }
    let automatic = crate::integrator_fix::automatic_report_ids(&mut m.tx, &p, m.now).await?;
    let (mut value, record) = (report_value(&row, &automatic)?, row.get::<String, _>("id"));
    if !created && event == "integrator.report_recorded" {
        return Ok(response(value));
    }
    if let Some(task) = crate::integrator_fix::open_for_report(&mut m, &p, &row).await? {
        // The new task is open and unblocked, so the service has this report.
        value["fix_task_id"] = json!(task);
        value["requires_human"] = json!(false);
    }
    Ok(response(m.finish(value, Some(&p), event, &record).await?))
}

/// Why an open `rerun_refused` or `ci_not_started` report no longer needs a
/// human: its result's submission was superseded or its subject is
/// integrated, or a newer attempt of its run was recorded (for the named
/// check, when the report names one; a later rerun went through).
macro_rules! close_stale_sql {
    ($reason:literal) => {
        concat!(
            "UPDATE integrator_reports SET resolved_at=?,resolved_by=?,resolution_note=?,\
             resolution_kind='automatic' \
             WHERE project_id=? AND kind='flaky' AND resolved_at IS NULL \
             AND result_id IS NOT NULL \
             AND json_extract(details_json,'$.verdict') IN ('rerun_refused','ci_not_started') \
             AND ",
            $reason
        )
    };
}

/// Resolves the project's open `rerun_refused` and `ci_not_started` reports
/// that went stale, with a note saying why. The service owns this (the
/// integrator cannot resolve its own reports): it runs inside the mutations
/// that make a report stale, a receipt for a newer attempt of the report's
/// run, the integration of the subject, and the supersession of the
/// submission, so the digest never pages for work that went through.
pub(crate) async fn close_stale_rerun_reports(
    c: &mut SqliteConnection,
    p: &str,
    actor: &str,
    now: i64,
) -> Result<(), AppError> {
    let finished = close_stale_sql!(
        "EXISTS(SELECT 1 FROM integrator_results r JOIN submissions s ON s.id=r.submission_id \
         LEFT JOIN workflow_subjects ws ON ws.task_id=s.task_id \
         WHERE r.id=integrator_reports.result_id \
         AND (s.superseded_at IS NOT NULL OR ws.phase='done'))"
    );
    let rerun = close_stale_sql!(
        "EXISTS(SELECT 1 FROM integrator_receipts rc \
         WHERE rc.result_id=integrator_reports.result_id \
         AND rc.run_id=json_extract(details_json,'$.run_id') \
         AND rc.run_attempt>json_extract(details_json,'$.run_attempt') \
         AND rc.check_name=coalesce(json_extract(details_json,'$.check_name'),rc.check_name))"
    );
    for (sql, note) in [
        (
            finished,
            "Resolved automatically: the result was integrated or superseded.",
        ),
        (
            rerun,
            "Resolved automatically: a later rerun of the run went through.",
        ),
    ] {
        sqlx::query(sql)
            .bind(now)
            .bind(actor)
            .bind(note)
            .bind(p)
            .execute(&mut *c)
            .await?;
    }
    Ok(())
}

/// Refuses an unknown project.
async fn require_project(c: &mut SqliteConnection, p: &str) -> Result<(), AppError> {
    let found: i64 = sqlx::query_scalar("SELECT count(*) FROM projects WHERE id=?")
        .bind(p)
        .fetch_one(&mut *c)
        .await?;
    if found == 0 {
        return Err(AppError::not_found());
    }
    Ok(())
}

/// One page request of `GET …/integrator/reports`.
#[derive(Deserialize)]
struct ListQuery {
    open: Option<bool>,
    task_id: Option<String>,
    kind: Option<String>,
    check_name: Option<String>,
    repository_url: Option<String>,
    target_branch: Option<String>,
    limit: Option<i64>,
    before: Option<String>,
}

/// The filters of one report page; a `None` filter keeps every report.
struct ReportFilter<'a> {
    open: bool,
    task_id: Option<&'a str>,
    kind: Option<&'a str>,
    check_name: Option<&'a str>,
    repository_url: Option<&'a str>,
    target_branch: Option<&'a str>,
}

impl ListQuery {
    /// The page size: `limit`, else the default; refuses out-of-range values.
    fn limit(&self) -> Result<i64, AppError> {
        match self.limit.unwrap_or(DEFAULT_LIST_LIMIT) {
            limit @ 1..=MAX_LIST_LIMIT => Ok(limit),
            _ => Err(AppError::bad_request("limit must be between 1 and 1000.")),
        }
    }

    /// The page filters, after refusing an unknown kind or an over-long value.
    fn filter(&self) -> Result<ReportFilter<'_>, AppError> {
        if let Some(kind) = &self.kind
            && !KINDS.contains(&kind.as_str())
        {
            return Err(AppError::bad_request(
                "kind is not an integrator report kind.",
            ));
        }
        let texts = [
            (&self.task_id, "task_id", 100),
            (&self.check_name, "check_name", MAX_FILTER_BYTES),
            (&self.repository_url, "repository_url", MAX_URL_FILTER_BYTES),
            (&self.target_branch, "target_branch", MAX_FILTER_BYTES),
        ];
        for (value, name, max) in texts {
            bounded(value.as_deref().unwrap_or_default(), name, max, false)?;
        }
        Ok(ReportFilter {
            open: self.open.unwrap_or(false),
            task_id: self.task_id.as_deref(),
            kind: self.kind.as_deref(),
            check_name: self.check_name.as_deref(),
            repository_url: self.repository_url.as_deref(),
            target_branch: self.target_branch.as_deref(),
        })
    }
}

/// The insertion position of cursor report `before`; past the newest
/// report when there is no cursor.
async fn cursor(c: &mut SqliteConnection, p: &str, before: Option<&str>) -> Result<i64, AppError> {
    let Some(id) = before else {
        return Ok(i64::MAX);
    };
    sqlx::query_scalar("SELECT rowid FROM integrator_reports WHERE id=? AND project_id=?")
        .bind(id)
        .bind(p)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(AppError::not_found)
}

/// One page of project `p`'s reports, newest first, recorded before
/// position `before`; only unresolved ones when `open`, and only those that
/// match every other filter given (the check, repository and branch are the
/// ones the report's details name).
async fn report_page(
    c: &mut SqliteConnection,
    p: &str,
    filter: &ReportFilter<'_>,
    (before, limit): (i64, i64),
    automatic: &HashSet<String>,
) -> Result<Vec<Value>, AppError> {
    let rows = sqlx::query(
        "SELECT * FROM integrator_reports WHERE project_id=? \
         AND (?=0 OR resolved_at IS NULL) AND (? IS NULL OR task_id=?) \
         AND (? IS NULL OR kind=?) \
         AND (? IS NULL OR json_extract(details_json,'$.check_name')=?) \
         AND (? IS NULL OR json_extract(details_json,'$.repository_url')=?) \
         AND (? IS NULL OR json_extract(details_json,'$.target_branch')=?) \
         AND rowid<? ORDER BY rowid DESC LIMIT ?",
    )
    .bind(p)
    .bind(filter.open)
    .bind(filter.task_id)
    .bind(filter.task_id)
    .bind(filter.kind)
    .bind(filter.kind)
    .bind(filter.check_name)
    .bind(filter.check_name)
    .bind(filter.repository_url)
    .bind(filter.repository_url)
    .bind(filter.target_branch)
    .bind(filter.target_branch)
    .bind(before)
    .bind(limit)
    .fetch_all(&mut *c)
    .await?;
    rows.iter()
        .map(|row| report_value(row, automatic))
        .collect()
}

/// `GET …/integrator/reports?open=true&task_id=<id>&kind=<kind>&check_name=<name>
/// &repository_url=<url>&target_branch=<branch>&limit=200&before=<id>`:
/// the project's reports, newest first, for any reader (the digest, the
/// dashboard, agents). `next_before` is the cursor of the following page,
/// or null when this page is the last.
async fn list_reports(
    State(s): State<AppState>,
    _auth: Auth,
    Path(p): Path<String>,
    Query(query): Query<ListQuery>,
) -> Reply {
    let limit = query.limit()?;
    let filter = query.filter()?;
    let mut c = s.pool.acquire().await?;
    require_project(&mut c, &p).await?;
    let before = cursor(&mut c, &p, query.before.as_deref()).await?;
    let automatic = crate::integrator_fix::automatic_report_ids(&mut c, &p, s.now()).await?;
    let items = report_page(&mut c, &p, &filter, (before, limit), &automatic).await?;
    let full = i64::try_from(items.len()).unwrap_or(i64::MAX) == limit;
    let next = full
        .then(|| items.last().map(|r| r["id"].clone()))
        .flatten();
    Ok(response(
        json!({"project_id": p, "items": items, "next_before": next}),
    ))
}

/// `GET …/integrator/reports/{id}`: one report in the shape of a list item,
/// for any reader. Another project's report is as unknown as a missing one.
async fn show_report(
    State(s): State<AppState>,
    _auth: Auth,
    Path((p, id)): Path<(String, String)>,
) -> Reply {
    let mut c = s.pool.acquire().await?;
    require_project(&mut c, &p).await?;
    let row = sqlx::query("SELECT * FROM integrator_reports WHERE id=? AND project_id=?")
        .bind(&id)
        .bind(&p)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(AppError::not_found)?;
    let automatic = crate::integrator_fix::automatic_report_ids(&mut c, &p, s.now()).await?;
    Ok(response(report_value(&row, &automatic)?))
}

/// Open human-required reports as human-queue items for `next`, oldest
/// first: labelled with `required_actor` and the report kind as `gate`,
/// plus the resolve call.
pub(crate) async fn human_queue_items(
    c: &mut SqliteConnection,
    p: &str,
    now: i64,
) -> Result<Vec<Value>, AppError> {
    open_human_items(c, p, false, now).await
}

/// The same items without those of canary tasks, for the digest's human
/// interventions: a canary task is a probe, not work.
pub(crate) async fn human_queue_items_without_canary(
    c: &mut SqliteConnection,
    p: &str,
    now: i64,
) -> Result<Vec<Value>, AppError> {
    open_human_items(c, p, true, now).await
}

/// The open human-required reports of `p` as items, leaving out those about
/// canary tasks when `without_canary` and those whose own fix task an agent
/// can still finish at `now`.
async fn open_human_items(
    c: &mut SqliteConnection,
    p: &str,
    without_canary: bool,
    now: i64,
) -> Result<Vec<Value>, AppError> {
    let automatic = crate::integrator_fix::automatic_report_ids(c, p, now).await?;
    let rows = sqlx::query(
        "SELECT * FROM integrator_reports WHERE project_id=? AND resolved_at IS NULL \
         AND requires_human=1 AND (?=0 OR task_id IS NULL OR task_id NOT IN \
         (SELECT id FROM tasks WHERE budget_exempt IS NOT NULL)) \
         AND id NOT IN (SELECT value FROM json_each(?)) ORDER BY rowid LIMIT ?",
    )
    .bind(p)
    .bind(without_canary)
    .bind(json!(automatic).to_string())
    .bind(HUMAN_QUEUE_LIMIT)
    .fetch_all(&mut *c)
    .await?;
    let reports = rows
        .iter()
        .map(|row| report_value(row, &automatic))
        .collect::<Result<Vec<_>, _>>()?;
    let mut items = Vec::with_capacity(reports.len());
    for report in reports {
        let title = match report["task_id"].as_str() {
            Some(task) => {
                sqlx::query_scalar("SELECT title FROM tasks WHERE id=? AND project_id=?")
                    .bind(task)
                    .bind(p)
                    .fetch_optional(&mut *c)
                    .await?
            }
            None => None,
        };
        items.push(human_item(p, report, title));
    }
    Ok(items)
}

/// One open report as a human-queue item, with the title of the task it names.
fn human_item(p: &str, report: Value, task_title: Option<String>) -> Value {
    let path = format!(
        "/api/v1/projects/{p}/integrator/reports/{}/resolve",
        report["id"].as_str().unwrap_or_default()
    );
    json!({
        "code": "integrator_report",
        "required_actor": "human",
        "gate": report["kind"],
        "task_title": task_title,
        "report": report,
        "call": {"method": "POST", "path": path},
    })
}

/// The open human-required report that blocks the integration of the subject
/// whose current submission is `submission`, as the task view shows it, or
/// null. A report counts when it names the submission (or a result of it), or
/// only the task; a `fix_target` report that blocks its subjects counts for
/// every subject of the same repository and target branch, since the target
/// is what needs fixing. The newest such report wins, and it blocks while the
/// service handles it itself (its own fix task is workable) as well as when a
/// human must act: `requires_human` says which. It disappears once it is
/// resolved, and the subject leaves integration when it integrates.
pub(crate) async fn integration_blocked(
    c: &mut SqliteConnection,
    p: &str,
    task_id: &str,
    submission: &Value,
    now: i64,
) -> Result<Value, AppError> {
    let row = sqlx::query(
        "SELECT * FROM integrator_reports WHERE project_id=? AND resolved_at IS NULL \
         AND requires_human=1 AND (submission_id=? \
         OR result_id IN (SELECT id FROM integrator_results WHERE submission_id=?) \
         OR (task_id=? AND submission_id IS NULL AND result_id IS NULL) \
         OR (kind='fix_target' AND json_extract(details_json,'$.blocks_subject')=1 \
         AND json_extract(details_json,'$.repository_url')=? \
         AND json_extract(details_json,'$.target_branch')=?)) ORDER BY rowid DESC LIMIT 1",
    )
    .bind(p)
    .bind(submission["id"].as_str())
    .bind(submission["id"].as_str())
    .bind(task_id)
    .bind(submission["repository"].as_str())
    .bind(submission["target_branch"].as_str())
    .fetch_optional(&mut *c)
    .await?;
    let Some(row) = row else {
        return Ok(Value::Null);
    };
    let automatic = crate::integrator_fix::automatic_report_ids(c, p, now).await?;
    let report = report_value(&row, &automatic)?;
    let details = &report["details"];
    let (id, kind) = (report["id"].clone(), report["kind"].clone());
    let target = |key: &str| details[key].as_str().unwrap_or_default();
    let fix_task = crate::integrator_fix::fix_task_value(
        c,
        p,
        (
            target("repository_url"),
            target("target_branch"),
            target("check_name"),
        ),
    )
    .await?;
    Ok(json!({
        "report_id": id,
        "kind": kind,
        "verdict": details["verdict"],
        "target_revision": details["x"],
        "result_revision": details["r"],
        "check_name": details["check_name"],
        "repository_url": details["repository_url"],
        "target_branch": details["target_branch"],
        "created_at": report["created_at"],
        "requires_human": report["requires_human"],
        "fix_task": fix_task,
        "action": blocked_action(&kind, &id, details, &fix_task),
    }))
}

/// What must happen about the blocking report, for `next_actions`: a
/// `target_failing` report resolves itself once the service-opened fix task
/// lands and the check passes on the target; any other report needs a human.
fn blocked_action(kind: &Value, id: &Value, details: &Value, fix_task: &Value) -> String {
    let text =
        |key: &str, fallback: &'static str| details[key].as_str().unwrap_or(fallback).to_owned();
    let id = id.as_str().unwrap_or_default();
    if kind == "fix_target" && details["verdict"] == "roster_workflow_changed" {
        return ship_outside_action(id, details);
    }
    if kind == "fix_target" && details["verdict"] == "target_failing" {
        return format!(
            "Integration is blocked: check {} fails on target {} of {}. The fix task {} repairs \
             the target; integrator report {id} resolves itself once the check passes on the \
             target tip. A subject whose declared check inputs are unchanged from the target \
             still lands.",
            text("check_name", "(unnamed)"),
            text("x", "(unknown revision)"),
            text("target_branch", "the target branch"),
            fix_task["task_id"].as_str().unwrap_or("(not open)"),
        );
    }
    if kind == "fix_target" {
        return format!(
            "Integration is blocked: check {} fails on target {} of {}. A human must fix \
             the target branch, then resolve integrator report {id}.",
            text("check_name", "(unnamed)"),
            text("x", "(unknown revision)"),
            text("target_branch", "the target branch"),
        );
    }
    if details["verdict"] == "ci_not_started" {
        return format!(
            "Integration is blocked: CI did not start check {} ({}). Check billing, the \
             spending limit and runner availability. The integrator asks for the job again on \
             its own, so nothing needs a manual rerun; integrator report {id} resolves itself.",
            text("check_name", "(unnamed)"),
            text("annotation", "no annotation"),
        );
    }
    format!(
        "Integration is blocked by an open {} integrator report ({}). A human must see \
         report {id} and resolve it.",
        kind.as_str().unwrap_or("integrator"),
        text("verdict", "no verdict"),
    )
}

/// The action for a result that changes the workflow file of a check in its
/// own roster (verdict `roster_workflow_changed`). The roster binds each
/// check to that file's blob at the result's T0, so no run of the result can
/// decide the check: the change can only land outside the integrator.
fn ship_outside_action(id: &str, details: &Value) -> String {
    let files = details["roster_workflows"].as_array().into_iter().flatten();
    let files: Vec<&str> = files.filter_map(Value::as_str).collect();
    format!(
        "Integration is blocked: result {} changes the required-check workflow file {}, so \
         the integrator can never land it. Land the change outside the integrator with \
         scripts/ship.py: once the target branch holds it, the integrator completes this \
         subject on its own (already contained for the exact candidate, a merge that changes \
         nothing for a rebased copy). Resolve integrator report {id} only after that. If the \
         subject is revised or stays blocked instead, reopen this submission and complete \
         the task as delivered externally.",
        details["r"].as_str().unwrap_or("(unknown revision)"),
        if files.is_empty() {
            "(unnamed)".to_owned()
        } else {
            files.join(", ")
        },
    )
}

/// A human's resolution of one report.
#[derive(Deserialize, Serialize)]
struct ResolveInput {
    note: String,
    decision: Option<String>,
}

impl ResolveInput {
    /// Checks the note and the decision value before any state is read.
    fn validate(&self) -> Result<(), AppError> {
        bounded(&self.note, "note", 2000, true)?;
        match self.decision.as_deref() {
            None | Some("allow" | "deny") => Ok(()),
            Some(_) => Err(AppError::bad_request("decision must be allow or deny.")),
        }
    }
}

/// Refuses a decision that does not fit the report's kind: a
/// `privilege_gate` report needs one, every other kind takes none.
fn require_decision_fits(kind: &str, input: &ResolveInput) -> Result<(), AppError> {
    match (kind == "privilege_gate", input.decision.is_some()) {
        (true, false) => Err(AppError::bad_request(
            "Resolving a privilege_gate report needs decision allow or deny.",
        )),
        (false, true) => Err(AppError::bad_request(
            "Only a privilege_gate report takes a decision.",
        )),
        _ => Ok(()),
    }
}

/// Loads an open report of project `p`, or refuses.
async fn open_report(c: &mut SqliteConnection, p: &str, id: &str) -> Result<SqliteRow, AppError> {
    let row = sqlx::query("SELECT * FROM integrator_reports WHERE id=? AND project_id=?")
        .bind(id)
        .bind(p)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(AppError::not_found)?;
    if row.get::<Option<i64>, _>("resolved_at").is_some() {
        return Err(AppError::conflict(
            "report_already_resolved",
            "This report was already resolved.",
        ));
    }
    Ok(row)
}

/// Marks the report resolved by the caller and returns the stored row.
async fn mark_resolved(
    m: &mut Mutation,
    id: &str,
    input: &ResolveInput,
) -> Result<SqliteRow, AppError> {
    sqlx::query("UPDATE integrator_reports SET resolved_at=?,resolved_by=?,resolution_note=?,decision=?,resolution_kind='human' WHERE id=?")
        .bind(m.now).bind(&m.actor.id).bind(&input.note).bind(&input.decision).bind(id)
        .execute(&mut *m.tx).await?;
    Ok(sqlx::query("SELECT * FROM integrator_reports WHERE id=?")
        .bind(id)
        .fetch_one(&mut *m.tx)
        .await?)
}

/// Refuses non-human callers with the labelled resolution gate.
fn require_human(actor: &Actor) -> Result<(), AppError> {
    if actor.kind == "human" {
        return Ok(());
    }
    Err(AppError::human_gate(
        "integrator_report_resolution",
        "Only a human operator resolves integrator reports.",
    ))
}

/// `POST …/integrator/reports/{id}/resolve`: a human closes a report; for a
/// `privilege_gate` report the decision says whether its result may be pushed.
async fn resolve_report(
    State(s): State<AppState>,
    auth: Auth,
    Path((p, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<ResolveInput>, JsonRejection>,
) -> Reply {
    let input = payload(body)?;
    input.validate()?;
    let op = format!("POST /api/v1/projects/{p}/integrator/reports/{id}/resolve");
    let mut m = Mutation::begin(&s, &auth, &headers, &op, &input).await?;
    if let Some(v) = m.replay.take() {
        return Ok(response(v));
    }
    require_human(&m.actor)?;
    let row = open_report(&mut m.tx, &p, &id).await?;
    require_decision_fits(row.get("kind"), &input)?;
    let value = report_value(&mark_resolved(&mut m, &id, &input).await?, &HashSet::new())?;
    Ok(response(
        m.finish(value, Some(&p), "integrator.report_resolved", &id)
            .await?,
    ))
}

/// Several reports resolved by one human with one note.
#[derive(Deserialize, Serialize)]
struct BulkResolveInput {
    report_ids: Vec<String>,
    note: String,
}

impl BulkResolveInput {
    /// Checks the count, the distinctness of the ids and the note before any
    /// state is read.
    fn validate(&self) -> Result<(), AppError> {
        if !(1..=MAX_BULK_REPORTS).contains(&self.report_ids.len()) {
            return Err(AppError::bad_request(
                "report_ids must name 1 through 100 reports.",
            ));
        }
        for id in &self.report_ids {
            bounded(id, "report_ids", 100, true)?;
        }
        if self.report_ids.iter().collect::<HashSet<_>>().len() != self.report_ids.len() {
            return Err(AppError::bad_request("report_ids must be distinct."));
        }
        bounded(&self.note, "note", 2000, true)
    }
}

/// Why report `id` cannot be resolved in bulk, or `None` when it can. Another
/// project's report is as unknown as a missing one. The stored
/// `requires_human` decides, not the served flag.
async fn bulk_refusal(
    c: &mut SqliteConnection,
    p: &str,
    id: &str,
) -> Result<Option<&'static str>, AppError> {
    let row = sqlx::query("SELECT * FROM integrator_reports WHERE id=? AND project_id=?")
        .bind(id)
        .bind(p)
        .fetch_optional(&mut *c)
        .await?;
    Ok(match row {
        None => Some("unknown"),
        Some(row) if row.get::<Option<i64>, _>("resolved_at").is_some() => Some("already_resolved"),
        Some(row) if row.get::<&str, _>("kind") == "privilege_gate" => Some("privilege_gate"),
        Some(row) if row.get::<i64, _>("requires_human") == 1 => Some("requires_human"),
        Some(_) => None,
    })
}

/// `POST …/integrator/reports/bulk-resolve`: a human closes several
/// non-blocking reports with one note. All or nothing: one report that is
/// unknown, resolved, a `privilege_gate` or stored with `requires_human=1`
/// refuses the call (`reports_not_bulk_resolvable`, naming each such id) and
/// changes nothing. Each report resolves as a single resolution would
/// (`resolution_kind` `human`) and records its own event.
async fn bulk_resolve_reports(
    State(s): State<AppState>,
    auth: Auth,
    Path(p): Path<String>,
    headers: HeaderMap,
    body: Result<Json<BulkResolveInput>, JsonRejection>,
) -> Reply {
    let input = payload(body)?;
    input.validate()?;
    let op = format!("POST /api/v1/projects/{p}/integrator/reports/bulk-resolve");
    let mut m = Mutation::begin(&s, &auth, &headers, &op, &input).await?;
    if let Some(v) = m.replay.take() {
        return Ok(response(v));
    }
    require_human(&m.actor)?;
    require_project(&mut m.tx, &p).await?;
    let mut refused = Vec::new();
    for id in &input.report_ids {
        if let Some(reason) = bulk_refusal(&mut m.tx, &p, id).await? {
            refused.push(json!({"report_id": id, "reason": reason}));
        }
    }
    if !refused.is_empty() {
        return Err(AppError::conflict(
            "reports_not_bulk_resolvable",
            "Some of these reports cannot be resolved in bulk. Nothing was changed.",
        )
        .with_details(json!({"reports": refused})));
    }
    let single = ResolveInput {
        note: input.note.clone(),
        decision: None,
    };
    let mut resolved = Vec::with_capacity(input.report_ids.len());
    let last = input.report_ids.len() - 1;
    for (n, id) in input.report_ids.iter().enumerate() {
        resolved.push(report_value(
            &mark_resolved(&mut m, id, &single).await?,
            &HashSet::new(),
        )?);
        if n < last {
            sqlx::query("INSERT INTO events(project_id,actor_id,kind,record_id,data_json,created_at,credential_class) VALUES(?,?,'integrator.report_resolved',?,'{}',?,?)")
                .bind(&p).bind(&m.actor.id).bind(id).bind(m.now).bind(event_class(&m.actor))
                .execute(&mut *m.tx).await?;
        }
    }
    let value = json!({"project_id": p, "resolved": resolved});
    Ok(response(
        m.finish(
            value,
            Some(&p),
            "integrator.report_resolved",
            &input.report_ids[last],
        )
        .await?,
    ))
}

/// Closes the open `flaky` reports that went stale: stored with
/// `requires_human=0`, recorded more than `flaky_report_expiry_days` ago, with
/// no `flaky` report (of any state) for the same `details.check_name` recorded
/// in the project within that time. A report the integrator marked as blocking
/// (`no_result`, `rerun_refused`) stores `requires_human=1` and is never
/// touched. Each is resolved `automatic` as its recorder (the backfill rule of
/// `resolution_kind`) with an age note and an `integrator.report_expired`
/// event. Does nothing when the setting is 0. Returns the ids closed.
pub async fn expire_stale_flaky_reports(state: &AppState) -> anyhow::Result<Vec<String>> {
    let days = state.config.flaky_report_expiry_days;
    if days <= 0 {
        return Ok(Vec::new());
    }
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    let clock = state.sample_clock(&mut tx).await?;
    if clock.incident_detected || clock.incident_active {
        tx.commit().await?;
        anyhow::bail!("clock_reconciliation_required: report expiry waits for a safe clock");
    }
    let ready: bool = sqlx::query_scalar(
        "SELECT coordination_state='ready' FROM service_state WHERE singleton=1",
    )
    .fetch_one(&mut *tx)
    .await?;
    if !ready {
        tx.commit().await?;
        return Ok(Vec::new());
    }
    let now = clock.now;
    let cutoff = now.saturating_sub(days.saturating_mul(DAY_MS));
    let stale = sqlx::query(
        "SELECT r.id,r.project_id,r.created_by FROM integrator_reports r \
         WHERE r.kind='flaky' AND r.resolved_at IS NULL AND r.requires_human=0 \
         AND r.created_at<? AND NOT EXISTS(SELECT 1 FROM integrator_reports n \
         WHERE n.project_id=r.project_id AND n.kind='flaky' AND n.created_at>=? \
         AND json_extract(n.details_json,'$.check_name') \
         IS json_extract(r.details_json,'$.check_name')) \
         ORDER BY r.created_at,r.id LIMIT ?",
    )
    .bind(cutoff)
    .bind(cutoff)
    .bind(EXPIRY_BATCH)
    .fetch_all(&mut *tx)
    .await?;
    let note =
        format!("Resolved automatically: no newer flaky report for this check in {days} days.");
    let mut closed = Vec::new();
    for row in stale {
        let id: String = row.get("id");
        let project: String = row.get("project_id");
        let recorder: String = row.get("created_by");
        sqlx::query("UPDATE integrator_reports SET resolved_at=?,resolved_by=?,resolution_note=?,resolution_kind='automatic' WHERE id=?")
            .bind(now).bind(&recorder).bind(&note).bind(&id)
            .execute(&mut *tx).await?;
        sqlx::query("INSERT INTO events(project_id,actor_id,kind,record_id,data_json,created_at) VALUES(?,?,'integrator.report_expired',?,'{}',?)")
            .bind(&project).bind(&recorder).bind(&id).bind(now)
            .execute(&mut *tx).await?;
        closed.push(id);
    }
    tx.commit().await?;
    Ok(closed)
}
