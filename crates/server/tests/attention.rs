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

const DAY: i64 = 86_400_000;
const HOUR: i64 = 3_600_000;

#[derive(Clone)]
struct Caller {
    token: String,
    session: String,
    proof: String,
    principal: String,
    _credential: String,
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
    integrator: Caller,
    canary: Caller,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::open(Config {
            database_path: dir.path().join("attention.sqlite3"),
            public_origin: "http://127.0.0.1:8080".into(),
            allow_insecure_loopback: true,
            canary_principals: vec!["attention-canary".into()],
            // Both limits at the same size keeps the tests of one limit short; the tests of
            // the two apart and of their defaults set their own.
            supervisor_task_weekly_budget: BUDGET as i64,
            ..Config::default()
        })
        .await
        .unwrap();
        let clock = Arc::new(TestClock(AtomicI64::new(1_800_000_000_000)));
        state.clock = clock.clone();
        let admin = seed(&state, true, "attention-admin").await;
        let a = seed(&state, false, "attention-a").await;
        let b = seed(&state, false, "attention-b").await;
        let integrator = seed(&state, false, "attention-integrator").await;
        let canary = seed(&state, false, "attention-canary").await;
        sqlx::query("UPDATE credentials SET class='integrator' WHERE id=?")
            .bind(&integrator._credential)
            .execute(&state.pool)
            .await
            .unwrap();
        Self {
            app: router(state.clone()),
            state,
            clock,
            _dir: dir,
            admin,
            a,
            b,
            integrator,
            canary,
        }
    }

    async fn call(
        &self,
        caller: &Caller,
        method: &str,
        path: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        call(
            self.app.clone(),
            caller,
            method,
            path,
            &Uuid::new_v4().to_string(),
            body,
        )
        .await
    }

    async fn ok(&self, caller: &Caller, method: &str, path: &str, body: Value) -> Value {
        let (status, value) = self.call(caller, method, path, body).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        value["data"].clone()
    }

    async fn project(&self, name: &str) -> String {
        let created = self
            .ok(
                &self.admin,
                "POST",
                "/api/v1/projects",
                json!({"name":name,"repository_url":format!("https://example.test/{name}.git"),"target_branch":"main"}),
            )
            .await;
        let project = created["id"].as_str().unwrap().to_owned();
        sqlx::query("UPDATE projects SET integration_owner='integrator' WHERE id=?")
            .bind(&project)
            .execute(&self.state.pool)
            .await
            .unwrap();
        project
    }

    async fn task(&self, project: &str, title: &str) -> Value {
        self.ok(
            &self.a,
            "POST",
            &format!("/api/v1/projects/{project}/tasks"),
            json!({"title":title,"description":"attention budget","acceptance_criteria":["done"],"kind":"general"}),
        )
        .await
    }

    async fn ack(&self, caller: &Caller, project: &str) {
        self.ok(
            caller,
            "POST",
            &format!(
                "/api/v1/sessions/{}/instruction-acknowledgments",
                caller.session
            ),
            json!({"project_id":project,"policy_revision":self.policy(project).await,
                "instruction_version":coordinator_core::INSTRUCTION_VERSION,
                "sections":[coordinator_core::REQUIRED_SECTION]}),
        )
        .await;
    }

    async fn policy(&self, project: &str) -> i64 {
        sqlx::query_scalar("SELECT policy_revision FROM projects WHERE id=?")
            .bind(project)
            .fetch_one(&self.state.pool)
            .await
            .unwrap()
    }

    async fn next(&self, caller: &Caller, project: &str) -> Value {
        self.ok(
            caller,
            "GET",
            &format!("/api/v1/projects/{project}/next?role=implementer"),
            Value::Null,
        )
        .await
    }

    /// Claims whatever `next` offers and returns the claimed attempt.
    async fn claim_offered(&self, caller: &Caller, project: &str) -> Value {
        self.ack(caller, project).await;
        let offered = self.next(caller, project).await;
        let call = &offered["action"]["call"];
        let claimed = self
            .ok(
                caller,
                "POST",
                call["path"].as_str().unwrap(),
                call["body"].clone(),
            )
            .await;
        claimed["claim"]["attempt"].clone()
    }

    async fn release(&self, caller: &Caller, project: &str, attempt: &Value) {
        self.ok(
            caller,
            "POST",
            &format!(
                "/api/v1/projects/{project}/attempts/{}/release",
                attempt["id"].as_str().unwrap()
            ),
            json!({"generation":attempt["generation"],"summary":"Could not make progress"}),
        )
        .await;
    }

    async fn digest(&self, project: &str) -> Value {
        self.ok(
            &self.a,
            "GET",
            &format!("/api/v1/projects/{project}/digest"),
            Value::Null,
        )
        .await
    }

    async fn decision_body(&self, project: &str, task: &Value, reversible: bool) -> Value {
        json!({"question":"Rename the flag?","options":["Rename","Keep"],
            "rationale":"Either is easy to undo","required_actor":"human",
            "affected_tasks":[{"task_id":task["id"],"task_revision":task["revision"]}],
            "policy_revision":self.policy(project).await,"environment":"test",
            "conditions":"Nothing ships before review","recommendation":"Rename",
            "reversible":reversible})
    }

    /// A decision a human opened: only a human may make one both reversible
    /// and human-required.
    async fn reversible_decision(&self, project: &str, task: &Value, reversible: bool) -> Value {
        let body = self.decision_body(project, task, reversible).await;
        self.ok(
            &self.admin,
            "POST",
            &format!("/api/v1/projects/{project}/decisions"),
            body,
        )
        .await
    }
}

#[tokio::test]
async fn an_unanswered_reversible_decision_proceeds_after_a_day_and_is_in_the_digest() {
    let f = Fixture::new().await;
    let p = f.project("attention-decision").await;
    let task = f.task(&p, "Rename the flag").await;
    let decision = f.reversible_decision(&p, &task, true).await;
    let irreversible = f.reversible_decision(&p, &task, false).await;
    assert_eq!(decision["recommendation"], "Rename");
    assert_eq!(decision["status"], "pending");
    assert!(
        f.next(&f.a, &p).await["action"].is_null(),
        "blocked while pending"
    );

    f.clock.0.fetch_add(DAY - 1, Ordering::SeqCst);
    let early = coordinator_server::attention::sweep_timed_out_decisions(&f.state)
        .await
        .unwrap();
    assert!(early.is_empty(), "{early:?}");
    let digest = f.digest(&p).await;
    assert_eq!(
        digest["pending_reversible_decisions"][0]["decision_id"],
        decision["id"]
    );
    assert_eq!(digest["proceeded_decisions"], json!([]));

    f.clock.0.fetch_add(1, Ordering::SeqCst);
    let swept = coordinator_server::attention::sweep_timed_out_decisions(&f.state)
        .await
        .unwrap();
    assert_eq!(swept, vec![decision["id"].as_str().unwrap().to_owned()]);
    let swept_again = coordinator_server::attention::sweep_timed_out_decisions(&f.state)
        .await
        .unwrap();
    assert!(swept_again.is_empty());

    let path = |d: &Value| {
        format!(
            "/api/v1/projects/{p}/decisions/{}",
            d["id"].as_str().unwrap()
        )
    };
    let answered = f.ok(&f.a, "GET", &path(&decision), Value::Null).await;
    assert_eq!(answered["status"], "allowed", "{answered}");
    assert_eq!(answered["answer"]["answer"], "Rename");
    assert_eq!(answered["answer"]["timed_out"], true);
    let still_open = f.ok(&f.a, "GET", &path(&irreversible), Value::Null).await;
    assert_eq!(
        still_open["status"], "pending",
        "an irreversible decision never times out"
    );

    let digest = f.digest(&p).await;
    let listed = &digest["proceeded_decisions"][0];
    assert_eq!(listed["decision_id"], decision["id"], "{digest}");
    assert_eq!(listed["proceeded_with"], "Rename");
    assert_eq!(listed["affected_task_ids"][0], task["id"]);
    assert_eq!(
        listed["affected_tasks"],
        json!([{"task_id": task["id"], "title": "Rename the flag"}]),
        "{digest}"
    );
    assert_eq!(digest["pending_reversible_decisions"], json!([]));
}

