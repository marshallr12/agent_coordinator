use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use coordinator_server::{
    auth::{digest, secret},
    router,
    state::{AppState, Clock, Config},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};
use std::time::Duration;
use tower::ServiceExt;
use uuid::Uuid;

struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
    fn use_monotonic_elapsed(&self) -> bool {
        false
    }
}

#[tokio::test]
async fn project_archive_hides_blocks_work_and_restores() {
    let f = Fixture::new().await;
    let p = f.project("project-archive").await;
    let task = f.task(&p, "Finished before archive", vec![]).await;
    let list = |archived: bool| {
        let query = if archived { "?archived=true" } else { "" };
        format!("/api/v1/projects{query}")
    };
    let ids = |body: &Value| -> Vec<String> {
        body["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|project| project["id"].as_str().unwrap().to_owned())
            .collect()
    };
    let archive = format!("/api/v1/projects/{p}/archive");
    let restore = format!("/api/v1/projects/{p}/restore");
    let input = json!({"reason":"Operator retired this project."});
    assert_eq!(
        f.call(
            &f.a,
            "POST",
            &archive,
            "agent-cannot-archive",
            input.clone()
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    let (_, active) = f.call(&f.admin, "GET", &list(false), "", json!({})).await;
    assert!(ids(&active).contains(&p));
    let (_, none) = f.call(&f.admin, "GET", &list(true), "", json!({})).await;
    assert!(!ids(&none).contains(&p));
    assert_eq!(
        f.call(&f.admin, "POST", &restore, "restore-active", input.clone())
            .await
            .1["error"]["code"],
        "project_not_archived"
    );
    let waiting = f.task(&p, "Still waiting", vec![]).await;
    // A claimed task keeps the project from being archived.
    f.ack(&f.a, &p).await;
    let (status, _) = f.claim(&f.a, &p, &task, "archive-live-claim", "work").await;
    assert_eq!(status, StatusCode::OK);
    let (status, refused) = f
        .call(&f.admin, "POST", &archive, "archive-live", input.clone())
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "project_active");
    sqlx::query("UPDATE tasks SET current_attempt_id=NULL,lifecycle='done' WHERE project_id=?")
        .bind(&p)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let (status, archived) = f
        .call(&f.admin, "POST", &archive, "archive-project", input.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{archived}");
    assert!(archived["data"]["archived_at"].is_string());
    let (_, active) = f.call(&f.admin, "GET", &list(false), "", json!({})).await;
    assert!(!ids(&active).contains(&p));
    let (_, shown) = f.call(&f.admin, "GET", &list(true), "", json!({})).await;
    assert!(ids(&shown).contains(&p));
    assert_eq!(
        f.call(&f.admin, "POST", &archive, "archive-again", input.clone())
            .await
            .1["error"]["code"],
        "project_archived"
    );
    // A session that acknowledged before the archive still cannot claim.
    let (status, refused) = f
        .claim(&f.a, &p, &waiting, "claim-in-archived", "work")
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "project_archived");
    // An archived project takes no new tasks.
    let (status, refused) = f
        .call(
            &f.admin,
            "POST",
            &format!("/api/v1/projects/{p}/tasks"),
            "task-in-archived",
            json!({"title":"Too late","description":"","acceptance_criteria":["Never runs"],"kind":"code","priority":2}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "project_archived");
    assert_eq!(
        f.call(&f.admin, "POST", &restore, "restore-project", input.clone())
            .await
            .0,
        StatusCode::OK
    );
    let (_, active) = f.call(&f.admin, "GET", &list(false), "", json!({})).await;
    assert!(ids(&active).contains(&p));
    let (_, none) = f.call(&f.admin, "GET", &list(true), "", json!({})).await;
    assert!(!ids(&none).contains(&p));
    f.task(&p, "Ready after restore", vec![]).await;
}

#[tokio::test]
async fn task_archive_restore_cancel_and_delete_are_separate_from_queue() {
    let f = Fixture::new().await;
    let p = f.project("task-archive").await;
    let task = f.task(&p, "Keep me", vec![]).await;
    set_origin(&f, &task, "human").await;
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}",
        task["id"].as_str().unwrap()
    );
    let archive = format!("{path}/archive");
    let restore = format!("{path}/restore");
    let input = |revision| json!({"expected_revision":revision,"reason":"Operator confirmed this work is obsolete."});
    assert_eq!(
        f.call(&f.a, "POST", &archive, "agent-cannot-archive", input(1))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.call(&f.admin, "POST", &archive, "archive-task", input(1))
            .await
            .0,
        StatusCode::OK
    );
    f.ack(&f.a, &p).await;
    let (archived_claim_status, archived_claim) = f
        .claim(&f.a, &p, &task, "archived-task-claim", "work")
        .await;
    assert_eq!(
        archived_claim_status,
        StatusCode::CONFLICT,
        "{archived_claim}"
    );
    assert_eq!(archived_claim["error"]["code"], "task_archived");
    let (_, main) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks"),
            "",
            json!({}),
        )
        .await;
    let (_, archived) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/archived"),
            "",
            json!({}),
        )
        .await;
    assert!(main["data"]["items"].as_array().unwrap().is_empty());
    assert_eq!(archived["data"]["items"].as_array().unwrap().len(), 1);
    assert!(
        f.call(&f.admin, "POST", &restore, "restore-task", input(2))
            .await
            .0
            == StatusCode::OK
    );
    let (_, main) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks"),
            "",
            json!({}),
        )
        .await;
    assert_eq!(main["data"]["items"].as_array().unwrap().len(), 1);
    let owned = f.task(&p, "Owned work", vec![]).await;
    f.ack(&f.a, &p).await;
    let (claim_status, _) = f
        .claim(&f.a, &p, &owned, "archive-guard-claim", "work")
        .await;
    assert_eq!(claim_status, StatusCode::OK);
    let owned_archive = format!(
        "/api/v1/projects/{p}/tasks/{}/archive",
        owned["id"].as_str().unwrap()
    );
    assert_eq!(
        f.call(&f.admin, "POST", &owned_archive, "archive-owned", input(1))
            .await
            .0,
        StatusCode::CONFLICT
    );
    let task_path = format!(
        "/api/v1/projects/{p}/tasks/{}",
        task["id"].as_str().unwrap()
    );
    // Canceling a task with no history deletes it.
    let (status, canceled) = f
        .call(
            &f.admin,
            "POST",
            &format!("{task_path}/cancel"),
            "cancel-task",
            input(3),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{canceled}");
    assert_eq!(canceled["data"]["deleted"], true);
    assert_eq!(canceled["data"]["archived"], false);
    let (lifecycle, deleted_at): (String, Option<i64>) =
        sqlx::query_as("SELECT lifecycle,deleted_at FROM tasks WHERE id=?")
            .bind(task["id"].as_str().unwrap())
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    assert_eq!(lifecycle, "canceled");
    assert!(deleted_at.is_some());
    for list in ["tasks", "tasks/archived"] {
        let (_, listed) = f
            .call(
                &f.admin,
                "GET",
                &format!("/api/v1/projects/{p}/{list}"),
                "",
                json!({}),
            )
            .await;
        assert!(
            !listed["data"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["id"] == task["id"]),
            "{list}"
        );
    }
    let (status, _) = f.call(&f.admin, "GET", &task_path, "", json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn canceling_a_task_with_history_archives_it() {
    let f = Fixture::new().await;
    let p = f.project("cancel-archives").await;
    let task = f.task(&p, "Keep my record", vec![]).await;
    set_origin(&f, &task, "human").await;
    let id = task["id"].as_str().unwrap();
    let dependent = f.task(&p, "Needs it", vec![id.to_owned()]).await;
    let path = format!("/api/v1/projects/{p}/tasks/{id}");
    let (status, canceled) = f
        .call(
            &f.admin,
            "POST",
            &format!("{path}/cancel"),
            "cancel-linked",
            json!({"expected_revision":1,"reason":"No longer wanted."}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{canceled}");
    assert_eq!(canceled["data"]["archived"], true);
    assert_eq!(canceled["data"]["deleted"], false);
    let (lifecycle, archived_at, deleted_at): (String, Option<i64>, Option<i64>) =
        sqlx::query_as("SELECT lifecycle,archived_at,deleted_at FROM tasks WHERE id=?")
            .bind(id)
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    assert_eq!(lifecycle, "canceled");
    assert!(archived_at.is_some());
    assert!(deleted_at.is_none());
    let (_, main) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks"),
            "",
            json!({}),
        )
        .await;
    assert!(
        !main["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == task["id"])
    );
    let (_, archived) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/archived"),
            "",
            json!({}),
        )
        .await;
    assert!(
        archived["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == task["id"])
    );
    let (status, shown) = f.call(&f.admin, "GET", &path, "", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    assert_eq!(shown["data"]["lifecycle_events"][0]["action"], "canceled");
    assert!(dependent["id"].is_string());
}
const DELIVERED: &str = "24a7f3dd8da404b86fcfe5e81a730f98982438d8";

fn external_completion(revision: i64, checks: Value) -> Value {
    json!({"expected_revision":revision,"delivered_revision":DELIVERED,"target_branch":"main","reason":"Landed by scripts/ship.py because it touches .github/workflows.","checks":checks})
}

#[tokio::test]
async fn a_human_completes_a_task_delivered_outside_the_coordinator() {
    let f = Fixture::new().await;
    let p = f.project("external-completion").await;
    sqlx::query("INSERT INTO workflow_policies(project_id,revision,canonical_repository_key,required_checks_json,updated_by,updated_at) VALUES(?,1,'example.com/test/repo',?,(SELECT id FROM principals LIMIT 1),1)")
        .bind(&p)
        .bind(r#"[{"identity":"Coordination checks","version":"v1","environment":"ci"},{"identity":"Documentation checks","version":"v1","environment":"ci"}]"#)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let task = f.task(&p, "Deploy-scripts CI job", vec![]).await;
    set_origin(&f, &task, "agent").await;
    let id = task["id"].as_str().unwrap();
    let dependent = f.task(&p, "Needs it", vec![id.to_owned()]).await;
    let path = format!("/api/v1/projects/{p}/tasks/{id}");
    let both = json!([{"identity":"Coordination checks","conclusion":"success"},{"identity":"Documentation checks","conclusion":"success"}]);

    // Each refusal leaves the task open at the same revision.
    let missing = external_completion(
        1,
        json!([{"identity":"Coordination checks","conclusion":"success"}]),
    );
    let (status, v) = f
        .call(
            &f.admin,
            "POST",
            &format!("{path}/complete-external"),
            "missing",
            missing,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "required_check_missing");
    let failed = json!([{"identity":"Coordination checks","conclusion":"success"},{"identity":"Documentation checks","conclusion":"failure"}]);
    let (status, v) = f
        .call(
            &f.admin,
            "POST",
            &format!("{path}/complete-external"),
            "failed",
            external_completion(1, failed),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    let mut elsewhere = external_completion(1, both.clone());
    elsewhere["target_branch"] = json!("feature");
    let (status, v) = f
        .call(
            &f.admin,
            "POST",
            &format!("{path}/complete-external"),
            "branch",
            elsewhere,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "target_branch_mismatch");
    let mut short = external_completion(1, both.clone());
    short["delivered_revision"] = json!("24a7f3d");
    let (status, _) = f
        .call(
            &f.admin,
            "POST",
            &format!("{path}/complete-external"),
            "short",
            short,
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, v) = f
        .call(
            &f.admin,
            "POST",
            &format!("{path}/complete-external"),
            "stale",
            external_completion(9, both.clone()),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "task_revision_changed");

    let (status, done) = f
        .call(
            &f.admin,
            "POST",
            &format!("{path}/complete-external"),
            "complete",
            external_completion(1, both),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["data"]["lifecycle"], "done");
    let (lifecycle, revision, archived, deleted): (String, i64, Option<i64>, Option<i64>) =
        sqlx::query_as("SELECT lifecycle,revision,archived_at,deleted_at FROM tasks WHERE id=?")
            .bind(id)
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    assert_eq!((lifecycle.as_str(), revision), ("done", 2));
    assert!(archived.is_none() && deleted.is_none());
    let (status, shown) = f.call(&f.admin, "GET", &path, "", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    assert_eq!(shown["data"]["lifecycle"], "done");
    let event = &shown["data"]["lifecycle_events"][0];
    assert_eq!(event["action"], "completed_externally");
    assert_eq!(event["delivered_revision"], DELIVERED);
    assert_eq!(event["target_branch"], "main");
    assert_eq!(event["checks"].as_array().unwrap().len(), 2);
    let ready: i64 =
        sqlx::query_scalar("SELECT count(*) FROM tasks WHERE id=? AND lifecycle='open'")
            .bind(dependent["id"].as_str().unwrap())
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    assert_eq!(ready, 1);

    // A task that is already done cannot be completed again.
    let (status, v) = f.call(&f.admin, "POST", &format!("{path}/complete-external"), "again", external_completion(2, json!([{"identity":"Coordination checks","conclusion":"success"},{"identity":"Documentation checks","conclusion":"success"}]))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "task_lifecycle_invalid");
}

#[tokio::test]
async fn an_agent_cannot_complete_a_task_externally_even_when_delegated() {
    let f = Fixture::new().await;
    let p = f.project("external-completion-agent").await;
    let checks = json!([{"identity":"Coordination checks","conclusion":"success"}]);
    for origin in ["agent", "service", "human"] {
        let (path, revision) = ready_for(&f, &p, "cancel", origin).await;
        let (status, v) = f
            .call(
                &f.a,
                "POST",
                &format!("{path}/complete-external"),
                &format!("agent-{origin}"),
                external_completion(revision, checks.clone()),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{origin}: {v}");
        assert_eq!(
            v["error"]["details"]["gate"], "task_external_completion",
            "{origin}: {v}"
        );
    }
    let change = json!({"expected_revision":1,"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"Read all evidence","agent_rule_editing":true,"automatic_integration":true});
    let (status, v) = f
        .call(
            &f.admin,
            "PATCH",
            &format!("/api/v1/projects/{p}/policy"),
            "delegate",
            change,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (path, revision) = ready_for(&f, &p, "cancel", "agent").await;
    let (status, v) = f
        .call(
            &f.a,
            "POST",
            &format!("{path}/complete-external"),
            "delegated",
            external_completion(revision, checks),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    let lifecycle: String = sqlx::query_scalar("SELECT lifecycle FROM tasks WHERE id=?")
        .bind(path.rsplit('/').next().unwrap())
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(lifecycle, "open");
}

#[tokio::test]
async fn external_completion_waits_for_the_owner_to_release_the_task() {
    let f = Fixture::new().await;
    let p = f.project("external-completion-owned").await;
    let t = f.task(&p, "owned", vec![]).await;
    f.ack(&f.a, &p).await;
    let (status, v) = f.claim(&f.a, &p, &t, "claim", "work").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let path = format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap());
    let body = external_completion(
        1,
        json!([{"identity":"Coordination checks","conclusion":"success"}]),
    );
    let (status, v) = f
        .call(
            &f.admin,
            "POST",
            &format!("{path}/complete-external"),
            "owned",
            body,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "task_attempt_protected");
}

async fn set_origin(f: &Fixture, task: &Value, origin: &str) {
    sqlx::query("UPDATE tasks SET origin=?,lifecycle='open',budget_held_at=NULL WHERE id=?")
        .bind(origin)
        .bind(task["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();
}
async fn task_with_origin(f: &Fixture, p: &str, title: &str, origin: &str) -> (String, Value) {
    let task = f.task(p, title, vec![]).await;
    set_origin(f, &task, origin).await;
    (
        format!(
            "/api/v1/projects/{p}/tasks/{}",
            task["id"].as_str().unwrap()
        ),
        task,
    )
}
/// Put a fresh task of `origin` into the state `action` applies to; returns its path and revision.
async fn ready_for(f: &Fixture, p: &str, action: &str, origin: &str) -> (String, i64) {
    let (path, task) = task_with_origin(f, p, &format!("{action} {origin}"), origin).await;
    let id = task["id"].as_str().unwrap();
    let sql = match action {
        "restore" => "UPDATE tasks SET archived_at=1 WHERE id=?",
        "delete" => "UPDATE tasks SET lifecycle='canceled' WHERE id=?",
        _ => "UPDATE tasks SET lifecycle='open' WHERE id=?",
    };
    sqlx::query(sql)
        .bind(id)
        .execute(&f.state.pool)
        .await
        .unwrap();
    (path, 1)
}
async fn lifecycle(
    f: &Fixture,
    c: &Caller,
    action: &str,
    (path, revision): (&str, i64),
    key: &str,
) -> (StatusCode, Value) {
    let body = json!({"expected_revision":revision,"reason":"Cleaning up."});
    if action == "delete" {
        f.call(c, "DELETE", path, key, body).await
    } else {
        f.call(c, "POST", &format!("{path}/{action}"), key, body)
            .await
    }
}

#[tokio::test]
async fn agents_manage_agent_and_service_tasks_but_not_human_ones() {
    let f = Fixture::new().await;
    let p = f.project("lifecycle-matrix").await;
    for action in ["cancel", "archive", "restore", "delete"] {
        for origin in ["human", "agent", "service"] {
            for caller in [&f.admin, &f.a] {
                let (path, revision) = ready_for(&f, &p, action, origin).await;
                let key = format!("{action}-{origin}-{}", caller.human);
                let (status, v) = lifecycle(&f, caller, action, (&path, revision), &key).await;
                if caller.human || origin != "human" {
                    assert_eq!(status, StatusCode::OK, "{action} {origin}: {v}");
                    let id = path.rsplit('/').next().unwrap();
                    let (rev, deleted, archived, state): (i64, Option<i64>, Option<i64>, String) =
                        sqlx::query_as(
                            "SELECT revision,deleted_at,archived_at,lifecycle FROM tasks WHERE id=?",
                        )
                        .bind(id)
                        .fetch_one(&f.state.pool)
                        .await
                        .unwrap();
                    assert_eq!(rev, revision + 1, "{action} {origin}");
                    match action {
                        "cancel" => assert_eq!(state, "canceled"),
                        "archive" => assert!(archived.is_some()),
                        "restore" => assert!(archived.is_none()),
                        _ => assert!(deleted.is_some()),
                    }
                    let actor: String = sqlx::query_scalar(
                        "SELECT actor_id FROM events WHERE record_id=? AND kind=? ORDER BY seq DESC LIMIT 1",
                    )
                    .bind(id)
                    .bind(match action {
                        "archive" => "task.archived",
                        "restore" => "task.restored",
                        "cancel" => "task.canceled",
                        _ => "task.deleted",
                    })
                    .fetch_one(&f.state.pool)
                    .await
                    .unwrap();
                    assert_eq!(actor, caller.principal, "{action} {origin}");
                } else {
                    assert_eq!(status, StatusCode::FORBIDDEN, "{action} {origin}: {v}");
                    assert_eq!(v["error"]["details"]["gate"], format!("task_{action}"));
                    assert_eq!(v["error"]["details"]["required_actor"], "human");
                    assert_eq!(
                        v["error"]["message"],
                        "This project has not delegated this task lifecycle action to agents."
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn agent_cancel_of_a_human_task_still_follows_agent_rule_editing() {
    let f = Fixture::new().await;
    let p = f.project("lifecycle-delegation").await;
    let (path, revision) = ready_for(&f, &p, "cancel", "human").await;
    let (status, _) = lifecycle(&f, &f.a, "cancel", (&path, revision), "refused").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let change = json!({"expected_revision":1,"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"Read all evidence","agent_rule_editing":true,"automatic_integration":true});
    let (status, v) = f
        .call(
            &f.admin,
            "PATCH",
            &format!("/api/v1/projects/{p}/policy"),
            "delegate",
            change,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = lifecycle(&f, &f.a, "cancel", (&path, revision), "allowed").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    for action in ["archive", "restore", "delete"] {
        let (path, revision) = ready_for(&f, &p, action, "human").await;
        let (status, v) = lifecycle(&f, &f.a, action, (&path, revision), action).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{action}: {v}");
    }
}

#[tokio::test]
async fn agent_lifecycle_actions_keep_every_guard() {
    let f = Fixture::new().await;
    let p = f.project("lifecycle-guards").await;
    let code = |v: &Value| v["error"]["code"].as_str().unwrap_or_default().to_owned();
    for origin in ["agent", "service"] {
        // A stale revision.
        let (path, _) = ready_for(&f, &p, "cancel", origin).await;
        let (status, v) = lifecycle(&f, &f.a, "cancel", (&path, 9), "stale").await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(code(&v), "task_revision_changed");
        // An archived task must be restored first.
        let (path, revision) = ready_for(&f, &p, "restore", origin).await;
        for action in ["cancel", "archive", "delete"] {
            let (status, v) = lifecycle(&f, &f.a, action, (&path, revision), action).await;
            assert_eq!(status, StatusCode::CONFLICT, "{v}");
            assert_eq!(code(&v), "task_archived");
        }
        // A task not in a state the action permits.
        let (path, revision) = ready_for(&f, &p, "cancel", origin).await;
        let (status, v) = lifecycle(&f, &f.a, "restore", (&path, revision), "restore").await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(code(&v), "task_lifecycle_invalid");
        let (status, v) = lifecycle(&f, &f.a, "delete", (&path, revision), "delete").await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        // A live attempt.
        let (path, task) = task_with_origin(&f, &p, "Claimed", origin).await;
        f.ack(&f.b, &p).await;
        let (status, v) = f
            .claim(&f.b, &p, &task, &format!("claim-{origin}"), "work")
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        for action in ["cancel", "archive"] {
            let (status, v) = lifecycle(&f, &f.a, action, (&path, 1), action).await;
            assert_eq!(status, StatusCode::CONFLICT, "{v}");
            assert_eq!(code(&v), "task_attempt_protected");
        }
        // Review or integration work.
        let (path, task) = task_with_origin(&f, &p, "In review", origin).await;
        let id = task["id"].as_str().unwrap();
        let mut conn = f.state.pool.acquire().await.unwrap();
        sqlx::query("PRAGMA foreign_keys=OFF")
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query("INSERT INTO workflow_activities(id,project_id,subject_task_id,submission_id,activity_task_id,kind,state,created_at) VALUES(?,?,?,?,?,'agent_review','queued',1)")
            .bind(Uuid::new_v4().to_string()).bind(&p).bind(id).bind(Uuid::new_v4().to_string()).bind(Uuid::new_v4().to_string())
            .execute(&mut *conn).await.unwrap();
        sqlx::query("PRAGMA foreign_keys=ON")
            .execute(&mut *conn)
            .await
            .unwrap();
        drop(conn);
        for action in ["cancel", "archive"] {
            let (status, v) = lifecycle(&f, &f.a, action, (&path, 1), action).await;
            assert_eq!(status, StatusCode::CONFLICT, "{v}");
            assert_eq!(code(&v), "task_workflow_protected");
        }
        // A task other tasks depend on keeps its history: archive instead.
        let (path, prerequisite) = task_with_origin(&f, &p, "Prerequisite", origin).await;
        let dependent = f
            .task(
                &p,
                "Dependent",
                vec![prerequisite["id"].as_str().unwrap().into()],
            )
            .await;
        assert!(dependent["id"].is_string());
        sqlx::query("UPDATE tasks SET lifecycle='canceled' WHERE id=?")
            .bind(prerequisite["id"].as_str().unwrap())
            .execute(&f.state.pool)
            .await
            .unwrap();
        let (status, v) = lifecycle(&f, &f.a, "delete", (&path, 1), "history").await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(code(&v), "task_history_protected");
        let (status, v) = lifecycle(&f, &f.a, "archive", (&path, 1), "archive-history").await;
        assert_eq!(status, StatusCode::OK, "{v}");
    }
}

#[tokio::test]
async fn the_stored_origin_decides_not_the_caller() {
    let f = Fixture::new().await;
    let p = f.project("lifecycle-origin").await;
    // An agent-session body cannot claim another origin for a human task.
    let (path, revision) = ready_for(&f, &p, "archive", "human").await;
    let body = json!({"expected_revision":revision,"reason":"Cleaning up.","origin":"agent"});
    let (status, v) = f
        .call(&f.a, "POST", &format!("{path}/archive"), "spoof", body)
        .await;
    assert_ne!(status, StatusCode::OK, "{v}");
    let stored: String = sqlx::query_scalar("SELECT origin FROM tasks WHERE id=?")
        .bind(path.rsplit('/').next().unwrap())
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(stored, "human");
}
#[derive(Clone)]
struct Caller {
    token: String,
    session: String,
    proof: String,
    principal: String,
    credential: String,
    human: bool,
}
struct Fixture {
    state: AppState,
    app: Router,
    clock: Arc<TestClock>,
    _dir: tempfile::TempDir,
    admin: Caller,
    a: Caller,
    b: Caller,
}
impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::open(Config {
            database_path: dir.path().join("test.sqlite3"),
            public_origin: "http://127.0.0.1:8080".into(),
            allow_insecure_loopback: true,
            ..Config::default()
        })
        .await
        .unwrap();
        let clock = Arc::new(TestClock(AtomicI64::new(1_800_000_000_000)));
        state.clock = clock.clone();
        let admin = seed(&state, true, "admin").await;
        let a = seed(&state, false, "agent-a").await;
        let b = seed(&state, false, "agent-b").await;
        Self {
            app: router(state.clone()),
            state,
            clock,
            _dir: dir,
            admin,
            a,
            b,
        }
    }
    async fn call(
        &self,
        c: &Caller,
        method: &str,
        path: &str,
        key: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        call(self.app.clone(), c, method, path, key, body).await
    }
    async fn project(&self, name: &str) -> String {
        let (status,v)=self.call(&self.admin,"POST","/api/v1/projects",&Uuid::new_v4().to_string(),json!({"name":name,"repository_url":"https://example.com/test/repo.git","target_branch":"main"})).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v["data"]["id"].as_str().unwrap().into()
    }
    async fn task(&self, p: &str, title: &str, deps: Vec<String>) -> Value {
        let (status,v)=self.call(&self.a,"POST",&format!("/api/v1/projects/{p}/tasks"),&Uuid::new_v4().to_string(),json!({"title":title,"description":"Test task","acceptance_criteria":["Required behavior verified"],"kind":"code","depends_on":deps})).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        v["data"].clone()
    }
    async fn ack(&self, c: &Caller, p: &str) {
        let (status,v)=self.call(c,"POST",&format!("/api/v1/sessions/{}/instruction-acknowledgments",c.session),&Uuid::new_v4().to_string(),json!({"project_id":p,"policy_revision":1,"instruction_version":coordinator_core::INSTRUCTION_VERSION,"sections":[coordinator_core::REQUIRED_SECTION]})).await;
        assert_eq!(status, StatusCode::OK, "{v}");
    }
    async fn claim(
        &self,
        c: &Caller,
        p: &str,
        t: &Value,
        key: &str,
        mode: &str,
    ) -> (StatusCode, Value) {
        self.call(c,"POST",&format!("/api/v1/projects/{p}/claims"),key,json!({"task_id":t["id"],"expected_task_revision":t["revision"],"mode":mode,"policy_revision":1,"instruction_version":coordinator_core::INSTRUCTION_VERSION})).await
    }
}
async fn seed(state: &AppState, human: bool, name: &str) -> Caller {
    let c = Caller {
        token: secret(),
        session: Uuid::new_v4().to_string(),
        proof: secret(),
        principal: Uuid::new_v4().to_string(),
        credential: Uuid::new_v4().to_string(),
        human,
    };
    sqlx::query(
        "INSERT INTO principals(id,name,kind,role,password_hash,created_at) VALUES(?,?,?,?,?,?)",
    )
    .bind(&c.principal)
    .bind(name)
    .bind(if human { "human" } else { "agent" })
    .bind(if human { "admin" } else { "agent" })
    .bind(if human {
        Some("unused-test-password-hash")
    } else {
        None
    })
    .bind(state.now())
    .execute(&state.pool)
    .await
    .unwrap();
    if human {
        sqlx::query(
            "INSERT INTO browser_sessions(id,principal_id,token_hash,expires_at) VALUES(?,?,?,?)",
        )
        .bind(&c.session)
        .bind(&c.principal)
        .bind(digest(&c.token))
        .bind(state.now() + 86_400_000)
        .execute(&state.pool)
        .await
        .unwrap();
    } else {
        sqlx::query(
            "INSERT INTO credentials(id,principal_id,token_hash,created_at) VALUES(?,?,?,?)",
        )
        .bind(&c.credential)
        .bind(&c.principal)
        .bind(digest(&c.token))
        .bind(state.now())
        .execute(&state.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO agent_sessions(id,principal_id,credential_id,workstation_id,proof_hash,created_at,capabilities,harness) VALUES(?,?,?,?,?,?,'[]','test')")
            .bind(&c.session).bind(&c.principal).bind(&c.credential).bind(name).bind(digest(&c.proof)).bind(state.now()).execute(&state.pool).await.unwrap();
    }
    c
}

#[tokio::test]
async fn preconditions_report_service_gates_and_state_wait_detects_task_changes() {
    let f = Fixture::new().await;
    let p = f.project("preconditions and state wait").await;
    let prerequisite = f.task(&p, "Prerequisite", vec![]).await;
    let dependent = f
        .task(
            &p,
            "Dependent",
            vec![prerequisite["id"].as_str().unwrap().to_owned()],
        )
        .await;
    let dependent_id = dependent["id"].as_str().unwrap();
    let path = format!("/api/v1/projects/{p}/preconditions/{dependent_id}");
    let (status, inspected) = f.call(&f.a, "GET", &path, "", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{inspected}");
    assert_eq!(inspected["data"]["eligible_to_claim"], false);
    assert!(
        inspected["data"]["unmet_preconditions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|blocker| blocker["code"] == "dependencies_incomplete")
    );
    let (status, task_detail) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/{dependent_id}"),
            "",
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{task_detail}");
    assert_eq!(
        task_detail["data"]["state_token"],
        inspected["data"]["state_token"]
    );
    assert!(
        task_detail["data"]["preconditions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|blocker| blocker["code"] == "dependencies_incomplete")
    );
    let token = inspected["data"]["state_token"]
        .as_str()
        .unwrap()
        .to_owned();

    let app = f.app.clone();
    let caller = f.a.clone();
    let wait_path = format!(
        "/api/v1/projects/{p}/state-wait?target_kind=task&target_id={}&after_state_token={token}&timeout_seconds=3",
        dependent_id
    );
    let wait =
        tokio::spawn(async move { call(app, &caller, "GET", &wait_path, "", json!({})).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    sqlx::query("UPDATE tasks SET blocked_reason='Task is intentionally held.' WHERE id=?")
        .bind(dependent["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();
    let (status, changed) = wait.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["data"]["changed"], true);
    assert_eq!(
        changed["data"]["state"]["blocked_reason"],
        "Task is intentionally held."
    );

    let (status, before_ack) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/preconditions/{dependent_id}"),
            "",
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{before_ack}");
    let before_token = before_ack["data"]["state_token"].as_str().unwrap();
    let before_status = before_ack["data"]["work_status"].clone();
    f.ack(&f.a, &p).await;
    let (status, after_ack) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/state-wait?target_kind=task&target_id={dependent_id}&after_state_token={before_token}&timeout_seconds=3"),
            "",
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{after_ack}");
    assert_eq!(after_ack["data"]["changed"], true);
    assert_eq!(after_ack["data"]["state"]["work_status"], before_status);
    assert_ne!(after_ack["data"]["state_token"], before_token);

    let (status, bad_timeout) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/state-wait?target_kind=task&target_id={dependent_id}&after_state_token={token}&timeout_seconds=31"),
            "",
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{bad_timeout}");
}
async fn call(
    app: Router,
    c: &Caller,
    method: &str,
    path: &str,
    key: &str,
    body: Value,
) -> (StatusCode, Value) {
    let mut req = Request::builder()
        .method(method)
        .uri(path)
        .header("Content-Type", "application/json")
        .header("Idempotency-Key", key);
    if c.human {
        req = req
            .header("Cookie", format!("coordinator_local={}", c.token))
            .header("Origin", "http://127.0.0.1:8080")
            .header(
                "X-CSRF-Token",
                digest(&format!("coordinator-browser-csrf-v1:{}", c.token)),
            );
    } else {
        req = req
            .header("Authorization", format!("Bearer {}", c.token))
            .header("X-Coordinator-Session", &c.session)
            .header("X-Coordinator-Session-Proof", &c.proof);
    }
    let res = app
        .oneshot(req.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = res.status();
    let bytes = res.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| panic!("non-JSON response status {status}")),
    )
}
fn attempt(v: &Value) -> (String, i64) {
    (
        v["data"]["claim"]["attempt"]["id"].as_str().unwrap().into(),
        v["data"]["claim"]["attempt"]["generation"]
            .as_i64()
            .unwrap(),
    )
}

#[tokio::test]
async fn competing_claims_have_exactly_one_owner_and_one_generation() {
    let f = Fixture::new().await;
    let p = f.project("race").await;
    let t = f.task(&p, "one task", vec![]).await;
    f.ack(&f.a, &p).await;
    f.ack(&f.b, &p).await;
    let barrier = Arc::new(tokio::sync::Barrier::new(20));
    let mut workers = Vec::new();
    for i in 0..20 {
        let app = f.app.clone();
        let c = if i % 2 == 0 { f.a.clone() } else { f.b.clone() };
        let gate = barrier.clone();
        let path = format!("/api/v1/projects/{p}/claims");
        let body = json!({"task_id":t["id"],"expected_task_revision":1,"policy_revision":1,"instruction_version":coordinator_core::INSTRUCTION_VERSION});
        workers.push(tokio::spawn(async move {
            gate.wait().await;
            call(app, &c, "POST", &path, &format!("race-{i}"), body)
                .await
                .0
        }));
    }
    let mut successes = 0;
    for worker in workers {
        match worker.await.unwrap() {
            StatusCode::OK => successes += 1,
            StatusCode::CONFLICT => (),
            s => panic!("unexpected status {s}"),
        }
    }
    assert_eq!(successes, 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM attempts")
            .fetch_one(&f.state.pool)
            .await
            .unwrap(),
        1
    );
}
#[tokio::test]
async fn lost_claim_response_replays_original_and_never_revives_expired_authority() {
    let f = Fixture::new().await;
    let p = f.project("retry").await;
    let t = f.task(&p, "task", vec![]).await;
    f.ack(&f.a, &p).await;
    let (status, v) = f.claim(&f.a, &p, &t, "same-key", "work").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let original = attempt(&v);
    let (_, replay) = f.claim(&f.a, &p, &t, "same-key", "work").await;
    assert_eq!(attempt(&replay), original);
    assert_eq!(replay["data"]["current_authority"]["valid"], true);
    f.clock.0.fetch_add(600_000, Ordering::SeqCst);
    let (_, old) = f.claim(&f.a, &p, &t, "same-key", "work").await;
    assert_eq!(old["data"]["current_authority"]["valid"], false);
    let (status, _) = f
        .call(
            &f.a,
            "POST",
            &format!("/api/v1/projects/{p}/attempts/{}/renew", original.0),
            "late-renew",
            json!({"generation":original.1}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
}
#[tokio::test]
async fn replayed_renewal_does_not_restart_the_lease_countdown() {
    let f = Fixture::new().await;
    let p = f.project("renew-replay").await;
    let t = f.task(&p, "task", vec![]).await;
    f.ack(&f.a, &p).await;
    let (_, v) = f.claim(&f.a, &p, &t, "claim", "work").await;
    let (id, g) = attempt(&v);
    let path = format!("/api/v1/projects/{p}/attempts/{id}/renew");
    let (status, first) = f
        .call(&f.a, "POST", &path, "renew", json!({"generation":g}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(first["data"]["lease_remaining_ms"], 600_000);
    f.clock.0.fetch_add(590_000, Ordering::SeqCst);
    let (_, replay) = f
        .call(&f.a, "POST", &path, "renew", json!({"generation":g}))
        .await;
    assert_eq!(
        replay["data"]["attempt"]["expires_at"],
        first["data"]["attempt"]["expires_at"]
    );
    assert_eq!(replay["data"]["lease_remaining_ms"], 10_000);
    f.clock.0.fetch_add(10_000, Ordering::SeqCst);
    assert_eq!(
        f.call(&f.a, "POST", &path, "renew", json!({"generation":g}))
            .await
            .0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn ownership_and_receipts_survive_a_service_restart() {
    let f = Fixture::new().await;
    let p = f.project("restart").await;
    let t = f.task(&p, "task", vec![]).await;
    f.ack(&f.a, &p).await;
    let (_, first) = f.claim(&f.a, &p, &t, "persisted-claim", "work").await;
    f.state.pool.close().await;
    let mut reopened = AppState::open(f.state.config.clone()).await.unwrap();
    reopened.clock = f.clock.clone();
    let (status, replay) = call(router(reopened), &f.a, "POST", &format!("/api/v1/projects/{p}/claims"), "persisted-claim", json!({"task_id":t["id"],"expected_task_revision":1,"policy_revision":1,"instruction_version":coordinator_core::INSTRUCTION_VERSION})).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(attempt(&first), attempt(&replay));
    assert_eq!(replay["data"]["current_authority"]["valid"], true);
}

#[tokio::test]
async fn stale_owned_mutations_do_not_replay_as_current_success() {
    let f = Fixture::new().await;
    let p = f.project("stale-replay").await;
    let t = f.task(&p, "task", vec![]).await;
    f.ack(&f.a, &p).await;
    let (_, v) = f.claim(&f.a, &p, &t, "claim", "work").await;
    let (id, g) = attempt(&v);
    let checkpoint = json!({"generation":g,"summary":"Saved work"});
    let checkout = json!({"generation":g,"workstation_id":"agent-a","identity":"repo/worktree-1","path":"/tmp/worktree-1","branch":"task-1","base_revision":"abc123","clean":true});
    for (op, body) in [("checkpoints", &checkpoint), ("checkout", &checkout)] {
        let (status, v) = f
            .call(
                &f.a,
                "POST",
                &format!("/api/v1/projects/{p}/attempts/{id}/{op}"),
                op,
                body.clone(),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
    }
    f.clock.0.fetch_add(600_000, Ordering::SeqCst);
    for (op, body) in [("checkpoints", checkpoint), ("checkout", checkout)] {
        assert_eq!(
            f.call(
                &f.a,
                "POST",
                &format!("/api/v1/projects/{p}/attempts/{id}/{op}"),
                op,
                body
            )
            .await
            .0,
            StatusCode::CONFLICT
        );
    }
}

#[tokio::test]
async fn recovery_fences_old_owner_and_requires_inspection_before_requeue() {
    let f = Fixture::new().await;
    let p = f.project("recover").await;
    let t = f.task(&p, "task", vec![]).await;
    f.ack(&f.a, &p).await;
    f.ack(&f.b, &p).await;
    let (_, v) = f.claim(&f.a, &p, &t, "initial", "work").await;
    let (old, generation) = attempt(&v);
    f.clock.0.fetch_add(600_000, Ordering::SeqCst);
    assert_eq!(
        f.claim(&f.b, &p, &t, "wrong-mode", "work").await.0,
        StatusCode::CONFLICT
    );
    let (status, v) = f.claim(&f.b, &p, &t, "takeover", "recovery").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (new, new_generation) = attempt(&v);
    assert_eq!(new_generation, generation + 1);
    assert_eq!(
        f.call(
            &f.a,
            "POST",
            &format!("/api/v1/projects/{p}/attempts/{old}/checkpoints"),
            "old-write",
            json!({"generation":generation,"summary":"late update"})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        f.call(
            &f.b,
            "POST",
            &format!("/api/v1/projects/{p}/attempts/{new}/release"),
            "unresolved",
            json!({"generation":new_generation,"summary":"skip inspection"})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
    let (status,v)=f.call(&f.b,"POST",&format!("/api/v1/projects/{p}/attempts/{new}/recovery-resolution"),"inspect",json!({"generation":new_generation,"disposition":"resume","summary":"Checked saved branch and producer; no running jobs.","saved_work_checked":true,"running_jobs_checked":true})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(
        f.call(
            &f.b,
            "POST",
            &format!("/api/v1/projects/{p}/attempts/{new}/release"),
            "release",
            json!({"generation":new_generation,"summary":"Saved inspected work for next attempt."})
        )
        .await
        .0,
        StatusCode::OK
    );
}
#[tokio::test]
async fn renewal_waiting_for_writer_lock_samples_time_after_lock() {
    let f = Fixture::new().await;
    let p = f.project("lock").await;
    let t = f.task(&p, "task", vec![]).await;
    f.ack(&f.a, &p).await;
    let (_, v) = f.claim(&f.a, &p, &t, "claim", "work").await;
    let (id, g) = attempt(&v);
    let held = f.state.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let app = f.app.clone();
    let c = f.a.clone();
    let path = format!("/api/v1/projects/{p}/attempts/{id}/renew");
    let started = tokio::sync::oneshot::channel();
    let tx = started.0;
    let rx = started.1;
    let renewal = tokio::spawn(async move {
        tx.send(()).unwrap();
        call(
            app,
            &c,
            "POST",
            &path,
            "waiting-renew",
            json!({"generation":g}),
        )
        .await
    });
    rx.await.unwrap();
    tokio::task::yield_now().await;
    f.clock.0.fetch_add(600_000, Ordering::SeqCst);
    held.commit().await.unwrap();
    let (status, v) = renewal.await.unwrap();
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
}
#[tokio::test]
async fn sessions_cannot_borrow_one_anothers_attempts_even_with_same_agent_token() {
    let f = Fixture::new().await;
    let p = f.project("isolation").await;
    let t = f.task(&p, "task", vec![]).await;
    f.ack(&f.a, &p).await;
    let (_, v) = f.claim(&f.a, &p, &t, "claim", "work").await;
    let (id, g) = attempt(&v);
    let mut second = f.a.clone();
    second.session = Uuid::new_v4().to_string();
    second.proof = secret();
    sqlx::query("INSERT INTO agent_sessions(id,principal_id,credential_id,workstation_id,proof_hash,created_at,capabilities,harness) VALUES(?,?,?,'agent-a',?,?,'[]','second')")
        .bind(&second.session).bind(&second.principal).bind(&second.credential).bind(digest(&second.proof)).bind(f.state.now()).execute(&f.state.pool).await.unwrap();
    assert_eq!(
        f.call(
            &second,
            "POST",
            &format!("/api/v1/projects/{p}/attempts/{id}/renew"),
            "other-session",
            json!({"generation":g})
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    second.session = f.a.session.clone();
    assert_eq!(
        f.call(&second, "GET", "/api/v1/projects", "none", json!({}))
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
}
#[tokio::test]
async fn dependency_cycles_rollback_edits_and_blocked_tasks_are_not_claimed() {
    let f = Fixture::new().await;
    let p = f.project("deps").await;
    let t1 = f.task(&p, "first", vec![]).await;
    let t2 = f
        .task(&p, "second", vec![t1["id"].as_str().unwrap().into()])
        .await;
    f.ack(&f.a, &p).await;
    assert_eq!(t2["work_status"], "blocked");
    assert_eq!(
        f.claim(&f.a, &p, &t2, "blocked", "work").await.0,
        StatusCode::CONFLICT
    );
    let edit = json!({"expected_revision":1,"title":"changed","description":"","acceptance_criteria":["done"],"priority":2,"depends_on":[t2["id"]],"planned":false});
    let (status, _) = f
        .call(
            &f.admin,
            "PATCH",
            &format!("/api/v1/projects/{p}/tasks/{}", t1["id"].as_str().unwrap()),
            "cycle",
            edit,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, v) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/{}", t1["id"].as_str().unwrap()),
            "read",
            json!({}),
        )
        .await;
    assert_eq!(v["data"]["revision"], 1);
    assert_eq!(v["data"]["title"], "first");
}
#[tokio::test]
async fn task_detail_lists_prerequisites_and_dependents_for_a_chain() {
    let f = Fixture::new().await;
    let p = f.project("chain").await;
    let a = f.task(&p, "task a", vec![]).await;
    let b = f
        .task(&p, "task b", vec![a["id"].as_str().unwrap().into()])
        .await;
    let c = f
        .task(&p, "task c", vec![b["id"].as_str().unwrap().into()])
        .await;
    let detail = |t: &Value| format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap());
    let (status, v) = f.call(&f.a, "GET", &detail(&a), "a", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["depends_on"], json!([]));
    assert_eq!(v["data"]["prerequisites"], json!([]));
    assert_eq!(
        v["data"]["dependents"],
        json!([{"id":b["id"],"title":"task b","work_status":"blocked","lifecycle":"open"}])
    );
    assert_eq!(v["data"]["dependents_truncated"], false);
    let (_, v) = f.call(&f.a, "GET", &detail(&b), "b", json!({})).await;
    assert_eq!(v["data"]["depends_on"], json!([a["id"]]));
    assert_eq!(
        v["data"]["prerequisites"],
        json!([{"id":a["id"],"title":"task a","work_status":"ready","lifecycle":"open"}])
    );
    assert_eq!(
        v["data"]["dependents"],
        json!([{"id":c["id"],"title":"task c","work_status":"blocked","lifecycle":"open"}])
    );
    let (_, v) = f.call(&f.a, "GET", &detail(&c), "c", json!({})).await;
    assert_eq!(v["data"]["depends_on"], json!([b["id"]]));
    assert_eq!(
        v["data"]["prerequisites"],
        json!([{"id":b["id"],"title":"task b","work_status":"blocked","lifecycle":"open"}])
    );
    assert_eq!(v["data"]["dependents"], json!([]));
    assert_eq!(v["data"]["dependents_truncated"], false);
}
#[tokio::test]
async fn task_detail_caps_dependents_and_flags_truncation() {
    let f = Fixture::new().await;
    let p = f.project("fanout").await;
    let root = f.task(&p, "root", vec![]).await;
    let root_id = root["id"].as_str().unwrap();
    // The human-operated admin creates the tasks, so the agent admission budget does not apply.
    for index in 0..51 {
        let (status, v) = f
            .call(
                &f.admin,
                "POST",
                &format!("/api/v1/projects/{p}/tasks"),
                &Uuid::new_v4().to_string(),
                json!({"title":format!("dependent {index:02}"),"description":"Test task","acceptance_criteria":["Required behavior verified"],"kind":"code","depends_on":[root_id]}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{v}");
    }
    let (status, v) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/{root_id}"),
            "root",
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let dependents = v["data"]["dependents"].as_array().unwrap();
    assert_eq!(dependents.len(), 50);
    assert_eq!(v["data"]["dependents_truncated"], true);
    assert!(dependents.iter().all(|d| d["work_status"] == "blocked"));
    let mut ids: Vec<&str> = dependents
        .iter()
        .map(|d| d["id"].as_str().unwrap())
        .collect();
    let sorted = ids.clone();
    ids.sort();
    assert_eq!(ids, sorted, "dependents are ordered by task id");
}
#[tokio::test]
async fn all_project_access_does_not_allow_cross_project_relationships() {
    let f = Fixture::new().await;
    let p = f.project("one").await;
    let q = f.project("two").await;
    let t = f.task(&p, "a", vec![]).await;
    let (status, v) = f
        .call(&f.b, "GET", "/api/v1/projects", "read", json!({}))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(v["data"]["items"].as_array().unwrap().len(), 2);
    assert_eq!(
        f.call(
            &f.b,
            "POST",
            &format!("/api/v1/projects/{q}/tasks"),
            "cross",
            json!({"title":"bad","acceptance_criteria":["done"],"depends_on":[t["id"]]})
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM tasks WHERE project_id=?")
            .bind(q)
            .fetch_one(&f.state.pool)
            .await
            .unwrap(),
        0
    );
}
#[tokio::test]
async fn revocation_invalidates_replays_and_makes_ownership_recoverable() {
    let f = Fixture::new().await;
    let p = f.project("revoked").await;
    let t = f.task(&p, "task", vec![]).await;
    f.ack(&f.a, &p).await;
    f.ack(&f.b, &p).await;
    assert_eq!(
        f.claim(&f.a, &p, &t, "original", "work").await.0,
        StatusCode::OK
    );
    assert_eq!(
        f.call(
            &f.admin,
            "POST",
            &format!("/api/v1/admin/credentials/{}/revoke", f.a.credential),
            "revoke",
            json!({})
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        f.claim(&f.a, &p, &t, "original", "work").await.0,
        StatusCode::UNAUTHORIZED
    );
    let (status, v) = f.claim(&f.b, &p, &t, "recover", "recovery").await;
    assert_eq!(status, StatusCode::OK, "{v}");
}
#[tokio::test]
async fn checkpoints_preserve_deadline_and_release_does_not_complete_code() {
    let f = Fixture::new().await;
    let p = f.project("progress").await;
    let t = f.task(&p, "task", vec![]).await;
    f.ack(&f.a, &p).await;
    let (_, v) = f.claim(&f.a, &p, &t, "claim", "work").await;
    let (id, g) = attempt(&v);
    let expires = v["data"]["claim"]["attempt"]["expires_at"].clone();
    f.clock.0.fetch_add(120_000, Ordering::SeqCst);
    assert_eq!(f.call(&f.a,"POST",&format!("/api/v1/projects/{p}/attempts/{id}/checkpoints"),"progress",json!({"generation":g,"summary":"Tests are running","current_action":"Observe existing test process"})).await.0,StatusCode::OK);
    let (_, status) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/attempts/{id}"),
            "read",
            json!({}),
        )
        .await;
    assert_eq!(status["data"]["attempt"]["expires_at"], expires);
    let (_, result) = f
        .call(
            &f.a,
            "POST",
            &format!("/api/v1/projects/{p}/attempts/{id}/release"),
            "release",
            json!({"generation":g,"summary":"Paused with a checkpoint"}),
        )
        .await;
    assert_eq!(result["data"]["task"]["lifecycle"], "open");
}
#[tokio::test]
async fn task_list_reports_last_progress_across_attempts_or_null() {
    let f = Fixture::new().await;
    let p = f.project("last-progress").await;
    let quiet = f.task(&p, "quiet", vec![]).await;
    let busy = f.task(&p, "busy", vec![]).await;
    f.ack(&f.a, &p).await;
    let listed = |items: &Value, task: &Value| {
        items["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["id"] == task["id"])
            .unwrap()
            .clone()
    };
    let list_path = format!("/api/v1/projects/{p}/tasks");
    let (_, before) = f
        .call(&f.a, "GET", &list_path, "list-before", json!({}))
        .await;
    assert!(listed(&before, &busy)["last_progress_at"].is_null());
    let (_, v) = f.claim(&f.a, &p, &busy, "claim-1", "work").await;
    let (id, g) = attempt(&v);
    let checkpoint = format!("/api/v1/projects/{p}/attempts/{id}/checkpoints");
    f.clock.0.fetch_add(60_000, Ordering::SeqCst);
    assert_eq!(
        f.call(
            &f.a,
            "POST",
            &checkpoint,
            "cp-1",
            json!({"generation":g,"summary":"First"})
        )
        .await
        .0,
        StatusCode::OK
    );
    f.clock.0.fetch_add(60_000, Ordering::SeqCst);
    let newest = f.clock.0.load(Ordering::SeqCst);
    assert_eq!(
        f.call(
            &f.a,
            "POST",
            &checkpoint,
            "cp-2",
            json!({"generation":g,"summary":"Second"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, released) = f
        .call(
            &f.a,
            "POST",
            &format!("/api/v1/projects/{p}/attempts/{id}/release"),
            "release-1",
            json!({"generation":g,"summary":"Paused"}),
        )
        .await;
    assert_eq!(released["data"]["task"]["lifecycle"], "open");
    let (_, after) = f
        .call(&f.a, "GET", &list_path, "list-after", json!({}))
        .await;
    let expected = chrono::DateTime::from_timestamp_millis(newest)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
    assert_eq!(listed(&after, &busy)["last_progress_at"], expected);
    assert!(listed(&after, &quiet)["last_progress_at"].is_null());
    // A later attempt with no checkpoint of its own keeps the earlier progress time.
    let (_, current) = f
        .call(
            &f.a,
            "GET",
            &format!(
                "/api/v1/projects/{p}/tasks/{}",
                busy["id"].as_str().unwrap()
            ),
            "show",
            json!({}),
        )
        .await;
    let (status, v) = f.claim(&f.a, &p, &current["data"], "claim-2", "work").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, again) = f
        .call(&f.a, "GET", &list_path, "list-again", json!({}))
        .await;
    assert_eq!(listed(&again, &busy)["last_progress_at"], expected);
}
#[tokio::test]
async fn claims_require_current_instructions_and_policy_delegation_is_separate() {
    let f = Fixture::new().await;
    let p = f.project("policy").await;
    let t = f.task(&p, "task", vec![]).await;
    assert_eq!(
        f.claim(&f.a, &p, &t, "unread", "work").await.0,
        StatusCode::CONFLICT
    );
    let change = json!({"expected_revision":1,"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"Read all evidence","agent_rule_editing":true,"automatic_integration":true});
    assert_eq!(
        f.call(
            &f.a,
            "PATCH",
            &format!("/api/v1/projects/{p}/policy"),
            "self-grant",
            change.clone()
        )
        .await
        .0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        f.call(
            &f.admin,
            "PATCH",
            &format!("/api/v1/projects/{p}/policy"),
            "delegate",
            change.clone()
        )
        .await
        .0,
        StatusCode::OK
    );
    let mut allowed = change;
    allowed["expected_revision"] = json!(2);
    allowed["rules"] = json!("Use exact commit evidence");
    assert_eq!(
        f.call(
            &f.a,
            "PATCH",
            &format!("/api/v1/projects/{p}/policy"),
            "rules",
            allowed
        )
        .await
        .0,
        StatusCode::OK
    );
}
#[tokio::test]
async fn reusing_mutation_key_with_changed_input_is_a_conflict() {
    let f = Fixture::new().await;
    let p = f.project("idempotency").await;
    let path = format!("/api/v1/projects/{p}/tasks");
    let body = json!({"title":"original","acceptance_criteria":["done"]});
    assert_eq!(
        f.call(&f.a, "POST", &path, "same", body).await.0,
        StatusCode::OK
    );
    assert_eq!(
        f.call(
            &f.a,
            "POST",
            &path,
            "same",
            json!({"title":"different","acceptance_criteria":["done"]})
        )
        .await
        .0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn task_listing_can_exclude_done_tasks_before_pagination() {
    let f = Fixture::new().await;
    let p = f.project("queue pagination").await;
    let ready = f.task(&p, "unfinished", vec![]).await;
    let done = f.task(&p, "completed", vec![]).await;
    sqlx::query("UPDATE tasks SET lifecycle='done' WHERE id=?")
        .bind(done["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();

    let (_, all_tasks) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks?limit=1"),
            "",
            json!({}),
        )
        .await;
    let (_, queue_tasks) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks?limit=1&exclude_done=true"),
            "",
            json!({}),
        )
        .await;
    assert!(all_tasks["data"]["next_cursor"].is_string());
    assert_eq!(queue_tasks["data"]["items"].as_array().unwrap().len(), 1);
    assert_eq!(queue_tasks["data"]["items"][0]["id"], ready["id"]);
    assert!(queue_tasks["data"]["next_cursor"].is_null());
}

async fn list_pages(f: &Fixture, p: &str, route: &str, query: &str) -> Vec<Value> {
    let mut pages = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let mut path = format!("/api/v1/projects/{p}/{route}?{query}");
        if let Some(c) = &cursor {
            path.push_str(&format!("&cursor={c}"));
        }
        let (status, v) = f.call(&f.admin, "GET", &path, "", json!({})).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let next = v["data"]["next_cursor"].as_str().map(str::to_owned);
        pages.push(v["data"].clone());
        assert!(pages.len() < 100, "paging does not terminate");
        match next {
            Some(next) => cursor = Some(next),
            None => return pages,
        }
    }
}
fn page_ids(pages: &[Value]) -> Vec<String> {
    pages
        .iter()
        .flat_map(|page| page["items"].as_array().unwrap())
        .map(|task| task["id"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn task_listing_filters_combine_and_page_exactly() {
    let f = Fixture::new().await;
    let p = f.project("filtered listing").await;
    let mut ids = Vec::new();
    // (lifecycle, origin, kind)
    let shapes = [
        ("planned", "agent", "code"),
        ("planned", "agent", "general"),
        ("planned", "human", "code"),
        ("open", "agent", "code"),
        ("planned", "agent", "code"),
        ("done", "service", "general"),
    ];
    for (i, (lifecycle, origin, kind)) in shapes.iter().enumerate() {
        let id = f.task(&p, &format!("shape {i}"), vec![]).await["id"]
            .as_str()
            .unwrap()
            .to_owned();
        sqlx::query("UPDATE tasks SET lifecycle=?,origin=?,kind=? WHERE id=?")
            .bind(lifecycle)
            .bind(origin)
            .bind(kind)
            .bind(&id)
            .execute(&f.state.pool)
            .await
            .unwrap();
        ids.push(id);
    }
    let mut expected = vec![ids[0].clone(), ids[4].clone()];
    expected.sort();
    let pages = list_pages(&f, &p, "tasks", "lifecycle=planned&origin=agent&kind=code").await;
    assert_eq!(page_ids(&pages), expected);
    let pages = list_pages(
        &f,
        &p,
        "tasks",
        "lifecycle=planned&origin=agent&kind=code&limit=1",
    )
    .await;
    assert_eq!(page_ids(&pages), expected);
    assert_eq!(pages.len(), 2);
    assert!(pages[1]["next_cursor"].is_null());
    // Comma-separated values are alternatives.
    let pages = list_pages(&f, &p, "tasks", "lifecycle=open,done&limit=1").await;
    let mut both = vec![ids[3].clone(), ids[5].clone()];
    both.sort();
    assert_eq!(page_ids(&pages), both);
    // Nothing matches an impossible combination, with no error.
    let pages = list_pages(&f, &p, "tasks", "lifecycle=planned&work_status=ready").await;
    assert!(page_ids(&pages).is_empty());
    // Unfiltered listing still returns everything.
    assert_eq!(
        page_ids(&list_pages(&f, &p, "tasks", "limit=2").await).len(),
        6
    );
    for query in [
        "lifecycle=bogus",
        "lifecycle=planned,bogus",
        "lifecycle=",
        "origin=robot",
        "kind=docs",
        "work_status=sleeping",
    ] {
        for route in ["tasks", "tasks/archived"] {
            let (status, v) = f
                .call(
                    &f.admin,
                    "GET",
                    &format!("/api/v1/projects/{p}/{route}?{query}"),
                    "",
                    json!({}),
                )
                .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{route}?{query}: {v}");
        }
    }
    // The archived route takes the same filters: a canceled task is archived.
    let canceled = f.task(&p, "to cancel", vec![]).await["id"]
        .as_str()
        .unwrap()
        .to_owned();
    sqlx::query("UPDATE tasks SET lifecycle='canceled',archived_at=1 WHERE id=?")
        .bind(&canceled)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let pages = list_pages(&f, &p, "tasks/archived", "lifecycle=canceled").await;
    assert_eq!(page_ids(&pages), vec![canceled.clone()]);
    let pages = list_pages(&f, &p, "tasks/archived", "lifecycle=open").await;
    assert!(page_ids(&pages).is_empty());
    let pages = list_pages(&f, &p, "tasks", "lifecycle=canceled").await;
    assert!(page_ids(&pages).is_empty());
    let pages = list_pages(&f, &p, "tasks/archived", "work_status=canceled&kind=code").await;
    assert_eq!(page_ids(&pages), vec![canceled]);
}

#[tokio::test]
async fn sparse_work_status_filter_pages_to_the_complete_set() {
    let f = Fixture::new().await;
    let p = f.project("sparse status").await;
    // Ready tasks sit at the start, middle and end; 2,100 blocked open tasks and
    // 300 done tasks lie between them, more than one bounded scan apart.
    sqlx::query(
        "WITH RECURSIVE n(i) AS (SELECT 0 UNION ALL SELECT i+1 FROM n WHERE i<2399) INSERT INTO tasks(id,project_id,title,description,acceptance_json,kind,priority,lifecycle,blocked_reason,created_at,ready_since)
         SELECT CASE WHEN i=0 THEN 'a-ready' WHEN i=1200 THEN 'm-ready' WHEN i=2399 THEN 'z-ready'
                     ELSE 'b'||printf('%05d',i) END,
                ?,'t','d','[\"x\"]','general',2,
                CASE WHEN i%8=3 THEN 'done' ELSE 'open' END,
                CASE WHEN i IN (0,1200,2399) OR i%8=3 THEN NULL ELSE 'waiting' END,1,1 FROM n",
    )
    .bind(&p)
    .execute(&f.state.pool)
    .await
    .unwrap();
    let expected = vec![
        "a-ready".to_owned(),
        "m-ready".to_owned(),
        "z-ready".to_owned(),
    ];
    for limit in [1, 2, 5, 200] {
        let pages = list_pages(&f, &p, "tasks", &format!("work_status=ready&limit={limit}")).await;
        let found = page_ids(&pages);
        assert_eq!(found, expected, "limit {limit}");
        assert!(pages.last().unwrap()["next_cursor"].is_null());
        for page in &pages {
            assert!(page["items"].as_array().unwrap().len() <= limit);
        }
        if limit >= 2 {
            // A bounded scan ends short with a cursor, and can come back empty.
            assert!(pages.iter().any(|page| {
                page["next_cursor"].is_string() && page["items"].as_array().unwrap().len() < limit
            }));
        }
    }
    let pages = list_pages(&f, &p, "tasks", "work_status=ready&limit=5").await;
    assert!(pages.iter().any(|page| {
        page["next_cursor"].is_string() && page["items"].as_array().unwrap().is_empty()
    }));
    // blocked and done tasks are found too, each exactly once, in id order.
    let blocked: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM tasks WHERE project_id=? AND lifecycle='open' AND blocked_reason IS NOT NULL ORDER BY id",
    )
    .bind(&p)
    .fetch_all(&f.state.pool)
    .await
    .unwrap();
    let pages = list_pages(&f, &p, "tasks", "work_status=blocked&limit=200").await;
    assert_eq!(page_ids(&pages), blocked);
    let done: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM tasks WHERE project_id=? AND lifecycle='done' ORDER BY id",
    )
    .bind(&p)
    .fetch_all(&f.state.pool)
    .await
    .unwrap();
    let pages = list_pages(&f, &p, "tasks", "work_status=done&limit=200").await;
    assert_eq!(page_ids(&pages), done);
    // Status and column filters combine.
    let pages = list_pages(&f, &p, "tasks", "work_status=ready,done&kind=code").await;
    assert!(page_ids(&pages).is_empty());
}

#[tokio::test]
async fn acceptance_changes_after_work_require_a_human_or_explicit_delegation() {
    let f = Fixture::new().await;
    let p = f.project("protected acceptance").await;
    let t = f.task(&p, "outcome", vec![]).await;
    f.ack(&f.a, &p).await;
    let (status, claimed) = f.claim(&f.a, &p, &t, "claim-for-criteria", "work").await;
    assert_eq!(status, StatusCode::OK);
    let attempt = &claimed["data"]["claim"]["attempt"];
    let (status, _) = f
        .call(
            &f.a,
            "POST",
            &format!(
                "/api/v1/projects/{p}/attempts/{}/release",
                attempt["id"].as_str().unwrap()
            ),
            "release-for-review",
            json!({"generation":attempt["generation"],"summary":"Work needs revision."}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let path = format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap());
    let changed = json!({"expected_revision":1,"title":"outcome","description":"Test task",
        "acceptance_criteria":["A weaker criterion"],"priority":2,"depends_on":[],"planned":false});
    assert_eq!(
        f.call(&f.a, "PATCH", &path, "weaken-own-criteria", changed.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (_, unchanged) = f.call(&f.a, "GET", &path, "read-criteria", json!({})).await;
    assert_eq!(
        unchanged["data"]["acceptance_criteria"],
        t["acceptance_criteria"]
    );
    assert_eq!(
        f.call(&f.admin, "PATCH", &path, "human-revises-criteria", changed)
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn task_definition_grants_are_scoped_revocable_and_preserve_contributor_safety() {
    let f = Fixture::new().await;
    let p = f.project("definition grants").await;
    let t = f.task(&p, "editable by delegate", vec![]).await;
    let path = format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap());
    let edit = json!({"expected_revision":1,"title":"revised","description":"Test task","acceptance_criteria":["verified"],"priority":2,"depends_on":[],"planned":false});
    assert_eq!(
        f.call(&f.b, "PATCH", &path, "default-deny", edit.clone())
            .await
            .0,
        StatusCode::FORBIDDEN
    );

    let grants = format!("/api/v1/projects/{p}/task-definition-grants");
    let grant_body = json!({"target_kind":"principal","agent_principal_id":f.b.principal});
    let (status, grant) = f
        .call(&f.admin, "POST", &grants, "grant-b", grant_body.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{grant}");
    let (_, replay) = f
        .call(&f.admin, "POST", &grants, "grant-b", grant_body)
        .await;
    assert_eq!(replay["data"]["id"], grant["data"]["id"]);
    assert_eq!(
        f.call(&f.b, "PATCH", &path, "granted-edit", edit.clone())
            .await
            .0,
        StatusCode::OK
    );

    let revoke = format!("{}/{}", grants, grant["data"]["id"].as_str().unwrap());
    assert_eq!(
        f.call(
            &f.admin,
            "POST",
            &revoke,
            "revoke-b",
            json!({"expected_revision":1})
        )
        .await
        .0,
        StatusCode::OK
    );
    let other = f.task(&p, "denied after revoke", vec![]).await;
    let other_path = format!(
        "/api/v1/projects/{p}/tasks/{}",
        other["id"].as_str().unwrap()
    );
    assert_eq!(f.call(&f.b, "PATCH", &other_path, "revoked-deny", json!({"expected_revision":1,"title":"nope","description":"Test task","acceptance_criteria":["verified"],"priority":2,"depends_on":[],"planned":false})).await.0, StatusCode::FORBIDDEN);

    let (status, role_grant) = f
        .call(
            &f.admin,
            "POST",
            &grants,
            "grant-agent-role",
            json!({"target_kind":"role","agent_role":"agent"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{role_grant}");
    let role_task = f.task(&p, "editable by delegated role", vec![]).await;
    let role_path = format!(
        "/api/v1/projects/{p}/tasks/{}",
        role_task["id"].as_str().unwrap()
    );
    assert_eq!(
        f.call(
            &f.b,
            "PATCH",
            &role_path,
            "role-edit",
            json!({"expected_revision":1,"title":"role revised","description":"Test task","acceptance_criteria":["verified"],"priority":2,"depends_on":[],"planned":false}),
        )
        .await
        .0,
        StatusCode::OK
    );

    let isolated = f.project("definition grant isolation").await;
    let isolated_task = f.task(&isolated, "not delegated here", vec![]).await;
    assert_eq!(
        f.call(
            &f.b,
            "PATCH",
            &format!("/api/v1/projects/{isolated}/tasks/{}", isolated_task["id"]),
            "cross-project-deny",
            json!({"expected_revision":1,"title":"nope","description":"Test task","acceptance_criteria":["verified"],"priority":2,"depends_on":[],"planned":false}),
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );

    f.ack(&f.b, &p).await;
    let (status, claim) = f.claim(&f.b, &p, &other, "contributor-claim", "work").await;
    assert_eq!(status, StatusCode::OK);
    let (attempt_id, generation) = attempt(&claim);
    assert_eq!(
        f.call(
            &f.b,
            "POST",
            &format!("/api/v1/projects/{p}/attempts/{attempt_id}/release"),
            "contributor-release",
            json!({"generation":generation,"summary":"saved"})
        )
        .await
        .0,
        StatusCode::OK
    );
    let (_, renewed) = f
        .call(
            &f.admin,
            "POST",
            &grants,
            "renew-b",
            json!({"target_kind":"principal","agent_principal_id":f.b.principal}),
        )
        .await;
    assert_eq!(renewed["data"]["agent_principal_id"], f.b.principal);
    assert_eq!(f.call(&f.b, "PATCH", &other_path, "contributor-deny", json!({"expected_revision":1,"title":"nope","description":"changed","acceptance_criteria":["weaker"],"priority":2,"depends_on":[],"planned":false})).await.0, StatusCode::FORBIDDEN);
}

const RECORDED: &str = "0123456789abcdef0123456789abcdef01234567";

/// Agent A claims and checkpoints (with `revision`, if any); its lease then
/// expires and agent B takes a recovery claim. Returns the project, the old
/// generation, and B's recovery attempt and generation.
async fn expired_with_checkpoint(
    f: &Fixture,
    name: &str,
    revision: Option<&str>,
) -> (String, i64, String, i64) {
    let p = f.project(name).await;
    let t = f.task(&p, "task", vec![]).await;
    f.ack(&f.a, &p).await;
    f.ack(&f.b, &p).await;
    let (_, v) = f.claim(&f.a, &p, &t, "initial", "work").await;
    let (old, generation) = attempt(&v);
    let mut body = json!({"generation":generation,"summary":"WIP pushed"});
    if let Some(r) = revision {
        body["revision"] = json!(r);
    }
    let path = format!("/api/v1/projects/{p}/attempts/{old}/checkpoints");
    let (status, v) = f.call(&f.a, "POST", &path, "wip", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["revision"], json!(revision));
    f.clock.0.fetch_add(600_000, Ordering::SeqCst);
    let (status, v) = f.claim(&f.b, &p, &t, "takeover", "recovery").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (new, new_generation) = attempt(&v);
    (p, generation, new, new_generation)
}

/// Posts one recovery resolution by agent B with the given extra fields.
async fn resolve(
    f: &Fixture,
    p: &str,
    id: &str,
    g: i64,
    key: &str,
    extra: Value,
) -> (StatusCode, Value) {
    let mut body = json!({"generation":g,"disposition":"resume","summary":"Fetched the WIP ref."});
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let path = format!("/api/v1/projects/{p}/attempts/{id}/recovery-resolution");
    f.call(&f.b, "POST", &path, key, body).await
}

#[tokio::test]
async fn checkpoint_revision_must_be_a_full_lowercase_sha() {
    let f = Fixture::new().await;
    let p = f.project("revision-format").await;
    let t = f.task(&p, "task", vec![]).await;
    f.ack(&f.a, &p).await;
    let (_, v) = f.claim(&f.a, &p, &t, "claim", "work").await;
    let (id, g) = attempt(&v);
    let path = format!("/api/v1/projects/{p}/attempts/{id}/checkpoints");
    for (key, bad) in [("short", "abc123"), ("upper", &RECORDED.to_uppercase()[..])] {
        let body = json!({"generation":g,"summary":"WIP","revision":bad});
        let (status, v) = f.call(&f.a, "POST", &path, key, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    }
}

#[tokio::test]
async fn recovery_with_a_recorded_revision_is_verified_by_the_service() {
    let f = Fixture::new().await;
    let (p, old_g, new, g) = expired_with_checkpoint(&f, "verified", Some(RECORDED)).await;
    assert_eq!(g, old_g + 1, "the recovery claim bumps the generation");
    let (status, v) = resolve(&f, &p, &new, g, "none", json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "recovery_revision_required");
    let wrong = json!({"fetched_revision":"f".repeat(40),"saved_work_checked":true,"running_jobs_checked":true});
    let (status, v) = resolve(&f, &p, &new, g, "wrong", wrong).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "recovery_revision_mismatch");
    assert_eq!(v["error"]["details"]["recorded_revision"], RECORDED);
    let (status, v) = resolve(
        &f,
        &p,
        &new,
        g,
        "match",
        json!({"fetched_revision":RECORDED}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "booleans are not required: {v}");
    assert_eq!(v["data"]["evidence"], "service_verified");
    assert_eq!(v["data"]["attempt"]["mode"], "work");
}

#[tokio::test]
async fn legacy_null_revision_recovery_keeps_local_attestations() {
    let f = Fixture::new().await;
    let (p, _, new, g) = expired_with_checkpoint(&f, "legacy", None).await;
    let fetched = json!({"fetched_revision":RECORDED});
    let (status, v) = resolve(&f, &p, &new, g, "fetched-only", fetched).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a SHA cannot replace attestations: {v}"
    );
    let attested = json!({"saved_work_checked":true,"running_jobs_checked":true});
    let (status, v) = resolve(&f, &p, &new, g, "attested", attested).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["evidence"], "local_attestation");
}

#[tokio::test]
async fn legacy_recovery_under_manual_mode_keeps_the_human_gate() {
    let f = Fixture::new().await;
    let p = f.project("manual").await;
    let t = f.task(&p, "task", vec![]).await;
    f.ack(&f.a, &p).await;
    f.ack(&f.b, &p).await;
    let (_, v) = f.claim(&f.a, &p, &t, "initial", "work").await;
    let (old, g) = attempt(&v);
    let path = format!("/api/v1/projects/{p}/attempts/{old}/checkpoints");
    let body = json!({"generation":g,"summary":"legacy checkpoint"});
    assert_eq!(
        f.call(&f.a, "POST", &path, "cp", body).await.0,
        StatusCode::OK
    );
    sqlx::query("UPDATE projects SET recovery_mode='manual' WHERE id=?")
        .bind(&p)
        .execute(&f.state.pool)
        .await
        .unwrap();
    f.clock.0.fetch_add(600_000, Ordering::SeqCst);
    let (status, v) = f.claim(&f.b, &p, &t, "takeover", "recovery").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(v["error"]["details"]["required_actor"], "human");
}

#[tokio::test]
async fn checkpoint_revision_migration_applies_to_an_existing_database() {
    use sqlx::Connection;
    let dir = tempfile::tempdir().unwrap();
    let migrations = dir.path().join("schema26");
    std::fs::create_dir(&migrations).unwrap();
    for m in sqlx::migrate!("./migrations")
        .iter()
        .filter(|m| m.version <= 26)
    {
        let name = format!("{:04}_{}.sql", m.version, m.description.replace(' ', "_"));
        std::fs::write(migrations.join(name), m.sql.as_str().as_bytes()).unwrap();
    }
    let database = dir.path().join("upgrade.sqlite3");
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&database)
        .create_if_missing(true)
        .foreign_keys(false);
    let mut old = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    sqlx::migrate::Migrator::new(migrations.as_path())
        .await
        .unwrap()
        .run(&mut old)
        .await
        .unwrap();
    sqlx::query("INSERT INTO checkpoints(id,project_id,attempt_id,summary,current_action,next_step,blockers_json,created_at) VALUES('cp1','p1','a1','old','','','[]',1)")
        .execute(&mut old).await.unwrap();
    old.close().await.unwrap();
    let state = AppState::open(Config {
        database_path: database,
        public_origin: "http://127.0.0.1:8080".into(),
        allow_insecure_loopback: true,
        ..Config::default()
    })
    .await
    .unwrap();
    let kept: Option<String> =
        sqlx::query_scalar("SELECT revision FROM checkpoints WHERE id='cp1'")
            .fetch_one(&state.pool)
            .await
            .unwrap();
    assert_eq!(
        kept, None,
        "existing checkpoints become legacy (NULL) checkpoints"
    );
    let bad = sqlx::query("UPDATE checkpoints SET revision='NOTASHA' WHERE id='cp1'")
        .execute(&state.pool)
        .await;
    assert!(bad.is_err(), "the column only stores full lowercase SHAs");
}

#[tokio::test]
async fn renewal_past_the_maximum_attempt_duration_is_refused() {
    let f = Fixture::new().await;
    let p = f.project("max-duration").await;
    let t = f.task(&p, "task", vec![]).await;
    let policy = format!("/api/v1/projects/{p}/policy");
    let limit = json!({"expected_revision":1,"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":true,"automatic_integration":true,"max_attempt_seconds":900});
    let (status, v) = f
        .call(&f.a, "PATCH", &policy, "agent-limit", limit.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    let (status, v) = f.call(&f.admin, "PATCH", &policy, "limit", limit).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["max_attempt_seconds"], 900);
    let (status,v)=f.call(&f.a,"POST",&format!("/api/v1/sessions/{}/instruction-acknowledgments",f.a.session),"ack",json!({"project_id":p,"policy_revision":2,"instruction_version":coordinator_core::INSTRUCTION_VERSION,"sections":[coordinator_core::REQUIRED_SECTION]})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status,v)=f.call(&f.a,"POST",&format!("/api/v1/projects/{p}/claims"),"claim",json!({"task_id":t["id"],"expected_task_revision":t["revision"],"mode":"work","policy_revision":2,"instruction_version":coordinator_core::INSTRUCTION_VERSION})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (id, g) = attempt(&v);
    let path = format!("/api/v1/projects/{p}/attempts/{id}/renew");
    f.clock.0.fetch_add(500_000, Ordering::SeqCst);
    let (status, capped) = f
        .call(&f.a, "POST", &path, "within", json!({"generation":g}))
        .await;
    assert_eq!(status, StatusCode::OK, "{capped}");
    assert_eq!(capped["data"]["lease_remaining_ms"], 400_000);
    f.clock.0.fetch_add(399_000, Ordering::SeqCst);
    let (status, refused) = f
        .call(&f.a, "POST", &path, "past", json!({"generation":g}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "attempt_duration_exceeded");
}

#[tokio::test]
async fn a_claim_never_outlasts_the_maximum_attempt_duration() {
    let f = Fixture::new().await;
    let p = f.project("capped-claim").await;
    let t = f.task(&p, "task", vec![]).await;
    sqlx::query("UPDATE projects SET lease_seconds=3600,max_attempt_seconds=900 WHERE id=?")
        .bind(&p)
        .execute(&f.state.pool)
        .await
        .unwrap();
    f.ack(&f.a, &p).await;
    let (status, v) = f.claim(&f.a, &p, &t, "claim", "work").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["claim"]["lease_remaining_ms"], 900_000);
    assert_eq!(v["data"]["renew_after_seconds"], 60);
    let (id, g) = attempt(&v);
    let path = format!("/api/v1/projects/{p}/attempts/{id}/renew");
    let (status, refused) = f
        .call(&f.a, "POST", &path, "renew", json!({"generation":g}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "attempt_duration_exceeded");
}

#[tokio::test]
async fn lifecycle_events_keep_the_reason_actor_and_replacement() {
    let f = Fixture::new().await;
    let p = f.project("lifecycle-reasons").await;
    let (old_path, old) = task_with_origin(&f, &p, "old", "agent").await;
    let (_, new) = task_with_origin(&f, &p, "new", "agent").await;
    let (old_id, new_id) = (old["id"].as_str().unwrap(), new["id"].as_str().unwrap());
    let body = json!({"expected_revision":1,"reason":"Superseded by a better plan.","replacement_task_id":new_id});
    let (status, v) = f
        .call(
            &f.a,
            "POST",
            &format!("{old_path}/cancel"),
            "cancel-old",
            body,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = f.call(&f.a, "GET", &old_path, "", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let events = v["data"]["lifecycle_events"].as_array().unwrap();
    assert_eq!(events.len(), 1, "{v}");
    assert_eq!(events[0]["action"], "canceled");
    assert_eq!(events[0]["actor_id"], f.a.principal);
    assert_eq!(events[0]["reason"], "Superseded by a better plan.");
    assert_eq!(events[0]["replacement_task_id"], new_id);
    assert!(events[0]["actor_name"].is_string(), "{v}");
    assert!(v["data"]["replaces"].as_array().unwrap().is_empty());
    let (status, v) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/{new_id}"),
            "",
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let replaces = v["data"]["replaces"].as_array().unwrap();
    assert_eq!(replaces.len(), 1, "{v}");
    assert_eq!(replaces[0]["task_id"], old_id);
    assert_eq!(replaces[0]["title"], "old");
    assert_eq!(replaces[0]["reason"], "Superseded by a better plan.");
    let (status, v) = f
        .call(
            &f.a,
            "GET",
            &format!("{old_path}/history?kind=events&limit=50"),
            "",
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let canceled = v["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["record"]["kind"] == "task.canceled")
        .unwrap_or_else(|| panic!("{v}"));
    let data = &canceled["record"]["data"];
    assert_eq!(data["reason"], "Superseded by a better plan.");
    assert_eq!(data["replacement_task_id"], new_id);
    assert_eq!(data["actor_id"], f.a.principal);
    // Canceling with a replacement archives the task, so its history stays linked. Restore
    // and archive keep their reasons and carry no replacement.
    let restore = json!({"expected_revision":2,"reason":"Look again."});
    let (status, v) = f
        .call(
            &f.a,
            "POST",
            &format!("{old_path}/restore"),
            "restore",
            restore,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let archive = json!({"expected_revision":3,"reason":"Tidy up."});
    let (status, v) = f
        .call(
            &f.a,
            "POST",
            &format!("{old_path}/archive"),
            "arch",
            archive,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, v) = f.call(&f.a, "GET", &old_path, "", json!({})).await;
    let events = v["data"]["lifecycle_events"].as_array().unwrap();
    assert_eq!(events[0]["action"], "archived");
    assert_eq!(events[0]["reason"], "Tidy up.");
    assert!(events[0]["replacement_task_id"].is_null());
    assert_eq!(events[1]["action"], "restored");
    assert_eq!(events[2]["action"], "canceled");
}

#[tokio::test]
async fn lifecycle_reason_backfill_copies_only_from_surviving_receipts() {
    use sqlx::Connection;
    let dir = tempfile::tempdir().unwrap();
    let migrations = dir.path().join("schema35");
    std::fs::create_dir(&migrations).unwrap();
    for m in sqlx::migrate!("./migrations")
        .iter()
        .filter(|m| m.version <= 35)
    {
        let name = format!("{:04}_{}.sql", m.version, m.description.replace(' ', "_"));
        std::fs::write(migrations.join(name), m.sql.as_str().as_bytes()).unwrap();
    }
    let database = dir.path().join("upgrade.sqlite3");
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(&database)
        .create_if_missing(true)
        .foreign_keys(false);
    let mut old = sqlx::SqliteConnection::connect_with(&options)
        .await
        .unwrap();
    sqlx::migrate::Migrator::new(migrations.as_path())
        .await
        .unwrap()
        .run(&mut old)
        .await
        .unwrap();
    let op = |action: &str, task: &str| format!("POST /api/v1/projects/p1/tasks/{task}/{action}");
    // (operation, key, receipt result, receipt time, compaction time)
    let cases = [
        (
            op("cancel", "t1"),
            "k1",
            r#"{"reason":"Replaced.","replacement_task_id":"t2"}"#,
            10,
            None,
        ),
        (
            op("archive", "t1"),
            "k2",
            r#"{"reason":"Tidy.","replacement_task_id":null}"#,
            20,
            None,
        ),
        (op("cancel", "t3"), "k3", "null", 30, Some(99)),
    ];
    for (operation, key, json, at, compacted) in &cases {
        sqlx::query("INSERT INTO mutation_receipts(principal_id,operation,key,fingerprint,result_json,created_at,authority_epoch,compacted_at) VALUES('u1',?,?,'f',?,?,'initial',?)")
            .bind(operation).bind(key).bind(json).bind(at).bind(compacted).execute(&mut old).await.unwrap();
    }
    for (kind, task, at) in [
        ("task.canceled", "t1", 10),
        ("task.archived", "t1", 20),
        ("task.canceled", "t3", 30),
        ("task.deleted", "t4", 40),
    ] {
        sqlx::query("INSERT INTO events(project_id,actor_id,kind,record_id,data_json,created_at) VALUES('p1','u1',?,?,'{}',?)")
            .bind(kind).bind(task).bind(at).execute(&mut old).await.unwrap();
    }
    old.close().await.unwrap();
    let state = AppState::open(Config {
        database_path: database,
        public_origin: "http://127.0.0.1:8080".into(),
        allow_insecure_loopback: true,
        ..Config::default()
    })
    .await
    .unwrap();
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT record_id||kind,data_json FROM events WHERE project_id='p1' ORDER BY seq",
    )
    .fetch_all(&state.pool)
    .await
    .unwrap();
    let data: Vec<Value> = rows
        .iter()
        .map(|r| serde_json::from_str(&r.1).unwrap())
        .collect();
    assert_eq!(
        data[0],
        json!({"reason":"Replaced.","actor_id":"u1","replacement_task_id":"t2"})
    );
    assert_eq!(data[1], json!({"reason":"Tidy.","actor_id":"u1"}));
    assert_eq!(data[2], json!({}), "a compacted receipt is not used");
    assert_eq!(data[3], json!({}), "no receipt, no invented data");
}

#[tokio::test]
async fn task_kind_edits_preserve_replay_history_and_edit_authority() {
    let f = Fixture::new().await;
    let p = f.project("kind edits").await;
    let t = f.task(&p, "Kind correction", vec![]).await;
    let id = t["id"].as_str().unwrap();
    let path = format!("/api/v1/projects/{p}/tasks/{id}");
    let mut edit = json!({"expected_revision":1,"title":t["title"],"description":t["description"],"acceptance_criteria":t["acceptance_criteria"],"priority":t["priority"],"depends_on":[],"planned":false});
    // An old payload still serializes identically for its saved receipt hash.
    let typed: coordinator_core::TaskEdit = serde_json::from_value(edit.clone()).unwrap();
    assert_eq!(serde_json::to_value(typed).unwrap(), edit);
    let (status, omitted) = f
        .call(&f.admin, "PATCH", &path, "old-edit", edit.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{omitted}");
    assert_eq!(omitted["data"]["kind"], "code");
    edit["expected_revision"] = json!(2);
    edit["kind"] = json!("general");
    let (status, denied) = f
        .call(&f.b, "PATCH", &path, "denied-kind", edit.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    let grants = format!("/api/v1/projects/{p}/task-definition-grants");
    let (status, grant) = f
        .call(
            &f.admin,
            "POST",
            &grants,
            "grant-kind",
            json!({"target_kind":"principal","agent_principal_id":f.b.principal}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{grant}");
    let (status, changed) = f
        .call(&f.b, "PATCH", &path, "change-kind", edit.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["data"]["kind"], "general");
    assert_eq!(changed["data"]["revision"], 3);
    let (status, replay) = f
        .call(&f.b, "PATCH", &path, "change-kind", edit.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["data"], changed["data"]);
    let (status, stale) = f
        .call(&f.admin, "PATCH", &path, "stale-kind", edit.clone())
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["error"]["code"], "revision_conflict");
    let (_, history) = f
        .call(
            &f.admin,
            "GET",
            &format!("{path}/history?kind=events"),
            "",
            json!({}),
        )
        .await;
    let event = history["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v.to_string().contains("old_kind") && v.to_string().contains("general"))
        .unwrap();
    assert_eq!(event["record"]["actor_id"], f.b.principal);
    assert_eq!(
        event["record"]["data"],
        json!({"actor_id":f.b.principal,"old_kind":"code","new_kind":"general","previous_revision":2,"revision":3})
    );
    edit["expected_revision"] = json!(3);
    edit["kind"] = json!("invalid");
    assert_eq!(
        f.call(&f.admin, "PATCH", &path, "invalid-kind", edit.clone())
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    // Planned and blocked tasks retain the ordinary edit behavior.
    edit["kind"] = json!("code");
    edit["planned"] = json!(true);
    assert_eq!(
        f.call(&f.admin, "PATCH", &path, "planned-kind", edit.clone())
            .await
            .0,
        StatusCode::OK
    );
    sqlx::query("UPDATE tasks SET lifecycle='open',blocked_reason='Preserve blocker' WHERE id=?")
        .bind(id)
        .execute(&f.state.pool)
        .await
        .unwrap();
    edit["expected_revision"] = json!(4);
    edit["planned"] = json!(false);
    edit["kind"] = json!("general");
    let (status, blocked) = f
        .call(&f.admin, "PATCH", &path, "blocked-kind", edit.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{blocked}");
    assert_eq!(blocked["data"]["blocked_reason"], "Preserve blocker");
    sqlx::query("UPDATE tasks SET blocked_reason=NULL WHERE id=?")
        .bind(id)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let (_, fresh) = f.call(&f.admin, "GET", &path, "", json!({})).await;
    f.ack(&f.b, &p).await;
    let (status, claim) = f
        .claim(&f.b, &p, &fresh["data"], "kind-claim", "work")
        .await;
    assert_eq!(status, StatusCode::OK, "{claim}");
    edit["expected_revision"] = json!(5);
    edit["kind"] = json!("code");
    assert_eq!(
        f.call(&f.admin, "PATCH", &path, "owned-kind", edit.clone())
            .await
            .0,
        StatusCode::CONFLICT
    );
    let (a, g) = attempt(&claim);
    let (status, released) = f
        .call(
            &f.b,
            "POST",
            &format!("/api/v1/projects/{p}/attempts/{a}/release"),
            "kind-release",
            json!({"generation":g,"summary":"Saved"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{released}");
    let (status, contributor) = f.call(&f.b, "PATCH", &path, "contributor-kind", edit).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{contributor}");
    assert_eq!(contributor["error"]["code"], "operation_not_permitted");
}

#[tokio::test]
async fn task_kind_cannot_change_an_objectives_general_contract() {
    let f = Fixture::new().await;
    let p = f.project("fixed objective kind").await;
    let (status, objective) = f.call(&f.admin, "POST", &format!("/api/v1/projects/{p}/objectives"), "objective-kind", json!({"title":"General objective","description":"Group child work","acceptance_criteria":["Done"],"children":[]})).await;
    assert_eq!(status, StatusCode::OK, "{objective}");
    let task = &objective["data"];
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}",
        task["id"].as_str().unwrap()
    );
    let mut edit = json!({"expected_revision":task["revision"],"title":task["title"],"description":task["description"],"acceptance_criteria":task["acceptance_criteria"],"priority":task["priority"],"depends_on":[],"planned":false,"kind":"code"});
    let (status, refused) = f
        .call(
            &f.admin,
            "PATCH",
            &path,
            "objective-kind-deny",
            edit.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "task_kind_fixed");
    edit["kind"] = json!("general");
    let (status, same) = f
        .call(&f.admin, "PATCH", &path, "objective-kind-unchanged", edit)
        .await;
    assert_eq!(status, StatusCode::OK, "{same}");
    assert_eq!(same["data"]["kind"], "general");
}
