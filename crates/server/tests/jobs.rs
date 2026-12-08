use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use coordinator_core::{INSTRUCTION_VERSION, REQUIRED_SECTION};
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

#[derive(Clone)]
struct Caller {
    token: String,
    session: String,
    proof: String,
    principal: String,
    credential: String,
    workstation: String,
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
            database_path: dir.path().join("jobs.sqlite3"),
            public_origin: "http://127.0.0.1:8080".into(),
            allow_insecure_loopback: true,
            ..Config::default()
        })
        .await
        .unwrap();
        let clock = Arc::new(TestClock(AtomicI64::new(1_800_000_000_000)));
        state.clock = clock.clone();
        let admin = seed(&state, true, "jobs-admin").await;
        let a = seed(&state, false, "jobs-agent-a").await;
        let b = seed(&state, false, "jobs-agent-b").await;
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
        caller: &Caller,
        method: &str,
        path: &str,
        key: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        call(self.app.clone(), caller, method, path, key, body).await
    }

    async fn reporter(
        &self,
        token: &str,
        method: &str,
        path: &str,
        key: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("Authorization", format!("Bearer {token}"));
        if method != "GET" {
            request = request
                .header("Content-Type", "application/json")
                .header("Idempotency-Key", key);
        }
        response(
            self.app
                .clone()
                .oneshot(request.body(Body::from(body.to_string())).unwrap())
                .await
                .unwrap(),
        )
        .await
    }

    async fn project(&self, name: &str) -> String {
        let (status, value) = self
            .call(
                &self.admin,
                "POST",
                "/api/v1/projects",
                &Uuid::new_v4().to_string(),
                json!({"name":name,"repository_url":"https://example.test/repository.git","target_branch":"main"}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        value["data"]["id"].as_str().unwrap().into()
    }

    async fn claimed(&self, caller: &Caller, project: &str, title: &str) -> (String, String, i64) {
        let (status, task) = self
            .call(
                caller,
                "POST",
                &format!("/api/v1/projects/{project}/tasks"),
                &Uuid::new_v4().to_string(),
                json!({"title":title,"acceptance_criteria":["job evidence recorded"]}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{task}");
        let (status, ack) = self
            .call(
                caller,
                "POST",
                &format!(
                    "/api/v1/sessions/{}/instruction-acknowledgments",
                    caller.session
                ),
                &Uuid::new_v4().to_string(),
                json!({"project_id":project,"policy_revision":1,"instruction_version":INSTRUCTION_VERSION,"sections":[REQUIRED_SECTION]}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{ack}");
        let (status, claim) = self
            .call(
                caller,
                "POST",
                &format!("/api/v1/projects/{project}/claims"),
                &Uuid::new_v4().to_string(),
                json!({"task_id":task["data"]["id"],"expected_task_revision":1,"policy_revision":1,"instruction_version":INSTRUCTION_VERSION}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{claim}");
        (
            task["data"]["id"].as_str().unwrap().into(),
            claim["data"]["claim"]["attempt"]["id"]
                .as_str()
                .unwrap()
                .into(),
            claim["data"]["claim"]["attempt"]["generation"]
                .as_i64()
                .unwrap(),
        )
    }

    async fn resource(&self, key: &str, capacity: i64) -> String {
        let (status, value) = self
            .call(
                &self.admin,
                "POST",
                "/api/v1/resources",
                &Uuid::new_v4().to_string(),
                json!({"key":key,"capacity":capacity,"description":"test resource"}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["data"]["held_units"], 0);
        value["data"]["id"].as_str().unwrap().into()
    }

    async fn reserve(
        &self,
        caller: &Caller,
        project: &str,
        attempt: &str,
        generation: i64,
        items: Value,
    ) -> (StatusCode, Value) {
        self.call(
            caller,
            "POST",
            &format!("/api/v1/projects/{project}/attempts/{attempt}/reservations"),
            &Uuid::new_v4().to_string(),
            json!({"generation":generation,"items":items}),
        )
        .await
    }

    async fn checkout(&self, caller: &Caller, project: &str, attempt: &str, generation: i64) {
        let (status, value) = self
            .call(
                caller,
                "POST",
                &format!("/api/v1/projects/{project}/attempts/{attempt}/checkout"),
                &Uuid::new_v4().to_string(),
                json!({"generation":generation,"workstation_id":caller.workstation,"identity":Uuid::new_v4().to_string(),"path":"/tmp/job-worktree","branch":"job-test","base_revision":"0123456789abcdef","clean":true}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
    }

    async fn job(
        &self,
        caller: &Caller,
        project: &str,
        attempt: &str,
        generation: i64,
        reservation: &str,
        renew_for_seconds: i64,
    ) -> JobRegistration {
        let registration = JobRegistration {
            job: Uuid::new_v4().to_string(),
            producer: Uuid::new_v4().to_string(),
            runner: Uuid::new_v4().to_string(),
            reporter: Uuid::new_v4().to_string(),
            proof: secret(),
        };
        let (status, value) = self
            .call(
                caller,
                "POST",
                &format!("/api/v1/projects/{project}/attempts/{attempt}/jobs"),
                &Uuid::new_v4().to_string(),
                json!({"generation":generation,"job_id":registration.job,"producer_id":registration.producer,
                    "runner_instance_id":registration.runner,"workstation_id":caller.workstation,"label":"cargo test",
                    "source_revision":"0123456789abcdef","source_tree":"fedcba9876543210","reservation_id":reservation,
                    "reporter_id":registration.reporter,"reporter_proof":registration.proof,"renew_for_seconds":renew_for_seconds}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["data"]["job"]["state"], "registered");
        assert!(!value.to_string().contains(&registration.proof));
        registration
    }
}

struct JobRegistration {
    job: String,
    producer: String,
    runner: String,
    reporter: String,
    proof: String,
}

impl JobRegistration {
    fn token(&self) -> String {
        format!("acr_{}.{}", self.reporter, self.proof)
    }
}

async fn seed(state: &AppState, human: bool, name: &str) -> Caller {
    let caller = Caller {
        token: secret(),
        session: Uuid::new_v4().to_string(),
        proof: secret(),
        principal: Uuid::new_v4().to_string(),
        credential: Uuid::new_v4().to_string(),
        workstation: format!("build-host-{name}"),
        human,
    };
    sqlx::query(
        "INSERT INTO principals(id,name,kind,role,password_hash,created_at) VALUES(?,?,?,?,?,?)",
    )
    .bind(&caller.principal)
    .bind(name)
    .bind(if human { "human" } else { "agent" })
    .bind(if human { "admin" } else { "agent" })
    .bind(human.then_some("unused-test-password-hash"))
    .bind(state.now())
    .execute(&state.pool)
    .await
    .unwrap();
    if human {
        sqlx::query(
            "INSERT INTO browser_sessions(id,principal_id,token_hash,expires_at) VALUES(?,?,?,?)",
        )
        .bind(&caller.session)
        .bind(&caller.principal)
        .bind(digest(&caller.token))
        .bind(state.now() + 86_400_000)
        .execute(&state.pool)
        .await
        .unwrap();
    } else {
        sqlx::query(
            "INSERT INTO credentials(id,principal_id,token_hash,created_at) VALUES(?,?,?,?)",
        )
        .bind(&caller.credential)
        .bind(&caller.principal)
        .bind(digest(&caller.token))
        .bind(state.now())
        .execute(&state.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO agent_sessions(id,principal_id,credential_id,workstation_id,proof_hash,created_at,capabilities,harness) VALUES(?,?,?,?,?,?,'[]','test')",
        )
        .bind(&caller.session)
        .bind(&caller.principal)
        .bind(&caller.credential)
        .bind(&caller.workstation)
        .bind(digest(&caller.proof))
        .bind(state.now())
        .execute(&state.pool)
        .await
        .unwrap();
    }
    caller
}

async fn call(
    app: Router,
    caller: &Caller,
    method: &str,
    path: &str,
    key: &str,
    body: Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(path)
        .header("Content-Type", "application/json");
    if method != "GET" {
        request = request.header("Idempotency-Key", key);
    }
    if caller.human {
        request = request
            .header("Cookie", format!("coordinator_local={}", caller.token))
            .header("Origin", "http://127.0.0.1:8080")
            .header(
                "X-CSRF-Token",
                digest(&format!("coordinator-browser-csrf-v1:{}", caller.token)),
            );
    } else {
        request = request
            .header("Authorization", format!("Bearer {}", caller.token))
            .header("X-Coordinator-Session", &caller.session)
            .header("X-Coordinator-Session-Proof", &caller.proof);
    }
    response(
        app.oneshot(request.body(Body::from(body.to_string())).unwrap())
            .await
            .unwrap(),
    )
    .await
}

async fn response(response: axum::response::Response) -> (StatusCode, Value) {
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let value = serde_json::from_slice(&bytes)
        .unwrap_or_else(|_| panic!("non-JSON response with status {status}"));
    (status, value)
}

#[tokio::test]
async fn reservations_are_atomic_and_capacity_is_global_across_projects() {
    let fixture = Fixture::new().await;
    let project_a = fixture.project("capacity-a").await;
    let project_b = fixture.project("capacity-b").await;
    let (_, attempt_a, generation_a) = fixture.claimed(&fixture.a, &project_a, "task a").await;
    let (_, attempt_b, generation_b) = fixture.claimed(&fixture.b, &project_b, "task b").await;
    let scarce = fixture.resource("device/gpu-0", 1).await;
    let free = fixture.resource("network/port-1", 1).await;

    let gate = Arc::new(tokio::sync::Barrier::new(2));
    let left = {
        let app = fixture.app.clone();
        let caller = fixture.a.clone();
        let project = project_a.clone();
        let attempt = attempt_a.clone();
        let resource = scarce.clone();
        let gate = gate.clone();
        tokio::spawn(async move {
            gate.wait().await;
            call(
                app,
                &caller,
                "POST",
                &format!("/api/v1/projects/{project}/attempts/{attempt}/reservations"),
                "race-a",
                json!({"generation":generation_a,"items":[{"resource_id":resource,"units":1}]}),
            )
            .await
            .0
        })
    };
    let right = {
        let app = fixture.app.clone();
        let caller = fixture.b.clone();
        let project = project_b.clone();
        let attempt = attempt_b.clone();
        let resource = scarce.clone();
        let gate = gate.clone();
        tokio::spawn(async move {
            gate.wait().await;
            call(
                app,
                &caller,
                "POST",
                &format!("/api/v1/projects/{project}/attempts/{attempt}/reservations"),
                "race-b",
                json!({"generation":generation_b,"items":[{"resource_id":resource,"units":1}]}),
            )
            .await
            .0
        })
    };
    let statuses = [left.await.unwrap(), right.await.unwrap()];
    assert_eq!(statuses.iter().filter(|&&s| s == StatusCode::OK).count(), 1);
    assert_eq!(
        statuses
            .iter()
            .filter(|&&s| s == StatusCode::CONFLICT)
            .count(),
        1
    );

    let (loser, project, attempt, generation) = if statuses[0] == StatusCode::OK {
        (&fixture.b, &project_b, &attempt_b, generation_b)
    } else {
        (&fixture.a, &project_a, &attempt_a, generation_a)
    };
    let (status, error) = fixture
        .reserve(
            loser,
            project,
            attempt,
            generation,
            json!([{"resource_id":free,"units":1},{"resource_id":scarce,"units":1}]),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "resource_unavailable");
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM reservation_items WHERE resource_id=?")
            .bind(&free)
            .fetch_one(&fixture.state.pool)
            .await
            .unwrap(),
        0
    );

    fixture.clock.0.fetch_add(600_000, Ordering::SeqCst);
    let (_, resources) = fixture
        .call(&fixture.admin, "GET", "/api/v1/resources", "", json!({}))
        .await;
    let held = resources["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == scarce)
        .unwrap();
    assert_eq!(held["held_units"], 1);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM reservations WHERE state='held'")
            .fetch_one(&fixture.state.pool)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn resource_trail_lists_reservations_across_projects_newest_first() {
    let fixture = Fixture::new().await;
    let project_a = fixture.project("trail-a").await;
    let project_b = fixture.project("trail-b").await;
    let (_, attempt_a, generation_a) = fixture
        .claimed(&fixture.a, &project_a, "trail task a")
        .await;
    let (_, attempt_b, generation_b) = fixture
        .claimed(&fixture.b, &project_b, "trail task b")
        .await;
    let shared = fixture.resource("device/trail", 5).await;
    let other = fixture.resource("device/other", 5).await;

    let (status, first) = fixture
        .reserve(
            &fixture.a,
            &project_a,
            &attempt_a,
            generation_a,
            json!([{"resource_id":shared,"units":2},{"resource_id":other,"units":1}]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let first = first["data"]["id"].as_str().unwrap().to_owned();
    fixture.clock.0.fetch_add(1_000, Ordering::SeqCst);
    let (status, released) = fixture
        .call(
            &fixture.a,
            "POST",
            &format!("/api/v1/projects/{project_a}/reservations/{first}/release"),
            "trail-release",
            json!({"generation":generation_a,"reason":"bench finished"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{released}");
    fixture.clock.0.fetch_add(1_000, Ordering::SeqCst);
    let (status, second) = fixture
        .reserve(
            &fixture.b,
            &project_b,
            &attempt_b,
            generation_b,
            json!([{"resource_id":shared,"units":1}]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{second}");
    let second = second["data"]["id"].as_str().unwrap().to_owned();
    fixture.clock.0.fetch_add(1_000, Ordering::SeqCst);
    let (status, third) = fixture
        .reserve(
            &fixture.a,
            &project_a,
            &attempt_a,
            generation_a,
            json!([{"resource_id":shared,"units":3}]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{third}");
    let third = third["data"]["id"].as_str().unwrap().to_owned();

    let path = format!("/api/v1/resources/{shared}/reservations");
    let (status, all) = fixture
        .call(&fixture.admin, "GET", &path, "", json!({}))
        .await;
    assert_eq!(status, StatusCode::OK, "{all}");
    let items = all["data"]["items"].as_array().unwrap();
    let ids = items
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, [third.as_str(), second.as_str(), first.as_str()]);
    assert!(all["data"]["next_cursor"].is_null());
    assert_eq!(items[0]["project_name"], "trail-a");
    assert_eq!(items[0]["task_title"], "trail task a");
    assert_eq!(items[1]["project_name"], "trail-b");
    assert_eq!(items[1]["project_id"], project_b);
    assert_eq!(items[1]["task_title"], "trail task b");
    assert_eq!(items[2]["state"], "released");
    assert_eq!(items[2]["release_reason"], "bench finished");
    assert_eq!(items[2]["items"].as_array().unwrap().len(), 2);
    assert!(!all.to_string().contains(&fixture.a.proof));

    let (_, held) = fixture
        .call(
            &fixture.admin,
            "GET",
            &format!("{path}?state=held"),
            "",
            json!({}),
        )
        .await;
    let ids = held["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(ids, [third.as_str(), second.as_str()]);

    let (_, page_one) = fixture
        .call(
            &fixture.admin,
            "GET",
            &format!("{path}?limit=2"),
            "",
            json!({}),
        )
        .await;
    assert_eq!(page_one["data"]["items"].as_array().unwrap().len(), 2);
    let cursor = page_one["data"]["next_cursor"].as_str().unwrap().to_owned();
    let (status, page_two) = fixture
        .call(
            &fixture.admin,
            "GET",
            &format!("{path}?limit=2&cursor={cursor}"),
            "",
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page_two}");
    let items = page_two["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["id"], first);
    assert!(page_two["data"]["next_cursor"].is_null());

    for bad in ["limit=0", "state=released", "cursor=nonsense"] {
        let (status, _) = fixture
            .call(
                &fixture.admin,
                "GET",
                &format!("{path}?{bad}"),
                "",
                json!({}),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}");
    }
    let (status, _) = fixture
        .call(
            &fixture.admin,
            "GET",
            &format!("/api/v1/resources/{}/reservations", Uuid::new_v4()),
            "",
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn resources_can_be_updated_and_deleted_only_by_humans_and_only_when_unheld() {
    let fixture = Fixture::new().await;
    let project = fixture.project("resource-edit").await;
    let (_, attempt, generation) = fixture.claimed(&fixture.a, &project, "holder").await;
    let id = fixture.resource("device/editable", 2).await;
    let path = format!("/api/v1/resources/{id}");
    let key = || Uuid::new_v4().to_string();

    let (status, error) = fixture
        .call(&fixture.a, "PATCH", &path, &key(), json!({"capacity":3}))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
    let (status, error) = fixture
        .call(&fixture.a, "DELETE", &path, &key(), json!({}))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{error}");
    let (status, error) = fixture
        .call(&fixture.admin, "PATCH", &path, &key(), json!({}))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{error}");

    let update = json!({"key":"device/renamed","capacity":4,"description":"changed"});
    let idempotency = key();
    let (status, updated) = fixture
        .call(&fixture.admin, "PATCH", &path, &idempotency, update.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_eq!(updated["data"]["key"], "device/renamed");
    assert_eq!(updated["data"]["capacity"], 4);
    assert_eq!(updated["data"]["description"], "changed");
    let (_, replay) = fixture
        .call(&fixture.admin, "PATCH", &path, &idempotency, update)
        .await;
    assert_eq!(replay["data"], updated["data"]);

    let other = fixture.resource("device/other", 1).await;
    let (status, error) = fixture
        .call(
            &fixture.admin,
            "PATCH",
            &path,
            &key(),
            json!({"key":"device/other"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "resource_exists");

    let (status, reserved) = fixture
        .reserve(
            &fixture.a,
            &project,
            &attempt,
            generation,
            json!([{"resource_id":id,"units":3}]),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{reserved}");
    let (status, error) = fixture
        .call(
            &fixture.admin,
            "PATCH",
            &path,
            &key(),
            json!({"capacity":2}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "resource_capacity_below_holds");
    let (status, error) = fixture
        .call(&fixture.admin, "DELETE", &path, &key(), json!({}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{error}");
    assert_eq!(error["error"]["code"], "resource_in_use");

    let (status, deleted) = fixture
        .call(
            &fixture.admin,
            "DELETE",
            &format!("/api/v1/resources/{other}"),
            &key(),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{deleted}");
    let (_, listed) = fixture
        .call(&fixture.admin, "GET", "/api/v1/resources", "", json!({}))
        .await;
    let ids: Vec<_> = listed["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["id"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(ids, vec![id.clone()]);
    let (status, error) = fixture
        .call(
            &fixture.admin,
            "DELETE",
            &format!("/api/v1/resources/{other}"),
            &key(),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{error}");
}

#[tokio::test]
async fn scoped_reporter_survives_lease_and_session_loss_but_parent_revocation_stops_it() {
    let fixture = Fixture::new().await;
    let project = fixture.project("reporter-auth").await;
    let (_, attempt, generation) = fixture.claimed(&fixture.a, &project, "producer task").await;
    fixture
        .checkout(&fixture.a, &project, &attempt, generation)
        .await;
    let resource = fixture.resource("device/test-runner", 1).await;
    let (_, reservation) = fixture
        .reserve(
            &fixture.a,
            &project,
            &attempt,
            generation,
            json!([{"resource_id":resource,"units":1}]),
        )
        .await;
    let reservation_id = reservation["data"]["id"].as_str().unwrap();
    let registered = fixture
        .job(
            &fixture.a,
            &project,
            &attempt,
            generation,
            reservation_id,
            3600,
        )
        .await;
    let token = registered.token();

    let (status, detail) = fixture
        .reporter(
            &token,
            "GET",
            &format!("/api/v1/reporters/{}", registered.reporter),
            "",
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["data"]["reporter"]["launch_allowed"], true);
    assert!(
        detail["data"]["reporter"]["lease_remaining_ms"]
            .as_i64()
            .unwrap()
            > 0
    );

    let (status, _) = fixture
        .reporter(
            &format!("acr_{}.{}", registered.reporter, secret()),
            "GET",
            &format!("/api/v1/reporters/{}", registered.reporter),
            "",
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = fixture
        .reporter(&token, "GET", "/api/v1/resources", "", json!({}))
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    fixture.clock.0.fetch_add(600_000, Ordering::SeqCst);
    sqlx::query("UPDATE agent_sessions SET closed_at=? WHERE id=?")
        .bind(fixture.state.now())
        .bind(&fixture.a.session)
        .execute(&fixture.state.pool)
        .await
        .unwrap();
    let (_, expired) = fixture
        .reporter(
            &token,
            "GET",
            &format!("/api/v1/reporters/{}", registered.reporter),
            "",
            json!({}),
        )
        .await;
    assert_eq!(expired["data"]["reporter"]["launch_allowed"], false);
    assert_eq!(expired["data"]["reporter"]["lease_remaining_ms"], 0);
    assert_eq!(expired["data"]["reporter"]["observation_authorized"], true);

    let observation = json!({"sequence":1,"producer_id":registered.producer,"state":"running","pid":4123,
        "process_started_at":"linux-proc-start:9911","exit_code":null,"inputs_unchanged":null,"summary":"still running"});
    let path = format!("/api/v1/reporters/{}/observations", registered.reporter);
    let (status, first) = fixture
        .reporter(&token, "POST", &path, "observe-one", observation.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let (status, replay) = fixture
        .reporter(&token, "POST", &path, "observe-replay", observation)
        .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["data"]["replayed"], true);
    assert_eq!(replay["data"]["job"]["observation_freshness"], "fresh");

    let (status, regression) = fixture
        .reporter(
            &token,
            "POST",
            &path,
            "regression",
            json!({"sequence":2,"producer_id":registered.producer,"state":"not_started","pid":null,
                "process_started_at":null,"exit_code":null,"inputs_unchanged":true,"summary":"launch failed"}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{regression}");
    assert_eq!(regression["error"]["code"], "job_already_launched");

    let stored_proof: String = sqlx::query_scalar("SELECT proof_hash FROM reporters WHERE id=?")
        .bind(&registered.reporter)
        .fetch_one(&fixture.state.pool)
        .await
        .unwrap();
    assert_eq!(stored_proof, digest(&registered.proof));
    assert_ne!(stored_proof, registered.proof);
    for value in sqlx::query_scalar::<_, String>(
        "SELECT result_json FROM mutation_receipts UNION ALL SELECT data_json FROM events",
    )
    .fetch_all(&fixture.state.pool)
    .await
    .unwrap()
    {
        assert!(!value.contains(&registered.proof));
    }

    sqlx::query("UPDATE credentials SET revoked_at=? WHERE id=?")
        .bind(fixture.state.now())
        .bind(&fixture.a.credential)
        .execute(&fixture.state.pool)
        .await
        .unwrap();
    assert_eq!(
        fixture
            .reporter(
                &token,
                "POST",
                &path,
                "after-revoke",
                json!({"sequence":2,"producer_id":registered.producer,"state":"unknown","pid":4123,
                    "process_started_at":"linux-proc-start:9911","exit_code":null,"inputs_unchanged":true,"summary":"observer lost"}),
            )
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn reporter_renewal_extends_only_live_parent_ownership() {
    let fixture = Fixture::new().await;
    let project = fixture.project("reporter-renewal").await;
    let (_, attempt, generation) = fixture.claimed(&fixture.a, &project, "renewed job").await;
    fixture
        .checkout(&fixture.a, &project, &attempt, generation)
        .await;
    let resource = fixture.resource("device/renewal", 1).await;
    let (_, reservation) = fixture
        .reserve(
            &fixture.a,
            &project,
            &attempt,
            generation,
            json!([{"resource_id":resource,"units":1}]),
        )
        .await;
    let registered = fixture
        .job(
            &fixture.a,
            &project,
            &attempt,
            generation,
            reservation["data"]["id"].as_str().unwrap(),
            3600,
        )
        .await;
    fixture.clock.0.fetch_add(500_000, Ordering::SeqCst);
    let path = format!("/api/v1/reporters/{}/renew", registered.reporter);
    let (status, renewed) = fixture
        .reporter(
            &registered.token(),
            "POST",
            &path,
            "reporter-renew",
            json!({"generation":generation}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{renewed}");
    assert_eq!(renewed["data"]["lease_remaining_ms"], 600_000);
    fixture.clock.0.fetch_add(10_000, Ordering::SeqCst);
    let (status, replay) = fixture
        .reporter(
            &registered.token(),
            "POST",
            &path,
            "reporter-renew",
            json!({"generation":generation}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["data"]["lease_remaining_ms"], 590_000);
    assert_eq!(replay["data"]["replayed"], true);
}

#[tokio::test]
async fn terminal_observation_allows_release_and_never_releases_automatically() {
    let fixture = Fixture::new().await;
    let project = fixture.project("terminal-release").await;
    let (_, attempt, generation) = fixture.claimed(&fixture.a, &project, "terminal job").await;
    fixture
        .checkout(&fixture.a, &project, &attempt, generation)
        .await;
    let resource = fixture.resource("device/terminal", 1).await;
    let (_, reservation) = fixture
        .reserve(
            &fixture.a,
            &project,
            &attempt,
            generation,
            json!([{"resource_id":resource,"units":1}]),
        )
        .await;
    let reservation_id = reservation["data"]["id"].as_str().unwrap().to_owned();
    let registered = fixture
        .job(
            &fixture.a,
            &project,
            &attempt,
            generation,
            &reservation_id,
            3600,
        )
        .await;
    let path = format!("/api/v1/reporters/{}/observations", registered.reporter);
    let (status, result) = fixture
        .reporter(
            &registered.token(),
            "POST",
            &path,
            "terminal",
            json!({"sequence":1,"producer_id":registered.producer,"state":"succeeded","pid":333,
                "process_started_at":"win-create-time:123","exit_code":0,"inputs_unchanged":true,"summary":"passed"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM reservations WHERE id=?")
            .bind(&reservation_id)
            .fetch_one(&fixture.state.pool)
            .await
            .unwrap(),
        "held"
    );
    assert_eq!(
        fixture
            .reporter(
                &registered.token(),
                "POST",
                &format!("/api/v1/reporters/{}/renew", registered.reporter),
                "renew-terminal",
                json!({"generation":generation}),
            )
            .await
            .0,
        StatusCode::CONFLICT
    );
    let (status, released) = fixture
        .call(
            &fixture.a,
            "POST",
            &format!("/api/v1/projects/{project}/reservations/{reservation_id}/release"),
            "release-reservation",
            json!({"generation":generation,"reason":"terminal result inspected"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{released}");
    assert_eq!(released["data"]["state"], "released");
}

#[tokio::test]
async fn state_wait_observes_an_individual_job_transition() {
    let fixture = Fixture::new().await;
    let project = fixture.project("job-state-wait").await;
    let (_, attempt, generation) = fixture.claimed(&fixture.a, &project, "wait for job").await;
    fixture
        .checkout(&fixture.a, &project, &attempt, generation)
        .await;
    let resource = fixture.resource("job/wait", 1).await;
    let (_, reservation) = fixture
        .reserve(
            &fixture.a,
            &project,
            &attempt,
            generation,
            json!([{"resource_id":resource,"units":1}]),
        )
        .await;
    let registration = fixture
        .job(
            &fixture.a,
            &project,
            &attempt,
            generation,
            reservation["data"]["id"].as_str().unwrap(),
            0,
        )
        .await;
    let (status, observation) = fixture
        .reporter(
            &registration.token(),
            "POST",
            &format!("/api/v1/reporters/{}/observations", registration.reporter),
            "observe-job-running-before-wait",
            json!({"sequence":1,"producer_id":registration.producer,"state":"running","pid":4123,"summary":"still running"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{observation}");
    let (_, detail) = fixture
        .call(
            &fixture.a,
            "GET",
            &format!("/api/v1/projects/{project}/jobs/{}", registration.job),
            "",
            json!({}),
        )
        .await;
    let token = detail["data"]["state_token"].as_str().unwrap().to_owned();
    // Advancing the service clock changes the displayed observation age but
    // must not make an unchanged job appear to have transitioned.
    fixture.clock.0.fetch_add(1, Ordering::SeqCst);
    let timeout_path = format!(
        "/api/v1/projects/{project}/state-wait?target_kind=job&target_id={}&after_state_token={token}&timeout_seconds=1",
        registration.job
    );
    let (status, unchanged) = fixture
        .call(&fixture.a, "GET", &timeout_path, "", json!({}))
        .await;
    assert_eq!(status, StatusCode::OK, "{unchanged}");
    assert_eq!(unchanged["data"]["changed"], false);
    assert_eq!(unchanged["data"]["timed_out"], true);
    let app = fixture.app.clone();
    let caller = fixture.a.clone();
    let path = format!(
        "/api/v1/projects/{project}/state-wait?target_kind=job&target_id={}&after_state_token={token}&timeout_seconds=3",
        registration.job
    );
    let wait = tokio::spawn(async move { call(app, &caller, "GET", &path, "", json!({})).await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let (status, result) = fixture
        .reporter(
            &registration.token(),
            "POST",
            &format!("/api/v1/reporters/{}/observations", registration.reporter),
            "complete-job-for-wait",
            json!({"sequence":2,"producer_id":registration.producer,"state":"succeeded","exit_code":0,"inputs_unchanged":true,"summary":"passed"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (status, changed) = wait.await.unwrap();
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["data"]["changed"], true);
    assert_eq!(changed["data"]["state"]["state"], "succeeded");
}

#[tokio::test]
async fn human_resolution_reconciles_unknown_job_without_rewriting_producer_state() {
    let fixture = Fixture::new().await;
    let project = fixture.project("human-resolution").await;
    let (task, attempt, generation) = fixture.claimed(&fixture.a, &project, "uncertain job").await;
    fixture
        .checkout(&fixture.a, &project, &attempt, generation)
        .await;
    let resource = fixture.resource("device/recovery", 1).await;
    let (_, reservation) = fixture
        .reserve(
            &fixture.a,
            &project,
            &attempt,
            generation,
            json!([{"resource_id":resource,"units":1}]),
        )
        .await;
    let reservation_id = reservation["data"]["id"].as_str().unwrap().to_owned();
    let registered = fixture
        .job(
            &fixture.a,
            &project,
            &attempt,
            generation,
            &reservation_id,
            0,
        )
        .await;
    let (status, denied) = fixture
        .call(
            &fixture.a,
            "POST",
            &format!("/api/v1/projects/{project}/attempts/{attempt}/release"),
            "release-with-hold",
            json!({"generation":generation,"summary":"pause","blocked":false}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{denied}");
    assert_eq!(denied["error"]["code"], "attempt_evidence_unresolved");

    let (status, blocked) = fixture
        .call(
            &fixture.a,
            "POST",
            &format!("/api/v1/projects/{project}/attempts/{attempt}/release"),
            "blocked-with-hold",
            json!({"generation":generation,"summary":"producer state uncertain","blocked":true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{blocked}");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM reservations WHERE id=?")
            .bind(&reservation_id)
            .fetch_one(&fixture.state.pool)
            .await
            .unwrap(),
        "held"
    );

    let (status, resolved) = fixture
        .call(
            &fixture.admin,
            "POST",
            &format!("/api/v1/projects/{project}/reservations/{reservation_id}/resolve"),
            "human-resolution",
            json!({"reason":"physical inspection complete","evidence":"operator verified the isolated runner is powered off"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{resolved}");
    assert_eq!(resolved["data"]["state"], "resolved");
    let (_, detail) = fixture
        .call(
            &fixture.admin,
            "GET",
            &format!("/api/v1/projects/{project}/jobs/{}", registered.job),
            "",
            json!({}),
        )
        .await;
    assert_eq!(detail["data"]["state"], "registered");
    assert!(detail["data"]["reconciled_at"].is_string());
    assert_eq!(
        detail["data"]["reconciliation_evidence"],
        "operator verified the isolated runner is powered off"
    );
    coordinator_server::jobs::ensure_attempt_quiescent(
        &mut fixture.state.pool.acquire().await.unwrap(),
        &project,
        &task,
    )
    .await
    .unwrap();
}

#[tokio::test]
async fn recovery_owner_can_release_an_old_terminal_reservation() {
    let fixture = Fixture::new().await;
    let project = fixture.project("recovery-release").await;
    let (task, attempt, generation) = fixture
        .claimed(&fixture.a, &project, "recover terminal")
        .await;
    fixture
        .checkout(&fixture.a, &project, &attempt, generation)
        .await;
    let resource = fixture.resource("device/recover-terminal", 1).await;
    let (_, reservation) = fixture
        .reserve(
            &fixture.a,
            &project,
            &attempt,
            generation,
            json!([{"resource_id":resource,"units":1}]),
        )
        .await;
    let reservation_id = reservation["data"]["id"].as_str().unwrap().to_owned();
    let registered = fixture
        .job(
            &fixture.a,
            &project,
            &attempt,
            generation,
            &reservation_id,
            0,
        )
        .await;
    fixture
        .reporter(
            &registered.token(),
            "POST",
            &format!(
                "/api/v1/reporters/{}/observations",
                registered.reporter
            ),
            "not-started",
            json!({"sequence":1,"producer_id":registered.producer,"state":"not_started","pid":null,
                "process_started_at":null,"exit_code":null,"inputs_unchanged":true,"summary":"executable missing before launch"}),
        )
        .await;
    fixture.clock.0.fetch_add(600_000, Ordering::SeqCst);
    let (status, ack) = fixture
        .call(
            &fixture.b,
            "POST",
            &format!(
                "/api/v1/sessions/{}/instruction-acknowledgments",
                fixture.b.session
            ),
            "recovery-ack",
            json!({"project_id":project,"policy_revision":1,"instruction_version":INSTRUCTION_VERSION,"sections":[REQUIRED_SECTION]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{ack}");
    let (status, recovery) = fixture
        .call(
            &fixture.b,
            "POST",
            &format!("/api/v1/projects/{project}/claims"),
            "recovery-claim",
            json!({"task_id":task,"expected_task_revision":1,"mode":"recovery","policy_revision":1,"instruction_version":INSTRUCTION_VERSION}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{recovery}");
    let recovery_attempt = recovery["data"]["claim"]["attempt"]["id"].as_str().unwrap();
    let recovery_generation = recovery["data"]["claim"]["attempt"]["generation"]
        .as_i64()
        .unwrap();
    let (status, released) = fixture
        .call(
            &fixture.b,
            "POST",
            &format!("/api/v1/projects/{project}/reservations/{reservation_id}/release"),
            "recovery-release",
            json!({"generation":recovery_generation,"reason":"prelaunch failure verified"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{released}");
    assert_eq!(released["data"]["state"], "released");
    let (status, resolution) = fixture
        .call(
            &fixture.b,
            "POST",
            &format!("/api/v1/projects/{project}/attempts/{recovery_attempt}/recovery-resolution"),
            "recovery-resolution",
            json!({"generation":recovery_generation,"disposition":"restart","summary":"old producer never launched",
                "saved_work_checked":true,"running_jobs_checked":true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{resolution}");
}

#[tokio::test]
async fn reporter_renewal_never_extends_past_the_maximum_attempt_duration() {
    let fixture = Fixture::new().await;
    let project = fixture.project("reporter-cap").await;
    let (_, attempt, generation) = fixture.claimed(&fixture.a, &project, "capped job").await;
    sqlx::query("UPDATE projects SET max_attempt_seconds=900 WHERE id=?")
        .bind(&project)
        .execute(&fixture.state.pool)
        .await
        .unwrap();
    fixture
        .checkout(&fixture.a, &project, &attempt, generation)
        .await;
    let resource = fixture.resource("device/capped", 1).await;
    let units = json!([{"resource_id":resource,"units":1}]);
    let (_, reservation) = fixture
        .reserve(&fixture.a, &project, &attempt, generation, units)
        .await;
    let reservation = reservation["data"]["id"].as_str().unwrap();
    let registered = fixture
        .job(
            &fixture.a,
            &project,
            &attempt,
            generation,
            reservation,
            3600,
        )
        .await;
    let path = format!("/api/v1/reporters/{}/renew", registered.reporter);
    let body = json!({"generation":generation});
    fixture.clock.0.fetch_add(500_000, Ordering::SeqCst);
    let (status, capped) = fixture
        .reporter(&registered.token(), "POST", &path, "capped", body.clone())
        .await;
    assert_eq!(status, StatusCode::OK, "{capped}");
    assert_eq!(capped["data"]["lease_remaining_ms"], 400_000);
    fixture.clock.0.fetch_add(399_000, Ordering::SeqCst);
    let (status, refused) = fixture
        .reporter(&registered.token(), "POST", &path, "past", body)
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "attempt_duration_exceeded");
    let (created, expires): (i64, i64) =
        sqlx::query_as("SELECT created_at,expires_at FROM attempts WHERE id=?")
            .bind(&attempt)
            .fetch_one(&fixture.state.pool)
            .await
            .unwrap();
    assert_eq!(expires - created, 900_000);
}

#[tokio::test]
async fn human_closes_a_job_whose_reporter_is_gone_without_touching_siblings_or_the_reservation() {
    let fixture = Fixture::new().await;
    let project = fixture.project("job-close").await;
    let (_, attempt, generation) = fixture.claimed(&fixture.a, &project, "closing job").await;
    fixture
        .checkout(&fixture.a, &project, &attempt, generation)
        .await;
    let resource = fixture.resource("device/close-runner", 1).await;
    let (_, reservation) = fixture
        .reserve(
            &fixture.a,
            &project,
            &attempt,
            generation,
            json!([{"resource_id":resource,"units":1}]),
        )
        .await;
    let reservation_id = reservation["data"]["id"].as_str().unwrap().to_owned();
    let quiet = fixture
        .job(
            &fixture.a,
            &project,
            &attempt,
            generation,
            &reservation_id,
            3600,
        )
        .await;
    let sibling = fixture
        .job(
            &fixture.a,
            &project,
            &attempt,
            generation,
            &reservation_id,
            3600,
        )
        .await;
    let observe = |registered: &JobRegistration, sequence: i64, key: String| {
        let path = format!("/api/v1/reporters/{}/observations", registered.reporter);
        let token = registered.token();
        let body = json!({"sequence":sequence,"producer_id":registered.producer,"state":"running","pid":4242,"process_started_at":"2026-12-08T00:00:00Z"});
        let fixture = &fixture;
        async move { fixture.reporter(&token, "POST", &path, &key, body).await }
    };
    let close_path = |job: &str| format!("/api/v1/projects/{project}/jobs/{job}/close");
    let body = json!({"reason":"reporter host was decommissioned","evidence":"operator confirmed the runner no longer exists"});
    let job_json = |job: String| {
        let fixture = &fixture;
        let path = format!("/api/v1/projects/{project}/jobs/{job}");
        async move {
            fixture
                .call(&fixture.admin, "GET", &path, "", json!({}))
                .await
                .1["data"]
                .clone()
        }
    };

    // Only a human may close, and a just-registered job is still active.
    let (status, denied) = fixture
        .call(
            &fixture.a,
            "POST",
            &close_path(&quiet.job),
            "agent-close",
            body.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    assert_eq!(denied["error"]["details"]["gate"], "job_close");
    let (status, active) = fixture
        .call(
            &fixture.admin,
            "POST",
            &close_path(&quiet.job),
            "just-registered",
            body.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{active}");
    assert_eq!(active["error"]["code"], "job_reporter_active");
    assert_eq!(
        job_json(quiet.job.clone()).await["reporter"]["active"],
        true
    );
    let (status, missing) = fixture
        .call(
            &fixture.admin,
            "POST",
            &close_path(&Uuid::new_v4().to_string()),
            "missing",
            body.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");

    // A fresh observation keeps the reporter active; 90 s of silence ends it.
    let (status, observed) = observe(&quiet, 1, "quiet-1".into()).await;
    assert_eq!(status, StatusCode::OK, "{observed}");
    fixture.clock.0.fetch_add(90_000, Ordering::SeqCst);
    let (status, active) = fixture
        .call(
            &fixture.admin,
            "POST",
            &close_path(&quiet.job),
            "fresh",
            body.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{active}");
    assert_eq!(active["error"]["code"], "job_reporter_active");
    let (status, observed) = observe(&sibling, 1, "sibling-1".into()).await;
    assert_eq!(status, StatusCode::OK, "{observed}");
    fixture.clock.0.fetch_add(1_000, Ordering::SeqCst);
    assert_eq!(
        job_json(quiet.job.clone()).await["reporter"]["active"],
        false
    );
    assert_eq!(
        job_json(sibling.job.clone()).await["reporter"]["active"],
        true
    );

    let (status, closed) = fixture
        .call(
            &fixture.admin,
            "POST",
            &close_path(&quiet.job),
            "close-quiet",
            body.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{closed}");
    assert_eq!(closed["data"]["state"], "running");
    assert!(closed["data"]["reconciled_at"].is_string());
    assert_eq!(closed["data"]["reconciliation_reason"], body["reason"]);
    assert_eq!(closed["data"]["reconciliation_evidence"], body["evidence"]);
    assert_eq!(closed["data"]["reporter"]["active"], false);
    let (status, replay) = fixture
        .call(
            &fixture.admin,
            "POST",
            &close_path(&quiet.job),
            "close-quiet",
            body.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["data"], closed["data"]);
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE kind='job.closed' AND record_id=? AND data_json LIKE '%reporter host was decommissioned%'",
    )
    .bind(&quiet.job)
    .fetch_one(&fixture.state.pool)
    .await
    .unwrap();
    assert_eq!(events, 1);

    // Siblings and the reservation are unchanged; a second close is refused.
    let untouched = job_json(sibling.job.clone()).await;
    assert!(untouched["reconciled_at"].is_null());
    assert_eq!(untouched["reporter"]["active"], true);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM reservations WHERE id=?")
            .bind(&reservation_id)
            .fetch_one(&fixture.state.pool)
            .await
            .unwrap(),
        "held"
    );
    let (status, again) = fixture
        .call(
            &fixture.admin,
            "POST",
            &close_path(&quiet.job),
            "close-again",
            body.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{again}");
    assert_eq!(again["error"]["code"], "job_not_live");

    // The closed job's reporter can no longer observe; the sibling still blocks release.
    let (status, refused) = observe(&quiet, 2, "quiet-2".into()).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{refused}");
    let release = |key: &'static str| {
        let fixture = &fixture;
        let path = format!("/api/v1/projects/{project}/reservations/{reservation_id}/release");
        let body = json!({"generation":generation,"reason":"finished"});
        async move { fixture.call(&fixture.a, "POST", &path, key, body).await }
    };
    let (status, blocked) = release("release-blocked").await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked}");
    assert_eq!(blocked["error"]["code"], "jobs_still_running");

    // A terminal job cannot be closed; once the sibling ends, the owner releases.
    let terminal = json!({"sequence":2,"producer_id":sibling.producer,"state":"succeeded","exit_code":0,"inputs_unchanged":true});
    let (status, done) = fixture
        .reporter(
            &sibling.token(),
            "POST",
            &format!("/api/v1/reporters/{}/observations", sibling.reporter),
            "sibling-2",
            terminal,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    let (status, terminal_close) = fixture
        .call(
            &fixture.admin,
            "POST",
            &close_path(&sibling.job),
            "close-terminal",
            body.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{terminal_close}");
    assert_eq!(terminal_close["error"]["code"], "job_not_live");
    let (status, released) = release("release-ok").await;
    assert_eq!(status, StatusCode::OK, "{released}");
    assert_eq!(released["data"]["state"], "released");
}

#[tokio::test]
async fn closing_a_job_whose_reporter_expired_unblocks_release_and_idle_rules() {
    let fixture = Fixture::new().await;
    let project = fixture.project("job-close-expired").await;
    let (task, attempt, generation) = fixture
        .claimed(&fixture.a, &project, "expired reporter")
        .await;
    fixture
        .checkout(&fixture.a, &project, &attempt, generation)
        .await;
    let resource = fixture.resource("device/expired-runner", 1).await;
    let (_, reservation) = fixture
        .reserve(
            &fixture.a,
            &project,
            &attempt,
            generation,
            json!([{"resource_id":resource,"units":1}]),
        )
        .await;
    let reservation_id = reservation["data"]["id"].as_str().unwrap().to_owned();
    let registered = fixture
        .job(
            &fixture.a,
            &project,
            &attempt,
            generation,
            &reservation_id,
            0,
        )
        .await;
    // The reporter expires while the job is still inside its first 90 seconds.
    sqlx::query("UPDATE reporters SET expires_at=? WHERE job_id=?")
        .bind(fixture.state.now() - 1)
        .bind(&registered.job)
        .execute(&fixture.state.pool)
        .await
        .unwrap();
    let path = format!("/api/v1/projects/{project}/jobs/{}/close", registered.job);
    let body = json!({"reason":"reporter expired","evidence":"no process found on the runner"});
    let (status, closed) = fixture
        .call(&fixture.admin, "POST", &path, "close-expired", body)
        .await;
    assert_eq!(status, StatusCode::OK, "{closed}");
    assert!(closed["data"]["reconciled_at"].is_string());
    coordinator_server::jobs::ensure_attempt_quiescent(
        &mut fixture.state.pool.acquire().await.unwrap(),
        &project,
        &task,
    )
    .await
    .unwrap_err();
    let (status, released) = fixture
        .call(
            &fixture.a,
            "POST",
            &format!("/api/v1/projects/{project}/reservations/{reservation_id}/release"),
            "release-after-close",
            json!({"generation":generation,"reason":"finished"}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{released}");
    coordinator_server::jobs::ensure_attempt_quiescent(
        &mut fixture.state.pool.acquire().await.unwrap(),
        &project,
        &task,
    )
    .await
    .unwrap();
}
