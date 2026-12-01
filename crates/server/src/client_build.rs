//! The client build reported in `X-Coordinator-Client-Build`.
//!
//! The header is advisory telemetry: it is parsed strictly, a missing or
//! malformed one is ignored (never refused), and it is kept out of every
//! mutation fingerprint, so a client that upgrades mid-retry replays cleanly.
use axum::http::HeaderMap;
use coordinator_core::client_build::{CLIENT_BUILD_HEADER, ClientBuild};
use serde_json::Value;
use sqlx::SqliteConnection;

/// The validated build in `headers`, as the JSON text stored in the database.
pub fn from_headers(headers: &HeaderMap) -> Option<String> {
    let mut values = headers.get_all(CLIENT_BUILD_HEADER).iter();
    let value = values.next()?;
    if values.next().is_some() {
        return None;
    }
    let build = ClientBuild::parse(value.to_str().ok()?)?;
    serde_json::to_string(&build.to_json()).ok()
}

/// A stored build as served: its JSON object with `reported_at` added when
/// the time is known, or null.
pub fn served(json: Option<String>, reported_at: Option<String>) -> Value {
    let Some(mut value) = json.and_then(|j| serde_json::from_str::<Value>(&j).ok()) else {
        return Value::Null;
    };
    if let (Some(at), Some(object)) = (reported_at, value.as_object_mut()) {
        object.insert("reported_at".into(), Value::String(at));
    }
    value
}

/// Records `build` for a session when it differs from what is stored.
pub async fn record_session(
    c: &mut SqliteConnection,
    session_id: &str,
    build: &str,
    now: i64,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE agent_sessions SET client_build_json=?1, client_build_at=?2 WHERE id=?3 AND client_build_json IS NOT ?1")
        .bind(build)
        .bind(now)
        .bind(session_id)
        .execute(&mut *c)
        .await?;
    Ok(())
}