#[tokio::test]
async fn an_agent_cannot_open_a_reversible_human_decision_but_a_human_can() {
    let f = Fixture::new().await;
    let p = f.project("attention-agent-reversible").await;
    let task = f.task(&p, "Rename the flag").await;
    let path = format!("/api/v1/projects/{p}/decisions");

    let body = f.decision_body(&p, &task, true).await;
    let (status, refused) = f.call(&f.a, "POST", &path, body.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

    let mut either = body.clone();
    either["required_actor"] = json!("either");
    f.ok(&f.a, "POST", &path, either).await;
    let mut irreversible = body.clone();
    irreversible["reversible"] = json!(false);
    f.ok(&f.a, "POST", &path, irreversible).await;

    let human = f.ok(&f.admin, "POST", &path, body).await;
    assert_eq!(human["reversible"], true);
    assert_eq!(human["required_actor"], "human");

    let reopen = json!({"expected_generation":1,"rationale":"Scope looked stale",
        "affected_tasks":[{"task_id":task["id"],"task_revision":task["revision"]}],
        "policy_revision":f.policy(&p).await,"environment":"test",
        "conditions":"Nothing ships before review"});
    let reopen_path = format!("{path}/{}/reopen", human["id"].as_str().unwrap());
    let (status, refused) = f.call(&f.a, "POST", &reopen_path, reopen.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    let reopened = f.ok(&f.admin, "POST", &reopen_path, reopen).await;
    assert_eq!(reopened["generation"], 2);
}

#[tokio::test]
async fn the_sweep_skips_a_human_decision_an_agent_opened() {
    let f = Fixture::new().await;
    let p = f.project("attention-sweep-skip").await;
    let task = f.task(&p, "Rename the flag").await;
    let human = f.reversible_decision(&p, &task, true).await;
    let agent_made = f.reversible_decision(&p, &task, true).await;
    // Rows from before the service refused this: the cycle was opened by an
    // agent, as when an agent created or last reopened the decision.
    sqlx::query("DROP TRIGGER decision_cycles_immutable_update")
        .execute(&f.state.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE decision_cycles SET opened_by=? WHERE decision_id=?")
        .bind(&f.a.principal)
        .bind(agent_made["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();

    f.clock.0.fetch_add(DAY, Ordering::SeqCst);
    let digest = f.digest(&p).await;
    let pending = digest["pending_reversible_decisions"].as_array().unwrap();
    assert_eq!(pending.len(), 1, "{digest}");
    assert_eq!(pending[0]["decision_id"], human["id"]);
    let swept = coordinator_server::attention::sweep_timed_out_decisions(&f.state)
        .await
        .unwrap();
    assert_eq!(swept, vec![human["id"].as_str().unwrap().to_owned()]);
    let skipped = f
        .ok(
            &f.a,
            "GET",
            &format!(
                "/api/v1/projects/{p}/decisions/{}",
                agent_made["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
    assert_eq!(skipped["status"], "pending", "{skipped}");
}

#[tokio::test]
async fn a_reversible_decision_needs_a_recommendation_among_its_options() {
    let f = Fixture::new().await;
    let p = f.project("attention-validation").await;
    let task = f.task(&p, "Rename the flag").await;
    for (recommendation, reversible) in [(Value::Null, true), (json!("Elsewhere"), false)] {
        let (status, value) = f
            .call(
                &f.a,
                "POST",
                &format!("/api/v1/projects/{p}/decisions"),
                json!({"question":"Rename the flag?","options":["Rename","Keep"],
                    "rationale":"Either is easy to undo","required_actor":"human",
                    "affected_tasks":[{"task_id":task["id"],"task_revision":task["revision"]}],
                    "policy_revision":f.policy(&p).await,"recommendation":recommendation,
                    "reversible":reversible}),
            )
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    }
}

#[tokio::test]
async fn a_task_that_keeps_ending_without_a_submission_counts_as_a_human_intervention() {
    let f = Fixture::new().await;
    let p = f.project("attention-stall").await;
    f.task(&p, "Stubborn task").await;
    assert_eq!(f.digest(&p).await["hri"]["count"], 0);
    for round in 0..3 {
        let claimant = if round % 2 == 0 { &f.a } else { &f.b };
        let attempt = f.claim_offered(claimant, &p).await;
        f.release(claimant, &p, &attempt).await;
        let hri = f.digest(&p).await["hri"].clone();
        assert_eq!(
            hri["count"],
            if round < 2 { 0 } else { 1 },
            "round {round}: {hri}"
        );
    }
    let hri = f.digest(&p).await["hri"].clone();
    assert_eq!(hri["stalled_tasks"], 1);
    assert_eq!(hri["items"][0]["code"], "stalled_task", "{hri}");
    assert_eq!(hri["items"][0]["rule"], "repeated_attempt_failures");
    assert_eq!(hri["items"][0]["title"], "Stubborn task");
    assert!(hri["items"][0]["task_id"].is_string(), "{hri}");
    assert_eq!(hri["stalled_queue"], 0);
}

#[tokio::test]
async fn an_idle_queue_with_ready_work_counts_as_a_stall_after_the_threshold() {
    let f = Fixture::new().await;
    let p = f.project("attention-idle").await;
    f.task(&p, "Nobody claims this").await;
    f.clock.0.fetch_add(6 * HOUR, Ordering::SeqCst);
    let hri = f.digest(&p).await["hri"].clone();
    assert_eq!(
        hri["count"], 0,
        "exactly the threshold is not yet a stall: {hri}"
    );
    f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    let hri = f.digest(&p).await["hri"].clone();
    assert_eq!(hri["count"], 1, "{hri}");
    assert_eq!(hri["stalled_queue"], 1);
    assert_eq!(hri["stalled_tasks"], 0);
    let item = &hri["items"][0];
    assert_eq!(item["code"], "stalled_queue");
    assert_eq!(item["rule"], "no_progress");
    assert_eq!(item["ready_tasks"], 1);
    assert_eq!(item["idle_hours"], 7);
    assert_eq!(item["threshold_hours"], 6);
}

impl Fixture {
    async fn mark_human_delivered(&self, project: &str, task: &Value, on: bool) {
        self.ok(
            &self.admin,
            "POST",
            &format!(
                "/api/v1/projects/{project}/tasks/{}/human-delivery",
                task["id"].as_str().unwrap()
            ),
            json!({"expected_revision":task["revision"],"human_delivered":on,"reason":"Delivered by hand"}),
        )
        .await;
    }

    async fn answer_decision(&self, project: &str, decision: &Value, disposition: &str) {
        self.ok(
            &self.admin,
            "POST",
            &format!(
                "/api/v1/projects/{project}/decisions/{}/answer",
                decision["id"].as_str().unwrap()
            ),
            json!({"expected_generation":decision["generation"],"disposition":disposition,
                "answer":"Rename","rationale":"Exact scope verified","conditions_confirmed":true}),
        )
        .await;
    }

    /// The digest's stalled-queue item for `project`, once the idle queue has
    /// outlived the threshold.
    async fn stall_item(&self, project: &str) -> Option<Value> {
        let hri = self.digest(project).await["hri"].clone();
        assert_eq!(
            hri["count"], hri["stalled_queue"],
            "only the queue rule can fire here: {hri}"
        );
        hri["items"].as_array().unwrap().first().cloned()
    }
}

#[tokio::test]
async fn a_human_delivered_task_is_not_ready_work_for_the_stall_rule() {
    let f = Fixture::new().await;
    let p = f.project("attention-stall-human").await;
    let task = f.task(&p, "Delivered by a human").await;
    f.mark_human_delivered(&p, &task, true).await;
    f.clock.0.fetch_add(7 * HOUR, Ordering::SeqCst);
    assert_eq!(f.stall_item(&p).await, None);
    let task = f.read_task(&f.admin, &p, &task).await;
    f.mark_human_delivered(&p, &task, false).await;
    let item = f.stall_item(&p).await.expect("the unmarked task stalls");
    assert_eq!(item["code"], "stalled_queue");
    assert_eq!(item["ready_tasks"], 1);
}

#[tokio::test]
async fn a_decision_gated_task_is_not_ready_work_until_the_decision_is_allowed() {
    for disposition in [None, Some("deny"), Some("defer"), Some("allow")] {
        let f = Fixture::new().await;
        let p = f.project("attention-stall-decision").await;
        let task = f.task(&p, "Needs a decision").await;
        let decision = f.reversible_decision(&p, &task, false).await;
        if let Some(disposition) = disposition {
            f.answer_decision(&p, &decision, disposition).await;
        }
        f.clock.0.fetch_add(7 * HOUR, Ordering::SeqCst);
        let item = f.stall_item(&p).await;
        if disposition == Some("allow") {
            let item = item.expect("an allowed decision releases the task");
            assert_eq!(item["ready_tasks"], 1, "{item}");
        } else {
            assert_eq!(item, None, "{disposition:?}");
        }
    }
}

#[tokio::test]
async fn an_objective_with_an_unfinished_required_child_is_not_ready_work_for_the_stall_rule() {
    let f = Fixture::new().await;
    let p = f.project("attention-stall-objective").await;
    let child = f.task(&p, "Required child").await;
    f.mark_human_delivered(&p, &child, true).await;
    f.ok(
        &f.admin,
        "POST",
        &format!("/api/v1/projects/{p}/objectives"),
        json!({"title":"Objective","description":"Group the child","acceptance_criteria":["Done"],
            "priority":2,"children":[{"task_id":child["id"],"required":true}],"planned":false}),
    )
    .await;
    f.clock.0.fetch_add(7 * HOUR, Ordering::SeqCst);
    assert_eq!(f.stall_item(&p).await, None);
    sqlx::query("UPDATE tasks SET lifecycle='done' WHERE id=?")
        .bind(child["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();
    let item = f.stall_item(&p).await.expect("the objective is ready");
    assert_eq!(item["ready_tasks"], 1, "{item}");
}

#[tokio::test]
async fn the_stall_rule_counts_only_claimable_work_in_a_mixed_project() {
    let f = Fixture::new().await;
    let p = f.project("attention-stall-mixed").await;
    let delivered = f.task(&p, "Delivered by a human").await;
    f.mark_human_delivered(&p, &delivered, true).await;
    let gated = f.task(&p, "Needs a decision").await;
    f.reversible_decision(&p, &gated, false).await;
    f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    let claimable_at = f.now();
    f.task(&p, "Claimable").await;
    f.clock.0.fetch_add(6 * HOUR + 1, Ordering::SeqCst);
    let item = f.stall_item(&p).await.expect("the claimable task stalls");
    assert_eq!(item["ready_tasks"], 1, "{item}");
    assert_eq!(
        item["stalled_since"],
        coordinator_core::timestamp(claimable_at)
    );
}

#[tokio::test]
async fn a_planned_task_admitted_late_is_not_stalled_for_the_time_it_was_planned() {
    let f = Fixture::new().await;
    let p = f.project("attention-admitted-late").await;
    let planned = f
        .create_task(
            &f.admin,
            &p,
            "Parked then admitted",
            json!({"planned":true}),
        )
        .await;
    assert_eq!(planned["lifecycle"], "planned");
    // Planned work is not ready work, however long it waits.
    f.clock.0.fetch_add(10 * HOUR, Ordering::SeqCst);
    assert_eq!(f.digest(&p).await["hri"]["count"], 0);
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}",
        planned["id"].as_str().unwrap()
    );
    let admitted = f
        .ok(
            &f.admin,
            "PATCH",
            &path,
            json!({"expected_revision":planned["revision"],"title":"Parked then admitted",
                "description":"","acceptance_criteria":["done"],"priority":2,
                "depends_on":[],"planned":false}),
        )
        .await;
    assert_eq!(admitted["lifecycle"], "open", "{admitted}");
    // Ten hours after creation but not a moment after admission: not stalled.
    let hri = f.digest(&p).await["hri"].clone();
    assert_eq!(hri["count"], 0, "{hri}");
    f.clock.0.fetch_add(6 * HOUR, Ordering::SeqCst);
    let hri = f.digest(&p).await["hri"].clone();
    assert_eq!(
        hri["count"], 0,
        "exactly the threshold after admission: {hri}"
    );
    f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    let hri = f.digest(&p).await["hri"].clone();
    assert_eq!(hri["count"], 1, "{hri}");
    assert_eq!(hri["items"][0]["code"], "stalled_queue");
    assert_eq!(hri["items"][0]["idle_hours"], 7);
}

#[tokio::test]
async fn the_opened_at_migration_backfills_from_revisions_else_created_at() {
    let f = Fixture::new().await;
    let p = f.project("attention-opened-backfill").await;
    let open = f.task(&p, "Created open").await;
    let planned = f
        .create_task(&f.admin, &p, "Created planned", json!({"planned":true}))
        .await;
    let still_planned = f
        .create_task(&f.admin, &p, "Still planned", json!({"planned":true}))
        .await;
    f.clock.0.fetch_add(3 * HOUR, Ordering::SeqCst);
    let admitted_ms = f.clock.0.load(Ordering::SeqCst);
    f.ok(
        &f.admin,
        "PATCH",
        &format!(
            "/api/v1/projects/{p}/tasks/{}",
            planned["id"].as_str().unwrap()
        ),
        json!({"expected_revision":planned["revision"],"title":"Created planned","description":"",
            "acceptance_criteria":["done"],"priority":2,"depends_on":[],"planned":false}),
    )
    .await;
    // A task that never had an open revision falls back to its creation time.
    sqlx::query("INSERT INTO tasks(id,project_id,title,description,acceptance_json,kind,priority,lifecycle,created_at,ready_since) VALUES('no-revisions',?,'Done','','[]','general',2,'done',12345,12345)")
        .bind(&p)
        .execute(&f.state.pool)
        .await
        .unwrap();
    // Re-run the migration against rows that predate the column.
    let mut connection = f.state.pool.acquire().await.unwrap();
    sqlx::query("ALTER TABLE tasks DROP COLUMN opened_at")
        .execute(&mut *connection)
        .await
        .unwrap();
    sqlx::raw_sql(include_str!("../migrations/0049_task_opened_at.sql"))
        .execute(&mut *connection)
        .await
        .unwrap();
    drop(connection);
    let opened = |id: String| {
        let pool = f.state.pool.clone();
        async move {
            sqlx::query_scalar::<_, Option<i64>>("SELECT opened_at FROM tasks WHERE id=?")
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
        }
    };
    let created = 1_800_000_000_000;
    assert_eq!(
        opened(open["id"].as_str().unwrap().into()).await,
        Some(created)
    );
    assert_eq!(
        opened(planned["id"].as_str().unwrap().into()).await,
        Some(admitted_ms)
    );
    assert_eq!(
        opened(still_planned["id"].as_str().unwrap().into()).await,
        None
    );
    assert_eq!(opened("no-revisions".into()).await, Some(12345));
}

#[tokio::test]
async fn quiet_hours_do_not_count_toward_the_stall_clock() {
    let f = Fixture::new().await;
    let p = f.project("attention-quiet").await;
    f.task(&p, "Waits overnight").await;
    // The fixture clock sits at 08:00 UTC; the 7 hours since then are 08:00-15:00.
    f.clock.0.fetch_add(7 * HOUR, Ordering::SeqCst);
    let mut state = f.state.clone();
    state.config.quiet_hours = Some("8-12".parse().unwrap());
    let app = router(state);
    let digest = |app: Router| {
        let caller = f.a.clone();
        let path = format!("/api/v1/projects/{p}/digest");
        async move {
            let (status, value) = call(
                app,
                &caller,
                "GET",
                &path,
                &Uuid::new_v4().to_string(),
                Value::Null,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{value}");
            value["data"]["hri"].clone()
        }
    };
    // Four of those hours are quiet, leaving three.
    assert_eq!(digest(app.clone()).await["count"], 0);
    f.clock.0.fetch_add(4 * HOUR, Ordering::SeqCst);
    let hri = digest(app).await;
    assert_eq!(hri["count"], 1, "{hri}");
    assert_eq!(hri["items"][0]["idle_hours"], 7);
}

#[tokio::test]
async fn an_empty_queue_is_not_a_stall() {
    let f = Fixture::new().await;
    let p = f.project("attention-empty").await;
    f.clock.0.fetch_add(2 * DAY, Ordering::SeqCst);
    let hri = f.digest(&p).await["hri"].clone();
    assert_eq!(hri["count"], 0, "{hri}");
    // A task somebody owns is not ready work either.
    f.task(&p, "Being worked").await;
    f.claim_offered(&f.a, &p).await;
    f.clock.0.fetch_add(2 * DAY, Ordering::SeqCst);
    let hri = f.digest(&p).await["hri"].clone();
    assert_eq!(hri["count"], 0, "{hri}");
}

#[tokio::test]
async fn recent_progress_keeps_a_queue_with_ready_work_from_stalling() {
    let f = Fixture::new().await;
    let p = f.project("attention-progress").await;
    f.task(&p, "First").await;
    f.task(&p, "Second").await;
    f.clock.0.fetch_add(7 * HOUR, Ordering::SeqCst);
    assert_eq!(f.digest(&p).await["hri"]["count"], 1);
    // A claim is progress, even though the other task is still waiting.
    f.claim_offered(&f.a, &p).await;
    assert_eq!(f.digest(&p).await["hri"]["count"], 0);
    f.clock.0.fetch_add(5 * HOUR, Ordering::SeqCst);
    assert_eq!(f.digest(&p).await["hri"]["count"], 0);
    f.clock.0.fetch_add(2 * HOUR, Ordering::SeqCst);
    let hri = f.digest(&p).await["hri"].clone();
    assert_eq!(hri["count"], 1, "{hri}");
    assert_eq!(hri["items"][0]["rule"], "no_progress");
}

#[tokio::test]
async fn next_skips_a_task_whose_paths_overlap_a_recent_human_change() {
    let f = Fixture::new().await;
    let p = f.project("attention-overlap").await;
    let touched = f.task(&p, "Touch the server").await;
    let elsewhere = f.task(&p, "Touch the docs").await;
    let paths = |task: &Value| {
        format!(
            "/api/v1/projects/{p}/tasks/{}/paths",
            task["id"].as_str().unwrap()
        )
    };
    f.ok(
        &f.a,
        "POST",
        &paths(&touched),
        json!({"paths":["crates/server/"]}),
    )
    .await;
    f.ok(
        &f.a,
        "POST",
        &paths(&elsewhere),
        json!({"paths":["book/src/docs"]}),
    )
    .await;
    sqlx::query("UPDATE tasks SET ready_since=ready_since-1000 WHERE id=?")
        .bind(touched["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();
    f.ack(&f.b, &p).await;
    // The older task is offered first until a human change lands on its paths.
    assert_eq!(f.next(&f.b, &p).await["action"]["task_id"], touched["id"]);

    let ships = format!("/api/v1/projects/{p}/integrator/human-ships");
    let ship = json!({"commit":"abcdef1234","files":["crates/server/src/next.rs"]});
    let (status, _) = f.call(&f.admin, "POST", &ships, ship.clone()).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "only the integrator records human ships"
    );
    let (status, _) = f.call(&f.a, "POST", &ships, ship.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let recorded = f.ok(&f.integrator, "POST", &ships, ship).await;
    assert_eq!(recorded["recorded_files"], 1);

    let offered = f.next(&f.b, &p).await;
    assert_eq!(offered["action"]["task_id"], elsewhere["id"], "{offered}");
    assert_eq!(offered["skipped"]["path_overlap"], 1, "{offered}");

    f.clock.0.fetch_add(DAY, Ordering::SeqCst);
    let later = f.next(&f.b, &p).await;
    assert_eq!(
        later["action"]["task_id"], touched["id"],
        "the hold lasts 24 hours: {later}"
    );
}

/// A request with no credentials, as a mail client's browser makes it.
async fn anonymous(
    app: &Router,
    method: &str,
    path: &str,
    form: Option<&str>,
) -> (StatusCode, String) {
    let mut request = Request::builder().method(method).uri(path);
    if form.is_some() {
        request = request.header("content-type", "application/x-www-form-urlencoded");
    }
    let response = app
        .clone()
        .oneshot(
            request
                .body(Body::from(form.unwrap_or_default().to_owned()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, String::from_utf8(bytes.to_vec()).unwrap())
}

/// The ack link the digest hands `caller` when asked for one: path and token,
/// or `None` when it comes without a link.
async fn ack_link_for(f: &Fixture, caller: &Caller, project: &str) -> Option<(String, String)> {
    let digest = f
        .ok(
            caller,
            "GET",
            &format!("/api/v1/projects/{project}/digest?ack_link=true"),
            Value::Null,
        )
        .await;
    assert!(digest["window_hours"].is_number(), "{digest}");
    let url = digest["ack_link"]["url"].as_str()?.to_owned();
    let url = url.strip_prefix("http://127.0.0.1:8080").unwrap();
    let (path, token) = url.split_once("?token=").unwrap();
    Some((path.to_owned(), token.to_owned()))
}

/// An ack link minted by the human administrator.
async fn ack_link(f: &Fixture, project: &str) -> (String, String) {
    ack_link_for(f, &f.admin, project).await.unwrap()
}

/// The principal and mint record of the project's last read.
async fn read_record(f: &Fixture, project: &str) -> (String, Option<String>) {
    sqlx::query_as("SELECT read_via,minted_by FROM digest_reads WHERE project_id=?")
        .bind(project)
        .fetch_one(&f.state.pool)
        .await
        .unwrap()
}

async fn designate_sender(f: &Fixture, project: &str, principal: Value) -> (StatusCode, Value) {
    f.call(
        &f.admin,
        "POST",
        &format!("/api/v1/projects/{project}/digest/sender"),
        json!({"principal_id":principal}),
    )
    .await
}

#[tokio::test]
async fn a_human_opening_the_digest_records_the_read_and_an_agent_cannot() {
    let f = Fixture::new().await;
    let p = f.project("digest-read").await;
    assert_eq!(f.digest(&p).await["last_read_at"], Value::Null);
    assert_eq!(f.digest(&p).await["ack_link"], Value::Null);

    let path = format!("/api/v1/projects/{p}/digest/read");
    let (status, refused) = f.call(&f.a, "POST", &path, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(f.digest(&p).await["last_read_at"], Value::Null);

    let read = f.ok(&f.admin, "POST", &path, json!({})).await;
    let now = coordinator_core::timestamp(f.clock.0.load(Ordering::SeqCst));
    assert_eq!(read["last_read_at"], now);
    assert_eq!(f.digest(&p).await["last_read_at"], now);

    f.clock.0.fetch_add(2 * HOUR, Ordering::SeqCst);
    f.ok(&f.admin, "POST", &path, json!({})).await;
    let later = coordinator_core::timestamp(f.clock.0.load(Ordering::SeqCst));
    assert_eq!(f.digest(&p).await["last_read_at"], later);
}

#[tokio::test]
async fn the_signed_ack_link_records_a_read_without_any_credential() {
    let f = Fixture::new().await;
    let p = f.project("digest-ack").await;
    let (path, token) = ack_link(&f, &p).await;
    assert_eq!(path, format!("/api/v1/projects/{p}/digest/ack"));

    // Opening the link only shows a button; a link preview records nothing.
    let (status, page) = anonymous(&f.app, "GET", &format!("{path}?token={token}"), None).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert!(page.contains("I read this"), "{page}");
    assert_eq!(f.digest(&p).await["last_read_at"], Value::Null);

    let (status, done) = anonymous(&f.app, "POST", &path, Some(&format!("token={token}"))).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    let now = coordinator_core::timestamp(f.clock.0.load(Ordering::SeqCst));
    assert_eq!(f.digest(&p).await["last_read_at"], now);
    let (via, minted_by) = read_record(&f, &p).await;
    assert_eq!(via, "ack_link");
    assert_eq!(minted_by.as_deref(), Some(f.admin.principal.as_str()));
}

#[tokio::test]
async fn only_a_human_or_the_designated_sender_gets_an_ack_link() {
    let f = Fixture::new().await;
    let p = f.project("digest-sender").await;

    // An ordinary agent asking for a link gets the digest without one, and so
    // does a second agent while another is designated.
    assert_eq!(ack_link_for(&f, &f.a, &p).await, None);
    assert_eq!(f.digest(&p).await["digest_sender"], Value::Null);

    // Agents cannot designate themselves or anyone else.
    let (status, refused) = f
        .call(
            &f.a,
            "POST",
            &format!("/api/v1/projects/{p}/digest/sender"),
            json!({"principal_id":f.a.principal}),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(ack_link_for(&f, &f.a, &p).await, None);

    // The designation names an enabled agent principal, not a human.
    let (status, body) = designate_sender(&f, &p, json!(f.admin.principal)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = designate_sender(&f, &p, json!("no-such-principal")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // The designated sender gets a link; the other agent still does not.
    let (status, body) = designate_sender(&f, &p, json!(f.a.principal)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(f.digest(&p).await["digest_sender"], json!(f.a.principal));
    let (path, token) = ack_link_for(&f, &f.a, &p).await.expect("designated sender");
    assert_eq!(ack_link_for(&f, &f.b, &p).await, None);
    // Only for this project.
    let other = f.project("digest-sender-other").await;
    assert_eq!(ack_link_for(&f, &f.a, &other).await, None);

    // A read through the sender's link names the sender, not the human.
    let (status, done) = anonymous(&f.app, "POST", &path, Some(&format!("token={token}"))).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    let (via, minted_by) = read_record(&f, &p).await;
    assert_eq!(via, "ack_link");
    assert_eq!(minted_by.as_deref(), Some(f.a.principal.as_str()));

    // A human gets a link too, and the record names the human.
    let (path, token) = ack_link_for(&f, &f.admin, &p).await.expect("human");
    let (status, _) = anonymous(&f.app, "POST", &path, Some(&format!("token={token}"))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        read_record(&f, &p).await.1.as_deref(),
        Some(f.admin.principal.as_str())
    );

    // Clearing the designation takes the sender's link away and voids the ones
    // it already minted.
    let (path, token) = ack_link_for(&f, &f.a, &p).await.unwrap();
    let (status, body) = designate_sender(&f, &p, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(ack_link_for(&f, &f.a, &p).await, None);
    let (status, _) = anonymous(&f.app, "GET", &format!("{path}?token={token}"), None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let before = read_record(&f, &p).await;
    let (status, _) = anonymous(&f.app, "POST", &path, Some(&format!("token={token}"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(read_record(&f, &p).await, before);
}

#[tokio::test]
async fn the_host_operator_designates_the_digest_sender_locally() {
    let f = Fixture::new().await;
    let p = f.project("digest-sender-local").await;
    let designate = |agent: Option<&'static str>| {
        coordinator_server::attention::designate_digest_sender(&f.state, &p, agent, "timer setup")
    };
    assert!(designate(Some("no-such-agent")).await.is_err());
    assert!(designate(Some("attention-admin")).await.is_err());
    assert!(designate(None).await.is_err());
    assert_eq!(ack_link_for(&f, &f.a, &p).await, None);

    let done = designate(Some("attention-a")).await.unwrap();
    assert_eq!(done["digest_sender"], json!(f.a.principal));
    assert!(ack_link_for(&f, &f.a, &p).await.is_some());
    assert_eq!(ack_link_for(&f, &f.b, &p).await, None);

    designate(None).await.unwrap();
    assert_eq!(ack_link_for(&f, &f.a, &p).await, None);
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE project_id=? AND kind='digest.sender_set'",
    )
    .bind(&p)
    .fetch_one(&f.state.pool)
    .await
    .unwrap();
    assert_eq!(events, 2);
}

#[tokio::test]
async fn the_ack_link_cannot_do_anything_else() {
    let f = Fixture::new().await;
    let p = f.project("digest-ack-scope").await;
    let other = f.project("digest-ack-other").await;
    let (path, token) = ack_link(&f, &p).await;

    // The token is no credential: not as a bearer token, not on the digest read
    // route, and not for another project.
    let (status, _) = anonymous(&f.app, "GET", &format!("/api/v1/projects/{p}/digest"), None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _) = anonymous(
        &f.app,
        "POST",
        &format!("/api/v1/projects/{p}/digest/read"),
        Some(&format!("token={token}")),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let bearer = Caller {
        token: token.clone(),
        ..f.a.clone()
    };
    let (status, _) = f
        .call(
            &bearer,
            "POST",
            &format!("/api/v1/projects/{p}/tasks"),
            json!({"title":"x","description":"x","acceptance_criteria":["x"],"kind":"general"}),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let other_path = format!("/api/v1/projects/{other}/digest/ack");
    let (status, _) = anonymous(&f.app, "POST", &other_path, Some(&format!("token={token}"))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(f.digest(&other).await["last_read_at"], Value::Null);

    // Other methods on the ack route need a credential, and a forged or edited
    // token is refused.
    let (status, _) = anonymous(&f.app, "DELETE", &path, None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (expires, rest) = token.split_once('.').unwrap();
    let (minter, signature) = rest.split_once('.').unwrap();
    let longer: i64 = expires.parse::<i64>().unwrap() + DAY;
    for forged in [
        format!("{longer}.{minter}.{signature}"),
        format!("{expires}.{minter}.{}", "0".repeat(64)),
        // Another principal named as the minter, under the same signature.
        format!("{expires}.{}.{signature}", f.a.principal),
        format!("{expires}.{signature}"),
        "garbage".to_owned(),
        String::new(),
    ] {
        let (status, body) =
            anonymous(&f.app, "POST", &path, Some(&format!("token={forged}"))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{forged}: {body}");
        let (status, _) = anonymous(&f.app, "GET", &format!("{path}?token={forged}"), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{forged}");
    }
    assert_eq!(f.digest(&p).await["last_read_at"], Value::Null);
}

#[tokio::test]
async fn the_ack_link_expires_after_seven_days() {
    let f = Fixture::new().await;
    let p = f.project("digest-ack-expiry").await;
    let (path, token) = ack_link(&f, &p).await;

    f.clock.0.fetch_add(7 * DAY - HOUR, Ordering::SeqCst);
    let (status, _) = anonymous(&f.app, "GET", &format!("{path}?token={token}"), None).await;
    assert_eq!(status, StatusCode::OK);

    f.clock.0.fetch_add(2 * HOUR, Ordering::SeqCst);
    let (status, body) = anonymous(&f.app, "POST", &path, Some(&format!("token={token}"))).await;
    assert_eq!(status, StatusCode::GONE, "{body}");
    let (status, _) = anonymous(&f.app, "GET", &format!("{path}?token={token}"), None).await;
    assert_eq!(status, StatusCode::GONE);
    assert_eq!(f.digest(&p).await["last_read_at"], Value::Null);
}

const WEEK: i64 = 7 * DAY;
/// The weekly admission limit the fixture runs both kinds with.
const BUDGET: usize = coordinator_server::admission::DEFAULT_HUMAN_WEEKLY_BUDGET as usize;

impl Fixture {
    async fn create_task(
        &self,
        caller: &Caller,
        project: &str,
        title: &str,
        extra: Value,
    ) -> Value {
        let mut body = json!({"title":title,"description":"admission","acceptance_criteria":["done"],"kind":"general"});
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        self.ok(
            caller,
            "POST",
            &format!("/api/v1/projects/{project}/tasks"),
            body,
        )
        .await
    }

    /// Creates `count` agent tasks in `project` and checks each was admitted.
    async fn admitted(&self, project: &str, count: usize) {
        for n in 0..count {
            let task = self
                .create_task(&self.a, project, &format!("Admitted {n}"), json!({}))
                .await;
            assert_eq!(task["lifecycle"], "open", "{task}");
            assert_eq!(task["admission"]["held"], false, "{task}");
        }
    }
}

#[test]
fn the_default_weekly_limits_are_14_human_delivered_and_100_supervisor_eligible() {
    let config = Config::default();
    assert_eq!(config.human_task_weekly_budget, 14);
    assert_eq!(config.supervisor_task_weekly_budget, 100);
}

#[tokio::test]
async fn the_fifteenth_agent_task_in_a_week_lands_planned_in_its_own_project_only() {
    let f = Fixture::new().await;
    let (p, q) = (
        f.project("admission-p").await,
        f.project("admission-q").await,
    );
    // Each project has its own budget: two budgets of tasks in two projects are all admitted.
    f.admitted(&p, BUDGET).await;
    f.admitted(&q, BUDGET).await;

    let held = f.create_task(&f.a, &p, "Over budget", json!({})).await;
    assert_eq!(held["lifecycle"], "planned", "{held}");
    assert_eq!(held["origin"], "agent");
    assert_eq!(held["admission"]["held"], true);
    assert_eq!(held["admission"]["weekly_budget"]["limit"], BUDGET);
    assert_eq!(
        held["admission"]["weekly_budget"]["admitted_this_week"],
        BUDGET
    );
    let reason = held["admission"]["reason"].as_str().unwrap();
    assert!(reason.contains("held as planned"), "{reason}");
    assert!(
        reason.contains("by the supervisor-eligible limit"),
        "{reason}"
    );
    assert!(reason.contains("oldest first"), "{reason}");
    assert!(reason.contains("new ISO week"), "{reason}");
    assert!(reason.contains("in this project"), "{reason}");
    assert_eq!(
        held["admission"]["weekly_budget"]["kind"],
        "supervisor_eligible"
    );
    let also_held = f
        .create_task(&f.a, &q, "Over budget again", json!({}))
        .await;
    assert_eq!(also_held["lifecycle"], "planned", "{also_held}");

    // A third project is unaffected by the two spent budgets.
    let r = f.project("admission-r").await;
    let fresh = f.create_task(&f.a, &r, "Other project", json!({})).await;
    assert_eq!(fresh["lifecycle"], "open", "{fresh}");
    assert_eq!(fresh["admission"]["weekly_budget"]["admitted_this_week"], 1);
    assert_eq!(
        f.digest(&r).await["agent_task_weekly_budget"]["supervisor_eligible"]["admitted_this_week"],
        1
    );

    let fetched = f
        .ok(
            &f.a,
            "GET",
            &format!(
                "/api/v1/projects/{p}/tasks/{}",
                held["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
    assert_eq!(fetched["origin"], "agent", "{fetched}");
    assert_eq!(fetched["held_by_budget"], true);

    let digest = f.digest(&p).await;
    let listed = digest["held_agent_tasks"].as_array().unwrap();
    assert_eq!(listed.len(), 1, "{digest}");
    assert_eq!(listed[0]["task_id"], held["id"]);
    assert_eq!(listed[0]["title"], "Over budget");
    assert_eq!(listed[0]["not_before"], Value::Null, "{digest}");
    assert_eq!(
        digest["agent_task_weekly_budget"]["supervisor_eligible"]["limit"],
        BUDGET
    );
    assert_eq!(
        digest["agent_task_weekly_budget"]["supervisor_eligible"]["admitted_this_week"],
        BUDGET
    );
    assert_eq!(
        f.digest(&q).await["held_agent_tasks"][0]["task_id"],
        also_held["id"]
    );

    // A task the agent itself asked to keep planned neither uses nor is held by the budget.
    let planned = f
        .create_task(&f.a, &p, "Parked", json!({"planned":true}))
        .await;
    assert_eq!(planned["lifecycle"], "planned");
    assert_eq!(planned["admission"]["held"], false, "{planned}");
    assert_eq!(
        f.digest(&p).await["held_agent_tasks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn a_held_task_in_one_project_leaves_another_project_admitting() {
    let f = Fixture::new().await;
    let (p, q) = (
        f.project("admission-busy").await,
        f.project("admission-quiet").await,
    );
    f.admitted(&p, BUDGET).await;
    let held = f.create_task(&f.a, &p, "Over budget", json!({})).await;
    assert_eq!(held["lifecycle"], "planned", "{held}");

    // The other project still has its whole budget, and no held tasks.
    let digest = f.digest(&q).await;
    assert_eq!(
        digest["agent_task_weekly_budget"]["supervisor_eligible"]["limit"],
        BUDGET
    );
    assert_eq!(
        digest["agent_task_weekly_budget"]["supervisor_eligible"]["admitted_this_week"],
        0
    );
    assert!(digest["held_agent_tasks"].as_array().unwrap().is_empty());
    f.admitted(&q, BUDGET).await;
    let digest = f.digest(&q).await;
    assert_eq!(
        digest["agent_task_weekly_budget"]["supervisor_eligible"]["admitted_this_week"],
        BUDGET
    );
    let over = f.create_task(&f.a, &q, "Over budget", json!({})).await;
    assert_eq!(over["lifecycle"], "planned", "{over}");
    assert_eq!(
        f.digest(&p).await["held_agent_tasks"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn fixes_and_human_tasks_are_never_held_and_do_not_use_the_budget() {
    let f = Fixture::new().await;
    let p = f.project("admission-fixes").await;
    f.admitted(&p, BUDGET).await;

    for class in ["revert", "fix_target", "deflake", "refusal_fix"] {
        let fix = f
            .create_task(
                &f.admin,
                &p,
                &format!("Fix {class}"),
                json!({"admission_class":class}),
            )
            .await;
        assert_eq!(fix["lifecycle"], "open", "{fix}");
        assert_eq!(fix["origin"], "human");
        assert_eq!(fix["admission_class"], class);
        assert_eq!(fix["admission"]["held"], false);
    }
    let human = f.create_task(&f.admin, &p, "From a human", json!({})).await;
    assert_eq!(human["lifecycle"], "open", "{human}");
    assert_eq!(human["origin"], "human");
    assert_eq!(human["admission"]["held"], false);
    assert!(human["admission"].get("reason").is_none());

    let (status, refused) = f
        .call(
            &f.admin,
            "POST",
            &format!("/api/v1/projects/{p}/tasks"),
            json!({"title":"Bad","acceptance_criteria":["done"],"admission_class":"urgent"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

    // Neither fixes nor human tasks used a place: the budget is still exactly spent.
    let held = f.create_task(&f.a, &p, "Plain", json!({})).await;
    assert_eq!(held["lifecycle"], "planned", "{held}");
    assert_eq!(
        held["admission"]["weekly_budget"]["admitted_this_week"],
        BUDGET
    );
}

impl Fixture {
    /// Inserts, as the integrator would, a landed result with a failed check
    /// receipt, a `flaky` report and a `fix_target` report in `project`.
    /// Returns (result id, flaky report id, fix_target report id).
    async fn integration_records(&self, project: &str) -> (String, String, String) {
        let (result, flaky, target) = (
            Uuid::new_v4().to_string(),
            Uuid::new_v4().to_string(),
            Uuid::new_v4().to_string(),
        );
        let mut c = self.state.pool.acquire().await.unwrap();
        // The records stand alone: no submission or attempt is needed to test admission.
        sqlx::query("PRAGMA foreign_keys=OFF")
            .execute(&mut *c)
            .await
            .unwrap();
        let by = &self.integrator.principal;
        sqlx::query("INSERT INTO integrator_results(id,project_id,submission_id,t0,t0_tree,c,r,r_tree,landing_range_json,roster_json,created_by,created_at) VALUES(?,?,'s','t0','t0t','c','r','rt','[]','[]',?,0)")
            .bind(&result).bind(project).bind(by).execute(&mut *c).await.unwrap();
        sqlx::query("INSERT INTO integrator_observations(id,result_id,tip,ancestry,disposition,evidence,observed_by,observed_at) VALUES(?,?,'r','contained','published','x',?,0)")
            .bind(Uuid::new_v4().to_string()).bind(&result).bind(by).execute(&mut *c).await.unwrap();
        sqlx::query("INSERT INTO integrator_receipts(result_id,check_name,run_id,run_attempt,head_sha,app_id,workflow_path,workflow_blob,conclusion,observed_at) VALUES(?,'Coordination checks',1,1,'r',1,'w.yml','b','failure',0)")
            .bind(&result).execute(&mut *c).await.unwrap();
        for (id, kind) in [(&flaky, "flaky"), (&target, "fix_target")] {
            sqlx::query("INSERT INTO integrator_reports(id,project_id,kind,dedupe_key,details_json,requires_human,created_by,created_at) VALUES(?,?,?,?,'{}',0,?,0)")
                .bind(id).bind(project).bind(kind).bind(id).bind(by).execute(&mut *c).await.unwrap();
        }
        sqlx::query("PRAGMA foreign_keys=ON")
            .execute(&mut *c)
            .await
            .unwrap();
        (result, flaky, target)
    }

    async fn class_attempt(
        &self,
        caller: &Caller,
        project: &str,
        extra: Value,
    ) -> (StatusCode, Value) {
        let mut body = json!({"title":"Fix","acceptance_criteria":["done"],"kind":"general"});
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        self.call(
            caller,
            "POST",
            &format!("/api/v1/projects/{project}/tasks"),
            body,
        )
        .await
    }
}

#[tokio::test]
async fn an_agent_cannot_exempt_its_own_task_with_an_unbacked_class() {
    let f = Fixture::new().await;
    let (p, other) = (
        f.project("admission-evidence").await,
        f.project("admission-evidence-other").await,
    );
    let (result, flaky, target) = f.integration_records(&p).await;
    f.admitted(&p, BUDGET).await;

    // Without evidence every class is refused and nothing is created.
    for class in ["revert", "fix_target", "deflake", "refusal_fix"] {
        let (status, refused) = f
            .class_attempt(&f.a, &p, json!({"admission_class":class}))
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{class}: {refused}");
        assert_eq!(refused["error"]["code"], "operation_not_permitted");
        assert!(
            refused["error"]["message"]
                .as_str()
                .unwrap()
                .contains("admission_evidence")
        );
    }
    // Evidence that does not match the class, the project or any record is refused too.
    let wrong = [
        ("revert", json!({"result_id":"missing"})),
        ("revert", json!({"report_id":flaky})),
        ("revert", json!({"result_id":result,"report_id":flaky})),
        (
            "fix_target",
            json!({"result_id":result,"check_name":"Other check"}),
        ),
        ("fix_target", json!({"report_id":flaky})),
        ("deflake", json!({"report_id":target})),
        ("deflake", json!({"result_id":result})),
        ("refusal_fix", json!({"result_id":result})),
        ("refusal_fix", json!({"report_id":flaky})),
    ];
    for (class, evidence) in wrong {
        let (status, refused) = f
            .class_attempt(
                &f.a,
                &p,
                json!({"admission_class":class,"admission_evidence":evidence}),
            )
            .await;
        assert_eq!(
            status,
            StatusCode::FORBIDDEN,
            "{class} {evidence}: {refused}"
        );
    }
    let (status, refused) = f
        .class_attempt(
            &f.a,
            &other,
            json!({"admission_class":"revert","admission_evidence":{"result_id":result}}),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "another project's record: {refused}"
    );
    let (status, refused) = f
        .class_attempt(
            &f.a,
            &p,
            json!({"admission_class":"deflake","admission_evidence":{"nope":1}}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

    // Evidence the service can verify admits the fix without the budget.
    let backed = [
        ("revert", json!({"result_id":result})),
        ("fix_target", json!({"result_id":result})),
        (
            "fix_target",
            json!({"result_id":result,"check_name":"Coordination checks"}),
        ),
        ("fix_target", json!({"report_id":target})),
        ("deflake", json!({"report_id":flaky})),
    ];
    for (class, evidence) in backed {
        let fix = f
            .create_task(
                &f.a,
                &p,
                &format!("Backed {class}"),
                json!({"admission_class":class,"admission_evidence":evidence}),
            )
            .await;
        assert_eq!(fix["lifecycle"], "open", "{fix}");
        assert_eq!(fix["origin"], "agent");
        assert_eq!(fix["admission_class"], class);
        assert_eq!(fix["admission"]["held"], false);
    }

    // The refused attempts created nothing, and the budget is still exactly spent.
    let held = f.create_task(&f.a, &p, "Plain", json!({})).await;
    assert_eq!(held["lifecycle"], "planned", "{held}");
    assert_eq!(
        held["admission"]["weekly_budget"]["admitted_this_week"],
        BUDGET
    );
    let tasks: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE project_id=?")
        .bind(&p)
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(tasks, BUDGET as i64 + 5 + 1);
}

#[tokio::test]
async fn a_landed_revision_needs_an_observation_and_a_failed_check_needs_a_failure() {
    let f = Fixture::new().await;
    let p = f.project("admission-unlanded").await;
    let (result, _, _) = f.integration_records(&p).await;
    sqlx::query("UPDATE integrator_observations SET disposition='not_published' WHERE result_id=?")
        .bind(&result)
        .execute(&f.state.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE integrator_receipts SET conclusion='success' WHERE result_id=?")
        .bind(&result)
        .execute(&f.state.pool)
        .await
        .unwrap();
    for class in ["revert", "fix_target"] {
        let (status, refused) = f
            .class_attempt(
                &f.a,
                &p,
                json!({"admission_class":class,"admission_evidence":{"result_id":result}}),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{class}: {refused}");
    }
}

#[tokio::test]
async fn the_operator_can_designate_an_agent_for_the_fix_classes() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = AppState::open(Config {
        database_path: dir.path().join("designated.sqlite3"),
        public_origin: "http://127.0.0.1:8080".into(),
        allow_insecure_loopback: true,
        fix_class_principals: vec!["attention-a".into()],
        ..Config::default()
    })
    .await
    .unwrap();
    state.clock = Arc::new(TestClock(AtomicI64::new(1_800_000_000_000)));
    let (admin, a, b) = (
        seed(&state, true, "attention-admin").await,
        seed(&state, false, "attention-a").await,
        seed(&state, false, "attention-b").await,
    );
    let app = router(state);
    let (status, created) = call(
        app.clone(),
        &admin,
        "POST",
        "/api/v1/projects",
        &Uuid::new_v4().to_string(),
        json!({"name":"designated","repository_url":"https://example.test/d.git","target_branch":"main"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let path = format!(
        "/api/v1/projects/{}/tasks",
        created["data"]["id"].as_str().unwrap()
    );
    let body = json!({"title":"Fix","acceptance_criteria":["done"],"kind":"general","admission_class":"refusal_fix"});
    let key = Uuid::new_v4().to_string();
    let (status, fix) = call(app.clone(), &a, "POST", &path, &key, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{fix}");
    assert_eq!(fix["data"]["admission_class"], "refusal_fix");
    let (status, refused) = call(app, &b, "POST", &path, &Uuid::new_v4().to_string(), body).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
}

#[tokio::test]
async fn canary_tasks_never_use_or_meet_the_weekly_budget() {
    let f = Fixture::new().await;
    let p = f.project("admission-canary").await;
    let canary = json!({"admission_class":"canary"});

    // A daily canary files seven tasks in a week; every one is admitted.
    for day in 0..7 {
        let task = f
            .create_task(&f.canary, &p, &format!("Canary {day}"), canary.clone())
            .await;
        assert_eq!(task["lifecycle"], "open", "{task}");
        assert_eq!(task["origin"], "agent");
        assert_eq!(task["admission_class"], "canary");
        assert_eq!(task["admission"]["held"], false, "{task}");
        assert_eq!(task["admission"]["admission_class"], "canary");
        assert_eq!(task["admission"]["weekly_budget"]["admitted_this_week"], 0);
    }
    let digest = f.digest(&p).await;
    assert_eq!(digest["held_agent_tasks"], json!([]), "{digest}");

    // The budget is untouched: a full budget of ordinary agent tasks is still admitted and the next is held.
    f.admitted(&p, BUDGET).await;
    let held = f.create_task(&f.a, &p, "Over budget", json!({})).await;
    assert_eq!(held["lifecycle"], "planned", "{held}");
    assert_eq!(
        held["admission"]["weekly_budget"]["admitted_this_week"],
        BUDGET
    );

    // Canary tasks stay admitted with the budget spent, and read back as canary tasks.
    let later = f
        .create_task(&f.canary, &p, "Canary after the budget", canary)
        .await;
    assert_eq!(later["lifecycle"], "open", "{later}");
    let fetched = f
        .ok(
            &f.canary,
            "GET",
            &format!(
                "/api/v1/projects/{p}/tasks/{}",
                later["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
    assert_eq!(fetched["admission_class"], "canary", "{fetched}");
    assert_eq!(fetched["held_by_budget"], false);

    // The canary principal's ordinary tasks are budgeted like any agent's.
    let plain = f
        .create_task(&f.canary, &p, "Not a canary", json!({}))
        .await;
    assert_eq!(plain["lifecycle"], "planned", "{plain}");
}

#[tokio::test]
async fn only_a_designated_canary_may_use_the_canary_class() {
    let f = Fixture::new().await;
    let p = f.project("admission-canary-refused").await;
    for caller in [&f.a, &f.integrator, &f.admin] {
        let (status, refused) = f
            .call(
                caller,
                "POST",
                &format!("/api/v1/projects/{p}/tasks"),
                json!({"title":"Sneaky","acceptance_criteria":["done"],"admission_class":"canary"}),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    }
    // The refusals created nothing and used no place.
    f.admitted(&p, BUDGET).await;
    let held = f.create_task(&f.a, &p, "Over budget", json!({})).await;
    assert_eq!(held["lifecycle"], "planned", "{held}");
    let listed = f
        .ok(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks"),
            Value::Null,
        )
        .await;
    assert!(
        !listed.to_string().contains("Sneaky"),
        "a refused canary task was created: {listed}"
    );
}

#[tokio::test]
async fn the_budget_starts_over_with_the_next_iso_week() {
    let f = Fixture::new().await;
    let p = f.project("admission-week").await;
    f.admitted(&p, BUDGET).await;
    let held = f.create_task(&f.a, &p, "Held", json!({})).await;
    assert_eq!(held["lifecycle"], "planned");

    let now = f.clock.0.load(Ordering::SeqCst);
    let next_week = coordinator_server::admission::week_start(now) + WEEK;
    assert_eq!(next_week % WEEK, 4 * DAY, "weeks start on Monday");
    f.clock.0.store(next_week - 1, Ordering::SeqCst);
    let last_moment = f.create_task(&f.a, &p, "Still this week", json!({})).await;
    assert_eq!(last_moment["lifecycle"], "planned", "{last_moment}");

    f.clock.0.store(next_week, Ordering::SeqCst);
    // The two held tasks are admitted first and take places of the new week.
    let fresh = f.create_task(&f.a, &p, "New week", json!({})).await;
    assert_eq!(fresh["lifecycle"], "open", "{fresh}");
    assert_eq!(fresh["admission"]["weekly_budget"]["admitted_this_week"], 3);
    f.admitted(&p, BUDGET - 3).await;
    let again = f
        .create_task(&f.a, &p, "New week, over budget", json!({}))
        .await;
    assert_eq!(again["lifecycle"], "planned", "{again}");
}

#[tokio::test]
async fn only_a_human_releases_a_task_the_budget_held() {
    let f = Fixture::new().await;
    let p = f.project("admission-release").await;
    f.admitted(&p, BUDGET).await;
    let held = f.create_task(&f.a, &p, "Held", json!({})).await;
    f.ok(
        &f.admin,
        "POST",
        &format!("/api/v1/projects/{p}/task-definition-grants"),
        json!({"target_kind":"principal","agent_principal_id":f.a.principal}),
    )
    .await;
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}",
        held["id"].as_str().unwrap()
    );
    let edit = json!({"expected_revision":held["revision"],"title":"Held","description":"admission",
        "acceptance_criteria":["done"],"priority":2,"depends_on":[],"planned":false});

    let (status, refused) = f.call(&f.a, "PATCH", &path, edit.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(
        refused["error"]["details"]["gate"], "admission_budget",
        "{refused}"
    );

    let released = f.ok(&f.admin, "PATCH", &path, edit).await;
    assert_eq!(released["lifecycle"], "open", "{released}");
    assert_eq!(released["held_by_budget"], false);
    assert_eq!(f.digest(&p).await["held_agent_tasks"], json!([]));
}

async fn seed(state: &AppState, human: bool, name: &str) -> Caller {
    let caller = Caller {
        token: secret(),
        session: Uuid::new_v4().to_string(),
        proof: secret(),
        principal: Uuid::new_v4().to_string(),
        _credential: Uuid::new_v4().to_string(),
        human,
    };
    sqlx::query(
        "INSERT INTO principals(id,name,kind,role,password_hash,created_at) VALUES(?,?,?,?,?,?)",
    )
    .bind(&caller.principal)
    .bind(name)
    .bind(if human { "human" } else { "agent" })
    .bind(if human { "admin" } else { "agent" })
    .bind(if human { Some("unused") } else { None })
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
        .bind(&caller._credential)
        .bind(&caller.principal)
        .bind(digest(&caller.token))
        .bind(state.now())
        .execute(&state.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO agent_sessions(id,principal_id,credential_id,workstation_id,proof_hash,created_at,capabilities,harness) VALUES(?,?,?,?,?,?,'[]','test')")
            .bind(&caller.session).bind(&caller.principal).bind(&caller._credential)
            .bind(format!("{}-workstation",caller.principal)).bind(digest(&caller.proof))
            .bind(state.now()).execute(&state.pool).await.unwrap();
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
        .header("content-type", "application/json")
        .header("idempotency-key", key);
    if caller.human {
        request = request
            .header("cookie", format!("coordinator_local={}", caller.token))
            .header("origin", "http://127.0.0.1:8080")
            .header(
                "x-csrf-token",
                digest(&format!("coordinator-browser-csrf-v1:{}", caller.token)),
            );
    } else {
        request = request
            .header("authorization", format!("Bearer {}", caller.token))
            .header("x-coordinator-session", &caller.session)
            .header("x-coordinator-session-proof", &caller.proof);
    }
    let response = app
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn canary_tasks_are_neither_stalls_nor_progress_in_the_digest() {
    let f = Fixture::new().await;
    let p = f.project("digest-canary").await;
    let canary = json!({"admission_class":"canary","priority":0});
    f.create_task(&f.canary, &p, "Canary", canary).await;

    // A canary task that keeps ending without a submission is not a stalled
    // task, the way an ordinary one is after three attempts.
    for round in 0..3 {
        let claimant = if round % 2 == 0 { &f.a } else { &f.b };
        let attempt = f.claim_offered(claimant, &p).await;
        f.release(claimant, &p, &attempt).await;
    }
    let hri = f.digest(&p).await["hri"].clone();
    assert_eq!(
        (hri["count"].clone(), hri["stalled_tasks"].clone()),
        (json!(0), json!(0)),
        "{hri}"
    );

    // Ready canary work alone is not a stalled queue.
    f.clock.0.fetch_add(8 * HOUR, Ordering::SeqCst);
    let hri = f.digest(&p).await["hri"].clone();
    assert_eq!(hri["count"], 0, "{hri}");

    // Real work waiting is, and the canary neither counts as ready work nor
    // keeps the clock from running by being claimed.
    f.task(&p, "Real work").await;
    f.clock.0.fetch_add(7 * HOUR, Ordering::SeqCst);
    let hri = f.digest(&p).await["hri"].clone();
    assert_eq!(hri["count"], 1, "{hri}");
    assert_eq!(hri["items"][0]["rule"], "no_progress");
    assert_eq!(hri["items"][0]["ready_tasks"], 1, "{hri}");
    let offered = f.next(&f.a, &p).await;
    assert_eq!(
        offered["action"]["title"], "Canary",
        "the canary is offered first: {offered}"
    );
    f.claim_offered(&f.a, &p).await;
    let hri = f.digest(&p).await["hri"].clone();
    assert_eq!(
        hri["count"], 1,
        "claiming the canary is not progress: {hri}"
    );
}

#[tokio::test]
async fn a_human_report_about_a_canary_task_is_not_counted_in_the_digest() {
    let f = Fixture::new().await;
    let p = f.project("digest-canary-report").await;
    let canary = f
        .create_task(&f.canary, &p, "Canary", json!({"admission_class":"canary"}))
        .await;
    let real = f.task(&p, "Real work").await;
    for (n, task) in [&canary, &real].into_iter().enumerate() {
        sqlx::query(
            "INSERT INTO integrator_reports(id,project_id,kind,task_id,dedupe_key,details_json,\
             requires_human,created_by,created_at) VALUES(?,?,'flaky',?,?,'{}',1,?,?)",
        )
        .bind(format!("report-{n}"))
        .bind(&p)
        .bind(task["id"].as_str().unwrap())
        .bind(format!("key-{n}"))
        .bind(&f.integrator.principal)
        .bind(f.clock.0.load(Ordering::SeqCst))
        .execute(&f.state.pool)
        .await
        .unwrap();
    }
    let hri = f.digest(&p).await["hri"].clone();
    assert_eq!(hri["count"], 1, "{hri}");
    assert_eq!(hri["items"][0]["report"]["task_id"], real["id"], "{hri}");
    assert_eq!(hri["items"][0]["task_title"], "Real work", "{hri}");
}

impl Fixture {
    /// Records agent revises of `task` at `times` (each reopening its own
    /// submission, the last one current) the way the limits count them;
    /// `serialized` lists the indexes the integrator recorded as serialized.
    async fn seed_revises(&self, project: &str, task: &Value, times: &[i64], serialized: &[usize]) {
        let task_id = task["id"].as_str().unwrap();
        let now = self.clock.0.load(Ordering::SeqCst);
        for (n, at) in times.iter().enumerate() {
            let (attempt, submission) = (Uuid::new_v4().to_string(), Uuid::new_v4().to_string());
            sqlx::query("INSERT INTO attempts(id,project_id,task_id,owner_id,session_id,credential_id,generation,state,mode,expires_at,last_heartbeat_at,last_progress_at,created_at,ended_at,outcome,task_revision,policy_revision) VALUES(?,?,?,?,?,?,?,'submitted','work',?,?,?,?,?,'submitted',1,1)")
                .bind(&attempt).bind(project).bind(task_id).bind(&self.a.principal).bind(&self.a.session).bind(&self.a._credential)
                .bind(n as i64 + 1).bind(now).bind(now).bind(now).bind(at - 2).bind(at - 1)
                .execute(&self.state.pool).await.unwrap();
            sqlx::query("INSERT INTO submissions(id,project_id,task_id,attempt_id,kind,task_revision,project_policy_revision,workflow_policy_revision,summary,acceptance_evidence_json,handoff,created_by,contributor_session_id,created_at,superseded_at) VALUES(?,?,?,?,'general',1,1,0,'done','[]','handoff',?,?,?,?)")
                .bind(&submission).bind(project).bind(task_id).bind(&attempt).bind(&self.a.principal).bind(&self.a.session)
                .bind(at - 1).bind((n + 1 < times.len()).then_some(*at))
                .execute(&self.state.pool).await.unwrap();
            sqlx::query("INSERT INTO events(project_id,actor_id,kind,record_id,data_json,created_at) VALUES(?,?,'submission.reopened',?,'{}',?)")
                .bind(project).bind(&self.a.principal).bind(&submission).bind(at)
                .execute(&self.state.pool).await.unwrap();
            if serialized.contains(&n) {
                sqlx::query("INSERT INTO integrator_revises(submission_id,task_id,reason_code,serialized_after,revised_at) VALUES(?,?,'conflict',?,?)")
                    .bind(&submission).bind(task_id).bind(task_id).bind(at)
                    .execute(&self.state.pool).await.unwrap();
            }
        }
    }

    /// The `revise_limit_reached` items of the project's digest `hri` and of
    /// `next`'s human queue.
    async fn parked_items(&self, project: &str) -> (Value, Vec<Value>, Vec<Value>) {
        let hri = self.digest(project).await["hri"].clone();
        let pick = |items: &Value| {
            items
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["code"] == "revise_limit_reached")
                .cloned()
                .collect::<Vec<_>>()
        };
        let digest_items = pick(&hri["items"]);
        let queue_items = pick(&self.next(&self.a, project).await["human_queue_items"]);
        (hri, digest_items, queue_items)
    }
}

#[tokio::test]
async fn a_task_parked_by_three_revises_is_a_human_item_until_the_window_passes() {
    let f = Fixture::new().await;
    let p = f.project("digest-parked").await;
    let task = f.task(&p, "Fix the merge").await;
    let now = f.clock.0.load(Ordering::SeqCst);
    let times = [now - 3 * HOUR, now - 2 * HOUR, now - HOUR];
    f.seed_revises(&p, &task, &times, &[]).await;

    let (hri, items, queue) = f.parked_items(&p).await;
    assert_eq!(
        (hri["count"].clone(), hri["parked_tasks"].clone()),
        (json!(1), json!(1)),
        "{hri}"
    );
    assert_eq!(items.len(), 1, "{hri}");
    let item = &items[0];
    assert_eq!(item["required_actor"], "human", "{item}");
    assert_eq!(item["task_id"], task["id"], "{item}");
    assert_eq!(item["title"], "Fix the merge", "{item}");
    assert_eq!(item["revise_count"], 3, "{item}");
    assert_eq!(item["park_reason"], "subject_parked", "{item}");
    assert_eq!(
        item["parked_at"],
        coordinator_core::timestamp(times[2]),
        "{item}"
    );
    let leaves = coordinator_core::timestamp(times[0] + DAY);
    assert_eq!(item["oldest_revise_leaves_window_at"], leaves, "{item}");
    assert_eq!(item["unparks_at"], leaves, "{item}");
    assert_eq!(queue, items, "next lists the same parked item");

    // Still parked until the oldest revise leaves the window, then gone; the idle queue
    // is a separate stall item, so only the parked count is compared.
    f.clock.0.store(times[0] + DAY - 1, Ordering::SeqCst);
    let (hri, items, queue) = f.parked_items(&p).await;
    assert_eq!(
        (hri["parked_tasks"].clone(), items.len(), queue.len()),
        (json!(1), 1, 1),
        "{hri}"
    );
    f.clock.0.store(times[0] + DAY, Ordering::SeqCst);
    let (hri, items, queue) = f.parked_items(&p).await;
    assert_eq!(
        (hri["parked_tasks"].clone(), items.len(), queue.len()),
        (json!(0), 0, 0),
        "{hri}"
    );
}

#[tokio::test]
async fn serialized_revises_park_a_task_only_at_the_cap() {
    let f = Fixture::new().await;
    let p = f.project("digest-parked-cap").await;
    let below = f.task(&p, "Five rebases").await;
    let capped = f.task(&p, "Six rebases").await;
    let now = f.clock.0.load(Ordering::SeqCst);
    let times: Vec<i64> = (0..6).map(|n| now - (6 - n) * HOUR).collect();
    let all: Vec<usize> = (0..6).collect();
    f.seed_revises(&p, &below, &times[..5], &all[..5]).await;
    f.seed_revises(&p, &capped, &times, &all).await;
    let (hri, items, queue) = f.parked_items(&p).await;
    assert_eq!(hri["count"], 1, "{hri}");
    assert_eq!(items.len(), 1, "{items:?}");
    assert_eq!(items[0]["task_id"], capped["id"], "{items:?}");
    assert_eq!(items[0]["park_reason"], "serialized_cap", "{items:?}");
    assert_eq!(items[0]["revise_count"], 6, "{items:?}");
    assert_eq!(items[0]["counted_revises_24h"], 0, "{items:?}");
    let leaves = coordinator_core::timestamp(times[0] + DAY);
    assert_eq!(items[0]["unparks_at"], leaves, "{items:?}");
    assert_eq!(queue, items);
}

#[tokio::test]
async fn a_parked_canary_task_is_never_a_human_item() {
    let f = Fixture::new().await;
    let p = f.project("digest-parked-canary").await;
    let canary = f
        .create_task(&f.canary, &p, "Canary", json!({"admission_class":"canary"}))
        .await;
    let now = f.clock.0.load(Ordering::SeqCst);
    f.seed_revises(
        &p,
        &canary,
        &[now - 3 * HOUR, now - 2 * HOUR, now - HOUR],
        &[],
    )
    .await;
    let (hri, items, queue) = f.parked_items(&p).await;
    assert_eq!(hri["count"], 0, "{hri}");
    assert!(items.is_empty() && queue.is_empty(), "{hri}");
}

// ---- Scheduled opening (not_before) ----

impl Fixture {
    fn now(&self) -> i64 {
        self.clock.0.load(Ordering::SeqCst)
    }

    /// The PATCH body that keeps `task` as it is, with `extra` fields merged in.
    fn edit_body(task: &Value, extra: Value) -> Value {
        let mut body = json!({"expected_revision":task["revision"],"title":task["title"],
            "description":task["description"],"acceptance_criteria":task["acceptance_criteria"],
            "priority":task["priority"],"depends_on":task["depends_on"],"planned":true});
        for (key, value) in extra.as_object().unwrap() {
            body[key] = value.clone();
        }
        body
    }

    fn task_path(project: &str, task: &Value) -> String {
        format!(
            "/api/v1/projects/{project}/tasks/{}",
            task["id"].as_str().unwrap()
        )
    }

    async fn read_task(&self, caller: &Caller, project: &str, task: &Value) -> Value {
        self.ok(caller, "GET", &Self::task_path(project, task), Value::Null)
            .await
    }

    /// A planned task `admin` created and scheduled for `at` (milliseconds).
    async fn scheduled(&self, project: &str, title: &str, at: i64) -> Value {
        let planned = self
            .create_task(&self.admin, project, title, json!({"planned":true}))
            .await;
        let body = Self::edit_body(
            &planned,
            json!({"not_before":coordinator_core::timestamp(at)}),
        );
        self.ok(
            &self.admin,
            "PATCH",
            &Self::task_path(project, &planned),
            body,
        )
        .await
    }

    async fn events_of(&self, kind: &str, task: &Value) -> Vec<(String, Value)> {
        sqlx::query_as::<_, (String, String)>(
            "SELECT actor_id,data_json FROM events WHERE kind=? AND record_id=? ORDER BY seq",
        )
        .bind(kind)
        .bind(task["id"].as_str().unwrap())
        .fetch_all(&self.state.pool)
        .await
        .unwrap()
        .into_iter()
        .map(|(actor, data)| (actor, serde_json::from_str(&data).unwrap()))
        .collect()
    }

    async fn grant(&self, project: &str, caller: &Caller) {
        self.ok(
            &self.admin,
            "POST",
            &format!("/api/v1/projects/{project}/task-definition-grants"),
            json!({"target_kind":"principal","agent_principal_id":caller.principal}),
        )
        .await;
    }
}

#[tokio::test]
async fn a_human_sets_changes_and_clears_not_before_and_it_shows_in_reads() {
    let f = Fixture::new().await;
    let p = f.project("schedule-edit").await;
    let at = f.now() + 2 * HOUR;
    let scheduled = f.scheduled(&p, "Timed", at).await;
    assert_eq!(scheduled["lifecycle"], "planned", "{scheduled}");
    assert_eq!(scheduled["not_before"], coordinator_core::timestamp(at));
    assert_eq!(scheduled["not_before_by"], f.admin.principal);
    assert_eq!(scheduled["revision"], 2);
    let listed = f
        .ok(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks"),
            Value::Null,
        )
        .await;
    assert_eq!(
        listed["items"][0]["not_before"],
        coordinator_core::timestamp(at),
        "{listed}"
    );

    // An edit that says nothing about not_before keeps the schedule.
    let path = Fixture::task_path(&p, &scheduled);
    let retitled = f
        .ok(
            &f.admin,
            "PATCH",
            &path,
            Fixture::edit_body(&scheduled, json!({"title":"Timed, renamed"})),
        )
        .await;
    assert_eq!(retitled["not_before"], coordinator_core::timestamp(at));

    // A change records the new time; clearing leaves the task planned with no schedule.
    let later = f.now() + 5 * HOUR;
    let changed = f
        .ok(
            &f.admin,
            "PATCH",
            &path,
            Fixture::edit_body(
                &retitled,
                json!({"not_before":coordinator_core::timestamp(later)}),
            ),
        )
        .await;
    assert_eq!(changed["not_before"], coordinator_core::timestamp(later));
    let cleared = f
        .ok(
            &f.admin,
            "PATCH",
            &path,
            Fixture::edit_body(&changed, json!({"not_before":null})),
        )
        .await;
    assert_eq!(cleared["not_before"], Value::Null, "{cleared}");
    assert_eq!(cleared["not_before_by"], Value::Null);
    assert_eq!(cleared["lifecycle"], "planned");
    f.clock.0.fetch_add(10 * HOUR, Ordering::SeqCst);
    assert_eq!(
        f.read_task(&f.admin, &p, &cleared).await["lifecycle"],
        "planned",
        "a cleared schedule never opens the task"
    );

    // Only a planned task can be scheduled, and the time must parse.
    let (status, refused) = f
        .call(
            &f.admin,
            "PATCH",
            &path,
            Fixture::edit_body(
                &cleared,
                json!({"planned":false,"not_before":coordinator_core::timestamp(later)}),
            ),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "not_before_requires_planned");
    let (status, refused) = f
        .call(
            &f.admin,
            "PATCH",
            &path,
            Fixture::edit_body(&cleared, json!({"not_before":"next tuesday"})),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

    // Admitting a scheduled task by hand ends its schedule.
    let again = f
        .ok(
            &f.admin,
            "PATCH",
            &path,
            Fixture::edit_body(
                &cleared,
                json!({"not_before":coordinator_core::timestamp(f.now() + HOUR)}),
            ),
        )
        .await;
    let admitted = f
        .ok(
            &f.admin,
            "PATCH",
            &path,
            Fixture::edit_body(&again, json!({"planned":false})),
        )
        .await;
    assert_eq!(admitted["lifecycle"], "open");
    assert_eq!(admitted["not_before"], Value::Null, "{admitted}");
}

#[tokio::test]
async fn an_agent_cannot_schedule_a_human_task_but_may_schedule_its_own_agent_task() {
    let f = Fixture::new().await;
    let p = f.project("schedule-authority").await;
    f.grant(&p, &f.b).await;
    let human = f
        .create_task(&f.admin, &p, "Human's", json!({"planned":true}))
        .await;
    assert_eq!(human["origin"], "human");
    let at = coordinator_core::timestamp(f.now() + HOUR);
    let path = Fixture::task_path(&p, &human);
    let (status, refused) = f
        .call(
            &f.b,
            "PATCH",
            &path,
            Fixture::edit_body(&human, json!({"not_before":at})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(
        refused["error"]["details"]["gate"], "task_schedule_human_only",
        "{refused}"
    );
    // Neither may it clear a human's schedule.
    let scheduled = f
        .ok(
            &f.admin,
            "PATCH",
            &path,
            Fixture::edit_body(&human, json!({"not_before":at})),
        )
        .await;
    let (status, refused) = f
        .call(
            &f.b,
            "PATCH",
            &path,
            Fixture::edit_body(&scheduled, json!({"not_before":null})),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(
        refused["error"]["details"]["gate"],
        "task_schedule_human_only"
    );
    assert_eq!(
        f.read_task(&f.admin, &p, &human).await["not_before"],
        at,
        "the human's schedule is untouched"
    );

    // An agent-origin task may be scheduled by an agent holding the grant, or by a human.
    let agents = f
        .create_task(&f.a, &p, "Agent's", json!({"planned":true}))
        .await;
    assert_eq!(agents["origin"], "agent");
    let by_agent = f
        .ok(
            &f.b,
            "PATCH",
            &Fixture::task_path(&p, &agents),
            Fixture::edit_body(&agents, json!({"not_before":at})),
        )
        .await;
    assert_eq!(by_agent["not_before"], at, "{by_agent}");
    assert_eq!(by_agent["not_before_by"], f.b.principal);
}

#[tokio::test]
async fn a_scheduled_task_opens_by_itself_at_its_time_and_is_claimable() {
    let f = Fixture::new().await;
    let p = f.project("schedule-open").await;
    let at = f.now() + 2 * HOUR;
    let scheduled = f.scheduled(&p, "Timed release", at).await;
    assert!(
        f.next(&f.a, &p).await["action"].is_null(),
        "a planned task is not offered"
    );

    f.clock.0.fetch_add(2 * HOUR - 1, Ordering::SeqCst);
    let early = f.read_task(&f.a, &p, &scheduled).await;
    assert_eq!(early["lifecycle"], "planned", "{early}");
    assert_eq!(early["opened_at"], Value::Null);
    assert!(
        f.events_of("task.opened_by_schedule", &scheduled)
            .await
            .is_empty()
    );

    // The time passes, then half an hour more before anybody reads: opened_at is the moment
    // of opening, not the scheduled time.
    f.clock.0.fetch_add(1 + HOUR / 2, Ordering::SeqCst);
    let opened_at = f.now();
    // Any client's read opens it; no admission and no claim is involved.
    let task = f.read_task(&f.a, &p, &scheduled).await;
    assert_eq!(task["lifecycle"], "open", "{task}");
    assert_eq!(task["work_status"], "ready");
    assert_eq!(task["opened_at"], coordinator_core::timestamp(opened_at));
    assert_eq!(task["origin"], "human", "origin is unchanged");
    assert_eq!(
        task["revision"],
        scheduled["revision"].as_i64().unwrap() + 1
    );
    assert_eq!(task["not_before"], Value::Null);
    assert_eq!(task["held_by_budget"], false);

    let events = f.events_of("task.opened_by_schedule", &scheduled).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].0, f.admin.principal, "the scheduler is the actor");
    assert_eq!(events[0].1["opened_by"], "service");
    assert_eq!(events[0].1["scheduled_by"], f.admin.principal);
    assert_eq!(events[0].1["not_before"], coordinator_core::timestamp(at));
    assert_eq!(events[0].1["revision"], task["revision"]);
    let (actor, saved): (String, String) = sqlx::query_as(
        "SELECT actor_id,data_json FROM task_revisions WHERE task_id=? AND revision=?",
    )
    .bind(task["id"].as_str().unwrap())
    .bind(task["revision"].as_i64().unwrap())
    .fetch_one(&f.state.pool)
    .await
    .unwrap();
    assert_eq!(actor, f.admin.principal);
    let saved: Value = serde_json::from_str(&saved).unwrap();
    assert_eq!(saved["lifecycle"], "open");
    assert_eq!(saved["scheduled_opening"]["opened_by"], "service");

    // Reading again changes nothing, and an agent can claim it.
    f.read_task(&f.admin, &p, &scheduled).await;
    assert_eq!(
        f.events_of("task.opened_by_schedule", &scheduled)
            .await
            .len(),
        1
    );
    let attempt = f.claim_offered(&f.a, &p).await;
    assert_eq!(attempt["task_id"], scheduled["id"]);
}

#[tokio::test]
async fn a_scheduled_task_with_unmet_dependencies_or_a_pending_decision_opens_but_waits() {
    let f = Fixture::new().await;
    let p = f.project("schedule-blocked").await;
    let prerequisite = f.task(&p, "Prerequisite").await;
    let at = f.now() + HOUR;
    let planned = f
        .create_task(
            &f.admin,
            &p,
            "Needs the prerequisite",
            json!({"planned":true,"depends_on":[prerequisite["id"]]}),
        )
        .await;
    let waiting = f
        .ok(
            &f.admin,
            "PATCH",
            &Fixture::task_path(&p, &planned),
            Fixture::edit_body(
                &planned,
                json!({"not_before":coordinator_core::timestamp(at)}),
            ),
        )
        .await;
    let decided = f.scheduled(&p, "Needs a decision", at).await;
    f.reversible_decision(&p, &decided, false).await;

    f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    let task = f.read_task(&f.a, &p, &waiting).await;
    assert_eq!(task["lifecycle"], "open", "{task}");
    assert_eq!(task["opened_at"], coordinator_core::timestamp(f.now()));
    assert_eq!(task["work_status"], "blocked");
    assert_eq!(task["dependencies_ready"], false);
    assert_eq!(task["eligible_to_claim"], false, "{task}");
    let codes: Vec<&str> = task["preconditions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["code"].as_str().unwrap())
        .collect();
    assert!(codes.contains(&"dependencies_incomplete"), "{codes:?}");

    let task = f.read_task(&f.a, &p, &decided).await;
    assert_eq!(task["lifecycle"], "open", "{task}");
    assert_eq!(task["decisions_ready"], false);
    assert_eq!(task["work_status"], "blocked");
    assert_eq!(task["eligible_to_claim"], false, "{task}");
    // The only claimable work is the prerequisite.
    let attempt = f.claim_offered(&f.a, &p).await;
    assert_eq!(attempt["task_id"], prerequisite["id"]);
}

#[tokio::test]
async fn a_scheduled_opening_does_not_block_a_task_whose_decision_was_allowed() {
    let f = Fixture::new().await;
    let p = f.project("schedule-allowed-decision").await;
    let at = f.now() + HOUR;
    let scheduled = f.scheduled(&p, "Allowed before it opens", at).await;
    let decision = f.reversible_decision(&p, &scheduled, false).await;
    f.answer_decision(&p, &decision, "allow").await;
    let before = f.read_task(&f.admin, &p, &scheduled).await;
    assert_eq!(before["decisions_ready"], true, "{before}");

    // The service opens the task, which advances its revision past the decision's pin.
    f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    let task = f.read_task(&f.a, &p, &scheduled).await;
    assert_eq!(task["lifecycle"], "open", "{task}");
    assert_ne!(task["revision"], scheduled["revision"], "{task}");
    let path = format!(
        "/api/v1/projects/{p}/decisions/{}",
        decision["id"].as_str().unwrap()
    );
    let read = f.ok(&f.a, "GET", &path, Value::Null).await;
    assert_eq!(read["status"], "allowed", "{read}");
    assert_eq!(task["decisions_ready"], true, "{task}");
    let attempt = f.claim_offered(&f.a, &p).await;
    assert_eq!(attempt["task_id"], scheduled["id"]);
}

#[tokio::test]
async fn a_scheduled_agent_task_over_the_weekly_budget_is_held_until_the_week_rolls_over() {
    let f = Fixture::new().await;
    let p = f.project("schedule-budget").await;
    let planned = f
        .create_task(&f.a, &p, "Agent's timed task", json!({"planned":true}))
        .await;
    assert_eq!(planned["held_by_budget"], false, "{planned}");
    let at = f.now() + HOUR;
    let scheduled = f
        .ok(
            &f.admin,
            "PATCH",
            &Fixture::task_path(&p, &planned),
            Fixture::edit_body(
                &planned,
                json!({"not_before":coordinator_core::timestamp(at)}),
            ),
        )
        .await;
    f.admitted(&p, BUDGET).await;

    f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    let held = f.read_task(&f.admin, &p, &scheduled).await;
    assert_eq!(held["lifecycle"], "planned", "{held}");
    assert_eq!(held["held_by_budget"], true);
    assert_eq!(held["opened_at"], Value::Null);
    assert_eq!(
        held["revision"], scheduled["revision"],
        "holding is no edit"
    );
    assert_eq!(held["not_before"], coordinator_core::timestamp(at));
    f.read_task(&f.admin, &p, &scheduled).await;
    let held_events = f.events_of("task.schedule_held", &scheduled).await;
    assert_eq!(held_events.len(), 1, "held once, not on every read");
    assert_eq!(held_events[0].1["reason"], "weekly_agent_task_budget");
    assert!(
        f.events_of("task.opened_by_schedule", &scheduled)
            .await
            .is_empty()
    );
    let digest = f.digest(&p).await;
    assert_eq!(
        digest["held_agent_tasks"][0]["task_id"], scheduled["id"],
        "{digest}"
    );
    assert_eq!(
        digest["agent_task_weekly_budget"]["supervisor_eligible"]["admitted_this_week"],
        BUDGET
    );

    // The held task is still held on the last moment of the week, and opens in the next one,
    // taking the first place of the new week's budget.
    let next_week = coordinator_server::admission::week_start(f.now()) + WEEK;
    sqlx::query("UPDATE browser_sessions SET expires_at=?")
        .bind(next_week + DAY)
        .execute(&f.state.pool)
        .await
        .unwrap();
    f.clock.0.store(next_week - 1, Ordering::SeqCst);
    assert_eq!(
        f.read_task(&f.admin, &p, &scheduled).await["lifecycle"],
        "planned"
    );
    f.clock.0.store(next_week, Ordering::SeqCst);
    let opened = f.read_task(&f.admin, &p, &scheduled).await;
    assert_eq!(opened["lifecycle"], "open", "{opened}");
    assert_eq!(opened["held_by_budget"], false);
    assert_eq!(opened["origin"], "agent");
    assert_eq!(opened["opened_at"], coordinator_core::timestamp(next_week));
    assert_eq!(
        f.events_of("task.opened_by_schedule", &scheduled)
            .await
            .len(),
        1
    );
    assert_eq!(
        f.digest(&p).await["agent_task_weekly_budget"]["supervisor_eligible"]["admitted_this_week"],
        1
    );
}

#[tokio::test]
async fn a_held_human_delivered_task_stays_held_after_rollover_while_a_scheduled_one_opens() {
    let f = Fixture::new().await;
    let p = f.project("rollover-held").await;
    f.admitted(&p, BUDGET).await;
    f.admitted_human_delivered(&p, BUDGET).await;
    // A human-delivered task waits for a human, so nothing admits it at rollover.
    let creation_held = f
        .create_task(
            &f.a,
            &p,
            "Held at creation",
            json!({"human_delivered":true}),
        )
        .await;
    assert_eq!(creation_held["admission"]["held"], true, "{creation_held}");
    // A scheduled task the opener holds because the budget is spent.
    let planned = f
        .create_task(&f.a, &p, "Held at its time", json!({"planned":true}))
        .await;
    let at = f.now() + HOUR;
    let scheduled = f
        .ok(
            &f.admin,
            "PATCH",
            &Fixture::task_path(&p, &planned),
            Fixture::edit_body(
                &planned,
                json!({"not_before":coordinator_core::timestamp(at)}),
            ),
        )
        .await;
    f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    let held = f.read_task(&f.admin, &p, &scheduled).await;
    assert_eq!(held["lifecycle"], "planned", "{held}");
    assert_eq!(held["held_by_budget"], true, "{held}");
    let digest = f.digest(&p).await;
    let listed = digest["held_agent_tasks"].as_array().unwrap();
    assert_eq!(listed.len(), 2, "{digest}");
    let item = |task: &Value| {
        listed
            .iter()
            .find(|item| item["task_id"] == task["id"])
            .unwrap()
            .clone()
    };
    assert_eq!(item(&creation_held)["not_before"], Value::Null, "{digest}");
    assert_eq!(
        item(&scheduled)["not_before"],
        coordinator_core::timestamp(at),
        "{digest}"
    );

    // Past the next ISO week start the budget has room again.
    let next_week = coordinator_server::admission::week_start(f.now()) + WEEK;
    sqlx::query("UPDATE browser_sessions SET expires_at=?")
        .bind(next_week + DAY)
        .execute(&f.state.pool)
        .await
        .unwrap();
    f.clock.0.store(next_week + HOUR, Ordering::SeqCst);
    let opened = f.read_task(&f.admin, &p, &scheduled).await;
    assert_eq!(opened["lifecycle"], "open", "{opened}");
    assert_eq!(opened["held_by_budget"], false, "{opened}");
    let still = f.read_task(&f.admin, &p, &creation_held).await;
    assert_eq!(still["lifecycle"], "planned", "{still}");
    assert_eq!(still["held_by_budget"], true, "{still}");
    let digest = f.digest(&p).await;
    let listed = digest["held_agent_tasks"].as_array().unwrap();
    assert_eq!(listed.len(), 1, "{digest}");
    assert_eq!(listed[0]["task_id"], creation_held["id"]);
    assert_eq!(
        digest["agent_task_weekly_budget"]["supervisor_eligible"]["admitted_this_week"],
        1
    );
}

#[tokio::test]
async fn a_scheduled_agent_task_within_the_budget_opens_and_takes_a_place() {
    let f = Fixture::new().await;
    let p = f.project("schedule-budget-room").await;
    f.admitted(&p, BUDGET - 1).await;
    let planned = f
        .create_task(&f.a, &p, "Last place", json!({"planned":true}))
        .await;
    let at = f.now() + HOUR;
    let scheduled = f
        .ok(
            &f.admin,
            "PATCH",
            &Fixture::task_path(&p, &planned),
            Fixture::edit_body(
                &planned,
                json!({"not_before":coordinator_core::timestamp(at)}),
            ),
        )
        .await;
    f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    let opened = f.read_task(&f.admin, &p, &scheduled).await;
    assert_eq!(opened["lifecycle"], "open", "{opened}");
    assert_eq!(
        f.digest(&p).await["agent_task_weekly_budget"]["supervisor_eligible"]["admitted_this_week"],
        BUDGET
    );
    // The place is used: the next agent task is held.
    let over = f.create_task(&f.a, &p, "One too many", json!({})).await;
    assert_eq!(over["lifecycle"], "planned", "{over}");
}

#[tokio::test]
async fn a_restarted_service_opens_a_task_whose_time_passed_once() {
    let f = Fixture::new().await;
    let p = f.project("schedule-restart").await;
    let scheduled = f.scheduled(&p, "Due while down", f.now() + HOUR).await;
    let path = f.state.config.database_path.clone();
    // The service goes down, the time passes, and a new process starts on the same database.
    f.state.pool.close().await;
    f.clock.0.fetch_add(3 * HOUR, Ordering::SeqCst);
    let mut restarted = AppState::open(Config {
        database_path: path,
        public_origin: "http://127.0.0.1:8080".into(),
        allow_insecure_loopback: true,
        ..Config::default()
    })
    .await
    .unwrap();
    restarted.clock = f.clock.clone();
    assert_eq!(
        coordinator_server::coordination::open_due_tasks(&restarted)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        coordinator_server::coordination::open_due_tasks(&restarted)
            .await
            .unwrap(),
        0,
        "a second pass finds nothing to open"
    );
    let task: (String, Option<i64>, i64) =
        sqlx::query_as("SELECT lifecycle,opened_at,revision FROM tasks WHERE id=?")
            .bind(scheduled["id"].as_str().unwrap())
            .fetch_one(&restarted.pool)
            .await
            .unwrap();
    assert_eq!(task, ("open".into(), Some(f.now()), 3));
    let events: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM events WHERE kind='task.opened_by_schedule' AND record_id=?",
    )
    .bind(scheduled["id"].as_str().unwrap())
    .fetch_one(&restarted.pool)
    .await
    .unwrap();
    assert_eq!(events, 1);

    // Another restart afterwards still opens nothing.
    restarted.pool.close().await;
    let mut third = AppState::open(Config {
        database_path: restarted.config.database_path.clone(),
        public_origin: "http://127.0.0.1:8080".into(),
        allow_insecure_loopback: true,
        ..Config::default()
    })
    .await
    .unwrap();
    third.clock = f.clock.clone();
    assert_eq!(
        coordinator_server::coordination::open_due_tasks(&third)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn the_sweep_waits_for_a_ready_service() {
    let f = Fixture::new().await;
    let p = f.project("schedule-paused").await;
    let scheduled = f.scheduled(&p, "Paused", f.now() + HOUR).await;
    f.clock.0.fetch_add(2 * HOUR, Ordering::SeqCst);
    sqlx::query("UPDATE service_state SET coordination_state='restore_reconciliation',restore_id='test',restored_at=1")
        .execute(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(
        coordinator_server::coordination::open_due_tasks(&f.state)
            .await
            .unwrap(),
        0
    );
    sqlx::query("UPDATE service_state SET coordination_state='ready'")
        .execute(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(
        coordinator_server::coordination::open_due_tasks(&f.state)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        f.events_of("task.opened_by_schedule", &scheduled)
            .await
            .len(),
        1
    );
}

impl Fixture {
    /// Like `admitted`, for human-delivered tasks.
    async fn admitted_human_delivered(&self, project: &str, count: usize) {
        for n in 0..count {
            let task = self.human_delivered(project, &format!("Hands {n}")).await;
            assert_eq!(task["lifecycle"], "open", "{task}");
        }
    }

    /// Agent `a` creates a human-delivered task.
    async fn human_delivered(&self, project: &str, title: &str) -> Value {
        self.create_task(&self.a, project, title, json!({"human_delivered":true}))
            .await
    }

    /// The human sets the project's limits.
    async fn limits(&self, project: &str, human: Value, supervisor: Value) -> Value {
        self.ok(
            &self.admin,
            "PUT",
            &format!("/api/v1/projects/{project}/admission-budget"),
            json!({"human_delivered":human,"supervisor_eligible":supervisor}),
        )
        .await
    }

    async fn mark(
        &self,
        caller: &Caller,
        project: &str,
        task: &Value,
        on: bool,
    ) -> (StatusCode, Value) {
        let current = self.read_task(&self.a, project, task).await;
        self.call(
            caller,
            "POST",
            &format!("{}/human-delivery", Self::task_path(project, task)),
            json!({"expected_revision":current["revision"],"human_delivered":on,"reason":"test"}),
        )
        .await
    }

    /// Moves the clock to the start of the next ISO week, keeping the human signed in.
    async fn next_week(&self) -> i64 {
        let next = coordinator_server::admission::week_start(self.now()) + WEEK;
        sqlx::query("UPDATE browser_sessions SET expires_at=?")
            .bind(next + 30 * DAY)
            .execute(&self.state.pool)
            .await
            .unwrap();
        self.clock.0.store(next, Ordering::SeqCst);
        next
    }

    async fn used(&self, project: &str) -> (i64, i64) {
        let budget = &self.digest(project).await["agent_task_weekly_budget"];
        (
            budget["human_delivered"]["admitted_this_week"]
                .as_i64()
                .unwrap(),
            budget["supervisor_eligible"]["admitted_this_week"]
                .as_i64()
                .unwrap(),
        )
    }
}

#[tokio::test]
async fn each_limit_is_reached_while_the_other_has_room() {
    let f = Fixture::new().await;
    let (p, q) = (
        f.project("limits-human-full").await,
        f.project("limits-supervisor-full").await,
    );
    f.limits(&p, json!(2), json!(3)).await;
    f.limits(&q, json!(2), json!(3)).await;

    // The human-delivered limit is spent; supervisor-eligible tasks are still admitted.
    f.admitted_human_delivered(&p, 2).await;
    let held = f.human_delivered(&p, "Third by hand").await;
    assert_eq!(held["lifecycle"], "planned", "{held}");
    assert_eq!(
        held["admission"]["weekly_budget"]["kind"],
        "human_delivered"
    );
    assert_eq!(held["admission"]["weekly_budget"]["limit"], 2);
    let reason = held["admission"]["reason"].as_str().unwrap();
    assert!(reason.contains("by the human-delivered limit"), "{reason}");
    assert!(reason.contains("a human must release it"), "{reason}");
    f.admitted(&p, 3).await;
    assert_eq!(f.used(&p).await, (2, 3));
    assert_eq!(
        f.read_task(&f.a, &p, &held).await["held_by_limit"],
        "human_delivered"
    );
    let listed = f.digest(&p).await["held_agent_tasks"].clone();
    assert_eq!(listed[0]["held_by_limit"], "human_delivered", "{listed}");
    assert_eq!(listed[0]["human_delivered"], true, "{listed}");

    // The supervisor-eligible limit is spent; human-delivered tasks are still admitted.
    f.admitted(&q, 3).await;
    let held = f.create_task(&f.a, &q, "Fourth", json!({})).await;
    assert_eq!(held["lifecycle"], "planned", "{held}");
    assert_eq!(
        held["admission"]["weekly_budget"]["kind"],
        "supervisor_eligible"
    );
    assert_eq!(held["admission"]["weekly_budget"]["limit"], 3);
    f.admitted_human_delivered(&q, 2).await;
    assert_eq!(f.used(&q).await, (2, 3));
    assert_eq!(
        f.digest(&q).await["held_agent_tasks"][0]["held_by_limit"],
        "supervisor_eligible"
    );
}

#[tokio::test]
async fn only_a_human_overrides_a_projects_limits() {
    let f = Fixture::new().await;
    let (p, q) = (f.project("override-p").await, f.project("override-q").await);
    let path = format!("/api/v1/projects/{p}/admission-budget");
    let supervised = seed(&f.state, false, "attention-supervised").await;
    sqlx::query("UPDATE credentials SET class='supervised' WHERE id=?")
        .bind(&supervised._credential)
        .execute(&f.state.pool)
        .await
        .unwrap();
    for caller in [&f.a, &supervised, &f.integrator] {
        let (status, refused) = f
            .call(
                caller,
                "PUT",
                &path,
                json!({"human_delivered":1000,"supervisor_eligible":1000}),
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    }
    for bad in [
        json!({"human_delivered":-1,"supervisor_eligible":null}),
        json!({"human_delivered":null,"supervisor_eligible":10001}),
        json!({"human_delivered":1}),
    ] {
        let (status, refused) = f.call(&f.admin, "PUT", &path, bad).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    }
    // Nothing was changed: the project reads the service settings.
    let unchanged = f.ok(&f.a, "GET", &path, Value::Null).await;
    assert_eq!(unchanged["human_delivered"]["override"], Value::Null);
    assert_eq!(unchanged["human_delivered"]["limit"], BUDGET);
    assert_eq!(unchanged["supervisor_eligible"]["limit"], BUDGET);

    let set = f.limits(&p, json!(1), Value::Null).await;
    assert_eq!(set["human_delivered"]["limit"], 1, "{set}");
    assert_eq!(set["human_delivered"]["override"], 1);
    assert_eq!(set["human_delivered"]["service_limit"], BUDGET);
    assert_eq!(set["supervisor_eligible"]["limit"], BUDGET);
    f.admitted_human_delivered(&p, 1).await;
    assert_eq!(
        f.human_delivered(&p, "Over the override").await["lifecycle"],
        "planned"
    );
    // The other project keeps the service settings.
    f.admitted_human_delivered(&q, 2).await;

    // A limit of its own for supervisor-eligible tasks, and back to the service's.
    f.limits(&p, Value::Null, json!(0)).await;
    assert_eq!(
        f.create_task(&f.a, &p, "None", json!({})).await["lifecycle"],
        "planned"
    );
    f.admitted_human_delivered(&p, 1).await;
    f.limits(&p, Value::Null, Value::Null).await;
    f.admitted(&p, 1).await;
}

#[tokio::test]
async fn held_supervisor_tasks_are_admitted_oldest_first_once_at_a_new_week() {
    let f = Fixture::new().await;
    let p = f.project("rollover-admission").await;
    f.limits(&p, json!(1), json!(2)).await;
    f.admitted(&p, 2).await;
    f.admitted_human_delivered(&p, 1).await;
    let by_hand = f.human_delivered(&p, "Waits for a human").await;
    let mut held = Vec::new();
    for title in ["Oldest", "Middle", "Newest"] {
        f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
        held.push(f.create_task(&f.a, &p, title, json!({})).await);
    }

    let next = f.next_week().await;
    let opened = coordinator_server::coordination::open_due_tasks(&f.state)
        .await
        .unwrap();
    assert_eq!(opened, 2);

    // A restarted service on the same database admits nothing more this week.
    let mut restarted = AppState::open(f.state.config.clone()).await.unwrap();
    restarted.clock = f.clock.clone();
    let again = coordinator_server::coordination::open_due_tasks(&restarted)
        .await
        .unwrap();
    assert_eq!(again, 0);

    for task in &held[..2] {
        let task = f.read_task(&f.a, &p, task).await;
        assert_eq!(task["lifecycle"], "open", "{task}");
        assert_eq!(task["held_by_budget"], false);
        assert_eq!(task["held_by_limit"], Value::Null);
        assert_eq!(task["opened_at"], coordinator_core::timestamp(next));
    }
    assert_eq!(f.used(&p).await, (0, 2));
    for task in [&held[2], &by_hand] {
        let task = f.read_task(&f.a, &p, task).await;
        assert_eq!(task["lifecycle"], "planned", "{task}");
        assert_eq!(task["held_by_budget"], true);
    }
    let events = f.events_of("task.admitted_by_budget", &held[0]).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].0, f.a.principal);
    assert_eq!(events[0].1["opened_by"], "service");
    assert_eq!(events[0].1["limit"], "supervisor_eligible");

    // The third takes a place of the week after; the human-delivered one never does.
    f.next_week().await;
    assert_eq!(f.read_task(&f.a, &p, &held[2]).await["lifecycle"], "open");
    assert_eq!(f.used(&p).await, (0, 1));
    assert_eq!(
        f.read_task(&f.a, &p, &by_hand).await["lifecycle"],
        "planned"
    );
}

#[tokio::test]
async fn switching_human_delivered_gets_around_neither_limit() {
    let f = Fixture::new().await;
    let p = f.project("switching").await;
    f.limits(&p, json!(1), json!(2)).await;

    // Created for a supervisor and switched: the switch takes a human-delivered place,
    // and is refused once there is none.
    let first = f.create_task(&f.a, &p, "First", json!({})).await;
    let second = f.create_task(&f.a, &p, "Second", json!({})).await;
    let (status, marked) = f.mark(&f.a, &p, &first, true).await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    assert_eq!(f.used(&p).await, (1, 2));
    let (status, refused) = f.mark(&f.a, &p, &second, true).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(
        refused["error"]["details"]["gate"], "admission_budget",
        "{refused}"
    );
    assert_eq!(
        f.read_task(&f.a, &p, &second).await["human_delivered"],
        false
    );
    // The switched task's supervisor place is not given back.
    let third = f.create_task(&f.a, &p, "Third", json!({})).await;
    assert_eq!(third["lifecycle"], "planned", "{third}");

    // A held task switched to human-delivered stays held, through the next week too, and
    // an agent cannot switch it back.
    let (status, marked) = f.mark(&f.a, &p, &third, true).await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    let (status, refused) = f.mark(&f.a, &p, &third, false).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    // A human-delivered task held at creation cannot be switched by an agent either.
    let by_hand = f.human_delivered(&p, "Held by hand").await;
    assert_eq!(by_hand["lifecycle"], "planned", "{by_hand}");
    let (status, refused) = f.mark(&f.a, &p, &by_hand, false).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    f.next_week().await;
    for task in [&third, &by_hand] {
        let task = f.read_task(&f.a, &p, task).await;
        assert_eq!(task["lifecycle"], "planned", "{task}");
    }
    assert_eq!(f.used(&p).await, (0, 0));

    // Marks moved in a later week count in that week.
    let (status, marked) = f.mark(&f.a, &p, &second, true).await;
    assert_eq!(status, StatusCode::OK, "{marked}");
    assert_eq!(f.used(&p).await, (1, 0));
}

#[tokio::test]
async fn a_granted_agent_cannot_open_or_schedule_past_a_limit() {
    let f = Fixture::new().await;
    let p = f.project("granted-edit").await;
    f.limits(&p, json!(1), json!(1)).await;
    f.grant(&p, &f.b).await;
    f.admitted(&p, 1).await;
    f.admitted_human_delivered(&p, 1).await;

    // A task the agent parked itself takes its place when an agent opens it.
    for human_delivered in [false, true] {
        let parked = f
            .create_task(
                &f.a,
                &p,
                "Parked",
                json!({"planned":true,"human_delivered":human_delivered}),
            )
            .await;
        let open = Fixture::edit_body(&parked, json!({"planned":false}));
        let (status, refused) = f
            .call(&f.b, "PATCH", &Fixture::task_path(&p, &parked), open)
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
        assert_eq!(
            refused["error"]["details"]["gate"], "admission_budget",
            "{refused}"
        );
    }

    // Nor may it put a schedule on a held task.
    let held = f.human_delivered(&p, "Held").await;
    let later = Fixture::edit_body(
        &held,
        json!({"not_before":coordinator_core::timestamp(f.now() + HOUR)}),
    );
    let (status, refused) = f
        .call(&f.b, "PATCH", &Fixture::task_path(&p, &held), later.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");

    // A human may: the schedule releases the task to the limit of its time.
    let scheduled = f
        .ok(&f.admin, "PATCH", &Fixture::task_path(&p, &held), later)
        .await;
    assert_eq!(scheduled["held_by_budget"], false, "{scheduled}");
    f.next_week().await;
    assert_eq!(f.read_task(&f.a, &p, &held).await["lifecycle"], "open");
    assert_eq!(f.used(&p).await, (1, 0));
}

#[tokio::test]
async fn clearing_a_schedule_leaves_the_task_planned() {
    let f = Fixture::new().await;
    let p = f.project("clear").await;
    f.limits(&p, json!(1), json!(1)).await;
    let parked = [false, true]
        .map(|human_delivered| json!({"planned":true,"human_delivered":human_delivered}));
    let mut cleared = Vec::new();
    for extra in parked {
        cleared.push(f.create_task(&f.a, &p, "Parked", extra).await);
        assert_eq!(cleared.last().unwrap()["held_by_budget"], false);
    }
    f.admitted(&p, 1).await;
    f.admitted_human_delivered(&p, 1).await;
    // One held at creation, which a human then schedules later and clears.
    cleared.push(f.create_task(&f.a, &p, "Held", json!({})).await);

    let at = f.now() + HOUR;
    for (task, not_before) in cleared.iter().zip([at, at, at + 30 * DAY]) {
        let current = f.read_task(&f.admin, &p, task).await;
        let schedule = json!({"not_before":coordinator_core::timestamp(not_before)});
        f.ok(
            &f.admin,
            "PATCH",
            &Fixture::task_path(&p, task),
            Fixture::edit_body(&current, schedule),
        )
        .await;
    }
    f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    for task in &cleared {
        let held = f.read_task(&f.admin, &p, task).await;
        assert_eq!(held["held_by_budget"], true, "{held}");
        let after = f
            .ok(
                &f.admin,
                "PATCH",
                &Fixture::task_path(&p, task),
                Fixture::edit_body(&held, json!({"not_before":null})),
            )
            .await;
        assert_eq!(after["held_by_budget"], false, "{after}");
    }

    f.next_week().await;
    for task in &cleared {
        let task = f.read_task(&f.admin, &p, task).await;
        assert_eq!(task["lifecycle"], "planned", "{task}");
        assert_eq!(task["held_by_budget"], false, "{task}");
    }
    assert_eq!(f.used(&p).await, (0, 0));
}

#[tokio::test]
async fn an_archived_project_keeps_its_limits() {
    let f = Fixture::new().await;
    let p = f.project("archived-limits").await;
    sqlx::query("UPDATE projects SET archived_at=1 WHERE id=?")
        .bind(&p)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let path = format!("/api/v1/projects/{p}/admission-budget");
    let (status, refused) = f
        .call(
            &f.admin,
            "PUT",
            &path,
            json!({"human_delivered":1,"supervisor_eligible":1}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "project_archived", "{refused}");
    let unchanged = f.ok(&f.admin, "GET", &path, Value::Null).await;
    assert_eq!(unchanged["human_delivered"]["override"], Value::Null);
    assert_eq!(unchanged["supervisor_eligible"]["override"], Value::Null);
}

#[tokio::test]
async fn the_split_budget_migration_keeps_places_and_holds_by_their_mark() {
    let f = Fixture::new().await;
    let p = f.project("split-migration").await;
    let plain = f.create_task(&f.a, &p, "Plain", json!({})).await;
    let by_hand = f.human_delivered(&p, "By hand").await;
    f.limits(&p, json!(0), json!(0)).await;
    let held = f.create_task(&f.a, &p, "Held", json!({})).await;
    let held_by_hand = f.human_delivered(&p, "Held by hand").await;
    // A held task whose schedule a human cleared, and one whose schedule a human moved.
    let parked = f.create_task(&f.a, &p, "Cleared", json!({})).await;
    let moved = f.create_task(&f.a, &p, "Moved", json!({})).await;
    for (task, then) in [(&parked, None), (&moved, Some(f.now() + 2 * HOUR))] {
        for not_before in [Some(f.now() + HOUR), then] {
            let current = f.read_task(&f.admin, &p, task).await;
            let schedule = json!({"not_before":not_before.map(coordinator_core::timestamp)});
            f.ok(
                &f.admin,
                "PATCH",
                &Fixture::task_path(&p, task),
                Fixture::edit_body(&current, schedule),
            )
            .await;
        }
    }
    // The older service kept the hold when the schedule was cleared.
    sqlx::query("UPDATE tasks SET budget_held_at=? WHERE id=?")
        .bind(f.now())
        .bind(parked["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();

    // Rows as the single budget left them: one place column, no limit names.
    let mut c = f.state.pool.acquire().await.unwrap();
    for statement in [
        "UPDATE tasks SET budget_admitted_at=budget_human_admitted_at WHERE human_delivered=1",
        "DROP INDEX tasks_budget_human_admitted",
        "ALTER TABLE tasks DROP COLUMN budget_human_admitted_at",
        "ALTER TABLE tasks DROP COLUMN budget_held_limit",
        "ALTER TABLE projects DROP COLUMN human_task_weekly_limit",
        "ALTER TABLE projects DROP COLUMN supervisor_task_weekly_limit",
    ] {
        sqlx::query(statement).execute(&mut *c).await.unwrap();
    }
    sqlx::raw_sql(include_str!("../migrations/0056_separate_task_budgets.sql"))
        .execute(&mut *c)
        .await
        .unwrap();
    drop(c);

    assert_eq!(f.used(&p).await, (1, 1));
    for (task, limit) in [
        (&plain, Value::Null),
        (&by_hand, Value::Null),
        (&held, json!("supervisor_eligible")),
        (&held_by_hand, json!("human_delivered")),
        (&parked, Value::Null),
        (&moved, json!("supervisor_eligible")),
    ] {
        assert_eq!(f.read_task(&f.a, &p, task).await["held_by_limit"], limit);
    }
}
