//! GET /api/v1/admin/drain-status against the cases shared with scripts/drain_check.py.
use axum::{
    body::Body,
    http::{Request, StatusCode},
};
use coordinator_server::{
    auth::init_admin,
    router,
    state::{AppState, Clock, Config},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::SqliteConnection;
use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};
use tower::ServiceExt;

const ORIGIN: &str = "https://coordinator.example.test";
const PASSWORD: &str = "initial administrator password";
const NOW_MS: i64 = 1_788_976_800_000;
const CASES: &str = include_str!("../../../deploy/agentc/drain-cases.json");
const CATEGORIES: [&str; 7] = [
    "attempts",
    "jobs",
    "reservations",
    "held_integrations",
    "active_integrations",
    "recovery_required",
    "publication_intents",
];
const TABLES: [&str; 9] = [
    "attempts",
    "tasks",
    "reservations",
    "jobs",
    "workflow_activities",
    "integration_holds",
    "publication_intents",
    "integration_results",
    "publication_reconciliations",
];

struct TestClock(AtomicI64);
impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
    fn use_monotonic_elapsed(&self) -> bool {
        false
    }
}

struct Fixture {
    state: AppState,
    _directory: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let config = Config {
            database_path: directory.path().join("drain-status.sqlite3"),
            public_origin: ORIGIN.into(),
            ..Config::default()
        };
        let mut state = AppState::open(config).await.unwrap();
        state.clock = Arc::new(TestClock(AtomicI64::new(NOW_MS)));
        init_admin(&state, "admin", PASSWORD.into()).await.unwrap();
        Self {
            state,
            _directory: directory,
        }
    }

    async fn call(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> (StatusCode, Value, String) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let result = router(self.state.clone())
            .oneshot(
                request
                    .body(Body::from(
                        body.map(|value| value.to_string()).unwrap_or_default(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = result.status();
        let text = String::from_utf8(
            result
                .into_body()
                .collect()
                .await
                .unwrap()
                .to_bytes()
                .to_vec(),
        )
        .unwrap();
        (
            status,
            serde_json::from_str(&text).unwrap_or(Value::Null),
            text,
        )
    }

    /// Log in and return the cookie, CSRF token and the same pair as headers.
    async fn login(&self, username: &str, password: &str) -> (String, String) {
        let result = router(self.state.clone())
            .oneshot(
                Request::builder()
                    .method("POST")
                    .uri("/api/v1/auth/login")
                    .header("content-type", "application/json")
                    .header("origin", ORIGIN)
                    .body(Body::from(
                        json!({"username":username,"password":password}).to_string(),
                    ))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(result.status(), StatusCode::OK);
        let cookie = result.headers()["set-cookie"]
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_owned();
        let body: Value =
            serde_json::from_slice(&result.into_body().collect().await.unwrap().to_bytes())
                .unwrap();
        (
            cookie,
            body["data"]["csrf_token"].as_str().unwrap().to_owned(),
        )
    }

    async fn status_as(&self, cookie: &str, query: &str) -> (StatusCode, Value, String) {
        self.call(
            "GET",
            &format!("/api/v1/admin/drain-status{query}"),
            &[("cookie", cookie)],
            None,
        )
        .await
    }

    async fn status(&self, cookie: &str, query: &str) -> Value {
        let (status, body, text) = self.status_as(cookie, query).await;
        assert_eq!(status, StatusCode::OK, "{text}");
        body["data"].clone()
    }

    async fn clear(&self, connection: &mut SqliteConnection) {
        for table in TABLES {
            sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM {table}")))
                .execute(&mut *connection)
                .await
                .unwrap();
        }
    }
}

/// Insert raw rows with foreign keys off, as the script's test does.
async fn insert_rows(connection: &mut SqliteConnection, rows: &[Value]) {
    for row in rows {
        let values = row["values"].as_object().unwrap();
        let columns = values.keys().cloned().collect::<Vec<_>>().join(",");
        let marks = vec!["?"; values.len()].join(",");
        let sql = format!(
            "INSERT INTO {}({columns}) VALUES({marks})",
            row["table"].as_str().unwrap()
        );
        let mut query = sqlx::query(sqlx::AssertSqlSafe(sql));
        for value in values.values() {
            query = match value {
                Value::Null => query.bind(None::<String>),
                Value::String(text) => query.bind(text.clone()),
                Value::Number(number) => query.bind(number.as_i64().unwrap()),
                other => panic!("unsupported fixture value {other}"),
            };
        }
        query.execute(&mut *connection).await.unwrap();
    }
}

fn own_query(own: &Value) -> String {
    let pairs = own
        .as_object()
        .unwrap()
        .iter()
        .map(|(name, id)| format!("{name}={}", id.as_str().unwrap()))
        .collect::<Vec<_>>();
    format!("?{}", pairs.join("&"))
}

/// Primary ids per category, in report order, of the rows of one kind.
fn reported(data: &Value, parked: bool) -> Value {
    let mut out = serde_json::Map::new();
    for category in data["categories"].as_array().unwrap() {
        if category["parked"].as_bool().unwrap() != parked
            || category["rows"].as_array().unwrap().is_empty()
        {
            continue;
        }
        let ids = category["rows"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["id"].clone())
            .collect::<Vec<_>>();
        assert_eq!(category["count"], ids.len());
        out.insert(category["name"].as_str().unwrap().to_owned(), json!(ids));
    }
    Value::Object(out)
}

async fn raw_connection(fixture: &Fixture) -> sqlx::pool::PoolConnection<sqlx::Sqlite> {
    let mut connection = fixture.state.pool.acquire().await.unwrap();
    sqlx::query("PRAGMA foreign_keys=OFF")
        .execute(&mut *connection)
        .await
        .unwrap();
    connection
}

#[tokio::test]
async fn every_shared_case_reports_the_rows_the_script_reports() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let fixture = Fixture::new().await;
    let mut connection = raw_connection(&fixture).await;
    let query = own_query(&cases["own"]);
    let (cookie, _) = fixture.login("admin", PASSWORD).await;
    let all = cases["cases"].as_array().unwrap();
    assert!(all.len() >= 30);
    for case in all {
        fixture.clear(&mut connection).await;
        insert_rows(&mut connection, cases["base"].as_array().unwrap()).await;
        insert_rows(&mut connection, case["rows"].as_array().unwrap()).await;
        let data = fixture.status(&cookie, &query).await;
        let name = &case["name"];
        let expect = &case["expect"];
        assert_eq!(data["drained"], expect["drained"], "{name}");
        assert_eq!(reported(&data, false), expect["blocking"], "{name}");
        assert_eq!(reported(&data, true), expect["parked"], "{name}");
        let blocking: usize = expect["blocking"]
            .as_object()
            .unwrap()
            .values()
            .map(|ids| ids.as_array().unwrap().len())
            .sum();
        let parked: usize = expect["parked"]
            .as_object()
            .unwrap()
            .values()
            .map(|ids| ids.as_array().unwrap().len())
            .sum();
        assert_eq!(data["blocking_count"], blocking, "{name}");
        assert_eq!(data["parked_count"], parked, "{name}");
        let names = data["categories"]
            .as_array()
            .unwrap()
            .iter()
            .map(|category| category["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(names, CATEGORIES, "{name}");
    }
}

#[tokio::test]
async fn omitting_own_ids_makes_the_deploys_own_rows_block() {
    let cases: Value = serde_json::from_str(CASES).unwrap();
    let fixture = Fixture::new().await;
    let mut connection = raw_connection(&fixture).await;
    let case = cases["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|case| case["name"] == "own job does not block")
        .unwrap();
    insert_rows(&mut connection, cases["base"].as_array().unwrap()).await;
    insert_rows(&mut connection, case["rows"].as_array().unwrap()).await;
    let (cookie, _) = fixture.login("admin", PASSWORD).await;
    let own_job = cases["own"]["job"].as_str().unwrap();
    assert_eq!(
        fixture.status(&cookie, &own_query(&cases["own"])).await["drained"],
        true
    );
    let data = fixture.status(&cookie, "").await;
    assert_eq!(data["drained"], false);
    assert_eq!(reported(&data, false), json!({"jobs":[own_job]}));
    // Each parameter excludes only its own kind of row.
    let data = fixture.status(&cookie, &format!("?job={own_job}")).await;
    assert_eq!(data["drained"], true);
    let data = fixture.status(&cookie, "?task=own-job").await;
    assert_eq!(data["drained"], false);
}

#[tokio::test]
async fn rows_carry_project_holder_and_age_from_the_service_clock() {
    let fixture = Fixture::new().await;
    let mut connection = raw_connection(&fixture).await;
    let started = NOW_MS - 90_500;
    let rows: Vec<Value> = vec![
        json!({"table":"principals","values":{"id":"agent-1","name":"builder","kind":"agent","role":"agent","created_at":1}}),
        json!({"table":"agent_sessions","values":{"id":"sess-1","principal_id":"agent-1","credential_id":"c","workstation_id":"ws-1","proof_hash":"h","created_at":1,"capabilities":"[]","harness":"x"}}),
        json!({"table":"tasks","values":{"id":"t-1","project_id":"proj-1","title":"SECRET-TASK-TEXT","description":"SECRET-TASK-TEXT","acceptance_json":"[\"SECRET-TASK-TEXT\"]","kind":"code","priority":1,"lifecycle":"open","created_at":1,"ready_since":1,"current_attempt_id":"a-1"}}),
        json!({"table":"attempts","values":{"id":"a-1","project_id":"proj-1","task_id":"t-1","owner_id":"agent-1","session_id":"sess-1","generation":1,"state":"active","mode":"work","expires_at":1,"last_heartbeat_at":1,"last_progress_at":1,"created_at":started}}),
        json!({"table":"jobs","values":{"id":"j-1","producer_id":"pj","project_id":"proj-1","task_id":"t-1","attempt_id":"a-1","generation":1,"runner_instance_id":"r","workstation_id":"w","label":"l","source_revision":"x","source_tree":"y","reservation_id":"r-1","state":"running","summary":"SECRET-TASK-TEXT","created_at":NOW_MS - 3_000}}),
        // An orphan reservation has no attempt row: no holder, but a project and age.
        json!({"table":"reservations","values":{"id":"r-1","project_id":"proj-2","attempt_id":"a-missing","generation":1,"state":"held","created_by":"agent-1","created_at":NOW_MS + 5_000}}),
        // An activity's holder is its activity task's current attempt.
        json!({"table":"workflow_activities","values":{"id":"w-1","project_id":"proj-1","subject_task_id":"t-sub","submission_id":"s-1","activity_task_id":"t-1","kind":"integration","state":"recovery_required","created_at":NOW_MS - 60_000}}),
    ];
    insert_rows(&mut connection, &rows).await;
    let (cookie, _) = fixture.login("admin", PASSWORD).await;
    let (status, body, text) = fixture.status_as(&cookie, "").await;
    assert_eq!(status, StatusCode::OK, "{text}");
    let data = &body["data"];
    assert_eq!(data["generated_at"], "2026-09-09T18:00:00.000Z");
    assert_eq!(data["drained"], false);
    assert_eq!(data["blocking_count"], 3);
    assert_eq!(data["parked_count"], 1);
    let row = |category: &str| {
        data["categories"]
            .as_array()
            .unwrap()
            .iter()
            .find(|c| c["name"] == category)
            .unwrap()["rows"][0]
            .clone()
    };
    let holder = json!({"principal_name":"builder","workstation_id":"ws-1","session_id":"sess-1"});
    let attempt = row("attempts");
    assert_eq!(attempt["ids"], json!({"attempt":"a-1","task":"t-1"}));
    assert_eq!(attempt["state"], "active");
    assert_eq!(attempt["project_id"], "proj-1");
    assert_eq!(attempt["holder"], holder);
    assert_eq!(attempt["age_seconds"], 90);
    assert_eq!(attempt["started_at"], coordinator_time(started));
    let job = row("jobs");
    assert_eq!(job["holder"], holder);
    assert_eq!(job["age_seconds"], 3);
    let reservation = row("reservations");
    assert_eq!(reservation["project_id"], "proj-2");
    assert_eq!(reservation["holder"], Value::Null);
    assert_eq!(
        reservation["age_seconds"], 0,
        "a future start never reports a negative age"
    );
    let activity = row("recovery_required");
    assert_eq!(activity["holder"], holder);
    assert_eq!(activity["age_seconds"], 60);
    assert!(!text.contains("SECRET-TASK-TEXT"));
    for forbidden in [
        "title",
        "acceptance",
        "summary",
        "token",
        "proof_hash",
        "password",
    ] {
        assert!(!text.contains(forbidden), "{forbidden} leaked into {text}");
    }
}

fn coordinator_time(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

#[tokio::test]
async fn only_human_administrators_may_read_it_and_it_is_read_only() {
    let fixture = Fixture::new().await;
    let (admin, csrf) = fixture.login("admin", PASSWORD).await;
    let created = fixture
        .call(
            "POST",
            "/api/v1/admin/operators",
            &[
                ("cookie", &admin),
                ("origin", ORIGIN),
                ("x-csrf-token", &csrf),
                ("idempotency-key", "make-operator"),
            ],
            Some(json!({"name":"operator","role":"operator","email":"operator@example.test","password":"operator password one"})),
        )
        .await;
    assert_eq!(created.0, StatusCode::OK, "{}", created.2);
    let issued = fixture
        .call(
            "POST",
            "/api/v1/admin/agents",
            &[
                ("cookie", &admin),
                ("origin", ORIGIN),
                ("x-csrf-token", &csrf),
                ("idempotency-key", "make-agent"),
            ],
            Some(json!({"name":"drain-agent"})),
        )
        .await;
    assert_eq!(issued.0, StatusCode::OK, "{}", issued.2);
    let token = issued.1["data"]["token"].as_str().unwrap().to_owned();
    let (operator, _) = fixture.login("operator", "operator password one").await;
    let (status, _, text) = fixture.status_as(&operator, "").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    let bearer = format!("Bearer {token}");
    let (status, _, text) = fixture
        .call(
            "GET",
            "/api/v1/admin/drain-status",
            &[("authorization", &bearer)],
            None,
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{text}");
    let (status, _, _) = fixture
        .call("GET", "/api/v1/admin/drain-status", &[], None)
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, text) = fixture.status_as(&admin, "?task=bad%20id").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    let (status, _, text) = fixture.status_as(&admin, "?other=x").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{text}");
    // A POST is not routed.
    let (status, _, _) = fixture
        .call(
            "POST",
            "/api/v1/admin/drain-status",
            &[
                ("cookie", &admin),
                ("origin", ORIGIN),
                ("x-csrf-token", &csrf),
            ],
            Some(json!({})),
        )
        .await;
    assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
    let data = fixture.status(&admin, "").await;
    assert_eq!(data["drained"], true);
    assert_eq!(data["blocking_count"], 0);
}
