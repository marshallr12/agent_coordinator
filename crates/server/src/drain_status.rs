//! Read-only view of what a production deploy drain would refuse on.
//!
//! This mirrors the seven categories of `scripts/drain_check.py` with the same
//! predicates and ordering, plus project, holder and age for each row. It is
//! advisory: the script, which reads the database directly, remains the deploy
//! gate. `deploy/agentc/drain-cases.json` holds the cases that both the script's
//! test and `crates/server/tests/drain_status.rs` assert against, so the two
//! cannot drift apart unnoticed.
use axum::{
    Json, Router,
    extract::{Query, State},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use crate::{
    auth::{Auth, admin, timestamp, valid_id},
    error::AppError,
    response,
    state::AppState,
};

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/admin/drain-status", get(drain_status))
}

/// One drain category. `sql` selects, in order: the two id columns named by
/// `labels`, the state, the project id, the start time in milliseconds, and the
/// holder's session id, workstation and principal name. Every `?` binds one of
/// `binds`, which name the deploy's own task, attempt, job or reservation id.
struct Category {
    name: &'static str,
    description: &'static str,
    labels: [&'static str; 2],
    binds: &'static [&'static str],
    parked: bool,
    sql: &'static str,
}

const CATEGORIES: [Category; 7] = [
    Category {
        name: "attempts",
        description: "another task's current attempt, whatever its state",
        labels: ["attempt", "task"],
        binds: &["task", "attempt"],
        parked: false,
        sql: "SELECT t.current_attempt_id, t.id, COALESCE(a.state, 'missing'), t.project_id, \
              a.created_at, s.id, s.workstation_id, p.name FROM tasks t \
              LEFT JOIN attempts a ON a.id = t.current_attempt_id \
              LEFT JOIN agent_sessions s ON s.id = a.session_id \
              LEFT JOIN principals p ON p.id = s.principal_id \
              WHERE t.current_attempt_id IS NOT NULL AND t.id != ? AND t.current_attempt_id != ? \
              ORDER BY t.created_at, t.id",
    },
    Category {
        name: "jobs",
        description: "an unreconciled job whose state is not succeeded, failed or not_started",
        labels: ["job", "attempt"],
        binds: &["job"],
        parked: false,
        sql: "SELECT j.id, j.attempt_id, j.state, j.project_id, j.created_at, s.id, \
              s.workstation_id, p.name FROM jobs j \
              LEFT JOIN attempts a ON a.id = j.attempt_id \
              LEFT JOIN agent_sessions s ON s.id = a.session_id \
              LEFT JOIN principals p ON p.id = s.principal_id \
              WHERE j.state NOT IN ('succeeded', 'failed', 'not_started') \
              AND j.reconciled_at IS NULL AND j.id != ? ORDER BY j.created_at, j.id",
    },
    Category {
        name: "reservations",
        description: "a held reservation",
        labels: ["reservation", "attempt"],
        binds: &["reservation"],
        parked: false,
        sql: "SELECT r.id, r.attempt_id, r.state, r.project_id, r.created_at, s.id, \
              s.workstation_id, p.name FROM reservations r \
              LEFT JOIN attempts a ON a.id = r.attempt_id \
              LEFT JOIN agent_sessions s ON s.id = a.session_id \
              LEFT JOIN principals p ON p.id = s.principal_id \
              WHERE r.state = 'held' AND r.id != ? ORDER BY r.created_at, r.id",
    },
    Category {
        name: "held_integrations",
        description: "a held integration target",
        labels: ["hold", "activity"],
        binds: &["task", "task"],
        parked: false,
        sql: "SELECT h.id, h.activity_id, h.state, w.project_id, h.acquired_at, s.id, \
              s.workstation_id, p.name FROM integration_holds h \
              JOIN workflow_activities w ON w.id = h.activity_id \
              LEFT JOIN tasks act ON act.id = w.activity_task_id \
              LEFT JOIN attempts a ON a.id = act.current_attempt_id \
              LEFT JOIN agent_sessions s ON s.id = a.session_id \
              LEFT JOIN principals p ON p.id = s.principal_id \
              WHERE h.state = 'held' AND w.subject_task_id != ? AND w.activity_task_id != ? \
              ORDER BY h.acquired_at, h.id",
    },
    Category {
        name: "active_integrations",
        description: "an active integration activity",
        labels: ["activity", "subject_task"],
        binds: &["task", "task"],
        parked: false,
        sql: "SELECT w.id, w.subject_task_id, w.state, w.project_id, w.created_at, s.id, \
              s.workstation_id, p.name FROM workflow_activities w \
              LEFT JOIN tasks act ON act.id = w.activity_task_id \
              LEFT JOIN attempts a ON a.id = act.current_attempt_id \
              LEFT JOIN agent_sessions s ON s.id = a.session_id \
              LEFT JOIN principals p ON p.id = s.principal_id \
              WHERE w.kind = 'integration' AND w.state = 'active' \
              AND w.subject_task_id != ? AND w.activity_task_id != ? ORDER BY w.created_at, w.id",
    },
    Category {
        name: "recovery_required",
        description: "a parked recovery-required activity; reported, does not block",
        labels: ["activity", "subject_task"],
        binds: &["task", "task"],
        parked: true,
        sql: "SELECT w.id, w.subject_task_id, w.state, w.project_id, w.created_at, s.id, \
              s.workstation_id, p.name FROM workflow_activities w \
              LEFT JOIN tasks act ON act.id = w.activity_task_id \
              LEFT JOIN attempts a ON a.id = act.current_attempt_id \
              LEFT JOIN agent_sessions s ON s.id = a.session_id \
              LEFT JOIN principals p ON p.id = s.principal_id \
              WHERE w.state = 'recovery_required' \
              AND w.subject_task_id != ? AND w.activity_task_id != ? ORDER BY w.created_at, w.id",
    },
    Category {
        name: "publication_intents",
        description: "a publication intent with no reconciliation whose result is missing or uncertain",
        labels: ["activity", "submission"],
        binds: &["task", "task"],
        parked: false,
        sql: "SELECT p.activity_id, p.submission_id, COALESCE(i.publication_state, 'no_result'), \
              w.project_id, p.created_at, s.id, s.workstation_id, pr.name \
              FROM publication_intents p \
              JOIN workflow_activities w ON w.id = p.activity_id \
              LEFT JOIN integration_results i ON i.activity_id = p.activity_id \
              LEFT JOIN publication_reconciliations r ON r.activity_id = p.activity_id \
              LEFT JOIN tasks act ON act.id = w.activity_task_id \
              LEFT JOIN attempts a ON a.id = act.current_attempt_id \
              LEFT JOIN agent_sessions s ON s.id = a.session_id \
              LEFT JOIN principals pr ON pr.id = s.principal_id \
              WHERE (i.activity_id IS NULL OR i.publication_state = 'uncertain') \
              AND r.activity_id IS NULL \
              AND w.subject_task_id != ? AND w.activity_task_id != ? \
              ORDER BY p.created_at, p.activity_id",
    },
];

