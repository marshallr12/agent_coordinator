//! The guards on an explicit `POST /api/v1/sessions/{id}/close`. Idle
//! maintenance (`session_idle`) never closes a session that holds work; an
//! explicit close refuses the same cases with a stable error code, so a raw
//! request cannot bypass what the CLI's `session close` checks. A closed
//! session can never be reopened.
use serde_json::{Value, json};
use sqlx::SqliteConnection;

use crate::error::AppError;

/// The most record ids one refusal names for each kind of blocker.
const NAMED: i64 = 10;

/// The code of a refusal because the session holds work.
pub const BLOCKED_CODE: &str = "session_close_blocked";
/// The code of a refusal because the session is a designated reviewer.
pub const REVIEWER_CODE: &str = "session_designated_reviewer";

/// The ids a refusal names, at most [`NAMED`] of one kind.
struct Named {
    ids: Vec<String>,
    more: bool,
}

impl Named {
    async fn fetch(
        c: &mut SqliteConnection,
        sql: &'static str,
        session: &str,
        now: i64,
    ) -> Result<Self, AppError> {
        let mut ids: Vec<String> = sqlx::query_scalar(sql)
            .bind(session)
            .bind(now)
            .bind(NAMED + 1)
            .fetch_all(&mut *c)
            .await?;
        let more = i64::try_from(ids.len()).is_ok_and(|len| len > NAMED);
        ids.truncate(usize::try_from(NAMED).unwrap_or(0));
        Ok(Self { ids, more })
    }

    fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    fn describe(&self, noun: &str) -> String {
        format!(
            "{noun} {}{}",
            self.ids.join(", "),
            if self.more { ", and more" } else { "" }
        )
    }

    fn value(&self) -> Value {
        json!({"ids": self.ids, "truncated": self.more})
    }
}

/// Active attempts of the session, even ones whose lease lapsed.
const ATTEMPTS_SQL: &str = "SELECT id FROM attempts WHERE session_id=?1 AND state='active' \
     ORDER BY id LIMIT ?3";
/// Held reservations of the session's attempts.
const RESERVATIONS_SQL: &str = "SELECT v.id FROM attempts a JOIN reservations v \
     ON v.project_id=a.project_id AND v.attempt_id=a.id \
     WHERE a.session_id=?1 AND v.state='held' ORDER BY v.id LIMIT ?3";
/// Jobs of the session that are live (a reporter that has not expired) or
/// uncertain (neither terminal nor reconciled).
const JOBS_SQL: &str = "SELECT id FROM (\
       SELECT j.id FROM attempts a JOIN jobs j ON j.attempt_id=a.id \
       WHERE a.session_id=?1 AND j.reconciled_at IS NULL \
         AND j.state NOT IN ('succeeded','failed','not_started') \
       UNION SELECT r.job_id FROM reporters r WHERE r.session_id=?1 AND r.expires_at>?2\
     ) ORDER BY id LIMIT ?3";
/// Queued or claimed agent and either reviews naming the session.
const REVIEWS_SQL: &str = "SELECT w.id FROM workflow_activities w \
     JOIN submissions s ON s.id=w.submission_id \
     WHERE s.designated_reviewer_session_id=?1 \
       AND w.kind IN ('agent_review','either_review') \
       AND w.state IN ('queued','active') ORDER BY w.id LIMIT ?3";

/// Refuses closing the open session `session` at `now` when it holds an
/// active attempt, a live or uncertain job, or a held reservation, and,
/// unless `force`, when it is the designated reviewer of a queued or
/// claimed review (which then needs a human). Runs in the closing
/// transaction, after the writer lock is held.
pub async fn ensure_closable(
    c: &mut SqliteConnection,
    session: &str,
    now: i64,
    force: bool,
) -> Result<(), AppError> {
    let attempts = Named::fetch(c, ATTEMPTS_SQL, session, now).await?;
    let reservations = Named::fetch(c, RESERVATIONS_SQL, session, now).await?;
    let jobs = Named::fetch(c, JOBS_SQL, session, now).await?;
    if !(attempts.is_empty() && reservations.is_empty() && jobs.is_empty()) {
        let mut held = Vec::new();
        for (named, noun) in [
            (&attempts, "active attempt"),
            (&reservations, "held reservation"),
            (&jobs, "live or uncertain job"),
        ] {
            if !named.is_empty() {
                held.push(named.describe(noun));
            }
        }
        let message = format!(
            "This session holds work and cannot be closed: {}. Release the attempt and resolve its reservations and jobs first; a closed session can never be reopened.",
            held.join("; ")
        );
        return Err(
            AppError::conflict(BLOCKED_CODE, &message).with_details(json!({
                "blockers": {
                    "active_attempts": attempts.value(),
                    "held_reservations": reservations.value(),
                    "live_jobs": jobs.value(),
                }
            })),
        );
    }
    if force {
        return Ok(());
    }
    let reviews = Named::fetch(c, REVIEWS_SQL, session, now).await?;
    if reviews.is_empty() {
        return Ok(());
    }
    let message = format!(
        "This session is the designated reviewer of {}. Closing it means each of those reviews will need a human. Repeat with force to close it anyway.",
        reviews.describe("queued or claimed review activity")
    );
    Err(
        AppError::conflict(REVIEWER_CODE, &message).with_details(json!({
            "designated_reviews": reviews.value(),
        })),
    )
}
