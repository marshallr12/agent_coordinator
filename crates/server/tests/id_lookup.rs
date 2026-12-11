use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use coordinator_server::{
    auth::{digest, secret},
    router,
    state::{AppState, Config},
};
use http_body_util::BodyExt;
use serde_json::Value;
use tower::ServiceExt;
use uuid::Uuid;

struct Fixture {
    state: AppState,
    app: Router,
    _dir: tempfile::TempDir,
    token: String,
    principal: String,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let state = AppState::open(Config {
            database_path: dir.path().join("id-lookup.sqlite3"),
            public_origin: "http://127.0.0.1:8080".into(),
            allow_insecure_loopback: true,
            ..Config::default()
        })
        .await
        .unwrap();
        let token = secret();
        let principal = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO principals(id,name,kind,role,password_hash,created_at) VALUES(?,?,'human','admin','unused',?)")
            .bind(&principal).bind("lookup-admin").bind(state.now()).execute(&state.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO browser_sessions(id,principal_id,token_hash,expires_at) VALUES(?,?,?,?)",
        )
        .bind(Uuid::new_v4().to_string())
        .bind(&principal)
        .bind(digest(&token))
        .bind(state.now() + 86_400_000)
        .execute(&state.pool)
        .await
        .unwrap();
        Self {
            app: router(state.clone()),
            state,
            _dir: dir,
            token,
            principal,
        }
    }

    async fn project(&self) -> String {
        let project = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO projects(id,name,repository_url,target_branch,created_at) VALUES(?,?,?,?,?)")
            .bind(&project).bind(format!("lookup-{project}"))
            .bind(format!("https://example.test/{project}.git")).bind("main").bind(self.state.now())
            .execute(&self.state.pool).await.unwrap();
        project
    }

    /// Insert a task with a chosen id; `state` is `archived` or `deleted` to set those times.
    async fn task(&self, project: &str, id: &str, title: &str, state: &str) {
        let now = self.state.now();
        let archived = (state == "archived").then_some(now);
        let deleted = (state == "deleted").then_some(now);
        sqlx::query("INSERT INTO tasks(id,project_id,title,description,acceptance_json,kind,priority,lifecycle,created_at,ready_since,archived_at,deleted_at) VALUES(?,?,?,'','[]','general',2,'planned',?,?,?,?)")
            .bind(id).bind(project).bind(title).bind(now).bind(now).bind(archived).bind(deleted)
            .execute(&self.state.pool).await.unwrap();
    }

    async fn submission(&self, project: &str, id: &str, task: &str) {
        let mut connection = self.state.pool.acquire().await.unwrap();
        sqlx::query("PRAGMA foreign_keys=OFF")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("INSERT INTO submissions(id,project_id,task_id,attempt_id,kind,task_revision,project_policy_revision,workflow_policy_revision,summary,acceptance_evidence_json,handoff,created_by,contributor_session_id,created_at) VALUES(?,?,?,?,'general',1,1,0,'s','[]','h',?,'session',?)")
            .bind(id).bind(project).bind(task).bind(Uuid::new_v4().to_string()).bind(&self.principal).bind(self.state.now())
            .execute(&mut *connection).await.unwrap();
    }

    async fn activity(&self, project: &str, id: &str, subject: &str, submission: &str, task: &str) {
        let mut connection = self.state.pool.acquire().await.unwrap();
        sqlx::query("PRAGMA foreign_keys=OFF")
            .execute(&mut *connection)
            .await
            .unwrap();
        sqlx::query("INSERT INTO workflow_activities(id,project_id,subject_task_id,submission_id,activity_task_id,kind,state,created_at) VALUES(?,?,?,?,?,'agent_review','queued',?)")
            .bind(id).bind(project).bind(subject).bind(submission).bind(task).bind(self.state.now())
            .execute(&mut *connection).await.unwrap();
    }

    async fn lookup(&self, project: &str, kind: &str, prefix: &str) -> (StatusCode, Value) {
        let path = format!("/api/v1/projects/{project}/id-lookup?kind={kind}&prefix={prefix}");
        let response = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method("GET")
                    .uri(path)
                    .header("cookie", format!("coordinator_local={}", self.token))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn found(&self, project: &str, kind: &str, prefix: &str) -> Value {
        let (status, body) = self.lookup(project, kind, prefix).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        body["data"].clone()
    }
}

fn ids(data: &Value) -> Vec<&str> {
    data["matches"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| m["id"].as_str().unwrap())
        .collect()
}