/// The deploy's own ids, which never block it. An absent id excludes nothing:
/// real ids are never empty.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Own {
    task: Option<String>,
    attempt: Option<String>,
    job: Option<String>,
    reservation: Option<String>,
}

impl Own {
    fn get(&self, name: &str) -> &str {
        match name {
            "task" => &self.task,
            "attempt" => &self.attempt,
            "job" => &self.job,
            _ => &self.reservation,
        }
        .as_deref()
        .unwrap_or("")
    }

    fn validate(&self) -> Result<(), AppError> {
        for (name, value) in [
            ("task", &self.task),
            ("attempt", &self.attempt),
            ("job", &self.job),
            ("reservation", &self.reservation),
        ] {
            if value.as_deref().is_some_and(|id| !valid_id(id)) {
                return Err(AppError::bad_request(&format!("Invalid {name} id.")));
            }
        }
        Ok(())
    }
}

async fn drain_status(
    State(state): State<AppState>,
    auth: Auth,
    Query(own): Query<Own>,
) -> Result<Json<Value>, AppError> {
    admin(&auth.actor)?;
    own.validate()?;
    // One read transaction is one snapshot of every category.
    let mut tx = state.pool.begin().await?;
    let now = state.now();
    let mut categories = Vec::with_capacity(CATEGORIES.len());
    let (mut blocking, mut parked) = (0, 0);
    for category in &CATEGORIES {
        let mut query = sqlx::query(category.sql);
        for name in category.binds {
            query = query.bind(own.get(name));
        }
        let mut rows = Vec::new();
        for row in query.fetch_all(&mut *tx).await? {
            let started_at = row.get::<Option<i64>, _>(4);
            let session = row.get::<Option<String>, _>(5);
            let holder = match (&session, row.get::<Option<String>, _>(7)) {
                (Some(session), Some(principal)) => json!({
                    "principal_name":principal,
                    "workstation_id":row.get::<Option<String>,_>(6),
                    "session_id":session,
                }),
                _ => Value::Null,
            };
            rows.push(json!({
                "category":category.name,
                "id":row.get::<Option<String>,_>(0),
                "ids":{
                    category.labels[0]:row.get::<Option<String>,_>(0),
                    category.labels[1]:row.get::<Option<String>,_>(1),
                },
                "state":row.get::<String,_>(2),
                "project_id":row.get::<String,_>(3),
                "holder":holder,
                "started_at":started_at.map(timestamp),
                "age_seconds":started_at.map(|ms| now.saturating_sub(ms).max(0) / 1000),
            }));
        }
        if category.parked {
            parked += rows.len();
        } else {
            blocking += rows.len();
        }
        categories.push(json!({
            "name":category.name,
            "description":category.description,
            "parked":category.parked,
            "count":rows.len(),
            "rows":rows,
        }));
    }
    tx.rollback().await?;
    Ok(response(json!({
        "generated_at":timestamp(now),
        "drained":blocking == 0,
        "blocking_count":blocking,
        "parked_count":parked,
        "categories":categories,
    })))
}
