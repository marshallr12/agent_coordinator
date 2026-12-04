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
use serde_json::{Value, json};
use sqlx::Row;
use tower::ServiceExt;
use uuid::Uuid;

const SITHBIT_REVISION: &str = "20368b6fdb8c457cd822480f44c509253b9ea385";
const SUBMISSION_REVISION: &str = "bbbdf8b6dbeee80ff0d1b87afaf5a91597c953c9";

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
            database_path: dir.path().join("imports.sqlite3"),
            public_origin: "http://127.0.0.1:8080".into(),
            allow_insecure_loopback: true,
            ..Config::default()
        })
        .await
        .unwrap();
        let token = secret();
        let principal = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO principals(id,name,kind,role,password_hash,created_at) VALUES(?,?,'human','admin','unused',?)")
            .bind(&principal).bind(format!("import-admin-{principal}")).bind(state.now()).execute(&state.pool).await.unwrap();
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

    async fn call_with_key(
        &self,
        method: &str,
        path: &str,
        key: &str,
        body: Value,
    ) -> (StatusCode, Value) {
        let response = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .method(method)
                    .uri(path)
                    .header("content-type", "application/json")
                    .header("idempotency-key", key)
                    .header("cookie", format!("coordinator_local={}", self.token))
                    .header("origin", "http://127.0.0.1:8080")
                    .header(
                        "x-csrf-token",
                        digest(&format!("coordinator-browser-csrf-v1:{}", self.token)),
                    )
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        let status = response.status();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap())
    }

    async fn call(&self, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        self.call_with_key(method, path, &Uuid::new_v4().to_string(), body)
            .await
    }

    async fn project(&self, name: &str) -> String {
        let (status,value)=self.call("POST","/api/v1/projects",json!({"name":name,"repository_url":format!("https://example.test/{name}.git"),"target_branch":"main"})).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        value["data"]["id"].as_str().unwrap().to_owned()
    }

    fn source(&self, context: &str) -> Value {
        self.source_at(context, SITHBIT_REVISION, "development")
    }

    fn source_at(&self, context: &str, revision: &str, branch: &str) -> Value {
        json!({"context":context,"git_revision":revision,"observed_at":"2026-09-09T20:00:00-04:00","branch":branch,"environment":"audited-read-only"})
    }

    async fn preview(&self, project: &str, source: Value, chunks: Value, mappings: Value) -> Value {
        let (status, value) = self
            .call(
                "POST",
                &format!("/api/v1/projects/{project}/imports/preview"),
                json!({"source":source,"chunks":chunks,"historical_mappings":mappings}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        value["data"].clone()
    }

    async fn apply(&self, project: &str, preview: &Value, key: &str) -> (StatusCode, Value) {
        self.call_with_key("POST",&format!("/api/v1/projects/{project}/imports/{}/apply",preview["id"].as_str().unwrap()),key,json!({"preview_digest":preview["digest"],"expected_project_event_revision":preview["project_event_revision"]})).await
    }
}

#[tokio::test]
async fn audited_historical_prose_is_never_eligible_and_missing_links_are_reported() {
    let f = Fixture::new().await;
    let project = f.project("audited-history").await;
    let sithbit = include_str!("fixtures/imports/sithbit-item-26.md");
    let submission = include_str!("fixtures/imports/submission-resume.md");
    let handoff = include_str!("fixtures/imports/submission-branch-handoff.md");
    let sithbit_preview=f.preview(&project,f.source_at("sithbit",SITHBIT_REVISION,"development"),json!([
        {"path":"BACKLOG.md","markdown":sithbit}
    ]),json!([
        {"path":"BACKLOG.md","section_identity":"Longer-horizon backlog / Item 26 closure record","title":"Item 26 Lockbox v2 closure","disposition":"closed","evidence":"Audited at SithBit 20368b6f; do-not-requeue closure and ancestor evidence."}
    ])).await;
    assert_eq!(sithbit_preview["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        sithbit_preview["unresolved_links"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        f.apply(&project, &sithbit_preview, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::OK
    );

    let submission_preview=f.preview(&project,f.source_at("submission",SUBMISSION_REVISION,"main"),json!([
        {"path":"context/RESUME.md","markdown":submission},
        {"path":"EmarsModern/docs/document-scripts/BUILDING-GROUP-MIGRATION-HANDOFF.md","markdown":handoff}
    ]),json!([
        {"path":"context/RESUME.md","section_identity":"eMARS Migration Resume Handoff / Completion State","title":"Stale July 20 resume state","disposition":"superseded","evidence":"Later audited merges supersede the historical resume prose."},
        {"path":"EmarsModern/docs/document-scripts/BUILDING-GROUP-MIGRATION-HANDOFF.md","section_identity":"Legacy document-script migration verification record / Status","title":"Historical feature-branch permission","disposition":"rejected","evidence":"Historical branch scope is not current merge authority."}
    ])).await;
    assert_eq!(submission_preview["items"].as_array().unwrap().len(), 2);
    assert!(
        submission_preview["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["record_kind"] == "historical")
    );
    assert_eq!(
        submission_preview["unresolved_links"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let key = Uuid::new_v4().to_string();
    let (status, applied) = f.apply(&project, &submission_preview, &key).await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let eligible: i64 = sqlx::query_scalar("SELECT count(*) FROM tasks WHERE project_id=?")
        .bind(&project)
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(eligible, 0);
    let searchable: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM knowledge_search WHERE source_project_id=? AND knowledge_search MATCH 'Lockbox OR stale OR branch'",
    )
    .bind(&project)
    .fetch_one(&f.state.pool)
    .await
    .unwrap();
    assert_eq!(searchable, 3);
    let (_, replayed) = f.apply(&project, &submission_preview, &key).await;
    assert_eq!(applied["data"], replayed["data"]);
}

#[tokio::test]
async fn stale_apply_is_rejected_and_checked_item_records_durable_closure() {
    let f = Fixture::new().await;
    let project = f.project("stale-preview").await;
    let preview=f.preview(&project,f.source("repo-a"),json!([{"path":"TASKS.md","markdown":"# Release\n\n- [x] Ship guarded importer <!-- coordinator-id: ship-importer -->\n"}]),json!([])).await;
    let (read_status, read_preview) = f
        .call(
            "GET",
            &format!(
                "/api/v1/projects/{project}/imports/{}",
                preview["id"].as_str().unwrap()
            ),
            json!({}),
        )
        .await;
    assert_eq!(read_status, StatusCode::OK, "{read_preview}");
    assert_eq!(read_preview["data"]["digest"], preview["digest"]);
    let (created_status,_)=f.call("POST",&format!("/api/v1/projects/{project}/tasks"),json!({"title":"Concurrent service task","description":"changes project event revision","acceptance_criteria":["recorded"],"kind":"general","priority":2,"depends_on":[],"planned":true})).await;
    assert_eq!(created_status, StatusCode::OK);
    let (status, stale) = f
        .apply(&project, &preview, &Uuid::new_v4().to_string())
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{stale}");
    assert_eq!(stale["error"]["code"], "stale_import_preview");

    let fresh=f.preview(&project,f.source("repo-a"),json!([{"path":"TASKS.md","markdown":"# Release\n\n- [x] Ship guarded importer <!-- coordinator-id: ship-importer -->\n"}]),json!([])).await;
    let (status, applied) = f.apply(&project, &fresh, &Uuid::new_v4().to_string()).await;
    assert_eq!(status, StatusCode::OK, "{applied}");
    let row=sqlx::query("SELECT t.lifecycle,ir.closure_provenance_json FROM import_records ir JOIN tasks t ON t.id=ir.task_id WHERE ir.project_id=?")
        .bind(&project).fetch_one(&f.state.pool).await.unwrap();
    assert_eq!(row.get::<String, _>("lifecycle"), "done");
    assert!(
        row.get::<Option<String>, _>("closure_provenance_json")
            .unwrap()
            .contains(SITHBIT_REVISION)
    );
    let (export_status, exported) = f
        .call(
            "GET",
            &format!("/api/v1/projects/{project}/exports?limit=200"),
            json!({}),
        )
        .await;
    assert_eq!(export_status, StatusCode::OK, "{exported}");
    let markdown = exported["data"]["markdown"].as_str().unwrap();
    assert!(markdown.contains(SITHBIT_REVISION));
    assert!(markdown.contains(fresh["items"][0]["stable_identity"].as_str().unwrap()));
}

#[tokio::test]
async fn duplicate_implicit_checklist_identity_is_a_blocking_conflict() {
    let f = Fixture::new().await;
    let project = f.project("ambiguous-checklist").await;
    let preview = f
        .preview(
            &project,
            f.source("ambiguous"),
            json!([{
                "path":"BACKLOG.md",
                "markdown":"# Later\n- [ ] Item 26\n- [ ] Item 26\n"
            }]),
            json!([]),
        )
        .await;
    assert!(
        preview["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|conflict| {
                conflict["code"] == "ambiguous_source_identity" && conflict["blocking"] == true
            })
    );
    let (status, value) = f
        .apply(&project, &preview, &Uuid::new_v4().to_string())
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(value["error"]["code"], "import_conflicts");
}

#[tokio::test]
async fn historical_reimport_advances_projection_and_search_without_shape_drift() {
    let f = Fixture::new().await;
    let project = f.project("historical-correction").await;
    let chunks = json!([{
        "path":"HISTORY.md",
        "markdown":"# Retrospective\nThe prose is historical evidence only.\n"
    }]);
    let first = f
        .preview(
            &project,
            f.source("historical-correction"),
            chunks.clone(),
            json!([{
                "path":"HISTORY.md",
                "section_identity":"Retrospective / Finding",
                "title":"Corrected historical finding",
                "disposition":"closed",
                "evidence":"obsoleteuniqueterm was the first evidence"
            }]),
        )
        .await;
    assert_eq!(
        f.apply(&project, &first, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::OK
    );
    let second = f
        .preview(
            &project,
            f.source("historical-correction"),
            chunks,
            json!([{
                "path":"HISTORY.md",
                "section_identity":"Retrospective / Finding",
                "title":"Corrected historical finding",
                "disposition":"rejected",
                "evidence":"replacementuniqueterm is the corrected evidence"
            }]),
        )
        .await;
    let (status, value) = f
        .apply(&project, &second, &Uuid::new_v4().to_string())
        .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let row = sqlx::query("SELECT current_revision,kind,scope_json,provenance_json FROM knowledge_records WHERE source_project_id=?")
        .bind(&project).fetch_one(&f.state.pool).await.unwrap();
    assert_eq!(row.get::<i64, _>("current_revision"), 2);
    assert_eq!(row.get::<String, _>("kind"), "fact");
    assert_eq!(
        serde_json::from_str::<Value>(&row.get::<String, _>("scope_json")).unwrap(),
        json!({"task_ids":[],"components":[],"environments":[],"versions":[]})
    );
    let provenance =
        serde_json::from_str::<Value>(&row.get::<String, _>("provenance_json")).unwrap();
    assert_eq!(
        provenance
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect::<std::collections::BTreeSet<_>>(),
        [
            "source_submission_id",
            "source_task_id",
            "source_uri",
            "summary"
        ]
        .into_iter()
        .map(str::to_owned)
        .collect()
    );
    let current: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM knowledge_search WHERE source_project_id=? AND knowledge_search MATCH 'replacementuniqueterm'",
    )
    .bind(&project).fetch_one(&f.state.pool).await.unwrap();
    let obsolete: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM knowledge_search WHERE source_project_id=? AND knowledge_search MATCH 'obsoleteuniqueterm'",
    )
    .bind(&project).fetch_one(&f.state.pool).await.unwrap();
    assert_eq!((current, obsolete), (1, 0));
    let knowledge_id: String =
        sqlx::query_scalar("SELECT knowledge_id FROM import_records WHERE project_id=?")
            .bind(&project)
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    let (correction_status, correction) = f
        .call(
            "PATCH",
            &format!("/api/v1/projects/{project}/knowledge/{knowledge_id}"),
            json!({
                "expected_revision":2,
                "title":"Corrected historical finding",
                "body":"Operator-attributed correction after import",
                "status":"validated",
                "scope":serde_json::from_str::<Value>(&row.get::<String,_>("scope_json")).unwrap(),
                "tags":["imported","historical","corrected"],
                "applicability":"Historical evidence only; this record is not task, policy, hook, or execution authority.",
                "provenance":provenance,
                "superseded_by_id":null
            }),
        )
        .await;
    assert_eq!(correction_status, StatusCode::OK, "{correction}");
    assert_eq!(correction["data"]["revision"], 3);
}

#[tokio::test]
async fn reimport_never_reopens_closed_item_and_preserves_newer_service_edit() {
    let f = Fixture::new().await;
    let project = f.project("reimport").await;
    let closed=f.preview(&project,f.source("repo-b"),json!([{"path":"TASKS.md","markdown":"# Stable\n- [x] Original title <!-- coordinator-id: durable-item -->"}]),json!([])).await;
    assert_eq!(
        f.apply(&project, &closed, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::OK
    );
    let task_id: String =
        sqlx::query_scalar("SELECT task_id FROM import_records WHERE project_id=?")
            .bind(&project)
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    let unchecked=f.preview(&project,f.source("repo-b"),json!([{"path":"TASKS.md","markdown":"# Stable\n- [ ] Renamed source title <!-- coordinator-id: durable-item -->"}]),json!([])).await;
    assert_eq!(
        f.apply(&project, &unchecked, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::OK
    );
    let task = sqlx::query("SELECT lifecycle,title,revision FROM tasks WHERE id=?")
        .bind(&task_id)
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(task.get::<String, _>("lifecycle"), "done");
    assert_eq!(task.get::<String, _>("title"), "Renamed source title");

    sqlx::query("UPDATE tasks SET title='Service-owned title',revision=revision+1 WHERE id=?")
        .bind(&task_id)
        .execute(&f.state.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO events(project_id,actor_id,kind,record_id,data_json,created_at) VALUES(?,?,'test.service_edit',?,'{}',?)")
        .bind(&project).bind(&f.principal).bind(&task_id).bind(f.state.now()).execute(&f.state.pool).await.unwrap();
    let changed=f.preview(&project,f.source("repo-b"),json!([{"path":"TASKS.md","markdown":"# Stable\n- [x] Source overwrites nothing <!-- coordinator-id: durable-item -->"}]),json!([])).await;
    assert!(
        changed["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["code"] == "newer_service_state")
    );
    assert_eq!(
        f.apply(&project, &changed, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::OK
    );
    let task = sqlx::query("SELECT lifecycle,title FROM tasks WHERE id=?")
        .bind(&task_id)
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(task.get::<String, _>("lifecycle"), "done");
    assert_eq!(task.get::<String, _>("title"), "Service-owned title");
}

#[tokio::test]
async fn checked_reimport_cannot_complete_a_task_with_attempt_history() {
    let f = Fixture::new().await;
    let project = f.project("live-imported-task").await;
    let planned=f.preview(&project,f.source("repo-live"),json!([{"path":"TASKS.md","markdown":"# Work\n- [ ] Work in service <!-- coordinator-id: live-item -->"}]),json!([])).await;
    assert_eq!(
        f.apply(&project, &planned, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::OK
    );
    let task_id: String = sqlx::query_scalar(
        "SELECT task_id FROM import_records WHERE project_id=? AND stable_identity=?",
    )
    .bind(&project)
    .bind(planned["items"][0]["stable_identity"].as_str().unwrap())
    .fetch_one(&f.state.pool)
    .await
    .unwrap();
    let session: String =
        sqlx::query_scalar("SELECT id FROM browser_sessions WHERE principal_id=?")
            .bind(&f.principal)
            .fetch_one(&f.state.pool)
            .await
            .unwrap();
    let attempt = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO attempts(id,project_id,task_id,owner_id,session_id,generation,state,mode,expires_at,last_heartbeat_at,last_progress_at,created_at,task_revision,policy_revision) VALUES(?,?,?,?,?,1,'active','work',?,?,?,?,1,1)")
        .bind(&attempt).bind(&project).bind(&task_id).bind(&f.principal).bind(session)
        .bind(f.state.now()+60_000).bind(f.state.now()).bind(f.state.now()).bind(f.state.now())
        .execute(&f.state.pool).await.unwrap();
    sqlx::query("UPDATE tasks SET lifecycle='open',generation=1,current_attempt_id=? WHERE id=?")
        .bind(&attempt)
        .bind(&task_id)
        .execute(&f.state.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO events(project_id,actor_id,kind,record_id,data_json,created_at) VALUES(?,?,'test.attempt_started',?,'{}',?)")
        .bind(&project).bind(&f.principal).bind(&task_id).bind(f.state.now()).execute(&f.state.pool).await.unwrap();

    let checked=f.preview(&project,f.source("repo-live"),json!([{"path":"TASKS.md","markdown":"# Work\n- [x] Work in service <!-- coordinator-id: live-item -->"}]),json!([])).await;
    assert!(
        checked["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|conflict| conflict["code"] == "newer_service_state")
    );
    assert_eq!(
        f.apply(&project, &checked, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::OK
    );
    let task = sqlx::query("SELECT lifecycle,current_attempt_id FROM tasks WHERE id=?")
        .bind(&task_id)
        .fetch_one(&f.state.pool)
        .await
        .unwrap();
    assert_eq!(task.get::<String, _>("lifecycle"), "open");
    assert_eq!(
        task.get::<Option<String>, _>("current_attempt_id")
            .as_deref(),
        Some(attempt.as_str())
    );
}

#[tokio::test]
async fn generated_projection_is_not_import_authority_and_export_cursor_is_snapshot_bound() {
    let f = Fixture::new().await;
    let project = f.project("exports").await;
    let (seeded, seeded_task) = f.call("POST",&format!("/api/v1/projects/{project}/tasks"),json!({"title":"Initial exported task","description":"","acceptance_criteria":["exists"],"kind":"general","priority":2,"depends_on":[],"planned":true})).await;
    assert_eq!(seeded, StatusCode::OK);
    let (status, first) = f
        .call(
            "GET",
            &format!("/api/v1/projects/{project}/exports?limit=1"),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{first}");
    assert_eq!(first["data"]["generated"], true);
    let generated = first["data"]["markdown"].as_str().unwrap();
    let (complete_status, complete) = f
        .call(
            "GET",
            &format!("/api/v1/projects/{project}/exports?limit=200"),
            json!({}),
        )
        .await;
    assert_eq!(complete_status, StatusCode::OK, "{complete}");
    assert!(
        complete["data"]["markdown"]
            .as_str()
            .unwrap()
            .contains(seeded_task["data"]["id"].as_str().unwrap())
    );
    let preview = f
        .preview(
            &project,
            f.source("generated"),
            json!([{"path":"EXPORT.md","markdown":generated}]),
            json!([]),
        )
        .await;
    assert!(
        preview["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["code"] == "generated_projection" && c["blocking"] == true)
    );
    assert_eq!(
        f.apply(&project, &preview, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::CONFLICT
    );

    let cursor = first["data"]["next_cursor"].as_str().unwrap();
    let (created,_)=f.call("POST",&format!("/api/v1/projects/{project}/tasks"),json!({"title":"Changes export snapshot","description":"","acceptance_criteria":["exists"],"kind":"general","priority":2,"depends_on":[],"planned":true})).await;
    assert_eq!(created, StatusCode::OK);
    let (status, value) = f
        .call(
            "GET",
            &format!("/api/v1/projects/{project}/exports?limit=1&cursor={cursor}"),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{value}");
    assert_eq!(value["error"]["code"], "export_snapshot_changed");
}

#[tokio::test]
async fn export_pages_are_byte_bounded_without_truncating_records() {
    let f = Fixture::new().await;
    let project = f.project("bounded-exports").await;
    let description = "full authoritative handoff content ".repeat(120);
    assert!(description.len() > 3_000);
    for index in 0..40 {
        let (status, value) = f
            .call(
                "POST",
                &format!("/api/v1/projects/{project}/tasks"),
                json!({
                    "title":format!("Large exported task {index:03}"),
                    "description":description,
                    "acceptance_criteria":["exists"],
                    "kind":"general",
                    "priority":2,
                    "depends_on":[],
                    "planned":true
                }),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{value}");
    }
    let (status, page) = f
        .call(
            "GET",
            &format!("/api/v1/projects/{project}/exports?limit=200"),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert!(serde_json::to_vec(&page).unwrap().len() <= 256 * 1024);
    let records = page["data"]["records"].as_array().unwrap();
    assert!(!records.is_empty());
    let task_records: Vec<_> = records
        .iter()
        .filter(|record| record["kind"] == "task")
        .collect();
    assert!(!task_records.is_empty());
    assert!(
        task_records
            .iter()
            .all(|record| record["body"] == description)
    );
    assert!(page["data"]["next_cursor"].is_string());
    assert_eq!(page["data"]["page_complete"], false);
    assert_eq!(page["data"]["omissions"], json!([]));
}

fn item_task(
    f: &Fixture,
    project: &str,
    identity: &str,
) -> impl std::future::Future<Output = sqlx::sqlite::SqliteRow> {
    let query = sqlx::query("SELECT t.id,t.kind,t.description,t.acceptance_json,t.title,t.priority,t.revision FROM import_records ir JOIN tasks t ON t.id=ir.task_id WHERE ir.project_id=? AND ir.stable_identity=?")
        .bind(project.to_owned())
        .bind(identity.to_owned());
    let pool = f.state.pool.clone();
    async move { query.fetch_one(&pool).await.unwrap() }
}

#[tokio::test]
async fn detail_block_sets_kind_description_and_criteria_and_reimport_updates_untouched_task() {
    let f = Fixture::new().await;
    let project = f.project("detail-block").await;
    let markdown = "# Work\n- [ ] Detailed item\n  ```coordinator-task\n  kind: code\n  description: First line.\n  - not a criterion here\n\n  Second paragraph with <b>html</b>.\n  acceptance:\n  - First criterion\n  - Second criterion\n  ```\n- [ ] Plain item\n    - [ ] Indented separate item\n";
    let preview = f
        .preview(
            &project,
            f.source("detail"),
            json!([{"path":"TASKS.md","markdown":markdown}]),
            json!([]),
        )
        .await;
    assert!(
        preview["conflicts"].as_array().unwrap().is_empty(),
        "{preview}"
    );
    let items = preview["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["title"], "Detailed item");
    assert_eq!(items[0]["kind"], "code");
    assert_eq!(
        items[0]["description"],
        "First line.\n- not a criterion here\n\nSecond paragraph with <b>html</b>."
    );
    assert_eq!(
        items[0]["acceptance_criteria"],
        json!(["First criterion", "Second criterion"])
    );
    for plain in &items[1..] {
        assert!(plain.get("kind").is_none() && plain.get("description").is_none());
        assert!(plain.get("acceptance_criteria").is_none());
    }
    assert_eq!(items[2]["title"], "Indented separate item");
    assert_eq!(
        f.apply(&project, &preview, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::OK
    );
    let detailed = item_task(&f, &project, items[0]["stable_identity"].as_str().unwrap()).await;
    assert_eq!(detailed.get::<String, _>("kind"), "code");
    let description = detailed.get::<String, _>("description");
    assert!(
        description.starts_with("Imported from TASKS.md at "),
        "{description}"
    );
    assert!(description.ends_with(
        "\n\nFirst line.\n- not a criterion here\n\nSecond paragraph with <b>html</b>."
    ));
    assert_eq!(
        serde_json::from_str::<Value>(&detailed.get::<String, _>("acceptance_json")).unwrap(),
        json!(["First criterion", "Second criterion"])
    );
    let plain = item_task(&f, &project, items[1]["stable_identity"].as_str().unwrap()).await;
    assert_eq!(plain.get::<String, _>("kind"), "general");
    assert_eq!(plain.get::<i64, _>("priority"), 2);
    assert_eq!(
        serde_json::from_str::<Value>(&plain.get::<String, _>("acceptance_json")).unwrap(),
        json!(["Imported checklist item remains traceable to TASKS.md / Work."])
    );

    // Reimport with changed details updates the untouched task.
    let changed = markdown
        .replace("kind: code", "kind: general")
        .replace("First criterion", "Changed criterion")
        .replace("First line.", "Changed line.");
    let again = f
        .preview(
            &project,
            f.source("detail"),
            json!([{"path":"TASKS.md","markdown":changed}]),
            json!([]),
        )
        .await;
    assert!(again["conflicts"].as_array().unwrap().is_empty(), "{again}");
    assert_eq!(
        f.apply(&project, &again, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::OK
    );
    let updated = item_task(&f, &project, items[0]["stable_identity"].as_str().unwrap()).await;
    assert_eq!(updated.get::<String, _>("kind"), "general");
    assert!(
        updated
            .get::<String, _>("description")
            .contains("Changed line.")
    );
    assert!(
        updated
            .get::<String, _>("acceptance_json")
            .contains("Changed criterion")
    );
    assert!(updated.get::<i64, _>("revision") > detailed.get::<i64, _>("revision"));
    // An unchanged reimport does not bump the task revision.
    let same = f
        .preview(
            &project,
            f.source("detail"),
            json!([{"path":"TASKS.md","markdown":changed}]),
            json!([]),
        )
        .await;
    assert_eq!(
        f.apply(&project, &same, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::OK
    );
    let unchanged = item_task(&f, &project, items[0]["stable_identity"].as_str().unwrap()).await;
    assert_eq!(
        unchanged.get::<i64, _>("revision"),
        updated.get::<i64, _>("revision")
    );
    // An item without a block leaves details untouched.
    let bare = changed.replace(
        &changed
            [changed.find("  ```coordinator-task").unwrap()..changed.find("- [ ] Plain").unwrap()],
        "",
    );
    let bare = f
        .preview(
            &project,
            f.source("detail"),
            json!([{"path":"TASKS.md","markdown":bare}]),
            json!([]),
        )
        .await;
    assert_eq!(
        f.apply(&project, &bare, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::OK
    );
    let kept = item_task(&f, &project, items[0]["stable_identity"].as_str().unwrap()).await;
    assert_eq!(
        kept.get::<i64, _>("revision"),
        updated.get::<i64, _>("revision")
    );
    assert_eq!(kept.get::<String, _>("kind"), "general");

    // A service edit makes the task newer: the details are preserved and reported.
    let task_id = kept.get::<String, _>("id");
    sqlx::query("UPDATE tasks SET description='Edited in service',revision=revision+1 WHERE id=?")
        .bind(&task_id)
        .execute(&f.state.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO events(project_id,actor_id,kind,record_id,data_json,created_at) VALUES(?,?,'test.service_edit',?,'{}',?)")
        .bind(&project).bind(&f.principal).bind(&task_id).bind(f.state.now()).execute(&f.state.pool).await.unwrap();
    let newer = changed.replace("Changed line.", "Source moved on.");
    let newer = f
        .preview(
            &project,
            f.source("detail"),
            json!([{"path":"TASKS.md","markdown":newer}]),
            json!([]),
        )
        .await;
    assert!(
        newer["conflicts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["code"] == "newer_service_state")
    );
    assert_eq!(
        f.apply(&project, &newer, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::OK
    );
    let preserved = item_task(&f, &project, items[0]["stable_identity"].as_str().unwrap()).await;
    assert_eq!(
        preserved.get::<String, _>("description"),
        "Edited in service"
    );
}

#[tokio::test]
async fn malformed_or_oversized_detail_blocks_block_apply() {
    let f = Fixture::new().await;
    let project = f.project("bad-blocks").await;
    let long_criterion = "x".repeat(2049);
    let many = (0..101).map(|n| format!("- c{n}\n")).collect::<String>();
    let big = "y".repeat(32769);
    let cases = [
        "- [ ] Item\n```coordinator-task\nkind: code\n".to_owned(),
        "- [ ] Item\n```coordinator-task\npriority: 1\n```\n".to_owned(),
        "- [ ] Item\n```coordinator-task\nkind: urgent\n```\n".to_owned(),
        "- [ ] Item\n```coordinator-task\nkind: code\nkind: code\n```\n".to_owned(),
        "- [ ] Item\n```coordinator-task\nacceptance:\n```\n".to_owned(),
        "- [ ] Item\n```coordinator-task\nacceptance:\nnot a bullet\n```\n".to_owned(),
        format!("- [ ] Item\n```coordinator-task\nacceptance:\n- {long_criterion}\n```\n"),
        format!("- [ ] Item\n```coordinator-task\nacceptance:\n{many}```\n"),
        format!("- [ ] Item\n```coordinator-task\ndescription: {big}\n```\n"),
    ];
    for markdown in cases {
        let preview = f
            .preview(
                &project,
                f.source("bad"),
                json!([{"path":"TASKS.md","markdown":markdown}]),
                json!([]),
            )
            .await;
        let conflicts = preview["conflicts"].as_array().unwrap();
        assert!(
            conflicts
                .iter()
                .any(|c| c["code"] == "invalid_checklist_item" && c["blocking"] == true),
            "{markdown:.80}: {preview}"
        );
        assert_eq!(
            f.apply(&project, &preview, &Uuid::new_v4().to_string())
                .await
                .0,
            StatusCode::CONFLICT
        );
    }
}

#[tokio::test]
async fn block_lines_are_never_headings_anchors_or_items_and_old_previews_load() {
    let f = Fixture::new().await;
    let project = f.project("block-lines").await;
    let markdown = "# Top\n- [ ] One\n```coordinator-task\ndescription: # Not a heading\n- [ ] not an item <!-- coordinator-id: nope -->\n```\n- [ ] Two\n";
    let preview = f
        .preview(
            &project,
            f.source("lines"),
            json!([{"path":"TASKS.md","markdown":markdown}]),
            json!([]),
        )
        .await;
    assert!(
        preview["conflicts"].as_array().unwrap().is_empty(),
        "{preview}"
    );
    let items = preview["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items.iter().all(|item| item["section_identity"] == "Top"));
    assert_eq!(
        items[0]["description"],
        "# Not a heading\n- [ ] not an item <!-- coordinator-id: nope -->"
    );
    // A preview stored before the change has no new fields and still loads and applies.
    let legacy: Vec<Value> = items
        .iter()
        .map(|item| {
            let mut item = item.clone();
            for key in ["kind", "description", "acceptance_criteria"] {
                item.as_object_mut().unwrap().remove(key);
            }
            item
        })
        .collect();
    sqlx::query("UPDATE import_previews SET items_json=? WHERE id=?")
        .bind(serde_json::to_string(&legacy).unwrap())
        .bind(preview["id"].as_str().unwrap())
        .execute(&f.state.pool)
        .await
        .unwrap();
    let (status, loaded) = f
        .call(
            "GET",
            &format!(
                "/api/v1/projects/{project}/imports/{}",
                preview["id"].as_str().unwrap()
            ),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{loaded}");
    assert_eq!(
        f.apply(&project, &preview, &Uuid::new_v4().to_string())
            .await
            .0,
        StatusCode::OK
    );
    let task = item_task(&f, &project, items[0]["stable_identity"].as_str().unwrap()).await;
    assert_eq!(task.get::<String, _>("kind"), "general");
}
