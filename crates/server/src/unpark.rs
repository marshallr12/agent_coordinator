//! A human action to unpark a task the revise limit parked for agents.
//!
//! The limit counts agent revises in the last 24 hours (see
//! [`crate::autonomy::revise_limit_reached`]), so a parked task otherwise
//! stays out of agents' reach until the window lapses. `POST
//! …/tasks/{task}/unpark` records the time on the task; revises recorded
//! before it stop counting, and agents may claim and revise the task again at
//! once. Only a human may do this: agent credentials are refused.
use crate::{
    auth::Auth,
    autonomy::{agent_revise_count, park_revise_count, revise_limit_reached},
    error::AppError,
    mutation::Mutation,
    response,
    state::AppState,
    workflow::{bounded, payload},
};
use axum::{
    Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::HeaderMap,
    routing::post,
};
use coordinator_core::timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

type Reply = Result<Json<Value>, AppError>;

/// The unpark route.
pub fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/v1/projects/{project}/tasks/{task}/unpark",
        post(unpark_task),
    )
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct UnparkInput {
    reason: String,
}

/// `POST …/tasks/{task}/unpark`: releases a parked task so agents may claim it
/// again. Refused for any caller that is not a human, and for a task that is
/// not parked. Records a `task.unparked` event with the reason and the revises
/// that no longer count.
async fn unpark_task(
    State(s): State<AppState>,
    auth: Auth,
    Path((p, id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Json<UnparkInput>, JsonRejection>,
) -> Reply {
    let input = payload(body)?;
    bounded(&input.reason, "reason", 4096, true)?;
    let mut m = Mutation::begin(
        &s,
        &auth,
        &headers,
        &format!("POST /api/v1/projects/{p}/tasks/{id}/unpark"),
        &input,
    )
    .await?;
    if m.actor.kind != "human" {
        return Err(AppError::human_gate(
            "unpark",
            "Only a human can unpark a task the revise limit parked.",
        ));
    }
    if let Some(v) = m.replay {
        return Ok(response(v));
    }
    let lifecycle: Option<String> =
        sqlx::query_scalar("SELECT lifecycle FROM tasks WHERE project_id=? AND id=?")
            .bind(&p)
            .bind(&id)
            .fetch_optional(&mut *m.tx)
            .await?;
    let Some(lifecycle) = lifecycle else {
        return Err(AppError::not_found());
    };
    if lifecycle != "open" || !revise_limit_reached(&mut m.tx, &id, m.now).await? {
        return Err(AppError::conflict(
            "task_not_parked",
            "Only an open task the revise limit currently parks can be unparked.",
        ));
    }
    let counted = park_revise_count(&mut m.tx, &id, m.now).await?;
    let agent = agent_revise_count(&mut m.tx, &id, m.now).await?;
    sqlx::query("UPDATE tasks SET unparked_at=? WHERE id=?")
        .bind(m.now)
        .bind(&id)
        .execute(&mut *m.tx)
        .await?;
    let at = timestamp(m.now);
    let data = json!({
        "task_id": id, "unparked": true, "unparked_at": at, "reason": input.reason,
        "cleared_counted_revises_24h": counted, "cleared_agent_revises_24h": agent,
    });
    let event = json!({
        "reason": input.reason,
        "cleared_counted_revises_24h": counted, "cleared_agent_revises_24h": agent,
    });
    Ok(response(
        m.finish_with_event_data(data, &event, Some(&p), "task.unparked", &id)
            .await?,
    ))
}
