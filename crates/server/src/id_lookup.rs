//! Resolve a unique id prefix to the project's task, workflow activity or submission.
//!
//! The listing endpoints leave out archived tasks and workflow-activity tasks, and
//! activities and submissions have no id-ordered list, so a client cannot find every
//! candidate by paging. The lookup is a primary-key range scan on the server.
use axum::{
    Json, Router,
    extract::{Path, Query, State},
    routing::get,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::Row;

use crate::{auth::Auth, error::AppError, response, state::AppState};

type Reply = Result<Json<Value>, AppError>;

const MIN_PREFIX: usize = 8;
const MAX_PREFIX: usize = 36;
const LIMIT: i64 = 10;

pub fn routes() -> Router<AppState> {
    Router::new().route("/api/v1/projects/{project}/id-lookup", get(id_lookup))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LookupQuery {
    kind: String,
    prefix: String,
}

/// Exclusive upper bound of every id that starts with `prefix`: the last
/// character moves to its successor. The prefix holds only `[0-9a-f-]`, so the
/// successor is an ordinary ASCII byte.
fn upper_bound(prefix: &str) -> String {
    let mut bytes = prefix.as_bytes().to_vec();
    if let Some(last) = bytes.last_mut() {
        *last += 1;
    }
    String::from_utf8(bytes).unwrap_or_default()
}

fn valid_prefix(prefix: &str) -> bool {
    (MIN_PREFIX..=MAX_PREFIX).contains(&prefix.len())
        && prefix
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c) || c == b'-')
}

/// Each query selects id, title, state and archived time for rows of one project
/// whose task is not deleted, in id order. Binds: project, lower bound, upper
/// bound, limit.
fn sql(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "task" => {
            "SELECT t.id, t.title, t.lifecycle AS state, t.archived_at FROM tasks t \
             WHERE t.project_id=? AND t.id>=? AND t.id<? AND t.deleted_at IS NULL \
             ORDER BY t.id LIMIT ?"
        }
        "activity" => {
            "SELECT w.id, a.title, w.state, a.archived_at FROM workflow_activities w \
             JOIN tasks a ON a.id=w.activity_task_id AND a.project_id=w.project_id \
             WHERE w.project_id=? AND w.id>=? AND w.id<? AND a.deleted_at IS NULL \
             ORDER BY w.id LIMIT ?"
        }
        "submission" => {
            "SELECT s.id, t.title, CASE WHEN s.superseded_at IS NULL THEN 'current' \
             ELSE 'superseded' END AS state, t.archived_at FROM submissions s \
             JOIN tasks t ON t.id=s.task_id AND t.project_id=s.project_id \
             WHERE s.project_id=? AND s.id>=? AND s.id<? AND t.deleted_at IS NULL \
             ORDER BY s.id LIMIT ?"
        }
        _ => return None,
    })
}

async fn id_lookup(
    State(s): State<AppState>,
    _auth: Auth,
    Path(p): Path<String>,
    Query(query): Query<LookupQuery>,
) -> Reply {
    let Some(sql) = sql(&query.kind) else {
        return Err(AppError::bad_request(
            "kind must be task, activity or submission.",
        ));
    };
    if !valid_prefix(&query.prefix) {
        return Err(AppError::bad_request(
            "prefix must be 8 to 36 characters of lowercase hexadecimal digits and hyphens.",
        ));
    }
    let mut c = s.pool.acquire().await?;
    sqlx::query("SELECT 1 FROM projects WHERE id=?")
        .bind(&p)
        .fetch_optional(&mut *c)
        .await?
        .ok_or_else(AppError::not_found)?;
    // One extra row tells a full page from a truncated one.
    let rows = sqlx::query(sql)
        .bind(&p)
        .bind(&query.prefix)
        .bind(upper_bound(&query.prefix))
        .bind(LIMIT + 1)
        .fetch_all(&mut *c)
        .await?;
    let truncated = rows.len() as i64 > LIMIT;
    let matches: Vec<Value> = rows
        .iter()
        .take(LIMIT as usize)
        .map(|row| {
            json!({
                "id":row.get::<String,_>("id"),
                "title":row.get::<String,_>("title"),
                "state":row.get::<String,_>("state"),
                "archived":row.get::<Option<i64>,_>("archived_at").is_some(),
            })
        })
        .collect();
    Ok(response(json!({
        "kind":query.kind,
        "prefix":query.prefix,
        "matches":matches,
        "truncated":truncated,
    })))
}
