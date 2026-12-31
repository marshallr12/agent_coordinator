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
use sha2::{Digest, Sha256};
use sqlx::{Connection, Row};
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

#[tokio::test]
async fn revoked_reviewer_claim_receipt_never_grants_current_authority() {
    let f = Fixture::new().await;
    let p = f
        .project("review-revoked", "https://example.test/revoked.git")
        .await;
    let t = f.task(&p, "general", "Review revocation").await;
    let owner = f.claim(&f.a, &p, &t, 1).await;
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 1, None, None, None, None)
        .await;
    let review = activity(&submitted, "agent_review").clone();
    f.ack(&f.b, &p, 1).await;
    let path = format!(
        "/api/v1/projects/{p}/workflow-activities/{}/claim",
        review["id"].as_str().unwrap()
    );
    let body = json!({"expected_submission_id":review["submission_id"],"expected_project_policy_revision":1,"expected_workflow_policy_revision":0});
    let (status, first) = call(
        f.app.clone(),
        &f.b,
        "POST",
        &path,
        "stable-review-claim",
        body.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    sqlx::query("UPDATE credentials SET revoked_at=? WHERE id=?")
        .bind(f.state.now())
        .bind(&f.b.credential)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let (status, rejected) = call(
        f.app.clone(),
        &f.b,
        "POST",
        &path,
        "stable-review-claim",
        body,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{rejected}");
    let (status, recovered) = f.claim_activity(&f.c, &p, &review, 1, 0).await;
    assert_eq!(status, StatusCode::OK, "{recovered}");
    assert_ne!(
        recovered["data"]["attempt"]["id"],
        first["data"]["attempt"]["id"]
    );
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
    c: Caller,
}

impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::open(Config {
            database_path: dir.path().join("workflow.sqlite3"),
            public_origin: "http://127.0.0.1:8080".into(),
            allow_insecure_loopback: true,
            ..Config::default()
        })
        .await
        .unwrap();
        let clock = Arc::new(TestClock(AtomicI64::new(1_800_000_000_000)));
        state.clock = clock.clone();
        let admin = seed(&state, true, "workflow-admin").await;
        let a = seed(&state, false, "workflow-a").await;
        let b = seed(&state, false, "workflow-b").await;
        let c = seed(&state, false, "workflow-c").await;
        Self {
            app: router(state.clone()),
            state,
            clock,
            _dir: dir,
            admin,
            a,
            b,
            c,
        }
    }
    async fn call(&self, c: &Caller, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        call(
            self.app.clone(),
            c,
            method,
            path,
            &Uuid::new_v4().to_string(),
            body,
        )
        .await
    }
    async fn project(&self, name: &str, repo: &str) -> String {
        let (s, v) = self
            .call(
                &self.admin,
                "POST",
                "/api/v1/projects",
                json!({"name":name,"repository_url":repo,"target_branch":"main"}),
            )
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v["data"]["id"].as_str().unwrap().into()
    }
    async fn policy_none(&self, p: &str) {
        let (s,v)=self.call(&self.admin,"PATCH",&format!("/api/v1/projects/{p}/policy"),json!({"expected_revision":1,"review_mode":"none","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":false,"automatic_integration":true})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    async fn workflow_policy(&self, p: &str, key: &str) {
        let (s,v)=self.call(&self.admin,"PUT",&format!("/api/v1/projects/{p}/workflow-policy"),json!({"expected_revision":0,"canonical_repository_key":key,"required_checks":[{"identity":"workspace-tests","version":"v1","environment":"linux-ci"}]})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    async fn task(&self, p: &str, kind: &str, title: &str) -> Value {
        let (s,v)=self.call(&self.admin,"POST",&format!("/api/v1/projects/{p}/tasks"),json!({"title":title,"description":"workflow test","acceptance_criteria":["required behavior verified"],"kind":kind})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v["data"].clone()
    }
    async fn ack(&self, c: &Caller, p: &str, policy: i64) {
        let (s,v)=self.call(c,"POST",&format!("/api/v1/sessions/{}/instruction-acknowledgments",c.session),json!({"project_id":p,"policy_revision":policy,"instruction_version":coordinator_core::INSTRUCTION_VERSION,"sections":[coordinator_core::REQUIRED_SECTION]})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    async fn claim(&self, c: &Caller, p: &str, t: &Value, policy: i64) -> Value {
        self.ack(c, p, policy).await;
        let (s,v)=self.call(c,"POST",&format!("/api/v1/projects/{p}/claims"),json!({"task_id":t["id"],"expected_task_revision":t["revision"],"mode":"work","policy_revision":policy,"instruction_version":coordinator_core::INSTRUCTION_VERSION})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v["data"]["claim"]["attempt"].clone()
    }
    async fn checkout(&self, c: &Caller, p: &str, attempt: &Value, base: &str) {
        let (s,v)=self.call(c,"POST",&format!("/api/v1/projects/{p}/attempts/{}/checkout",attempt["id"].as_str().unwrap()),json!({"generation":attempt["generation"],"workstation_id":format!("{0}-workstation",c.principal),"identity":Uuid::new_v4().to_string(),"path":"/tmp/workflow-test","branch":"workflow-test","base_revision":base,"clean":true})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }
    async fn check_job(
        &self,
        p: &str,
        activity: &Value,
        attempt: &Value,
        source_revision: &str,
        source_tree: &str,
    ) -> String {
        let reservation = Uuid::new_v4().to_string();
        let job = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO reservations(id,project_id,attempt_id,generation,state,created_by,created_at,released_at,released_by,release_reason) VALUES(?,?,?,?,'released',?,?,?,?,'workflow check complete')")
            .bind(&reservation).bind(p).bind(attempt["id"].as_str().unwrap()).bind(attempt["generation"].as_i64().unwrap()).bind(&self.c.principal).bind(self.state.now()).bind(self.state.now()).bind(&self.c.principal).execute(&self.state.pool).await.unwrap();
        sqlx::query("INSERT INTO jobs(id,producer_id,project_id,task_id,attempt_id,generation,runner_instance_id,workstation_id,label,source_revision,source_tree,reservation_id,state,last_sequence,last_observed_at,exit_code,inputs_unchanged,summary,created_at,check_identity,check_version,check_environment) VALUES(?,?,?,?,?,?,?,?,?,?,?,?, 'succeeded',1,?,0,1,'passed',?,?,?,?)")
            .bind(&job).bind(Uuid::new_v4().to_string()).bind(p).bind(activity["activity_task_id"].as_str().unwrap()).bind(attempt["id"].as_str().unwrap()).bind(attempt["generation"].as_i64().unwrap()).bind(Uuid::new_v4().to_string()).bind(format!("{}-workstation",self.c.principal)).bind("workspace tests").bind(source_revision).bind(source_tree).bind(&reservation).bind(self.state.now()).bind(self.state.now()).bind("workspace-tests").bind("v1").bind("linux-ci").execute(&self.state.pool).await.unwrap();
        job
    }
    #[allow(clippy::too_many_arguments)]
    async fn submit(
        &self,
        c: &Caller,
        p: &str,
        t: &Value,
        a: &Value,
        kind: &str,
        policy: i64,
        repo: Option<&str>,
        base: Option<&str>,
        candidate: Option<&str>,
        tree: Option<&str>,
    ) -> Value {
        let candidate_remote: Option<String> = if kind == "code" {
            sqlx::query_scalar(
                "SELECT canonical_repository_key FROM workflow_policies WHERE project_id=?",
            )
            .bind(p)
            .fetch_one(&self.state.pool)
            .await
            .unwrap()
        } else {
            None
        };
        let candidate_ref = (kind == "code")
            .then(|| format!("refs/agent-coordinator/candidates/{}", Uuid::new_v4()));
        let (s,v)=self.call(c,"POST",&format!("/api/v1/projects/{p}/attempts/{}/submissions",a["id"].as_str().unwrap()),json!({"generation":a["generation"],"task_revision":t["revision"],"project_policy_revision":policy,"workflow_policy_revision":if kind=="code"{1}else{0},"kind":kind,"summary":"candidate ready","acceptance_evidence":[{"criterion":"required behavior verified","evidence":"verified in workflow test"}],"handoff":"review exact evidence","repository":repo,"base_revision":base,"candidate_revision":candidate,"candidate_tree":tree,"candidate_remote":candidate_remote,"candidate_ref":candidate_ref})).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v["data"].clone()
    }
    async fn claim_activity(
        &self,
        c: &Caller,
        p: &str,
        a: &Value,
        policy: i64,
        workflow_policy: i64,
    ) -> (StatusCode, Value) {
        self.claim_activity_as(c, p, a, (policy, workflow_policy), None)
            .await
    }

    /// Claims workflow activity `a`, optionally asserting `review_independence`.
    async fn claim_activity_as(
        &self,
        c: &Caller,
        p: &str,
        a: &Value,
        (policy, workflow_policy): (i64, i64),
        independence: Option<&str>,
    ) -> (StatusCode, Value) {
        if !c.human {
            self.ack(c, p, policy).await;
        }
        let mut body = json!({"expected_submission_id":a["submission_id"],"expected_project_policy_revision":policy,"expected_workflow_policy_revision":workflow_policy});
        if let Some(independence) = independence {
            body["review_independence"] = json!(independence);
        }
        self.call(
            c,
            "POST",
            &format!(
                "/api/v1/projects/{p}/workflow-activities/{}/claim",
                a["id"].as_str().unwrap()
            ),
            body,
        )
        .await
    }

    async fn review_policy(&self, p: &str, mode: &str) {
        let (status, result) = self.call(&self.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"), json!({"expected_revision":1,"review_mode":mode,"recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":false,"automatic_integration":true})).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["data"]["review_mode"], mode);
    }
}

#[tokio::test]
async fn code_submission_requires_a_candidate_remote_and_durable_ref() {
    let f = Fixture::new().await;
    let repository = "https://example.test/checkpoint-required.git";
    let project = f.project("checkpoint-required", repository).await;
    f.policy_none(&project).await;
    f.workflow_policy(&project, "checkpoint-required").await;
    let task = f.task(&project, "code", "Require checkpoint").await;
    let attempt = f.claim(&f.a, &project, &task, 2).await;
    f.checkout(
        &f.a,
        &project,
        &attempt,
        "1111111111111111111111111111111111111111",
    )
    .await;
    let (status, rejected) = f
        .call(
            &f.a,
            "POST",
            &format!(
                "/api/v1/projects/{project}/attempts/{}/submissions",
                attempt["id"].as_str().unwrap()
            ),
            json!({
                "generation":attempt["generation"],"task_revision":task["revision"],
                "project_policy_revision":2,"workflow_policy_revision":1,"kind":"code",
                "summary":"Uncheckpointed candidate","acceptance_evidence":[{"criterion":"required behavior verified","evidence":"local only"}],
                "handoff":"Must remain unsubmitted","repository":repository,
                "base_revision":"1111111111111111111111111111111111111111",
                "candidate_revision":"2222222222222222222222222222222222222222",
                "candidate_tree":"3333333333333333333333333333333333333333"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    assert_eq!(rejected["error"]["code"], "candidate_remote_mismatch");
    let (status, workflow) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{project}/tasks/{}/workflow", task["id"]),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert!(workflow["data"]["submission"].is_null());
}

#[tokio::test]
async fn either_review_accepts_each_actor_for_general_and_code_with_exact_receipts() {
    let f = Fixture::new().await;
    for human in [false, true] {
        for kind in ["general", "code"] {
            let repo = format!("https://example.test/either-{human}-{kind}.git");
            let p = f.project(&format!("either-{human}-{kind}"), &repo).await;
            f.review_policy(&p, "either").await;
            if kind == "code" {
                f.workflow_policy(&p, &repo).await;
            }
            let t = f.task(&p, kind, "Either reviewer").await;
            let owner = f.claim(&f.a, &p, &t, 2).await;
            let base = "1111111111111111111111111111111111111111";
            let candidate = "2222222222222222222222222222222222222222";
            let tree = "3333333333333333333333333333333333333333";
            if kind == "code" {
                f.checkout(&f.a, &p, &owner, base).await;
            }
            let submitted = f
                .submit(
                    &f.a,
                    &p,
                    &t,
                    &owner,
                    kind,
                    2,
                    (kind == "code").then_some(repo.as_str()),
                    (kind == "code").then_some(base),
                    (kind == "code").then_some(candidate),
                    (kind == "code").then_some(tree),
                )
                .await;
            assert_eq!(submitted["work_status"], "waiting_review");
            assert_eq!(
                submitted["activities"].as_array().unwrap().len(),
                if kind == "code" { 2 } else { 1 }
            );
            let review = activity(&submitted, "either_review");
            let workflow_revision = i64::from(kind == "code");
            if kind == "code" {
                let (status, _) = f
                    .claim_activity(&f.c, &p, activity(&submitted, "integration"), 2, 1)
                    .await;
                assert_eq!(status, StatusCode::CONFLICT);
            }
            let (status, denied) = f
                .claim_activity(&f.a, &p, review, 2, workflow_revision)
                .await;
            assert_eq!(status, StatusCode::CONFLICT, "{denied}");
            assert_eq!(denied["error"]["code"], "reviewer_not_independent");
            let reviewer = if human { &f.admin } else { &f.b };
            let (status, claimed) = f
                .claim_activity(reviewer, &p, review, 2, workflow_revision)
                .await;
            assert_eq!(status, StatusCode::OK, "{claimed}");
            let path = format!(
                "/api/v1/projects/{p}/workflow-activities/{}/review",
                review["id"].as_str().unwrap()
            );
            let body = json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"approved","summary":"Reviewed exact evidence","findings":[]});
            let mut invalid = body.clone();
            invalid["findings"] = json!([{"severity":"required","remedy":"Still needs work","evidence":"Unresolved"}]);
            let (status, _) = f.call(reviewer, "POST", &path, invalid).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
            let key = Uuid::new_v4().to_string();
            let (status, approved) =
                call(f.app.clone(), reviewer, "POST", &path, &key, body.clone()).await;
            assert_eq!(status, StatusCode::OK, "{approved}");
            assert_eq!(
                approved["data"]["work_status"],
                if kind == "code" {
                    "waiting_integration"
                } else {
                    "done"
                }
            );
            let (status, replay) = call(f.app.clone(), reviewer, "POST", &path, &key, body).await;
            assert_eq!(status, StatusCode::OK, "{replay}");
            assert_eq!(approved["data"], replay["data"]);
            let (status, _) = f
                .claim_activity(
                    if human { &f.b } else { &f.admin },
                    &p,
                    review,
                    2,
                    workflow_revision,
                )
                .await;
            assert_eq!(status, StatusCode::CONFLICT);
            let (status, history) = f
                .call(
                    &f.a,
                    "GET",
                    &format!(
                        "/api/v1/projects/{p}/tasks/{}/history?kind=reviews",
                        t["id"].as_str().unwrap()
                    ),
                    Value::Null,
                )
                .await;
            assert_eq!(status, StatusCode::OK, "{history}");
            assert!(history.to_string().contains("either_review"));
            assert_eq!(
                sqlx::query_scalar::<_, i64>(
                    "SELECT count(*) FROM review_decisions WHERE submission_id=?"
                )
                .bind(review["submission_id"].as_str().unwrap())
                .fetch_one(&f.state.pool)
                .await
                .unwrap(),
                1
            );
            if kind == "code" {
                let (status, result) = f
                    .claim_activity(&f.c, &p, activity(&submitted, "integration"), 2, 1)
                    .await;
                assert_eq!(status, StatusCode::OK, "{result}");
            }
        }
    }
}

#[tokio::test]
async fn either_review_claim_race_has_one_owner_and_changes_cannot_be_overruled() {
    let f = Fixture::new().await;
    let p = f
        .project("either-race", "https://example.test/race.git")
        .await;
    f.review_policy(&p, "either").await;
    let t = f.task(&p, "general", "Concurrent reviewers").await;
    let owner = f.claim(&f.a, &p, &t, 2).await;
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 2, None, None, None, None)
        .await;
    let review = activity(&submitted, "either_review");
    f.ack(&f.b, &p, 2).await;
    let path = format!(
        "/api/v1/projects/{p}/workflow-activities/{}/claim",
        review["id"].as_str().unwrap()
    );
    let body = json!({"expected_submission_id":review["submission_id"],"expected_project_policy_revision":2,"expected_workflow_policy_revision":0});
    let (agent, human) = tokio::join!(
        f.call(&f.b, "POST", &path, body.clone()),
        f.call(&f.admin, "POST", &path, body)
    );
    assert_eq!(
        [agent.0, human.0]
            .iter()
            .filter(|s| **s == StatusCode::OK)
            .count(),
        1
    );
    assert_eq!(
        [agent.0, human.0]
            .iter()
            .filter(|s| **s == StatusCode::CONFLICT)
            .count(),
        1
    );
    let (winner, loser, claimed) = if agent.0 == StatusCode::OK {
        (&f.b, &f.admin, agent.1)
    } else {
        (&f.admin, &f.b, human.1)
    };
    let path = format!(
        "/api/v1/projects/{p}/workflow-activities/{}/review",
        review["id"].as_str().unwrap()
    );
    let body = json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"changes_requested","summary":"Fix the issue","findings":[{"severity":"required","remedy":"Correct the behavior","evidence":"Review evidence"}]});
    let (status, _) = f.call(loser, "POST", &path, body.clone()).await;
    assert!(status.is_client_error());
    let (status, result) = f.call(winner, "POST", &path, body).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["data"]["phase"], "revision_needed");
    let (status, _) = f.claim_activity(loser, &p, review, 2, 0).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = f.call(winner, "POST", &path, json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"approved","summary":"Cannot replace decision","findings":[]})).await;
    assert_eq!(status, StatusCode::CONFLICT);
}

#[tokio::test]
async fn both_review_still_requires_two_approvals() {
    let f = Fixture::new().await;
    let p = f
        .project("both-approvals", "https://example.test/and.git")
        .await;
    f.review_policy(&p, "both").await;
    let t = f.task(&p, "general", "Two approvals").await;
    let owner = f.claim(&f.a, &p, &t, 2).await;
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 2, None, None, None, None)
        .await;
    for (reviewer, kind, expected) in [
        (&f.b, "agent_review", "waiting_review"),
        (&f.admin, "human_review", "done"),
    ] {
        let review = activity(&submitted, kind);
        let (status, claimed) = f.claim_activity(reviewer, &p, review, 2, 0).await;
        assert_eq!(status, StatusCode::OK, "{claimed}");
        let (status, result) = f.call(reviewer, "POST", &format!("/api/v1/projects/{p}/workflow-activities/{}/review", review["id"].as_str().unwrap()), json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"approved","summary":"Reviewed","findings":[]})).await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(result["data"]["work_status"], expected);
    }
}

#[tokio::test]
async fn either_review_rechecks_late_contributions_and_policy_changes() {
    let f = Fixture::new().await;
    let p = f
        .project("either-guards", "https://example.test/guards.git")
        .await;
    f.review_policy(&p, "either").await;
    let t = f.task(&p, "general", "Review guards").await;
    let owner = f.claim(&f.a, &p, &t, 2).await;
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 2, None, None, None, None)
        .await;
    let review = activity(&submitted, "either_review");
    let (status, claimed) = f.claim_activity(&f.b, &p, review, 2, 0).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    sqlx::query("INSERT INTO task_contributors(task_id,principal_id,session_id,first_contributed_at) VALUES(?,?,?,?)").bind(t["id"].as_str().unwrap()).bind(&f.b.principal).bind(&f.b.session).bind(f.state.now()).execute(&f.state.pool).await.unwrap();
    let path = format!(
        "/api/v1/projects/{p}/workflow-activities/{}/review",
        review["id"].as_str().unwrap()
    );
    let body = json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"approved","summary":"Must reject","findings":[]});
    let (status, rejected) = f.call(&f.b, "POST", &path, body.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    assert_eq!(rejected["error"]["code"], "reviewer_not_independent");
    let (status, result) = f.call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"), json!({"expected_revision":2,"review_mode":"both","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":false,"automatic_integration":true})).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (status, _) = f.call(&f.b, "POST", &path, body).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, _) = f.claim_activity(&f.admin, &p, review, 3, 0).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM review_decisions")
            .fetch_one(&f.state.pool)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn either_review_migration_preserves_old_reviews_and_foreign_key_enforcement() {
    let f = Fixture::new().await;
    let p = f
        .project("migration-review", "https://example.test/migration.git")
        .await;
    let t = f.task(&p, "general", "Saved review").await;
    let owner = f.claim(&f.a, &p, &t, 1).await;
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 1, None, None, None, None)
        .await;
    let review = activity(&submitted, "agent_review");
    let (status, claimed) = f.claim_activity(&f.b, &p, review, 1, 0).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let (status, result) = f.call(&f.b, "POST", &format!("/api/v1/projects/{p}/workflow-activities/{}/review", review["id"].as_str().unwrap()), json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"approved","summary":"Preserve this decision","findings":[]})).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    sqlx::query("UPDATE projects SET rowid=99 WHERE id=?")
        .bind(&p)
        .execute(&f.state.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE workflow_activities SET rowid=77 WHERE id=?")
        .bind(review["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();

    // Build the previous schema from its original, checksummed migrations and
    // populate its unchanged columns with a real saved workflow and decision.
    let migrations = f._dir.path().join("schema17");
    std::fs::create_dir(&migrations).unwrap();
    for migration in sqlx::migrate!("./migrations")
        .iter()
        .filter(|m| m.version <= 17)
    {
        std::fs::write(
            migrations.join(format!(
                "{:04}_{}.sql",
                migration.version,
                migration.description.replace(' ', "_")
            )),
            migration.sql.as_str().as_bytes(),
        )
        .unwrap();
    }
    let database = f._dir.path().join("upgrade.sqlite3");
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
    sqlx::query("ATTACH DATABASE ? AS original")
        .bind(f.state.config.database_path.to_str().unwrap())
        .execute(&mut old)
        .await
        .unwrap();
    for table in [
        "principals",
        "credentials",
        "agent_sessions",
        "browser_sessions",
        "projects",
        "policy_revisions",
        "task_revisions",
        "attempts",
        "task_contributors",
        "submissions",
        "workflow_subjects",
        "workflow_activities",
        "review_decisions",
        "review_findings",
        "instruction_acknowledgments",
    ] {
        // Identifiers come only from the fixed table list above.
        let statement = if table == "submissions" {
            "INSERT INTO main.submissions (
                id,project_id,task_id,attempt_id,kind,task_revision,project_policy_revision,
                workflow_policy_revision,summary,acceptance_evidence_json,handoff,
                canonical_repository_key,repository_url,target_branch,base_revision,
                candidate_revision,candidate_tree,created_by,contributor_session_id,created_at,
                superseded_at
            ) SELECT id,project_id,task_id,attempt_id,kind,task_revision,project_policy_revision,
                workflow_policy_revision,summary,acceptance_evidence_json,handoff,
                canonical_repository_key,repository_url,target_branch,base_revision,
                candidate_revision,candidate_tree,created_by,contributor_session_id,created_at,
                superseded_at FROM original.submissions"
                .to_owned()
        } else if table == "credentials" {
            // Later migrations add credential attributes the old schema lacks.
            "INSERT INTO main.credentials SELECT id,principal_id,token_hash,created_at,
                revoked_at,expires_at,name,issued_by FROM original.credentials"
                .to_owned()
        } else if table == "agent_sessions" {
            // Later migrations add the reported client build the old schema lacks.
            "INSERT INTO main.agent_sessions(id,principal_id,credential_id,workstation_id,
                proof_hash,closed_at,created_at,capabilities,harness,subagent_identity_id,
                parent_session_id)
                SELECT id,principal_id,credential_id,workstation_id,proof_hash,closed_at,
                created_at,capabilities,harness,subagent_identity_id,parent_session_id
                FROM original.agent_sessions"
                .to_owned()
        } else if table == "principals" {
            // Later migrations add the account email columns the old schema lacks.
            "INSERT INTO main.principals(id,name,kind,role,password_hash,disabled_at,
                created_at,revision)
                SELECT id,name,kind,role,password_hash,disabled_at,created_at,revision
                FROM original.principals"
                .to_owned()
        } else if table == "projects" {
            // Later migrations add the integration owner the old schema lacks.
            "INSERT INTO main.projects(id,name,repository_url,target_branch,policy_revision,
                review_mode,recovery_mode,lease_seconds,rules,agent_rule_editing,
                automatic_integration,created_at,allow_subagent_reviews)
                SELECT id,name,repository_url,target_branch,policy_revision,review_mode,
                recovery_mode,lease_seconds,rules,agent_rule_editing,automatic_integration,
                created_at,allow_subagent_reviews FROM original.projects"
                .to_owned()
        } else if table == "workflow_activities" {
            // Later migrations add cancel-reason columns the old schema lacks.
            "INSERT INTO main.workflow_activities(id,project_id,subject_task_id,submission_id,
                activity_task_id,kind,slot,state,created_at,completed_at,canceled_at)
                SELECT id,project_id,subject_task_id,submission_id,activity_task_id,kind,slot,
                state,created_at,completed_at,canceled_at FROM original.workflow_activities"
                .to_owned()
        } else if table == "review_decisions" {
            "INSERT INTO main.review_decisions SELECT activity_id,submission_id,attempt_id,
                reviewer_id,reviewer_session_id,decision,summary,created_at
                FROM original.review_decisions"
                .to_owned()
        } else {
            format!("INSERT INTO main.{table} SELECT * FROM original.{table}")
        };
        sqlx::query(sqlx::AssertSqlSafe(statement))
            .execute(&mut old)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO main.tasks(id,project_id,title,description,acceptance_json,kind,priority,lifecycle,revision,generation,current_attempt_id,blocked_reason,created_at,ready_since) SELECT id,project_id,title,description,acceptance_json,kind,priority,lifecycle,revision,generation,current_attempt_id,blocked_reason,created_at,ready_since FROM original.tasks")
        .execute(&mut old).await.unwrap();
    sqlx::query("UPDATE projects SET rowid=99")
        .execute(&mut old)
        .await
        .unwrap();
    sqlx::query("UPDATE workflow_activities SET rowid=77")
        .execute(&mut old)
        .await
        .unwrap();
    assert!(
        sqlx::query("UPDATE projects SET review_mode='either'")
            .execute(&mut old)
            .await
            .is_err()
    );
    old.close().await.unwrap();
    let upgraded = AppState::open(Config {
        database_path: database,
        ..f.state.config.clone()
    })
    .await
    .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT review_mode FROM projects")
            .fetch_one(&upgraded.pool)
            .await
            .unwrap(),
        "agent"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT rowid FROM projects")
            .fetch_one(&upgraded.pool)
            .await
            .unwrap(),
        99
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT rowid FROM workflow_activities")
            .fetch_one(&upgraded.pool)
            .await
            .unwrap(),
        77
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT summary FROM review_decisions")
            .fetch_one(&upgraded.pool)
            .await
            .unwrap(),
        "Preserve this decision"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pragma_foreign_key_check")
            .fetch_one(&upgraded.pool)
            .await
            .unwrap(),
        0
    );
    sqlx::query("UPDATE projects SET review_mode='either'")
        .execute(&upgraded.pool)
        .await
        .unwrap();
    assert!(
        sqlx::query("UPDATE projects SET review_mode='invalid'")
            .execute(&upgraded.pool)
            .await
            .is_err()
    );
    assert!(
        sqlx::query("UPDATE workflow_activities SET subject_task_id='missing'")
            .execute(&upgraded.pool)
            .await
            .is_err()
    );
    // All pooled request connections, including the migrated one, enforce FKs.
    let mut connections = Vec::new();
    for _ in 0..8 {
        let mut connection = upgraded.pool.acquire().await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("PRAGMA foreign_keys")
                .fetch_one(&mut *connection)
                .await
                .unwrap(),
            1
        );
        connections.push(connection);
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
    .bind(if human { Some("unused") } else { None })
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
        sqlx::query("INSERT INTO agent_sessions(id,principal_id,credential_id,workstation_id,proof_hash,created_at,capabilities,harness) VALUES(?,?,?,?,?,?,'[]','test')").bind(&c.session).bind(&c.principal).bind(&c.credential).bind(format!("{}-workstation",c.principal)).bind(digest(&c.proof)).bind(state.now()).execute(&state.pool).await.unwrap();
    }
    c
}

async fn call(
    app: Router,
    c: &Caller,
    method: &str,
    path: &str,
    key: &str,
    body: Value,
) -> (StatusCode, Value) {
    let mut r = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("idempotency-key", key);
    if c.human {
        r = r
            .header("cookie", format!("coordinator_local={}", c.token))
            .header("origin", "http://127.0.0.1:8080")
            .header(
                "x-csrf-token",
                digest(&format!("coordinator-browser-csrf-v1:{}", c.token)),
            );
    } else {
        r = r
            .header("authorization", format!("Bearer {}", c.token))
            .header("x-coordinator-session", &c.session)
            .header("x-coordinator-session-proof", &c.proof);
    }
    let response = app
        .oneshot(r.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

fn activity<'a>(snapshot: &'a Value, kind: &str) -> &'a Value {
    snapshot["activities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["kind"] == kind && v["status"] != "canceled")
        .unwrap()
}

#[tokio::test]
async fn general_submission_requires_an_independent_reviewer_and_then_completes() {
    let f = Fixture::new().await;
    let p = f
        .project("general-review", "https://example.test/general.git")
        .await;
    let t = f.task(&p, "general", "Prepare release notes").await;
    let owner = f.claim(&f.a, &p, &t, 1).await;
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 1, None, None, None, None)
        .await;
    let review = activity(&submitted, "agent_review");
    let lifecycle_revision: i64 = sqlx::query_scalar("SELECT revision FROM tasks WHERE id=?")
        .bind(t["id"].as_str().unwrap())
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    let (status, protected) = f
        .call(
            &f.admin,
            "POST",
            &format!(
                "/api/v1/projects/{p}/tasks/{}/archive",
                t["id"].as_str().unwrap()
            ),
            json!({"expected_revision":lifecycle_revision,"reason":"Must wait for review."}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{protected}");
    assert_eq!(protected["error"]["code"], "task_workflow_protected");
    let (status, _) = f.claim_activity(&f.a, &p, review, 1, 0).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (status, claimed) = f.claim_activity(&f.b, &p, review, 1, 0).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let attempt = &claimed["data"]["attempt"];
    let (status,done)=f.call(&f.b,"POST",&format!("/api/v1/projects/{p}/workflow-activities/{}/review",review["id"].as_str().unwrap()),json!({"generation":attempt["generation"],"submission_id":review["submission_id"],"decision":"approved","summary":"acceptance evidence is sufficient","findings":[]})).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["data"]["work_status"], "done");
    let lifecycle: String = sqlx::query_scalar("SELECT lifecycle FROM tasks WHERE id=?")
        .bind(t["id"].as_str().unwrap())
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(lifecycle, "done");
}

/// `opened_at` is the moment a task became open: null while planned, the
/// admission time once admitted, and untouched by later edits, dependency
/// completion and a review that sends the task back for revision.
#[tokio::test]
async fn opened_at_is_the_admission_time_and_later_changes_leave_it_alone() {
    const HOUR: i64 = 3_600_000;
    let f = Fixture::new().await;
    let p = f
        .project("opened-at", "https://example.test/opened.git")
        .await;
    let task_path = |t: &Value| format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap());
    let stored = |id: String| {
        let pool = f.state.pool.clone();
        async move {
            sqlx::query_as::<_, (Option<i64>, i64)>(
                "SELECT opened_at,ready_since FROM tasks WHERE id=?",
            )
            .bind(id)
            .fetch_one(&pool)
            .await
            .unwrap()
        }
    };
    let created_at_ms = f.clock.0.load(Ordering::SeqCst);

    // A task created open is opened when it is created.
    let prerequisite = f.task(&p, "general", "Prerequisite").await;
    assert_eq!(prerequisite["opened_at"], prerequisite["created_at"]);
    assert_eq!(
        stored(prerequisite["id"].as_str().unwrap().into()).await.0,
        Some(created_at_ms)
    );

    // A planned task has no opened_at, on create and on every read.
    let (status, created) = f
        .call(
            &f.admin,
            "POST",
            &format!("/api/v1/projects/{p}/tasks"),
            json!({"title":"Planned","description":"workflow test","acceptance_criteria":["required behavior verified"],
                "kind":"general","planned":true,"depends_on":[prerequisite["id"]]}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let planned = created["data"].clone();
    assert_eq!(planned["lifecycle"], "planned");
    assert!(planned["opened_at"].is_null(), "{planned}");
    let (_, read) = f
        .call(&f.admin, "GET", &task_path(&planned), Value::Null)
        .await;
    assert!(read["data"]["opened_at"].is_null(), "{read}");
    let planned_id = planned["id"].as_str().unwrap().to_string();

    // Admission some time after creation records that time, not the creation time.
    f.clock.0.fetch_add(3 * HOUR, Ordering::SeqCst);
    let admitted_ms = f.clock.0.load(Ordering::SeqCst);
    let edit = |t: &Value, title: &str, planned: bool| {
        json!({"expected_revision":t["revision"],"title":title,"description":"workflow test",
            "acceptance_criteria":["required behavior verified"],"priority":2,
            "depends_on":[prerequisite["id"]],"planned":planned})
    };
    let (status, admitted) = f
        .call(
            &f.admin,
            "PATCH",
            &task_path(&planned),
            edit(&planned, "Planned", false),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{admitted}");
    let admitted = admitted["data"].clone();
    assert_eq!(admitted["lifecycle"], "open");
    let opened_at = admitted["opened_at"].clone();
    assert!(opened_at.is_string(), "{admitted}");
    assert_ne!(opened_at, admitted["created_at"], "{admitted}");
    assert_eq!(stored(planned_id.clone()).await.0, Some(admitted_ms));
    // ready_since is a different value: queue order still uses the creation time.
    assert_eq!(stored(planned_id.clone()).await.1, created_at_ms);
    assert_ne!(admitted["ready_since"], opened_at);

    // A later edit leaves it alone.
    f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    let (status, edited) = f
        .call(
            &f.admin,
            "PATCH",
            &task_path(&admitted),
            edit(&admitted, "Renamed", false),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{edited}");
    assert_eq!(edited["data"]["opened_at"], opened_at);

    // Finishing the prerequisite resets ready_since but not opened_at.
    f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    let owner = f.claim(&f.a, &p, &prerequisite, 1).await;
    let submitted = f
        .submit(
            &f.a,
            &p,
            &prerequisite,
            &owner,
            "general",
            1,
            None,
            None,
            None,
            None,
        )
        .await;
    let review = activity(&submitted, "agent_review");
    let (status, claimed) = f.claim_activity(&f.b, &p, review, 1, 0).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let (status,done)=f.call(&f.b,"POST",&format!("/api/v1/projects/{p}/workflow-activities/{}/review",review["id"].as_str().unwrap()),json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"approved","summary":"acceptance evidence is sufficient","findings":[]})).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    let after_dependency = stored(planned_id.clone()).await;
    assert_eq!(after_dependency.0, Some(admitted_ms));
    assert_eq!(after_dependency.1, f.clock.0.load(Ordering::SeqCst));

    // A review that sends the task back for revision leaves it alone too.
    f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    let (_, current) = f
        .call(&f.admin, "GET", &task_path(&admitted), Value::Null)
        .await;
    let current = current["data"].clone();
    let owner = f.claim(&f.a, &p, &current, 1).await;
    let submitted = f
        .submit(
            &f.a, &p, &current, &owner, "general", 1, None, None, None, None,
        )
        .await;
    let review = activity(&submitted, "agent_review");
    let (status, claimed) = f.claim_activity(&f.b, &p, review, 1, 0).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let (status,changed)=f.call(&f.b,"POST",&format!("/api/v1/projects/{p}/workflow-activities/{}/review",review["id"].as_str().unwrap()),json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"changes_requested","summary":"revision required","findings":[{"severity":"required","remedy":"fix the identified issue","evidence":"reviewed exact submission"}]})).await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["data"]["work_status"], "ready");
    let (_, reread) = f
        .call(&f.admin, "GET", &task_path(&admitted), Value::Null)
        .await;
    assert_eq!(reread["data"]["opened_at"], opened_at, "{reread}");
    let after_review = stored(planned_id.clone()).await;
    assert_eq!(after_review.0, Some(admitted_ms));
    assert_eq!(after_review.1, f.clock.0.load(Ordering::SeqCst));

    // Blocking the task and unblocking it resets ready_since but not opened_at.
    f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    let (_, current) = f
        .call(&f.admin, "GET", &task_path(&admitted), Value::Null)
        .await;
    let current = current["data"].clone();
    let owner = f.claim(&f.a, &p, &current, 1).await;
    let (status, released) = f
        .call(&f.a, "POST", &format!("/api/v1/projects/{p}/attempts/{}/release", owner["id"].as_str().unwrap()),
            json!({"generation":owner["generation"],"summary":"Needs a resource that does not exist yet.","blocked":true}))
        .await;
    assert_eq!(status, StatusCode::OK, "{released}");
    let (_, blocked) = f
        .call(&f.admin, "GET", &task_path(&admitted), Value::Null)
        .await;
    assert!(blocked["data"]["blocked_reason"].is_string(), "{blocked}");
    assert_eq!(blocked["data"]["opened_at"], opened_at, "{blocked}");
    f.clock.0.fetch_add(HOUR, Ordering::SeqCst);
    let (status, unblocked) = f
        .call(
            &f.admin,
            "POST",
            &format!("{}/unblock", task_path(&admitted)),
            json!({"expected_revision":blocked["data"]["revision"],"reason":"The resource was created."}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{unblocked}");
    assert!(
        unblocked["data"]["task"]["blocked_reason"].is_null(),
        "{unblocked}"
    );
    assert_eq!(
        unblocked["data"]["task"]["opened_at"], opened_at,
        "{unblocked}"
    );
    let after_unblock = stored(planned_id.clone()).await;
    assert_eq!(after_unblock.0, Some(admitted_ms));
    assert_eq!(after_unblock.1, f.clock.0.load(Ordering::SeqCst));

    // Returning the task to planned clears it; the next admission records its own time.
    let (_, current) = f
        .call(&f.admin, "GET", &task_path(&admitted), Value::Null)
        .await;
    let current = current["data"].clone();
    let (status, replanned) = f
        .call(
            &f.admin,
            "PATCH",
            &task_path(&current),
            edit(&current, "Renamed", true),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{replanned}");
    assert!(replanned["data"]["opened_at"].is_null(), "{replanned}");
}

#[tokio::test]
async fn task_processing_distinguishes_queued_active_and_lapsed_review_and_live_work() {
    let f = Fixture::new().await;
    let p = f
        .project("processing-stage", "https://example.test/processing.git")
        .await;
    let t = f.task(&p, "general", "Show processing stages").await;
    let id = t["id"].as_str().unwrap();
    let show = |c: &Caller| {
        let path = format!("/api/v1/projects/{p}/tasks/{id}");
        let list = format!("/api/v1/projects/{p}/tasks");
        let f = &f;
        let c = c.clone();
        async move {
            let (_, one) = f.call(&c, "GET", &path, Value::Null).await;
            let (_, all) = f.call(&c, "GET", &list, Value::Null).await;
            let listed = all["data"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["id"] == one["data"]["id"])
                .cloned()
                .unwrap();
            assert_eq!(
                one["data"]["processing"], listed["processing"],
                "{one} {all}"
            );
            (one["data"].clone(), listed)
        }
    };
    let (ready, _) = show(&f.a).await;
    assert!(ready["processing"].is_null(), "{ready}");
    let owner = f.claim(&f.a, &p, &t, 1).await;
    let (working, _) = show(&f.a).await;
    assert_eq!(working["work_status"], "in_progress");
    assert_eq!(working["processing"]["kind"], "work");
    assert_eq!(working["processing"]["stage"], "in_progress");
    assert_eq!(working["processing"]["active"], true);
    assert!(working["processing"]["holders"][0]["name"].is_string());
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 1, None, None, None, None)
        .await;
    let (queued, _) = show(&f.a).await;
    assert_eq!(queued["work_status"], "waiting_review");
    assert_eq!(
        queued["processing"]["stage"], "awaiting_reviewer",
        "{queued}"
    );
    assert_eq!(queued["processing"]["active"], false);
    assert_eq!(queued["processing"]["holders"], json!([]));
    let review = activity(&submitted, "agent_review");
    let (status, claimed) = f.claim_activity(&f.b, &p, review, 1, 0).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let (active, _) = show(&f.a).await;
    assert_eq!(active["work_status"], "waiting_review");
    assert_eq!(active["processing"]["kind"], "review");
    assert_eq!(active["processing"]["stage"], "in_review", "{active}");
    assert_eq!(active["processing"]["active"], true);
    assert_eq!(active["processing"]["holders"][0]["role"], "reviewer");
    assert!(active["processing"]["holders"][0]["name"].is_string());
    sqlx::query("UPDATE attempts SET expires_at=? WHERE id=?")
        .bind(f.state.now() - 1)
        .bind(claimed["data"]["attempt"]["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();
    let (lapsed, _) = show(&f.a).await;
    assert_eq!(
        lapsed["processing"]["stage"], "review_lease_expired",
        "{lapsed}"
    );
    assert_eq!(lapsed["processing"]["active"], false);
    assert_eq!(lapsed["processing"]["holders"], json!([]));
}

#[tokio::test]
async fn a_pending_scoped_decision_keeps_a_task_blocked_while_its_review_lease_is_live() {
    let f = Fixture::new().await;
    let p = f
        .project("blocked-live-review", "https://example.test/blocked.git")
        .await;
    let t = f.task(&p, "general", "Blocked while reviewed").await;
    let id = t["id"].as_str().unwrap();
    let owner = f.claim(&f.a, &p, &t, 1).await;
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 1, None, None, None, None)
        .await;
    let review = activity(&submitted, "agent_review");
    let review_task = review["activity_task_id"].as_str().unwrap();
    let (status, claimed) = f.claim_activity(&f.b, &p, review, 1, 0).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    // The detail and the list must agree for the subject and for the review activity's task.
    let show = |task: String| {
        let f = &f;
        let p = p.clone();
        async move {
            let (_, one) = f
                .call(
                    &f.a,
                    "GET",
                    &format!("/api/v1/projects/{p}/tasks/{task}"),
                    Value::Null,
                )
                .await;
            let (_, all) = f
                .call(
                    &f.a,
                    "GET",
                    &format!("/api/v1/projects/{p}/tasks"),
                    Value::Null,
                )
                .await;
            // Review activity tasks are not listed; the subject must agree in both views.
            if let Some(listed) = all["data"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|item| item["id"] == one["data"]["id"])
            {
                assert_eq!(one["data"]["work_status"], listed["work_status"]);
                assert_eq!(
                    one["data"]["processing"], listed["processing"],
                    "{one} {all}"
                );
            }
            one["data"].clone()
        }
    };
    let live = show(id.to_owned()).await;
    assert_eq!(live["work_status"], "waiting_review");
    assert_eq!(live["processing"]["stage"], "in_review", "{live}");
    assert_eq!(live["processing"]["active"], true);
    let live_review = show(review_task.to_owned()).await;
    assert_eq!(live_review["work_status"], "in_progress", "{live_review}");
    assert_eq!(live_review["processing"]["kind"], "work");

    for (scoped, label) in [
        (&t, "subject"),
        (
            &json!({"id":review_task,"revision":live_review["revision"]}),
            "review activity",
        ),
    ] {
        let (status, decision) = f.call(&f.a, "POST", &format!("/api/v1/projects/{p}/decisions"), json!({
            "question":format!("May the {label} proceed?"),"options":["Proceed","Wait"],"rationale":"Confirm the environment first",
            "required_actor":"human","affected_tasks":[{"task_id":scoped["id"],"task_revision":scoped["revision"]}],
            "policy_revision":1,"environment":"test","conditions":"Operator checked the target","expires_at":null
        })).await;
        assert_eq!(status, StatusCode::OK, "{decision}");
        let blocked = show(id.to_owned()).await;
        let blocked_review = show(review_task.to_owned()).await;
        // The live lease stays recorded in the workflow evidence but is not processing.
        let expected = if label == "subject" {
            [&blocked]
        } else {
            [&blocked_review]
        };
        for task in expected {
            assert_eq!(task["work_status"], "blocked", "{label}: {task}");
            assert!(task["processing"].is_null(), "{label}: {task}");
        }
        let lease = blocked["workflow"]["activities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["id"] == review["id"])
            .unwrap();
        assert_eq!(lease["status"], "active", "{label}: {blocked}");
        assert_eq!(lease["current_attempt"]["valid_by_time"], true);
        let answer_path = format!(
            "/api/v1/projects/{p}/decisions/{}/answer",
            decision["data"]["id"].as_str().unwrap()
        );
        let answer = json!({"expected_generation":1,"disposition":"allow","answer":"Proceed","rationale":"Target inspected","conditions_confirmed":true});
        let (status, answered) = f.call(&f.admin, "POST", &answer_path, answer).await;
        assert_eq!(status, StatusCode::OK, "{answered}");
        // Resolving it while the same lease is valid restores the review processing.
        let restored = show(id.to_owned()).await;
        assert_eq!(
            restored["work_status"], "waiting_review",
            "{label}: {restored}"
        );
        assert_eq!(
            restored["processing"]["stage"], "in_review",
            "{label}: {restored}"
        );
        assert_eq!(restored["processing"]["active"], true);
        let restored_review = show(review_task.to_owned()).await;
        assert_eq!(
            restored_review["work_status"], "in_progress",
            "{label}: {restored_review}"
        );
        assert_eq!(restored_review["processing"]["kind"], "work");
    }

    // A pending decision and an expired lease: blocked, never an active review.
    let (status, decision) = f.call(&f.a, "POST", &format!("/api/v1/projects/{p}/decisions"), json!({
        "question":"May this proceed again?","options":["Proceed","Wait"],"rationale":"Confirm again",
        "required_actor":"human","affected_tasks":[{"task_id":t["id"],"task_revision":t["revision"]}],
        "policy_revision":1,"environment":"test","conditions":"Operator checked the target","expires_at":null
    })).await;
    assert_eq!(status, StatusCode::OK, "{decision}");
    sqlx::query("UPDATE attempts SET expires_at=? WHERE id=?")
        .bind(f.state.now() - 1)
        .bind(claimed["data"]["attempt"]["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();
    let expired = show(id.to_owned()).await;
    assert_eq!(expired["work_status"], "blocked", "{expired}");
    assert!(expired["processing"].is_null(), "{expired}");
}

const BASE: &str = "1111111111111111111111111111111111111111";

async fn register_child(f: &Fixture, parent: &Caller, p: &str, name: &str) -> (Caller, Value) {
    let child = Caller {
        session: Uuid::new_v4().to_string(),
        proof: secret(),
        ..parent.clone()
    };
    let body = json!({"session_id":child.session,"workstation_id":"child-workstation","harness":"test-child","capabilities":["code"],"subagent":{"project_id":p,"name":name,"parent_session_id":parent.session}});
    let (status, response) = register_session(f, &child, body).await;
    assert_eq!(status, StatusCode::OK, "{response}");
    (child, response["data"].clone())
}

async fn register_session(f: &Fixture, c: &Caller, body: Value) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/sessions")
        .header("content-type", "application/json")
        .header("idempotency-key", Uuid::new_v4().to_string())
        .header("authorization", format!("Bearer {}", c.token))
        .header("x-coordinator-session-proof", &c.proof)
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = f.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn subagent_review_opt_in_preserves_identity_contributions_and_default_guards() {
    for enabled in [false, true] {
        let f = Fixture::new().await;
        let p = f
            .project("subagent-review", "https://example.test/children.git")
            .await;
        let (status, policy) = f.call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"), json!({"expected_revision":1,"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":true,"automatic_integration":true,"allow_subagent_reviews":enabled})).await;
        assert_eq!(status, StatusCode::OK, "{policy}");
        let (status, _) = f.call(&f.a, "PATCH", &format!("/api/v1/projects/{p}/policy"), json!({"expected_revision":2,"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":true,"automatic_integration":true,"allow_subagent_reviews":!enabled})).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (helper, original) = register_child(&f, &f.a, &p, "implementation-helper").await;
        let (reviewer, _) = register_child(&f, &f.a, &p, "reviewer").await;
        let t = f.task(&p, "general", "Child reviewer").await;
        let owner = f.claim(&f.a, &p, &t, 2).await;
        let checkpoint_path = format!(
            "/api/v1/projects/{p}/attempts/{}/checkpoints",
            owner["id"].as_str().unwrap()
        );
        let checkpoint = json!({"generation":owner["generation"],"summary":"Register helper before delegation","contributor_session_ids":[helper.session]});
        let mut invalid_checkpoint = checkpoint.clone();
        invalid_checkpoint["contributor_session_ids"] = json!([helper.session, "missing-session"]);
        let (status, _) = f
            .call(&f.a, "POST", &checkpoint_path, invalid_checkpoint)
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let helpers: i64 =
            sqlx::query_scalar("SELECT count(*) FROM task_contributors WHERE session_id=?")
                .bind(&helper.session)
                .fetch_one(&f.state.pool)
                .await
                .unwrap();
        assert_eq!(
            helpers, 0,
            "invalid checkpoint must roll back every contribution"
        );
        let (status, saved) = f.call(&f.a, "POST", &checkpoint_path, checkpoint).await;
        assert_eq!(status, StatusCode::OK, "{saved}");
        let (helper_resumed, resumed) = register_child(&f, &f.a, &p, "implementation-helper").await;
        assert_eq!(
            original["subagent_identity_id"],
            resumed["subagent_identity_id"]
        );
        let ordinary = Caller {
            session: Uuid::new_v4().to_string(),
            proof: secret(),
            ..f.a.clone()
        };
        let (status, registered) = register_session(&f, &ordinary, json!({"session_id":ordinary.session,"workstation_id":"ordinary","harness":"ordinary","capabilities":[]})).await;
        assert_eq!(status, StatusCode::OK, "{registered}");
        let other_project = f
            .project("other-project", "https://example.test/other.git")
            .await;
        let (other_child, _) = register_child(&f, &f.a, &other_project, "reviewer").await;
        let submitted = f
            .submit(&f.a, &p, &t, &owner, "general", 2, None, None, None, None)
            .await;
        let review = activity(&submitted, "agent_review");
        for contributor in [&f.a, &helper, &helper_resumed, &ordinary, &other_child] {
            let (status, rejected) = f.claim_activity(contributor, &p, review, 2, 0).await;
            assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
            assert_eq!(rejected["error"]["code"], "reviewer_not_independent");
        }
        let (status, claimed) = f.claim_activity(&reviewer, &p, review, 2, 0).await;
        if enabled {
            assert_eq!(status, StatusCode::OK, "{claimed}");
            let attempt = &claimed["data"]["attempt"];
            let (status, done) = f.call(&reviewer, "POST", &format!("/api/v1/projects/{p}/workflow-activities/{}/review", review["id"].as_str().unwrap()), json!({"generation":attempt["generation"],"submission_id":review["submission_id"],"decision":"approved","summary":"Independent child inspected evidence","findings":[]})).await;
            assert_eq!(status, StatusCode::OK, "{done}");
            assert_eq!(done["data"]["work_status"], "done");
            let next = f
                .task(&p, "general", "Parent continues after child review")
                .await;
            let continued = f.claim(&f.a, &p, &next, 2).await;
            assert_eq!(continued["task_id"], next["id"]);
        } else {
            assert_eq!(status, StatusCode::CONFLICT, "{claimed}");
            assert_eq!(claimed["error"]["code"], "reviewer_not_independent");
        }
    }
}

/// A project allowing subagent reviews, with a submitted task whose owner
/// `f.a` is the contributor; returns the project and its agent review.
async fn subagent_review_subject(f: &Fixture, name: &str) -> (String, Value) {
    let p = subagent_review_project(f, name).await;
    (p.clone(), submitted_review(f, &p, &f.a).await)
}

/// A project whose human-managed policy allows subagent reviews.
async fn subagent_review_project(f: &Fixture, name: &str) -> String {
    let p = f
        .project(name, &format!("https://example.test/{name}.git"))
        .await;
    let (status, policy) = f.call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"), json!({"expected_revision":1,"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":true,"automatic_integration":true,"allow_subagent_reviews":true})).await;
    assert_eq!(status, StatusCode::OK, "{policy}");
    p
}

/// Claims and submits a new task in `p` as `owner`; returns its agent review.
async fn submitted_review(f: &Fixture, p: &str, owner: &Caller) -> Value {
    let t = f.task(p, "general", "Launch independence").await;
    let attempt = f.claim(owner, p, &t, 2).await;
    let submitted = f
        .submit(owner, p, &t, &attempt, "general", 2, None, None, None, None)
        .await;
    activity(&submitted, "agent_review").clone()
}

/// Posts a review decision for `review`, optionally recording `independence`.
async fn decide_review(
    f: &Fixture,
    c: &Caller,
    p: &str,
    (review, generation): (&Value, &Value),
    independence: Option<&str>,
) -> (StatusCode, Value) {
    let mut body = json!({"generation":generation,"submission_id":review["submission_id"],"decision":"approved","summary":"Inspected the evidence","findings":[]});
    if let Some(independence) = independence {
        body["review_independence"] = json!(independence);
    }
    let path = format!(
        "/api/v1/projects/{p}/workflow-activities/{}/review",
        review["id"].as_str().unwrap()
    );
    f.call(c, "POST", &path, body).await
}

#[tokio::test]
async fn distinct_launch_claim_refuses_a_reviewer_sharing_a_contributor_launch() {
    let f = Fixture::new().await;
    let (p, review) = subagent_review_subject(&f, "launch-claim").await;
    let (sibling, _) = register_child(&f, &f.a, &p, "same-launch-reviewer").await;
    let (grandchild, _) = register_child(&f, &sibling, &p, "nested-reviewer").await;
    for reviewer in [&sibling, &grandchild] {
        let (status, refused) = f
            .claim_activity_as(reviewer, &p, &review, (2, 0), Some("distinct_launch"))
            .await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["error"]["code"], "reviewer_shares_launch");
    }
    let (status, invalid) = f
        .claim_activity_as(&sibling, &p, &review, (2, 0), Some("same_room"))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
    let (status, claimed) = f
        .claim_activity_as(&f.b, &p, &review, (2, 0), Some("distinct_launch"))
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let generation = &claimed["data"]["attempt"]["generation"];
    let (status, done) =
        decide_review(&f, &f.b, &p, (&review, generation), Some("distinct_launch")).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["data"]["work_status"], "done");
}

#[tokio::test]
async fn distinct_launch_decision_refuses_a_same_launch_subagent_that_may_still_review() {
    let f = Fixture::new().await;
    let (p, review) = subagent_review_subject(&f, "launch-decision").await;
    let (sibling, _) = register_child(&f, &f.a, &p, "same-launch-reviewer").await;
    let (status, claimed) = f
        .claim_activity_as(&sibling, &p, &review, (2, 0), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let generation = &claimed["data"]["attempt"]["generation"];
    let (status, refused) = decide_review(
        &f,
        &sibling,
        &p,
        (&review, generation),
        Some("distinct_launch"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "reviewer_shares_launch");
    let (status, done) = decide_review(&f, &sibling, &p, (&review, generation), None).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["data"]["work_status"], "done");
}

/// Records, as the integrator would, that `review`'s landing range carries
/// the commits of `stacked` (plan-final §2.2 item 5a).
async fn record_stacked_task(f: &Fixture, p: &str, review: &Value, stacked: &Value) {
    sqlx::query("INSERT INTO integrator_results(id,project_id,submission_id,t0,t0_tree,c,r,r_tree,landing_range_json,roster_json,created_by,created_at,contributor_tasks_json) SELECT ?,?,?,'t0','t0t','c','r','rt','[]','[]',principal_id,0,json_array(?) FROM agent_sessions WHERE id=?")
        .bind(Uuid::new_v4().to_string()).bind(p).bind(review["submission_id"].as_str().unwrap())
        .bind(stacked["id"].as_str().unwrap()).bind(&f.b.session)
        .execute(&f.state.pool).await.unwrap();
}

#[tokio::test]
async fn distinct_launch_refuses_a_reviewer_sharing_a_landing_range_contributor_launch() {
    let f = Fixture::new().await;
    let (p, review) = subagent_review_subject(&f, "launch-stacked").await;
    let stacked = f.task(&p, "general", "Stacked under the subject").await;
    f.claim(&f.b, &p, &stacked, 2).await;
    record_stacked_task(&f, &p, &review, &stacked).await;
    let (reviewer, _) = register_child(&f, &f.b, &p, "stacked-launch-reviewer").await;
    let (status, refused) = f
        .claim_activity_as(&reviewer, &p, &review, (2, 0), Some("distinct_launch"))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "reviewer_shares_launch");
    let (status, claimed) = f
        .claim_activity_as(&reviewer, &p, &review, (2, 0), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
}

#[tokio::test]
async fn distinct_launch_allows_a_subagent_of_another_launch_of_the_same_principal() {
    let f = Fixture::new().await;
    let (p, review) = subagent_review_subject(&f, "launch-elsewhere").await;
    let elsewhere = Caller {
        session: Uuid::new_v4().to_string(),
        proof: secret(),
        ..f.a.clone()
    };
    let body = json!({"session_id":elsewhere.session,"workstation_id":"elsewhere","harness":"other-launch","capabilities":[]});
    let (status, registered) = register_session(&f, &elsewhere, body).await;
    assert_eq!(status, StatusCode::OK, "{registered}");
    let (reviewer, _) = register_child(&f, &elsewhere, &p, "separate-launch-reviewer").await;
    let (status, claimed) = f
        .claim_activity_as(&reviewer, &p, &review, (2, 0), Some("distinct_launch"))
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let generation = &claimed["data"]["attempt"]["generation"];
    let (status, done) = decide_review(
        &f,
        &reviewer,
        &p,
        (&review, generation),
        Some("distinct_launch"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{done}");
}

/// Re-parents `session` under a fresh chain of `links` recorded sessions whose
/// top link's parent is `root`, as registration would have recorded them.
async fn nest_under(f: &Fixture, session: &str, root: &str, links: usize) {
    let mut parent = root.to_owned();
    for _ in 0..links {
        let link = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO agent_sessions(id,principal_id,credential_id,workstation_id,proof_hash,created_at,capabilities,harness,parent_session_id) SELECT ?,principal_id,credential_id,workstation_id,proof_hash,created_at,capabilities,harness,? FROM agent_sessions WHERE id=?")
            .bind(&link).bind(&parent).bind(session).execute(&f.state.pool).await.unwrap();
        parent = link;
    }
    sqlx::query("UPDATE agent_sessions SET parent_session_id=? WHERE id=?")
        .bind(&parent)
        .bind(session)
        .execute(&f.state.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn distinct_launch_fails_closed_for_a_reviewer_nested_beyond_the_walk_cap() {
    let f = Fixture::new().await;
    let (p, review) = subagent_review_subject(&f, "launch-deep-reviewer").await;
    let (deep, _) = register_child(&f, &f.b, &p, "deep-reviewer").await;
    nest_under(&f, &deep.session, &f.a.session, 64).await;
    let (status, refused) = f
        .claim_activity_as(&deep, &p, &review, (2, 0), Some("distinct_launch"))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "reviewer_shares_launch");
    let (status, claimed) = f.claim_activity_as(&deep, &p, &review, (2, 0), None).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let generation = &claimed["data"]["attempt"]["generation"];
    let (status, refused) = decide_review(
        &f,
        &deep,
        &p,
        (&review, generation),
        Some("distinct_launch"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "reviewer_shares_launch");
}

#[tokio::test]
async fn distinct_launch_fails_closed_for_a_contributor_nested_beyond_the_walk_cap() {
    let f = Fixture::new().await;
    let p = subagent_review_project(&f, "launch-deep-contributor").await;
    let (deep, _) = register_child(&f, &f.a, &p, "deep-contributor").await;
    nest_under(&f, &deep.session, &f.a.session, 64).await;
    let review = submitted_review(&f, &p, &deep).await;
    let (reviewer, _) = register_child(&f, &f.a, &p, "shallow-reviewer").await;
    let (status, refused) = f
        .claim_activity_as(&reviewer, &p, &review, (2, 0), Some("distinct_launch"))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "reviewer_shares_launch");
}

/// A session nested under `root` through exactly `LAUNCH_WALK_CAP` (64) parent
/// hops is the deepest one whose launch still resolves: one link fewer than
/// the 64 links that push it past the cap.
const DEEPEST_RESOLVABLE_LINKS: usize = 63;

#[tokio::test]
async fn distinct_launch_resolves_a_reviewer_exactly_at_the_walk_cap() {
    let f = Fixture::new().await;
    let (p, review) = subagent_review_subject(&f, "launch-cap-reviewer").await;
    let (deep, _) = register_child(&f, &f.b, &p, "cap-reviewer").await;
    nest_under(&f, &deep.session, &f.b.session, DEEPEST_RESOLVABLE_LINKS).await;
    let (status, claimed) = f
        .claim_activity_as(&deep, &p, &review, (2, 0), Some("distinct_launch"))
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let generation = &claimed["data"]["attempt"]["generation"];
    let (status, done) = decide_review(
        &f,
        &deep,
        &p,
        (&review, generation),
        Some("distinct_launch"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["data"]["work_status"], "done");
}

#[tokio::test]
async fn distinct_launch_still_refuses_a_reviewer_at_the_walk_cap_that_shares_a_launch() {
    let f = Fixture::new().await;
    let (p, review) = subagent_review_subject(&f, "launch-cap-shared").await;
    let (deep, _) = register_child(&f, &f.b, &p, "cap-shared-reviewer").await;
    nest_under(&f, &deep.session, &f.a.session, DEEPEST_RESOLVABLE_LINKS).await;
    let (status, refused) = f
        .claim_activity_as(&deep, &p, &review, (2, 0), Some("distinct_launch"))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "reviewer_shares_launch");
}

#[tokio::test]
async fn distinct_launch_resolves_a_contributor_exactly_at_the_walk_cap() {
    let f = Fixture::new().await;
    let p = subagent_review_project(&f, "launch-cap-contributor").await;
    let (deep, _) = register_child(&f, &f.a, &p, "cap-contributor").await;
    nest_under(&f, &deep.session, &f.a.session, DEEPEST_RESOLVABLE_LINKS).await;
    let review = submitted_review(&f, &p, &deep).await;
    let (sibling, _) = register_child(&f, &f.a, &p, "cap-same-launch-reviewer").await;
    let (status, refused) = f
        .claim_activity_as(&sibling, &p, &review, (2, 0), Some("distinct_launch"))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "reviewer_shares_launch");
    let (status, claimed) = f
        .claim_activity_as(&f.b, &p, &review, (2, 0), Some("distinct_launch"))
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
}

#[tokio::test]
async fn distinct_launch_refuses_sibling_subagents_of_one_root() {
    let f = Fixture::new().await;
    let p = subagent_review_project(&f, "launch-siblings").await;
    let root = Caller {
        session: Uuid::new_v4().to_string(),
        proof: secret(),
        ..f.a.clone()
    };
    let body = json!({"session_id":root.session,"workstation_id":"root","harness":"root-launch","capabilities":[]});
    let (status, registered) = register_session(&f, &root, body).await;
    assert_eq!(status, StatusCode::OK, "{registered}");
    let (contributor, _) = register_child(&f, &root, &p, "sibling-contributor").await;
    let (reviewer, _) = register_child(&f, &root, &p, "sibling-reviewer").await;
    let review = submitted_review(&f, &p, &contributor).await;
    let (status, refused) = f
        .claim_activity_as(&reviewer, &p, &review, (2, 0), Some("distinct_launch"))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "reviewer_shares_launch");
    let (status, claimed) = f
        .claim_activity_as(&reviewer, &p, &review, (2, 0), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
}

/// Reads `c`'s read-only preconditions preview of `review`.
async fn preview(f: &Fixture, c: &Caller, p: &str, review: &Value) -> Value {
    let id = review["id"].as_str().unwrap();
    let path = format!("/api/v1/projects/{p}/preconditions/{id}");
    let (status, preview) = f.call(c, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    preview["data"].clone()
}

#[tokio::test]
async fn preconditions_preview_reports_whether_distinct_launch_would_be_accepted() {
    let f = Fixture::new().await;
    let (p, review) = subagent_review_subject(&f, "launch-preview").await;
    let (sibling, _) = register_child(&f, &f.a, &p, "same-launch-reviewer").await;
    f.ack(&sibling, &p, 2).await;
    let shared = preview(&f, &sibling, &p, &review).await;
    assert_eq!(shared["eligible_to_claim"], true, "{shared}");
    assert_eq!(shared["distinct_launch_eligible"], false, "{shared}");
    let extra = &shared["distinct_launch_unmet_preconditions"];
    assert_eq!(extra[0]["code"], "reviewer_shares_launch", "{shared}");
    assert!(
        !shared["unmet_preconditions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["code"] == "reviewer_shares_launch")
    );
    f.ack(&f.b, &p, 2).await;
    let separate = preview(&f, &f.b, &p, &review).await;
    assert_eq!(separate["eligible_to_claim"], true, "{separate}");
    assert_eq!(separate["distinct_launch_eligible"], true, "{separate}");
    assert_eq!(separate["distinct_launch_unmet_preconditions"], json!([]));
}

/// Collects the text of every tracing event so a test can count statements.
#[derive(Clone, Default)]
struct StatementLog(Arc<std::sync::Mutex<Vec<u8>>>);

impl std::io::Write for StatementLog {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Replaces every pooled connection with one that logs its statements.
async fn log_statements(f: &Fixture) {
    use sqlx::ConnectOptions;
    let options = (*f.state.pool.connect_options())
        .clone()
        .log_statements(tracing::log::LevelFilter::Debug)
        .log_slow_statements(
            tracing::log::LevelFilter::Debug,
            std::time::Duration::from_secs(3600),
        );
    f.state.pool.set_connect_options(options);
    let mut held = Vec::new();
    for _ in 0..8 {
        held.push(f.state.pool.acquire().await.unwrap());
    }
    for connection in held {
        drop(connection.detach());
    }
}

#[tokio::test]
async fn preconditions_preview_queries_contributors_once_per_activity() {
    let f = Fixture::new().await;
    let (p, review) = subagent_review_subject(&f, "launch-preview-queries").await;
    let (sibling, _) = register_child(&f, &f.a, &p, "counted-reviewer").await;
    f.ack(&sibling, &p, 2).await;
    log_statements(&f).await;
    // Only this test's connections log statements, and sqlx may emit the event
    // from its worker thread, so the subscriber is global to the test binary.
    let log = StatementLog::default();
    let writer = log.clone();
    tracing::subscriber::set_global_default(
        tracing_subscriber::fmt()
            .without_time()
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .with_writer(move || writer.clone())
            .finish(),
    )
    .unwrap();
    let shared = preview(&f, &sibling, &p, &review).await;
    assert_eq!(shared["distinct_launch_eligible"], false, "{shared}");
    let text = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    let count = |needle: &str| text.matches(needle).count();
    // The independence check reads the subject's contributors once, and the
    // distinct_launch outcome reuses that result: it adds only the launch walk.
    for statement in [
        "contributor_tasks_json IS NOT NULL",
        "JOIN subagent_identities i ON",
        "SELECT count(*) FROM task_contributors tc",
        "SELECT tc.session_id,s.parent_session_id",
        "SELECT id,parent FROM up",
    ] {
        assert_eq!(count(statement), 1, "{statement}: {text}");
    }
}

#[tokio::test]
async fn omitted_subagent_policy_preserves_existing_permission() {
    let f = Fixture::new().await;
    let p = f
        .project("policy-compat", "https://example.test/policy.git")
        .await;
    let mut body = json!({"expected_revision":1,"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":true,"automatic_integration":true,"allow_subagent_reviews":true});
    let (status, _) = f
        .call(
            &f.admin,
            "PATCH",
            &format!("/api/v1/projects/{p}/policy"),
            body.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    body["expected_revision"] = json!(2);
    body.as_object_mut()
        .unwrap()
        .remove("allow_subagent_reviews");
    let (status, policy) = f
        .call(&f.a, "PATCH", &format!("/api/v1/projects/{p}/policy"), body)
        .await;
    assert_eq!(status, StatusCode::OK, "{policy}");
    assert_eq!(policy["data"]["allow_subagent_reviews"], true);
}

#[tokio::test]
async fn subagent_registration_rejects_reparenting_and_foreign_parent() {
    let f = Fixture::new().await;
    let p = f
        .project("child-identity", "https://example.test/identity.git")
        .await;
    let (child, identity) = register_child(&f, &f.a, &p, "child").await;
    let (sibling, _) = register_child(&f, &f.a, &p, "sibling").await;
    let body = json!({"session_id":child.session,"workstation_id":"child-workstation","harness":"test-child","capabilities":["code"],"subagent":{"project_id":p,"name":"child","parent_session_id":sibling.session}});
    let (status, _) = register_session(&f, &child, body.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let mut foreign = body;
    foreign["subagent"]["parent_session_id"] = json!(f.b.session);
    let (status, _) = register_session(&f, &child, foreign).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let (status, got) = f
        .call(
            &child,
            "GET",
            &format!("/api/v1/sessions/{}", child.session),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        got["data"]["subagent_identity_id"],
        identity["subagent_identity_id"]
    );
    assert_eq!(got["data"]["subagent"]["parent_session_id"], f.a.session);
}

#[tokio::test]
async fn review_decision_rechecks_contribution_after_claim() {
    let f = Fixture::new().await;
    let p = f
        .project("late-contributor", "https://example.test/late.git")
        .await;
    let t = f.task(&p, "general", "Late contribution").await;
    let owner = f.claim(&f.a, &p, &t, 1).await;
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 1, None, None, None, None)
        .await;
    let review = activity(&submitted, "agent_review");
    let (status, claimed) = f.claim_activity(&f.b, &p, review, 1, 0).await;
    assert_eq!(status, StatusCode::OK);
    sqlx::query("INSERT INTO task_contributors(task_id,principal_id,session_id,first_contributed_at) VALUES(?,?,?,?)")
        .bind(t["id"].as_str().unwrap()).bind(&f.b.principal).bind(&f.b.session).bind(f.state.now()).execute(&f.state.pool).await.unwrap();
    let (status, rejected) = f.call(&f.b, "POST", &format!("/api/v1/projects/{p}/workflow-activities/{}/review", review["id"].as_str().unwrap()), json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"approved","summary":"Must reject contributor","findings":[]})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    assert_eq!(rejected["error"]["code"], "reviewer_not_independent");
}

#[tokio::test]
async fn submission_lessons_and_artifact_references_commit_together_or_not_at_all() {
    let f = Fixture::new().await;
    let p = f
        .project("shared-submission", "https://example.test/shared.git")
        .await;
    let t = f.task(&p, "general", "Preserve useful evidence").await;
    let owner = f.claim(&f.a, &p, &t, 1).await;
    let path = format!(
        "/api/v1/projects/{p}/attempts/{}/submissions",
        owner["id"].as_str().unwrap()
    );
    let mut body = json!({"generation":owner["generation"],"task_revision":t["revision"],
        "project_policy_revision":1,"workflow_policy_revision":0,"kind":"general",
        "summary":"candidate with durable knowledge","acceptance_evidence":[{"criterion":"required behavior verified","evidence":"observed directly"}],
        "handoff":"Continue from the attached evidence",
        "lessons":[{"kind":"lesson","title":"Keep producer identity","body":"A missing observer is not a failed producer.","status":"observed","scope":{},"provenance_summary":"Learned while validating this task"}],
        "artifact_ids":["missing-artifact"]});
    let (status, _) = f.call(&f.a, "POST", &path, body.clone()).await;
    assert!(status.is_client_error());
    for query in [
        "SELECT count(*) FROM submissions",
        "SELECT count(*) FROM knowledge_records",
    ] {
        let count: i64 = sqlx::query_scalar(query)
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
        assert_eq!(count, 0, "failed submission left records: {query}");
    }
    let active: String = sqlx::query_scalar("SELECT state FROM attempts WHERE id=?")
        .bind(owner["id"].as_str().unwrap())
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(active, "active");
    let (status, artifact) = f.call(&f.a, "POST", &format!("/api/v1/projects/{p}/artifacts"),
        json!({"display_name":"Producer report","media_type":"text/plain","external_url":"https://example.test/report","task_id":t["id"]})).await;
    assert_eq!(status, StatusCode::OK, "{artifact}");
    let artifact_id = artifact
        .pointer("/data/id")
        .or_else(|| artifact.pointer("/data/artifact/id"))
        .unwrap()
        .clone();
    body["artifact_ids"] = json!([artifact_id]);
    let key = "atomic-shared-submission";
    let (status, submitted) = call(f.app.clone(), &f.a, "POST", &path, key, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    let (status, replay) = call(f.app.clone(), &f.a, "POST", &path, key, body).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(submitted["data"], replay["data"]);
    let knowledge: i64 = sqlx::query_scalar("SELECT count(*) FROM knowledge_records")
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    let links: i64 = sqlx::query_scalar("SELECT count(*) FROM submission_artifacts")
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    assert_eq!((knowledge, links), (1, 1));
    assert_eq!(
        submitted["data"]["submission"]["artifact_ids"],
        json!([artifact_id])
    );
    assert_eq!(
        submitted["data"]["submission"]["lesson_ids"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

const BASE_TREE: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

#[tokio::test]
async fn a_pending_subject_decision_blocks_review_completion_but_allows_saving_work() {
    let f = Fixture::new().await;
    let p = f
        .project("scoped-review", "https://example.test/decision.git")
        .await;
    let t = f.task(&p, "general", "Scoped deliverable").await;
    let owner = f.claim(&f.a, &p, &t, 1).await;
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 1, None, None, None, None)
        .await;
    let review = activity(&submitted, "agent_review");
    let (status, claimed) = f.claim_activity(&f.b, &p, review, 1, 0).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let attempt = &claimed["data"]["attempt"];
    let (status, decision) = f.call(&f.a, "POST", &format!("/api/v1/projects/{p}/decisions"), json!({
        "question":"May this deliverable proceed?","options":["Proceed","Wait"],"rationale":"Confirm the environment before completion",
        "required_actor":"human","affected_tasks":[{"task_id":t["id"],"task_revision":t["revision"]}],
        "policy_revision":1,"environment":"test","conditions":"Operator checked the target","expires_at":null
    })).await;
    assert_eq!(status, StatusCode::OK, "{decision}");
    let review_path = format!(
        "/api/v1/projects/{p}/workflow-activities/{}/review",
        review["id"].as_str().unwrap()
    );
    let review_body = json!({"generation":attempt["generation"],"submission_id":review["submission_id"],"decision":"approved","summary":"Evidence checked","findings":[]});
    let (status, blocked) = f
        .call(&f.b, "POST", &review_path, review_body.clone())
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked}");
    assert_eq!(blocked["error"]["code"], "decision_required");
    let (status, checkpoint) = f.call(&f.b, "POST", &format!("/api/v1/projects/{p}/attempts/{}/checkpoints", attempt["id"].as_str().unwrap()), json!({"generation":attempt["generation"],"summary":"Waiting for operator decision","current_action":"Saving review findings","next_step":"Resume after scoped approval","blockers":["Pending decision"]})).await;
    assert_eq!(status, StatusCode::OK, "{checkpoint}");
    let answer_path = format!(
        "/api/v1/projects/{p}/decisions/{}/answer",
        decision["data"]["id"].as_str().unwrap()
    );
    let answer = json!({"expected_generation":1,"disposition":"allow","answer":"Proceed","rationale":"Target inspected","conditions_confirmed":true});
    let (status, _) = f.call(&f.b, "POST", &answer_path, answer.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, answered) = f.call(&f.admin, "POST", &answer_path, answer).await;
    assert_eq!(status, StatusCode::OK, "{answered}");
    let (status, done) = f.call(&f.b, "POST", &review_path, review_body).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["data"]["work_status"], "done");
}

const CANDIDATE: &str = "2222222222222222222222222222222222222222";
const TREE: &str = "3333333333333333333333333333333333333333";
const RESULT: &str = "4444444444444444444444444444444444444444";
const RESULT_TREE: &str = "5555555555555555555555555555555555555555";

async fn code_integration(f: &Fixture, name: &str, canonical: &str) -> (String, Value, Value) {
    let repo = format!("https://example.test/{name}.git");
    let p = f.project(name, &repo).await;
    f.policy_none(&p).await;
    f.workflow_policy(&p, canonical).await;
    let t = f.task(&p, "code", "Implement exact workflow").await;
    let owner = f.claim(&f.a, &p, &t, 2).await;
    f.checkout(&f.a, &p, &owner, BASE).await;
    let submitted = f
        .submit(
            &f.a,
            &p,
            &t,
            &owner,
            "code",
            2,
            Some(&repo),
            Some(BASE),
            Some(CANDIDATE),
            Some(TREE),
        )
        .await;
    (p, t, submitted)
}

#[tokio::test]
async fn exact_success_job_enables_publish_and_atomic_completion() {
    let f = Fixture::new().await;
    let (p, t, submitted) = code_integration(&f, "code-success", "code-success").await;
    let integration = activity(&submitted, "integration").clone();
    let (status, claimed) = f.claim_activity(&f.c, &p, &integration, 2, 1).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let attempt = claimed["data"]["attempt"].clone();
    f.checkout(&f.c, &p, &attempt, CANDIDATE).await;
    let (status,intent)=f.call(&f.c,"POST",&format!("/api/v1/projects/{p}/workflow-activities/{}/publication-intent",integration["id"].as_str().unwrap()),json!({"generation":attempt["generation"],"submission_id":integration["submission_id"],"observed_target_revision":BASE,"observed_target_tree":BASE_TREE,"result_revision":RESULT,"result_tree":RESULT_TREE})).await;
    assert_eq!(status, StatusCode::OK, "{intent}");
    let reservation = Uuid::new_v4().to_string();
    let job = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO reservations(id,project_id,attempt_id,generation,state,created_by,created_at,released_at,released_by,release_reason) VALUES(?,?,?,?,'released',?,?,?,?,'test receipt retained')")
        .bind(&reservation).bind(&p).bind(attempt["id"].as_str().unwrap()).bind(attempt["generation"].as_i64().unwrap()).bind(&f.c.principal).bind(f.state.now()).bind(f.state.now()).bind(&f.c.principal).execute(&f.state.pool).await.unwrap();
    sqlx::query("INSERT INTO jobs(id,producer_id,project_id,task_id,attempt_id,generation,runner_instance_id,workstation_id,label,source_revision,source_tree,reservation_id,state,last_sequence,last_observed_at,exit_code,inputs_unchanged,summary,created_at,check_identity,check_version,check_environment) VALUES(?,?,?,?,?,?,?,?,?,?,?,?, 'succeeded',1,?,0,1,'passed',?,?,?,?)")
        .bind(&job).bind(Uuid::new_v4().to_string()).bind(&p).bind(integration["activity_task_id"].as_str().unwrap()).bind(attempt["id"].as_str().unwrap()).bind(attempt["generation"].as_i64().unwrap()).bind(Uuid::new_v4().to_string()).bind(format!("{}-workstation",f.c.principal)).bind("workspace tests").bind(RESULT).bind(RESULT_TREE).bind(&reservation).bind(f.state.now()).bind(f.state.now()).bind("workspace-tests").bind("v1").bind("linux-ci").execute(&f.state.pool).await.unwrap();
    let (status, detail) = f
        .call(
            &f.c,
            "GET",
            &format!(
                "/api/v1/projects/{p}/workflow-activities/{}",
                integration["id"].as_str().unwrap()
            ),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["data"]["publication_allowed"], true);
    let (status,result)=f.call(&f.c,"POST",&format!("/api/v1/projects/{p}/workflow-activities/{}/integration-result",integration["id"].as_str().unwrap()),json!({"generation":attempt["generation"],"submission_id":integration["submission_id"],"publication_state":"published","observed_target_revision":BASE,"result_revision":RESULT,"result_tree":RESULT_TREE,"check_job_ids":[job],"summary":"published with exact checks"})).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (_, after) = f
        .call(
            &f.c,
            "GET",
            &format!(
                "/api/v1/projects/{p}/workflow-activities/{}",
                integration["id"].as_str().unwrap()
            ),
            json!({}),
        )
        .await;
    assert_eq!(after["data"]["publication_allowed"], false);
    let (status,done)=f.call(&f.c,"POST",&format!("/api/v1/projects/{p}/workflow-activities/{}/finalize",integration["id"].as_str().unwrap()),json!({"generation":attempt["generation"],"submission_id":integration["submission_id"],"observed_target_revision":RESULT,"observed_target_tree":RESULT_TREE})).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["data"]["work_status"], "done");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT lifecycle FROM tasks WHERE id=?")
            .bind(t["id"].as_str().unwrap())
            .fetch_one(&f.state.pool)
            .await
            .unwrap(),
        "done"
    );
}

#[tokio::test]
async fn intent_only_crash_retains_hold_until_human_reconciliation_creates_replacement() {
    let f = Fixture::new().await;
    let (p, _t, submitted) = code_integration(&f, "intent-crash", "intent-crash").await;
    let integration = activity(&submitted, "integration").clone();
    let (_, claimed) = f.claim_activity(&f.c, &p, &integration, 2, 1).await;
    let attempt = claimed["data"]["attempt"].clone();
    f.checkout(&f.c, &p, &attempt, CANDIDATE).await;
    let (status,v)=f.call(&f.c,"POST",&format!("/api/v1/projects/{p}/workflow-activities/{}/publication-intent",integration["id"].as_str().unwrap()),json!({"generation":attempt["generation"],"submission_id":integration["submission_id"],"observed_target_revision":BASE,"observed_target_tree":BASE_TREE,"result_revision":RESULT,"result_tree":RESULT_TREE})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    f.clock.0.fetch_add(600_000, Ordering::SeqCst);
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM integration_holds WHERE activity_id=?")
            .bind(integration["id"].as_str().unwrap())
            .fetch_one(&f.state.pool)
            .await
            .unwrap(),
        "held"
    );
    let (status,reconciled)=f.call(&f.admin,"POST",&format!("/api/v1/projects/{p}/workflow-activities/{}/publication-reconciliation",integration["id"].as_str().unwrap()),json!({"submission_id":integration["submission_id"],"disposition":"published","observed_target_revision":RESULT,"observed_target_tree":RESULT_TREE,"evidence":"publisher process stopped; remote target inspected exactly"})).await;
    assert_eq!(status, StatusCode::OK, "{reconciled}");
    let activities = reconciled["data"]["activities"].as_array().unwrap();
    assert_eq!(
        activities
            .iter()
            .filter(|a| a["kind"] == "integration")
            .count(),
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM integration_holds WHERE activity_id=?")
            .bind(integration["id"].as_str().unwrap())
            .fetch_one(&f.state.pool)
            .await
            .unwrap(),
        "released"
    );
    let (status,blocked)=f.call(&f.admin,"PUT",&format!("/api/v1/projects/{p}/workflow-policy"),json!({"expected_revision":1,"canonical_repository_key":"intent-crash","required_checks":[{"identity":"workspace-tests","version":"v2","environment":"linux-ci"}]})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked}");
    let replacement = activity(&reconciled["data"], "integration").clone();
    let (status, fresh_claim) = f.claim_activity(&f.c, &p, &replacement, 2, 1).await;
    assert_eq!(status, StatusCode::OK, "{fresh_claim}");
    let fresh = fresh_claim["data"]["attempt"].clone();
    f.checkout(&f.c, &p, &fresh, RESULT).await;
    let (status,v)=f.call(&f.c,"POST",&format!("/api/v1/projects/{p}/workflow-activities/{}/publication-intent",replacement["id"].as_str().unwrap()),json!({"generation":fresh["generation"],"submission_id":replacement["submission_id"],"observed_target_revision":RESULT,"observed_target_tree":RESULT_TREE,"result_revision":RESULT,"result_tree":RESULT_TREE})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let job = f
        .check_job(&p, &replacement, &fresh, RESULT, RESULT_TREE)
        .await;
    let (status,v)=f.call(&f.c,"POST",&format!("/api/v1/projects/{p}/workflow-activities/{}/integration-result",replacement["id"].as_str().unwrap()),json!({"generation":fresh["generation"],"submission_id":replacement["submission_id"],"publication_state":"published","observed_target_revision":RESULT,"result_revision":RESULT,"result_tree":RESULT_TREE,"check_job_ids":[job],"summary":"replacement result revalidated"})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status,done)=f.call(&f.c,"POST",&format!("/api/v1/projects/{p}/workflow-activities/{}/finalize",replacement["id"].as_str().unwrap()),json!({"generation":fresh["generation"],"submission_id":replacement["submission_id"],"observed_target_revision":RESULT,"observed_target_tree":RESULT_TREE})).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["data"]["work_status"], "done");
}

#[tokio::test]
async fn expired_integration_attempt_reports_recovery_and_keeps_hold_and_intent() {
    let f = Fixture::new().await;
    let (p, t, submitted) =
        code_integration(&f, "expired-integration", "expired-integration").await;
    let integration = activity(&submitted, "integration").clone();
    let id = integration["id"].as_str().unwrap();
    let (_, claimed) = f.claim_activity(&f.c, &p, &integration, 2, 1).await;
    let attempt = claimed["data"]["attempt"].clone();
    f.checkout(&f.c, &p, &attempt, CANDIDATE).await;
    let (status,v)=f.call(&f.c,"POST",&format!("/api/v1/projects/{p}/workflow-activities/{id}/publication-intent"),json!({"generation":attempt["generation"],"submission_id":integration["submission_id"],"observed_target_revision":BASE,"observed_target_tree":BASE_TREE,"result_revision":RESULT,"result_tree":RESULT_TREE})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, live) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
    assert_eq!(live["data"]["work_status"], "integrating", "{live}");
    f.clock.0.fetch_add(600_000, Ordering::SeqCst);
    // The persisted row stays active: recovery is evaluated when the lease is read.
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM workflow_activities WHERE id=?")
            .bind(id)
            .fetch_one(&f.state.pool)
            .await
            .unwrap(),
        "active"
    );
    let subject = t["id"].as_str().unwrap();
    let (_, detail) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/workflow-activities/{id}"),
            Value::Null,
        )
        .await;
    assert_eq!(detail["data"]["status"], "recovery_required", "{detail}");
    let (_, workflow) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/{subject}/workflow"),
            Value::Null,
        )
        .await;
    assert_eq!(
        workflow["data"]["work_status"], "recovery_required",
        "{workflow}"
    );
    assert_eq!(
        activity(&workflow["data"], "integration")["status"],
        "recovery_required"
    );
    let (_, task) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/{subject}"),
            Value::Null,
        )
        .await;
    assert_eq!(task["data"]["work_status"], "recovery_required", "{task}");
    let (_, list) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks"),
            Value::Null,
        )
        .await;
    let listed = list["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == subject)
        .unwrap();
    assert_eq!(listed["work_status"], "recovery_required", "{list}");
    let (_, orientation) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/orientation"),
            Value::Null,
        )
        .await;
    let oriented = orientation["data"]["workflow_subjects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["task"]["id"] == subject)
        .unwrap();
    assert_eq!(
        oriented["task"]["work_status"], "recovery_required",
        "{oriented}"
    );
    assert_eq!(oriented["workflow"]["work_status"], "recovery_required");
    let (status, digest) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/digest"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{digest}");
    assert_eq!(digest["data"]["hri"]["lapsed_activities"], 1, "{digest}");
    let lapsed = digest["data"]["hri"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["code"] == "activity_lease_lapsed")
        .unwrap();
    assert_eq!(lapsed["activity_id"], id);
    assert_eq!(lapsed["task_id"], subject);
    assert_eq!(lapsed["target_held"], true);
    assert_eq!(lapsed["publication_intent"], true);
    // The hold and the publication intent are preserved for guarded reconciliation.
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM integration_holds WHERE activity_id=?")
            .bind(id)
            .fetch_one(&f.state.pool)
            .await
            .unwrap(),
        "held"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM publication_intents WHERE activity_id=?"
        )
        .bind(id)
        .fetch_one(&f.state.pool)
        .await
        .unwrap(),
        1
    );
}

#[tokio::test]
async fn agent_reconciliation_requires_stopped_publisher_and_exact_fresh_remote_evidence() {
    let f = Fixture::new().await;
    let (p, _t, submitted) = code_integration(&f, "agent-reconcile", "agent-reconcile").await;
    let integration = activity(&submitted, "integration").clone();
    let (_, claimed) = f.claim_activity(&f.c, &p, &integration, 2, 1).await;
    let attempt = claimed["data"]["attempt"].clone();
    f.checkout(&f.c, &p, &attempt, CANDIDATE).await;
    let path = format!(
        "/api/v1/projects/{p}/workflow-activities/{}/publication-intent",
        integration["id"].as_str().unwrap()
    );
    let (status, intent) = f.call(&f.c, "POST", &path, json!({"generation":attempt["generation"],"submission_id":integration["submission_id"],"observed_target_revision":BASE,"observed_target_tree":BASE_TREE,"result_revision":RESULT,"result_tree":RESULT_TREE})).await;
    assert_eq!(status, StatusCode::OK, "{intent}");

    let reconcile_path = format!(
        "/api/v1/projects/{p}/workflow-activities/{}/agent-publication-reconciliation",
        integration["id"].as_str().unwrap()
    );
    let evidence = json!({
        "attempt_id": attempt["id"],
        "generation": attempt["generation"],
        "submission_id": integration["submission_id"],
        "disposition": "published",
        "canonical_repository_key": "agent-reconcile",
        "target_branch": "main",
        "observed_target_revision": RESULT,
        "observed_target_tree": RESULT_TREE,
        "observed_at": f.clock.now_ms(),
        "local_journal_verified": true,
        "publisher_stopped": true,
        "evidence": "publisher process exited; fresh ls-remote observation resolved to the intended commit and tree"
    });
    let mut no_journal = evidence.clone();
    no_journal["local_journal_verified"] = json!(false);
    let (status, journal_rejected) = f.call(&f.c, "POST", &reconcile_path, no_journal).await;
    assert_eq!(status, StatusCode::CONFLICT, "{journal_rejected}");
    assert_eq!(
        journal_rejected["error"]["code"],
        "publication_evidence_incomplete"
    );
    let (status, live_rejected) = f
        .call(&f.c, "POST", &reconcile_path, evidence.clone())
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{live_rejected}");
    assert_eq!(
        live_rejected["error"]["code"],
        "publication_producer_uncertain"
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM integration_holds WHERE activity_id=?")
            .bind(integration["id"].as_str().unwrap())
            .fetch_one(&f.state.pool)
            .await
            .unwrap(),
        "held"
    );

    f.clock.0.fetch_add(600_001, Ordering::SeqCst);
    let mut fresh_evidence = evidence.clone();
    fresh_evidence["observed_at"] = json!(f.clock.now_ms());
    let reconciliation_key = "agent-publication-reconciliation-retry";
    let (status, reconciled) = call(
        f.app.clone(),
        &f.c,
        "POST",
        &reconcile_path,
        reconciliation_key,
        fresh_evidence.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reconciled}");
    let (replay_status, replayed) = call(
        f.app.clone(),
        &f.c,
        "POST",
        &reconcile_path,
        reconciliation_key,
        fresh_evidence,
    )
    .await;
    assert_eq!(replay_status, StatusCode::OK, "{replayed}");
    assert_eq!(
        replayed["data"]["activities"],
        reconciled["data"]["activities"]
    );
    assert_eq!(
        reconciled["data"]["activities"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|a| a["kind"] == "integration")
            .count(),
        2
    );
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM integration_holds WHERE activity_id=?")
            .bind(integration["id"].as_str().unwrap())
            .fetch_one(&f.state.pool)
            .await
            .unwrap(),
        "released"
    );
    let row = sqlx::query(
        "SELECT disposition,evidence,actor_id FROM publication_reconciliations WHERE activity_id=?",
    )
    .bind(integration["id"].as_str().unwrap())
    .fetch_one(&f.state.pool)
    .await
    .unwrap();
    assert_eq!(row.get::<String, _>("disposition"), "published");
    assert!(
        row.get::<String, _>("evidence")
            .contains("local_journal_verified=true; publisher_stopped=true")
    );
    assert_eq!(row.get::<String, _>("actor_id"), f.c.principal);
    assert_eq!(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM publication_reconciliations WHERE activity_id=?"
        )
        .bind(integration["id"].as_str().unwrap())
        .fetch_one(&f.state.pool)
        .await
        .unwrap(),
        1
    );
}

#[tokio::test]
async fn agent_reconciliation_keeps_changed_target_human_gated() {
    let f = Fixture::new().await;
    let (p, _t, submitted) =
        code_integration(&f, "agent-reconcile-moved", "agent-reconcile-moved").await;
    let integration = activity(&submitted, "integration").clone();
    let (_, claimed) = f.claim_activity(&f.c, &p, &integration, 2, 1).await;
    let attempt = claimed["data"]["attempt"].clone();
    f.checkout(&f.c, &p, &attempt, CANDIDATE).await;
    let (status, intent) = f.call(&f.c, "POST", &format!("/api/v1/projects/{p}/workflow-activities/{}/publication-intent", integration["id"].as_str().unwrap()), json!({"generation":attempt["generation"],"submission_id":integration["submission_id"],"observed_target_revision":BASE,"observed_target_tree":BASE_TREE,"result_revision":RESULT,"result_tree":RESULT_TREE})).await;
    assert_eq!(status, StatusCode::OK, "{intent}");
    f.clock.0.fetch_add(600_001, Ordering::SeqCst);
    let (status, rejected) = f.call(&f.c, "POST", &format!("/api/v1/projects/{p}/workflow-activities/{}/agent-publication-reconciliation", integration["id"].as_str().unwrap()), json!({"attempt_id":attempt["id"],"generation":attempt["generation"],"submission_id":integration["submission_id"],"disposition":"target_moved","canonical_repository_key":"agent-reconcile-moved","target_branch":"main","observed_target_revision":RESULT,"observed_target_tree":RESULT_TREE,"observed_at":f.clock.now_ms(),"local_journal_verified":true,"publisher_stopped":true,"evidence":"target changed during uncertain publication"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM integration_holds WHERE activity_id=?")
            .bind(integration["id"].as_str().unwrap())
            .fetch_one(&f.state.pool)
            .await
            .unwrap(),
        "held"
    );
}

#[tokio::test]
async fn canonical_target_claim_race_grants_one_global_hold() {
    let f = Fixture::new().await;
    let (p1, _t1, s1) = code_integration(&f, "shared-one", "shared-canonical").await;
    let (p2, _t2, s2) = code_integration(&f, "shared-two", "shared-canonical").await;
    let a1 = activity(&s1, "integration").clone();
    let a2 = activity(&s2, "integration").clone();
    f.ack(&f.b, &p1, 2).await;
    f.ack(&f.c, &p2, 2).await;
    let app1 = f.app.clone();
    let app2 = f.app.clone();
    let b = f.b.clone();
    let c = f.c.clone();
    let path1 = format!(
        "/api/v1/projects/{p1}/workflow-activities/{}/claim",
        a1["id"].as_str().unwrap()
    );
    let path2 = format!(
        "/api/v1/projects/{p2}/workflow-activities/{}/claim",
        a2["id"].as_str().unwrap()
    );
    let body1 = json!({"expected_submission_id":a1["submission_id"],"expected_project_policy_revision":2,"expected_workflow_policy_revision":1});
    let body2 = json!({"expected_submission_id":a2["submission_id"],"expected_project_policy_revision":2,"expected_workflow_policy_revision":1});
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let b1 = barrier.clone();
    let b2 = barrier.clone();
    let one = tokio::spawn(async move {
        b1.wait().await;
        call(app1, &b, "POST", &path1, "race-one", body1).await.0
    });
    let two = tokio::spawn(async move {
        b2.wait().await;
        call(app2, &c, "POST", &path2, "race-two", body2).await.0
    });
    let statuses = [one.await.unwrap(), two.await.unwrap()];
    assert_eq!(statuses.iter().filter(|s| **s == StatusCode::OK).count(), 1);
    assert_eq!(
        statuses
            .iter()
            .filter(|s| **s == StatusCode::CONFLICT)
            .count(),
        1
    );
    assert_eq!(sqlx::query_scalar::<_,i64>("SELECT count(*) FROM integration_holds WHERE canonical_repository_key='shared-canonical' AND target_branch='main' AND state='held'").fetch_one(&f.state.pool).await.unwrap(),1);
}

#[tokio::test]
async fn manual_recovery_rejects_agent_takeover_and_human_reopens_expired_review() {
    let f = Fixture::new().await;
    let p = f
        .project("manual-review", "https://example.test/manual.git")
        .await;
    let (status,v)=f.call(&f.admin,"PATCH",&format!("/api/v1/projects/{p}/policy"),json!({"expected_revision":1,"review_mode":"agent","recovery_mode":"manual","lease_seconds":600,"rules":"","agent_rule_editing":false,"automatic_integration":true})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let t = f.task(&p, "general", "Manual recovery").await;
    let owner = f.claim(&f.a, &p, &t, 2).await;
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 2, None, None, None, None)
        .await;
    let review = activity(&submitted, "agent_review").clone();
    let (status, claimed) = f.claim_activity(&f.b, &p, &review, 2, 0).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    f.clock.0.fetch_add(600_000, Ordering::SeqCst);
    let (status, preconditions) = f
        .call(
            &f.b,
            "GET",
            &format!(
                "/api/v1/projects/{p}/preconditions/{}",
                review["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preconditions}");
    assert!(
        preconditions["data"]["unmet_preconditions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["code"] == "human_recovery_required")
    );
    let (status, _) = f.claim_activity(&f.c, &p, &review, 2, 0).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status,reopened)=f.call(&f.admin,"POST",&format!("/api/v1/projects/{p}/tasks/{}/workflow/reopen",t["id"].as_str().unwrap()),json!({"submission_id":review["submission_id"],"reason":"expired reviewer inspected; no jobs or holds remain"})).await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    assert_eq!(reopened["data"]["work_status"], "ready");
}

#[tokio::test]
async fn agent_mode_quiescent_expired_activity_is_claimable() {
    let f = Fixture::new().await;
    let p = f
        .project("agent recovery", "https://example.test/agent-recovery.git")
        .await;
    f.review_policy(&p, "agent").await;
    let task = f
        .task(&p, "general", "Expired review can be reclaimed")
        .await;
    let owner = f.claim(&f.a, &p, &task, 2).await;
    let submitted = f
        .submit(
            &f.a, &p, &task, &owner, "general", 2, None, None, None, None,
        )
        .await;
    let review = activity(&submitted, "agent_review").clone();
    let (status, first) = f.claim_activity(&f.b, &p, &review, 2, 0).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    f.clock.0.fetch_add(600_000, Ordering::SeqCst);
    let attempt = &first["data"]["attempt"];
    let reservation_id = Uuid::new_v4().to_string();
    let job_id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO reservations(id,project_id,attempt_id,generation,state,created_by,created_at) VALUES(?,?,?,?,'held',?,?)")
        .bind(&reservation_id).bind(&p).bind(attempt["id"].as_str().unwrap()).bind(attempt["generation"].as_i64().unwrap()).bind(&f.b.principal).bind(f.state.now()).execute(&f.state.pool).await.unwrap();
    sqlx::query("INSERT INTO jobs(id,producer_id,project_id,task_id,attempt_id,generation,runner_instance_id,workstation_id,label,source_revision,source_tree,reservation_id,state,created_at) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,'registered',?)")
        .bind(&job_id).bind(Uuid::new_v4().to_string()).bind(&p).bind(review["activity_task_id"].as_str().unwrap()).bind(attempt["id"].as_str().unwrap()).bind(attempt["generation"].as_i64().unwrap()).bind(Uuid::new_v4().to_string()).bind("review-host").bind("unresolved review producer").bind("candidate").bind("tree").bind(&reservation_id).bind(f.state.now()).execute(&f.state.pool).await.unwrap();
    let (status, preconditions) = f
        .call(
            &f.b,
            "GET",
            &format!(
                "/api/v1/projects/{p}/preconditions/{}",
                review["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preconditions}");
    assert_eq!(preconditions["data"]["eligible_to_claim"], false);
    assert!(
        !preconditions["data"]["unmet_preconditions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["code"] == "recovery_inspection_required")
    );
    assert!(
        preconditions["data"]["unmet_preconditions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["code"] == "attempt_evidence_unresolved")
    );
    let (status, blocked_claim) = f.claim_activity(&f.b, &p, &review, 2, 0).await;
    assert_eq!(status, StatusCode::CONFLICT, "{blocked_claim}");
    assert_eq!(
        blocked_claim["error"]["code"],
        "attempt_evidence_unresolved"
    );
    sqlx::query("UPDATE jobs SET state='succeeded',exit_code=0,inputs_unchanged=1 WHERE id=?")
        .bind(&job_id)
        .execute(&f.state.pool)
        .await
        .unwrap();
    sqlx::query("UPDATE reservations SET state='released',released_at=?,released_by=?,release_reason='test terminal producer' WHERE id=?")
        .bind(f.state.now()).bind(&f.b.principal).bind(&reservation_id).execute(&f.state.pool).await.unwrap();
    let (status, preconditions) = f
        .call(
            &f.b,
            "GET",
            &format!(
                "/api/v1/projects/{p}/preconditions/{}",
                review["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{preconditions}");
    assert_eq!(preconditions["data"]["eligible_to_claim"], true);
    let (status, reclaimed) = f.claim_activity(&f.b, &p, &review, 2, 0).await;
    assert_eq!(status, StatusCode::OK, "{reclaimed}");
}

// P1 autonomy (B1): a review_mode change reconciles the required reviews instead of
// stranding the candidate behind a human reopen.
#[tokio::test]
async fn review_mode_change_reconciles_reviews_instead_of_stranding_candidate() {
    let f = Fixture::new().await;
    let p = f
        .project(
            "precondition review",
            "https://example.test/preconditions.git",
        )
        .await;
    f.review_policy(&p, "agent").await;
    let task = f.task(&p, "general", "Reconciled review candidate").await;
    f.ack(&f.a, &p, 2).await;
    let owner = f.claim(&f.a, &p, &task, 2).await;
    let submitted = f
        .submit(
            &f.a, &p, &task, &owner, "general", 2, None, None, None, None,
        )
        .await;
    let review = activity(&submitted, "agent_review").clone();
    let review_path = format!(
        "/api/v1/projects/{p}/preconditions/{}",
        review["id"].as_str().unwrap()
    );
    let (status, inspected) = f.call(&f.a, "GET", &review_path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{inspected}");
    let codes: Vec<_> = inspected["data"]["unmet_preconditions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["code"].clone())
        .collect();
    assert!(
        codes.contains(&json!("reviewer_not_independent")),
        "{inspected}"
    );
    assert!(
        !codes.contains(&json!("operator_reopen_required")),
        "{inspected}"
    );

    let (status, updated_policy) = f
        .call(
            &f.admin,
            "PATCH",
            &format!("/api/v1/projects/{p}/policy"),
            json!({"expected_revision":2,"review_mode":"none","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":false,"automatic_integration":true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{updated_policy}");
    let (status, detail) = f
        .call(
            &f.a,
            "GET",
            &format!(
                "/api/v1/projects/{p}/tasks/{}",
                task["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(detail["data"]["lifecycle"], "done", "{detail}");
    let state: String = sqlx::query_scalar("SELECT state FROM workflow_activities WHERE id=?")
        .bind(review["id"].as_str().unwrap())
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(state, "canceled");
}

#[tokio::test]
async fn orientation_and_inspection_flag_merge_state_for_local_preflight() {
    let f = Fixture::new().await;
    let repo = "https://example.test/preflight.git";
    let canonical = format!(
        "url-sha256:{}",
        hex::encode(Sha256::digest(repo.as_bytes()))
    );
    let (p, task, submitted) = code_integration(&f, "preflight", &canonical).await;
    let integration = activity(&submitted, "integration").clone();

    let (status, detail) = f
        .call(
            &f.a,
            "GET",
            &format!(
                "/api/v1/projects/{p}/tasks/{}",
                task["id"].as_str().unwrap()
            ),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(
        detail["data"]["precondition_hints"][0]["code"],
        "candidate_stale_merge_conflict_requires_preflight"
    );
    assert_eq!(
        detail["data"]["precondition_hints"][0]["state"],
        "requires_local_observation"
    );

    let (status, inspected) = f
        .call(
            &f.a,
            "GET",
            &format!(
                "/api/v1/projects/{p}/preconditions/{}",
                integration["id"].as_str().unwrap()
            ),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{inspected}");
    assert_eq!(
        inspected["data"]["precondition_hints"][0]["code"],
        "candidate_stale_merge_conflict_requires_preflight"
    );

    let (status, orientation) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/orientation"),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{orientation}");
    assert!(
        orientation["data"]["workflow_subjects"]
            .as_array()
            .unwrap()
            .iter()
            .any(|subject| subject["task"]["id"] == task["id"]
                && subject["task"]["precondition_hints"][0]["code"]
                    == "candidate_stale_merge_conflict_requires_preflight")
    );
}

#[tokio::test]
async fn changes_requested_revokes_a_concurrent_review_without_losing_history() {
    let f = Fixture::new().await;
    let p = f
        .project("both-review", "https://example.test/both.git")
        .await;
    let (status,v)=f.call(&f.admin,"PATCH",&format!("/api/v1/projects/{p}/policy"),json!({"expected_revision":1,"review_mode":"both","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":false,"automatic_integration":true})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let t = f.task(&p, "general", "Both reviews").await;
    let owner = f.claim(&f.a, &p, &t, 2).await;
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 2, None, None, None, None)
        .await;
    let agent = activity(&submitted, "agent_review").clone();
    let human_slot = activity(&submitted, "human_review").clone();
    let (_, agent_claim) = f.claim_activity(&f.b, &p, &agent, 2, 0).await;
    let (status,human_claim)=f.call(&f.admin,"POST",&format!("/api/v1/projects/{p}/workflow-activities/{}/claim",human_slot["id"].as_str().unwrap()),json!({"expected_submission_id":human_slot["submission_id"],"expected_project_policy_revision":2,"expected_workflow_policy_revision":0})).await;
    assert_eq!(status, StatusCode::OK, "{human_claim}");
    let (status,changed)=f.call(&f.b,"POST",&format!("/api/v1/projects/{p}/workflow-activities/{}/review",agent["id"].as_str().unwrap()),json!({"generation":agent_claim["data"]["attempt"]["generation"],"submission_id":agent["submission_id"],"decision":"changes_requested","summary":"revision required","findings":[{"severity":"required","remedy":"fix the identified issue","evidence":"reviewed exact submission"}]})).await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    assert_eq!(changed["data"]["work_status"], "ready");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT state FROM attempts WHERE id=?")
            .bind(human_claim["data"]["attempt"]["id"].as_str().unwrap())
            .fetch_one(&f.state.pool)
            .await
            .unwrap(),
        "canceled"
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM review_findings WHERE activity_id=?")
            .bind(agent["id"].as_str().unwrap())
            .fetch_one(&f.state.pool)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn next_selection_skips_decision_blocked_work() {
    let f = Fixture::new().await;
    let p = f
        .project("decision-selection", "https://example.test/selection.git")
        .await;
    let blocked = f.task(&p, "general", "Needs an answer").await;
    let ready = f.task(&p, "general", "May proceed").await;
    let (status, decision) = f
        .call(
            &f.a,
            "POST",
            &format!("/api/v1/projects/{p}/decisions"),
            json!({
                "question":"May the protected task proceed?", "options":["Proceed","Wait"],
                "rationale":"An operator must inspect the environment", "required_actor":"human",
                "affected_tasks":[{"task_id":blocked["id"],"task_revision":blocked["revision"]}],
                "policy_revision":1,"environment":"test","conditions":"Environment inspected"
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{decision}");
    f.ack(&f.a, &p, 1).await;
    let (status, orientation) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/orientation"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{orientation}");
    let candidates = orientation["data"]["candidates"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0]["id"], ready["id"]);
    let mut input = json!({"task_id":blocked["id"],"expected_task_revision":blocked["revision"],"mode":"work","policy_revision":1,"instruction_version":coordinator_core::INSTRUCTION_VERSION});
    let (status, refusal) = f
        .call(
            &f.a,
            "POST",
            &format!("/api/v1/projects/{p}/claims"),
            input.clone(),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refusal}");
    assert_eq!(refusal["error"]["code"], "decision_required");
    input.as_object_mut().unwrap().remove("task_id");
    input
        .as_object_mut()
        .unwrap()
        .remove("expected_task_revision");
    let (status, claimed) = f
        .call(&f.a, "POST", &format!("/api/v1/projects/{p}/claims"), input)
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["data"]["claim"]["attempt"]["task_id"], ready["id"]);
}

fn derived_roster(revision: i64) -> Value {
    json!({"expected_revision":revision,"required_checks":[{"identity":"workspace-tests","version":"v1","environment":"linux-ci"}]})
}

#[tokio::test]
async fn repository_url_aliases_derive_and_reuse_legacy_bindings() {
    let f = Fixture::new().await;
    let legacy = f
        .project("legacy", "https://github.com/Example/Repo.git")
        .await;
    f.workflow_policy(&legacy, "saved-before-url-derivation")
        .await;
    for (index, url) in [
        "git@github.com:example/repo",
        "git@GitHub.COM:Example/Repo.GIT",
        "ssh://git@GitHub.COM/Example/Repo.GIT/",
        "ssh://git@github.com/EXAMPLE/REPO.git/",
        "https://github.com/example/repo/",
    ]
    .iter()
    .enumerate()
    {
        let p = f.project(&format!("alias-{index}"), url).await;
        let (status, result) = f
            .call(
                &f.admin,
                "PUT",
                &format!("/api/v1/projects/{p}/workflow-policy"),
                derived_roster(0),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{result}");
        assert_eq!(
            result["data"]["canonical_repository_key"],
            "saved-before-url-derivation"
        );
    }
    let p = f
        .project("new repository", "https://github.com/example/other.git/")
        .await;
    let (_, result) = f
        .call(
            &f.admin,
            "PUT",
            &format!("/api/v1/projects/{p}/workflow-policy"),
            derived_roster(0),
        )
        .await;
    assert_eq!(
        result["data"]["canonical_repository_key"],
        "github.com/example/other"
    );
    let other = f
        .project("other host", "https://elsewhere.example/example/other.git")
        .await;
    let (_, different) = f
        .call(
            &f.admin,
            "PUT",
            &format!("/api/v1/projects/{other}/workflow-policy"),
            derived_roster(0),
        )
        .await;
    assert_ne!(
        different["data"]["canonical_repository_key"],
        result["data"]["canonical_repository_key"]
    );
    let (status, changed) = f.call(&f.admin, "PUT", &format!("/api/v1/projects/{legacy}/workflow-policy"), json!({"canonical_repository_key":"split", "expected_revision":1, "required_checks":derived_roster(0)["required_checks"]})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{changed}");
}

#[tokio::test]
async fn repository_aliases_require_admin_and_preserve_existing_evidence() {
    let f = Fixture::new().await;
    let p = f
        .project("custom ssh", "git@work-github:example/repo.git")
        .await;
    sqlx::query("UPDATE principals SET role='operator' WHERE id=?")
        .bind(&f.admin.principal)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let path = format!("/api/v1/projects/{p}/workflow-policy");
    let (status, initial) = f.call(&f.admin, "PUT", &path, derived_roster(0)).await;
    assert_eq!(status, StatusCode::OK, "{initial}");
    assert!(
        initial["data"]["canonical_repository_key"]
            .as_str()
            .unwrap()
            .starts_with("url-sha256:")
    );
    let alias = json!({"canonical_repository_key":"github.com/example/repo", "expected_revision":1, "required_checks":derived_roster(0)["required_checks"]});
    let (status, denied) = f.call(&f.admin, "PUT", &path, alias.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{denied}");
    sqlx::query("UPDATE principals SET role='admin' WHERE id=?")
        .bind(&f.admin.principal)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let (status, saved) = f.call(&f.admin, "PUT", &path, alias).await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let task = f.task(&p, "general", "historical evidence").await;
    let attempt = f.claim(&f.a, &p, &task, 1).await;
    f.submit(
        &f.a, &p, &task, &attempt, "general", 1, None, None, None, None,
    )
    .await;
    let (status, rejected) = f.call(&f.admin, "PUT", &path, json!({"canonical_repository_key":"another-identity", "expected_revision":2, "required_checks":derived_roster(0)["required_checks"]})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    assert_eq!(rejected["error"]["code"], "canonical_binding_frozen");
    // Even an external URL edit cannot silently replace this saved identity.
    sqlx::query(
        "UPDATE projects SET repository_url='https://github.com/different/repository' WHERE id=?",
    )
    .bind(&p)
    .execute(&f.state.pool)
    .await
    .unwrap();
    let (status, preserved) = f.call(&f.admin, "PUT", &path, derived_roster(2)).await;
    assert_eq!(status, StatusCode::OK, "{preserved}");
    assert_eq!(
        preserved["data"]["canonical_repository_key"],
        "github.com/example/repo"
    );
}

#[tokio::test]
async fn repository_derivation_bounds_and_conflicting_legacy_bindings() {
    let f = Fixture::new().await;
    let long_url = format!("https://github.com/owner/{}", "x".repeat(300));
    let p = f.project("long URL", &long_url).await;
    let (status, saved) = f
        .call(
            &f.admin,
            "PUT",
            &format!("/api/v1/projects/{p}/workflow-policy"),
            derived_roster(0),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let key = saved["data"]["canonical_repository_key"].as_str().unwrap();
    assert!(key.starts_with("url-sha256:") && key.len() <= 255);
    sqlx::query("UPDATE principals SET role='operator' WHERE id=?")
        .bind(&f.admin.principal)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let (status, unchanged) = f.call(&f.admin, "PUT", &format!("/api/v1/projects/{p}/workflow-policy"), json!({"expected_revision":1,"canonical_repository_key":key,"required_checks":derived_roster(0)["required_checks"]})).await;
    assert_eq!(status, StatusCode::OK, "{unchanged}");
    sqlx::query("UPDATE principals SET role='admin' WHERE id=?")
        .bind(&f.admin.principal)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let first = f
        .project("legacy first", "https://github.com/legacy/repo")
        .await;
    let second = f
        .project("legacy second", "git@unresolved:legacy/repo")
        .await;
    f.workflow_policy(&first, "legacy-first").await;
    f.workflow_policy(&second, "legacy-second").await;
    // Represent two pre-upgrade identities that the old exact-URL check allowed.
    sqlx::query("UPDATE projects SET repository_url='git@github.com:legacy/repo.git' WHERE id=?")
        .bind(&second)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let third = f
        .project("new alias", "ssh://git@github.com/legacy/repo")
        .await;
    let (status, conflict) = f
        .call(
            &f.admin,
            "PUT",
            &format!("/api/v1/projects/{third}/workflow-policy"),
            derived_roster(0),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{conflict}");
    assert_eq!(conflict["error"]["code"], "canonical_repository_conflict");
    for (project, key) in [(&first, "legacy-first"), (&second, "legacy-second")] {
        let (_, value) = f
            .call(
                &f.admin,
                "GET",
                &format!("/api/v1/projects/{project}/workflow-policy"),
                Value::Null,
            )
            .await;
        assert_eq!(value["data"]["canonical_repository_key"], key);
    }
}

// P1 autonomy: every remaining human-only refusal is labelled, so agents can route
// it to the human queue instead of retrying.
#[tokio::test]
async fn human_only_refusals_and_preconditions_are_labelled() {
    let f = Fixture::new().await;
    let p = f
        .project("labelled-gates", "https://example.test/labelled.git")
        .await;
    let (status, refused) = f
        .call(&f.a, "PUT", &format!("/api/v1/projects/{p}/workflow-policy"),
            json!({"expected_revision":0,"canonical_repository_key":"labelled","required_checks":[{"identity":"t","version":"v1","environment":"any"}]}))
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error"]["code"], "operation_not_permitted");
    assert_eq!(refused["error"]["details"]["required_actor"], "human");
    assert_eq!(refused["error"]["details"]["gate"], "workflow_policy_edit");

    f.review_policy(&p, "human").await;
    let t = f.task(&p, "general", "Human-reviewed work").await;
    let owner = f.claim(&f.a, &p, &t, 2).await;
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 2, None, None, None, None)
        .await;
    let review = activity(&submitted, "human_review").clone();
    f.ack(&f.b, &p, 2).await;
    let (status, inspected) = f
        .call(
            &f.b,
            "GET",
            &format!(
                "/api/v1/projects/{p}/preconditions/{}",
                review["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{inspected}");
    let gate = inspected["data"]["unmet_preconditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["code"] == "human_reviewer_required")
        .expect("human reviewer gate");
    assert_eq!(gate["required_actor"], "human");
}

// P1 autonomy (B1): a lease-only policy change between claim and submit no longer
// strands the attempt or its candidate; the reviewer claims under the new policy.
#[tokio::test]
async fn lease_only_policy_change_keeps_attempt_and_candidate_current() {
    let f = Fixture::new().await;
    let p = f
        .project("lease-change", "https://example.test/lease.git")
        .await;
    f.review_policy(&p, "agent").await;
    let task = f.task(&p, "general", "Lease change survivor").await;
    let owner = f.claim(&f.a, &p, &task, 2).await;
    let (status, changed) = f
        .call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"),
            json!({"expected_revision":2,"review_mode":"agent","recovery_mode":"agent","lease_seconds":3600,"rules":"","agent_rule_editing":false,"automatic_integration":true}))
        .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    let submitted = f
        .submit(
            &f.a, &p, &task, &owner, "general", 2, None, None, None, None,
        )
        .await;
    let review = activity(&submitted, "agent_review").clone();
    f.ack(&f.b, &p, 3).await;
    let (status, claimed) = f
        .call(&f.b, "POST", &format!("/api/v1/projects/{p}/workflow-activities/{}/claim", review["id"].as_str().unwrap()),
            json!({"expected_submission_id":review["submission_id"],"expected_project_policy_revision":2,"expected_workflow_policy_revision":0}))
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
}

// P1 autonomy: tightening review_mode during review adds the newly required review
// and cancels the queued one that is no longer required (never grandfathered).
#[tokio::test]
async fn tightened_review_mode_adds_required_review() {
    let f = Fixture::new().await;
    let p = f
        .project("tighten", "https://example.test/tighten.git")
        .await;
    f.review_policy(&p, "agent").await;
    let task = f.task(&p, "general", "Tightened review").await;
    let owner = f.claim(&f.a, &p, &task, 2).await;
    let submitted = f
        .submit(
            &f.a, &p, &task, &owner, "general", 2, None, None, None, None,
        )
        .await;
    let submission = activity(&submitted, "agent_review")["submission_id"].clone();
    let (status, changed) = f
        .call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"),
            json!({"expected_revision":2,"review_mode":"human","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":false,"automatic_integration":true}))
        .await;
    assert_eq!(status, StatusCode::OK, "{changed}");
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT kind,state FROM workflow_activities WHERE submission_id=? ORDER BY kind",
    )
    .bind(submission.as_str().unwrap())
    .fetch_all(&f.state.pool)
    .await
    .unwrap();
    assert_eq!(
        rows,
        vec![
            ("agent_review".to_owned(), "canceled".to_owned()),
            ("human_review".to_owned(), "queued".to_owned())
        ]
    );
}

// P1 autonomy: agents unblock under recovery_mode=agent and cancel (with a
// replacement link) under agent_rule_editing; otherwise the gate stays human.
#[tokio::test]
async fn agents_unblock_and_cancel_only_when_delegated() {
    let f = Fixture::new().await;
    let p = f
        .project("agent-lifecycle", "https://example.test/lifecycle.git")
        .await;
    f.policy_none(&p).await;
    let t = f.task(&p, "general", "Wrongly shaped work").await;
    let owner = f.claim(&f.a, &p, &t, 2).await;
    let (status, released) = f
        .call(&f.a, "POST", &format!("/api/v1/projects/{p}/attempts/{}/release", owner["id"].as_str().unwrap()),
            json!({"generation":owner["generation"],"summary":"Needs a resource that now exists.","blocked":true}))
        .await;
    assert_eq!(status, StatusCode::OK, "{released}");
    let task_path = format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap());
    let revision = |v: &Value| v["data"]["revision"].as_i64().unwrap();
    let (_, current) = f.call(&f.b, "GET", &task_path, Value::Null).await;
    let (status, unblocked) = f
        .call(
            &f.b,
            "POST",
            &format!("{task_path}/unblock"),
            json!({"expected_revision":revision(&current),"reason":"The resource was created."}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{unblocked}");

    let (_, current) = f.call(&f.b, "GET", &task_path, Value::Null).await;
    let cancel = json!({"expected_revision":revision(&current),"reason":"Wrong kind; replaced."});
    let (status, refused) = f
        .call(&f.b, "POST", &format!("{task_path}/cancel"), cancel.clone())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error"]["details"]["gate"], "task_cancel");

    let (status, policy) = f
        .call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"),
            json!({"expected_revision":2,"review_mode":"none","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":true,"automatic_integration":true}))
        .await;
    assert_eq!(status, StatusCode::OK, "{policy}");
    let replacement = f.task(&p, "code", "Correctly shaped work").await;
    let mut cancel = cancel;
    cancel["replacement_task_id"] = replacement["id"].clone();
    let (status, canceled) = f
        .call(&f.b, "POST", &format!("{task_path}/cancel"), cancel)
        .await;
    assert_eq!(status, StatusCode::OK, "{canceled}");
    assert_eq!(canceled["data"]["lifecycle"], "canceled");
    assert_eq!(canceled["data"]["replacement_task_id"], replacement["id"]);
}

/// Submit an approved-by-policy (review_mode none) code candidate and return the
/// task and its integration activity.
async fn integrating_code_task(f: &Fixture, name: &str) -> (String, Value, Value) {
    let repo = format!("https://example.test/{name}.git");
    let p = f.project(name, &repo).await;
    f.policy_none(&p).await;
    f.workflow_policy(&p, &repo).await;
    let t = f.task(&p, "code", "Conflicting candidate").await;
    let owner = f.claim(&f.a, &p, &t, 2).await;
    let base = "1111111111111111111111111111111111111111";
    f.checkout(&f.a, &p, &owner, base).await;
    let submitted = f
        .submit(
            &f.a,
            &p,
            &t,
            &owner,
            "code",
            2,
            Some(&repo),
            Some(base),
            Some("2222222222222222222222222222222222222222"),
            Some("3333333333333333333333333333333333333333"),
        )
        .await;
    let integration = activity(&submitted, "integration").clone();
    (p, t, integration)
}

fn revise_body(submission: &Value, code: &str, evidence: Option<&str>) -> Value {
    json!({"submission_id":submission,"reason":"Agent revise","reason_code":code,"evidence":evidence})
}

// P1 autonomy (B2): the integration owner revises a conflicting candidate with
// evidence; other agents and reason-less agent calls are refused.
#[tokio::test]
async fn integration_owner_revises_conflicting_candidate() {
    let f = Fixture::new().await;
    let (p, t, integration) = integrating_code_task(&f, "revise-conflict").await;
    let (status, claimed) = f.claim_activity(&f.c, &p, &integration, 2, 1).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}/workflow/reopen",
        t["id"].as_str().unwrap()
    );
    let submission = &integration["submission_id"];
    let (status, missing) = f
        .call(
            &f.c,
            "POST",
            &path,
            json!({"submission_id":submission,"reason":"conflict"}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing}");
    f.ack(&f.b, &p, 2).await;
    let (status, other) = f
        .call(
            &f.b,
            "POST",
            &path,
            revise_body(submission, "conflict", Some("scripts/x.mjs")),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{other}");
    assert_eq!(other["error"]["code"], "revise_not_permitted");
    let (status, revised) = f
        .call(
            &f.c,
            "POST",
            &path,
            revise_body(submission, "conflict", Some("CONFLICT in scripts/x.mjs")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{revised}");
    assert_eq!(revised["data"]["phase"], "revision_needed");
    assert_eq!(revised["data"]["revise"]["reason_code"], "conflict");
}

// P1 autonomy (B8): a legacy code submission without a durable candidate ref is
// revised by any agent, because the service can verify the missing ref itself.
#[tokio::test]
async fn legacy_null_candidate_ref_is_revised_by_any_agent() {
    let f = Fixture::new().await;
    let (p, t, integration) = integrating_code_task(&f, "revise-legacy").await;
    let submission = &integration["submission_id"];
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}/workflow/reopen",
        t["id"].as_str().unwrap()
    );
    f.ack(&f.b, &p, 2).await;
    let (status, refused) = f
        .call(
            &f.b,
            "POST",
            &path,
            revise_body(submission, "candidate_missing", None),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    sqlx::query("UPDATE submissions SET candidate_ref=NULL WHERE id=?")
        .bind(submission.as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();
    let (status, revised) = f
        .call(
            &f.b,
            "POST",
            &path,
            revise_body(submission, "candidate_missing", None),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{revised}");
    assert_eq!(revised["data"]["phase"], "revision_needed");
}

// P1 autonomy: the fourth agent revise of a subject within 24 hours parks it in
// the human queue; manual recovery reserves revise to humans.
#[tokio::test]
async fn agent_revise_is_rate_limited_and_needs_agent_recovery() {
    let f = Fixture::new().await;
    let p = f
        .project("revise-limit", "https://example.test/limit.git")
        .await;
    f.review_policy(&p, "agent").await;
    let t = f.task(&p, "general", "Withdrawn repeatedly").await;
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}/workflow/reopen",
        t["id"].as_str().unwrap()
    );
    let mut first = Value::Null;
    for round in 0..3 {
        let owner = f.claim(&f.a, &p, &t, 2).await;
        let submitted = f
            .submit(&f.a, &p, &t, &owner, "general", 2, None, None, None, None)
            .await;
        let submission = activity(&submitted, "agent_review")["submission_id"].clone();
        if round == 0 {
            first = submission.clone();
        } else if round == 2 {
            // Agents cannot claim a parked task, so the limit is reached by
            // recording a third agent revise directly, against the first
            // submission, before this round's revise.
            sqlx::query("INSERT INTO events(actor_id,kind,record_id,data_json,created_at) VALUES(?,'submission.reopened',?,'{}',?)")
                .bind(&f.a.principal).bind(first.as_str().unwrap()).bind(f.state.now())
                .execute(&f.state.pool).await.unwrap();
        }
        let (status, result) = f
            .call(
                &f.a,
                "POST",
                &path,
                revise_body(&submission, "author_withdraw", None),
            )
            .await;
        if round < 2 {
            assert_eq!(status, StatusCode::OK, "{result}");
        } else {
            assert_eq!(status, StatusCode::FORBIDDEN, "{result}");
            assert_eq!(result["error"]["code"], "revise_limit_reached");
            assert_eq!(result["error"]["details"]["required_actor"], "human");
        }
    }
    let (status, policy) = f
        .call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"),
            json!({"expected_revision":2,"review_mode":"agent","recovery_mode":"manual","lease_seconds":600,"rules":"","agent_rule_editing":false,"automatic_integration":true}))
        .await;
    assert_eq!(status, StatusCode::OK, "{policy}");
    let submission: String =
        sqlx::query_scalar("SELECT current_submission_id FROM workflow_subjects WHERE task_id=?")
            .bind(t["id"].as_str().unwrap())
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    let (status, manual) = f
        .call(
            &f.a,
            "POST",
            &path,
            revise_body(&json!(submission), "author_withdraw", None),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{manual}");
    assert_eq!(manual["error"]["code"], "human_reopen_required");
    assert_eq!(manual["error"]["details"]["required_actor"], "human");
}

/// A general task in `p` at `priority` (lower is more urgent). A human
/// creates it, so the weekly agent-task budget never holds fixture tasks.
async fn task_at(f: &Fixture, p: &str, title: &str, priority: i64) -> Value {
    let body = json!({"title":title,"description":"workflow test","acceptance_criteria":["required behavior verified"],"kind":"general","priority":priority});
    let (status, v) = f
        .call(
            &f.admin,
            "POST",
            &format!("/api/v1/projects/{p}/tasks"),
            body,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["data"].clone()
}

/// Claims and submits general task `t` as `f.a`, then withdraws the
/// submission (an agent revise); returns the withdrawn submission id.
async fn withdrawn_round(f: &Fixture, p: &str, t: &Value) -> Value {
    let path = format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap());
    let (_, current) = f.call(&f.a, "GET", &path, Value::Null).await;
    let t = &current["data"];
    let owner = f.claim(&f.a, p, t, 2).await;
    let submitted = f
        .submit(&f.a, p, t, &owner, "general", 2, None, None, None, None)
        .await;
    let submission = activity(&submitted, "agent_review")["submission_id"].clone();
    let body = revise_body(&submission, "author_withdraw", None);
    let (status, v) = f
        .call(&f.a, "POST", &format!("{path}/workflow/reopen"), body)
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    submission
}

/// Posts an agent work claim as `f.a`: of `t` when given, otherwise of the
/// next eligible task.
async fn work_claim(f: &Fixture, p: &str, t: Option<&Value>) -> (StatusCode, Value) {
    let mut body = json!({"mode":"work","policy_revision":2,"instruction_version":coordinator_core::INSTRUCTION_VERSION});
    if let Some(t) = t {
        body["task_id"] = t["id"].clone();
        body["expected_task_revision"] = t["revision"].clone();
    }
    f.call(&f.a, "POST", &format!("/api/v1/projects/{p}/claims"), body)
        .await
}

// P4 S4d: on a project without the integrator, three agent revises in 24
// hours park the task, and an agent's explicit work claim is refused.
#[tokio::test]
async fn an_agent_cannot_claim_a_task_parked_by_revises() {
    let f = Fixture::new().await;
    let p = f
        .project("revise-claim", "https://example.test/revise-claim.git")
        .await;
    f.review_policy(&p, "agent").await;
    let t = f.task(&p, "general", "Withdrawn three times").await;
    for _ in 0..3 {
        withdrawn_round(&f, &p, &t).await;
    }
    let path = format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap());
    let (_, current) = f.call(&f.a, "GET", &path, Value::Null).await;
    let (status, v) = work_claim(&f, &p, Some(&current["data"])).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(v["error"]["code"], "revise_limit_reached", "{v}");
    assert_eq!(v["error"]["details"]["required_actor"], "human", "{v}");
}

// P4 S4d: a next-eligible claim pages past any number of parked
// higher-priority tasks to the first eligible one.
#[tokio::test]
async fn a_next_eligible_claim_pages_past_parked_tasks() {
    let f = Fixture::new().await;
    let p = f
        .project("revise-paging", "https://example.test/revise-paging.git")
        .await;
    f.review_policy(&p, "agent").await;
    for n in 0..21 {
        let parked = task_at(&f, &p, &format!("Parked {n}"), 0).await;
        let submission = withdrawn_round(&f, &p, &parked).await;
        for _ in 0..2 {
            sqlx::query("INSERT INTO events(actor_id,kind,record_id,data_json,created_at) VALUES(?,'submission.reopened',?,'{}',?)")
                .bind(&f.a.principal).bind(submission.as_str().unwrap()).bind(f.state.now())
                .execute(&f.state.pool).await.unwrap();
        }
    }
    let eligible = task_at(&f, &p, "Eligible", 3).await;
    let (status, v) = work_claim(&f, &p, None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["claim"]["task"]["id"], eligible["id"], "{v}");
}

/// Change only the project's lease (rules untouched) or only its rules text.
async fn patch_policy(f: &Fixture, p: &str, expected: i64, lease: i64, rules: &str) {
    let (status, v) = f
        .call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"),
            json!({"expected_revision":expected,"review_mode":"none","recovery_mode":"agent","lease_seconds":lease,"rules":rules,"agent_rule_editing":false,"automatic_integration":true}))
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
}

// P1 autonomy: instruction acks and decisions are keyed on the rules text and the
// judged task fields, so a lease-only change keeps them current and a rules change
// re-pends them.
#[tokio::test]
async fn acks_and_decisions_repend_only_on_rules_changes() {
    let f = Fixture::new().await;
    let p = f.project("ack-scope", "https://example.test/ack.git").await;
    f.policy_none(&p).await;
    let t = f.task(&p, "general", "Scoped decision").await;
    f.ack(&f.a, &p, 2).await;
    let decision = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO decisions(id,project_id,question,options_json,rationale,required_actor,created_by,created_at) VALUES(?,?,'Proceed?','[\"Yes\",\"No\"]','scope','either',?,?)")
        .bind(&decision).bind(&p).bind(&f.admin.principal).bind(f.state.now()).execute(&f.state.pool).await.unwrap();
    sqlx::query("INSERT INTO decision_cycles(decision_id,generation,policy_revision,environment,conditions,expires_at,rationale,opened_by,created_at) VALUES(?,1,2,'test','none',NULL,'scope',?,?)")
        .bind(&decision).bind(&f.admin.principal).bind(f.state.now()).execute(&f.state.pool).await.unwrap();
    sqlx::query("INSERT INTO decision_affected_tasks(decision_id,generation,project_id,task_id,task_revision) VALUES(?,1,?,?,?)")
        .bind(&decision).bind(&p).bind(t["id"].as_str().unwrap()).bind(t["revision"].as_i64().unwrap()).execute(&f.state.pool).await.unwrap();
    sqlx::query("INSERT INTO decision_answers(decision_id,generation,disposition,answer,rationale,actor_id,actor_session_id,conditions_confirmed,created_at) VALUES(?,1,'allow','Yes','ok',?,?,1,?)")
        .bind(&decision).bind(&f.admin.principal).bind(&f.admin.session).bind(f.state.now()).execute(&f.state.pool).await.unwrap();
    let task_path = format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap());
    let decision_path = format!("/api/v1/projects/{p}/decisions/{decision}");
    let needs_ack = |v: &Value| {
        v["data"]["preconditions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["code"] == "instructions_required")
    };

    patch_policy(&f, &p, 2, 3600, "").await;
    let (_, detail) = f.call(&f.a, "GET", &task_path, Value::Null).await;
    assert!(!needs_ack(&detail), "{detail}");
    let (_, current) = f.call(&f.a, "GET", &decision_path, Value::Null).await;
    assert_eq!(current["data"]["status"], "allowed", "{current}");

    patch_policy(&f, &p, 3, 3600, "Always run the browser fixture.").await;
    let (_, detail) = f.call(&f.a, "GET", &task_path, Value::Null).await;
    assert!(needs_ack(&detail), "{detail}");
    let (_, stale) = f.call(&f.a, "GET", &decision_path, Value::Null).await;
    assert_eq!(stale["data"]["status"], "stale", "{stale}");
}

/// Submit a general task carrying an acceptance-criteria amendment and let `b`
/// claim its agent review. Returns the task path, review and review claim.
async fn amended_submission(f: &Fixture, name: &str) -> (String, Value, Value) {
    let p = f
        .project(name, &format!("https://example.test/{name}.git"))
        .await;
    f.review_policy(&p, "agent").await;
    let t = f.task(&p, "general", "Amended criteria").await;
    let owner = f.claim(&f.a, &p, &t, 2).await;
    let new = ["required behavior verified", "operator docs updated"];
    let (status, submitted) = f
        .call(&f.a, "POST", &format!("/api/v1/projects/{p}/attempts/{}/submissions", owner["id"].as_str().unwrap()),
            json!({"generation":owner["generation"],"task_revision":t["revision"],"project_policy_revision":2,"workflow_policy_revision":0,"kind":"general",
                "summary":"candidate ready","handoff":"review the amendment",
                "acceptance_evidence":new.iter().map(|c| json!({"criterion":c,"evidence":"verified"})).collect::<Vec<_>>(),
                "ac_amendment":{"old":["required behavior verified"],"new":new,"rationale":"Docs are part of the behaviour."}}))
        .await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    let review = activity(&submitted["data"], "agent_review").clone();
    let (status, claimed) = f.claim_activity(&f.b, &p, &review, 2, 0).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    (format!("/api/v1/projects/{p}"), review, claimed)
}

fn review_body(claimed: &Value, review: &Value, amendment: Option<&str>) -> Value {
    json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"approved","summary":"Reviewed","findings":[],"amendment_decision":amendment})
}

// P1 autonomy: an accepted AC amendment updates the task's criteria; approving
// without deciding the amendment is refused.
#[tokio::test]
async fn accepted_ac_amendment_updates_criteria() {
    let f = Fixture::new().await;
    let (base, review, claimed) = amended_submission(&f, "amend-accept").await;
    let path = format!(
        "{base}/workflow-activities/{}/review",
        review["id"].as_str().unwrap()
    );
    let (status, missing) = f
        .call(&f.b, "POST", &path, review_body(&claimed, &review, None))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{missing}");
    let (status, done) = f
        .call(
            &f.b,
            "POST",
            &path,
            review_body(&claimed, &review, Some("accepted")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["data"]["phase"], "done", "{done}");
    let criteria: String = sqlx::query_scalar(
        "SELECT t.acceptance_json FROM tasks t JOIN submissions s ON s.task_id=t.id WHERE s.id=?",
    )
    .bind(review["submission_id"].as_str().unwrap())
    .fetch_one(&f.state.pool)
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&criteria).unwrap(),
        json!(["required behavior verified", "operator docs updated"])
    );
}

// P1 autonomy: a rejected AC amendment makes the whole submission changes_requested
// and leaves the criteria untouched.
#[tokio::test]
async fn rejected_ac_amendment_requests_changes() {
    let f = Fixture::new().await;
    let (base, review, claimed) = amended_submission(&f, "amend-reject").await;
    let path = format!(
        "{base}/workflow-activities/{}/review",
        review["id"].as_str().unwrap()
    );
    let (status, result) = f
        .call(
            &f.b,
            "POST",
            &path,
            review_body(&claimed, &review, Some("rejected")),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["data"]["phase"], "revision_needed", "{result}");
    let criteria: String = sqlx::query_scalar(
        "SELECT t.acceptance_json FROM tasks t JOIN submissions s ON s.task_id=t.id WHERE s.id=?",
    )
    .bind(review["submission_id"].as_str().unwrap())
    .fetch_one(&f.state.pool)
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&criteria).unwrap(),
        json!(["required behavior verified"])
    );
}

// P3b verdict pipeline (6cf630c0): the reviewer sees the amendment on the
// submission, and the supervisor's approval round-trips with its
// amendment_decision and review_independence recorded on the decision.
#[tokio::test]
async fn supervisor_amendment_approval_round_trips_with_independence() {
    let f = Fixture::new().await;
    let (base, review, claimed) = amended_submission(&f, "amend-verdict").await;
    let subject = review["subject_task_id"].as_str().unwrap();
    let (_, workflow) = f
        .call(
            &f.b,
            "GET",
            &format!("{base}/tasks/{subject}/workflow"),
            Value::Null,
        )
        .await;
    let amendment = &workflow["data"]["submission"]["ac_amendment"];
    assert_eq!(amendment["new"][1], "operator docs updated", "{workflow}");
    let path = format!(
        "{base}/workflow-activities/{}/review",
        review["id"].as_str().unwrap()
    );
    let mut body = review_body(&claimed, &review, Some("accepted"));
    body["review_independence"] = json!("same_launch");
    let (status, refused) = f.call(&f.b, "POST", &path, body.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    body["review_independence"] = json!("distinct_launch");
    let (status, done) = f.call(&f.b, "POST", &path, body).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    let decided = activity(&done["data"], "agent_review");
    assert_eq!(
        decided["review"]["amendment_decision"], "accepted",
        "{done}"
    );
    assert_eq!(decided["review"]["review_independence"], "distinct_launch");
}

// Review fix: agents with agent_rule_editing may edit rules text but never review or
// recovery mode, so an author cannot loosen review to land its own candidate.
#[tokio::test]
async fn agents_cannot_change_review_or_recovery_mode() {
    let f = Fixture::new().await;
    let p = f
        .project("mode-gate", "https://example.test/mode.git")
        .await;
    let base = json!({"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":true,"automatic_integration":true});
    let mut first = base.clone();
    first["expected_revision"] = json!(1);
    let (status, v) = f
        .call(
            &f.admin,
            "PATCH",
            &format!("/api/v1/projects/{p}/policy"),
            first,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    for (field, value) in [("review_mode", "none"), ("recovery_mode", "manual")] {
        let mut change = base.clone();
        change["expected_revision"] = json!(2);
        change[field] = json!(value);
        let (status, refused) = f
            .call(
                &f.a,
                "PATCH",
                &format!("/api/v1/projects/{p}/policy"),
                change,
            )
            .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
        assert_eq!(
            refused["error"]["details"]["gate"],
            "policy_permission_change"
        );
    }
    let mut rules = base.clone();
    rules["expected_revision"] = json!(2);
    rules["rules"] = json!("Run the browser fixture.");
    let (status, v) = f
        .call(
            &f.a,
            "PATCH",
            &format!("/api/v1/projects/{p}/policy"),
            rules,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
}

// Review fix: an amendment needs a reviewer; review_mode none refuses it.
#[tokio::test]
async fn ac_amendment_without_reviewers_is_refused() {
    let f = Fixture::new().await;
    let p = f
        .project("amend-none", "https://example.test/amend-none.git")
        .await;
    f.policy_none(&p).await;
    let t = f.task(&p, "general", "Unreviewed amendment").await;
    let owner = f.claim(&f.a, &p, &t, 2).await;
    let (status, refused) = f
        .call(&f.a, "POST", &format!("/api/v1/projects/{p}/attempts/{}/submissions", owner["id"].as_str().unwrap()),
            json!({"generation":owner["generation"],"task_revision":t["revision"],"project_policy_revision":2,"workflow_policy_revision":0,"kind":"general",
                "summary":"s","handoff":"h","acceptance_evidence":[{"criterion":"easier","evidence":"e"}],
                "ac_amendment":{"old":["required behavior verified"],"new":["easier"],"rationale":"r"}}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "amendment_review_required");
}

// Review fix: a review no longer required after a mode change, released after the
// subject advanced, never gates integration.
#[tokio::test]
async fn leftover_review_does_not_gate_integration() {
    let f = Fixture::new().await;
    let repo = "https://example.test/leftover.git";
    let p = f.project("leftover", repo).await;
    f.review_policy(&p, "human").await;
    f.workflow_policy(&p, repo).await;
    let t = f.task(&p, "code", "Leftover review").await;
    let owner = f.claim(&f.a, &p, &t, 2).await;
    let base = "1111111111111111111111111111111111111111";
    f.checkout(&f.a, &p, &owner, base).await;
    let submitted = f
        .submit(
            &f.a,
            &p,
            &t,
            &owner,
            "code",
            2,
            Some(repo),
            Some(base),
            Some("2222222222222222222222222222222222222222"),
            Some("3333333333333333333333333333333333333333"),
        )
        .await;
    let human_review = activity(&submitted, "human_review").clone();
    let integration = activity(&submitted, "integration").clone();
    let (status, held) = f.claim_activity(&f.admin, &p, &human_review, 2, 1).await;
    assert_eq!(status, StatusCode::OK, "{held}");
    let (status, v) = f
        .call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"),
            json!({"expected_revision":2,"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":false,"automatic_integration":true}))
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, wf) = f
        .call(
            &f.b,
            "GET",
            &format!(
                "/api/v1/projects/{p}/tasks/{}/workflow",
                t["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
    let agent_review = activity(&wf["data"], "agent_review").clone();
    f.ack(&f.b, &p, 3).await;
    f.ack(&f.c, &p, 3).await;
    let claim = |a: &Value| json!({"expected_submission_id":a["submission_id"],"expected_project_policy_revision":2,"expected_workflow_policy_revision":1});
    let claim_path = |a: &Value| {
        format!(
            "/api/v1/projects/{p}/workflow-activities/{}/claim",
            a["id"].as_str().unwrap()
        )
    };
    let (status, claimed) = f
        .call(
            &f.b,
            "POST",
            &claim_path(&agent_review),
            claim(&agent_review),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let (status, decided) = f
        .call(&f.b, "POST", &format!("/api/v1/projects/{p}/workflow-activities/{}/review", agent_review["id"].as_str().unwrap()),
            json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":agent_review["submission_id"],"decision":"approved","summary":"ok","findings":[]}))
        .await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    assert_eq!(decided["data"]["phase"], "integration");
    let attempt = &held["data"]["attempt"];
    let (status, released) = f
        .call(&f.admin, "POST", &format!("/api/v1/projects/{p}/workflow-activities/{}/release", human_review["id"].as_str().unwrap()),
            json!({"generation":attempt["generation"],"summary":"No longer required","blocked":false}))
        .await;
    assert_eq!(status, StatusCode::OK, "{released}");
    let (status, integrating) = f
        .call(&f.c, "POST", &claim_path(&integration), claim(&integration))
        .await;
    assert_eq!(status, StatusCode::OK, "{integrating}");
}

/// Reads `next` for `role` as `c`.
async fn next_action(f: &Fixture, c: &Caller, p: &str, role: &str) -> Value {
    let path = format!("/api/v1/projects/{p}/next?role={role}");
    let (status, value) = f.call(c, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    value["data"].clone()
}

/// Follows a `next` call template exactly, after acknowledging instructions.
async fn follow(f: &Fixture, c: &Caller, p: &str, offered: &Value) -> Value {
    f.ack(c, p, 1).await;
    let call = &offered["action"]["call"];
    let path = call["path"].as_str().unwrap();
    let (status, value) = f.call(c, "POST", path, call["body"].clone()).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    value["data"].clone()
}

#[tokio::test]
async fn next_offers_a_claim_template_and_an_independent_review() {
    let f = Fixture::new().await;
    let p = f
        .project("next-action", "https://example.test/next.git")
        .await;
    let t = f.task(&p, "general", "Write the guide").await;
    let offered = next_action(&f, &f.a, &p, "implementer").await;
    assert_eq!(offered["action"]["kind"], "claim_task", "{offered}");
    assert_eq!(offered["action"]["task_id"], t["id"]);
    assert_eq!(offered["caller_steps"][0]["code"], "instructions_required");
    let owner = follow(&f, &f.a, &p, &offered).await["claim"]["attempt"].clone();
    let idle = next_action(&f, &f.b, &p, "implementer").await;
    assert!(idle["action"].is_null(), "{idle}");
    assert_eq!(idle["retry_after_seconds"], 30);
    f.submit(&f.a, &p, &t, &owner, "general", 1, None, None, None, None)
        .await;
    let author = next_action(&f, &f.a, &p, "reviewer").await;
    assert!(author["action"].is_null(), "{author}");
    assert_eq!(author["inspected"], 1);
    let review = next_action(&f, &f.b, &p, "reviewer").await;
    assert_eq!(review["action"]["kind"], "claim_review", "{review}");
    assert_eq!(review["action"]["subject_task_id"], t["id"]);
    let claimed = follow(&f, &f.b, &p, &review).await;
    assert_eq!(claimed["attempt"]["state"], "active", "{claimed}");
}

/// Creates a general task the owner delivers: `human_delivered` set at creation.
async fn human_delivered_task(f: &Fixture, p: &str, title: &str) -> Value {
    let (status, v) = f
        .call(
            &f.admin,
            "POST",
            &format!("/api/v1/projects/{p}/tasks"),
            json!({"title":title,"description":"owner delivers","acceptance_criteria":["required behavior verified"],"kind":"general","human_delivered":true}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["human_delivered"], true, "{v}");
    v["data"].clone()
}

/// Claims `t` with an explicit task claim as `c` (instructions already acknowledged).
async fn explicit_claim(f: &Fixture, c: &Caller, p: &str, t: &Value) -> (StatusCode, Value) {
    let body = json!({"task_id":t["id"],"expected_task_revision":t["revision"],"mode":"work","policy_revision":2,"instruction_version":coordinator_core::INSTRUCTION_VERSION});
    f.call(c, "POST", &format!("/api/v1/projects/{p}/claims"), body)
        .await
}

#[tokio::test]
async fn supervisors_never_get_human_delivered_tasks_even_after_changes_requested() {
    let f = Fixture::new().await;
    let p = f
        .project("human-delivered", "https://example.test/human.git")
        .await;
    f.review_policy(&p, "either").await;
    sqlx::query("UPDATE credentials SET class='supervised' WHERE id=?")
        .bind(&f.c.credential)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let t = human_delivered_task(&f, &p, "Owner: deliver on the host").await;
    let (_, shown) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
    assert_eq!(shown["data"]["human_delivered"], true, "{shown}");

    // Admission: the supervisor is not offered the task and sees it as human queue.
    let refused_offer = next_action(&f, &f.c, &p, "implementer").await;
    assert!(refused_offer["action"].is_null(), "{refused_offer}");
    assert_eq!(refused_offer["human_queue"], 1, "{refused_offer}");
    assert_eq!(refused_offer["skipped"]["human_delivery_required"], 1);
    // The supervisor's explicit claim is refused with a typed error.
    f.ack(&f.c, &p, 2).await;
    let (status, refused) = explicit_claim(&f, &f.c, &p, &t).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error"]["code"], "human_delivery_required");
    assert_eq!(refused["error"]["details"]["required_actor"], "human");
    // A next-eligible claim skips it too.
    let body = json!({"mode":"work","policy_revision":2,"instruction_version":coordinator_core::INSTRUCTION_VERSION});
    let (status, empty) = f
        .call(&f.c, "POST", &format!("/api/v1/projects/{p}/claims"), body)
        .await;
    assert_eq!(status, StatusCode::OK, "{empty}");
    assert!(empty["data"]["claim"].is_null(), "{empty}");

    // An interactive session is offered it and claims it.
    let offered = next_action(&f, &f.a, &p, "implementer").await;
    assert_eq!(offered["action"]["task_id"], t["id"], "{offered}");
    let owner = f.claim(&f.a, &p, &t, 2).await;
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 2, None, None, None, None)
        .await;

    // revision_needed: the review returns the task to ready for claiming.
    let review = activity(&submitted, "either_review");
    let (status, claimed) = f.claim_activity(&f.b, &p, review, 2, 0).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let body = json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"changes_requested","summary":"Needs live-host artifacts","findings":[{"severity":"required","remedy":"Attach the artifacts","evidence":"Review evidence"}]});
    let (status, result) = f
        .call(&f.b, "POST", &activity_path(&p, review, "review"), body)
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["data"]["phase"], "revision_needed", "{result}");
    let after = next_action(&f, &f.c, &p, "implementer").await;
    assert!(after["action"].is_null(), "{after}");
    assert_eq!(after["skipped"]["human_delivery_required"], 1, "{after}");
    let (_, current) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap()),
            Value::Null,
        )
        .await;
    let (status, refused) = explicit_claim(&f, &f.c, &p, &current["data"]).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error"]["code"], "human_delivery_required");
    let again = next_action(&f, &f.a, &p, "implementer").await;
    assert_eq!(again["action"]["task_id"], t["id"], "{again}");
    let (status, ok) = explicit_claim(&f, &f.a, &p, &current["data"]).await;
    assert_eq!(status, StatusCode::OK, "{ok}");
}

#[tokio::test]
async fn the_human_delivery_mark_is_set_by_interactive_sessions_and_cleared_by_humans() {
    let f = Fixture::new().await;
    let p = f
        .project("human-mark", "https://example.test/mark.git")
        .await;
    sqlx::query("UPDATE credentials SET class='supervised' WHERE id=?")
        .bind(&f.c.credential)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let t = f.task(&p, "general", "Mark me").await;
    assert_eq!(t["human_delivered"], false, "{t}");
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}/human-delivery",
        t["id"].as_str().unwrap()
    );
    let body = |marked: bool| json!({"expected_revision":t["revision"],"human_delivered":marked,"reason":"Owner delivers this one"});
    let (status, v) = f.call(&f.c, "POST", &path, body(true)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    let (status, v) = f.call(&f.a, "POST", &path, body(true)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["task"]["human_delivered"], true, "{v}");
    assert_eq!(v["data"]["task"]["revision"], t["revision"], "{v}");
    let (status, v) = f.call(&f.a, "POST", &path, body(false)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(v["error"]["details"]["gate"], "human_delivery");
    let offered = next_action(&f, &f.c, &p, "implementer").await;
    assert!(offered["action"].is_null(), "{offered}");
    let (status, v) = f.call(&f.admin, "POST", &path, body(false)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["task"]["human_delivered"], false, "{v}");
    let offered = next_action(&f, &f.c, &p, "implementer").await;
    assert_eq!(offered["action"]["task_id"], t["id"], "{offered}");
}

#[tokio::test]
async fn next_serves_read_only_credentials_and_routes_human_gates() {
    let f = Fixture::new().await;
    let p = f
        .project("next-recovery", "https://example.test/next.git")
        .await;
    let t = f.task(&p, "general", "Stranded work").await;
    f.claim(&f.a, &p, &t, 1).await;
    f.clock.0.fetch_add(3_600_000, Ordering::SeqCst);
    sqlx::query("UPDATE credentials SET access='read' WHERE id=?")
        .bind(&f.b.credential)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let recover = next_action(&f, &f.b, &p, "implementer").await;
    assert_eq!(recover["action"]["kind"], "recover_task", "{recover}");
    assert_eq!(recover["action"]["call"]["body"]["mode"], "recovery");
    let (status, v) = f.call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"), json!({"expected_revision":1,"review_mode":"agent","recovery_mode":"manual","lease_seconds":600,"rules":"","agent_rule_editing":false,"automatic_integration":true})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let gated = next_action(&f, &f.b, &p, "implementer").await;
    assert!(gated["action"].is_null(), "{gated}");
    assert_eq!(gated["human_queue"], 1);
    assert_eq!(gated["skipped"]["human_recovery_required"], 1);
    let path = format!("/api/v1/projects/{p}/next?role=integrator");
    let (status, _) = f.call(&f.b, "GET", &path, Value::Null).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "integrator role needs the class"
    );
    let path = format!("/api/v1/projects/{p}/next?role=bogus");
    let (status, _) = f.call(&f.b, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn next_is_not_starved_by_blocked_higher_priority_tasks() {
    let f = Fixture::new().await;
    let p = f
        .project("next-starve", "https://example.test/next.git")
        .await;
    let prerequisite = f.task(&p, "general", "Prerequisite").await;
    let ready = f.task(&p, "general", "Ready work").await;
    for (task, priority) in [(&prerequisite, 3), (&ready, 2)] {
        sqlx::query("UPDATE tasks SET priority=? WHERE id=?")
            .bind(priority)
            .bind(task["id"].as_str().unwrap())
            .execute(&f.state.pool)
            .await
            .unwrap();
    }
    for n in 0..51 {
        let blocked = f.task(&p, "general", &format!("Blocked {n}")).await;
        sqlx::query("UPDATE tasks SET priority=0 WHERE id=?")
            .bind(blocked["id"].as_str().unwrap())
            .execute(&f.state.pool)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO task_dependencies(project_id,task_id,prerequisite_id) VALUES(?,?,?)",
        )
        .bind(&p)
        .bind(blocked["id"].as_str().unwrap())
        .bind(prerequisite["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();
    }
    let offered = next_action(&f, &f.b, &p, "implementer").await;
    assert_eq!(offered["action"]["task_id"], ready["id"], "{offered}");
}

/// Reads `next` with extra query text, returning the status and body.
async fn next_with(f: &Fixture, c: &Caller, p: &str, query: &str) -> (StatusCode, Value) {
    let path = format!("/api/v1/projects/{p}/next?{query}");
    f.call(c, "GET", &path, Value::Null).await
}

/// Sets the priority of `task` (lower is more urgent).
async fn set_priority(f: &Fixture, task: &Value, priority: i64) {
    sqlx::query("UPDATE tasks SET priority=? WHERE id=?")
        .bind(priority)
        .bind(task["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn next_exclusions_reach_work_behind_more_held_tasks_than_the_window() {
    let f = Fixture::new().await;
    let p = f
        .project("next-exclude", "https://example.test/next.git")
        .await;
    let later = f.task(&p, "general", "Independent work").await;
    set_priority(&f, &later, 2).await;
    let mut held = Vec::new();
    for n in 0..51 {
        let task = f.task(&p, "general", &format!("Held {n}")).await;
        set_priority(&f, &task, 0).await;
        held.push(task["id"].as_str().unwrap().to_owned());
    }
    let plain = next_action(&f, &f.b, &p, "implementer").await;
    assert!(held.contains(&plain["action"]["task_id"].as_str().unwrap().to_owned()));
    assert_eq!(plain["excluded_candidates"], json!([]), "{plain}");
    // Without the exclusion the 50-candidate window never reaches `later`.
    assert_eq!(plain["inspected"], 1, "{plain}");

    let query = format!("role=implementer&exclude_tasks={}", held.join(","));
    let (status, skipped) = next_with(&f, &f.b, &p, &query).await;
    assert_eq!(status, StatusCode::OK, "{skipped}");
    let data = &skipped["data"];
    assert_eq!(data["action"]["task_id"], later["id"], "{data}");
    assert_eq!(data["inspected"], 1, "{data}");
    let mut passed: Vec<String> =
        serde_json::from_value(data["excluded_candidates"].clone()).unwrap();
    assert_eq!(passed.len(), 50, "bounded by the candidate window");
    passed.sort();
    assert!(passed.iter().all(|id| held.contains(id)));

    // Everything eligible held: no action, the holds are named.
    let all = format!("{},{}", held.join(","), later["id"].as_str().unwrap());
    let (_, none) = next_with(
        &f,
        &f.b,
        &p,
        &format!("role=implementer&exclude_tasks={all}"),
    )
    .await;
    assert!(none["data"]["action"].is_null(), "{none}");
    assert_eq!(none["data"]["retry_after_seconds"], 30);
    assert!(
        !none["data"]["excluded_candidates"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert_eq!(none["data"]["inspected"], 0);
}

#[tokio::test]
async fn next_exclusions_are_read_only_and_local_to_the_call() {
    let f = Fixture::new().await;
    let p = f
        .project("next-local", "https://example.test/next.git")
        .await;
    let first = f.task(&p, "general", "Held here").await;
    let second = f.task(&p, "general", "Free").await;
    set_priority(&f, &first, 1).await;
    set_priority(&f, &second, 2).await;
    let id = first["id"].as_str().unwrap();
    let (_, mine) = next_with(
        &f,
        &f.b,
        &p,
        &format!("role=implementer&exclude_tasks={id}"),
    )
    .await;
    assert_eq!(mine["data"]["action"]["task_id"], second["id"], "{mine}");
    // Another caller, and the same caller without the parameter, are unaffected.
    for caller in [&f.a, &f.b] {
        let plain = next_action(&f, caller, &p, "implementer").await;
        assert_eq!(plain["action"]["task_id"], first["id"], "{plain}");
    }
    // The task is unchanged, and the guarded claim still works for it.
    let (_, shown) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/{id}"),
            Value::Null,
        )
        .await;
    assert_eq!(shown["data"]["revision"], first["revision"], "{shown}");
    assert_eq!(shown["data"]["work_status"], "ready", "{shown}");
    let owner = f.claim(&f.a, &p, &first, 1).await;
    assert_eq!(owner["state"], "active");
    // Claiming never depended on the exclusion: a claimed task is simply not offered.
    let (_, after) = next_with(
        &f,
        &f.b,
        &p,
        &format!("role=implementer&exclude_tasks={id}"),
    )
    .await;
    assert_eq!(after["data"]["action"]["task_id"], second["id"], "{after}");
    assert_eq!(after["data"]["excluded_candidates"], json!([]), "{after}");
}

#[tokio::test]
async fn next_exclusions_are_validated() {
    let f = Fixture::new().await;
    let p = f
        .project("next-validate", "https://example.test/next.git")
        .await;
    let t = f.task(&p, "general", "Only task").await;
    let id = Uuid::new_v4().to_string();
    let other = Uuid::new_v4().to_string();
    let too_many = (0..65)
        .map(|_| Uuid::new_v4().to_string())
        .collect::<Vec<_>>();
    let limit = too_many[..64].join(",");
    let rejected = [
        "role=implementer&exclude_tasks=not-a-uuid".to_owned(),
        format!("role=implementer&exclude_tasks={}", id.to_uppercase()),
        format!("role=implementer&exclude_tasks={id},"),
        format!("role=implementer&exclude_tasks=,{id}"),
        format!("role=implementer&exclude_tasks={id},{other},{id}"),
        format!("role=implementer&exclude_tasks={}", too_many.join(",")),
        format!("role=implementer&exclude_tasks={}", "a".repeat(5000)),
        format!("role=implementer&exclude_tasks={}%20", id),
        format!("role=implementer&exclude_submissions={id}"),
        format!("role=reviewer&exclude_tasks={id}"),
        format!("role=integrator&exclude_tasks={id}"),
        "role=reviewer&exclude_submissions=nope".to_owned(),
    ];
    for query in &rejected {
        let (status, body) = next_with(&f, &f.b, &p, query).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {body}");
        assert_eq!(body["error"]["code"], "invalid_request");
    }
    // Unknown ids, an empty value, the maximum and the old shape are accepted.
    for query in [
        format!("role=implementer&exclude_tasks={id},{other}"),
        "role=implementer&exclude_tasks=".to_owned(),
        format!("role=implementer&exclude_tasks={limit}"),
        "role=implementer".to_owned(),
        "".to_owned(),
        format!("role=reviewer&exclude_submissions={id}"),
        "role=reviewer&exclude_tasks=".to_owned(),
    ] {
        let (status, body) = next_with(&f, &f.b, &p, &query).await;
        assert_eq!(status, StatusCode::OK, "{query}: {body}");
        if query.starts_with("role=implementer") || query.is_empty() {
            assert_eq!(
                body["data"]["action"]["task_id"], t["id"],
                "{query}: {body}"
            );
            assert_eq!(body["data"]["excluded_candidates"], json!([]), "{body}");
        }
    }
    // The listing is identical to what it was before the parameter existed.
    let plain = next_action(&f, &f.b, &p, "implementer").await;
    assert_eq!(plain["inspected"], 1, "{plain}");
}

#[tokio::test]
async fn review_exclusions_advance_to_another_independent_review() {
    let f = Fixture::new().await;
    let p = f
        .project("next-review-exclude", "https://example.test/next.git")
        .await;
    let mut submissions = Vec::new();
    for (n, title) in ["First review", "Second review"].into_iter().enumerate() {
        let t = f.task(&p, "general", title).await;
        set_priority(&f, &t, n as i64).await;
        let owner = f.claim(&f.a, &p, &t, 1).await;
        f.submit(&f.a, &p, &t, &owner, "general", 1, None, None, None, None)
            .await;
        submissions.push(t);
    }
    let plain = next_action(&f, &f.b, &p, "reviewer").await;
    assert_eq!(
        plain["action"]["subject_task_id"], submissions[0]["id"],
        "{plain}"
    );
    let held = plain["action"]["submission_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let query = format!("role=reviewer&exclude_submissions={held}");
    let (status, skipped) = next_with(&f, &f.b, &p, &query).await;
    assert_eq!(status, StatusCode::OK, "{skipped}");
    let data = &skipped["data"];
    assert_eq!(
        data["action"]["subject_task_id"], submissions[1]["id"],
        "{data}"
    );
    assert_eq!(data["excluded_candidates"], json!([held]), "{data}");
    // Another submission's identity does not inherit the hold.
    let unrelated = Uuid::new_v4().to_string();
    let (_, other) = next_with(
        &f,
        &f.b,
        &p,
        &format!("role=reviewer&exclude_submissions={unrelated}"),
    )
    .await;
    assert_eq!(
        other["data"]["action"]["submission_id"],
        json!(held),
        "{other}"
    );
    // Independence is still judged: the author is offered nothing.
    let (_, author) = next_with(&f, &f.a, &p, &query).await;
    assert!(author["data"]["action"].is_null(), "{author}");
    // The hold is local: the review stays claimable without it, guarded.
    let claimed = follow(&f, &f.b, &p, &plain).await;
    assert_eq!(claimed["attempt"]["state"], "active", "{claimed}");
}

/// An agent caller whose credential is switched to the integrator class.
async fn integrator_caller(f: &Fixture) -> Caller {
    let c = seed(&f.state, false, "integrator").await;
    sqlx::query("UPDATE credentials SET class='integrator' WHERE id=?")
        .bind(&c.credential)
        .execute(&f.state.pool)
        .await
        .unwrap();
    c
}

/// Patches the owner at `expected` with agent rule editing on and every other
/// field unchanged from `policy_none`.
async fn patch_owner(
    f: &Fixture,
    c: &Caller,
    p: &str,
    expected: i64,
    owner: &str,
) -> (StatusCode, Value) {
    f.call(c, "PATCH", &format!("/api/v1/projects/{p}/policy"), json!({"expected_revision":expected,"review_mode":"none","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":true,"automatic_integration":true,"integration_owner":owner})).await
}

/// Hands a project's integration to the integrator (policy revision 2 → 3).
async fn set_integration_owner(
    f: &Fixture,
    c: &Caller,
    p: &str,
    owner: &str,
) -> (StatusCode, Value) {
    patch_owner(f, c, p, 2, owner).await
}

/// The fixture roster check's GitHub check-run name and workflow blob.
const CHECK: &str = "Linux format, Clippy, and workspace tests";
const BLOB: &str = "abababababababababababababababababababab";

/// A result body for the fixture candidate at target tip `t0`.
fn result_body(submission: &str, t0: &str, r: &str) -> Value {
    json!({"submission_id":submission,"t0":t0,"t0_tree":"4444444444444444444444444444444444444444","c":"2222222222222222222222222222222222222222","r":r,"r_tree":"6666666666666666666666666666666666666666","landing_range":["2222222222222222222222222222222222222222"],"roster":roster()})
}

/// The roster the fixture integrator reads from T0: the protected check.
fn roster() -> Value {
    json!({"revision":1,"required_checks":[{"identity":"workspace-tests","check_name":CHECK,"workflow_path":".github/workflows/checks.yml","workflow_blob":BLOB}]})
}

#[tokio::test]
async fn integrator_queue_is_owner_switched_and_class_scoped() {
    let f = Fixture::new().await;
    let (p, t, _) = integrating_code_task(&f, "integrator-queue").await;
    let i = integrator_caller(&f).await;
    let queue = format!("/api/v1/projects/{p}/integrator/queue");
    let (status, refused) = f.call(&i, "GET", &queue, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "integration_owned_by_agents");
    sqlx::query("UPDATE credentials SET access='read' WHERE id=?")
        .bind(&i.credential)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let (status, _) = f
        .call(
            &i,
            "GET",
            "/api/v1/projects/missing/integrator/queue?shadow=true",
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let shadow = format!("{queue}?shadow=true");
    let (status, v) = f.call(&i, "GET", &shadow, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["items"][0]["subject_task_id"], t["id"]);
    let seen: Option<i64> =
        sqlx::query_scalar("SELECT integrator_last_seen FROM projects WHERE id=?")
            .bind(&p)
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    assert_eq!(seen, None, "shadow must not advertise a live integrator");
    let (status, _) = f.call(&f.a, "GET", &shadow, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    sqlx::query("UPDATE credentials SET access='write' WHERE id=?")
        .bind(&i.credential)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let (status, v) = set_integration_owner(&f, &f.admin, &p, "agent").await;
    assert_eq!(status, StatusCode::OK, "delegate rule editing only: {v}");
    let (status, v) = patch_owner(&f, &f.a, &p, 3, "integrator").await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "agents cannot switch the owner: {v}"
    );
    assert_eq!(v["error"]["details"]["gate"], "policy_permission_change");
    let (status, v) = patch_owner(&f, &f.admin, &p, 3, "integrator").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["integration_owner"], "integrator");
    let (status, v) = f.call(&f.a, "GET", &queue, json!({})).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "agents cannot read the queue: {v}"
    );
    let (status, v) = f.call(&i, "GET", &queue, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let items = v["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["subject_task_id"], t["id"]);
    let target = json!({"repository_url": items[0]["repository_url"], "target_branch": "main"});
    assert_eq!(v["data"]["targets"], json!([target]), "one target per pair");
    assert_eq!(
        items[0]["reviewed_base"],
        "1111111111111111111111111111111111111111"
    );
    assert_eq!(
        v["data"]["roster"]["required_checks"][0]["identity"],
        "workspace-tests"
    );
    let seen: Option<i64> =
        sqlx::query_scalar("SELECT integrator_last_seen FROM projects WHERE id=?")
            .bind(&p)
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    assert_eq!(seen, Some(f.state.now()));
    let (status, v) = f
        .call(
            &i,
            "POST",
            &format!("/api/v1/projects/{p}/tasks"),
            json!({"title":"x","description":"x","acceptance_criteria":["x"],"kind":"general"}),
        )
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "integrator is scoped to its API: {v}"
    );
}

#[tokio::test]
async fn integrator_queue_lists_targets_with_no_items() {
    let f = Fixture::new().await;
    let repo = "https://example.test/idle-target.git";
    let p = f.project("idle-target", repo).await;
    f.policy_none(&p).await;
    let (status, v) = set_integration_owner(&f, &f.admin, &p, "integrator").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let i = integrator_caller(&f).await;
    let queue = format!("/api/v1/projects/{p}/integrator/queue");
    let (status, v) = f.call(&i, "GET", &queue, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["items"], json!([]));
    assert_eq!(
        v["data"]["targets"],
        json!([{"repository_url": repo, "target_branch": "main"}])
    );
}

#[tokio::test]
async fn integrator_results_pin_one_r_per_submission_and_tip() {
    let f = Fixture::new().await;
    let (p, _, integration) = integrating_code_task(&f, "integrator-results").await;
    set_integration_owner(&f, &f.admin, &p, "integrator").await;
    let i = integrator_caller(&f).await;
    let submission = integration["submission_id"].as_str().unwrap();
    let path = format!("/api/v1/projects/{p}/integrator/results");
    let t0 = "7777777777777777777777777777777777777777";
    let r = "5555555555555555555555555555555555555555";
    let (status, first) = f
        .call(&i, "POST", &path, result_body(submission, t0, r))
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let (status, again) = f
        .call(&i, "POST", &path, result_body(submission, t0, r))
        .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(
        again["data"]["id"], first["data"]["id"],
        "same key replays the pinned result"
    );
    let (status, v) = f
        .call(
            &i,
            "POST",
            &path,
            result_body(submission, t0, "8888888888888888888888888888888888888888"),
        )
        .await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("result_conflict"))
    );
    let mut stale = result_body(submission, t0, r);
    stale["c"] = json!("9999999999999999999999999999999999999999");
    let (status, v) = f.call(&i, "POST", &path, stale).await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("candidate_changed"))
    );
    let (status, v) = f
        .call(&f.a, "POST", &path, result_body(submission, t0, r))
        .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "only the integrator records results: {v}"
    );
    let class: String = sqlx::query_scalar(
        "SELECT credential_class FROM events WHERE kind='integrator.result_recorded' LIMIT 1",
    )
    .fetch_one(&f.state.pool)
    .await
    .unwrap();
    assert_eq!(class, "integrator");
    let (_, queue) = f
        .call(
            &i,
            "GET",
            &format!("/api/v1/projects/{p}/integrator/queue"),
            json!({}),
        )
        .await;
    assert_eq!(queue["data"]["items"][0]["results"][0]["r"], r);
}

#[tokio::test]
async fn integrator_receipts_bind_to_r_and_the_latest_attempt_decides() {
    let f = Fixture::new().await;
    let (p, _, integration) = integrating_code_task(&f, "integrator-receipts").await;
    set_integration_owner(&f, &f.admin, &p, "integrator").await;
    let i = integrator_caller(&f).await;
    let r = "5555555555555555555555555555555555555555";
    let body = result_body(
        integration["submission_id"].as_str().unwrap(),
        "7777777777777777777777777777777777777777",
        r,
    );
    let (_, result) = f
        .call(
            &i,
            "POST",
            &format!("/api/v1/projects/{p}/integrator/results"),
            body,
        )
        .await;
    let receipt = |attempt: i64, head: &str, conclusion: &str| json!({"result_id":result["data"]["id"],"check_name":"Linux format, Clippy, and workspace tests","run_id":900,"run_attempt":attempt,"head_sha":head,"app_id":15368,"workflow_path":".github/workflows/checks.yml","workflow_blob":"abababababababababababababababababababab","conclusion":conclusion});
    let path = format!("/api/v1/projects/{p}/integrator/receipts");
    let (status, v) = f
        .call(
            &i,
            "POST",
            &path,
            receipt(1, "7777777777777777777777777777777777777777", "success"),
        )
        .await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("receipt_head_mismatch"))
    );
    let (status, v) = f.call(&i, "POST", &path, receipt(1, r, "failure")).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = f.call(&i, "POST", &path, receipt(2, r, "success")).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(
        v["data"]["deciding_run"],
        json!({"run_id":900,"run_attempt":2,"conclusion":"success"})
    );
    let (status, v) = f.call(&i, "POST", &path, receipt(2, r, "failure")).await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("receipt_conflict"))
    );
    let (status, v) = f.call(&i, "POST", &path, receipt(2, r, "success")).await;
    assert_eq!(status, StatusCode::OK, "an identical attempt replays: {v}");
}

#[tokio::test]
async fn integrator_migration_keeps_credentials_events_and_sequence() {
    let dir = tempfile::tempdir().unwrap();
    let migrations = dir.path().join("schema23");
    std::fs::create_dir(&migrations).unwrap();
    for m in sqlx::migrate!("./migrations")
        .iter()
        .filter(|m| m.version <= 23)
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
    sqlx::query("INSERT INTO principals(id,name,kind,role,created_at) VALUES('p1','old-agent','agent','agent',1)").execute(&mut old).await.unwrap();
    sqlx::query("INSERT INTO credentials(rowid,id,principal_id,token_hash,created_at,name,class,access) VALUES(42,'c1','p1','h1',1,'shadow','supervised','read')").execute(&mut old).await.unwrap();
    for seq in 1..=3 {
        sqlx::query("INSERT INTO events(project_id,actor_id,kind,record_id,data_json,created_at,credential_class) VALUES(NULL,'p1','old.event',?,'{}',1,'supervised')").bind(seq.to_string()).execute(&mut old).await.unwrap();
    }
    sqlx::query("DELETE FROM events WHERE seq=3")
        .execute(&mut old)
        .await
        .unwrap();
    old.close().await.unwrap();
    let state = AppState::open(Config {
        database_path: database,
        public_origin: "http://127.0.0.1:8080".into(),
        allow_insecure_loopback: true,
        ..Config::default()
    })
    .await
    .unwrap();
    let row = sqlx::query("SELECT rowid,class,access,name FROM credentials WHERE id='c1'")
        .fetch_one(&state.pool)
        .await
        .unwrap();
    assert_eq!(
        (
            row.get::<i64, _>("rowid"),
            row.get::<String, _>("class"),
            row.get::<String, _>("access")
        ),
        (42, "supervised".into(), "read".into())
    );
    assert_eq!(row.get::<String, _>("name"), "shadow");
    sqlx::query("INSERT INTO events(project_id,actor_id,kind,record_id,data_json,created_at,credential_class) VALUES(NULL,'p1','new.event','n','{}',2,'integrator')").execute(&state.pool).await.unwrap();
    let seqs: Vec<i64> = sqlx::query_scalar("SELECT seq FROM events ORDER BY seq")
        .fetch_all(&state.pool)
        .await
        .unwrap();
    assert_eq!(
        seqs,
        vec![1, 2, 4],
        "a deleted sequence number is never reused"
    );
    let owner: String = sqlx::query_scalar("SELECT integration_owner FROM projects LIMIT 1")
        .fetch_optional(&state.pool)
        .await
        .unwrap()
        .unwrap_or_else(|| "agent".into());
    assert_eq!(owner, "agent");
}

const T0: &str = "7777777777777777777777777777777777777777";
const R: &str = "5555555555555555555555555555555555555555";

/// An integrating code task on a project handed to the integrator, with the
/// integrator's caller.
async fn integrator_task(f: &Fixture, name: &str) -> (String, Value, Value, Caller) {
    let (p, t, integration) = integrating_code_task(f, name).await;
    let (status, v) = set_integration_owner(f, &f.admin, &p, "integrator").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    (p, t, integration, integrator_caller(f).await)
}

/// The path of one workflow activity route.
fn activity_path(p: &str, a: &Value, route: &str) -> String {
    format!(
        "/api/v1/projects/{p}/workflow-activities/{}/{route}",
        a["id"].as_str().unwrap()
    )
}

/// A claim body pinned to the fixture submission's revisions (2 and 1).
fn activity_claim(a: &Value) -> Value {
    json!({"expected_submission_id":a["submission_id"],"expected_project_policy_revision":2,"expected_workflow_policy_revision":1})
}

/// Posts as the integrator to `/integrator/{route}`.
async fn integrator_post(
    f: &Fixture,
    i: &Caller,
    p: &str,
    route: &str,
    body: Value,
) -> (StatusCode, Value) {
    let path = format!("/api/v1/projects/{p}/integrator/{route}");
    f.call(i, "POST", &path, body).await
}

/// Records the result for (submission, t0) and returns its id.
async fn pinned_result(f: &Fixture, i: &Caller, p: &str, submission: &Value, t0: &str) -> String {
    let body = result_body(submission.as_str().unwrap(), t0, R);
    let (status, v) = integrator_post(f, i, p, "results", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["data"]["id"].as_str().unwrap().to_owned()
}

/// Posts one receipt for the roster check on R.
async fn receipt(f: &Fixture, i: &Caller, p: &str, result: &str, run: i64, conclusion: &str) {
    let body = json!({"result_id":result,"check_name":CHECK,"run_id":run,"run_attempt":1,"head_sha":R,"app_id":15368,"workflow_path":".github/workflows/checks.yml","workflow_blob":BLOB,"conclusion":conclusion});
    let (status, v) = integrator_post(f, i, p, "receipts", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
}

/// Asks for push authority on `result`.
async fn authority(f: &Fixture, i: &Caller, p: &str, result: &str) -> (StatusCode, Value) {
    integrator_post(f, i, p, "push-authority", json!({"result_id":result})).await
}

/// Pins R at `t0`, passes its check and takes push authority.
async fn authorized(f: &Fixture, i: &Caller, p: &str, submission: &Value, t0: &str) -> String {
    let result = pinned_result(f, i, p, submission, t0).await;
    receipt(f, i, p, &result, 900, "success").await;
    let (status, v) = authority(f, i, p, &result).await;
    assert_eq!(
        (status, v["data"]["granted"].clone()),
        (StatusCode::OK, json!(true)),
        "{v}"
    );
    result
}

/// Posts an observation of `tip` for `result`.
async fn observe(
    f: &Fixture,
    i: &Caller,
    p: &str,
    result: &str,
    tip: &str,
    ancestry: &str,
) -> (StatusCode, Value) {
    let body = json!({"result_id":result,"tip":tip,"ancestry":ancestry,"evidence":"git ls-remote"});
    integrator_post(f, i, p, "observations", body).await
}

/// `authority_expires_at` of the queue head's first result.
async fn queued_authority(f: &Fixture, i: &Caller, p: &str) -> Value {
    let (status, v) = f
        .call(
            i,
            "GET",
            &format!("/api/v1/projects/{p}/integrator/queue"),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["data"]["items"][0]["results"][0]["authority_expires_at"].clone()
}

/// The number of held integration holds in the project.
async fn held_holds(f: &Fixture, p: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM integration_holds h JOIN workflow_activities a ON a.id=h.activity_id WHERE a.project_id=? AND h.state='held'")
        .bind(p).fetch_one(&f.state.pool).await.unwrap()
}

/// The subject's workflow phase and task lifecycle.
async fn subject_state(f: &Fixture, t: &Value) -> (String, String) {
    sqlx::query_as("SELECT ws.phase,t.lifecycle FROM workflow_subjects ws JOIN tasks t ON t.id=ws.task_id WHERE ws.task_id=?")
        .bind(t["id"].as_str().unwrap()).fetch_one(&f.state.pool).await.unwrap()
}

// P4 S2: on an integrator-owned project the LLM integration path is refused
// with a labelled gate, and `next` serves the integrator its queue head.
#[tokio::test]
async fn integrator_projects_refuse_the_agent_integration_path() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "integrator-refusal").await;
    let (status, v) = f
        .call(
            &f.c,
            "POST",
            &activity_path(&p, &integration, "claim"),
            activity_claim(&integration),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "integration_owned_by_integrator");
    assert_eq!(v["error"]["details"]["required_actor"], "integrator");
    let path = format!(
        "/api/v1/projects/{p}/workflow-activities/{}/authorization",
        integration["id"].as_str().unwrap()
    );
    let (status, v) = f
        .call(&f.admin, "POST", &path, json!({"submission_id":integration["submission_id"],"expected_project_policy_revision":2,"expected_workflow_policy_revision":1,"summary":"ship it"}))
        .await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (
            StatusCode::CONFLICT,
            json!("integration_owned_by_integrator")
        )
    );
    let next = next_action(&f, &i, &p, "integrator").await;
    assert_eq!(next["action"]["kind"], "integrate", "{next}");
    assert_eq!(next["action"]["subject_task_id"], t["id"]);
}

// P4 S2: push authority needs a deciding success receipt for every roster
// check, and a roster that keeps every protected check.
#[tokio::test]
async fn push_authority_needs_passing_checks_and_the_protected_roster() {
    let f = Fixture::new().await;
    let (p, _, integration, i) = integrator_task(&f, "integrator-authority").await;
    let submission = &integration["submission_id"];
    let result = pinned_result(&f, &i, &p, submission, T0).await;
    let (status, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("checks_not_passed"))
    );
    assert_eq!(v["error"]["details"]["pending"], json!(["workspace-tests"]));
    receipt(&f, &i, &p, &result, 900, "failure").await;
    let (_, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(
        v["error"]["details"]["failed"],
        json!(["workspace-tests"]),
        "{v}"
    );
    receipt(&f, &i, &p, &result, 901, "success").await;
    let (status, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["deciding_runs"][0]["run_id"], 901);
    assert_eq!(v["data"]["protected_ids"], json!(["workspace-tests"]));
    assert_eq!(held_holds(&f, &p).await, 1);
    observe(&f, &i, &p, &result, T0, "equal_t0").await;
    let mut dropped = result_body(
        submission.as_str().unwrap(),
        "8888888888888888888888888888888888888888",
        R,
    );
    dropped["roster"]["required_checks"][0]["identity"] = json!("renamed");
    let (status, v) = integrator_post(&f, &i, &p, "results", dropped).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let other = v["data"]["id"].as_str().unwrap().to_owned();
    let (_, v) = authority(&f, &i, &p, &other).await;
    assert_eq!(v["error"]["code"], "protected_check_missing", "{v}");
}

// P4 S2: roll-forward. Not published and target moved release the hold; a
// contained R completes the subject.
#[tokio::test]
async fn observations_roll_forward_until_r_is_contained() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "integrator-observe").await;
    let submission = &integration["submission_id"];
    let result = authorized(&f, &i, &p, submission, T0).await;
    assert!(
        queued_authority(&f, &i, &p).await.is_string(),
        "held authority is visible"
    );
    let (status, v) = observe(&f, &i, &p, &result, R, "equal_t0").await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "tip contradicts ancestry: {v}"
    );
    let (status, v) = observe(&f, &i, &p, &result, T0, "equal_t0").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["disposition"], "not_published");
    assert_eq!(held_holds(&f, &p).await, 0);
    assert!(
        queued_authority(&f, &i, &p).await.is_null(),
        "observation ends authority"
    );
    let (_, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(v["data"]["granted"], true, "authority is re-issued: {v}");
    let moved = "9999999999999999999999999999999999999999";
    let (_, v) = observe(&f, &i, &p, &result, moved, "moved").await;
    assert_eq!(v["data"]["disposition"], "target_moved", "{v}");
    let next = authorized(&f, &i, &p, submission, moved).await;
    let (_, v) = observe(
        &f,
        &i,
        &p,
        &next,
        "abcdefabcdefabcdefabcdefabcdefabcdefabcd",
        "contained",
    )
    .await;
    assert_eq!(v["data"]["disposition"], "published", "{v}");
    assert_eq!(subject_state(&f, &t).await, ("done".into(), "done".into()));
    assert_eq!(held_holds(&f, &p).await, 0);
    let (status, v) = observe(&f, &i, &p, &next, moved, "moved").await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("result_already_published"))
    );
}

// P4 S2: a revise during an outstanding push is deferred; it becomes a
// follow-up (a revert for author_withdraw) when the push lands, and applies
// when it does not.
#[tokio::test]
async fn revise_loses_to_a_landed_push() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "integrator-revise-loses").await;
    let submission = &integration["submission_id"];
    let result = authorized(&f, &i, &p, submission, T0).await;
    f.ack(&f.a, &p, 3).await;
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}/workflow/reopen",
        t["id"].as_str().unwrap()
    );
    let (status, v) = f
        .call(
            &f.a,
            "POST",
            &path,
            revise_body(submission, "author_withdraw", None),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["revise_deferred"], true);
    let (_, v) = observe(&f, &i, &p, &result, R, "contained").await;
    let follow_up = v["data"]["revise"]["follow_up_task_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (title, priority): (String, i64) =
        sqlx::query_as("SELECT title,priority FROM tasks WHERE id=?")
            .bind(&follow_up)
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    assert_eq!(
        (title.as_str(), priority),
        ("Revert: Conflicting candidate", 0)
    );
    assert_eq!(subject_state(&f, &t).await.0, "done");

    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "integrator-revise-applies").await;
    let submission = &integration["submission_id"];
    let result = authorized(&f, &i, &p, submission, T0).await;
    f.ack(&f.a, &p, 3).await;
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}/workflow/reopen",
        t["id"].as_str().unwrap()
    );
    let (_, v) = f
        .call(
            &f.a,
            "POST",
            &path,
            revise_body(submission, "author_withdraw", None),
        )
        .await;
    assert_eq!(v["data"]["revise_deferred"], true, "{v}");
    let (_, v) = observe(&f, &i, &p, &result, T0, "equal_t0").await;
    assert_eq!(v["data"]["revise"]["resolution"], "applied", "{v}");
    assert_eq!(subject_state(&f, &t).await.0, "revision_needed");
}

// P4 S2: the integrator revises a conflicting candidate itself, but only
// after observing any push it was authorized to make.
#[tokio::test]
async fn integrator_revise_waits_for_its_own_observation() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "integrator-revise").await;
    let submission = &integration["submission_id"];
    let body = json!({"submission_id":submission,"reason_code":"conflict","evidence":"CONFLICT (content): src/lib.rs"});
    let (status, v) = integrator_post(
        &f,
        &i,
        &p,
        "revise",
        json!({"submission_id":submission,"reason_code":"author_withdraw","evidence":"x"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    let result = authorized(&f, &i, &p, submission, T0).await;
    let (status, v) = integrator_post(&f, &i, &p, "revise", body.clone()).await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("observation_required"))
    );
    observe(&f, &i, &p, &result, T0, "equal_t0").await;
    let (status, v) = integrator_post(&f, &i, &p, "revise", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(subject_state(&f, &t).await.0, "revision_needed");
}

/// Submits a code task by `author` in an agent-review project and has
/// `reviewer` approve it; returns the task and its submission id.
async fn approved_code_task(
    f: &Fixture,
    p: &str,
    repo: &str,
    callers: (&Caller, &Caller),
    work: (&str, &str),
) -> (Value, Value) {
    approved_code_task_as(f, p, repo, callers, work, None).await
}

/// [`approved_code_task`] whose reviewer asserts `independence` at claim
/// and decision.
async fn approved_code_task_as(
    f: &Fixture,
    p: &str,
    repo: &str,
    (author, reviewer): (&Caller, &Caller),
    (title, candidate): (&str, &str),
    independence: Option<&str>,
) -> (Value, Value) {
    let t = f.task(p, "code", title).await;
    let owner = f.claim(author, p, &t, 2).await;
    let base = "1111111111111111111111111111111111111111";
    f.checkout(author, p, &owner, base).await;
    let submitted = f
        .submit(
            author,
            p,
            &t,
            &owner,
            "code",
            2,
            Some(repo),
            Some(base),
            Some(candidate),
            Some("3333333333333333333333333333333333333333"),
        )
        .await;
    let review = activity(&submitted, "agent_review").clone();
    approve_as(f, reviewer, p, &review, independence).await;
    (t, review["submission_id"].clone())
}

/// Claims and approves `review` as `reviewer`, asserting `independence`.
async fn approve_as(
    f: &Fixture,
    reviewer: &Caller,
    p: &str,
    review: &Value,
    independence: Option<&str>,
) {
    let (status, claimed) = f
        .claim_activity_as(reviewer, p, review, (2, 1), independence)
        .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let generation = &claimed["data"]["attempt"]["generation"];
    let (status, v) = decide_review(f, reviewer, p, (review, generation), independence).await;
    assert_eq!(status, StatusCode::OK, "{v}");
}

// P4 S2 (plan-final §2.2 5a): an approver who contributed to another task
// whose commits the landing range carries sends the subject back to review,
// and cannot claim the replacement review; unapproved stacked work is refused.
#[tokio::test]
async fn contributor_approvals_and_unapproved_stacks_block_authority() {
    let f = Fixture::new().await;
    let repo = "https://example.test/integrator-stack.git";
    let p = f.project("integrator-stack", repo).await;
    f.review_policy(&p, "agent").await;
    f.workflow_policy(&p, repo).await;
    let below = "a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1a1";
    approved_code_task(&f, &p, repo, (&f.b, &f.c), ("Stacked below", below)).await;
    let (t, submission) = approved_code_task(
        &f,
        &p,
        repo,
        (&f.a, &f.b),
        ("Stacked above", "2222222222222222222222222222222222222222"),
    )
    .await;
    let (status, v) = f.call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"), json!({"expected_revision":2,"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":true,"automatic_integration":true,"integration_owner":"integrator"})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let i = integrator_caller(&f).await;
    let mut body = result_body(submission.as_str().unwrap(), T0, R);
    body["landing_range"] = json!([below, "2222222222222222222222222222222222222222"]);
    let (_, v) = integrator_post(&f, &i, &p, "results", body).await;
    let result = v["data"]["id"].as_str().unwrap().to_owned();
    receipt(&f, &i, &p, &result, 900, "success").await;
    let (status, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["refusal"], "approver_is_contributor");
    assert_eq!(subject_state(&f, &t).await.0, "review");
    assert_eq!(held_holds(&f, &p).await, 0);
    let (_, wf) = f
        .call(
            &f.b,
            "GET",
            &format!(
                "/api/v1/projects/{p}/tasks/{}/workflow",
                t["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
    let replacement = wf["data"]["activities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["kind"] == "agent_review" && a["status"] == "queued")
        .unwrap()
        .clone();
    let (status, v) = {
        f.ack(&f.b, &p, 3).await;
        f.call(
            &f.b,
            "POST",
            &activity_path(&p, &replacement, "claim"),
            activity_claim(&replacement),
        )
        .await
    };
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("reviewer_not_independent"))
    );
}

// U5: a distinct_launch approval from the launch of a landing-range
// contributor is voided once the integrator records the range.
#[tokio::test]
async fn a_distinct_launch_approval_sharing_a_stacked_contributor_launch_is_voided() {
    let f = Fixture::new().await;
    let repo = "https://example.test/integrator-launch.git";
    let p = f.project("integrator-launch", repo).await;
    let (status, v) = f.call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"), json!({"expected_revision":1,"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":false,"automatic_integration":true,"allow_subagent_reviews":true})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    f.workflow_policy(&p, repo).await;
    let below = "c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3c3";
    approved_code_task(&f, &p, repo, (&f.b, &f.c), ("Stacked below", below)).await;
    let (reviewer, _) = register_child(&f, &f.b, &p, "launch-reviewer").await;
    let above = "2222222222222222222222222222222222222222";
    let callers = (&f.a, &reviewer);
    let work = ("Stacked above", above);
    let (t, submission) =
        approved_code_task_as(&f, &p, repo, callers, work, Some("distinct_launch")).await;
    let (status, v) = f.call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"), json!({"expected_revision":2,"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":true,"automatic_integration":true,"integration_owner":"integrator"})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let i = integrator_caller(&f).await;
    let mut body = result_body(submission.as_str().unwrap(), T0, R);
    body["landing_range"] = json!([below, above]);
    let (_, v) = integrator_post(&f, &i, &p, "results", body).await;
    let result = v["data"]["id"].as_str().unwrap().to_owned();
    receipt(&f, &i, &p, &result, 900, "success").await;
    let (status, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["refusal"], "approver_is_contributor");
    assert_eq!(subject_state(&f, &t).await.0, "review");
}

#[tokio::test]
async fn unapproved_stacked_work_blocks_authority() {
    let f = Fixture::new().await;
    let repo = "https://example.test/integrator-unapproved.git";
    let p = f.project("integrator-unapproved", repo).await;
    f.review_policy(&p, "agent").await;
    f.workflow_policy(&p, repo).await;
    let below = "b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2b2";
    let base = "1111111111111111111111111111111111111111";
    let pending = f.task(&p, "code", "Unreviewed below").await;
    let owner = f.claim(&f.b, &p, &pending, 2).await;
    f.checkout(&f.b, &p, &owner, base).await;
    f.submit(
        &f.b,
        &p,
        &pending,
        &owner,
        "code",
        2,
        Some(repo),
        Some(base),
        Some(below),
        Some("3333333333333333333333333333333333333333"),
    )
    .await;
    let (_, submission) = approved_code_task(
        &f,
        &p,
        repo,
        (&f.a, &f.c),
        ("Above", "2222222222222222222222222222222222222222"),
    )
    .await;
    let (status, v) = f.call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"), json!({"expected_revision":2,"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":true,"automatic_integration":true,"integration_owner":"integrator"})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let i = integrator_caller(&f).await;
    let mut body = result_body(submission.as_str().unwrap(), T0, R);
    body["landing_range"] = json!([below, "2222222222222222222222222222222222222222"]);
    let (_, v) = integrator_post(&f, &i, &p, "results", body).await;
    let result = v["data"]["id"].as_str().unwrap().to_owned();
    receipt(&f, &i, &p, &result, 900, "success").await;
    let (status, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("stacked_on_unapproved"))
    );
}

/// Posts one integrator report of `kind` under `key`.
async fn report(
    f: &Fixture,
    i: &Caller,
    p: &str,
    kind: &str,
    key: &str,
    result: Option<&str>,
    details: Value,
) -> (StatusCode, Value) {
    let body = json!({"kind":kind,"dedupe_key":key,"result_id":result,"details":details});
    integrator_post(f, i, p, "reports", body).await
}

/// Resolves report `id` as `c` with `body`.
async fn resolve(f: &Fixture, c: &Caller, p: &str, id: &Value, body: Value) -> (StatusCode, Value) {
    let path = format!(
        "/api/v1/projects/{p}/integrator/reports/{}/resolve",
        id.as_str().unwrap()
    );
    f.call(c, "POST", &path, body).await
}

// P4 S4: reports are first-write-wins attestations, written only by the
// integrator on its own projects; the service derives requires_human.
#[tokio::test]
async fn integrator_reports_are_idempotent_and_integrator_scoped() {
    let f = Fixture::new().await;
    let (p, _, integration, i) = integrator_task(&f, "integrator-reports").await;
    let result = pinned_result(&f, &i, &p, &integration["submission_id"], T0).await;
    let gate = json!({"workflows":[{"path":".github/workflows/ci.yml","reasons":["secrets"]}]});
    let (status, first) = report(
        &f,
        &i,
        &p,
        "privilege_gate",
        "k1",
        Some(&result),
        gate.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["data"]["requires_human"], true);
    assert_eq!(first["data"]["allowed"], false);
    let (status, again) = report(
        &f,
        &i,
        &p,
        "privilege_gate",
        "k1",
        Some(&result),
        json!({"other":1}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["data"]["id"], first["data"]["id"]);
    assert_eq!(again["data"]["details"], gate, "first write wins");
    let recorded: i64 =
        sqlx::query_scalar("SELECT count(*) FROM events WHERE kind='integrator.report_recorded'")
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    assert_eq!(recorded, 1, "a replay emits no event");
    let (status, flaky) = report(&f, &i, &p, "flaky", "k1", None, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{flaky}");
    assert_eq!(flaky["data"]["requires_human"], false);
    let blocking = json!({"verdict":"rerun_refused","blocks_subject":true});
    let (status, stuck) = report(&f, &i, &p, "flaky", "k6", None, blocking).await;
    assert_eq!(status, StatusCode::OK, "{stuck}");
    assert_eq!(
        stuck["data"]["requires_human"], true,
        "a report that blocks its subject needs a human"
    );
    let (status, v) = report(&f, &i, &p, "privilege_gate", "k2", None, json!({})).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "privilege_gate names its result: {v}"
    );
    let (status, v) = report(&f, &i, &p, "bogus", "k3", None, json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    let (status, v) = report(&f, &f.a, &p, "flaky", "k4", None, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "agents cannot report: {v}");
    let (agent_project, _, _) = integrating_code_task(&f, "agent-owned-reports").await;
    let (status, v) = report(&f, &i, &agent_project, "flaky", "k5", None, json!({})).await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("integration_owned_by_agents"))
    );
}

// P4 S4: only a human resolves a report; a privilege_gate resolution carries
// the allow/deny decision, and open human-required reports are listed by
// `next` as human-queue items until resolved.
#[tokio::test]
async fn humans_resolve_integrator_reports_listed_by_next() {
    let f = Fixture::new().await;
    let (p, _, integration, i) = integrator_task(&f, "integrator-resolve").await;
    let result = pinned_result(&f, &i, &p, &integration["submission_id"], T0).await;
    let (_, allow) = report(
        &f,
        &i,
        &p,
        "privilege_gate",
        "allow",
        Some(&result),
        json!({}),
    )
    .await;
    let (_, deny) = report(
        &f,
        &i,
        &p,
        "privilege_gate",
        "deny",
        Some(&result),
        json!({}),
    )
    .await;
    let (_, flaky) = report(&f, &i, &p, "flaky", "f", None, json!({})).await;
    let listed = next_action(&f, &f.a, &p, "implementer").await["human_queue_items"].clone();
    assert_eq!(listed.as_array().unwrap().len(), 2, "{listed}");
    assert_eq!(listed[0]["required_actor"], "human");
    assert_eq!(listed[0]["gate"], "privilege_gate");
    assert_eq!(listed[0]["report"]["id"], allow["data"]["id"]);
    let path = format!("/api/v1/projects/{p}/integrator/reports?open=true");
    let (status, open) = f.call(&f.a, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{open}");
    assert_eq!(open["data"]["items"].as_array().unwrap().len(), 3);
    let (status, v) = resolve(
        &f,
        &f.a,
        &p,
        &allow["data"]["id"],
        json!({"note":"ok","decision":"allow"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(
        v["error"]["details"]["gate"],
        "integrator_report_resolution"
    );
    let (status, v) = resolve(
        &f,
        &i,
        &p,
        &allow["data"]["id"],
        json!({"note":"ok","decision":"allow"}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "the integrator cannot resolve: {v}"
    );
    let (status, v) = resolve(&f, &f.admin, &p, &allow["data"]["id"], json!({"note":"ok"})).await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "a gate needs a decision: {v}"
    );
    let (status, v) = resolve(
        &f,
        &f.admin,
        &p,
        &allow["data"]["id"],
        json!({"note":"ok","decision":"allow"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["allowed"], true);
    assert_eq!(v["data"]["resolved_by"], json!(f.admin.principal));
    let (_, replay) = report(
        &f,
        &i,
        &p,
        "privilege_gate",
        "allow",
        Some(&result),
        json!({}),
    )
    .await;
    assert_eq!(
        replay["data"]["allowed"], true,
        "the integrator reads the decision back"
    );
    let (status, v) = resolve(
        &f,
        &f.admin,
        &p,
        &allow["data"]["id"],
        json!({"note":"again","decision":"deny"}),
    )
    .await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("report_already_resolved"))
    );
    let (status, v) = resolve(
        &f,
        &f.admin,
        &p,
        &deny["data"]["id"],
        json!({"note":"no","decision":"deny"}),
    )
    .await;
    assert_eq!(
        (status, v["data"]["allowed"].clone()),
        (StatusCode::OK, json!(false)),
        "{v}"
    );
    let (status, v) = resolve(
        &f,
        &f.admin,
        &p,
        &flaky["data"]["id"],
        json!({"note":"x","decision":"allow"}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "only gates take a decision: {v}"
    );
    let listed = next_action(&f, &f.a, &p, "implementer").await["human_queue_items"].clone();
    assert_eq!(listed, json!([]), "resolved reports leave the human queue");
    let (_, open) = f.call(&f.a, "GET", &path, Value::Null).await;
    assert_eq!(
        open["data"]["items"].as_array().unwrap().len(),
        1,
        "the flaky report stays open"
    );
}

/// Posts a bulk resolution of `ids` as `c` under idempotency key `key`.
async fn bulk_resolve(
    f: &Fixture,
    c: &Caller,
    p: &str,
    key: &str,
    ids: &[Value],
) -> (StatusCode, Value) {
    let path = format!("/api/v1/projects/{p}/integrator/reports/bulk-resolve");
    let body = json!({"report_ids": ids, "note": "Triaged together."});
    call(f.app.clone(), c, "POST", &path, key, body).await
}

/// How many events of `kind` name record `id`.
async fn event_count(f: &Fixture, kind: &str, id: &Value) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events WHERE kind=? AND record_id=?")
        .bind(kind)
        .bind(id.as_str().unwrap())
        .fetch_one(&f.state.pool)
        .await
        .unwrap()
}

// A human resolves several non-blocking reports with one call: each gets
// resolution_kind human, the note and one event, and a replay returns the
// stored result.
#[tokio::test]
async fn a_human_bulk_resolves_non_blocking_reports() {
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "bulk-resolve").await;
    let mut ids = Vec::new();
    for key in ["f1", "f2", "f3"] {
        let (status, v) = report(&f, &i, &p, "flaky", key, None, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["bulk_resolvable"], true, "{v}");
        ids.push(v["data"]["id"].clone());
    }
    let (status, first) = bulk_resolve(&f, &f.admin, &p, "bulk-key", &ids).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    let resolved = first["data"]["resolved"].as_array().unwrap();
    assert_eq!(resolved.len(), 3, "{first}");
    for (report, id) in resolved.iter().zip(&ids) {
        assert_eq!(report["id"], *id);
        assert_eq!(report["resolution_kind"], "human", "{report}");
        assert_eq!(report["resolution_note"], "Triaged together.");
        assert_eq!(report["resolved_by"], json!(f.admin.principal));
        assert_eq!(report["bulk_resolvable"], false, "resolved: {report}");
        assert_eq!(event_count(&f, "integrator.report_resolved", id).await, 1);
        let shown = shown_report(&f, &p, id).await;
        assert_eq!(shown["resolution_kind"], "human", "{shown}");
    }
    let (status, replay) = bulk_resolve(&f, &f.admin, &p, "bulk-key", &ids).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(
        replay["data"], first["data"],
        "a replay returns the stored result"
    );
    for id in &ids {
        assert_eq!(event_count(&f, "integrator.report_resolved", id).await, 1);
    }
}

// A bulk call that includes anything it must not resolve changes nothing;
// agents and the integrator are refused.
#[tokio::test]
async fn a_bulk_resolution_that_includes_a_refused_report_changes_nothing() {
    let f = Fixture::new().await;
    let (p, _, integration, i) = integrator_task(&f, "bulk-refused").await;
    let result = pinned_result(&f, &i, &p, &integration["submission_id"], T0).await;
    let (_, ok) = report(&f, &i, &p, "flaky", "ok", None, json!({})).await;
    let (_, gate) = report(&f, &i, &p, "privilege_gate", "g", Some(&result), json!({})).await;
    // A target_failing report stores requires_human=1 while its fix task is
    // workable, which the served flag masks to false.
    let fix = fix_report(
        &f,
        &i,
        &p,
        "fix",
        target_details("target_failing", CHECK, T0),
    )
    .await;
    assert_eq!(fix["requires_human"], false, "{fix}");
    let stored: i64 =
        sqlx::query_scalar("SELECT requires_human FROM integrator_reports WHERE id=?")
            .bind(fix["id"].as_str().unwrap())
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    assert_eq!(stored, 1);
    let listed = shown_report(&f, &p, &fix["id"]).await;
    assert_eq!(
        listed["bulk_resolvable"], false,
        "stored flag decides: {listed}"
    );
    assert_eq!(gate["data"]["bulk_resolvable"], false);
    let (_, done) = report(&f, &i, &p, "flaky", "done", None, json!({})).await;
    let (status, v) = resolve(&f, &f.admin, &p, &done["data"]["id"], json!({"note":"x"})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let other = f.project("Other", "https://example.test/other.git").await;
    let foreign = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO integrator_reports(id,project_id,kind,dedupe_key,details_json,requires_human,created_by,created_at) VALUES(?,?,'flaky','foreign','{}',0,?,?)")
        .bind(&foreign).bind(&other).bind(&i.principal).bind(f.state.now())
        .execute(&f.state.pool).await.unwrap();
    let (foreign, unknown) = (json!(foreign), json!("no-such-report"));
    let all = [
        ok["data"]["id"].clone(),
        gate["data"]["id"].clone(),
        fix["id"].clone(),
        done["data"]["id"].clone(),
        foreign.clone(),
        unknown.clone(),
    ];
    let before_events: i64 = sqlx::query_scalar("SELECT count(*) FROM events")
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    let (status, v) = bulk_resolve(&f, &f.admin, &p, "refused", &all).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "reports_not_bulk_resolvable");
    let refused = v["error"]["details"]["reports"].as_array().unwrap();
    let expected = [
        (&all[1], "privilege_gate"),
        (&all[2], "requires_human"),
        (&all[3], "already_resolved"),
        (&foreign, "unknown"),
        (&unknown, "unknown"),
    ];
    assert_eq!(refused.len(), expected.len(), "{v}");
    for (entry, (id, reason)) in refused.iter().zip(expected) {
        assert_eq!(
            (&entry["report_id"], entry["reason"].as_str()),
            (id, Some(reason)),
            "{v}"
        );
    }
    let after_events: i64 = sqlx::query_scalar("SELECT count(*) FROM events")
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(before_events, after_events, "nothing was recorded");
    let unchanged = shown_report(&f, &p, &all[0]).await;
    assert_eq!(unchanged["resolved_at"], Value::Null, "{unchanged}");
    let still_open = shown_report(&f, &p, &all[2]).await;
    assert_eq!(still_open["resolved_at"], Value::Null, "{still_open}");
    let (status, v) = bulk_resolve(&f, &f.a, &p, "agent", &all[..1]).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(
        v["error"]["details"]["gate"],
        "integrator_report_resolution"
    );
    let (status, v) = bulk_resolve(&f, &i, &p, "integrator", &all[..1]).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    let unchanged = shown_report(&f, &p, &all[0]).await;
    assert_eq!(unchanged["resolved_at"], Value::Null, "{unchanged}");
    // The id list is bounded and distinct.
    let (status, v) = bulk_resolve(&f, &f.admin, &p, "empty", &[]).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    let twice = [all[0].clone(), all[0].clone()];
    let (status, v) = bulk_resolve(&f, &f.admin, &p, "twice", &twice).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    let many: Vec<Value> = (0..101).map(|n| json!(format!("r{n}"))).collect();
    let (status, v) = bulk_resolve(&f, &f.admin, &p, "many", &many).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
}

/// What the service stored about report `id`'s resolution.
#[derive(sqlx::FromRow)]
struct StoredResolution {
    resolved_at: Option<i64>,
    resolved_by: Option<String>,
    resolution_kind: Option<String>,
    resolution_note: Option<String>,
}

/// Reads report `id`'s resolution straight from the database, for tests that
/// move the clock further than any session lives.
async fn stored_report(f: &Fixture, id: &Value) -> StoredResolution {
    sqlx::query_as("SELECT resolved_at,resolved_by,resolution_kind,resolution_note FROM integrator_reports WHERE id=?")
        .bind(id.as_str().unwrap())
        .fetch_one(&f.state.pool)
        .await
        .unwrap()
}

// The sweep resolves an old non-blocking flaky report, keeps one whose check
// has a newer flaky report, never touches a blocking one, and does nothing
// when the setting is 0.
#[tokio::test]
async fn old_non_blocking_flaky_reports_expire() {
    use coordinator_server::integrator_reports::expire_stale_flaky_reports;
    const DAY: i64 = 86_400_000;
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "flaky-expiry").await;
    let flaky = |key: &'static str, details: Value| {
        let (f, i, p) = (&f, &i, &p);
        async move {
            let (status, v) = report(f, i, p, "flaky", key, None, details).await;
            assert_eq!(status, StatusCode::OK, "{v}");
            v["data"]["id"].clone()
        }
    };
    let old = flaky("old", json!({"check_name": "Old"})).await;
    let busy = flaky("busy-1", json!({"check_name": "Busy"})).await;
    let no_result = flaky(
        "no-result",
        json!({"verdict": "no_result", "blocks_subject": true, "check_name": "Old"}),
    )
    .await;
    let refused = flaky(
        "refused",
        json!({"verdict": "rerun_refused", "blocks_subject": true, "check_name": "Refused"}),
    )
    .await;
    // A second Busy report, recorded 10 days after the first (the long clock
    // jump below would expire the integrator's session before it could post).
    let busy_again = flaky("busy-2", json!({"check_name": "Busy"})).await;
    sqlx::query("UPDATE integrator_reports SET created_at=created_at+? WHERE id=?")
        .bind(10 * DAY)
        .bind(busy_again.as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();
    let mut off = f.state.clone();
    off.config.flaky_report_expiry_days = 0;
    f.clock.0.fetch_add(20 * DAY, Ordering::SeqCst);
    assert!(expire_stale_flaky_reports(&off).await.unwrap().is_empty());
    assert_eq!(stored_report(&f, &old).await.resolved_at, None);
    let closed = expire_stale_flaky_reports(&f.state).await.unwrap();
    assert_eq!(closed, vec![old.as_str().unwrap().to_owned()]);
    let shown = stored_report(&f, &old).await;
    assert_eq!(shown.resolution_kind.as_deref(), Some("automatic"));
    assert_eq!(shown.resolved_by.as_deref(), Some(i.principal.as_str()));
    assert!(shown.resolution_note.unwrap().contains("14 days"));
    assert_eq!(event_count(&f, "integrator.report_expired", &old).await, 1);
    for id in [&busy, &busy_again, &no_result, &refused] {
        assert_eq!(stored_report(&f, id).await.resolved_at, None, "{id}");
    }
    assert!(
        expire_stale_flaky_reports(&f.state)
            .await
            .unwrap()
            .is_empty()
    );
    // Once the newer report is itself old, both Busy reports expire; the
    // blocking ones stay open however old.
    f.clock.0.fetch_add(30 * DAY, Ordering::SeqCst);
    let mut closed = expire_stale_flaky_reports(&f.state).await.unwrap();
    closed.sort();
    let mut expected = vec![
        busy.as_str().unwrap().to_owned(),
        busy_again.as_str().unwrap().to_owned(),
    ];
    expected.sort();
    assert_eq!(closed, expected);
    for id in [&no_result, &refused] {
        assert_eq!(stored_report(&f, id).await.resolved_at, None, "{id}");
        assert_eq!(event_count(&f, "integrator.report_expired", id).await, 0);
    }
}

// P4 S4: report listings page newest first with a `before` cursor.
#[tokio::test]
async fn integrator_reports_page_newest_first() {
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "integrator-report-pages").await;
    for key in ["k1", "k2", "k3"] {
        let (status, v) = report(&f, &i, &p, "flaky", key, None, json!({})).await;
        assert_eq!(status, StatusCode::OK, "{v}");
    }
    let list = |query: &str| format!("/api/v1/projects/{p}/integrator/reports?{query}");
    let keys = |v: &Value| -> Vec<Value> {
        let items = v["data"]["items"].as_array().unwrap();
        items.iter().map(|r| r["dedupe_key"].clone()).collect()
    };
    let (status, first) = f.call(&f.a, "GET", &list("limit=2"), Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(keys(&first), [json!("k3"), json!("k2")]);
    let cursor = first["data"]["next_before"].as_str().unwrap().to_owned();
    let (_, rest) = f
        .call(
            &f.a,
            "GET",
            &list(&format!("limit=2&before={cursor}")),
            Value::Null,
        )
        .await;
    assert_eq!(keys(&rest), [json!("k1")]);
    assert!(rest["data"]["next_before"].is_null(), "{rest}");
    for bad in ["limit=0", "limit=1001"] {
        let (status, v) = f.call(&f.a, "GET", &list(bad), Value::Null).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {v}");
    }
    let (status, _) = f
        .call(&f.a, "GET", &list("before=missing"), Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

// The report list filters by kind, check, repository and target branch, each
// alone and combined with `open` and `task_id`, and pages the filtered set.
#[tokio::test]
async fn integrator_reports_filter_by_kind_check_and_target() {
    let f = Fixture::new().await;
    let (p, t, _, i) = integrator_task(&f, "integrator-report-filters").await;
    let task = t["id"].as_str().unwrap();
    let details = |check: &str, repo: &str, branch: &str| json!({"check_name":check,"repository_url":repo,"target_branch":branch});
    let rows = [
        (
            "a",
            "flaky",
            "Unit",
            "https://example.test/a.git",
            "main",
            None,
        ),
        (
            "b",
            "flaky",
            "Docs",
            "https://example.test/a.git",
            "main",
            Some(task),
        ),
        (
            "c",
            "fix_target",
            "Unit",
            "https://example.test/b.git",
            "main",
            None,
        ),
        (
            "d",
            "fix_target",
            "Unit",
            "https://example.test/a.git",
            "release",
            Some(task),
        ),
        (
            "e",
            "fix_target",
            "Unit",
            "https://example.test/a.git",
            "main",
            Some(task),
        ),
    ];
    let mut ids = std::collections::HashMap::new();
    for (key, kind, check, repo, branch, task_id) in rows {
        let body = json!({"kind":kind,"dedupe_key":key,"task_id":task_id,
            "details":details(check, repo, branch)});
        let (status, v) = integrator_post(&f, &i, &p, "reports", body).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        ids.insert(key, v["data"]["id"].as_str().unwrap().to_owned());
    }
    let (status, v) = resolve(
        &f,
        &f.admin,
        &p,
        &json!(ids["e"]),
        json!({"note":"Handled"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let keys = |v: &Value| -> Vec<String> {
        let items = v["data"]["items"].as_array().unwrap();
        items
            .iter()
            .map(|r| r["dedupe_key"].as_str().unwrap().to_owned())
            .collect()
    };
    let list = |query: &str| format!("/api/v1/projects/{p}/integrator/reports?{query}");
    let repo_a = "repository_url=https://example.test/a.git";
    let cases = [
        ("kind=flaky".to_owned(), vec!["b", "a"]),
        ("kind=fix_target".to_owned(), vec!["e", "d", "c"]),
        ("kind=privilege_gate".to_owned(), vec![]),
        ("check_name=Docs".to_owned(), vec!["b"]),
        ("check_name=Unit".to_owned(), vec!["e", "d", "c", "a"]),
        ("check_name=Missing".to_owned(), vec![]),
        (
            "repository_url=https://example.test/b.git".to_owned(),
            vec!["c"],
        ),
        ("target_branch=release".to_owned(), vec!["d"]),
        (
            "kind=fix_target&check_name=Unit&target_branch=main".to_owned(),
            vec!["e", "c"],
        ),
        (format!("{repo_a}&target_branch=main"), vec!["e", "b", "a"]),
        ("kind=fix_target&open=true".to_owned(), vec!["d", "c"]),
        (format!("kind=fix_target&task_id={task}"), vec!["e", "d"]),
        (
            format!("kind=fix_target&task_id={task}&open=true"),
            vec!["d"],
        ),
        (
            format!("{repo_a}&target_branch=main&task_id={task}"),
            vec!["e", "b"],
        ),
    ];
    for (query, want) in cases {
        let (status, v) = f.call(&f.a, "GET", &list(&query), Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{query}: {v}");
        assert_eq!(keys(&v), want, "{query}");
    }
    // A filtered set pages with its own cursor.
    let (_, first) = f
        .call(&f.a, "GET", &list("kind=fix_target&limit=2"), Value::Null)
        .await;
    assert_eq!(keys(&first), ["e", "d"]);
    let cursor = first["data"]["next_before"].as_str().unwrap();
    let (_, rest) = f
        .call(
            &f.a,
            "GET",
            &list(&format!("kind=fix_target&limit=2&before={cursor}")),
            Value::Null,
        )
        .await;
    assert_eq!(keys(&rest), ["c"]);
    assert!(rest["data"]["next_before"].is_null(), "{rest}");
    // An unknown kind and over-long values are refused.
    let long = "x".repeat(2049);
    let bad = [
        "kind=bogus".to_owned(),
        "kind=".to_owned(),
        format!("check_name={}", "x".repeat(513)),
        format!("target_branch={}", "x".repeat(513)),
        format!("repository_url={long}"),
        format!("task_id={}", "x".repeat(101)),
        "check_name=a%00b".to_owned(),
    ];
    for query in bad {
        let (status, v) = f.call(&f.a, "GET", &list(&query), Value::Null).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{query}: {v}");
    }
}

// Any authenticated reader shows one report in the shape of a list item; an
// unknown id or another project's report is not found, and the list filters
// by task.
#[tokio::test]
async fn integrator_reports_show_one_and_filter_by_task() {
    let f = Fixture::new().await;
    let (p, t, _, i) = integrator_task(&f, "integrator-report-show").await;
    let task = t["id"].as_str().unwrap();
    let about_task = json!({"kind":"flaky","dedupe_key":"on-task","task_id":task,"details":{"verdict":"rerun_refused"}});
    let (status, mine) = integrator_post(&f, &i, &p, "reports", about_task).await;
    assert_eq!(status, StatusCode::OK, "{mine}");
    let (status, other) = report(&f, &i, &p, "flaky", "no-task", None, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{other}");
    let show = |p: &str, id: &Value| {
        format!(
            "/api/v1/projects/{p}/integrator/reports/{}",
            id.as_str().unwrap()
        )
    };
    let (status, found) = f
        .call(&f.a, "GET", &show(&p, &mine["data"]["id"]), Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{found}");
    assert_eq!(found["data"], mine["data"], "the shape of a list item");
    let list = format!("/api/v1/projects/{p}/integrator/reports");
    let (_, listed) = f.call(&f.a, "GET", &list, Value::Null).await;
    assert!(
        listed["data"]["items"]
            .as_array()
            .unwrap()
            .contains(&found["data"]),
        "{listed}"
    );
    let (status, v) = f
        .call(&f.a, "GET", &show(&p, &json!("missing")), Value::Null)
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{v}");
    let (agent_project, _, _) = integrating_code_task(&f, "report-show-other").await;
    let (status, v) = f
        .call(
            &f.a,
            "GET",
            &show(&agent_project, &mine["data"]["id"]),
            Value::Null,
        )
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "another project's report: {v}"
    );
    let (status, v) = f
        .call(
            &f.a,
            "GET",
            &show("missing", &mine["data"]["id"]),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{v}");
    let (status, filtered) = f
        .call(&f.a, "GET", &format!("{list}?task_id={task}"), Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{filtered}");
    assert_eq!(filtered["data"]["items"], json!([mine["data"]]));
    let (status, none) = f
        .call(&f.a, "GET", &format!("{list}?task_id=missing"), Value::Null)
        .await;
    assert_eq!(status, StatusCode::OK, "{none}");
    assert_eq!(none["data"]["items"], json!([]));
    assert!(none["data"]["next_before"].is_null(), "{none}");
}

/// Posts attempt `attempt` of run 900 of the roster check on R under `blob`.
async fn receipt_attempt(
    f: &Fixture,
    i: &Caller,
    p: &str,
    result: &str,
    (attempt, blob, conclusion): (i64, &str, &str),
) {
    let body = json!({"result_id":result,"check_name":CHECK,"run_id":900,"run_attempt":attempt,"head_sha":R,"app_id":15368,"workflow_path":".github/workflows/checks.yml","workflow_blob":blob,"conclusion":conclusion});
    let (status, v) = integrator_post(f, i, p, "receipts", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
}

/// An integrator `check_failed` revise citing `cited`.
fn check_failed_body(submission: &Value, cited: Value) -> Value {
    json!({"submission_id":submission,"reason_code":"check_failed","evidence":"workspace tests failed twice","result_id":cited})
}

/// Asserts a `check_failure_not_reproduced` refusal.
fn assert_not_reproduced(status: StatusCode, v: &Value) {
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("check_failure_not_reproduced")),
        "{v}"
    );
}

// P4 S4b: the integrator's check_failed revise must cite a result on which
// one roster check's deciding attempt failed after an earlier failure.
#[tokio::test]
async fn integrator_check_failed_needs_a_reproduced_deciding_failure() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "integrator-check-failed").await;
    let submission = &integration["submission_id"];
    let result = pinned_result(&f, &i, &p, submission, T0).await;
    let (status, v) = integrator_post(
        &f,
        &i,
        &p,
        "revise",
        check_failed_body(submission, Value::Null),
    )
    .await;
    assert_not_reproduced(status, &v);
    receipt_attempt(&f, &i, &p, &result, (1, BLOB, "failure")).await;
    receipt_attempt(&f, &i, &p, &result, (2, &"cd".repeat(20), "failure")).await;
    let revise = check_failed_body(submission, json!(result));
    let (status, v) = integrator_post(&f, &i, &p, "revise", revise.clone()).await;
    assert_not_reproduced(status, &v);
    assert_eq!(
        v["error"]["details"]["checks"]["workspace-tests"]["failures"],
        1
    );
    let (status, _) = integrator_post(
        &f,
        &i,
        &p,
        "revise",
        check_failed_body(submission, json!("nope")),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    receipt_attempt(&f, &i, &p, &result, (3, BLOB, "timed_out")).await;
    receipt_attempt(&f, &i, &p, &result, (4, BLOB, "success")).await;
    let (status, v) = integrator_post(&f, &i, &p, "revise", revise.clone()).await;
    assert_not_reproduced(status, &v);
    receipt_attempt(&f, &i, &p, &result, (5, BLOB, "failure")).await;
    let (status, v) = integrator_post(&f, &i, &p, "revise", revise).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(subject_state(&f, &t).await.0, "revision_needed");
}

/// Posts a blocking `rerun_refused` report for attempt 1 of `run` of `result`
/// and returns its id.
async fn rerun_refused(f: &Fixture, i: &Caller, p: &str, result: &str, run: i64) -> Value {
    let details =
        json!({"verdict":"rerun_refused","run_id":run,"run_attempt":1,"blocks_subject":true});
    let key = format!("{result}:{run}:rerun_refused");
    let (status, v) = report(f, i, p, "flaky", &key, Some(result), details).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["requires_human"], true, "{v}");
    v["data"]["id"].clone()
}

/// The resolution note of report `id`, if it is resolved.
async fn resolution_note(f: &Fixture, id: &Value) -> Option<String> {
    sqlx::query_scalar("SELECT resolution_note FROM integrator_reports WHERE id=?")
        .bind(id.as_str().unwrap())
        .fetch_one(&f.state.pool)
        .await
        .unwrap()
}

// A refused rerun pages a human only until the rerun goes through: the
// service resolves the report when it records a newer attempt of that run,
// and leaves other blocking reports and other runs alone.
#[tokio::test]
async fn a_later_rerun_resolves_its_rerun_refused_report() {
    let f = Fixture::new().await;
    let (p, _, integration, i) = integrator_task(&f, "integrator-rerun-resolves").await;
    let result = pinned_result(&f, &i, &p, &integration["submission_id"], T0).await;
    let refused = rerun_refused(&f, &i, &p, &result, 900).await;
    let other_run = rerun_refused(&f, &i, &p, &result, 901).await;
    let blocking = json!({"verdict":"no_result","blocks_subject":true});
    let (_, no_result) = report(&f, &i, &p, "flaky", "k-no-result", Some(&result), blocking).await;
    receipt_attempt(&f, &i, &p, &result, (1, BLOB, "failure")).await;
    assert_eq!(resolution_note(&f, &refused).await, None, "same attempt");
    receipt_attempt(&f, &i, &p, &result, (2, BLOB, "success")).await;
    let note = resolution_note(&f, &refused).await.unwrap();
    assert!(note.contains("later rerun"), "{note}");
    assert_eq!(resolution_note(&f, &other_run).await, None);
    assert_eq!(resolution_note(&f, &no_result["data"]["id"]).await, None);
    let (_, queue) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/integrator/reports?open=true"),
            Value::Null,
        )
        .await;
    let open: Vec<&Value> = queue["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["id"])
        .collect();
    assert!(!open.contains(&&refused), "{queue}");
    assert_eq!(open.len(), 2, "{queue}");
}

// A job CI never started gets no receipt, so a receipt for a newer attempt
// of its run means the check ran: only that check's receipt closes the
// `ci_not_started` report, and until then the task says what to look at.
#[tokio::test]
async fn a_started_job_resolves_its_ci_not_started_report() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "integrator-not-started").await;
    let result = pinned_result(&f, &i, &p, &integration["submission_id"], T0).await;
    let not_started = |check: &str| {
        json!({"verdict":"ci_not_started","run_id":900,"run_attempt":1,"check_name":check,
            "annotation":"spending limit","blocks_subject":true})
    };
    let other = not_started("Another check");
    let (_, other) = report(&f, &i, &p, "flaky", "k-other", Some(&result), other).await;
    let named = not_started(CHECK);
    let (status, v) = report(&f, &i, &p, "flaky", "k-named", Some(&result), named).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["requires_human"], true, "{v}");
    let workflow = shown_workflow(&f, &p, &t).await;
    let action = workflow["integration_blocked"]["action"].as_str().unwrap();
    assert!(
        action.contains(&format!("CI did not start check {CHECK} (spending limit)")),
        "{action}"
    );
    receipt_attempt(&f, &i, &p, &result, (2, BLOB, "success")).await;
    let note = resolution_note(&f, &v["data"]["id"]).await.unwrap();
    assert!(note.contains("later rerun"), "{note}");
    assert_eq!(resolution_note(&f, &other["data"]["id"]).await, None);
}

// The same report also closes when its result is integrated, without any
// rerun.
#[tokio::test]
async fn an_integrated_result_resolves_its_rerun_refused_report() {
    let f = Fixture::new().await;
    let (p, _, integration, i) = integrator_task(&f, "integrator-refused-integrated").await;
    let result = authorized(&f, &i, &p, &integration["submission_id"], T0).await;
    let refused = rerun_refused(&f, &i, &p, &result, 901).await;
    assert_eq!(resolution_note(&f, &refused).await, None);
    let (status, v) = observe(&f, &i, &p, &result, R, "contained").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let note = resolution_note(&f, &refused).await.unwrap();
    assert!(note.contains("integrated or superseded"), "{note}");
}

// ... or when its submission is superseded by the integrator's revise.
#[tokio::test]
async fn a_superseded_result_resolves_its_rerun_refused_report() {
    let f = Fixture::new().await;
    let (p, _, integration, i) = integrator_task(&f, "integrator-refused-superseded").await;
    let submission = &integration["submission_id"];
    let result = pinned_result(&f, &i, &p, submission, T0).await;
    let refused = rerun_refused(&f, &i, &p, &result, 901).await;
    receipt_attempt(&f, &i, &p, &result, (1, BLOB, "failure")).await;
    receipt_attempt(&f, &i, &p, &result, (2, BLOB, "failure")).await;
    assert_eq!(resolution_note(&f, &refused).await, None);
    let revise = check_failed_body(submission, json!(result));
    let (status, v) = integrator_post(&f, &i, &p, "revise", revise).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(resolution_note(&f, &refused).await.is_some());
}

/// The workflow view `tasks show` returns for task `t`.
async fn shown_workflow(f: &Fixture, p: &str, t: &Value) -> Value {
    let path = format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap());
    let (status, v) = f.call(&f.a, "GET", &path, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["data"]["workflow"].clone()
}

/// Posts a blocking `fix_target` report for the fixture target and returns it.
async fn fix_target(f: &Fixture, i: &Caller, p: &str, name: &str, result: &str) -> Value {
    let details = json!({"verdict":"target_failing","repository_url":format!("https://example.test/{name}.git"),
        "target_branch":"main","x":"4444444444444444444444444444444444444444",
        "check_name":CHECK,"result_id":result,"r":R,"blocks_subject":true});
    let (status, v) = report(
        f,
        i,
        p,
        "fix_target",
        "target:x:target_failing",
        None,
        details,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(v["data"]["fix_task_id"].is_string(), "{v}");
    assert_eq!(
        v["data"]["requires_human"], false,
        "the service's own fix task handles it: {v}"
    );
    v["data"]["id"].clone()
}

fn assert_unblocked(workflow: &Value) {
    assert!(workflow["integration_blocked"].is_null(), "{workflow}");
    let actions = workflow["next_actions"].to_string();
    assert!(actions.contains("claim the integration"), "{actions}");
}

// An open blocking report shows on the task's workflow view with its kind,
// verdict, target revision and check, and its next_actions name the human
// action; resolving the report clears both.
#[tokio::test]
async fn a_blocking_target_report_shows_on_the_task_until_resolved() {
    let f = Fixture::new().await;
    let name = "integration-blocked-resolve";
    let (p, t, integration, i) = integrator_task(&f, name).await;
    let result = pinned_result(&f, &i, &p, &integration["submission_id"], T0).await;
    assert_unblocked(&shown_workflow(&f, &p, &t).await);
    let id = fix_target(&f, &i, &p, name, &result).await;
    let workflow = shown_workflow(&f, &p, &t).await;
    let blocked = &workflow["integration_blocked"];
    assert_eq!(blocked["report_id"], id, "{workflow}");
    assert_eq!(blocked["kind"], "fix_target");
    assert_eq!(blocked["verdict"], "target_failing");
    assert_eq!(blocked["check_name"], CHECK);
    assert_eq!(
        blocked["target_revision"],
        "4444444444444444444444444444444444444444"
    );
    let actions = workflow["next_actions"].as_array().unwrap();
    assert_eq!(actions.len(), 1, "{workflow}");
    let action = actions[0].as_str().unwrap();
    let fix = blocked["fix_task"]["task_id"]
        .as_str()
        .expect("the service opened a fix task");
    assert!(action.contains(fix), "{action}");
    assert!(action.contains("resolves itself"), "{action}");
    assert!(!action.contains("  "), "no runs of spaces: {action}");
    assert_eq!(blocked["requires_human"], false, "{blocked}");
    assert!(action.contains(id.as_str().unwrap()), "{action}");
    assert!(!action.contains("claim the integration"), "{action}");
    assert_eq!(
        workflow["blockers"],
        json!([]),
        "not a requirements blocker"
    );
    let (status, v) = resolve(&f, &f.admin, &p, &id, json!({"note":"target fixed"})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_unblocked(&shown_workflow(&f, &p, &t).await);
}

// A result that changes a roster check's own workflow file is reported by
// the integrator as a `roster_workflow_changed` fix_target report naming the
// result. It needs a human, opens no fix task, blocks the subject and tells
// the human to ship it outside the integrator, never to allow it.
#[tokio::test]
async fn a_roster_workflow_change_blocks_its_subject_with_the_ship_route() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "integration-blocked-roster").await;
    let result = pinned_result(&f, &i, &p, &integration["submission_id"], T0).await;
    let details = json!({"verdict":"roster_workflow_changed","r":R,"t0":T0,
        "roster_workflows":[".github/workflows/ci.yml"],"blocks_subject":true,
        "reason":"land it outside the integrator"});
    let (status, v) = report(
        &f,
        &i,
        &p,
        "fix_target",
        "s:roster_workflow",
        Some(&result),
        details,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["requires_human"], true, "{v}");
    assert!(
        v["data"]["fix_task_id"].is_null(),
        "no service fix task: {v}"
    );
    let workflow = shown_workflow(&f, &p, &t).await;
    let blocked = &workflow["integration_blocked"];
    assert_eq!(blocked["verdict"], "roster_workflow_changed", "{workflow}");
    assert_eq!(blocked["result_revision"], R);
    let action = workflow["next_actions"][0].as_str().unwrap();
    let parts = [
        "scripts/ship.py",
        ".github/workflows/ci.yml",
        R,
        "already contained",
        "reopen",
    ];
    for part in parts {
        assert!(action.contains(part), "{part}: {action}");
    }
    assert!(
        action.contains(v["data"]["id"].as_str().unwrap()),
        "{action}"
    );
    assert!(
        !action.contains("fails on target") && !action.contains("  "),
        "{action}"
    );
}

// The block also clears when the subject integrates without anyone
// resolving the report, and a report of another target does not block.
#[tokio::test]
async fn a_blocking_report_clears_when_the_subject_integrates() {
    let f = Fixture::new().await;
    let name = "integration-blocked-integrated";
    let (p, t, integration, i) = integrator_task(&f, name).await;
    let result = authorized(&f, &i, &p, &integration["submission_id"], T0).await;
    let other = json!({"verdict":"target_failing","repository_url":"https://example.test/other.git",
        "target_branch":"main","x":"4444444444444444444444444444444444444444",
        "check_name":CHECK,"blocks_subject":true});
    report(&f, &i, &p, "fix_target", "other", None, other).await;
    assert_unblocked(&shown_workflow(&f, &p, &t).await);
    fix_target(&f, &i, &p, name, &result).await;
    let blocked = shown_workflow(&f, &p, &t).await;
    assert_eq!(blocked["integration_blocked"]["kind"], "fix_target");
    let (status, v) = observe(&f, &i, &p, &result, R, "contained").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let workflow = shown_workflow(&f, &p, &t).await;
    assert_eq!(workflow["phase"], "done", "{workflow}");
    assert!(workflow["integration_blocked"].is_null(), "{workflow}");
}

// P4 S4b: cancelled and skipped attempts are not failures; a skipped
// deciding attempt passes the check for push authority, as on GitHub.
#[tokio::test]
async fn cancelled_and_skipped_receipts_are_not_failures() {
    let f = Fixture::new().await;
    let (p, _, integration, i) = integrator_task(&f, "integrator-skipped").await;
    let submission = &integration["submission_id"];
    let result = pinned_result(&f, &i, &p, submission, T0).await;
    receipt_attempt(&f, &i, &p, &result, (1, BLOB, "cancelled")).await;
    receipt_attempt(&f, &i, &p, &result, (2, BLOB, "skipped")).await;
    let revise = check_failed_body(submission, json!(result));
    let (status, v) = integrator_post(&f, &i, &p, "revise", revise).await;
    assert_not_reproduced(status, &v);
    let (status, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(
        (status, v["data"]["granted"].clone()),
        (StatusCode::OK, json!(true)),
        "{v}"
    );
}

/// The task as the service reports it now, as seen by `f.a`: its current
/// revision, `eligible_to_claim` and unmet preconditions.
async fn fresh_task(f: &Fixture, p: &str, t: &Value) -> Value {
    let path = format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap());
    let (status, v) = f.call(&f.a, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["data"].clone()
}

/// A 40-hex-digit fixture candidate revision numbered `n`.
fn candidate(n: u32) -> String {
    format!("{n:040x}")
}

/// Claims, checks out and submits code task `t` with candidate `c` on an
/// integrator project (policy revision 3); returns the submission id.
async fn submit_code(f: &Fixture, p: &str, t: &Value, c: &str) -> Value {
    let t = fresh_task(f, p, t).await;
    let owner = f.claim(&f.a, p, &t, 3).await;
    f.checkout(&f.a, p, &owner, BASE).await;
    let repo: String = sqlx::query_scalar("SELECT repository_url FROM projects WHERE id=?")
        .bind(p)
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    let submitted = f
        .submit(
            &f.a,
            p,
            &t,
            &owner,
            "code",
            3,
            Some(&repo),
            Some(BASE),
            Some(c),
            Some(R),
        )
        .await;
    activity(&submitted, "integration")["submission_id"].clone()
}

/// A new code task in `p` submitted with candidate `c`: the task and its
/// submission id.
async fn new_subject(f: &Fixture, p: &str, c: &str) -> (Value, Value) {
    let t = f.task(p, "code", "Revised subject").await;
    let submission = submit_code(f, p, &t, c).await;
    (t, submission)
}

/// Pins a result of `submission` (candidate `c`) at T0 and returns its id.
async fn result_of(f: &Fixture, i: &Caller, p: &str, submission: &Value, c: &str) -> String {
    let mut body = result_body(submission.as_str().unwrap(), T0, R);
    body["c"] = json!(c);
    body["landing_range"] = json!([c]);
    let (status, v) = integrator_post(f, i, p, "results", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["data"]["id"].as_str().unwrap().to_owned()
}

/// A new code task in `p` with candidate `c` that the integrator
/// published; returns its task id and published result id.
async fn published_landing(f: &Fixture, i: &Caller, p: &str, c: &str) -> (String, String) {
    let (t, submission) = new_subject(f, p, c).await;
    let result = result_of(f, i, p, &submission, c).await;
    receipt(f, i, p, &result, 900, "success").await;
    let (status, v) = authority(f, i, p, &result).await;
    assert_eq!(v["data"]["granted"], true, "{status} {v}");
    let (status, v) = observe(f, i, p, &result, R, "contained").await;
    assert_eq!(v["data"]["disposition"], "published", "{status} {v}");
    (t["id"].as_str().unwrap().to_owned(), result)
}

/// Posts a `conflict` revise of `submission` citing `moved_by`.
async fn conflict_revise(
    f: &Fixture,
    i: &Caller,
    p: &str,
    submission: &Value,
    moved_by: Option<&str>,
) -> (StatusCode, Value) {
    let body = json!({"submission_id":submission,"reason_code":"conflict","evidence":"CONFLICT (content): src/lib.rs","moved_by_result_id":moved_by});
    integrator_post(f, i, p, "revise", body).await
}

/// Revises `submission` of `t` and resubmits candidate `c`; returns the new
/// submission id.
async fn revise_and_resubmit(
    f: &Fixture,
    i: &Caller,
    p: &str,
    (t, submission): (&Value, &Value),
    moved_by: Option<&str>,
    c: &str,
) -> Value {
    let (status, v) = conflict_revise(f, i, p, submission, moved_by).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["park_reason"], Value::Null, "{v}");
    submit_code(f, p, t, c).await
}

/// Brings subject `t` to the edge of the revise limit (one revise short of
/// `REVISE_LIMIT`) with revises that are not serialized, each followed by a
/// resubmission of `c`. Returns the current submission id.
async fn at_the_edge(
    f: &Fixture,
    i: &Caller,
    p: &str,
    t: &Value,
    submission: Value,
    c: &str,
) -> Value {
    let mut submission = submission;
    for _ in 0..2 {
        submission = revise_and_resubmit(f, i, p, (t, &submission), None, c).await;
    }
    submission
}

/// Asserts the revise applied without serializing and parked the subject
/// for `reason`.
fn assert_parking(status: StatusCode, v: &Value, reason: &str) {
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["serialized_after"], Value::Null, "{v}");
    assert_eq!(v["data"]["park_reason"], reason, "{v}");
}

/// Asserts task `t` is parked for agents: GET shows the unmet
/// `revise_limit_reached` precondition and an explicit claim is refused
/// with the same code.
async fn assert_parked(f: &Fixture, p: &str, t: &Value) {
    let task = fresh_task(f, p, t).await;
    assert_eq!(task["eligible_to_claim"], false, "{task}");
    let codes: Vec<&Value> = task["unmet_preconditions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| &u["code"])
        .collect();
    assert!(codes.contains(&&json!("revise_limit_reached")), "{task}");
    let (status, v) = f.call(&f.a, "POST", &format!("/api/v1/projects/{p}/claims"), json!({"task_id":task["id"],"expected_task_revision":task["revision"],"mode":"work","policy_revision":3,"instruction_version":coordinator_core::INSTRUCTION_VERSION})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(v["error"]["code"], "revise_limit_reached", "{v}");
    assert_eq!(v["error"]["details"]["required_actor"], "human", "{v}");
}

/// Asserts task `t` is claimable and is what `next` offers an implementer.
async fn assert_claimable(f: &Fixture, p: &str, t: &Value) {
    let task = fresh_task(f, p, t).await;
    assert_eq!(task["eligible_to_claim"], true, "{task}");
    let offered = next_action(f, &f.a, p, "implementer").await;
    assert_eq!(offered["action"]["task_id"], t["id"], "{offered}");
}

/// The prerequisites recorded for task `t`.
async fn prerequisites(f: &Fixture, t: &Value) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT prerequisite_id FROM task_dependencies WHERE task_id=? ORDER BY prerequisite_id",
    )
    .bind(t["id"].as_str().unwrap())
    .fetch_all(&f.state.pool)
    .await
    .unwrap()
}

// P4 S4d: a revise below the edge of the limit only records the landing.
#[tokio::test]
async fn integrator_revise_below_the_limit_only_records_the_landing() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "serialize-below").await;
    let (landing, result) = published_landing(&f, &i, &p, &candidate(0xa1)).await;
    let submission = &integration["submission_id"];
    let (status, v) = conflict_revise(&f, &i, &p, submission, Some(&result)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["serialized_after"], Value::Null);
    assert_eq!(v["data"]["park_reason"], Value::Null);
    assert_eq!(v["data"]["revise"]["landing_task_id"], json!(landing));
    assert!(prerequisites(&f, &t).await.is_empty());
    let row: (Option<String>, Option<String>) = sqlx::query_as(
        "SELECT landing_task_id,serialized_after FROM integrator_revises WHERE submission_id=?",
    )
    .bind(submission.as_str().unwrap())
    .fetch_one(&f.state.pool)
    .await
    .unwrap();
    assert_eq!(row, (Some(landing), None));
}

/// Asserts the canceled integration `integration` of subject `t` carries the
/// cancel reason `code` in its activity, in the task's workflow and
/// lifecycle history, and in the revision-needed next action.
async fn assert_cancel_reason(
    f: &Fixture,
    p: &str,
    t: &Value,
    integration: &Value,
    code: &str,
    target_revision: &str,
) {
    let path = format!(
        "/api/v1/projects/{p}/workflow-activities/{}",
        integration["id"].as_str().unwrap()
    );
    let (status, activity) = f.call(&f.a, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{activity}");
    let reason = &activity["data"]["cancel_reason"];
    assert_eq!(activity["data"]["status"], "canceled", "{activity}");
    assert_eq!(reason["code"], code, "{activity}");
    assert!(
        reason["detail"]
            .as_str()
            .unwrap()
            .contains("Integrator revise: conflict"),
        "{activity}"
    );
    assert_eq!(
        reason["context"]["submission_base_revision"], BASE,
        "{activity}"
    );
    assert_eq!(
        reason["context"]["target_revision"], target_revision,
        "{activity}"
    );
    assert_eq!(
        reason["context"]["evidence"], "CONFLICT (content): src/lib.rs",
        "{activity}"
    );
    let task = fresh_task(f, p, t).await;
    let activities = task["workflow"]["activities"].as_array().unwrap();
    let in_task = activities
        .iter()
        .find(|a| a["id"] == integration["id"])
        .unwrap();
    assert_eq!(in_task["cancel_reason"], *reason, "{task}");
    assert_eq!(task["workflow"]["phase"], "revision_needed", "{task}");
    let actions = task["workflow"]["next_actions"].as_array().unwrap();
    assert!(
        actions
            .iter()
            .any(|a| a.as_str().unwrap().contains(&format!("canceled ({code})"))),
        "{task}"
    );
    let event = task["lifecycle_events"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["action"] == "activity_canceled")
        .unwrap_or_else(|| panic!("{task}"));
    assert_eq!(event["reason_code"], code, "{event}");
    assert_eq!(event["reason"], reason["detail"], "{event}");
    assert_eq!(event["activity_id"], integration["id"], "{event}");
    assert_eq!(
        event["context"]["target_revision"], target_revision,
        "{event}"
    );
}

// A revise that names the result that moved the target cancels the
// integration as `target_advanced`, with the target and submission base.
#[tokio::test]
async fn a_target_advanced_revise_records_why_the_integration_was_canceled() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "cancel-target-advanced").await;
    let (_, result) = published_landing(&f, &i, &p, &candidate(0xa1)).await;
    let (status, v) =
        conflict_revise(&f, &i, &p, &integration["submission_id"], Some(&result)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_cancel_reason(&f, &p, &t, &integration, "target_advanced", R).await;
}

// A conflict revise that names no moving result is a `merge_conflict`; the
// target revision is the one the integrator last pinned for the submission.
#[tokio::test]
async fn a_merge_conflict_revise_records_why_the_integration_was_canceled() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "cancel-merge-conflict").await;
    let submission = &integration["submission_id"];
    result_of(
        &f,
        &i,
        &p,
        submission,
        "2222222222222222222222222222222222222222",
    )
    .await;
    let (status, v) = conflict_revise(&f, &i, &p, submission, None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_cancel_reason(&f, &p, &t, &integration, "merge_conflict", T0).await;
}

// P4 S4d: the revise that would reach the limit is serialized after a new
// landing, does not count toward the limit, and leaves the subject
// claimable and offered by `next`.
#[tokio::test]
async fn a_serialized_subject_stays_claimable() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "serialize-claimable").await;
    let (landing, result) = published_landing(&f, &i, &p, &candidate(0xa1)).await;
    let c = "2222222222222222222222222222222222222222";
    let submission = at_the_edge(&f, &i, &p, &t, integration["submission_id"].clone(), c).await;
    let (status, v) = conflict_revise(&f, &i, &p, &submission, Some(&result)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["serialized_after"], json!(landing));
    assert_eq!(v["data"]["park_reason"], Value::Null);
    assert_eq!(prerequisites(&f, &t).await, std::slice::from_ref(&landing));
    assert_eq!(subject_state(&f, &t).await.0, "revision_needed");
    assert_claimable(&f, &p, &t).await;
}

// P4 S4d: landings A, B, then A again: the repeat is a persistent cycle, so
// that revise applies and parks the subject, and agents cannot claim it.
#[tokio::test]
async fn a_repeated_landing_parks_the_subject() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "serialize-repeat").await;
    let (a, result_a) = published_landing(&f, &i, &p, &candidate(0xa1)).await;
    let (b, result_b) = published_landing(&f, &i, &p, &candidate(0xb1)).await;
    let c = "2222222222222222222222222222222222222222";
    let mut submission = at_the_edge(&f, &i, &p, &t, integration["submission_id"].clone(), c).await;
    for (landing, result) in [(&a, &result_a), (&b, &result_b)] {
        let (status, v) = conflict_revise(&f, &i, &p, &submission, Some(result)).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["serialized_after"], json!(landing), "{v}");
        assert_claimable(&f, &p, &t).await;
        submission = submit_code(&f, &p, &t, c).await;
    }
    let (status, v) = conflict_revise(&f, &i, &p, &submission, Some(&result_a)).await;
    assert_parking(status, &v, "landing_repeated");
    let mut both = vec![a, b];
    both.sort();
    assert_eq!(prerequisites(&f, &t).await, both);
    assert_parked(&f, &p, &t).await;
    let offered = next_action(&f, &f.a, &p, "implementer").await;
    assert_ne!(offered["action"]["task_id"], t["id"], "{offered}");
    let next_claim = json!({"mode":"work","policy_revision":3,"instruction_version":coordinator_core::INSTRUCTION_VERSION});
    let path = format!("/api/v1/projects/{p}/claims");
    let (status, v) = f.call(&f.a, "POST", &path, next_claim).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(
        v["data"]["claim"],
        Value::Null,
        "a parked task is skipped: {v}"
    );
}

// P4 S4d: at the edge, a revise that cannot be serialized applies and parks
// the subject, naming why; a parked subject refuses further revises.
#[tokio::test]
async fn an_unserializable_revise_at_the_edge_parks_the_subject() {
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "serialize-park").await;
    let (landing, result) = published_landing(&f, &i, &p, &candidate(0xa1)).await;
    for (n, moved_by) in [(1, None), (2, Some("nope"))] {
        let (t, s) = edge_subject(&f, &i, &p, n).await;
        let (status, v) = conflict_revise(&f, &i, &p, &s, moved_by).await;
        assert_parking(status, &v, "landing_unknown");
        assert_parked(&f, &p, &t).await;
    }
    let (t, s) = edge_subject(&f, &i, &p, 3).await;
    let own = result_of(&f, &i, &p, &s, &candidate(3)).await;
    let (status, v) = conflict_revise(&f, &i, &p, &s, Some(&own)).await;
    assert_parking(status, &v, "landing_unknown");
    assert_parked(&f, &p, &t).await;
    let (t, s) = edge_subject(&f, &i, &p, 4).await;
    let own = result_of(&f, &i, &p, &s, &candidate(4)).await;
    sqlx::query("INSERT INTO integrator_observations(id,result_id,tip,ancestry,disposition,evidence,observed_by,observed_at) VALUES('own',?,?,'contained','published','x',?,0)")
        .bind(&own).bind(R).bind(&i.principal).execute(&f.state.pool).await.unwrap();
    let (status, v) = conflict_revise(&f, &i, &p, &s, Some(&own)).await;
    assert_parking(status, &v, "landing_is_subject");
    assert_parked(&f, &p, &t).await;
    let (t, s) = edge_subject(&f, &i, &p, 5).await;
    let failed = result_of(&f, &i, &p, &s, &candidate(5)).await;
    receipt_attempt(&f, &i, &p, &failed, (1, BLOB, "failure")).await;
    receipt_attempt(&f, &i, &p, &failed, (2, BLOB, "failure")).await;
    let body = json!({"submission_id":s,"reason_code":"check_failed","evidence":"x","result_id":failed,"moved_by_result_id":result});
    let (status, v) = integrator_post(&f, &i, &p, "revise", body).await;
    assert_parking(status, &v, "not_a_conflict");
    assert_parked(&f, &p, &t).await;
    let (t, s) = edge_subject(&f, &i, &p, 6).await;
    sqlx::query("INSERT INTO task_dependencies(project_id,task_id,prerequisite_id) VALUES(?,?,?)")
        .bind(&p)
        .bind(&landing)
        .bind(t["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();
    let (status, v) = conflict_revise(&f, &i, &p, &s, Some(&result)).await;
    assert_parking(status, &v, "dependency_cycle");
    assert!(prerequisites(&f, &t).await.is_empty());
    let (t, s) = new_subject(&f, &p, &candidate(7)).await;
    seed_revises(&f, &i, &t, 3).await;
    let (status, v) = conflict_revise(&f, &i, &p, &s, Some(&result)).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(v["error"]["details"]["gate"], "revise_limit_reached", "{v}");
    assert_eq!(
        v["error"]["details"]["park_reason"], "subject_parked",
        "{v}"
    );
}

/// A new subject in `p` with candidate number `n`, brought to the edge of
/// the revise limit; returns the task and its current submission id.
async fn edge_subject(f: &Fixture, i: &Caller, p: &str, n: u32) -> (Value, Value) {
    let c = candidate(n);
    let (t, submission) = new_subject(f, p, &c).await;
    let submission = at_the_edge(f, i, p, &t, submission, &c).await;
    (t, submission)
}

/// Seeds `n` agent revises of task `t`'s current submission in the last
/// 24 hours (the limits count `submission.reopened` events).
async fn seed_revises(f: &Fixture, i: &Caller, t: &Value, n: usize) {
    for _ in 0..n {
        sqlx::query("INSERT INTO events(actor_id,kind,record_id,data_json,created_at) SELECT ?,'submission.reopened',current_submission_id,'{}',? FROM workflow_subjects WHERE task_id=?")
            .bind(&i.principal).bind(f.state.now()).bind(t["id"].as_str().unwrap())
            .execute(&f.state.pool).await.unwrap();
    }
}

/// The `task.unparked` events recorded for task `t`.
async fn unpark_events(f: &Fixture, t: &Value) -> Vec<(String, String)> {
    sqlx::query_as("SELECT p.kind,e.data_json FROM events e JOIN principals p ON p.id=e.actor_id WHERE e.kind='task.unparked' AND e.record_id=? ORDER BY e.seq")
        .bind(t["id"].as_str().unwrap()).fetch_all(&f.state.pool).await.unwrap()
}

// A human unparks a parked task: agent credentials are refused, the human's
// action records an event and leaves the task claimable before the 24 hour
// window lapses, and revises after it count again.
#[tokio::test]
async fn a_human_unparks_a_parked_task() {
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "unpark").await;
    let (t, s) = edge_subject(&f, &i, &p, 1).await;
    let (status, v) = conflict_revise(&f, &i, &p, &s, None).await;
    assert_parking(status, &v, "landing_unknown");
    assert_parked(&f, &p, &t).await;
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}/unpark",
        t["id"].as_str().unwrap()
    );
    let body = json!({"reason":"checked the conflicts by hand"});
    // The integrator's own credential may only call the integrator API.
    let (status, v) = f.call(&i, "POST", &path, body.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    for agent in [&f.a, &f.b] {
        let (status, v) = f.call(agent, "POST", &path, body.clone()).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
        assert_eq!(v["error"]["details"]["required_actor"], "human", "{v}");
        assert_eq!(v["error"]["details"]["gate"], "unpark", "{v}");
    }
    assert_parked(&f, &p, &t).await;
    assert!(unpark_events(&f, &t).await.is_empty());
    // Hours before the 24 hour window lapses.
    f.clock.0.fetch_add(3_600_000, Ordering::SeqCst);
    let (status, v) = f.call(&f.admin, "POST", &path, json!({"reason":""})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    let (status, v) = f.call(&f.admin, "POST", &path, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["unparked"], true, "{v}");
    assert_eq!(v["data"]["cleared_counted_revises_24h"], 3, "{v}");
    assert_claimable(&f, &p, &t).await;
    let events = unpark_events(&f, &t).await;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0].0, "human");
    assert!(events[0].1.contains("checked the conflicts by hand"));
    let detail = fresh_task(&f, &p, &t).await;
    assert_eq!(
        detail["lifecycle_events"][0]["action"], "unparked",
        "{detail}"
    );
    assert_eq!(
        detail["lifecycle_events"][0]["reason"],
        "checked the conflicts by hand"
    );
    // Nothing is parked now, so a second unpark is refused.
    let (status, v) = f
        .call(&f.admin, "POST", &path, json!({"reason":"again"}))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "task_not_parked", "{v}");
    // Revises after the unpark count toward the limit again.
    f.clock.0.fetch_add(60_000, Ordering::SeqCst);
    seed_revises(&f, &i, &t, 3).await;
    assert_parked(&f, &p, &t).await;
}

// P4 S4d: SERIALIZED_REVISE_CAP revises in 24 hours park the subject even
// when every revise at the edge is serialized after a new landing.
#[tokio::test]
async fn the_cap_parks_a_subject_whose_revises_were_serialized() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "serialize-cap").await;
    let c = "2222222222222222222222222222222222222222";
    let mut submission = at_the_edge(&f, &i, &p, &t, integration["submission_id"].clone(), c).await;
    for n in 1..=4 {
        let (landing, result) = published_landing(&f, &i, &p, &candidate(0xa0 + n)).await;
        let (status, v) = conflict_revise(&f, &i, &p, &submission, Some(&result)).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["serialized_after"], json!(landing), "{v}");
        if n < 4 {
            assert_eq!(v["data"]["park_reason"], Value::Null, "{v}");
            submission = submit_code(&f, &p, &t, c).await;
        } else {
            assert_eq!(v["data"]["park_reason"], "serialized_cap", "{v}");
        }
    }
    assert_parked(&f, &p, &t).await;
}

/// A subject of an integrator project that the integrator published at T0
/// (candidate `2222…`, landing range `[2222…]`): the project, the task, the
/// published result id and the integrator's caller.
async fn published_subject(f: &Fixture, name: &str) -> (String, Value, String, Caller) {
    let (p, t, integration, i) = integrator_task(f, name).await;
    let result = authorized(f, &i, &p, &integration["submission_id"], T0).await;
    let (status, v) = observe(f, &i, &p, &result, R, "contained").await;
    assert_eq!(v["data"]["disposition"], "published", "{status} {v}");
    (p, t, result, i)
}

/// Posts `POST …/reverts` as `c`.
async fn post_revert(f: &Fixture, c: &Caller, p: &str, body: Value) -> (StatusCode, Value) {
    f.call(c, "POST", &format!("/api/v1/projects/{p}/reverts"), body)
        .await
}

/// Reverts `result` as `c` with `reason` and `evidence`; returns the task.
async fn reverted(
    f: &Fixture,
    c: &Caller,
    p: &str,
    result: &str,
    (reason, evidence): (&str, Value),
) -> Value {
    let body = json!({"result_id":result,"reason":reason,"evidence":evidence});
    let (status, v) = post_revert(f, c, p, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["data"].clone()
}

/// The integrator queue of `p` as `i` sees it.
async fn integrator_queue(f: &Fixture, i: &Caller, p: &str) -> Value {
    let path = format!("/api/v1/projects/{p}/integrator/queue");
    let (status, v) = f.call(i, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["data"].clone()
}

/// A mechanical candidate body computed on `t0` with commit `commit`.
fn candidate_body(t0: &str, commit: &str) -> Value {
    json!({"t0":t0,"candidate_commit":commit,"candidate_tree":"8888888888888888888888888888888888888888","mechanical":true,"candidate_ref":format!("refs/agent-coordinator/candidates/revert-{commit}")})
}

/// Posts the mechanical candidate of revert task `revert` as `c`.
async fn revert_candidate(
    f: &Fixture,
    c: &Caller,
    p: &str,
    revert: &Value,
    body: Value,
) -> (StatusCode, Value) {
    let route = format!("reverts/{}/candidate", revert["id"].as_str().unwrap());
    integrator_post(f, c, p, &route, body).await
}

/// The number of `kind` events recorded for `record`.
async fn events_of(f: &Fixture, kind: &str, record: &Value) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM events WHERE kind=? AND record_id=?")
        .bind(kind)
        .bind(record.as_str().unwrap())
        .fetch_one(&f.state.pool)
        .await
        .unwrap()
}

/// The status and error code of a refused call.
fn refusal(status: StatusCode, v: &Value) -> (StatusCode, Value) {
    (status, v["error"]["code"].clone())
}

// P4 S4e (M6): a human's one-click revert needs no review, is recorded as an
// escaped-defect canary, is listed for the integrator, and its mechanical
// candidate goes straight to integration; the original shows reverted_by.
#[tokio::test]
async fn a_human_revert_needs_no_review_and_counts_as_a_canary() {
    let f = Fixture::new().await;
    let (p, t, result, i) = published_subject(&f, "revert-human").await;
    let revert = reverted(&f, &f.admin, &p, &result, ("human", Value::Null)).await;
    assert_eq!(revert["revert"]["review_required"], false, "{revert}");
    assert_eq!(revert["origin"], "human", "{revert}");
    assert_eq!(revert["admission_class"], "revert", "{revert}");
    assert_eq!(revert["work_status"], "blocked", "{revert}");
    let canaries = events_of(&f, "revert.escaped_defect_canary", &revert["id"]).await;
    assert_eq!(canaries, 1);
    let queue = integrator_queue(&f, &i, &p).await;
    assert_eq!(queue["reverts"][0]["task_id"], revert["id"], "{queue}");
    assert_eq!(queue["reverts"][0]["target"]["r"], R, "{queue}");
    let body = candidate_body(R, &candidate(0xfeed));
    let (status, v) = revert_candidate(&f, &i, &p, &revert, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["phase"], "integration", "{v}");
    assert_eq!(fresh_task(&f, &p, &t).await["reverted_by"], revert["id"]);
}

// P4 S4e (M6): an agent reverts only with a reason other than human and
// non-empty evidence, and its candidate needs a review even though the
// project's review mode is none.
#[tokio::test]
async fn an_agent_revert_needs_evidence_and_review() {
    let f = Fixture::new().await;
    let (p, _, result, i) = published_subject(&f, "revert-agent").await;
    let body = json!({"result_id":result,"reason":"human"});
    let (status, v) = post_revert(&f, &f.b, &p, body).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(
        v["error"]["details"]["gate"], "revert_without_evidence",
        "{v}"
    );
    let body = json!({"result_id":result,"reason":"defect","evidence":""});
    let (status, v) = post_revert(&f, &f.b, &p, body).await;
    let expected = (StatusCode::BAD_REQUEST, json!("revert_evidence_required"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    let evidence = json!({"check":"workspace-tests","first_parent":"pass","tip":"fail"});
    let revert = reverted(&f, &f.b, &p, &result, ("defect", evidence)).await;
    assert_eq!(revert["revert"]["review_required"], true, "{revert}");
    assert_eq!(revert["origin"], "agent", "{revert}");
    assert_eq!(revert["admission_class"], "revert", "{revert}");
    let body = candidate_body(R, &candidate(0xfeed));
    let (status, v) = revert_candidate(&f, &i, &p, &revert, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["phase"], "review", "{v}");
    assert_eq!(
        activity(&v["data"], "agent_review")["status"],
        "queued",
        "{v}"
    );
}

// P4 S4e (M6): one open revert per result; a result with no published
// observation, or of another project, cannot be reverted.
#[tokio::test]
async fn a_second_revert_and_unpublished_or_foreign_results_are_refused() {
    let f = Fixture::new().await;
    let (p, _, result, i) = published_subject(&f, "revert-duplicate").await;
    reverted(&f, &f.admin, &p, &result, ("human", Value::Null)).await;
    let body = json!({"result_id":result,"reason":"human"});
    let (status, v) = post_revert(&f, &f.admin, &p, body.clone()).await;
    let expected = (StatusCode::CONFLICT, json!("revert_exists"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    let (q, _, integration) = integrating_code_task(&f, "revert-unpublished").await;
    let (status, v) = set_integration_owner(&f, &f.admin, &q, "integrator").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = post_revert(&f, &f.admin, &q, body).await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{v}");
    let pinned = pinned_result(&f, &i, &q, &integration["submission_id"], T0).await;
    let body = json!({"result_id":pinned,"reason":"human"});
    let (status, v) = post_revert(&f, &f.admin, &q, body).await;
    let expected = (StatusCode::CONFLICT, json!("result_not_published"));
    assert_eq!(refusal(status, &v), expected, "{v}");
}

// P4 S4e (M6): only the integrator records a revert's candidate; the same
// candidate for the same tip replays, a different one conflicts, and a
// revert with a candidate leaves the queue's reverts.
#[tokio::test]
async fn revert_candidates_are_integrator_only_and_idempotent_per_tip() {
    let f = Fixture::new().await;
    let (p, _, result, i) = published_subject(&f, "revert-candidate").await;
    let revert = reverted(&f, &f.admin, &p, &result, ("human", Value::Null)).await;
    let body = candidate_body(R, &candidate(0xfeed));
    let (status, v) = revert_candidate(&f, &f.a, &p, &revert, body.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    let (_, first) = revert_candidate(&f, &i, &p, &revert, body.clone()).await;
    let (status, again) = revert_candidate(&f, &i, &p, &revert, body).await;
    assert_eq!(status, StatusCode::OK, "{again}");
    let id = &first["data"]["candidate_submission_id"];
    assert!(id.is_string(), "{first}");
    assert_eq!(id, &again["data"]["candidate_submission_id"]);
    let other = candidate_body(R, &candidate(0xbeef));
    let (status, v) = revert_candidate(&f, &i, &p, &revert, other).await;
    let expected = (StatusCode::CONFLICT, json!("revert_candidate_conflict"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    assert_eq!(integrator_queue(&f, &i, &p).await["reverts"], json!([]));
}

// P4 S4f (M6): a mechanical revert's candidate in integration is marked in
// the queue with its revert task id, so the integrator reports a reproduced
// check failure not mechanical; an ordinary subject carries null.
#[tokio::test]
async fn a_mechanical_revert_candidate_is_marked_in_the_queue() {
    let f = Fixture::new().await;
    let (p, _, result, i) = published_subject(&f, "revert-marker").await;
    let revert = reverted(&f, &f.admin, &p, &result, ("human", Value::Null)).await;
    let body = candidate_body(R, &candidate(0xfeed));
    let (status, v) = revert_candidate(&f, &i, &p, &revert, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let queue = integrator_queue(&f, &i, &p).await;
    assert_eq!(
        queue["items"][0]["subject_task_id"], revert["id"],
        "{queue}"
    );
    assert_eq!(queue["items"][0]["revert_task_id"], revert["id"], "{queue}");
    let (q, t, _) = integrating_code_task(&f, "revert-marker-ordinary").await;
    let (status, v) = set_integration_owner(&f, &f.admin, &q, "integrator").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let queue = integrator_queue(&f, &i, &q).await;
    let ordinary = queue["items"][0].as_object().unwrap();
    assert_eq!(ordinary["subject_task_id"], t["id"], "{queue}");
    assert_eq!(
        ordinary.get("revert_task_id"),
        Some(&Value::Null),
        "{queue}"
    );
}

/// Claims, checks out and submits converted revert `t` of the fixture
/// project `revert-not-mechanical` as `f.a`, with one evidence entry per
/// current acceptance criterion; returns the workflow snapshot.
async fn submit_revert_work(f: &Fixture, p: &str, t: &Value) -> Value {
    let t = fresh_task(f, p, t).await;
    let owner = f.claim(&f.a, p, &t, 3).await;
    f.checkout(&f.a, p, &owner, BASE).await;
    let repo = "https://example.test/revert-not-mechanical.git";
    let evidence: Vec<Value> = t["acceptance_criteria"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| json!({"criterion":c,"evidence":"verified in workflow test"}))
        .collect();
    let path = format!(
        "/api/v1/projects/{p}/attempts/{}/submissions",
        owner["id"].as_str().unwrap()
    );
    let (status, v) = f.call(&f.a, "POST", &path, json!({"generation":owner["generation"],"task_revision":t["revision"],"project_policy_revision":3,"workflow_policy_revision":1,"kind":"code","summary":"undone by hand","acceptance_evidence":evidence,"handoff":"","repository":repo,"base_revision":BASE,"candidate_revision":candidate(0xcafe),"candidate_tree":R,"candidate_remote":repo,"candidate_ref":"refs/agent-coordinator/candidates/undo"})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["data"].clone()
}

// P4 S4e (M6): a revert the integrator cannot compute mechanically becomes
// claimable implementation work that needs review, and leaves the queue.
#[tokio::test]
async fn a_revert_that_is_not_mechanical_becomes_reviewed_implementation_work() {
    let f = Fixture::new().await;
    let (p, _, result, i) = published_subject(&f, "revert-not-mechanical").await;
    let revert = reverted(&f, &f.admin, &p, &result, ("human", Value::Null)).await;
    let route = format!("reverts/{}/not-mechanical", revert["id"].as_str().unwrap());
    let body = json!({"t0":R,"reason":"conflict","evidence":"CONFLICT (content): src/lib.rs"});
    let (status, v) = integrator_post(&f, &i, &p, &route, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["revert"]["mode"], "not_mechanical", "{v}");
    assert_eq!(v["data"]["revert"]["review_required"], true, "{v}");
    assert_eq!(fresh_task(&f, &p, &revert).await["eligible_to_claim"], true);
    assert_eq!(integrator_queue(&f, &i, &p).await["reverts"], json!([]));
    let body = candidate_body(R, &candidate(0xfeed));
    let (status, v) = revert_candidate(&f, &i, &p, &revert, body).await;
    let expected = (StatusCode::CONFLICT, json!("revert_not_mechanical"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    let submitted = submit_revert_work(&f, &p, &revert).await;
    assert_eq!(submitted["phase"], "review", "{submitted}");
    assert_eq!(activity(&submitted, "agent_review")["status"], "queued");
}

// P4 S4e (M6, plan-final §2.4): an author_withdraw revise that loses to a
// landed push yields an urgent, reviewed revert of the landed result.
#[tokio::test]
async fn an_author_withdraw_that_loses_to_a_push_yields_an_urgent_revert() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "revert-withdraw").await;
    let submission = &integration["submission_id"];
    let result = authorized(&f, &i, &p, submission, T0).await;
    f.ack(&f.a, &p, 3).await;
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}/workflow/reopen",
        t["id"].as_str().unwrap()
    );
    let body = revise_body(submission, "author_withdraw", Some("wrong approach"));
    let (status, v) = f.call(&f.a, "POST", &path, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["revise_deferred"], true, "{v}");
    let (_, v) = observe(&f, &i, &p, &result, R, "contained").await;
    let revert = json!({"id": v["data"]["revise"]["follow_up_task_id"]});
    let view = fresh_task(&f, &p, &revert).await;
    assert_eq!(view["priority"], 0, "{view}");
    assert_eq!(view["revert"]["reason"], "author_withdraw", "{view}");
    assert_eq!(view["origin"], "service", "{view}");
    assert_eq!(view["admission_class"], "revert", "{view}");
    assert_eq!(view["revert"]["review_required"], true, "{view}");
    assert_eq!(
        view["revert"]["evidence"]["evidence"], "wrong approach",
        "{view}"
    );
    assert_eq!(fresh_task(&f, &p, &t).await["reverted_by"], view["id"]);
}

/// Posts a no-op result (`r == t0`) of `submission` with candidate `c`.
async fn no_op_result(
    f: &Fixture,
    i: &Caller,
    p: &str,
    submission: &Value,
    c: &str,
) -> (StatusCode, Value) {
    let mut body = result_body(submission.as_str().unwrap(), T0, T0);
    (body["c"], body["landing_range"]) = (json!(c), json!([c]));
    integrator_post(f, i, p, "results", body).await
}

/// The candidate commit of the fixture subject `published_subject` lands.
const LANDED: &str = "2222222222222222222222222222222222222222";

// P4 S4e (plan-final §2.4 no-op): the queue lists reverted landing ranges,
// and pinning a no-op result whose candidate a recorded revert undid is
// refused with the shared commits; a no-op of new commits and a result
// that is not a no-op are still pinned.
#[tokio::test]
async fn a_no_op_over_a_reverted_landing_is_refused() {
    let f = Fixture::new().await;
    let (p, _, result, i) = published_subject(&f, "revert-history").await;
    reverted(&f, &f.admin, &p, &result, ("human", Value::Null)).await;
    let (_, submission) = new_subject(&f, &p, LANDED).await;
    let queue = integrator_queue(&f, &i, &p).await;
    let items = queue["items"].as_array().unwrap();
    let item = items
        .iter()
        .find(|v| v["submission_id"] == submission)
        .unwrap();
    assert_eq!(item["reverted"][0]["result_id"], json!(result), "{item}");
    let (status, v) = no_op_result(&f, &i, &p, &submission, LANDED).await;
    let expected = (StatusCode::CONFLICT, json!("candidate_reverted_in_history"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    assert_eq!(v["error"]["details"]["commits"], json!([LANDED]), "{v}");
    result_of(&f, &i, &p, &submission, LANDED).await;
    let fresh = candidate(0x77);
    let (_, submission) = new_subject(&f, &p, &fresh).await;
    let (status, v) = no_op_result(&f, &i, &p, &submission, &fresh).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let noop = v["data"]["id"].as_str().unwrap();
    let (status, v) = observe(&f, &i, &p, noop, R, "contained").await;
    assert_eq!(
        v["data"]["disposition"], "already_contained",
        "{status} {v}"
    );
}

// P4 S4e: reverted history is scoped to the repository and target branch
// the reverted result landed on.
#[tokio::test]
async fn reverted_history_is_scoped_to_its_target_branch() {
    let f = Fixture::new().await;
    let (p, _, result, i) = published_subject(&f, "revert-history-scope").await;
    reverted(&f, &f.admin, &p, &result, ("human", Value::Null)).await;
    sqlx::query("UPDATE submissions SET target_branch='release' WHERE id=(SELECT submission_id FROM integrator_results WHERE id=?)")
        .bind(&result).execute(&f.state.pool).await.unwrap();
    let (_, submission) = new_subject(&f, &p, LANDED).await;
    let queue = integrator_queue(&f, &i, &p).await;
    let items = queue["items"].as_array().unwrap();
    let item = items
        .iter()
        .find(|v| v["submission_id"] == submission)
        .unwrap();
    assert_eq!(item["reverted"], json!([]), "{item}");
    let (status, v) = no_op_result(&f, &i, &p, &submission, LANDED).await;
    assert_eq!(status, StatusCode::OK, "{v}");
}

// P4 S4e: the integrator sends a candidate reverted in history back to its
// author with the reverted_in_history revise, which needs evidence and is
// refused for a candidate that no revert touched.
#[tokio::test]
async fn a_candidate_reverted_in_history_is_revised_back_to_its_author() {
    let f = Fixture::new().await;
    let (p, _, result, i) = published_subject(&f, "revert-history-revise").await;
    reverted(&f, &f.admin, &p, &result, ("human", Value::Null)).await;
    let (t, submission) = new_subject(&f, &p, LANDED).await;
    let body =
        json!({"submission_id":submission,"reason_code":"reverted_in_history","evidence":""});
    let (status, v) = integrator_post(&f, &i, &p, "revise", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
    let fresh = candidate(0x99);
    let (_, other) = new_subject(&f, &p, &fresh).await;
    let body = json!({"submission_id":other,"reason_code":"reverted_in_history","evidence":fresh});
    let (status, v) = integrator_post(&f, &i, &p, "revise", body).await;
    let expected = (StatusCode::CONFLICT, json!("not_reverted_in_history"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    let body =
        json!({"submission_id":submission,"reason_code":"reverted_in_history","evidence":LANDED});
    let (status, v) = integrator_post(&f, &i, &p, "revise", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["serialized_after"], Value::Null, "{v}");
    assert_eq!(subject_state(&f, &t).await.0, "revision_needed");
}

/// Approves the queued agent review of snapshot `v` as `f.c`.
async fn approve_review(f: &Fixture, p: &str, v: &Value) {
    let review = activity(v, "agent_review").clone();
    let (status, claimed) = f.claim_activity(&f.c, p, &review, 3, 1).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let path = activity_path(p, &review, "review");
    let (status, v) = f.call(&f.c, "POST", &path, json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"approved","summary":"the evidence shows the defect","findings":[]})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
}

/// Pins, checks, authorizes and observes as published the revert's
/// candidate submission (commit `commit`).
async fn publish_revert(f: &Fixture, i: &Caller, p: &str, submission: &Value, commit: &str) {
    let mut body = result_body(submission.as_str().unwrap(), T0, R);
    (body["c"], body["landing_range"]) = (json!(commit), json!([commit]));
    let (status, v) = integrator_post(f, i, p, "results", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let result = v["data"]["id"].as_str().unwrap().to_owned();
    receipt(f, i, p, &result, 901, "success").await;
    let (status, v) = authority(f, i, p, &result).await;
    assert_eq!(v["data"]["granted"], true, "{status} {v}");
    let (status, v) = observe(f, i, p, &result, R, "contained").await;
    assert_eq!(v["data"]["disposition"], "published", "{status} {v}");
}

// P4 S4e (M6): a published defect revert proposes a planned re-land task
// seeded with the original and the revert evidence; the original stays done
// and names its revert.
#[tokio::test]
async fn a_published_defect_revert_proposes_a_reland() {
    let f = Fixture::new().await;
    let (p, t, result, i) = published_subject(&f, "revert-reland").await;
    let evidence = json!("workspace-tests fails on the tip and passes on the first parent");
    let revert = reverted(&f, &f.b, &p, &result, ("defect", evidence)).await;
    let commit = candidate(0xfeed);
    let body = candidate_body(R, &commit);
    let (status, v) = revert_candidate(&f, &i, &p, &revert, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    approve_review(&f, &p, &v["data"]).await;
    let submission = &v["data"]["candidate_submission_id"];
    publish_revert(&f, &i, &p, submission, &commit).await;
    let view = fresh_task(&f, &p, &revert).await;
    assert_eq!(view["lifecycle"], "done", "{view}");
    let reland = json!({"id": view["revert"]["reland_task_id"]});
    let reland = fresh_task(&f, &p, &reland).await;
    assert_eq!(reland["lifecycle"], "planned", "{reland}");
    assert_eq!(reland["origin"], "service", "{reland}");
    assert_eq!(reland["admission_class"], Value::Null, "{reland}");
    let criteria = reland["acceptance_criteria"].as_array().unwrap();
    let last = criteria.last().unwrap().as_str().unwrap();
    assert!(last.contains("passes on the first parent"), "{reland}");
    let original = fresh_task(&f, &p, &t).await;
    assert_eq!(original["lifecycle"], "done", "{original}");
    assert_eq!(original["reverted_by"], revert["id"], "{original}");
}

/// Claims the queued agent review of snapshot `v` as `c`.
async fn claim_revert_review(f: &Fixture, c: &Caller, p: &str, v: &Value) -> (StatusCode, Value) {
    let review = activity(v, "agent_review").clone();
    f.claim_activity(c, p, &review, 3, 1).await
}

/// The author's `author_withdraw` that lost to the push of the fixture
/// subject: the project, the automatic revert id and the integrator.
async fn withdrawn_landing(f: &Fixture, name: &str) -> (String, Value, Caller) {
    let (p, t, integration, i) = integrator_task(f, name).await;
    let submission = &integration["submission_id"];
    let result = authorized(f, &i, &p, submission, T0).await;
    f.ack(&f.a, &p, 3).await;
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}/workflow/reopen",
        t["id"].as_str().unwrap()
    );
    let body = revise_body(submission, "author_withdraw", Some("wrong approach"));
    let (status, v) = f.call(&f.a, "POST", &path, body).await;
    assert_eq!(v["data"]["revise_deferred"], true, "{status} {v}");
    let (_, v) = observe(f, &i, &p, &result, R, "contained").await;
    (
        p,
        json!({"id": v["data"]["revise"]["follow_up_task_id"]}),
        i,
    )
}

// P4 S4e (red team B1): the agent that decided a revert, the reverted
// task's author, and the author whose withdraw lost to the push are
// contributors and cannot review it.
#[tokio::test]
async fn a_revert_creator_cannot_review_it() {
    let f = Fixture::new().await;
    let (p, _, result, i) = published_subject(&f, "revert-creator").await;
    let revert = reverted(&f, &f.b, &p, &result, ("defect", json!("tip fails"))).await;
    let body = candidate_body(R, &candidate(0xfeed));
    let (_, v) = revert_candidate(&f, &i, &p, &revert, body).await;
    let (status, claimed) = claim_revert_review(&f, &f.b, &p, &v["data"]).await;
    let expected = (StatusCode::CONFLICT, json!("reviewer_not_independent"));
    assert_eq!(refusal(status, &claimed), expected, "{claimed}");
    let (status, claimed) = claim_revert_review(&f, &f.a, &p, &v["data"]).await;
    assert_eq!(refusal(status, &claimed), expected, "{claimed}");

    let f = Fixture::new().await;
    let (p, revert, i) = withdrawn_landing(&f, "revert-requester").await;
    let body = candidate_body(R, &candidate(0xfeed));
    let (_, v) = revert_candidate(&f, &i, &p, &revert, body).await;
    let (status, claimed) = claim_revert_review(&f, &f.a, &p, &v["data"]).await;
    assert_eq!(refusal(status, &claimed), expected, "{claimed}");
}

// P4 S4e (red team B2): a deferred author_withdraw whose no-op result is
// observed contained completes as already_contained with an ordinary
// follow-up; nothing new landed, so nothing is reverted.
#[tokio::test]
async fn a_withdraw_before_a_no_op_keeps_an_ordinary_follow_up() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "revert-withdraw-noop").await;
    let submission = &integration["submission_id"];
    let (status, v) = integrator_post(
        &f,
        &i,
        &p,
        "results",
        result_body(submission.as_str().unwrap(), R, R),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let result = v["data"]["id"].as_str().unwrap().to_owned();
    receipt(&f, &i, &p, &result, 900, "success").await;
    let (status, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(v["data"]["granted"], true, "{status} {v}");
    f.ack(&f.a, &p, 3).await;
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}/workflow/reopen",
        t["id"].as_str().unwrap()
    );
    let body = revise_body(submission, "author_withdraw", Some("wrong approach"));
    let (_, v) = f.call(&f.a, "POST", &path, body).await;
    assert_eq!(v["data"]["revise_deferred"], true, "{v}");
    let (status, v) = observe(&f, &i, &p, &result, R, "contained").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["disposition"], "already_contained", "{v}");
    let follow_up = json!({"id": v["data"]["revise"]["follow_up_task_id"]});
    let view = fresh_task(&f, &p, &follow_up).await;
    assert_eq!(view["revert"], Value::Null, "{view}");
    assert_eq!(view["origin"], "service", "{view}");
    assert_eq!(view["admission_class"], "fix_target", "{view}");
    assert_eq!(view["lifecycle"], "open", "{view}");
}

// P4 S4e (red team S2, A2): the reviewer sees the integrator's attestation;
// a review that requests changes rejects the decision to revert, which
// cancels the revert, clears reverted_by and leaves the queue.
#[tokio::test]
async fn a_rejected_revert_review_cancels_the_revert() {
    let f = Fixture::new().await;
    let (p, t, result, i) = published_subject(&f, "revert-rejected").await;
    let revert = reverted(&f, &f.b, &p, &result, ("defect", json!("tip fails"))).await;
    let commit = candidate(0xfeed);
    let (_, v) = revert_candidate(&f, &i, &p, &revert, candidate_body(R, &commit)).await;
    let view = fresh_task(&f, &p, &revert).await;
    assert_eq!(
        view["revert"]["candidates"][0]["candidate_commit"],
        json!(commit),
        "{view}"
    );
    assert_eq!(
        view["revert"]["candidates"][0]["attestation"], "mechanical",
        "{view}"
    );
    let review = activity(&v["data"], "agent_review").clone();
    let (status, claimed) = claim_revert_review(&f, &f.c, &p, &v["data"]).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let path = activity_path(&p, &review, "review");
    let (status, decided) = f.call(&f.c, "POST", &path, json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"changes_requested","summary":"the evidence does not show a defect","findings":[]})).await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    let view = fresh_task(&f, &p, &revert).await;
    assert_eq!(view["lifecycle"], "canceled", "{view}");
    assert_eq!(
        view["revert"]["rejection"]["summary"],
        "the evidence does not show a defect"
    );
    assert_eq!(fresh_task(&f, &p, &t).await["reverted_by"], Value::Null);
    assert_eq!(integrator_queue(&f, &i, &p).await["reverts"], json!([]));
    let (status, v) = revert_candidate(&f, &i, &p, &revert, candidate_body(R, &commit)).await;
    let expected = (StatusCode::CONFLICT, json!("revert_not_open"));
    assert_eq!(refusal(status, &v), expected, "{v}");
}

// P4 S4e (red team A1): nobody claims or unblocks a mechanical revert, and
// a revise of its candidate blocks it again for the integrator.
#[tokio::test]
async fn a_mechanical_revert_cannot_be_claimed_or_unblocked() {
    let f = Fixture::new().await;
    let (p, _, result, i) = published_subject(&f, "revert-mechanical").await;
    let revert = reverted(&f, &f.admin, &p, &result, ("human", Value::Null)).await;
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}/unblock",
        revert["id"].as_str().unwrap()
    );
    let body = json!({"expected_revision":revert["revision"],"reason":"claim it by hand"});
    let (status, v) = f.call(&f.b, "POST", &path, body).await;
    let expected = (StatusCode::CONFLICT, json!("revert_awaits_integrator"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    f.ack(&f.b, &p, 3).await;
    let claim = json!({"task_id":revert["id"],"expected_task_revision":revert["revision"],"mode":"work","policy_revision":3,"instruction_version":coordinator_core::INSTRUCTION_VERSION});
    let (status, v) = f
        .call(&f.b, "POST", &format!("/api/v1/projects/{p}/claims"), claim)
        .await;
    assert_eq!(refusal(status, &v), expected, "{v}");
    let (_, v) = revert_candidate(&f, &i, &p, &revert, candidate_body(R, &candidate(0xfeed))).await;
    let submission = &v["data"]["candidate_submission_id"];
    let (status, v) = conflict_revise(&f, &i, &p, submission, None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(fresh_task(&f, &p, &revert).await["work_status"], "blocked");
    assert_eq!(
        integrator_queue(&f, &i, &p).await["reverts"][0]["id"],
        revert["id"]
    );
}

// P4 S4e (red-team probe D): a deferred author_withdraw on a no-op result
// (r == t0) that holds push authority is observed contained at T0 as
// already_contained.
#[tokio::test]
async fn a_deferred_withdraw_on_a_no_op_result_is_observed_as_already_contained() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "revert-probe-noop-withdraw").await;
    let submission = &integration["submission_id"];
    let body = result_body(submission.as_str().unwrap(), T0, T0);
    let (status, v) = integrator_post(&f, &i, &p, "results", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let noop = v["data"]["id"].as_str().unwrap().to_owned();
    let body = json!({"result_id":noop,"check_name":CHECK,"run_id":960,"run_attempt":1,"head_sha":T0,"app_id":15368,"workflow_path":".github/workflows/checks.yml","workflow_blob":BLOB,"conclusion":"success"});
    let (status, v) = integrator_post(&f, &i, &p, "receipts", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = authority(&f, &i, &p, &noop).await;
    assert_eq!(v["data"]["granted"], true, "{status} {v}");
    f.ack(&f.a, &p, 3).await;
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}/workflow/reopen",
        t["id"].as_str().unwrap()
    );
    let body = revise_body(submission, "author_withdraw", Some("wrong"));
    let (status, v) = f.call(&f.a, "POST", &path, body).await;
    assert_eq!(v["data"]["revise_deferred"], true, "{status} {v}");
    let (status, v) = observe(&f, &i, &p, &noop, T0, "contained").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["disposition"], "already_contained", "{v}");
}

/// The reopen path of task `t` in `p`.
fn reopen_path(p: &str, t: &Value) -> String {
    format!(
        "/api/v1/projects/{p}/tasks/{}/workflow/reopen",
        t["id"].as_str().unwrap()
    )
}

/// An integrating subject whose result R1 holds push authority at T0, with
/// an agent revise deferred on it and then a human reopen of its
/// submission: the project, the task, R1 and the integrator.
async fn reopened_under_authority(f: &Fixture, name: &str) -> (String, Value, String, Caller) {
    let (p, t, integration, i) = integrator_task(f, name).await;
    let submission = &integration["submission_id"];
    let result = authorized(f, &i, &p, submission, T0).await;
    f.ack(&f.a, &p, 3).await;
    let body = revise_body(submission, "author_withdraw", None);
    let (status, v) = f.call(&f.a, "POST", &reopen_path(&p, &t), body).await;
    assert_eq!(v["data"]["revise_deferred"], true, "{status} {v}");
    let body = json!({"submission_id":submission,"reason":"a human takes it back"});
    let (status, v) = f.call(&f.admin, "POST", &reopen_path(&p, &t), body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    (p, t, result, i)
}

/// `resolved_at` and `resolution` of the revise request deferred on the
/// submission of `result`.
async fn revise_request(f: &Fixture, result: &str) -> (Option<i64>, Option<String>) {
    sqlx::query_as(
        "SELECT resolved_at,resolution FROM integrator_revise_requests WHERE result_id=?",
    )
    .bind(result)
    .fetch_one(&f.state.pool)
    .await
    .unwrap()
}

// P4 S5 review: a revise deferred on a submission a human reopen then
// superseded is moot. Observing its result neither applies it to the
// author's newer submission nor leaves it pending, whether or not R landed.
#[tokio::test]
async fn s5_review_a_revise_on_a_reopened_submission_is_moot() {
    let f = Fixture::new().await;
    let (p, t, r1, i) = reopened_under_authority(&f, "s5-moot-not-published").await;
    submit_code(&f, &p, &t, &candidate(0x51)).await;
    assert_eq!(subject_state(&f, &t).await.0, "integration");
    let (status, v) = observe(&f, &i, &p, &r1, T0, "equal_t0").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["revise"]["resolution"], "moot", "{v}");
    assert_eq!(subject_state(&f, &t).await.0, "integration");
    let (resolved, resolution) = revise_request(&f, &r1).await;
    assert!(resolved.is_some() && resolution.is_none());

    let f = Fixture::new().await;
    let (p, _, r1, i) = reopened_under_authority(&f, "s5-moot-published").await;
    let (_, v) = observe(&f, &i, &p, &r1, R, "contained").await;
    assert_eq!(v["data"]["disposition"], "published_after_reopen", "{v}");
    assert_eq!(v["data"]["revise"]["resolution"], "moot", "{v}");
    assert!(revise_request(&f, &r1).await.0.is_some());
}

// P4 S5 review: push authority waits for a privilege_gate report on the
// result to be resolved allow; an open or denied gate refuses it.
#[tokio::test]
async fn s5_review_push_authority_waits_for_the_privilege_gate() {
    for (name, decision) in [("s5-gate-allow", "allow"), ("s5-gate-deny", "deny")] {
        let f = Fixture::new().await;
        let (p, _, integration, i) = integrator_task(&f, name).await;
        let result = pinned_result(&f, &i, &p, &integration["submission_id"], T0).await;
        receipt(&f, &i, &p, &result, 900, "success").await;
        let (_, gate) = report(&f, &i, &p, "privilege_gate", name, Some(&result), json!({})).await;
        let (status, v) = authority(&f, &i, &p, &result).await;
        let expected = (StatusCode::CONFLICT, json!("privilege_gate_unresolved"));
        assert_eq!(refusal(status, &v), expected, "{v}");
        assert_eq!(v["error"]["details"]["report_id"], gate["data"]["id"]);
        let body = json!({"note":"checked","decision":decision});
        let (status, v) = resolve(&f, &f.admin, &p, &gate["data"]["id"], body).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let (status, v) = authority(&f, &i, &p, &result).await;
        if decision == "allow" {
            assert_eq!(v["data"]["granted"], true, "{status} {v}");
        } else {
            let expected = (StatusCode::CONFLICT, json!("privilege_gate_denied"));
            assert_eq!(refusal(status, &v), expected, "{v}");
        }
    }
}

/// The path of lifecycle `action` of revert task `revert`.
fn revert_action_path(p: &str, revert: &Value, action: &str) -> String {
    let task = format!(
        "/api/v1/projects/{p}/tasks/{}",
        revert["id"].as_str().unwrap()
    );
    match action {
        "delete" => task,
        _ => format!("{task}/{action}"),
    }
}

/// Applies lifecycle `action` to revert task `revert` as `c` at the task's
/// current revision.
async fn revert_action(
    f: &Fixture,
    c: &Caller,
    (p, revert): (&str, &Value),
    action: &str,
) -> (StatusCode, Value) {
    let revision = fresh_task(f, p, revert).await["revision"].clone();
    let body = json!({"expected_revision":revision,"reason":"not needed"});
    let method = if action == "delete" { "DELETE" } else { "POST" };
    f.call(c, method, &revert_action_path(p, revert, action), body)
        .await
}

// An agent cancels a revert it may tidy (agent origin) without any delegation:
// the `revert_cancel` gate is gone, the revert leaves the integrator's queue
// and the original's `reverted_by`, and the integrator's candidate or
// not-mechanical report is refused as not open.
#[tokio::test]
async fn an_agent_cancels_a_revert_and_the_integrator_drops_it() {
    let f = Fixture::new().await;
    let (p, t, result, i) = published_subject(&f, "revert-agent-cancel").await;
    let revert = reverted(&f, &f.b, &p, &result, ("defect", json!("tip fails"))).await;
    assert_eq!(revert["origin"], "agent", "{revert}");
    assert_eq!(fresh_task(&f, &p, &t).await["reverted_by"], revert["id"]);
    let (status, v) = revert_action(&f, &f.c, (&p, &revert), "cancel").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["lifecycle"], "canceled", "{v}");
    let deleted = v["data"]["deleted"].clone();
    assert_eq!(fresh_task(&f, &p, &t).await["reverted_by"], Value::Null);
    assert_eq!(integrator_queue(&f, &i, &p).await["reverts"], json!([]));
    let body = candidate_body(R, &candidate(0xfeed));
    let (status, v) = revert_candidate(&f, &i, &p, &revert, body).await;
    let expected = (StatusCode::CONFLICT, json!("revert_not_open"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    let route = format!("reverts/{}/not-mechanical", revert["id"].as_str().unwrap());
    let body = json!({"t0":R,"reason":"conflict","evidence":"CONFLICT"});
    let (status, v) = integrator_post(&f, &i, &p, &route, body).await;
    assert_eq!(refusal(status, &v), expected, "{v}");
    // A canceled revert is no longer open: the result can be reverted again.
    // The canceled one was deleted by the cancel, since it never had a candidate.
    assert_eq!(deleted, true);
    let again = reverted(&f, &f.b, &p, &result, ("defect", json!("tip fails"))).await;
    assert_eq!(fresh_task(&f, &p, &t).await["reverted_by"], again["id"]);
    assert_eq!(
        integrator_queue(&f, &i, &p).await["reverts"][0]["task_id"],
        again["id"]
    );
}

// An agent archives a revert: it leaves the queue and takes no candidate, a
// new revert of the result may be made, and restoring the archived one is
// refused while that new one is open. Restored alone, it returns to the queue.
#[tokio::test]
async fn an_agent_archives_a_revert_and_it_is_not_published() {
    let f = Fixture::new().await;
    let (p, t, result, i) = published_subject(&f, "revert-agent-archive").await;
    let revert = reverted(&f, &f.b, &p, &result, ("defect", json!("tip fails"))).await;
    let (status, v) = revert_action(&f, &f.c, (&p, &revert), "archive").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["archived"], true, "{v}");
    assert_eq!(fresh_task(&f, &p, &t).await["reverted_by"], Value::Null);
    assert_eq!(integrator_queue(&f, &i, &p).await["reverts"], json!([]));
    let body = candidate_body(R, &candidate(0xfeed));
    let (status, v) = revert_candidate(&f, &i, &p, &revert, body).await;
    let expected = (StatusCode::CONFLICT, json!("revert_not_open"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    let (status, v) = revert_action(&f, &f.c, (&p, &revert), "cancel").await;
    let expected = (StatusCode::CONFLICT, json!("task_archived"));
    assert_eq!(refusal(status, &v), expected, "{v}");

    let again = reverted(&f, &f.b, &p, &result, ("defect", json!("tip fails"))).await;
    let (status, v) = revert_action(&f, &f.a, (&p, &revert), "restore").await;
    let expected = (StatusCode::CONFLICT, json!("revert_exists"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    assert_eq!(v["error"]["details"]["revert_task_id"], again["id"], "{v}");
    let (status, v) = revert_action(&f, &f.c, (&p, &again), "cancel").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = revert_action(&f, &f.a, (&p, &revert), "restore").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(fresh_task(&f, &p, &t).await["reverted_by"], revert["id"]);
    let queue = integrator_queue(&f, &i, &p).await;
    assert_eq!(queue["reverts"][0]["task_id"], revert["id"], "{queue}");
}

// A revert whose candidate was sent back is open again for a new candidate;
// an agent canceling it (the project delegates canceling, and this revert is
// human-origin) then ends all further work: nothing is queued and a retried
// candidate for the same tip is refused.
#[tokio::test]
async fn a_canceled_sent_back_revert_takes_no_retried_candidate() {
    let f = Fixture::new().await;
    let (p, t, result, i) = published_subject(&f, "revert-agent-cancel-retry").await;
    let revert = reverted(&f, &f.admin, &p, &result, ("human", Value::Null)).await;
    let body = candidate_body(R, &candidate(0xfeed));
    let (status, v) = revert_candidate(&f, &i, &p, &revert, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let first = v["data"]["candidate_submission_id"].clone();
    // Under review the revert cannot be archived; only cancel closes queued work.
    let (status, v) = revert_action(&f, &f.admin, (&p, &revert), "archive").await;
    let expected = (StatusCode::CONFLICT, json!("task_workflow_protected"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    let (status, v) = conflict_revise(&f, &i, &p, &first, None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(
        integrator_queue(&f, &i, &p).await["reverts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let (status, v) = revert_action(&f, &f.c, (&p, &revert), "cancel").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(integrator_queue(&f, &i, &p).await["reverts"], json!([]));
    assert_eq!(fresh_task(&f, &p, &t).await["reverted_by"], Value::Null);
    let (status, v) = revert_candidate(&f, &i, &p, &revert, body).await;
    let expected = (StatusCode::CONFLICT, json!("revert_not_open"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    assert_eq!(integrator_queue(&f, &i, &p).await["reverts"], json!([]));
}

// Every other lifecycle guard still applies to a revert, and a human-origin
// revert keeps the origin rule (no `revert_cancel` gate any more): an agent
// cannot archive, restore or delete it, but may cancel it where the project
// delegates canceling.
#[tokio::test]
async fn the_other_lifecycle_guards_still_apply_to_reverts() {
    let f = Fixture::new().await;
    let (p, _, result, _) = published_subject(&f, "revert-guards").await;
    let human = reverted(&f, &f.admin, &p, &result, ("human", Value::Null)).await;
    assert_eq!(human["origin"], "human", "{human}");
    let definition = fresh_task(&f, &p, &human).await;
    let edit = json!({"expected_revision":definition["revision"],"title":definition["title"],"description":definition["description"],"acceptance_criteria":definition["acceptance_criteria"],"priority":definition["priority"],"depends_on":[],"planned":false,"kind":"general"});
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}",
        human["id"].as_str().unwrap()
    );
    let (status, refused) = f.call(&f.admin, "PATCH", &path, edit).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "task_kind_fixed");
    assert_eq!(fresh_task(&f, &p, &human).await["kind"], "code");

    for (action, gate) in [
        ("archive", "task_archive"),
        ("restore", "task_restore"),
        ("delete", "task_delete"),
    ] {
        let (status, v) = revert_action(&f, &f.c, (&p, &human), action).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{action}: {v}");
        assert_eq!(v["error"]["details"]["gate"], gate, "{action}: {v}");
        assert_eq!(
            v["error"]["details"]["required_actor"], "human",
            "{action}: {v}"
        );
    }
    let (status, v) = revert_action(&f, &f.c, (&p, &human), "cancel").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["lifecycle"], "canceled", "{v}");

    // An agent revert: a stale revision, restoring a task that is not
    // archived and archiving twice are refused as for any task.
    let revert = reverted(&f, &f.b, &p, &result, ("defect", json!("tip fails"))).await;
    let stale = json!({"expected_revision":99,"reason":"not needed"});
    let path = revert_action_path(&p, &revert, "cancel");
    let (status, v) = f.call(&f.c, "POST", &path, stale).await;
    let expected = (StatusCode::CONFLICT, json!("task_revision_changed"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    let (status, v) = revert_action(&f, &f.a, (&p, &revert), "restore").await;
    let expected = (StatusCode::CONFLICT, json!("task_lifecycle_invalid"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    let (status, v) = revert_action(&f, &f.c, (&p, &revert), "archive").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = revert_action(&f, &f.c, (&p, &revert), "archive").await;
    let expected = (StatusCode::CONFLICT, json!("task_archived"));
    assert_eq!(refusal(status, &v), expected, "{v}");
}

/// Asserts `c` is refused canceling and archiving `revert` with
/// `revert_author_conflict`.
async fn assert_revert_exit_conflict(f: &Fixture, c: &Caller, p: &str, revert: &Value) {
    for action in ["cancel", "archive"] {
        let (status, v) = revert_action(f, c, (p, revert), action).await;
        let expected = (StatusCode::CONFLICT, json!("revert_author_conflict"));
        assert_eq!(refusal(status, &v), expected, "{action}: {v}");
    }
}

/// A published subject written by `f.a`, reverted by `f.b`, in a project that
/// allows subagent identities. Returns the project, the result and the revert.
async fn author_reverted_subject(f: &Fixture, name: &str) -> (String, String, Value) {
    let (p, _, result, _) = published_subject(f, name).await;
    sqlx::query("UPDATE projects SET allow_subagent_reviews=1 WHERE id=?")
        .bind(&p)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let revert = reverted(f, &f.b, &p, &result, ("defect", json!("tip fails"))).await;
    (p, result, revert)
}

/// A session of `parent`'s principal on a launch of its own.
async fn elsewhere_session(f: &Fixture, parent: &Caller) -> Caller {
    let elsewhere = Caller {
        session: Uuid::new_v4().to_string(),
        proof: secret(),
        ..parent.clone()
    };
    let body = json!({"session_id":elsewhere.session,"workstation_id":"elsewhere","harness":"other-launch","capabilities":[]});
    let (status, v) = register_session(f, &elsewhere, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    elsewhere
}

// An agent that wrote the reverted change is refused canceling or archiving
// the revert with `revert_author_conflict`, also from a new session of the same
// identity or a subagent of its launch; a human, and an agent that did not
// contribute, still succeed.
#[tokio::test]
async fn the_author_of_a_reverted_change_cannot_cancel_or_archive_its_revert() {
    let f = Fixture::new().await;
    let (p, _, revert) = author_reverted_subject(&f, "revert-author").await;
    assert_revert_exit_conflict(&f, &f.a, &p, &revert).await;
    let new_session = elsewhere_session(&f, &f.a).await;
    assert_revert_exit_conflict(&f, &new_session, &p, &revert).await;
    let (child, _) = register_child(&f, &f.a, &p, "author-helper").await;
    assert_revert_exit_conflict(&f, &child, &p, &revert).await;
    let (status, v) = revert_action(&f, &f.admin, (&p, &revert), "archive").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = revert_action(&f, &f.admin, (&p, &revert), "restore").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = revert_action(&f, &f.c, (&p, &revert), "cancel").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["lifecycle"], "canceled", "{v}");
}

// Restoring an archived revert stays open to the author, and canceling one
// deletes it: neither suppresses the revert.
#[tokio::test]
async fn the_author_may_still_restore_a_revert_another_retired() {
    let f = Fixture::new().await;
    let (p, result, revert) = author_reverted_subject(&f, "revert-author-restore").await;
    let (status, v) = revert_action(&f, &f.c, (&p, &revert), "archive").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = revert_action(&f, &f.a, (&p, &revert), "restore").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = revert_action(&f, &f.c, (&p, &revert), "cancel").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["deleted"], true, "{v}");
    reverted(&f, &f.b, &p, &result, ("defect", json!("tip fails"))).await;
}

// A contributor to another task the landing range carries is refused too: by
// the result's recorded contributor tasks, and by a submission sharing a
// commit with the range. An agent of a distinct launch (same principal as the
// contributor, shared-credential subagent) succeeds; one of the contributor's
// launch is refused (`distinct_launch`).
#[tokio::test]
async fn a_landing_range_co_contributor_cannot_cancel_or_archive_the_revert() {
    let f = Fixture::new().await;
    let (p, result, revert) = author_reverted_subject(&f, "revert-co-contributor").await;
    let stacked = f.task(&p, "general", "Stacked under the subject").await;
    f.claim(&f.c, &p, &stacked, 3).await;
    sqlx::query("UPDATE integrator_results SET contributor_tasks_json=json_array(?) WHERE id=?")
        .bind(stacked["id"].as_str().unwrap())
        .bind(&result)
        .execute(&f.state.pool)
        .await
        .unwrap();
    assert_revert_exit_conflict(&f, &f.c, &p, &revert).await;
    let (sibling, _) = register_child(&f, &f.c, &p, "co-contributor-helper").await;
    assert_revert_exit_conflict(&f, &sibling, &p, &revert).await;
    let elsewhere = elsewhere_session(&f, &f.c).await;
    let (independent, _) = register_child(&f, &elsewhere, &p, "independent-launch").await;
    let (status, v) = revert_action(&f, &independent, (&p, &revert), "archive").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = revert_action(&f, &f.admin, (&p, &revert), "restore").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = revert_action(&f, &independent, (&p, &revert), "cancel").await;
    assert_eq!(status, StatusCode::OK, "{v}");
}

// A submission of another task whose candidate is a commit of the reverted
// landing range makes that task's contributors conflicted as well.
#[tokio::test]
async fn a_contributor_to_a_submission_in_the_landing_range_is_conflicted() {
    let f = Fixture::new().await;
    let (p, _, revert) = author_reverted_subject(&f, "revert-range-submission").await;
    let other = f.task(&p, "code", "Shares the landed commit").await;
    let attempt = f.claim(&f.c, &p, &other, 3).await;
    f.checkout(&f.c, &p, &attempt, BASE).await;
    let repo = "https://example.test/revert-range-submission.git";
    f.submit(
        &f.c,
        &p,
        &other,
        &attempt,
        "code",
        3,
        Some(repo),
        Some(BASE),
        Some(LANDED),
        Some("4444444444444444444444444444444444444444"),
    )
    .await;
    assert_revert_exit_conflict(&f, &f.c, &p, &revert).await;
    let (status, v) = revert_action(&f, &f.b, (&p, &revert), "cancel").await;
    assert_eq!(status, StatusCode::OK, "{v}");
}

// P4 S5 review: once a revise sends a mechanical revert's candidate back
// while the tip is unchanged, the integrator's identical candidate for that
// tip is recorded as a new submission; a different one still conflicts.
#[tokio::test]
async fn s5_review_a_sent_back_revert_candidate_is_recorded_again() {
    let f = Fixture::new().await;
    let (p, _, result, i) = published_subject(&f, "s5-revert-resend").await;
    let revert = reverted(&f, &f.admin, &p, &result, ("human", Value::Null)).await;
    let body = candidate_body(R, &candidate(0xfeed));
    let (_, v) = revert_candidate(&f, &i, &p, &revert, body.clone()).await;
    let first = v["data"]["candidate_submission_id"].clone();
    let (status, v) = conflict_revise(&f, &i, &p, &first, None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let other = candidate_body(R, &candidate(0xbeef));
    let (status, v) = revert_candidate(&f, &i, &p, &revert, other).await;
    let expected = (StatusCode::CONFLICT, json!("revert_candidate_conflict"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    let (status, v) = revert_candidate(&f, &i, &p, &revert, body.clone()).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let second = v["data"]["candidate_submission_id"].clone();
    assert!(second.is_string() && second != first, "{v}");
    assert_eq!(v["data"]["phase"], "integration", "{v}");
    let (_, again) = revert_candidate(&f, &i, &p, &revert, body).await;
    assert_eq!(again["data"]["candidate_submission_id"], second, "{again}");
}

// P4 S5 review: an observation of a result other than the one holding push
// authority is refused and leaves that authority outstanding, and R is
// observed published only while its result holds authority.
#[tokio::test]
async fn s5_review_observations_bind_to_the_result_holding_authority() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "s5-observe-bound").await;
    let submission = &integration["submission_id"];
    let other_tip = "8888888888888888888888888888888888888888";
    let other = pinned_result(&f, &i, &p, submission, other_tip).await;
    let held = authorized(&f, &i, &p, submission, T0).await;
    let (status, v) = observe(&f, &i, &p, &other, other_tip, "equal_t0").await;
    let expected = (StatusCode::CONFLICT, json!("observation_required"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    assert_eq!(held_holds(&f, &p).await, 1);
    let (status, v) = observe(&f, &i, &p, &held, T0, "equal_t0").await;
    assert_eq!(v["data"]["disposition"], "not_published", "{status} {v}");
    let (status, v) = observe(&f, &i, &p, &held, R, "contained").await;
    let expected = (StatusCode::CONFLICT, json!("authority_not_issued"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    assert_eq!(subject_state(&f, &t).await.0, "integration");
}

// P4 S5 review: a review that rejects a mechanical revert cancels it as a
// new task revision, recorded in the task's revision history.
#[tokio::test]
async fn s5_review_a_rejected_revert_is_a_new_task_revision() {
    let f = Fixture::new().await;
    let (p, _, result, i) = published_subject(&f, "s5-revert-revision").await;
    let revert = reverted(&f, &f.b, &p, &result, ("defect", json!("tip fails"))).await;
    let body = candidate_body(R, &candidate(0xfeed));
    let (_, v) = revert_candidate(&f, &i, &p, &revert, body).await;
    let before = fresh_task(&f, &p, &revert).await["revision"]
        .as_i64()
        .unwrap();
    let review = activity(&v["data"], "agent_review").clone();
    let (_, claimed) = claim_revert_review(&f, &f.c, &p, &v["data"]).await;
    let path = activity_path(&p, &review, "review");
    let (status, decided) = f.call(&f.c, "POST", &path, json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"changes_requested","summary":"no defect shown","findings":[]})).await;
    assert_eq!(status, StatusCode::OK, "{decided}");
    let view = fresh_task(&f, &p, &revert).await;
    assert_eq!(view["lifecycle"], "canceled", "{view}");
    assert_eq!(view["revision"], before + 1, "{view}");
    let saved: String =
        sqlx::query_scalar("SELECT data_json FROM task_revisions WHERE task_id=? AND revision=?")
            .bind(revert["id"].as_str().unwrap())
            .bind(before + 1)
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    assert!(saved.contains(r#""lifecycle":"canceled""#), "{saved}");
}

#[tokio::test]
async fn task_kind_change_protects_current_submission_even_after_reopening() {
    let f = Fixture::new().await;
    let p = f
        .project("kind workflow", "https://example.test/kind.git")
        .await;
    let t = f.task(&p, "general", "Workflow kind protection").await;
    let owner = f.claim(&f.a, &p, &t, 1).await;
    let submitted = f
        .submit(&f.a, &p, &t, &owner, "general", 1, None, None, None, None)
        .await;
    let path = format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap());
    let mut edit = json!({"expected_revision":1,"title":t["title"],"description":t["description"],"acceptance_criteria":t["acceptance_criteria"],"priority":t["priority"],"depends_on":[],"planned":false,"kind":"code"});
    let (status, refused) = f.call(&f.admin, "PATCH", &path, edit.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "task_kind_workflow_protected");
    let review = activity(&submitted, "agent_review");
    let (status, reopened) = f.call(&f.admin, "POST", &format!("{path}/workflow/reopen"), json!({"submission_id":review["submission_id"],"reason":"Inspect kind protection after reopening"})).await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    let (_, fresh) = f.call(&f.admin, "GET", &path, json!({})).await;
    edit["expected_revision"] = fresh["data"]["revision"].clone();
    let (status, refused) = f.call(&f.admin, "PATCH", &path, edit.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "task_kind_workflow_protected");
    // Unchanged kinds still permit the existing requirement-revision path.
    edit["kind"] = json!("general");
    let (status, unchanged) = f.call(&f.admin, "PATCH", &path, edit).await;
    assert_eq!(status, StatusCode::OK, "{unchanged}");
}

/// The subject task's `processing` as the task list and the task details show it.
async fn integration_processing(f: &Fixture, p: &str, t: &Value) -> (Value, Value, Value) {
    let id = t["id"].as_str().unwrap();
    let (status, list) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{list}");
    let row = list["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == id)
        .unwrap_or_else(|| panic!("task {id} is listed: {list}"))
        .clone();
    let (status, detail) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/{id}"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{detail}");
    assert_eq!(
        row["processing"], detail["data"]["processing"],
        "list and details agree"
    );
    (
        row["work_status"].clone(),
        row["processing"].clone(),
        detail["data"].clone(),
    )
}

/// Posts the integrator's snapshot of unfinished runs of the roster check.
async fn check_progress(
    f: &Fixture,
    i: &Caller,
    p: &str,
    result: &str,
    runs: Value,
) -> (StatusCode, Value) {
    integrator_post(
        f,
        i,
        p,
        "check-progress",
        json!({"result_id":result,"head_sha":R,"runs":runs}),
    )
    .await
}

/// The integrator polls the queue, which is its heartbeat.
async fn heartbeat(f: &Fixture, i: &Caller, p: &str) {
    let (status, v) = f
        .call(
            i,
            "GET",
            &format!("/api/v1/projects/{p}/integrator/queue"),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
}

#[tokio::test]
async fn integration_status_shows_queued_running_and_publishing_work() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "integration-status").await;
    heartbeat(&f, &i, &p).await;
    let (status, processing, _) = integration_processing(&f, &p, &t).await;
    assert_eq!(
        (status, processing),
        (json!("waiting_integration"), Value::Null),
        "no result is pinned yet"
    );
    let result = pinned_result(&f, &i, &p, &integration["submission_id"], T0).await;
    let (_, processing, detail) = integration_processing(&f, &p, &t).await;
    assert_eq!(
        (processing["stage"].clone(), processing["active"].clone()),
        (json!("awaiting_checks"), json!(false))
    );
    assert_eq!(
        processing["holders"],
        json!([]),
        "no agent owner is invented"
    );
    assert_eq!(processing["result_id"], result);
    assert_eq!(processing["result_revision"], R);
    assert_eq!(
        processing["candidate_revision"],
        "2222222222222222222222222222222222222222"
    );
    assert_eq!(processing["submission_id"], integration["submission_id"]);
    assert_eq!(detail["lifecycle"], "open");
    assert!(
        detail["current_attempt_id"].is_null(),
        "no owner or lease is created"
    );
    let queued = json!([{"check_name":CHECK,"status":"queued","run_id":901,"run_attempt":1}]);
    let (status, v) = check_progress(&f, &i, &p, &result, queued).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, processing, _) = integration_processing(&f, &p, &t).await;
    assert_eq!(
        (processing["stage"].clone(), processing["active"].clone()),
        (json!("verification_queued"), json!(false)),
        "queued is not running: {processing}"
    );
    assert_eq!(
        processing["checks"],
        json!({"total":1,"passed":0,"failed":0,"running":0,"queued":1,"pending":0})
    );
    let running = json!([{"check_name":CHECK,"status":"in_progress","run_id":901,"run_attempt":1,"started_at":"2027-01-15T08:00:00Z"}]);
    check_progress(&f, &i, &p, &result, running).await;
    let (_, processing, _) = integration_processing(&f, &p, &t).await;
    assert_eq!(
        (processing["stage"].clone(), processing["active"].clone()),
        (json!("verifying"), json!(true))
    );
    assert_eq!(processing["check_runs"][0]["state"], "running");
    assert_eq!(processing["check_runs"][0]["run_id"], 901);
    assert_eq!(
        processing["check_runs"][0]["started_at"],
        "2027-01-15T08:00:00Z"
    );
    // The snapshot ages out: an old report alone is unknown, never running.
    f.clock.0.fetch_add(200_000, Ordering::SeqCst);
    let (_, processing, _) = integration_processing(&f, &p, &t).await;
    assert_eq!(
        (processing["stage"].clone(), processing["active"].clone()),
        (json!("verification_unknown"), json!(false))
    );
    // A fresh snapshot without a fresh heartbeat is unknown as well.
    let running = json!([{"check_name":CHECK,"status":"in_progress","run_id":901,"run_attempt":1}]);
    check_progress(&f, &i, &p, &result, running).await;
    assert_eq!(
        integration_processing(&f, &p, &t).await.1["stage"],
        "verification_unknown"
    );
    heartbeat(&f, &i, &p).await;
    assert_eq!(
        integration_processing(&f, &p, &t).await.1["stage"],
        "verifying"
    );
    // The run completes: receipts decide and nothing is unfinished.
    receipt(&f, &i, &p, &result, 901, "success").await;
    check_progress(&f, &i, &p, &result, json!([])).await;
    let (_, processing, _) = integration_processing(&f, &p, &t).await;
    assert_eq!(
        (processing["stage"].clone(), processing["active"].clone()),
        (json!("checks_passed"), json!(false))
    );
    assert_eq!(processing["checks"]["passed"], 1);
    // Push authority is the publication window.
    let (status, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(
        (status, v["data"]["granted"].clone()),
        (StatusCode::OK, json!(true)),
        "{v}"
    );
    let (_, processing, _) = integration_processing(&f, &p, &t).await;
    assert_eq!(
        (processing["stage"].clone(), processing["active"].clone()),
        (json!("publishing"), json!(true))
    );
    assert!(processing["authority_expires_at"].is_string());
    f.clock.0.fetch_add(601_000, Ordering::SeqCst);
    let (_, processing, _) = integration_processing(&f, &p, &t).await;
    assert_eq!(
        (processing["stage"].clone(), processing["active"].clone()),
        (json!("publication_unconfirmed"), json!(false))
    );
    // The observation ends it: the task is complete and nothing is processing.
    let (status, v) = observe(&f, &i, &p, &result, R, "contained").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, processing, _) = integration_processing(&f, &p, &t).await;
    assert_eq!((status, processing), (json!("done"), Value::Null));
}

#[tokio::test]
async fn integration_status_ignores_failed_stale_superseded_and_mismatched_evidence() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "integration-evidence").await;
    heartbeat(&f, &i, &p).await;
    let result = pinned_result(&f, &i, &p, &integration["submission_id"], T0).await;
    let running = json!([{"check_name":CHECK,"status":"in_progress","run_id":901,"run_attempt":1,"started_at":"2027-01-15T08:00:00Z"}]);
    // Progress binds to R and to the roster, only the integrator writes it, and completed runs are receipts.
    let wrong_head = integrator_post(
        &f,
        &i,
        &p,
        "check-progress",
        json!({"result_id":result,"head_sha":T0,"runs":running}),
    )
    .await;
    assert_eq!(
        (wrong_head.0, wrong_head.1["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("progress_head_mismatch"))
    );
    let other = json!([{"check_name":"Unrequired","status":"queued","run_id":1,"run_attempt":1}]);
    let (status, v) = check_progress(&f, &i, &p, &result, other).await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("progress_check_not_required"))
    );
    let completed = json!([{"check_name":CHECK,"status":"completed","run_id":901,"run_attempt":1}]);
    assert_eq!(
        check_progress(&f, &i, &p, &result, completed).await.0,
        StatusCode::BAD_REQUEST
    );
    let (status, _) = f
        .call(
            &f.a,
            "POST",
            &format!("/api/v1/projects/{p}/integrator/check-progress"),
            json!({"result_id":result,"head_sha":R,"runs":[]}),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        integration_processing(&f, &p, &t).await.1["stage"],
        "awaiting_checks",
        "refused snapshots change nothing"
    );
    // A failed deciding run is shown as failed; a newer rerun in progress supersedes it.
    check_progress(&f, &i, &p, &result, running.clone()).await;
    receipt(&f, &i, &p, &result, 900, "failure").await;
    assert_eq!(
        integration_processing(&f, &p, &t).await.1["stage"],
        "verifying",
        "run 901 is newer than failed run 900"
    );
    check_progress(&f, &i, &p, &result, json!([])).await;
    let (_, processing, _) = integration_processing(&f, &p, &t).await;
    assert_eq!(
        (processing["stage"].clone(), processing["active"].clone()),
        (json!("checks_failed"), json!(false))
    );
    assert_eq!(processing["checks"]["failed"], 1);
    // A snapshot older than the failed run it would hide is not newer evidence.
    let older = json!([{"check_name":CHECK,"status":"in_progress","run_id":800,"run_attempt":1}]);
    check_progress(&f, &i, &p, &result, older).await;
    assert_eq!(
        integration_processing(&f, &p, &t).await.1["stage"],
        "checks_failed"
    );
    // Evidence for another candidate revision never shows this task as running.
    check_progress(&f, &i, &p, &result, running).await;
    assert_eq!(
        integration_processing(&f, &p, &t).await.1["stage"],
        "verifying"
    );
    sqlx::query(
        "UPDATE integrator_results SET c='9999999999999999999999999999999999999999' WHERE id=?",
    )
    .bind(&result)
    .execute(&f.state.pool)
    .await
    .unwrap();
    let (status, processing, _) = integration_processing(&f, &p, &t).await;
    assert_eq!(
        (status, processing),
        (json!("waiting_integration"), Value::Null),
        "mismatched candidate"
    );
    sqlx::query(
        "UPDATE integrator_results SET c='2222222222222222222222222222222222222222' WHERE id=?",
    )
    .bind(&result)
    .execute(&f.state.pool)
    .await
    .unwrap();
    assert_eq!(
        integration_processing(&f, &p, &t).await.1["stage"],
        "verifying"
    );
    sqlx::query("UPDATE integrator_check_progress SET head_sha=? WHERE result_id=?")
        .bind(T0)
        .bind(&result)
        .execute(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(
        integration_processing(&f, &p, &t).await.1["stage"],
        "checks_failed",
        "a snapshot for another revision is ignored"
    );
    // A superseded submission is not the current candidate.
    sqlx::query("UPDATE submissions SET superseded_at=1 WHERE id=?")
        .bind(integration["submission_id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(integration_processing(&f, &p, &t).await.1, Value::Null);
}

/// Posts an observation of `T0` that may carry `push_refusal`.
async fn observe_refused(
    f: &Fixture,
    i: &Caller,
    p: &str,
    result: &str,
    refusal: Option<Value>,
) -> (StatusCode, Value) {
    let mut body = json!({"result_id":result,"tip":T0,"ancestry":"equal_t0",
        "evidence":"ls-remote refs/heads/main = 7777; push refused: old reason"});
    if let Some(refusal) = refusal {
        body["push_refusal"] = refusal;
    }
    integrator_post(f, i, p, "observations", body).await
}

fn instant(v: &Value) -> i64 {
    chrono::DateTime::parse_from_rfc3339(v.as_str().unwrap_or_else(|| panic!("{v}")))
        .unwrap()
        .timestamp_millis()
}

#[tokio::test]
async fn integration_status_shows_the_last_refused_push_and_when_it_is_retried() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "integration-refused-push").await;
    heartbeat(&f, &i, &p).await;
    let result = pinned_result(&f, &i, &p, &integration["submission_id"], T0).await;
    assert!(integration_processing(&f, &p, &t).await.1["last_refused_push"].is_null());
    // A refusal with its attempt count and wait: the retry time is service time plus the wait.
    let refusal =
        json!({"reason":"GH013: required check is failing","attempts":2,"retry_after_seconds":240});
    let (status, v) = observe_refused(&f, &i, &p, &result, Some(refusal)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["disposition"], "not_published");
    let (_, processing, _) = integration_processing(&f, &p, &t).await;
    let shown = &processing["last_refused_push"];
    assert_eq!(
        shown["reason"], "GH013: required check is failing",
        "{shown}"
    );
    assert_eq!(shown["attempts"], 2);
    assert!(shown["observation_id"].is_string());
    assert_eq!(
        instant(&shown["retry_not_before"]) - instant(&shown["refused_at"]),
        240_000
    );
    assert_eq!(
        instant(&shown["refused_at"]),
        f.clock.0.load(Ordering::SeqCst),
        "service time"
    );
    // Another result of the submission has its own observations: nothing is shown for it.
    sqlx::query(
        "UPDATE integrator_results SET c='9999999999999999999999999999999999999999' WHERE id=?",
    )
    .bind(&result)
    .execute(&f.state.pool)
    .await
    .unwrap();
    assert_eq!(
        integration_processing(&f, &p, &t).await.1,
        Value::Null,
        "a result for another candidate shows nothing"
    );
    sqlx::query(
        "UPDATE integrator_results SET c='2222222222222222222222222222222222222222' WHERE id=?",
    )
    .bind(&result)
    .execute(&f.state.pool)
    .await
    .unwrap();
    assert_eq!(
        integration_processing(&f, &p, &t).await.1["last_refused_push"]["attempts"],
        2
    );
    // A later observation without a refusal clears it, even one from an older integrator that
    // put the reason in its evidence only on the earlier observation.
    f.clock.0.fetch_add(1000, Ordering::SeqCst);
    let body = json!({"result_id":result,"tip":T0,"ancestry":"equal_t0","evidence":"ls-remote refs/heads/main = 7777"});
    let (status, v) = integrator_post(&f, &i, &p, "observations", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(integration_processing(&f, &p, &t).await.1["last_refused_push"].is_null());
}

#[tokio::test]
async fn a_refusal_is_ignored_for_other_ancestry_and_bounded_otherwise() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "integration-refused-bounds").await;
    heartbeat(&f, &i, &p).await;
    let result = pinned_result(&f, &i, &p, &integration["submission_id"], T0).await;
    // Another ancestry: the observation is still recorded, the refusal is not.
    let body = json!({"result_id":result,"tip":"8888888888888888888888888888888888888888","ancestry":"moved",
        "evidence":"ls-remote","push_refusal":{"reason":"no","attempts":1,"retry_after_seconds":5}});
    let (status, v) = integrator_post(&f, &i, &p, "observations", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["disposition"], "target_moved");
    let stored: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM integrator_observations WHERE result_id=? AND refusal_reason IS NULL AND refusal_retry_at IS NULL",
    )
    .bind(&result)
    .fetch_one(&f.state.pool)
    .await
    .unwrap();
    assert_eq!(stored, 1, "recorded without the refusal");
    // An over-long reason is truncated and an excessive wait and count clamped, never refused.
    let long = "é".repeat(5000);
    let refusal = json!({"reason":long,"attempts":-4,"retry_after_seconds":99_999_999_999u64});
    let (status, v) = observe_refused(&f, &i, &p, &result, Some(refusal)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    f.clock.0.fetch_add(1000, Ordering::SeqCst);
    let shown = integration_processing(&f, &p, &t).await.1["last_refused_push"].clone();
    assert_eq!(shown["reason"].as_str().unwrap().chars().count(), 1024);
    assert_eq!(shown["attempts"], 1);
    assert_eq!(
        instant(&shown["retry_not_before"]) - instant(&shown["refused_at"]),
        86_400_000
    );
    // A malformed field is dropped without refusing the observation either.
    f.clock.0.fetch_add(1000, Ordering::SeqCst);
    let body = json!({"result_id":result,"tip":T0,"ancestry":"equal_t0","evidence":"ls-remote",
        "push_refusal":"nonsense"});
    let (status, v) = integrator_post(&f, &i, &p, "observations", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(integration_processing(&f, &p, &t).await.1["last_refused_push"].is_null());
}

#[tokio::test]
async fn an_older_integrators_observation_yields_the_reason_from_its_evidence() {
    let f = Fixture::new().await;
    let (p, t, integration, i) = integrator_task(&f, "integration-refused-legacy").await;
    heartbeat(&f, &i, &p).await;
    let result = pinned_result(&f, &i, &p, &integration["submission_id"], T0).await;
    let (status, v) = observe_refused(&f, &i, &p, &result, None).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, processing, _) = integration_processing(&f, &p, &t).await;
    let shown = &processing["last_refused_push"];
    assert_eq!(shown["reason"], "old reason", "{shown}");
    assert!(shown["retry_not_before"].is_null() && shown["attempts"].is_null());
    assert!(shown["refused_at"].is_string());
}

#[tokio::test]
async fn integration_status_is_absent_for_agent_owned_integration() {
    let f = Fixture::new().await;
    let (p, t, integration) = integrating_code_task(&f, "integration-legacy").await;
    let (status, processing, _) = integration_processing(&f, &p, &t).await;
    assert_eq!(
        (status, processing),
        (json!("waiting_integration"), Value::Null)
    );
    let i = integrator_caller(&f).await;
    let (status, v) = integrator_post(
        &f,
        &i,
        &p,
        "check-progress",
        json!({"result_id":"missing","head_sha":R,"runs":[]}),
    )
    .await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("integration_owned_by_agents")),
        "{integration}"
    );
    let (status, claimed) = f.claim_activity(&f.c, &p, &integration, 2, 1).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let (status, processing, _) = integration_processing(&f, &p, &t).await;
    assert_eq!(
        (status, processing),
        (json!("integrating"), Value::Null),
        "the agent path keeps its own state"
    );
}

// P6: a target that fails a required check opens one service fix task, the
// report resolves itself when the check passes again, and a result whose
// declared inputs equal the target's may land under a verified exemption.

const TARGET_REPO: &str = "https://example.test/target-fix.git";

/// Details of a `fix_target` report for `check` failing on `x`.
fn target_details(verdict: &str, check: &str, x: &str) -> Value {
    json!({"verdict": verdict, "repository_url": TARGET_REPO, "target_branch": "main",
        "x": x, "check_name": check, "identity": "workspace-tests", "blocks_subject": true,
        "target_result": {"run_id": 4242, "run_attempt": 1, "conclusion": "failure",
            "started_at": "2026-11-16T10:00:00Z", "stale": false}})
}

/// Posts a `fix_target` report and returns the reply's data.
async fn fix_report(f: &Fixture, i: &Caller, p: &str, key: &str, details: Value) -> Value {
    let (status, v) = report(f, i, p, "fix_target", key, None, details).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["data"].clone()
}

/// The tasks of `p` created by the service with admission class `fix_target`.
async fn service_fix_tasks(f: &Fixture, p: &str) -> Vec<(String, String, i64, String)> {
    let rows = sqlx::query("SELECT id,description,priority,lifecycle FROM tasks WHERE project_id=? AND origin='service' AND admission_class='fix_target' ORDER BY created_at,id")
        .bind(p).fetch_all(&f.state.pool).await.unwrap();
    rows.iter()
        .map(|r| {
            (
                r.get("id"),
                r.get("description"),
                r.get("priority"),
                r.get("lifecycle"),
            )
        })
        .collect()
}

#[tokio::test]
async fn a_target_failing_report_opens_one_fix_task_and_never_a_second() {
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "target-fix-open").await;
    let first = fix_report(
        &f,
        &i,
        &p,
        "k1",
        target_details("target_failing", CHECK, T0),
    )
    .await;
    let tasks = service_fix_tasks(&f, &p).await;
    assert_eq!(tasks.len(), 1, "{first}");
    let (id, description, priority, lifecycle) = tasks[0].clone();
    assert_eq!(first["fix_task_id"], json!(id));
    assert_eq!((priority, lifecycle.as_str()), (0, "open"));
    let report_id = first["id"].as_str().unwrap();
    for needle in [CHECK, T0, "4242", report_id] {
        assert!(description.contains(needle), "{needle}: {description}");
    }
    let (_, ordinary) = (0, f.task(&p, "code", "Ordinary").await);
    assert!(
        priority < ordinary["priority"].as_i64().unwrap(),
        "above ordinary work"
    );
    // A deduplicated report opens nothing; neither does a new report for the
    // same repository, branch and check while the task is unfinished.
    let again = fix_report(
        &f,
        &i,
        &p,
        "k1",
        target_details("target_failing", CHECK, T0),
    )
    .await;
    assert_eq!(again["id"], first["id"]);
    assert!(again.get("fix_task_id").is_none(), "{again}");
    let moved = "8888888888888888888888888888888888888888";
    let newer = fix_report(
        &f,
        &i,
        &p,
        "k2",
        target_details("target_failing", CHECK, moved),
    )
    .await;
    assert!(newer.get("fix_task_id").is_none(), "{newer}");
    assert_eq!(service_fix_tasks(&f, &p).await.len(), 1);
    // Another check on the same target is another fix.
    fix_report(
        &f,
        &i,
        &p,
        "k3",
        target_details("target_failing", "Docs", T0),
    )
    .await;
    assert_eq!(service_fix_tasks(&f, &p).await.len(), 2);
    // Once the task is finished a new failure opens a new one.
    sqlx::query("UPDATE tasks SET lifecycle='done' WHERE id=?")
        .bind(&id)
        .execute(&f.state.pool)
        .await
        .unwrap();
    fix_report(
        &f,
        &i,
        &p,
        "k4",
        target_details(
            "target_failing",
            CHECK,
            "9999999999999999999999999999999999999999",
        ),
    )
    .await;
    assert_eq!(service_fix_tasks(&f, &p).await.len(), 3);
    // Only target_failing opens a task.
    let unverified = fix_report(
        &f,
        &i,
        &p,
        "k5",
        target_details("target_unverified", "Lint", T0),
    )
    .await;
    assert!(unverified.get("fix_task_id").is_none());
    assert_eq!(service_fix_tasks(&f, &p).await.len(), 3);
}

/// Posts `target-passed` for report `id`.
async fn target_passed(
    f: &Fixture,
    i: &Caller,
    p: &str,
    id: &Value,
    started_at: &str,
) -> (StatusCode, Value) {
    let path = format!(
        "/api/v1/projects/{p}/integrator/reports/{}/target-passed",
        id.as_str().unwrap()
    );
    let body = json!({"x": T0, "run_id": 5151, "run_attempt": 2, "conclusion": "success", "started_at": started_at});
    f.call(i, "POST", &path, body).await
}

#[tokio::test]
async fn a_target_failing_report_resolves_itself_when_the_check_passes_later() {
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "target-fix-resolve").await;
    let failing = fix_report(
        &f,
        &i,
        &p,
        "k1",
        target_details("target_failing", CHECK, T0),
    )
    .await;
    let unverified = fix_report(
        &f,
        &i,
        &p,
        "k2",
        target_details("target_unverified", CHECK, T0),
    )
    .await;
    let flaky = report(&f, &i, &p, "flaky", "k3", None, json!({"verdict": "flaky"}))
        .await
        .1;
    let created = f.state.now();
    let before = coordinator_core::timestamp(created - 1000);
    let (status, v) = target_passed(&f, &i, &p, &failing["id"], &before).await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("pass_not_fresh"))
    );
    let at_creation = coordinator_core::timestamp(created);
    let (status, v) = target_passed(&f, &i, &p, &failing["id"], &at_creation).await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a run must start after the report: {v}"
    );
    f.clock.0.fetch_add(60_000, Ordering::SeqCst);
    let after = coordinator_core::timestamp(f.state.now());
    // Other verdicts and kinds keep their human resolution.
    for other in [&unverified["id"], &flaky["data"]["id"]] {
        let (status, v) = target_passed(&f, &i, &p, other, &after).await;
        assert_eq!(
            (status, v["error"]["code"].clone()),
            (StatusCode::CONFLICT, json!("report_not_resolvable")),
            "{v}"
        );
    }
    let (status, v) = target_passed(&f, &f.a, &p, &failing["id"], &after).await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "only the integrator attests: {v}"
    );
    let (status, v) = target_passed(&f, &i, &p, &failing["id"], &after).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, shown) = f
        .call(
            &f.a,
            "GET",
            &format!(
                "/api/v1/projects/{p}/integrator/reports/{}",
                failing["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
    let note = shown["data"]["resolution_note"].as_str().unwrap();
    assert!(
        note.contains("5151") && note.contains("attempt 2"),
        "{note}"
    );
    assert!(shown["data"]["resolved_at"].is_string());
    let (status, v) = target_passed(&f, &i, &p, &failing["id"], &after).await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("report_already_resolved"))
    );
    let open = format!("/api/v1/projects/{p}/integrator/reports?open=true&kind=fix_target");
    let (_, open) = f.call(&f.a, "GET", &open, Value::Null).await;
    let ids: Vec<&Value> = open["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| &r["id"])
        .collect();
    assert_eq!(
        ids,
        [&unverified["id"]],
        "only the unverified report stays open"
    );
    let (status, v) = resolve(
        &f,
        &f.admin,
        &p,
        &unverified["id"],
        json!({"note": "fixed by hand"}),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a human still resolves target_unverified: {v}"
    );
}

/// Stores a `target_failing` report for `check` failing on `x`.
async fn failing_report(
    f: &Fixture,
    i: &Caller,
    p: &str,
    key: &str,
    (check, x): (&str, &str),
) -> Value {
    fix_report(f, i, p, key, target_details("target_failing", check, x)).await
}

/// The lifecycle of task `id` and whether it is archived.
async fn task_end(f: &Fixture, id: &Value) -> (String, bool) {
    sqlx::query_as("SELECT lifecycle,archived_at IS NOT NULL FROM tasks WHERE id=?")
        .bind(id.as_str().unwrap())
        .fetch_one(&f.state.pool)
        .await
        .unwrap()
}

/// The reasons of task `id`'s cancellation events.
async fn cancel_reasons(f: &Fixture, id: &Value) -> Vec<String> {
    sqlx::query_scalar("SELECT json_extract(data_json,'$.reason') FROM events WHERE kind='task.canceled' AND record_id=?")
        .bind(id.as_str().unwrap())
        .fetch_all(&f.state.pool)
        .await
        .unwrap()
}

/// Moves the clock on a minute and returns a passing run's start time then.
fn later(f: &Fixture) -> String {
    f.clock.0.fetch_add(60_000, Ordering::SeqCst);
    coordinator_core::timestamp(f.state.now())
}

#[tokio::test]
async fn a_report_that_resolves_itself_closes_its_idle_fix_task() {
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "target-fix-close").await;
    let failing = failing_report(&f, &i, &p, "k1", (CHECK, T0)).await;
    let docs = failing_report(&f, &i, &p, "k2", ("Docs", T0)).await;
    let mut details = target_details("target_failing", CHECK, T0);
    details["target_branch"] = json!("release");
    let release = fix_report(&f, &i, &p, "k-release", details).await;
    let (id, fix) = (failing["id"].as_str().unwrap(), &failing["fix_task_id"]);
    let path = format!("/api/v1/projects/{p}/integrator/reports/{id}/target-passed");
    let body = json!({"x": T0, "run_id": 5151, "run_attempt": 2, "conclusion": "success",
        "started_at": later(&f)});
    let first = call(f.app.clone(), &i, "POST", &path, "same-key", body.clone()).await;
    assert_eq!(first.0, StatusCode::OK, "{}", first.1);
    assert_eq!(&first.1["data"]["closed_fix_task_id"], fix);
    let replay = call(f.app.clone(), &i, "POST", &path, "same-key", body).await;
    assert_eq!(replay.1["data"]["closed_fix_task_id"], *fix, "{}", replay.1);
    assert_eq!(task_end(&f, fix).await, ("canceled".into(), true));
    let reasons = cancel_reasons(&f, fix).await;
    assert_eq!(reasons.len(), 1, "a replay cancels nothing: {reasons:?}");
    assert!(reasons[0].contains(id) && reasons[0].contains("run 5151 attempt 2"));
    // Other checks' and branches' tasks are untouched, and the next failure
    // opens a new one.
    for other in [&docs, &release] {
        let end = task_end(&f, &other["fix_task_id"]).await;
        assert_eq!(end, ("open".into(), false));
    }
    let again = failing_report(&f, &i, &p, "k3", (CHECK, R)).await;
    assert!(again["fix_task_id"].is_string(), "{again}");
    assert_ne!(again["fix_task_id"], *fix);
}

#[tokio::test]
async fn a_new_failing_run_on_the_same_tip_reopens_the_report_with_a_new_fix_task() {
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "target-fix-same-tip").await;
    let failing = failing_report(&f, &i, &p, "k1", (CHECK, T0)).await;
    let (id, fix) = (&failing["id"], &failing["fix_task_id"]);
    let passed_at = later(&f);
    let (status, v) = target_passed(&f, &i, &p, id, &passed_at).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(&v["data"]["closed_fix_task_id"], fix);

    // The run the report holds, sent again, is a replay.
    let replay = failing_report(&f, &i, &p, "k1", (CHECK, T0)).await;
    assert!(replay["resolved_at"].is_string(), "{replay}");
    assert!(replay.get("fix_task_id").is_none(), "{replay}");
    assert_eq!(service_fix_tasks(&f, &p).await.len(), 1);

    // A later run fails on the same tip: the same report, open again.
    f.clock.0.fetch_add(60_000, Ordering::SeqCst);
    let mut details = target_details("target_failing", CHECK, T0);
    details["target_result"]["run_id"] = json!(6000);
    let again = fix_report(&f, &i, &p, "k1", details.clone()).await;
    assert_eq!(&again["id"], id);
    assert_eq!(again["resolved_at"], Value::Null, "{again}");
    assert_eq!(again["details"]["target_result"]["run_id"], 6000);
    let next = &again["fix_task_id"];
    assert!(next.is_string() && next != fix, "{again}");
    assert_eq!(task_end(&f, next).await, ("open".into(), false));
    let repeat = fix_report(&f, &i, &p, "k1", details).await;
    assert!(repeat.get("fix_task_id").is_none(), "{repeat}");
    assert_eq!(service_fix_tasks(&f, &p).await.len(), 2);

    // The old pass cannot resolve it again; a later one closes the new task.
    let (_, v) = target_passed(&f, &i, &p, id, &passed_at).await;
    assert_eq!(v["error"]["code"], "pass_not_fresh", "{v}");
    let (status, v) = target_passed(&f, &i, &p, id, &later(&f)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(&v["data"]["closed_fix_task_id"], next);
    assert_eq!(task_end(&f, next).await, ("canceled".into(), true));
    assert_eq!(cancel_reasons(&f, fix).await.len(), 1);
}

#[tokio::test]
async fn a_claimed_fix_task_survives_the_resolution_until_the_next_failure() {
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "target-fix-claimed").await;
    let failing = failing_report(&f, &i, &p, "k1", (CHECK, T0)).await;
    let fix = failing["fix_task_id"].clone();
    let task = fresh_task(&f, &p, &json!({"id": fix})).await;
    let owner = f.claim(&f.a, &p, &task, 3).await;
    let (status, v) = target_passed(&f, &i, &p, &failing["id"], &later(&f)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["closed_fix_task_id"], Value::Null, "{v}");
    assert_eq!(task_end(&f, &fix).await, ("open".into(), false));
    // While it is claimed it still covers its target.
    let covered = failing_report(&f, &i, &p, "k2", (CHECK, R)).await;
    assert!(covered.get("fix_task_id").is_none(), "{covered}");
    let attempt = owner["id"].as_str().unwrap();
    let release = format!("/api/v1/projects/{p}/attempts/{attempt}/release");
    let body =
        json!({"generation": owner["generation"], "summary": "Nothing to fix.", "blocked": false});
    let (status, v) = f.call(&f.a, "POST", &release, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    // Left over and idle, it is replaced by the next failure's task.
    let next = failing_report(&f, &i, &p, "k3", (CHECK, &candidate(8))).await;
    assert!(next["fix_task_id"].is_string(), "{next}");
    assert_eq!(task_end(&f, &fix).await, ("canceled".into(), true));
}

#[tokio::test]
async fn a_submitted_fix_task_is_not_disturbed_by_the_resolution() {
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "target-fix-submitted").await;
    let failing = failing_report(&f, &i, &p, "k1", (CHECK, T0)).await;
    let fix = failing["fix_task_id"].clone();
    submit_fix_task(&f, &p, fix.as_str().unwrap()).await;
    let (status, v) = target_passed(&f, &i, &p, &failing["id"], &later(&f)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["closed_fix_task_id"], Value::Null, "{v}");
    assert_eq!(task_end(&f, &fix).await, ("open".into(), false));
    let covered = failing_report(&f, &i, &p, "k2", (CHECK, R)).await;
    assert!(covered.get("fix_task_id").is_none(), "{covered}");
    assert!(cancel_reasons(&f, &fix).await.is_empty());
}

#[tokio::test]
async fn the_resolution_kind_migration_keeps_stored_flags_and_derives_only_what_is_certain() {
    let dir = tempfile::tempdir().unwrap();
    let migrations = dir.path().join("schema47");
    std::fs::create_dir(&migrations).unwrap();
    for m in sqlx::migrate!("./migrations")
        .iter()
        .filter(|m| m.version <= 47)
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
    sqlx::query("INSERT INTO principals(id,name,kind,role,password_hash,created_at) VALUES('person','a-person','human','operator','x',1)").execute(&mut old).await.unwrap();
    sqlx::query("INSERT INTO principals(id,name,kind,role,created_at) VALUES('bot','a-bot','agent','agent',1)").execute(&mut old).await.unwrap();
    // (id, kind, stored requires_human, resolved_by or null for open)
    let rows = [
        ("gate", "privilege_gate", 1, Some("person")),
        ("auto-fix", "fix_target", 1, Some("bot")),
        ("person-fix", "fix_target", 1, Some("person")),
        ("auto-flaky", "flaky", 0, Some("bot")),
        ("person-flaky", "flaky", 1, Some("person")),
        ("open-fix", "fix_target", 1, None),
    ];
    for (id, kind, human, by) in rows {
        sqlx::query("INSERT INTO integrator_reports(id,project_id,kind,dedupe_key,details_json,requires_human,created_by,created_at,resolved_at,resolved_by) VALUES(?,'p',?,?,'{}',?,'bot',1,?,?)")
            .bind(id).bind(kind).bind(id).bind(human)
            .bind(by.map(|_| 2_i64)).bind(by)
            .execute(&mut old).await.unwrap();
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
    let stored: Vec<(String, i64, Option<String>)> = sqlx::query_as(
        "SELECT id,requires_human,resolution_kind FROM integrator_reports ORDER BY rowid",
    )
    .fetch_all(&state.pool)
    .await
    .unwrap();
    let kind = |k: &str| Some(k.to_owned());
    assert_eq!(
        stored,
        [
            ("gate".into(), 1, kind("human")),
            ("auto-fix".into(), 1, kind("automatic")),
            ("person-fix".into(), 1, None),
            ("auto-flaky".into(), 0, kind("automatic")),
            ("person-flaky".into(), 1, None),
            ("open-fix".into(), 1, None),
        ],
        "stored flags are history; the kind is derived only where resolved_by decides it"
    );
}

/// Reads report `id` as the admin, with the resolve-time `requires_human`.
async fn shown_report(f: &Fixture, p: &str, id: &Value) -> Value {
    let path = format!(
        "/api/v1/projects/{p}/integrator/reports/{}",
        id.as_str().unwrap()
    );
    let (status, v) = f.call(&f.admin, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["data"].clone()
}

/// The ids of the human-queue reports `next` serves, and of the open
/// requires-human reports the list names.
async fn human_report_ids(f: &Fixture, p: &str) -> (Vec<Value>, Vec<Value>) {
    let queue = next_action(f, &f.a, p, "implementer").await["human_queue_items"].clone();
    let queued = queue
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["code"] == "integrator_report")
        .map(|item| item["report"]["id"].clone())
        .collect();
    let path = format!("/api/v1/projects/{p}/integrator/reports?open=true");
    let (_, listed) = f.call(&f.a, "GET", &path, Value::Null).await;
    let flagged = listed["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|report| report["requires_human"] == true)
        .map(|report| report["id"].clone())
        .collect();
    (queued, flagged)
}

/// The human-required reports of the project's digest.
async fn digest_human_reports(f: &Fixture, p: &str) -> Vec<Value> {
    let (status, v) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/digest"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["data"]["hri"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["code"] == "integrator_report")
        .map(|item| item["report"]["id"].clone())
        .collect()
}

/// The human-required count of the autonomy telemetry.
async fn human_required_count(f: &Fixture, p: &str) -> i64 {
    let path = format!("/api/v1/projects/{p}/telemetry/autonomy");
    let (status, v) = f.call(&f.admin, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    v["data"]["human_required"]["integrator_reports"]
        .as_i64()
        .unwrap()
}

/// Claims and submits the service's fix task `fix` through the ordinary
/// workflow and returns its submission's integration activity.
async fn submit_fix_task(f: &Fixture, p: &str, fix: &str) -> Value {
    let (status, task) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/{fix}"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{task}");
    let task = task["data"].clone();
    let owner = f.claim(&f.a, p, &task, 3).await;
    let base = "1111111111111111111111111111111111111111";
    f.checkout(&f.a, p, &owner, base).await;
    let remote: Option<String> = sqlx::query_scalar(
        "SELECT canonical_repository_key FROM workflow_policies WHERE project_id=?",
    )
    .bind(p)
    .fetch_one(&f.state.pool)
    .await
    .unwrap();
    let path = format!(
        "/api/v1/projects/{p}/attempts/{}/submissions",
        owner["id"].as_str().unwrap()
    );
    let body = json!({"generation":owner["generation"],"task_revision":task["revision"],
        "project_policy_revision":3,"workflow_policy_revision":1,"kind":"code",
        "summary":"fix ready","acceptance_evidence":[{"criterion":task["acceptance_criteria"][0],
            "evidence":"the check passes"}],"handoff":"land it","repository":remote,
        "base_revision":base,"candidate_revision":"2222222222222222222222222222222222222222",
        "candidate_tree":"3333333333333333333333333333333333333333","candidate_remote":remote,
        "candidate_ref":format!("refs/agent-coordinator/candidates/{}", Uuid::new_v4())});
    let (status, submitted) = f.call(&f.a, "POST", &path, body).await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    let submitted = submitted["data"].clone();
    activity(&submitted, "integration").clone()
}

/// Lands the fix task `fix`: its submission gets push authority and an
/// observation shows the result contained in the target.
async fn land_fix_task(f: &Fixture, i: &Caller, p: &str, fix: &str) {
    let integration = submit_fix_task(f, p, fix).await;
    let result = authorized(f, i, p, &integration["submission_id"], T0).await;
    let (status, v) = observe(f, i, p, &result, R, "contained").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["disposition"], "published", "{v}");
}

#[tokio::test]
async fn a_report_the_service_fixes_itself_is_never_requires_human() {
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "target-fix-automatic").await;
    let failing = fix_report(
        &f,
        &i,
        &p,
        "k1",
        target_details("target_failing", CHECK, T0),
    )
    .await;
    let fix = failing["fix_task_id"].as_str().unwrap().to_owned();
    assert_eq!(failing["requires_human"], false, "{failing}");
    let id = &failing["id"];
    let shown = shown_report(&f, &p, id).await;
    assert_eq!(shown["requires_human"], false, "{shown}");
    assert_eq!(shown["resolution_kind"], Value::Null);
    let (queued, flagged) = human_report_ids(&f, &p).await;
    assert!(
        queued.is_empty() && flagged.is_empty(),
        "{queued:?} {flagged:?}"
    );
    assert!(digest_human_reports(&f, &p).await.is_empty());
    assert_eq!(human_required_count(&f, &p).await, 0);
    land_fix_task(&f, &i, &p, &fix).await;
    let shown = shown_report(&f, &p, id).await;
    assert_eq!(shown["requires_human"], false, "landing alone: {shown}");
    f.clock.0.fetch_add(60_000, Ordering::SeqCst);
    let after = coordinator_core::timestamp(f.state.now());
    let (status, v) = target_passed(&f, &i, &p, id, &after).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["resolution_kind"], "automatic", "{v}");
    assert_eq!(v["data"]["requires_human"], false, "{v}");
    let shown = shown_report(&f, &p, id).await;
    assert_eq!(shown["resolution_kind"], "automatic", "{shown}");
    assert_eq!(shown["requires_human"], false, "{shown}");
    assert!(
        shown["resolution_note"]
            .as_str()
            .unwrap()
            .starts_with("Resolved automatically")
    );
    let (queued, flagged) = human_report_ids(&f, &p).await;
    assert!(queued.is_empty() && flagged.is_empty());
    assert!(digest_human_reports(&f, &p).await.is_empty());
    assert_eq!(human_required_count(&f, &p).await, 0);
}

/// Sets the fix task's state the way each way of failing the automatic path
/// does, and the SQL that undoes it.
const FIX_FAILURES: [(&str, &str, &str); 4] = [
    (
        "canceled",
        "UPDATE tasks SET lifecycle='canceled' WHERE id=?",
        "UPDATE tasks SET lifecycle='open' WHERE id=?",
    ),
    (
        "archived",
        "UPDATE tasks SET archived_at=1 WHERE id=?",
        "UPDATE tasks SET archived_at=NULL WHERE id=?",
    ),
    (
        "blocked",
        "UPDATE tasks SET blocked_reason='Waiting on a person.' WHERE id=?",
        "UPDATE tasks SET blocked_reason=NULL WHERE id=?",
    ),
    (
        "superseded",
        "UPDATE tasks SET lifecycle='superseded' WHERE id=?",
        "UPDATE tasks SET lifecycle='open' WHERE id=?",
    ),
];

#[tokio::test]
async fn a_report_needs_a_human_while_its_fix_task_cannot_be_worked() {
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "target-fix-failed").await;
    let failing = fix_report(
        &f,
        &i,
        &p,
        "k1",
        target_details("target_failing", CHECK, T0),
    )
    .await;
    let (fix, id) = (failing["fix_task_id"].as_str().unwrap(), &failing["id"]);
    for (name, fail, repair) in FIX_FAILURES {
        sqlx::query(fail)
            .bind(fix)
            .execute(&f.state.pool)
            .await
            .unwrap();
        let shown = shown_report(&f, &p, id).await;
        assert_eq!(shown["requires_human"], true, "{name}: {shown}");
        let (queued, flagged) = human_report_ids(&f, &p).await;
        assert_eq!(
            (queued, flagged),
            (vec![id.clone()], vec![id.clone()]),
            "{name}"
        );
        assert_eq!(
            digest_human_reports(&f, &p).await,
            std::slice::from_ref(id),
            "{name}"
        );
        assert_eq!(human_required_count(&f, &p).await, 1, "{name}");
        sqlx::query(repair)
            .bind(fix)
            .execute(&f.state.pool)
            .await
            .unwrap();
        let shown = shown_report(&f, &p, id).await;
        assert_eq!(shown["requires_human"], false, "{name} repaired: {shown}");
        let (queued, flagged) = human_report_ids(&f, &p).await;
        assert!(queued.is_empty() && flagged.is_empty(), "{name} repaired");
        assert_eq!(human_required_count(&f, &p).await, 0, "{name} repaired");
    }
    // A task the revise limit parks is held from agents until a human looks.
    let integration = submit_fix_task(&f, &p, fix).await;
    let shown = shown_report(&f, &p, id).await;
    let row: (String, Option<String>, Option<i64>) =
        sqlx::query_as("SELECT lifecycle,blocked_reason,archived_at FROM tasks WHERE id=?")
            .bind(fix)
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    assert_eq!(shown["requires_human"], false, "submitted: {row:?}");
    let at = f.state.now();
    for n in 0..3 {
        sqlx::query("INSERT INTO events(project_id,actor_id,kind,record_id,data_json,created_at) VALUES(?,?,'submission.reopened',?,'{}',?)")
            .bind(&p).bind(&f.a.principal).bind(integration["submission_id"].as_str().unwrap())
            .bind(at - 86_400_000 + 5_000 + n)
            .execute(&f.state.pool).await.unwrap();
    }
    let shown = shown_report(&f, &p, id).await;
    assert_eq!(shown["requires_human"], true, "parked: {shown}");
    f.clock.0.fetch_add(10_000, Ordering::SeqCst);
    let shown = shown_report(&f, &p, id).await;
    assert_eq!(shown["requires_human"], false, "released: {shown}");
    // An explicit planned lifecycle is not workable either.
    sqlx::query("UPDATE tasks SET lifecycle='planned' WHERE id=?")
        .bind(fix)
        .execute(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(shown_report(&f, &p, id).await["requires_human"], true);
    sqlx::query("UPDATE tasks SET lifecycle='open' WHERE id=?")
        .bind(fix)
        .execute(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(shown_report(&f, &p, id).await["requires_human"], false);
}

#[tokio::test]
async fn a_report_without_a_fix_task_is_flagged_as_before() {
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "target-fix-none").await;
    // No repository, branch or check: the service opens no task.
    let bare = json!({"verdict": "target_failing", "x": T0, "blocks_subject": true});
    let (status, v) = report(&f, &i, &p, "fix_target", "bare", None, bare).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert!(v["data"].get("fix_task_id").is_none());
    assert_eq!(v["data"]["requires_human"], true, "{v}");
    let id = &v["data"]["id"];
    assert_eq!(shown_report(&f, &p, id).await["requires_human"], true);
    // A second report for a target that an unfinished fix task already covers
    // opens no task of its own and stays flagged.
    let first = fix_report(
        &f,
        &i,
        &p,
        "k1",
        target_details("target_failing", CHECK, T0),
    )
    .await;
    assert_eq!(first["requires_human"], false);
    let moved = "8888888888888888888888888888888888888888";
    let second = fix_report(
        &f,
        &i,
        &p,
        "k2",
        target_details("target_failing", CHECK, moved),
    )
    .await;
    assert!(second.get("fix_task_id").is_none(), "{second}");
    assert_eq!(second["requires_human"], true, "{second}");
    let (queued, flagged) = human_report_ids(&f, &p).await;
    assert_eq!(queued, [id.clone(), second["id"].clone()]);
    assert_eq!(flagged, [second["id"].clone(), id.clone()]);
    // A human resolving one records the kind and keeps the flag.
    let (status, v) = resolve(&f, &f.admin, &p, id, json!({"note": "looked"})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["resolution_kind"], "human");
    assert_eq!(v["data"]["requires_human"], true);
}

/// Declares `inputs` for the fixture's check in the project's workflow policy.
async fn declare_inputs(f: &Fixture, p: &str, inputs: &[&str]) {
    let checks = json!([{"identity": "workspace-tests", "version": "v1", "environment": "linux-ci", "inputs": inputs}]);
    sqlx::query("UPDATE workflow_policies SET required_checks_json=? WHERE project_id=?")
        .bind(checks.to_string())
        .bind(p)
        .execute(&f.state.pool)
        .await
        .unwrap();
}

/// A receipt for run attempt `attempt` of the fixture's check on R.
async fn attempt_receipt(
    f: &Fixture,
    i: &Caller,
    p: &str,
    result: &str,
    attempt: i64,
    conclusion: &str,
) {
    let body = json!({"result_id":result,"check_name":CHECK,"run_id":900,"run_attempt":attempt,"head_sha":R,"app_id":15368,"workflow_path":".github/workflows/checks.yml","workflow_blob":BLOB,"conclusion":conclusion});
    let (status, v) = integrator_post(f, i, p, "receipts", body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
}

/// The blobs of the declared inputs, identical in R and X unless `differ`.
fn input_blobs(differ: bool) -> Value {
    let (a, b) = ("a1".repeat(20), "b2".repeat(20));
    json!([{"path": "Cargo.lock", "r_blob": a, "x_blob": a},
        {"path": ".cargo/audit.toml", "r_blob": null, "x_blob": if differ { json!(b) } else { Value::Null }}])
}

/// An exemption body for the fixture result.
fn exemption_body(result: &str, report: &Value, inputs: Value) -> Value {
    json!({"result_id": result, "identity": "workspace-tests", "check_name": CHECK,
        "r": R, "x": T0, "report_id": report["id"], "inputs": inputs})
}

/// A result whose check failed twice on R, with a `target_failing` report.
async fn failing_result(f: &Fixture, name: &str) -> (String, Caller, String, Value) {
    let (p, _, integration, i) = integrator_task(f, name).await;
    declare_inputs(f, &p, &["Cargo.lock", ".cargo/audit.toml"]).await;
    let result = pinned_result(f, &i, &p, &integration["submission_id"], T0).await;
    attempt_receipt(f, &i, &p, &result, 1, "failure").await;
    attempt_receipt(f, &i, &p, &result, 2, "failure").await;
    let mut details = target_details("target_failing", CHECK, T0);
    details["repository_url"] = json!(format!("https://example.test/{name}.git"));
    let target = fix_report(f, &i, &p, "k1", details).await;
    (p, i, result, target)
}

#[tokio::test]
async fn push_authority_accepts_a_verified_exemption_and_records_it() {
    let f = Fixture::new().await;
    let (p, i, result, target) = failing_result(&f, "exempt-grant").await;
    let (status, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("checks_not_passed")),
        "a failure is refused without an exemption"
    );
    let (status, v) = integrator_post(
        &f,
        &i,
        &p,
        "exemptions",
        exemption_body(&result, &target, input_blobs(false)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, again) = integrator_post(
        &f,
        &i,
        &p,
        "exemptions",
        exemption_body(&result, &target, input_blobs(false)),
    )
    .await;
    assert_eq!(
        (status, &again["data"]["exemption_id"]),
        (StatusCode::OK, &v["data"]["exemption_id"]),
        "a retry replays"
    );
    let (status, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let run = &v["data"]["deciding_runs"][0];
    assert_eq!(run["exemption"]["report_id"], target["id"], "{v}");
    assert_eq!(run["exemption"]["x"], T0);
    assert_eq!(run["exemption"]["inputs"][0]["path"], "Cargo.lock");
}

#[tokio::test]
async fn an_exemption_is_refused_unless_the_service_can_verify_every_fact() {
    let f = Fixture::new().await;
    let (p, i, result, target) = failing_result(&f, "exempt-refuse").await;
    let refused = |reason: &str, v: &Value| {
        assert_eq!(v["error"]["code"], "exemption_refused", "{v}");
        assert!(
            v["error"]["details"]["reason"]
                .as_str()
                .unwrap()
                .contains(reason),
            "{reason}: {v}"
        );
    };
    // A declared input differs between R and X.
    let (_, v) = integrator_post(
        &f,
        &i,
        &p,
        "exemptions",
        exemption_body(&result, &target, input_blobs(true)),
    )
    .await;
    refused("differs", &v);
    // The compared paths are not the declared inputs.
    let partial = json!([{"path": "Cargo.lock", "r_blob": null, "x_blob": null}]);
    let (_, v) = integrator_post(
        &f,
        &i,
        &p,
        "exemptions",
        exemption_body(&result, &target, partial),
    )
    .await;
    refused("not the declared", &v);
    // The target report is not a failing verdict, names another tip, or is unknown.
    let unverified = fix_report(
        &f,
        &i,
        &p,
        "k2",
        target_details("target_unverified", CHECK, T0),
    )
    .await;
    let (_, v) = integrator_post(
        &f,
        &i,
        &p,
        "exemptions",
        exemption_body(&result, &unverified, input_blobs(false)),
    )
    .await;
    refused("not a target_failing", &v);
    let moved = fix_report(
        &f,
        &i,
        &p,
        "k3",
        target_details(
            "target_failing",
            CHECK,
            "8888888888888888888888888888888888888888",
        ),
    )
    .await;
    let (_, v) = integrator_post(
        &f,
        &i,
        &p,
        "exemptions",
        exemption_body(&result, &moved, input_blobs(false)),
    )
    .await;
    refused("another check or revision", &v);
    let unknown = json!({"id": "missing"});
    let (_, v) = integrator_post(
        &f,
        &i,
        &p,
        "exemptions",
        exemption_body(&result, &unknown, input_blobs(false)),
    )
    .await;
    refused("does not exist", &v);
    // R or X other than the result's.
    let mut body = exemption_body(&result, &target, input_blobs(false));
    body["x"] = json!("8888888888888888888888888888888888888888");
    let (_, v) = integrator_post(&f, &i, &p, "exemptions", body).await;
    refused("another R or target tip", &v);
    // A check without declared inputs is never exempt.
    declare_inputs(&f, &p, &[]).await;
    let (_, v) = integrator_post(
        &f,
        &i,
        &p,
        "exemptions",
        exemption_body(&result, &target, input_blobs(false)),
    )
    .await;
    refused("declares no inputs", &v);
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM integrator_exemptions")
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(count, 0);
    let (status, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(
        (status, v["error"]["details"]["failed"].clone()),
        (StatusCode::CONFLICT, json!(["workspace-tests"]))
    );
}

#[tokio::test]
async fn a_failure_that_is_not_reproduced_or_a_second_failing_check_is_never_exempt() {
    let f = Fixture::new().await;
    let (p, _, integration, i) = integrator_task(&f, "exempt-unreproduced").await;
    declare_inputs(&f, &p, &["Cargo.lock", ".cargo/audit.toml"]).await;
    let result = pinned_result(&f, &i, &p, &integration["submission_id"], T0).await;
    attempt_receipt(&f, &i, &p, &result, 1, "failure").await;
    let target = fix_report(
        &f,
        &i,
        &p,
        "k1",
        target_details("target_failing", CHECK, T0),
    )
    .await;
    let (_, v) = integrator_post(
        &f,
        &i,
        &p,
        "exemptions",
        exemption_body(&result, &target, input_blobs(false)),
    )
    .await;
    assert!(
        v["error"]["details"]["reason"]
            .as_str()
            .unwrap()
            .contains("reproduced"),
        "{v}"
    );
    // A second failing check on R keeps the subject refused even when the
    // first one is exempt.
    attempt_receipt(&f, &i, &p, &result, 2, "failure").await;
    let (status, v) = integrator_post(
        &f,
        &i,
        &p,
        "exemptions",
        exemption_body(&result, &target, input_blobs(false)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let other = json!({"identity": "other", "check_name": "Other", "workflow_path": ".github/workflows/checks.yml", "workflow_blob": BLOB});
    let mut roster = roster();
    roster["required_checks"]
        .as_array_mut()
        .unwrap()
        .push(other);
    sqlx::query("UPDATE integrator_results SET roster_json=? WHERE id=?")
        .bind(roster.to_string())
        .bind(&result)
        .execute(&f.state.pool)
        .await
        .unwrap();
    for attempt in [1, 2] {
        let body = json!({"result_id":result,"check_name":"Other","run_id":901,"run_attempt":attempt,"head_sha":R,"app_id":15368,"workflow_path":".github/workflows/checks.yml","workflow_blob":BLOB,"conclusion":"failure"});
        let (status, v) = integrator_post(&f, &i, &p, "receipts", body).await;
        assert_eq!(status, StatusCode::OK, "{v}");
    }
    let (status, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(
        (status, v["error"]["details"]["failed"].clone()),
        (StatusCode::CONFLICT, json!(["other"])),
        "{v}"
    );
}

#[tokio::test]
async fn a_forged_or_stale_exemption_record_is_refused_by_push_authority() {
    let f = Fixture::new().await;
    let (p, i, result, target) = failing_result(&f, "exempt-forged").await;
    let (status, v) = integrator_post(
        &f,
        &i,
        &p,
        "exemptions",
        exemption_body(&result, &target, input_blobs(false)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let id = v["data"]["exemption_id"].as_str().unwrap().to_owned();
    let refused_for = |reason: &'static str| {
        let (f, i, p, result) = (&f, &i, &p, &result);
        async move {
            let (status, v) = authority(f, i, p, result).await;
            assert_eq!(
                (status, v["error"]["code"].clone()),
                (StatusCode::CONFLICT, json!("checks_not_passed")),
                "{v}"
            );
            let why = v["error"]["details"]["exemption_refused"][0]["reason"]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            assert!(why.contains(reason), "{reason}: {v}");
        }
    };
    // Forged inputs: a row written around the route, with differing blobs.
    let forged = input_blobs(true);
    sqlx::query("UPDATE integrator_exemptions SET inputs_json=? WHERE id=?")
        .bind(forged.to_string())
        .bind(&id)
        .execute(&f.state.pool)
        .await
        .unwrap();
    refused_for("differs").await;
    sqlx::query("UPDATE integrator_exemptions SET inputs_json=? WHERE id=?")
        .bind(input_blobs(false).to_string())
        .bind(&id)
        .execute(&f.state.pool)
        .await
        .unwrap();
    // Forged tip: the record names an X that is not the result's T0.
    sqlx::query(
        "UPDATE integrator_exemptions SET x='8888888888888888888888888888888888888888' WHERE id=?",
    )
    .bind(&id)
    .execute(&f.state.pool)
    .await
    .unwrap();
    refused_for("another R or target tip").await;
    sqlx::query("UPDATE integrator_exemptions SET x=? WHERE id=?")
        .bind(T0)
        .bind(&id)
        .execute(&f.state.pool)
        .await
        .unwrap();
    // Forged report: one that is not a failing target report.
    let other = fix_report(
        &f,
        &i,
        &p,
        "k2",
        target_details("target_unverified", CHECK, T0),
    )
    .await;
    sqlx::query("UPDATE integrator_exemptions SET report_id=? WHERE id=?")
        .bind(other["id"].as_str().unwrap())
        .bind(&id)
        .execute(&f.state.pool)
        .await
        .unwrap();
    refused_for("not a target_failing").await;
    sqlx::query("UPDATE integrator_exemptions SET report_id=? WHERE id=?")
        .bind(target["id"].as_str().unwrap())
        .bind(&id)
        .execute(&f.state.pool)
        .await
        .unwrap();
    // Stale: the target report was resolved (the check passes on the target again).
    f.clock.0.fetch_add(60_000, Ordering::SeqCst);
    let after = coordinator_core::timestamp(f.state.now());
    let (status, v) = target_passed(&f, &i, &p, &target["id"], &after).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    refused_for("was resolved").await;
    // Changing the declared inputs makes the record stale too.
    sqlx::query("UPDATE integrator_reports SET resolved_at=NULL,resolution_note=NULL,resolved_by=NULL WHERE id=?").bind(target["id"].as_str().unwrap()).execute(&f.state.pool).await.unwrap();
    declare_inputs(&f, &p, &["Cargo.lock", "other.txt"]).await;
    refused_for("not the declared").await;
    declare_inputs(&f, &p, &["Cargo.lock", ".cargo/audit.toml"]).await;
    let (status, v) = authority(&f, &i, &p, &result).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "restored facts are accepted again: {v}"
    );
}

#[tokio::test]
async fn the_task_view_and_digest_show_the_exemption_and_the_open_fix_task() {
    let f = Fixture::new().await;
    let (p, i, result, target) = failing_result(&f, "exempt-visible").await;
    let (status, v) = integrator_post(
        &f,
        &i,
        &p,
        "exemptions",
        exemption_body(&result, &target, input_blobs(false)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let fix = service_fix_tasks(&f, &p).await[0].0.clone();
    let submission: String =
        sqlx::query_scalar("SELECT submission_id FROM integrator_results WHERE id=?")
            .bind(&result)
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    let task: String = sqlx::query_scalar("SELECT task_id FROM submissions WHERE id=?")
        .bind(&submission)
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    let (status, shown) = f
        .call(
            &f.a,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/{task}"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{shown}");
    let exemption = &shown["data"]["workflow"]["integration_exemptions"][0];
    assert_eq!(exemption["check_name"], CHECK, "{shown}");
    assert_eq!(exemption["target_fix_task"]["task_id"], json!(fix));
    assert_eq!(exemption["report_id"], target["id"]);
    let blocked = &shown["data"]["workflow"]["integration_blocked"];
    assert_eq!(blocked["fix_task"]["task_id"], json!(fix), "{blocked}");
    let (status, digest) = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/digest"),
            Value::Null,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{digest}");
    let landed = &digest["data"]["exempted_landings"][0];
    assert_eq!(landed["subject_task"]["task_id"], json!(task), "{digest}");
    assert_eq!(landed["target_fix_task"]["task_id"], json!(fix));
}

#[tokio::test]
async fn a_roster_entry_may_declare_validated_inputs_that_the_api_shows() {
    let f = Fixture::new().await;
    let repo = "https://example.test/roster-inputs.git";
    let p = f.project("roster-inputs", repo).await;
    let put = |checks: Value| json!({"expected_revision":0,"canonical_repository_key":repo,"required_checks":checks});
    let path = format!("/api/v1/projects/{p}/workflow-policy");
    for bad in ["*.lock", "/etc/x", "../x", "dir//f", "a/"] {
        let checks = json!([{"identity":"audit","version":"v1","environment":"ci","inputs":[bad]}]);
        let (status, v) = f.call(&f.admin, "PUT", &path, put(checks)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{bad}: {v}");
    }
    let checks = json!([
        {"identity":"audit","version":"v1","environment":"ci","inputs":["Cargo.lock",".cargo/audit.toml"]},
        {"identity":"tests","version":"v1","environment":"ci"}]);
    let (status, v) = f.call(&f.admin, "PUT", &path, put(checks)).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, shown) = f.call(&f.a, "GET", &path, Value::Null).await;
    let listed = &shown["data"]["required_checks"];
    assert_eq!(
        listed[0]["inputs"],
        json!(["Cargo.lock", ".cargo/audit.toml"])
    );
    assert!(
        listed[1].get("inputs").is_none(),
        "no declaration, no field: {listed}"
    );
}

/// Submits general work as `c` with `reviewer` named (when given); returns the raw reply.
async fn submit_naming(
    f: &Fixture,
    c: &Caller,
    p: &str,
    (t, attempt): (&Value, &Value),
    reviewer: Option<Value>,
) -> (StatusCode, Value) {
    let policy = policy_of(f, p).await;
    let mut body = json!({"generation":attempt["generation"],"task_revision":t["revision"],"project_policy_revision":policy,"workflow_policy_revision":0,"kind":"general","summary":"delivered on the host","acceptance_evidence":[{"criterion":"required behavior verified","evidence":"verified in workflow test"}],"handoff":"review exact evidence","repository":null,"base_revision":null,"candidate_revision":null,"candidate_tree":null});
    if let Some(reviewer) = reviewer {
        body["reviewer"] = reviewer;
    }
    let path = format!(
        "/api/v1/projects/{p}/attempts/{}/submissions",
        attempt["id"].as_str().unwrap()
    );
    f.call(c, "POST", &path, body).await
}

/// The project's current policy revision.
async fn policy_of(f: &Fixture, p: &str) -> i64 {
    sqlx::query_scalar("SELECT policy_revision FROM projects WHERE id=?")
        .bind(p)
        .fetch_one(&f.state.pool)
        .await
        .unwrap()
}

/// Claims a new human-delivered task in `p` as `owner`; returns the task and its attempt.
async fn delivered_attempt(f: &Fixture, p: &str, owner: &Caller) -> (Value, Value) {
    let t = human_delivered_task(f, p, "Owner: deliver on the host").await;
    let policy = policy_of(f, p).await;
    let attempt = f.claim(owner, p, &t, policy).await;
    (t, attempt)
}

fn reviewer_of(c: &Caller) -> Value {
    json!({"principal_id":c.principal,"session_id":c.session})
}

fn precondition_codes(preview: &Value) -> Vec<String> {
    preview["data"]["unmet_preconditions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| u["code"].as_str().unwrap().to_owned())
        .collect()
}

async fn designation_preview(f: &Fixture, c: &Caller, p: &str, review: &Value) -> Value {
    let path = format!(
        "/api/v1/projects/{p}/preconditions/{}",
        review["id"].as_str().unwrap()
    );
    let (status, preview) = f.call(c, "GET", &path, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    preview
}

#[tokio::test]
async fn a_named_session_alone_claims_and_decides_a_human_delivered_review() {
    let f = Fixture::new().await;
    let p = f
        .project("designated-session", "https://example.test/designated.git")
        .await;
    sqlx::query("UPDATE credentials SET class='supervised' WHERE id=?")
        .bind(&f.c.credential)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let stranger = seed(&f.state, false, "workflow-stranger").await;
    let (t, attempt) = delivered_attempt(&f, &p, &f.a).await;
    let (status, submitted) =
        submit_naming(&f, &f.a, &p, (&t, &attempt), Some(reviewer_of(&f.b))).await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    let submitted = &submitted["data"];
    let stored: (Option<String>, Option<String>) = sqlx::query_as("SELECT designated_reviewer_id,designated_reviewer_session_id FROM submissions WHERE task_id=?")
        .bind(t["id"].as_str().unwrap()).fetch_one(&f.state.pool).await.unwrap();
    assert_eq!(
        stored,
        (Some(f.b.principal.clone()), Some(f.b.session.clone()))
    );
    assert_eq!(
        submitted["submission"]["designated_reviewer"],
        reviewer_of(&f.b),
        "{submitted}"
    );
    let review = activity(submitted, "agent_review");
    assert_eq!(review["designated_reviewer"]["available"], true, "{review}");

    // Every other caller is refused: another agent, the supervisor, a human.
    for other in [&stranger, &f.c, &f.admin] {
        let (status, refused) = f.claim_activity(other, &p, review, 1, 0).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
        assert_eq!(refused["error"]["code"], "designated_reviewer_required");
        let preview = designation_preview(&f, other, &p, review).await;
        assert!(precondition_codes(&preview).contains(&"designated_reviewer_required".to_owned()));
    }
    for other in [&stranger, &f.c] {
        let offered = next_action(&f, other, &p, "reviewer").await;
        assert!(offered["action"].is_null(), "{offered}");
        assert_eq!(offered["skipped"]["designated_reviewer_required"], 1);
    }
    f.ack(&f.b, &p, 1).await;
    let preview = designation_preview(&f, &f.b, &p, review).await;
    assert_eq!(preview["data"]["eligible_to_claim"], true, "{preview}");
    let offered = next_action(&f, &f.b, &p, "reviewer").await;
    assert_eq!(offered["action"]["kind"], "claim_review", "{offered}");

    // The named session claims; nobody else may decide in its place.
    let (status, claimed) = f.claim_activity(&f.b, &p, review, 1, 0).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let generation = &claimed["data"]["attempt"]["generation"];
    for other in [&stranger, &f.c, &f.admin] {
        let (status, refused) = decide_review(&f, other, &p, (review, generation), None).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
        assert_eq!(refused["error"]["code"], "designated_reviewer_required");
    }
    let (status, done) = decide_review(&f, &f.b, &p, (review, generation), None).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["data"]["work_status"], "done", "{done}");
}

#[tokio::test]
async fn a_named_principal_lets_any_non_contributing_session_of_it_claim() {
    let f = Fixture::new().await;
    let p = f
        .project(
            "designated-principal",
            "https://example.test/designated-principal.git",
        )
        .await;
    let (t, attempt) = delivered_attempt(&f, &p, &f.a).await;
    let by_principal = json!({"principal_id":f.b.principal});
    let (status, submitted) =
        submit_naming(&f, &f.a, &p, (&t, &attempt), Some(by_principal.clone())).await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    let review = activity(&submitted["data"], "agent_review").clone();
    assert_eq!(review["designated_reviewer"]["principal_id"], f.b.principal);
    assert!(review["designated_reviewer"]["session_id"].is_null());
    let later = Caller {
        session: Uuid::new_v4().to_string(),
        proof: secret(),
        ..f.b.clone()
    };
    let (status, registered) = register_session(&f, &later, json!({"session_id":later.session,"workstation_id":"later","harness":"later","capabilities":[]})).await;
    assert_eq!(status, StatusCode::OK, "{registered}");
    let (status, refused) = f.claim_activity(&f.c, &p, &review, 1, 0).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    let (status, claimed) = f.claim_activity(&later, &p, &review, 1, 0).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
}

#[tokio::test]
async fn naming_the_submitters_principal_leaves_review_to_a_later_subagent() {
    let f = Fixture::new().await;
    let p = subagent_review_project(&f, "designated-subagent").await;
    let (t, attempt) = delivered_attempt(&f, &p, &f.a).await;
    let (status, submitted) = submit_naming(
        &f,
        &f.a,
        &p,
        (&t, &attempt),
        Some(json!({"principal_id":f.a.principal})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    let review = activity(&submitted["data"], "agent_review").clone();
    let (reviewer, _) = register_child(&f, &f.a, &p, "review-subagent").await;
    let (status, refused) = f.claim_activity(&f.a, &p, &review, 2, 0).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["error"]["code"], "reviewer_not_independent");
    let (status, refused) = f.claim_activity(&f.b, &p, &review, 2, 0).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    let (status, claimed) = f.claim_activity(&reviewer, &p, &review, 2, 0).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
}

#[tokio::test]
async fn unbindable_reviewer_designations_are_refused_and_create_nothing() {
    let f = Fixture::new().await;
    let mut cases: Vec<(&str, String, bool, Value, &str)> = Vec::new();
    // (name, project, human-delivered, reviewer, error code)
    let plain = f
        .project("ref-plain", "https://example.test/ref-plain.git")
        .await;
    cases.push((
        "not human-delivered",
        plain,
        false,
        reviewer_of(&f.b),
        "designated_reviewer_not_allowed",
    ));
    for mode in ["none", "human"] {
        let p = f
            .project(
                &format!("ref-{mode}"),
                &format!("https://example.test/ref-{mode}.git"),
            )
            .await;
        if mode == "none" {
            f.policy_none(&p).await;
        } else {
            f.review_policy(&p, mode).await;
        }
        cases.push((
            "review mode without an agent review",
            p,
            true,
            reviewer_of(&f.b),
            "designated_reviewer_not_allowed",
        ));
    }
    let open = f
        .project("ref-open", "https://example.test/ref-open.git")
        .await;
    let closed = Caller {
        session: Uuid::new_v4().to_string(),
        proof: secret(),
        ..f.b.clone()
    };
    let (status, registered) = register_session(&f, &closed, json!({"session_id":closed.session,"workstation_id":"closed","harness":"closed","capabilities":[]})).await;
    assert_eq!(status, StatusCode::OK, "{registered}");
    sqlx::query("UPDATE agent_sessions SET closed_at=? WHERE id=?")
        .bind(f.state.now())
        .bind(&closed.session)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let human = f.admin.principal.clone();
    cases.push((
        "unknown principal",
        open.clone(),
        true,
        json!({"principal_id":"no-such-principal"}),
        "designated_reviewer_invalid",
    ));
    cases.push((
        "human principal",
        open.clone(),
        true,
        json!({"principal_id":human}),
        "designated_reviewer_invalid",
    ));
    cases.push((
        "closed session",
        open.clone(),
        true,
        reviewer_of(&closed),
        "designated_reviewer_invalid",
    ));
    cases.push((
        "session of another principal",
        open.clone(),
        true,
        json!({"principal_id":f.b.principal,"session_id":f.c.session}),
        "designated_reviewer_invalid",
    ));
    cases.push((
        "unknown session",
        open.clone(),
        true,
        json!({"principal_id":f.b.principal,"session_id":"no-such-session"}),
        "designated_reviewer_invalid",
    ));
    cases.push((
        "submitter's own session",
        open.clone(),
        true,
        reviewer_of(&f.a),
        "reviewer_not_independent",
    ));
    cases.push((
        "submitter's principal without a session",
        open,
        true,
        json!({"principal_id":f.a.principal}),
        "designated_reviewer_cannot_claim",
    ));
    for (name, p, delivered, reviewer, code) in cases {
        let t = if delivered {
            human_delivered_task(&f, &p, name).await
        } else {
            f.task(&p, "general", name).await
        };
        let policy = policy_of(&f, &p).await;
        let attempt = f.claim(&f.a, &p, &t, policy).await;
        let (status, refused) = submit_naming(&f, &f.a, &p, (&t, &attempt), Some(reviewer)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{name}: {refused}");
        assert_eq!(refused["error"]["code"], code, "{name}: {refused}");
        let created: i64 = sqlx::query_scalar("SELECT (SELECT count(*) FROM submissions WHERE task_id=?1)+(SELECT count(*) FROM workflow_subjects WHERE task_id=?1)+(SELECT count(*) FROM workflow_activities WHERE subject_task_id=?1)")
            .bind(t["id"].as_str().unwrap()).fetch_one(&f.state.pool).await.unwrap();
        assert_eq!(created, 0, "{name}");
        // The attempt is still live, so an ordinary submission still works.
        let (status, ok) = submit_naming(&f, &f.a, &p, (&t, &attempt), None).await;
        assert_eq!(status, StatusCode::OK, "{name}: {ok}");
    }
}

#[tokio::test]
async fn a_closed_designated_session_needs_a_human_reopen_and_replacements_keep_the_designation() {
    let f = Fixture::new().await;
    let p = f
        .project(
            "designated-close",
            "https://example.test/designated-close.git",
        )
        .await;
    sqlx::query("UPDATE credentials SET class='supervised' WHERE id=?")
        .bind(&f.c.credential)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let (t, attempt) = delivered_attempt(&f, &p, &f.a).await;
    let (status, submitted) =
        submit_naming(&f, &f.a, &p, (&t, &attempt), Some(reviewer_of(&f.b))).await;
    assert_eq!(status, StatusCode::OK, "{submitted}");
    let review = activity(&submitted["data"], "agent_review").clone();

    // A policy change replaces the queued review on the same submission.
    let (status, result) = f.call(&f.admin, "PATCH", &format!("/api/v1/projects/{p}/policy"), json!({"expected_revision":1,"review_mode":"either","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":false,"automatic_integration":true})).await;
    assert_eq!(status, StatusCode::OK, "{result}");
    let (_, workflow) = f
        .call(
            &f.admin,
            "GET",
            &format!(
                "/api/v1/projects/{p}/tasks/{}/workflow",
                t["id"].as_str().unwrap()
            ),
            Value::Null,
        )
        .await;
    let replacement = activity(&workflow["data"], "either_review").clone();
    assert_ne!(replacement["id"], review["id"]);
    assert_eq!(
        replacement["designated_reviewer"]["session_id"], f.b.session,
        "{replacement}"
    );
    let (status, refused) = f.claim_activity(&f.admin, &p, &replacement, 1, 0).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error"]["code"], "designated_reviewer_required");
    let preview = designation_preview(&f, &f.admin, &p, &replacement).await;
    assert!(!precondition_codes(&preview).contains(&"designated_reviewer_unavailable".to_owned()));

    // The named session closes: the activity is unavailable and only a human clears it.
    sqlx::query("UPDATE agent_sessions SET closed_at=? WHERE id=?")
        .bind(f.state.now())
        .bind(&f.b.session)
        .execute(&f.state.pool)
        .await
        .unwrap();
    let preview = designation_preview(&f, &f.admin, &p, &replacement).await;
    let unavailable = preview["data"]["unmet_preconditions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["code"] == "designated_reviewer_unavailable")
        .unwrap_or_else(|| panic!("{preview}"));
    assert_eq!(unavailable["required_actor"], "human");
    let offered = next_action(&f, &f.c, &p, "reviewer").await;
    assert!(offered["action"].is_null(), "{offered}");
    assert_eq!(offered["human_queue"], 1, "{offered}");

    // After a human reopen, a resubmission without a reviewer is an ordinary review.
    let (status, reopened) = f.call(&f.admin, "POST", &format!("/api/v1/projects/{p}/tasks/{}/workflow/reopen", t["id"].as_str().unwrap()), json!({"submission_id":replacement["submission_id"],"reason":"designated reviewer session closed"})).await;
    assert_eq!(status, StatusCode::OK, "{reopened}");
    let current: Value = f
        .call(
            &f.admin,
            "GET",
            &format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap()),
            Value::Null,
        )
        .await
        .1["data"]
        .clone();
    let policy = policy_of(&f, &p).await;
    let attempt = f.claim(&f.a, &p, &current, policy).await;
    let body = json!({"generation":attempt["generation"],"task_revision":current["revision"],"project_policy_revision":policy,"workflow_policy_revision":0,"kind":"general","summary":"delivered again","acceptance_evidence":[{"criterion":"required behavior verified","evidence":"verified in workflow test"}],"handoff":"review exact evidence","repository":null,"base_revision":null,"candidate_revision":null,"candidate_tree":null});
    let (status, again) = f
        .call(
            &f.a,
            "POST",
            &format!(
                "/api/v1/projects/{p}/attempts/{}/submissions",
                attempt["id"].as_str().unwrap()
            ),
            body,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert!(
        again["data"]["submission"]["designated_reviewer"].is_null(),
        "{again}"
    );
    let ordinary = activity(&again["data"], "either_review").clone();
    assert!(ordinary["designated_reviewer"].is_null(), "{ordinary}");
    let offered = next_action(&f, &f.c, &p, "reviewer").await;
    assert_eq!(offered["action"]["kind"], "claim_review", "{offered}");
}

/// An input observation body for the fixture target at `tip`.
fn input_observation_body(tip: &str, revision: i64, missing: &[&str]) -> Value {
    json!({"repository_url": "https://example.test/observed.git", "target_branch": "main",
        "x": tip, "roster_revision": revision,
        "checks": [{"identity": "workspace-tests", "missing": missing}]})
}

#[tokio::test]
async fn input_observations_are_integrator_only_bounded_and_upserted_per_target() {
    let f = Fixture::new().await;
    let (p, _, _, i) = integrator_task(&f, "input-observations").await;
    let policy_path = format!("/api/v1/projects/{p}/workflow-policy");
    let (status, v) = f.call(&f.admin, "GET", &policy_path, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["input_observations"], json!([]), "{v}");
    let revision = v["data"]["revision"].as_i64().unwrap();

    let (status, first) = integrator_post(
        &f,
        &i,
        &p,
        "input-observations",
        input_observation_body(T0, revision, &["missing.toml"]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(
        first["data"]["checks"][0]["missing"],
        json!(["missing.toml"])
    );
    let (_, v) = f.call(&f.admin, "GET", &policy_path, json!({})).await;
    let seen = v["data"]["input_observations"].as_array().unwrap();
    assert_eq!(seen.len(), 1, "{v}");
    assert_eq!(seen[0]["x"], T0);
    assert_eq!(seen[0]["roster_revision"], revision);
    assert_eq!(seen[0]["target_branch"], "main");
    assert_eq!(seen[0]["checks"][0]["identity"], "workspace-tests");
    assert!(seen[0]["observed_at"].is_string(), "{v}");

    // A newer observation of the same target replaces the older one.
    let (status, v) = integrator_post(
        &f,
        &i,
        &p,
        "input-observations",
        input_observation_body(R, revision, &[]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let rows: i64 =
        sqlx::query_scalar("SELECT count(*) FROM integrator_input_observations WHERE project_id=?")
            .bind(&p)
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    assert_eq!(rows, 1, "one row per project and target");
    let (_, v) = f.call(&f.admin, "GET", &policy_path, json!({})).await;
    assert_eq!(v["data"]["input_observations"][0]["x"], R, "{v}");
    assert_eq!(
        v["data"]["input_observations"][0]["checks"][0]["missing"],
        json!([])
    );

    // Another target is a second row.
    let mut other = input_observation_body(T0, revision, &["a.toml"]);
    other["target_branch"] = json!("release");
    let (status, v) = integrator_post(&f, &i, &p, "input-observations", other).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (_, v) = f.call(&f.admin, "GET", &policy_path, json!({})).await;
    assert_eq!(v["data"]["input_observations"].as_array().unwrap().len(), 2);

    // Bounds: a hex tip, plain relative paths, at most 20 per identity.
    let too_many: Vec<String> = (0..21).map(|n| format!("f{n}.toml")).collect();
    let too_many: Vec<&str> = too_many.iter().map(String::as_str).collect();
    for (what, body) in [
        ("tip", input_observation_body("not-hex", revision, &[])),
        (
            "absolute",
            input_observation_body(T0, revision, &["/etc/passwd"]),
        ),
        ("parent", input_observation_body(T0, revision, &["../x"])),
        ("glob", input_observation_body(T0, revision, &["*.toml"])),
        ("repeat", input_observation_body(T0, revision, &["a", "a"])),
        ("count", input_observation_body(T0, revision, &too_many)),
        ("revision", input_observation_body(T0, 0, &[])),
    ] {
        let (status, v) = integrator_post(&f, &i, &p, "input-observations", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{what}: {v}");
    }
    let mut extra = input_observation_body(T0, revision, &[]);
    extra["unexpected"] = json!(true);
    let (status, _) = integrator_post(&f, &i, &p, "input-observations", extra).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    // Only the project's integrator may post, and only on an integrator-owned project.
    let body = input_observation_body(T0, revision, &[]);
    let (status, v) = integrator_post(&f, &f.a, &p, "input-observations", body.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "agents cannot post: {v}");
    let (status, v) = integrator_post(&f, &f.admin, &p, "input-observations", body.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "humans cannot post: {v}");
    let (agent_project, _, _) = integrating_code_task(&f, "agent-owned-observations").await;
    let (status, v) = integrator_post(&f, &i, &agent_project, "input-observations", body).await;
    assert_eq!(
        (status, v["error"]["code"].clone()),
        (StatusCode::CONFLICT, json!("integration_owned_by_agents"))
    );
}

// ---- Cancel closes queued review and integration work --------------------------------------------

/// Cancels `t` as `c` at its current revision.
async fn cancel(f: &Fixture, c: &Caller, p: &str, t: &Value) -> (StatusCode, Value) {
    revert_action(f, c, (p, t), "cancel").await
}

/// A general task by `f.a` waiting for its agent review.
async fn waiting_review(f: &Fixture, p: &str, title: &str) -> (Value, Value) {
    let t = f.task(p, "general", title).await;
    let owner = f.claim(&f.a, p, &t, 1).await;
    let submitted = f
        .submit(&f.a, p, &t, &owner, "general", 1, None, None, None, None)
        .await;
    assert_eq!(submitted["work_status"], "waiting_review");
    (t, submitted)
}

/// Asserts canceling `t` is refused with `details.cause`, leaving the task open
/// and its activities as they were.
async fn assert_cancel_refused(f: &Fixture, p: &str, t: &Value, cause: &str) {
    let before = activity_states(f, t).await;
    let (status, v) = cancel(f, &f.admin, p, t).await;
    assert_eq!(status, StatusCode::CONFLICT, "{cause}: {v}");
    assert_eq!(v["error"]["code"], "task_workflow_protected", "{v}");
    assert_eq!(v["error"]["details"]["cause"], cause, "{v}");
    assert_eq!(fresh_task(f, p, t).await["lifecycle"], "open");
    assert_eq!(activity_states(f, t).await, before);
}

/// Each activity of subject `t`: kind, state, cancel code, cancel detail and the
/// activity task's lifecycle.
async fn activity_states(
    f: &Fixture,
    t: &Value,
) -> Vec<(String, String, Option<String>, Option<String>, String)> {
    sqlx::query_as("SELECT wa.kind,wa.state,wa.cancel_code,wa.cancel_detail,at.lifecycle FROM workflow_activities wa JOIN tasks at ON at.id=wa.activity_task_id WHERE wa.subject_task_id=? ORDER BY wa.kind,wa.slot")
        .bind(t["id"].as_str().unwrap())
        .fetch_all(&f.state.pool)
        .await
        .unwrap()
}

/// Asserts `t` was canceled in one step: every unfinished activity is canceled
/// with the reason, nothing can be claimed, and the history can still be read.
async fn assert_canceled_with_history(f: &Fixture, p: &str, t: &Value, submitted: &Value) {
    let states = activity_states(f, t).await;
    assert!(!states.is_empty());
    for (kind, state, code, detail, lifecycle) in states {
        if state == "completed" {
            continue;
        }
        assert_eq!(state, "canceled", "{kind}");
        assert_eq!(code.as_deref(), Some("task_canceled"), "{kind}");
        assert_eq!(detail.as_deref(), Some("not needed"), "{kind}");
        assert_eq!(lifecycle, "canceled", "{kind}");
    }
    assert_eq!(held_holds(f, p).await, 0);
    for a in submitted["activities"].as_array().unwrap() {
        let (status, v) = f.claim_activity(&f.b, p, a, 1, 0).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
    }
    let shown = fresh_task(f, p, t).await;
    assert_eq!(shown["lifecycle"], "canceled", "{shown}");
    assert_eq!(shown["work_status"], "canceled", "{shown}");
    assert!(shown["archived_at"].is_string(), "{shown}");
    assert_eq!(shown["eligible_to_claim"], false, "{shown}");
    let event = &shown["lifecycle_events"][0];
    assert_eq!(event["action"], "canceled", "{shown}");
    assert_eq!(event["reason"], "not needed", "{shown}");

    let path = format!("/api/v1/projects/{p}/tasks/{}", t["id"].as_str().unwrap());
    let (status, v) = f
        .call(&f.a, "GET", &format!("{path}/workflow"), json!({}))
        .await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let workflow = &v["data"];
    assert_eq!(workflow["submission"]["id"], submitted["submission"]["id"]);
    assert_eq!(workflow["work_status"], "canceled", "{v}");
    assert_eq!(workflow["next_actions"], json!([]), "{v}");
    assert_eq!(
        workflow["activities"].as_array().unwrap().len(),
        submitted["activities"].as_array().unwrap().len()
    );
    for kind in ["submissions", "reviews", "events"] {
        let (status, v) = f
            .call(
                &f.a,
                "GET",
                &format!("{path}/history?kind={kind}"),
                json!({}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{kind}: {v}");
    }
}

#[tokio::test]
async fn cancel_closes_a_task_waiting_for_review_in_one_step() {
    let f = Fixture::new().await;
    for kind in ["general", "code"] {
        let repo = format!("https://example.test/cancel-review-{kind}.git");
        let p = f.project(&format!("cancel-review-{kind}"), &repo).await;
        let (t, submitted) = if kind == "general" {
            waiting_review(&f, &p, "Not wanted").await
        } else {
            f.workflow_policy(&p, &repo).await;
            let t = f.task(&p, "code", "Not wanted").await;
            let owner = f.claim(&f.a, &p, &t, 1).await;
            f.checkout(&f.a, &p, &owner, BASE).await;
            let submitted = f
                .submit(
                    &f.a,
                    &p,
                    &t,
                    &owner,
                    "code",
                    1,
                    Some(&repo),
                    Some(BASE),
                    Some(CANDIDATE),
                    Some(TREE),
                )
                .await;
            (t, submitted)
        };
        // Archive, delete and delivered-externally keep their guard.
        for action in ["archive", "delete"] {
            let (status, v) = revert_action(&f, &f.admin, (&p, &t), action).await;
            assert_eq!(status, StatusCode::CONFLICT, "{action}: {v}");
            assert_eq!(v["error"]["code"], "task_workflow_protected", "{v}");
        }
        let revision = fresh_task(&f, &p, &t).await["revision"].clone();
        let external = json!({"expected_revision":revision,"delivered_revision":RESULT,"target_branch":"main","reason":"shipped","checks":[{"identity":"workspace-tests","conclusion":"success"}]});
        let path = format!(
            "/api/v1/projects/{p}/tasks/{}/complete-external",
            t["id"].as_str().unwrap()
        );
        let (status, v) = f.call(&f.admin, "POST", &path, external).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["error"]["code"], "task_workflow_protected", "{v}");

        let (status, v) = cancel(&f, &f.admin, &p, &t).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["data"]["lifecycle"], "canceled", "{v}");
        assert_eq!(v["data"]["archived"], true, "{v}");
        assert_canceled_with_history(&f, &p, &t, &submitted).await;
    }
}

#[tokio::test]
async fn cancel_closes_a_task_waiting_for_integration_in_one_step() {
    let f = Fixture::new().await;
    // An approved candidate whose integration is queued: the review stays readable.
    let repo = "https://example.test/cancel-approved.git";
    let p = f.project("cancel-approved", repo).await;
    f.workflow_policy(&p, repo).await;
    let t = f.task(&p, "code", "Approved and not wanted").await;
    let owner = f.claim(&f.a, &p, &t, 1).await;
    f.checkout(&f.a, &p, &owner, BASE).await;
    let submitted = f
        .submit(
            &f.a,
            &p,
            &t,
            &owner,
            "code",
            1,
            Some(repo),
            Some(BASE),
            Some(CANDIDATE),
            Some(TREE),
        )
        .await;
    let review = activity(&submitted, "agent_review");
    let (status, claimed) = f.claim_activity(&f.b, &p, review, 1, 1).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let body = json!({"generation":claimed["data"]["attempt"]["generation"],"submission_id":review["submission_id"],"decision":"approved","summary":"Reviewed exact evidence","findings":[]});
    let path = activity_path(&p, review, "review");
    let (status, approved) = f.call(&f.b, "POST", &path, body).await;
    assert_eq!(status, StatusCode::OK, "{approved}");
    assert_eq!(approved["data"]["work_status"], "waiting_integration");
    let (status, v) = cancel(&f, &f.admin, &p, &t).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_canceled_with_history(&f, &p, &t, &approved["data"]).await;
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}/workflow",
        t["id"].as_str().unwrap()
    );
    let (_, v) = f.call(&f.a, "GET", &path, json!({})).await;
    assert!(
        v["data"]["activities"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["review"]["decision"] == "approved"),
        "{v}"
    );

    // The integrator's queue drops the candidate and refuses a result for it.
    let (p, t, integration, i) = integrator_task(&f, "cancel-integrator").await;
    let (status, v) = cancel(&f, &f.admin, &p, &t).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(integrator_queue(&f, &i, &p).await["items"], json!([]));
    let body = result_body(integration["submission_id"].as_str().unwrap(), T0, R);
    let (status, v) = integrator_post(&f, &i, &p, "results", body).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");

    // A publication reconciled as not published leaves a queued replacement that
    // holds the target; cancel closes it and releases the hold.
    let (p, t, submitted) = code_integration(&f, "cancel-reconciled", "cancel-reconciled").await;
    let integration = activity(&submitted, "integration").clone();
    publication_intent_for(&f, &p, &integration).await;
    let body = json!({"submission_id":integration["submission_id"],"disposition":"not_published","observed_target_revision":BASE,"observed_target_tree":BASE_TREE,"evidence":"publisher stopped; target unchanged"});
    let path = activity_path(&p, &integration, "publication-reconciliation");
    let (status, v) = f.call(&f.admin, "POST", &path, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(held_holds(&f, &p).await, 1);
    let (status, v) = cancel(&f, &f.admin, &p, &t).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(held_holds(&f, &p).await, 0);
    assert!(
        activity_states(&f, &t)
            .await
            .iter()
            .all(|a| a.1 == "canceled")
    );
}

/// Claims `integration` as `f.c` and records a publication intent; returns the
/// attempt.
async fn publication_intent_for(f: &Fixture, p: &str, integration: &Value) -> Value {
    let (status, claimed) = f.claim_activity(&f.c, p, integration, 2, 1).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    let attempt = claimed["data"]["attempt"].clone();
    f.checkout(&f.c, p, &attempt, CANDIDATE).await;
    let body = json!({"generation":attempt["generation"],"submission_id":integration["submission_id"],"observed_target_revision":BASE,"observed_target_tree":BASE_TREE,"result_revision":RESULT,"result_tree":RESULT_TREE});
    let path = activity_path(p, integration, "publication-intent");
    let (status, v) = f.call(&f.c, "POST", &path, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    attempt
}

#[tokio::test]
async fn cancel_is_refused_while_review_work_is_held_and_names_the_cause() {
    let f = Fixture::new().await;
    let p = f
        .project("cancel-held", "https://example.test/cancel-held.git")
        .await;
    // A live attempt.
    let t = f.task(&p, "general", "Being worked on").await;
    f.claim(&f.a, &p, &t, 1).await;
    let (status, v) = cancel(&f, &f.admin, &p, &t).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["code"], "task_attempt_protected", "{v}");

    // A review activity is canceled only with its task.
    let (t, submitted) = waiting_review(&f, &p, "Held review").await;
    let review = activity(&submitted, "agent_review");
    let activity_task = json!({"id":review["activity_task_id"]});
    let (status, v) = cancel(&f, &f.admin, &p, &activity_task).await;
    assert_eq!(status, StatusCode::CONFLICT, "{v}");
    assert_eq!(v["error"]["details"]["cause"], "workflow_activity", "{v}");

    // A claimed review, and then the same one with its lease lapsed.
    let (status, v) = f.claim_activity(&f.b, &p, review, 1, 0).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_cancel_refused(&f, &p, &t, "activity_claimed").await;
    f.clock.0.fetch_add(600_000, Ordering::SeqCst);
    assert_cancel_refused(&f, &p, &t, "activity_needs_recovery").await;
}

#[tokio::test]
async fn cancel_is_refused_once_a_publication_may_have_happened() {
    let f = Fixture::new().await;
    // A claimed integration, then its publication intent.
    let (p, t, submitted) = code_integration(&f, "cancel-intent", "cancel-intent").await;
    let integration = activity(&submitted, "integration").clone();
    let (status, claimed) = f.claim_activity(&f.c, &p, &integration, 2, 1).await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_cancel_refused(&f, &p, &t, "activity_claimed").await;

    let (p, t, submitted) = code_integration(&f, "cancel-intended", "cancel-intended").await;
    let integration = activity(&submitted, "integration").clone();
    let attempt = publication_intent_for(&f, &p, &integration).await;
    assert_cancel_refused(&f, &p, &t, "publication_intent").await;
    // The publisher reports that it does not know what happened.
    let body = json!({"generation":attempt["generation"],"submission_id":integration["submission_id"],"publication_state":"uncertain","observed_target_revision":BASE,"result_revision":RESULT,"result_tree":RESULT_TREE,"check_job_ids":[],"summary":"connection lost during push"});
    let path = activity_path(&p, &integration, "integration-result");
    let (status, v) = f.call(&f.c, "POST", &path, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_cancel_refused(&f, &p, &t, "publication_unknown").await;
    // A moved target does not settle whether the change landed.
    let body = json!({"submission_id":integration["submission_id"],"disposition":"target_moved","observed_target_revision":CANDIDATE,"observed_target_tree":TREE,"evidence":"target holds another commit"});
    let path = activity_path(&p, &integration, "publication-reconciliation");
    let (status, v) = f.call(&f.admin, "POST", &path, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_cancel_refused(&f, &p, &t, "publication_unknown").await;

    // The integrator holds push authority, also after a human reopen.
    let (p, t, integration, i) = integrator_task(&f, "cancel-authority").await;
    let submission = integration["submission_id"].clone();
    let result = authorized(&f, &i, &p, &submission, T0).await;
    assert_cancel_refused(&f, &p, &t, "publication_unknown").await;
    let path = format!(
        "/api/v1/projects/{p}/tasks/{}/workflow/reopen",
        t["id"].as_str().unwrap()
    );
    let body = json!({"submission_id":submission,"reason":"Stop this"});
    let (status, v) = f.call(&f.admin, "POST", &path, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_cancel_refused(&f, &p, &t, "publication_unknown").await;
    let (status, v) = observe(&f, &i, &p, &result, T0, "equal_t0").await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = cancel(&f, &f.admin, &p, &t).await;
    assert_eq!(status, StatusCode::OK, "{v}");
}

#[tokio::test]
async fn a_review_claim_racing_a_cancel_has_exactly_one_winner() {
    let f = Fixture::new().await;
    let p = f
        .project("cancel-race", "https://example.test/cancel-race.git")
        .await;
    f.ack(&f.b, &p, 1).await;
    for round in 0..8 {
        let (t, submitted) = waiting_review(&f, &p, &format!("Race {round}")).await;
        let review = activity(&submitted, "agent_review");
        let revision = fresh_task(&f, &p, &t).await["revision"].clone();
        let claim_path = activity_path(&p, review, "claim");
        let claim_body = json!({"expected_submission_id":review["submission_id"],"expected_project_policy_revision":1,"expected_workflow_policy_revision":0});
        let cancel_path = format!(
            "/api/v1/projects/{p}/tasks/{}/cancel",
            t["id"].as_str().unwrap()
        );
        let cancel_body = json!({"expected_revision":revision,"reason":"not needed"});
        let ((claimed, claim), (canceled, cancel)) = tokio::join!(
            f.call(&f.b, "POST", &claim_path, claim_body),
            f.call(&f.admin, "POST", &cancel_path, cancel_body),
        );
        let states = activity_states(&f, &t).await;
        if claimed == StatusCode::OK {
            assert_eq!(canceled, StatusCode::CONFLICT, "{cancel}");
            assert_eq!(cancel["error"]["details"]["cause"], "activity_claimed");
            assert_eq!(states[0].1, "active");
        } else {
            assert_eq!(claimed, StatusCode::CONFLICT, "{claim}");
            assert_eq!(canceled, StatusCode::OK, "{cancel}");
            assert_eq!(states[0].1, "canceled");
        }
    }
}

#[tokio::test]
async fn cancel_of_a_waiting_task_keeps_the_actor_rules() {
    let f = Fixture::new().await;
    let p = f
        .project("cancel-actors", "https://example.test/cancel-actors.git")
        .await;
    // An agent may cancel an agent-origin task, the author's included.
    let (t, _) = waiting_review(&f, &p, "Agent origin").await;
    sqlx::query("UPDATE tasks SET origin='agent' WHERE id=?")
        .bind(t["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();
    let (status, v) = cancel(&f, &f.c, &p, &t).await;
    assert_eq!(status, StatusCode::OK, "{v}");

    // A human-origin task needs the human, or the delegation.
    let (t, _) = waiting_review(&f, &p, "Human origin").await;
    let (status, v) = cancel(&f, &f.c, &p, &t).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{v}");
    assert_eq!(v["error"]["details"]["gate"], "task_cancel", "{v}");
    assert_eq!(activity_states(&f, &t).await[0].1, "queued");
    let change = json!({"expected_revision":1,"review_mode":"agent","recovery_mode":"agent","lease_seconds":600,"rules":"","agent_rule_editing":true,"automatic_integration":true});
    let path = format!("/api/v1/projects/{p}/policy");
    let (status, v) = f.call(&f.admin, "PATCH", &path, change).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = cancel(&f, &f.c, &p, &t).await;
    assert_eq!(status, StatusCode::OK, "{v}");

    // A revert under review: the reverted work's author is not independent;
    // another agent cancels it.
    let (p, t, result, i) = published_subject(&f, "cancel-revert").await;
    let revert = reverted(&f, &f.b, &p, &result, ("defect", json!("tip fails"))).await;
    let body = candidate_body(R, &candidate(0xfeed));
    let (status, v) = revert_candidate(&f, &i, &p, &revert, body).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    let (status, v) = cancel(&f, &f.a, &p, &revert).await;
    let expected = (StatusCode::CONFLICT, json!("revert_author_conflict"));
    assert_eq!(refusal(status, &v), expected, "{v}");
    assert!(
        activity_states(&f, &revert)
            .await
            .iter()
            .all(|a| a.1 == "queued")
    );
    let (status, v) = cancel(&f, &f.c, &p, &revert).await;
    assert_eq!(status, StatusCode::OK, "{v}");
    assert_eq!(fresh_task(&f, &p, &t).await["reverted_by"], Value::Null);
    assert_eq!(integrator_queue(&f, &i, &p).await["reverts"], json!([]));
    assert!(
        activity_states(&f, &revert)
            .await
            .iter()
            .all(|a| a.1 == "canceled")
    );
}