#[tokio::test]
async fn finds_tasks_including_archived_but_never_deleted_or_foreign_ones() {
    let f = Fixture::new().await;
    let (project, other) = (f.project().await, f.project().await);
    let live = "aaaa1111-0000-4000-8000-000000000001";
    let archived = "bbbb2222-0000-4000-8000-000000000002";
    let deleted = "cccc3333-0000-4000-8000-000000000003";
    let foreign = "dddd4444-0000-4000-8000-000000000004";
    f.task(&project, live, "Live task", "open").await;
    f.task(&project, archived, "Archived task", "archived")
        .await;
    f.task(&project, deleted, "Deleted task", "deleted").await;
    f.task(&other, foreign, "Other project's task", "open")
        .await;

    let data = f.found(&project, "task", "aaaa1111").await;
    assert_eq!(ids(&data), [live]);
    assert_eq!(data["matches"][0]["title"], "Live task");
    assert_eq!(data["matches"][0]["state"], "planned");
    assert_eq!(data["matches"][0]["archived"], false);
    assert_eq!(data["truncated"], false);

    let data = f.found(&project, "task", "bbbb2222").await;
    assert_eq!(ids(&data), [archived]);
    assert_eq!(data["matches"][0]["archived"], true);

    // A longer prefix, up to the whole id, still matches.
    assert_eq!(
        ids(&f.found(&project, "task", "aaaa1111-0000-4").await),
        [live]
    );
    assert_eq!(ids(&f.found(&project, "task", live).await), [live]);

    assert!(ids(&f.found(&project, "task", "cccc3333").await).is_empty());
    assert!(ids(&f.found(&project, "task", "dddd4444").await).is_empty());
    assert_eq!(ids(&f.found(&other, "task", "dddd4444").await), [foreign]);
    // Nothing matches an unused prefix.
    assert!(ids(&f.found(&project, "task", "eeeeeeee").await).is_empty());
}

#[tokio::test]
async fn ambiguous_prefixes_list_candidates_and_say_when_truncated() {
    let f = Fixture::new().await;
    let project = f.project().await;
    for n in 0..2 {
        f.task(
            &project,
            &format!("abcdef01-0000-4000-8000-{n:012}"),
            &format!("Twin {n}"),
            "open",
        )
        .await;
    }
    let data = f.found(&project, "task", "abcdef01").await;
    assert_eq!(ids(&data).len(), 2);
    assert_eq!(data["truncated"], false);
    assert!(ids(&data)[0] < ids(&data)[1], "candidates are in id order");

    for n in 0..9 {
        f.task(
            &project,
            &format!("12345678-0000-4000-8000-{n:012}"),
            "Many",
            "open",
        )
        .await;
    }
    assert_eq!(
        f.found(&project, "task", "12345678").await["truncated"],
        false,
        "exactly ten candidates are not truncated"
    );
    f.task(
        &project,
        "12345678-0000-4000-8000-000000000009",
        "Many",
        "open",
    )
    .await;
    f.task(
        &project,
        "12345678-0000-4000-8000-00000000000a",
        "Many",
        "open",
    )
    .await;
    let data = f.found(&project, "task", "12345678").await;
    assert_eq!(ids(&data).len(), 10);
    assert_eq!(data["truncated"], true);
}

#[tokio::test]
async fn finds_activities_and_submissions_and_isolates_projects() {
    let f = Fixture::new().await;
    let (project, other) = (f.project().await, f.project().await);
    let subject = "11110000-0000-4000-8000-000000000001";
    let activity_task = "22220000-0000-4000-8000-000000000002";
    let submission = "33330000-0000-4000-8000-000000000003";
    let activity = "44440000-0000-4000-8000-000000000004";
    f.task(&project, subject, "Subject", "open").await;
    f.task(&project, activity_task, "Review of subject", "archived")
        .await;
    f.submission(&project, submission, subject).await;
    f.activity(&project, activity, subject, submission, activity_task)
        .await;

    let data = f.found(&project, "activity", "44440000").await;
    assert_eq!(ids(&data), [activity]);
    assert_eq!(data["matches"][0]["title"], "Review of subject");
    assert_eq!(data["matches"][0]["state"], "queued");
    assert_eq!(data["matches"][0]["archived"], true);

    let data = f.found(&project, "submission", "33330000").await;
    assert_eq!(ids(&data), [submission]);
    assert_eq!(data["matches"][0]["title"], "Subject");
    assert_eq!(data["matches"][0]["state"], "current");

    // Each kind searches only its own table, and only the named project.
    assert!(ids(&f.found(&project, "task", "44440000").await).is_empty());
    assert!(ids(&f.found(&project, "activity", "33330000").await).is_empty());
    assert!(ids(&f.found(&project, "submission", "44440000").await).is_empty());
    assert!(ids(&f.found(&other, "activity", "44440000").await).is_empty());
    assert!(ids(&f.found(&other, "submission", "33330000").await).is_empty());

    // The activity's and submission's tasks being deleted hides them.
    sqlx::query("UPDATE tasks SET deleted_at=? WHERE id IN (?,?)")
        .bind(f.state.now())
        .bind(activity_task)
        .bind(subject)
        .execute(&f.state.pool)
        .await
        .unwrap();
    assert!(ids(&f.found(&project, "activity", "44440000").await).is_empty());
    assert!(ids(&f.found(&project, "submission", "33330000").await).is_empty());
}

#[tokio::test]
async fn refuses_malformed_requests_and_unknown_projects() {
    let f = Fixture::new().await;
    let project = f.project().await;
    for prefix in [
        "abcdef0",                               // 7 characters
        "abcdefg1",                              // not hexadecimal
        "ABCDEF01",                              // upper case
        "abcdef01%2F",                           // a path separator
        "abcdef01-0000-4000-8000-0000000000011", // 37 characters
    ] {
        let (status, body) = f.lookup(&project, "task", prefix).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{prefix}: {body}");
    }
    let (status, _) = f.lookup(&project, "objective", "abcdef01").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, _) = f
        .lookup(&Uuid::new_v4().to_string(), "task", "abcdef01")
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
