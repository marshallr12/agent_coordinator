use axum::{
    body::Body,
    extract::FromRequestParts,
    http::{HeaderMap, Request, StatusCode},
};
use coordinator_server::{
    auth::{Auth, digest, init_admin, secret},
    router,
    state::{AppState, Clock, Config},
};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use sqlx::Row;
use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};
use tower::ServiceExt;

const ORIGIN: &str = "https://coordinator.example.test";
const PASSWORD: &str = "a lengthy test-only administrator password";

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
    clock: Arc<TestClock>,
    _dir: tempfile::TempDir,
}
impl Fixture {
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            database_path: dir.path().join("test.sqlite3"),
            public_origin: ORIGIN.into(),
            ..Config::default()
        };
        let mut state = AppState::open(config).await.unwrap();
        let clock = Arc::new(TestClock(AtomicI64::new(1_788_976_800_000)));
        state.clock = clock.clone();
        init_admin(&state, "admin", PASSWORD.into()).await.unwrap();
        Self {
            state,
            clock,
            _dir: dir,
        }
    }
    async fn call(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: Option<Value>,
    ) -> Reply {
        self.raw(
            method,
            path,
            headers,
            body.map(|value| value.to_string()).unwrap_or_default(),
        )
        .await
    }
    async fn raw(&self, method: &str, path: &str, headers: &[(&str, &str)], body: String) -> Reply {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-type", "application/json");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let result = router(self.state.clone())
            .oneshot(request.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = result.status();
        let headers = result.headers().clone();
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
        let body = serde_json::from_str(&text).unwrap_or(Value::Null);
        Reply {
            status,
            headers,
            body,
            text,
        }
    }
    async fn login(&self) -> Browser {
        let result = self
            .call(
                "POST",
                "/api/v1/auth/login",
                &[("origin", ORIGIN)],
                Some(json!({"username":"admin","password":PASSWORD})),
            )
            .await;
        result.ok();
        let set_cookie = result.headers["set-cookie"].to_str().unwrap();
        assert!(set_cookie.contains("Secure"));
        assert!(set_cookie.contains("HttpOnly"));
        assert!(set_cookie.contains("SameSite=Strict"));
        Browser {
            cookie: set_cookie.split(';').next().unwrap().into(),
            csrf: result.body["data"]["csrf_token"].as_str().unwrap().into(),
        }
    }
    async fn issue(&self, browser: &Browser, name: &str) -> (String, String) {
        let result = self
            .call(
                "POST",
                "/api/v1/admin/agents",
                &browser.headers(name),
                Some(json!({"name":name})),
            )
            .await;
        result.ok();
        (
            result.body["data"]["token"].as_str().unwrap().into(),
            result.body["data"]["credential_id"]
                .as_str()
                .unwrap()
                .into(),
        )
    }
    async fn register(&self, token: &str, session: &str, proof: &str, key: &str) -> Reply {
        self.call("POST", "/api/v1/sessions", &[("authorization", &format!("Bearer {token}")), ("x-coordinator-session-proof", proof), ("idempotency-key", key)], Some(json!({"session_id":session,"workstation_id":"workstation-1","harness":"test-harness","capabilities":["code"]}))).await
    }
}
struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    body: Value,
    text: String,
}
impl Reply {
    fn ok(&self) {
        assert_eq!(self.status, StatusCode::OK, "{}", self.text);
    }
    fn error(&self, status: StatusCode, code: &str) {
        assert_eq!(self.status, status, "{}", self.text);
        assert_eq!(self.body["error"]["code"], code, "{}", self.text);
        assert!(self.body["request_id"].is_string());
        assert!(self.body["server_time"].is_string());
    }
}
struct Browser {
    cookie: String,
    csrf: String,
}
impl Browser {
    fn headers<'a>(&'a self, key: &'a str) -> Vec<(&'a str, &'a str)> {
        vec![
            ("cookie", &self.cookie),
            ("origin", ORIGIN),
            ("x-csrf-token", &self.csrf),
            ("idempotency-key", key),
        ]
    }
}

/// Asserts that a document defers to the served cleanup instruction (naming its
/// source and saying it does not restate it) and contains none of its commands.
fn assert_points_to_served_cleanup(doc: &str, disclaimer: &str) {
    let doc = doc.split_whitespace().collect::<Vec<_>>().join(" ");
    assert!(doc.contains("WORKTREE_CLEANUP_INSTRUCTIONS"));
    assert!(doc.contains(disclaimer), "missing disclaimer: {disclaimer}");
    for restated in [
        "git worktree remove",
        "worktree list --porcelain",
        "recursive filesystem deletion",
        "force-with-lease",
        "update-ref",
        "merge-base --is-ancestor",
        "branch -d",
        "branch -D",
    ] {
        assert!(!doc.contains(restated), "doc restates cleanup: {restated}");
    }
}

#[tokio::test]
async fn anonymous_discovery_bootstraps_without_exposing_private_state() {
    let fixture = Fixture::new().await;
    let browser = fixture.login().await;
    let (token, credential_id) = fixture.issue(&browser, "private-workstation-marker").await;
    let discovery = fixture.call("GET", "/api/v1/info", &[], None).await;
    discovery.ok();
    assert_eq!(discovery.headers["cache-control"], "no-store");
    let data = &discovery.body["data"];
    assert_eq!(data["api_version"], "v1");
    assert_eq!(data["build"]["source_commit"].as_str().unwrap().len(), 40);
    assert_eq!(data["build"]["version"], env!("CARGO_PKG_VERSION"));
    assert_eq!(
        data["client_compatibility"]["required_protocol_versions"][0],
        "v1"
    );
    assert_eq!(
        data["client_compatibility"]["required_capabilities"][0],
        "durable_candidate_submission_fields"
    );
    assert_eq!(
        data["client_compatibility"]["compatible_client"]["source_commit"],
        data["build"]["source_commit"]
    );
    assert!(
        data["client_compatibility"]["compatible_client"]["source_repository"]
            .as_str()
            .unwrap()
            .starts_with("https://")
    );
    assert!(
        data["client_compatibility"]["compatible_client"]["verified_packages"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(
        data["client_compatibility"]["compatible_client"]["supported_targets"]
            .as_array()
            .unwrap()
            .contains(&json!("linux-aarch64"))
    );
    assert_eq!(data["agent_startup"]["schema_version"], 2);
    let guide = data["agent_startup"]["guide"].as_str().unwrap();
    assert_eq!(
        guide,
        include_str!("../../../book/src/docs/agent-startup.md")
    );
    let normalized_guide = guide.split_whitespace().collect::<Vec<_>>().join(" ");
    for required in [
        "credentials.toml",
        "SESSION_NAME",
        "claim --task",
        "checkpoint",
        "release",
        "Human",
        "CONTRIBUTING.md",
        "keep claiming eligible tasks in the",
        "same session after completing or submitting each task",
        "review request alone does not narrow the scope",
        "subagent returned its review result",
        "child final message as an intermediate event",
        "automatically re-prompt it",
        "service does not launch or wake agents",
        "Review before new implementation",
        "highest-priority eligible `agent_review`",
        "automatically create or reuse that stable review identity",
        "If no agent review is eligible",
        "coordinator_activity_claim",
        "Synchronize the checkout first",
        "git pull --ff-only",
        "recommend a `git fetch` and reconciliation",
    ] {
        assert!(
            normalized_guide
                .to_lowercase()
                .contains(&required.to_lowercase()),
            "missing bootstrap step: {required}"
        );
    }
    assert!(
        data["agent_startup"]["mcp"]["instructions"]
            .as_str()
            .unwrap()
            .contains(coordinator_server::discovery::CONTINUATION_INSTRUCTIONS)
    );
    assert!(
        data["agent_startup"]["mcp"]["instructions"]
            .as_str()
            .unwrap()
            .contains(coordinator_server::discovery::REVIEW_SELECTION_INSTRUCTIONS)
    );
    assert!(
        data["agent_startup"]["mcp"]["instructions"]
            .as_str()
            .unwrap()
            .contains(coordinator_server::discovery::TASK_ATTACHMENT_INSTRUCTIONS)
    );
    assert!(
        data["agent_startup"]["mcp"]["instructions"]
            .as_str()
            .unwrap()
            .contains(coordinator_server::discovery::WORKTREE_CLEANUP_INSTRUCTIONS)
    );
    assert!(
        data["agent_startup"]["mcp"]["instructions"]
            .as_str()
            .unwrap()
            .starts_with(coordinator_server::discovery::CHECKOUT_SYNC_INSTRUCTIONS)
    );
    let bootstrap = data["agent_startup"]["local_bootstrap"].as_str().unwrap();
    assert!(bootstrap.contains("git pull --ff-only") && bootstrap.contains("uncommitted changes"));
    assert_eq!(
        data["agent_startup"]["automatic_continuation"]["implicit_review_scope"],
        false
    );
    assert_eq!(
        data["agent_startup"]["automatic_continuation"]["subagent_result_is_terminal"],
        false
    );
    assert!(
        data["agent_startup"]["automatic_continuation"]["host_requirement"]
            .as_str()
            .unwrap()
            .contains("automatically re-prompt")
    );
    // The served instruction is the single source of truth for cleanup; the
    // guide points to it instead of restating the procedure.
    let cleanup = coordinator_server::discovery::WORKTREE_CLEANUP_INSTRUCTIONS;
    for required in [
        "fresh task read confirms the subject task is done",
        "Always preserve the main parent checkout",
        "without --force or recursive filesystem deletion",
        "After successful worktree removal, delete its exact local and remote task branches",
        "Preserve main, parent, default, configured target, and host-protected branches",
        "git merge-base --is-ancestor EXPECTED_OID REMOTE/TARGET",
        "git update-ref -d refs/heads/TASK_BRANCH EXPECTED_OID",
        "never use git branch -D",
        "--force-with-lease=refs/heads/TASK_BRANCH:EXPECTED_OID",
        "page through existing completed tasks in the authorized project",
    ] {
        assert!(
            cleanup.contains(required),
            "missing cleanup gate: {required}"
        );
    }
    assert!(!cleanup.contains("Use git branch -d"));
    assert!(cleanup.contains("against the branch's upstream when it has one"));
    assert_points_to_served_cleanup(guide, "this guide deliberately does not restate it");
    assert_points_to_served_cleanup(
        include_str!("../../../book/src/docs/completion-contract.md"),
        "this book deliberately does not restate it",
    );
    for private in [
        token.as_str(),
        credential_id.as_str(),
        "private-workstation-marker",
        PASSWORD,
    ] {
        assert!(!discovery.text.contains(private));
    }
    let help_path = data["authentication_help"].as_str().unwrap();
    assert!(help_path.starts_with("/api/v1/"));
    let help = fixture.call("GET", help_path, &[], None).await;
    help.ok();
    assert_eq!(help.body["data"]["public_registration"], false);
    let registration = help.body["data"]["registration_path"].as_str().unwrap();
    fixture
        .call("POST", registration, &[], Some(json!({})))
        .await
        .error(StatusCode::UNAUTHORIZED, "authentication_required");
    let projects = data["agent_startup"]["routes"]["projects"]
        .as_str()
        .unwrap();
    fixture
        .call("GET", projects, &[], None)
        .await
        .error(StatusCode::UNAUTHORIZED, "authentication_required");
}

#[tokio::test]
async fn public_setup_assets_and_private_route_authentication_order() {
    let fixture = Fixture::new().await;
    for path in ["/healthz", "/api/v1/info", "/api/v1/help/authentication"] {
        let result = fixture.call("GET", path, &[], None).await;
        result.ok();
        assert!(!result.text.contains(PASSWORD));
        assert!(!result.text.contains("password_hash"));
    }
    for path in ["/", "/app.js", "/style.css"] {
        let result = fixture.call("GET", path, &[], None).await;
        result.ok();
        assert_eq!(result.headers["x-content-type-options"], "nosniff");
        assert_eq!(result.headers["cache-control"], "no-store");
        assert!(
            result.headers["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'")
        );
        assert!(result.headers.contains_key("strict-transport-security"));
    }
    for path in [
        "/api/v1/me",
        "/api/v1/projects/missing",
        "/api/v1/admin/credentials",
        "/api/v1/future-private-feature",
        "/not-an-asset",
        "/api/v1/projects/%FF",
    ] {
        fixture
            .raw("POST", path, &[], "not valid JSON".into())
            .await
            .error(StatusCode::UNAUTHORIZED, "authentication_required");
    }
    fixture
        .call(
            "POST",
            "/api/v1/auth/login",
            &[],
            Some(json!({"username":"admin","password":PASSWORD})),
        )
        .await
        .error(StatusCode::FORBIDDEN, "operation_not_permitted");
    let browser = fixture.login().await;
    let restored = fixture
        .call("GET", "/api/v1/me", &[("cookie", &browser.cookie)], None)
        .await;
    restored.ok();
    assert_eq!(restored.body["data"]["csrf_token"], browser.csrf);
    assert_eq!(restored.body["data"]["actor"]["kind"], "human");
    assert!(restored.body["data"]["actor"]["session_id"].is_string());
    let hash: String =
        sqlx::query_scalar("SELECT password_hash FROM principals WHERE name='admin'")
            .fetch_one(&fixture.state.pool)
            .await
            .unwrap();
    assert!(hash.starts_with("$argon2id$"));
    assert!(!hash.contains(PASSWORD));
    let token = browser.cookie.split_once('=').unwrap().1;
    let stored: String = sqlx::query_scalar("SELECT token_hash FROM browser_sessions")
        .fetch_one(&fixture.state.pool)
        .await
        .unwrap();
    assert_eq!(stored, digest(token));
    assert_ne!(stored, token);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&fixture.state.config.database_path)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
}

#[tokio::test]
async fn fresh_browser_navigation_enters_sign_in_without_redirecting() {
    let fixture = Fixture::new().await;

    // A new in-app-browser-equivalent client has no cookies. Loading the SPA
    // must return the sign-in shell directly; session restoration is an API
    // request and must fail closed without redirecting the client elsewhere.
    let page = fixture.call("GET", "/", &[], None).await;
    page.ok();
    assert!(!page.headers.contains_key("location"));
    assert!(page.text.contains("id=\"login-view\""));
    assert!(page.text.contains("Sign in"));

    let restore = fixture.call("GET", "/api/v1/me", &[], None).await;
    restore.error(StatusCode::UNAUTHORIZED, "authentication_required");
    assert!(!restore.headers.contains_key("location"));

    // A separately issued valid session still restores through the protected
    // API, preserving the normal authenticated-browser path.
    let browser = fixture.login().await;
    let authenticated = fixture
        .call("GET", "/api/v1/me", &[("cookie", &browser.cookie)], None)
        .await;
    authenticated.ok();
    assert_eq!(authenticated.body["data"]["actor"]["kind"], "human");
}

#[tokio::test]
async fn browser_writes_require_origin_csrf_and_live_session() {
    let fixture = Fixture::new().await;
    let browser = fixture.login().await;
    let input = Some(json!({"name":"workstation"}));
    for headers in [
        vec![
            ("cookie", browser.cookie.as_str()),
            ("idempotency-key", "one"),
        ],
        vec![
            ("cookie", browser.cookie.as_str()),
            ("origin", ORIGIN),
            ("x-csrf-token", "wrong"),
            ("idempotency-key", "one"),
        ],
        vec![
            ("cookie", browser.cookie.as_str()),
            ("origin", "https://attacker.test"),
            ("x-csrf-token", browser.csrf.as_str()),
            ("idempotency-key", "one"),
        ],
    ] {
        fixture
            .call("POST", "/api/v1/admin/agents", &headers, input.clone())
            .await
            .error(StatusCode::FORBIDDEN, "operation_not_permitted");
    }
    fixture
        .call(
            "POST",
            "/api/v1/admin/agents",
            &[
                ("cookie", &browser.cookie),
                ("origin", ORIGIN),
                ("x-csrf-token", &browser.csrf),
            ],
            input,
        )
        .await
        .error(StatusCode::BAD_REQUEST, "invalid_request");
    fixture
        .call(
            "POST",
            "/api/v1/auth/logout",
            &browser.headers("logout"),
            Some(json!({})),
        )
        .await
        .ok();
    fixture
        .call("GET", "/api/v1/me", &[("cookie", &browser.cookie)], None)
        .await
        .error(StatusCode::UNAUTHORIZED, "authentication_required");
    let second = fixture.login().await;
    fixture
        .clock
        .0
        .fetch_add(12 * 60 * 60 * 1000, Ordering::SeqCst);
    fixture
        .call("GET", "/api/v1/me", &[("cookie", &second.cookie)], None)
        .await
        .error(StatusCode::UNAUTHORIZED, "authentication_required");
}

#[tokio::test]
async fn token_issuance_redacts_receipts_and_revocation_rechecks_saved_auth() {
    let fixture = Fixture::new().await;
    let browser = fixture.login().await;
    let (token, credential) = fixture.issue(&browser, "workstation").await;
    let bearer = format!("Bearer {token}");
    let replay = fixture
        .call(
            "POST",
            "/api/v1/admin/agents",
            &browser.headers("workstation"),
            Some(json!({"name":"workstation"})),
        )
        .await;
    replay.ok();
    assert_eq!(replay.body["data"]["credential_id"], credential);
    assert_eq!(replay.body["data"]["secret_unavailable"], true);
    assert!(replay.body["data"].get("token").is_none());
    for query in [
        "SELECT result_json AS data FROM mutation_receipts",
        "SELECT data_json AS data FROM events",
    ] {
        for row in sqlx::query(query)
            .fetch_all(&fixture.state.pool)
            .await
            .unwrap()
        {
            let data: String = row.get("data");
            assert!(!data.contains(&token));
            assert!(!data.contains(PASSWORD));
            assert!(!data.contains(&browser.csrf));
        }
    }
    let listed = fixture
        .call(
            "GET",
            "/api/v1/admin/credentials",
            &[("cookie", &browser.cookie)],
            None,
        )
        .await;
    listed.ok();
    assert_eq!(listed.body["data"]["items"].as_array().unwrap().len(), 1);
    assert!(!listed.text.contains(&token));
    assert!(!listed.text.contains("token_hash"));
    fixture
        .call(
            "POST",
            "/api/v1/admin/agents",
            &[
                ("authorization", &bearer),
                ("idempotency-key", "escalation"),
            ],
            Some(json!({"name":"escalation"})),
        )
        .await
        .error(StatusCode::FORBIDDEN, "operation_not_permitted");
    fixture
        .call(
            "GET",
            "/api/v1/me",
            &[("authorization", &bearer), ("cookie", &browser.cookie)],
            None,
        )
        .await
        .error(StatusCode::UNAUTHORIZED, "authentication_required");
    let (mut parts, _) = Request::builder()
        .uri("/api/v1/me")
        .header("authorization", &bearer)
        .body(())
        .unwrap()
        .into_parts();
    let saved_auth = Auth::from_request_parts(&mut parts, &fixture.state)
        .await
        .unwrap();
    assert_eq!(saved_auth.actor.kind, "agent");
    assert!(saved_auth.actor.session_id.is_none());
    fixture
        .call(
            "POST",
            &format!("/api/v1/admin/credentials/{credential}/revoke"),
            &browser.headers("revoke"),
            Some(json!({})),
        )
        .await
        .ok();
    fixture
        .call("GET", "/api/v1/me", &[("authorization", &bearer)], None)
        .await
        .error(StatusCode::UNAUTHORIZED, "authentication_required");
    let mut tx = fixture
        .state
        .pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap();
    assert_eq!(
        saved_auth
            .verify(&mut tx, fixture.state.now())
            .await
            .err()
            .unwrap()
            .status,
        StatusCode::UNAUTHORIZED
    );
    tx.rollback().await.unwrap();
}

#[tokio::test]
async fn agent_session_proofs_isolate_harnesses_and_issuing_credentials() {
    let fixture = Fixture::new().await;
    let browser = fixture.login().await;
    let (token, credential) = fixture.issue(&browser, "workstation").await;
    let bearer = format!("Bearer {token}");
    let proof_a = secret();
    let proof_b = secret();
    fixture
        .register(&token, "session-a", &proof_a, "session-a-key")
        .await
        .ok();
    fixture
        .register(&token, "session-b", &proof_b, "session-b-key")
        .await
        .ok();
    fixture
        .register(&token, "session-a", &proof_a, "session-a-key")
        .await
        .ok();
    fixture
        .register(&token, "session-a", &proof_b, "session-a-key")
        .await
        .error(StatusCode::CONFLICT, "idempotency_conflict");
    fixture
        .register(&token, "session-a", &proof_b, "another-key")
        .await
        .error(StatusCode::CONFLICT, "session_conflict");
    let stored: String =
        sqlx::query_scalar("SELECT proof_hash FROM agent_sessions WHERE id='session-a'")
            .fetch_one(&fixture.state.pool)
            .await
            .unwrap();
    assert_eq!(stored, digest(&proof_a));
    for row in sqlx::query("SELECT result_json FROM mutation_receipts")
        .fetch_all(&fixture.state.pool)
        .await
        .unwrap()
    {
        let receipt: String = row.get("result_json");
        assert!(!receipt.contains(&proof_a));
        assert!(!receipt.contains(&proof_b));
    }
    let owned = [
        ("authorization", bearer.as_str()),
        ("x-coordinator-session", "session-a"),
        ("x-coordinator-session-proof", proof_a.as_str()),
    ];
    fixture
        .call("GET", "/api/v1/sessions/session-a", &owned, None)
        .await
        .ok();
    fixture
        .call("GET", "/api/v1/sessions/session-b", &owned, None)
        .await
        .error(StatusCode::FORBIDDEN, "operation_not_permitted");
    fixture
        .call(
            "GET",
            "/api/v1/me",
            &[
                ("authorization", &bearer),
                ("x-coordinator-session", "session-a"),
                ("x-coordinator-session-proof", &proof_b),
            ],
            None,
        )
        .await
        .error(StatusCode::UNAUTHORIZED, "authentication_required");
    fixture
        .call(
            "GET",
            "/api/v1/me",
            &[
                ("authorization", &bearer),
                ("x-coordinator-session", "session-a"),
            ],
            None,
        )
        .await
        .error(StatusCode::UNAUTHORIZED, "authentication_required");
    // Even another token for the same principal cannot borrow the session proof.
    let other = secret();
    sqlx::query("INSERT INTO credentials(id,principal_id,token_hash,created_at) SELECT 'second-credential',principal_id,?,? FROM credentials WHERE id=?")
        .bind(digest(&other)).bind(fixture.state.now()).bind(&credential).execute(&fixture.state.pool).await.unwrap();
    fixture
        .call(
            "GET",
            "/api/v1/me",
            &[
                ("authorization", &format!("Bearer {other}")),
                ("x-coordinator-session", "session-a"),
                ("x-coordinator-session-proof", &proof_a),
            ],
            None,
        )
        .await
        .error(StatusCode::UNAUTHORIZED, "authentication_required");
    let mut closing = owned.to_vec();
    closing.push(("idempotency-key", "close-a"));
    fixture
        .call(
            "POST",
            "/api/v1/sessions/session-a/close",
            &closing,
            Some(json!({})),
        )
        .await
        .ok();
    // A lost close response can replay its receipt after closure. This narrow
    // exception does not allow the session to authenticate other operations.
    fixture
        .call(
            "POST",
            "/api/v1/sessions/session-a/close",
            &closing,
            Some(json!({})),
        )
        .await
        .ok();
    let closed = fixture
        .call("GET", "/api/v1/sessions/session-a", &owned, None)
        .await;
    closed.ok();
    assert!(closed.body["data"]["closed_at"].is_string());
    fixture
        .call("GET", "/api/v1/me", &owned, None)
        .await
        .error(StatusCode::UNAUTHORIZED, "authentication_required");
    fixture
        .register(&token, "session-a", &proof_a, "reopen")
        .await
        .error(StatusCode::CONFLICT, "session_closed");
    fixture
        .call(
            "POST",
            &format!("/api/v1/admin/credentials/{credential}/revoke"),
            &browser.headers("revoke"),
            Some(json!({})),
        )
        .await
        .ok();
    fixture
        .call(
            "GET",
            "/api/v1/sessions/session-b",
            &[
                ("authorization", &bearer),
                ("x-coordinator-session", "session-b"),
                ("x-coordinator-session-proof", &proof_b),
            ],
            None,
        )
        .await
        .error(StatusCode::UNAUTHORIZED, "authentication_required");
}

/// Seeds project `p1` and, for the agent session `session` issued `credential`,
/// returns a helper that adds work rows to it.
struct Holdings<'a> {
    fixture: &'a Fixture,
    principal: String,
    credential: String,
}
impl<'a> Holdings<'a> {
    async fn new(fixture: &'a Fixture, credential: &str) -> Holdings<'a> {
        sqlx::query("INSERT INTO projects(id,name,repository_url,target_branch,created_at) VALUES('p1','P','https://example.test/p.git','main',1)")
            .execute(&fixture.state.pool).await.unwrap();
        let principal = sqlx::query_scalar("SELECT principal_id FROM credentials WHERE id=?")
            .bind(credential)
            .fetch_one(&fixture.state.pool)
            .await
            .unwrap();
        Holdings {
            fixture,
            principal,
            credential: credential.into(),
        }
    }
    async fn exec(
        &self,
        query: sqlx::query::Query<'_, sqlx::Sqlite, sqlx::sqlite::SqliteArguments>,
    ) {
        query.execute(&self.fixture.state.pool).await.unwrap();
    }
    /// A task `id` in project `p1`.
    async fn task(&self, id: &str) {
        self.exec(sqlx::query("INSERT INTO tasks(id,project_id,title,description,acceptance_json,kind,priority,lifecycle,created_at,ready_since) VALUES(?,'p1','Task','','[]','code',1,'open',1,1)").bind(id)).await;
    }
    /// An attempt `id` in `state` by `session` on a new task of the same id.
    async fn attempt(&self, id: &str, session: &str, state: &str) {
        self.task(&format!("task-{id}")).await;
        self.exec(sqlx::query("INSERT INTO attempts(id,project_id,task_id,owner_id,session_id,credential_id,generation,state,mode,expires_at,last_heartbeat_at,last_progress_at,created_at) VALUES(?1,'p1','task-'||?1,?2,?3,?4,1,?5,'work',1,1,1,1)")
            .bind(id).bind(&self.principal).bind(session).bind(&self.credential).bind(state)).await;
    }
    async fn set_attempt_state(&self, id: &str, state: &str) {
        self.exec(
            sqlx::query("UPDATE attempts SET state=? WHERE id=?")
                .bind(state)
                .bind(id),
        )
        .await;
    }
    /// A reservation `id` in `state` on `attempt`.
    async fn reservation(&self, id: &str, attempt: &str, state: &str) {
        self.exec(sqlx::query("INSERT INTO reservations(id,project_id,attempt_id,generation,state,created_by,created_at) VALUES(?,'p1',?,1,?,?,1)")
            .bind(id).bind(attempt).bind(state).bind(&self.principal)).await;
    }
    /// A job `id` in `state` on `attempt`, which holds reservation `reservation`.
    async fn job(&self, id: &str, attempt: &str, reservation: &str, state: &str) {
        self.exec(sqlx::query("INSERT INTO jobs(id,producer_id,project_id,task_id,attempt_id,generation,runner_instance_id,workstation_id,label,source_revision,source_tree,reservation_id,state,created_at) SELECT ?1,?1,'p1',task_id,id,1,'runner','host','test','rev','tree',?2,?3,1 FROM attempts WHERE id=?4")
            .bind(id).bind(reservation).bind(state).bind(attempt)).await;
    }
    /// A reporter of `job` for `session` that expires at `expires_at`.
    async fn reporter(&self, job: &str, session: &str, expires_at: i64) {
        self.exec(sqlx::query("INSERT INTO reporters(id,job_id,principal_id,credential_id,session_id,proof_hash,expires_at,renew_until,created_at) VALUES(?1,?2,?3,?4,?5,'proof',?6,?6,1)")
            .bind(format!("reporter-{job}")).bind(job).bind(&self.principal).bind(&self.credential).bind(session).bind(expires_at)).await;
    }
    /// A review activity `id` in `state` of `kind` whose submission names
    /// `session` as its designated reviewer. The submission rests on a
    /// released attempt `attempt` of the same session.
    async fn review(&self, id: &str, kind: &str, state: &str, session: &str) {
        let attempt = format!("author-{id}");
        self.attempt(&attempt, session, "released").await;
        let activity_task = format!("review-task-{id}");
        self.task(&activity_task).await;
        self.exec(sqlx::query("INSERT INTO submissions(id,project_id,task_id,attempt_id,kind,task_revision,project_policy_revision,workflow_policy_revision,summary,acceptance_evidence_json,handoff,created_by,contributor_session_id,created_at,designated_reviewer_id,designated_reviewer_session_id) VALUES(?1,'p1','task-'||?2,?2,'general',1,1,0,'s','[]','h',?3,'author',1,?3,?4)")
            .bind(format!("submission-{id}")).bind(&attempt).bind(&self.principal).bind(session)).await;
        self.exec(sqlx::query("INSERT INTO workflow_activities(id,project_id,subject_task_id,submission_id,activity_task_id,kind,state,created_at) VALUES(?1,'p1','task-'||?2,?3,?4,?5,?6,1)")
            .bind(id).bind(&attempt).bind(format!("submission-{id}")).bind(activity_task).bind(kind).bind(state)).await;
    }
}

/// The headers of agent `token`'s session `session`, closing with `key`.
fn closing<'a>(
    token: &'a str,
    session: &'a str,
    proof: &'a str,
    key: &'a str,
) -> Vec<(&'a str, String)> {
    vec![
        ("authorization", format!("Bearer {token}")),
        ("x-coordinator-session", session.into()),
        ("x-coordinator-session-proof", proof.into()),
        ("idempotency-key", key.into()),
    ]
}

/// POSTs a close of `session` with `body` under `key`.
async fn close(
    fixture: &Fixture,
    token: &str,
    session: &str,
    proof: &str,
    key: &str,
    body: Value,
) -> Reply {
    let headers = closing(token, session, proof, key);
    let headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    fixture
        .call(
            "POST",
            &format!("/api/v1/sessions/{session}/close"),
            &headers,
            Some(body),
        )
        .await
}

async fn is_closed(fixture: &Fixture, session: &str) -> bool {
    sqlx::query_scalar::<_, bool>("SELECT closed_at IS NOT NULL FROM agent_sessions WHERE id=?")
        .bind(session)
        .fetch_one(&fixture.state.pool)
        .await
        .unwrap()
}

/// An explicit close refuses a session holding an active attempt, a held
/// reservation, or a live or uncertain job with `session_close_blocked`,
/// naming each, and `force` never overrides it; a refusal closes nothing and
/// leaves no receipt; once the work is resolved the same session closes.
#[tokio::test]
async fn explicit_session_close_refuses_held_work_with_a_stable_code() {
    let fixture = Fixture::new().await;
    let browser = fixture.login().await;
    let (token, credential) = fixture.issue(&browser, "workstation").await;
    let work = Holdings::new(&fixture, &credential).await;
    let proof = secret();
    fixture
        .register(&token, "busy", &proof, "register")
        .await
        .ok();

    work.attempt("a1", "busy", "active").await;
    for (n, body) in [json!({}), json!({"force": true})].into_iter().enumerate() {
        let refused = close(&fixture, &token, "busy", &proof, &format!("k{n}"), body).await;
        refused.error(StatusCode::CONFLICT, "session_close_blocked");
        assert_eq!(
            refused.body["error"]["details"]["blockers"]["active_attempts"]["ids"],
            json!(["a1"])
        );
        assert!(
            refused.body["error"]["message"]
                .as_str()
                .unwrap()
                .contains("active attempt a1")
        );
    }
    assert!(!is_closed(&fixture, "busy").await);
    let receipts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM mutation_receipts WHERE operation LIKE '%/close'")
            .fetch_one(&fixture.state.pool)
            .await
            .unwrap();
    assert_eq!(receipts, 0, "a refusal must not leave a close receipt");

    // A lapsed lease does not matter: the attempt is still active.
    fixture
        .clock
        .0
        .fetch_add(10 * 24 * 3600 * 1000, Ordering::SeqCst);
    let refused = close(&fixture, &token, "busy", &proof, "lapsed", json!({})).await;
    refused.error(StatusCode::CONFLICT, "session_close_blocked");

    work.set_attempt_state("a1", "released").await;
    work.reservation("r1", "a1", "held").await;
    let refused = close(&fixture, &token, "busy", &proof, "held", json!({})).await;
    refused.error(StatusCode::CONFLICT, "session_close_blocked");
    assert_eq!(
        refused.body["error"]["details"]["blockers"]["held_reservations"]["ids"],
        json!(["r1"])
    );
    sqlx::query("UPDATE reservations SET state='released' WHERE id='r1'")
        .execute(&fixture.state.pool)
        .await
        .unwrap();

    for state in ["registered", "running", "unknown"] {
        work.job("j1", "a1", "r1", state).await;
        let refused = close(&fixture, &token, "busy", &proof, state, json!({})).await;
        refused.error(StatusCode::CONFLICT, "session_close_blocked");
        assert_eq!(
            refused.body["error"]["details"]["blockers"]["live_jobs"]["ids"],
            json!(["j1"]),
            "{state}"
        );
        sqlx::query("DELETE FROM jobs WHERE id='j1'")
            .execute(&fixture.state.pool)
            .await
            .unwrap();
    }
    // A finished job whose reporter is still live counts; an expired reporter does not.
    work.job("j1", "a1", "r1", "succeeded").await;
    let now = fixture.clock.now_ms();
    work.reporter("j1", "busy", now + 60_000).await;
    close(&fixture, &token, "busy", &proof, "reporter", json!({}))
        .await
        .error(StatusCode::CONFLICT, "session_close_blocked");
    sqlx::query("UPDATE reporters SET expires_at=? WHERE session_id='busy'")
        .bind(now - 1)
        .execute(&fixture.state.pool)
        .await
        .unwrap();
    assert!(!is_closed(&fixture, "busy").await);
    close(&fixture, &token, "busy", &proof, "done", json!({}))
        .await
        .ok();
    assert!(is_closed(&fixture, "busy").await);
}

/// A session that is the designated reviewer of a queued or claimed review is
/// refused with `session_designated_reviewer` unless `force` is sent; a
/// finished review or a different kind of activity does not count.
#[tokio::test]
async fn explicit_session_close_refuses_a_designated_reviewer_unless_forced() {
    let fixture = Fixture::new().await;
    let browser = fixture.login().await;
    let (token, credential) = fixture.issue(&browser, "workstation").await;
    let work = Holdings::new(&fixture, &credential).await;
    let proof = secret();
    for session in ["reviewer", "finished"] {
        fixture
            .register(&token, session, &proof, session)
            .await
            .ok();
    }

    work.review("done", "agent_review", "completed", "finished")
        .await;
    work.review("other", "integration", "queued", "finished")
        .await;
    close(&fixture, &token, "finished", &proof, "finished", json!({}))
        .await
        .ok();
    assert!(is_closed(&fixture, "finished").await);

    work.review("queued", "agent_review", "queued", "reviewer")
        .await;
    work.review("claimed", "either_review", "active", "reviewer")
        .await;
    let refused = close(&fixture, &token, "reviewer", &proof, "plain", json!({})).await;
    refused.error(StatusCode::CONFLICT, "session_designated_reviewer");
    assert_eq!(
        refused.body["error"]["details"]["designated_reviews"]["ids"],
        json!(["claimed", "queued"])
    );
    assert!(
        refused.body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("need a human")
    );
    assert!(!is_closed(&fixture, "reviewer").await);

    close(
        &fixture,
        &token,
        "reviewer",
        &proof,
        "forced",
        json!({"force": true}),
    )
    .await
    .ok();
    assert!(is_closed(&fixture, "reviewer").await);
    let event: String = sqlx::query_scalar(
        "SELECT data_json FROM events WHERE kind='agent_session_closed' AND record_id='reviewer'",
    )
    .fetch_one(&fixture.state.pool)
    .await
    .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&event).unwrap(),
        json!({"reason":"explicit","force":true})
    );
    // The receipt replays after closure, and other fields are rejected.
    close(
        &fixture,
        &token,
        "reviewer",
        &proof,
        "forced",
        json!({"force": true}),
    )
    .await
    .ok();
    let unknown = close(
        &fixture,
        &token,
        "reviewer",
        &proof,
        "unknown",
        json!({"unknown": 1}),
    )
    .await;
    assert!(unknown.status.is_client_error(), "{}", unknown.text);
}

#[tokio::test]
async fn malformed_payloads_and_login_abuse_return_stable_errors() {
    let fixture = Fixture::new().await;
    fixture
        .raw(
            "POST",
            "/api/v1/auth/login",
            &[("origin", ORIGIN)],
            "{".into(),
        )
        .await
        .error(StatusCode::BAD_REQUEST, "invalid_request");
    let too_large = format!(
        "{{\"username\":\"admin\",\"password\":\"{}\"}}",
        "x".repeat(2 * 1024 * 1024)
    );
    fixture
        .raw(
            "POST",
            "/api/v1/auth/login",
            &[("origin", ORIGIN)],
            too_large,
        )
        .await
        .error(StatusCode::PAYLOAD_TOO_LARGE, "payload_too_large");
    for _ in 0..5 {
        fixture
            .call(
                "POST",
                "/api/v1/auth/login",
                &[("origin", ORIGIN)],
                Some(json!({"username":"admin","password":"incorrect password"})),
            )
            .await
            .error(StatusCode::UNAUTHORIZED, "authentication_required");
    }
    let limited = fixture
        .call(
            "POST",
            "/api/v1/auth/login",
            &[("origin", ORIGIN)],
            Some(json!({"username":"admin","password":PASSWORD})),
        )
        .await;
    limited.error(StatusCode::TOO_MANY_REQUESTS, "rate_limited");
    assert_eq!(limited.headers["retry-after"], "60");
}

#[tokio::test]
async fn disabled_principals_and_expired_agent_tokens_lose_authority() {
    let fixture = Fixture::new().await;
    let browser = fixture.login().await;
    let (token, credential) = fixture.issue(&browser, "expired-workstation").await;
    sqlx::query("UPDATE credentials SET expires_at=? WHERE id=?")
        .bind(fixture.state.now())
        .bind(credential)
        .execute(&fixture.state.pool)
        .await
        .unwrap();
    fixture
        .call(
            "GET",
            "/api/v1/me",
            &[("authorization", &format!("Bearer {token}"))],
            None,
        )
        .await
        .error(StatusCode::UNAUTHORIZED, "authentication_required");
    sqlx::query("UPDATE principals SET disabled_at=? WHERE name='admin'")
        .bind(fixture.state.now())
        .execute(&fixture.state.pool)
        .await
        .unwrap();
    fixture
        .call("GET", "/api/v1/me", &[("cookie", &browser.cookie)], None)
        .await
        .error(StatusCode::UNAUTHORIZED, "authentication_required");
    fixture
        .call(
            "POST",
            "/api/v1/auth/login",
            &[("origin", ORIGIN)],
            Some(json!({"username":"admin","password":PASSWORD})),
        )
        .await
        .error(StatusCode::UNAUTHORIZED, "authentication_required");
    assert_eq!(
        init_admin(&fixture.state, "replacement", PASSWORD.into())
            .await
            .err()
            .unwrap()
            .code,
        "already_initialized"
    );
}

#[test]
fn service_configuration_requires_private_listener_and_https() {
    assert!(Config::default().validate().is_ok());
    for origin in [
        "http://coordinator.example.test",
        "https://coordinator.example.test/path",
        "https://admin:password@coordinator.example.test",
        "https://coordinator.example.test/",
        "https://coordinator.example.test?token=secret",
    ] {
        assert!(
            Config {
                public_origin: origin.into(),
                ..Config::default()
            }
            .validate()
            .is_err()
        );
    }
    assert!(
        Config {
            listen: "0.0.0.0:8080".parse().unwrap(),
            ..Config::default()
        }
        .validate()
        .is_err()
    );
    assert!(
        Config {
            public_origin: "http://127.0.0.1:8080".into(),
            ..Config::default()
        }
        .validate()
        .is_err()
    );
    assert!(
        Config {
            public_origin: "http://127.0.0.1:8080".into(),
            allow_insecure_loopback: true,
            ..Config::default()
        }
        .validate()
        .is_ok()
    );
    assert!(
        Config {
            public_origin: "http://public.example.test".into(),
            allow_insecure_loopback: true,
            ..Config::default()
        }
        .validate()
        .is_err()
    );
}

#[tokio::test]
async fn host_cli_initializes_once_from_stdin_without_printing_password() {
    use std::{
        io::Write,
        process::{Command, Stdio},
    };
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("bootstrap.sqlite3");
    let invoke = || {
        let mut child = Command::new(env!("CARGO_BIN_EXE_agent-coordinator-server"))
            .arg("--database")
            .arg(&path)
            .args([
                "init-admin",
                "--username",
                "first-admin",
                "--password-stdin",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(format!("{PASSWORD}\n").as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let first = invoke();
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert!(!String::from_utf8_lossy(&first.stdout).contains(PASSWORD));
    assert!(!String::from_utf8_lossy(&first.stderr).contains(PASSWORD));
    let second = invoke();
    assert!(!second.status.success());
    assert!(!String::from_utf8_lossy(&second.stdout).contains(PASSWORD));
    assert!(!String::from_utf8_lossy(&second.stderr).contains(PASSWORD));
    let state = AppState::open(Config {
        database_path: path,
        ..Config::default()
    })
    .await
    .unwrap();
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM principals WHERE name='first-admin' AND kind='human' AND role='admin'")
        .fetch_one(&state.pool).await.unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn read_only_credentials_cannot_register_subagent_sessions() {
    let fixture = Fixture::new().await;
    let browser = fixture.login().await;
    sqlx::query("INSERT INTO projects(id,name,repository_url,target_branch,created_at) VALUES('p1','P','https://example.test/p.git','main',1)")
        .execute(&fixture.state.pool).await.unwrap();
    let (token, _) = issue_with(&fixture, &browser, "reviewer", "supervised", "read").await;
    let proof = secret();
    // The read-only credential still manages its own top-level session.
    fixture
        .register(&token, "parent", &proof, "parent-key")
        .await
        .ok();
    let child_proof = secret();
    let body = json!({"session_id":"child","workstation_id":"workstation-1","harness":"test-harness","capabilities":["code"],
        "subagent":{"project_id":"p1","name":"helper","parent_session_id":"parent"}});
    let headers = [
        ("authorization", format!("Bearer {token}")),
        ("x-coordinator-session-proof", child_proof),
        ("idempotency-key", "child-key".into()),
    ];
    let headers: Vec<(&str, &str)> = headers.iter().map(|(k, v)| (*k, v.as_str())).collect();
    fixture
        .call("POST", "/api/v1/sessions", &headers, Some(body))
        .await
        .error(StatusCode::FORBIDDEN, "operation_not_permitted");
    let identities: i64 = sqlx::query_scalar("SELECT count(*) FROM subagent_identities")
        .fetch_one(&fixture.state.pool)
        .await
        .unwrap();
    let child: i64 = sqlx::query_scalar("SELECT count(*) FROM agent_sessions WHERE id='child'")
        .fetch_one(&fixture.state.pool)
        .await
        .unwrap();
    assert_eq!((identities, child), (0, 0));
}

/// Issues an agent credential with explicit attributes and returns its token
/// and credential id (autonomy plan §2.2 6b).
async fn issue_with(
    fixture: &Fixture,
    browser: &Browser,
    name: &str,
    class: &str,
    access: &str,
) -> (String, String) {
    let result = fixture
        .call(
            "POST",
            "/api/v1/admin/agents",
            &browser.headers(name),
            Some(json!({"name":name,"class":class,"access":access})),
        )
        .await;
    result.ok();
    assert_eq!(result.body["data"]["class"], class);
    assert_eq!(result.body["data"]["access"], access);
    let data = &result.body["data"];
    (
        data["token"].as_str().unwrap().into(),
        data["credential_id"].as_str().unwrap().into(),
    )
}

#[tokio::test]
async fn read_only_credentials_manage_sessions_but_cannot_mutate() {
    let fixture = Fixture::new().await;
    let browser = fixture.login().await;
    let (token, credential) =
        issue_with(&fixture, &browser, "reviewer", "supervised", "read").await;
    let proof = secret();
    fixture
        .register(&token, "review-session", &proof, "review-key")
        .await
        .ok();
    let bearer = format!("Bearer {token}");
    let owned = [
        ("authorization", bearer.as_str()),
        ("x-coordinator-session", "review-session"),
        ("x-coordinator-session-proof", proof.as_str()),
        ("idempotency-key", "task-key"),
    ];
    let me = fixture.call("GET", "/api/v1/me", &owned[..3], None).await;
    me.ok();
    assert_eq!(
        me.body["data"]["actor"]["credential_attributes"]["access"], "read",
        "{}",
        me.text
    );
    fixture
        .call("POST", "/api/v1/projects/any/tasks", &owned, Some(json!({"title":"x","description":"d","acceptance_criteria":["c"],"kind":"code","depends_on":[]})))
        .await
        .error(StatusCode::FORBIDDEN, "operation_not_permitted");
    let class: Option<String> = sqlx::query_scalar(
        "SELECT credential_class FROM events WHERE kind='agent_session_registered' OR record_id='review-session' ORDER BY seq DESC LIMIT 1",
    )
    .fetch_one(&fixture.state.pool)
    .await
    .unwrap();
    assert_eq!(class.as_deref(), Some("supervised"));
    // Rotation keeps the attributes of the replaced credential.
    let rotated = fixture
        .call(
            "POST",
            &format!("/api/v1/admin/credentials/{credential}/rotate"),
            &browser.headers("rotate"),
            Some(json!({"name":"second"})),
        )
        .await;
    rotated.ok();
    let new_id = rotated.body["data"]["credential"]["id"].as_str().unwrap();
    let row = sqlx::query("SELECT class,access FROM credentials WHERE id=?")
        .bind(new_id)
        .fetch_one(&fixture.state.pool)
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("class"), "supervised");
    assert_eq!(row.get::<String, _>("access"), "read");
}

#[tokio::test]
async fn credentials_default_to_interactive_write() {
    let fixture = Fixture::new().await;
    let browser = fixture.login().await;
    let (_, credential) = fixture.issue(&browser, "default-agent").await;
    let listed = fixture
        .call(
            "GET",
            "/api/v1/admin/credentials",
            &browser.headers("list")[..2],
            None,
        )
        .await;
    listed.ok();
    let item = listed.body["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|i| i["id"] == credential.as_str())
        .unwrap()
        .clone();
    assert_eq!(item["class"], "interactive");
    assert_eq!(item["access"], "write");
}

/// Only a revoked credential can be deleted; deleting hides it from the list
/// but keeps the row for the sessions and attempts that reference it.
#[tokio::test]
async fn deleting_a_revoked_credential_hides_it_from_the_list() {
    let fixture = Fixture::new().await;
    let browser = fixture.login().await;
    let (_, credential) = fixture.issue(&browser, "deletable-agent").await;
    let path = format!("/api/v1/admin/credentials/{credential}/delete");
    fixture
        .call(
            "POST",
            &path,
            &browser.headers("delete-active"),
            Some(json!({})),
        )
        .await
        .error(StatusCode::CONFLICT, "credential_not_revoked");
    fixture
        .call(
            "POST",
            &format!("/api/v1/admin/credentials/{credential}/revoke"),
            &browser.headers("revoke-deletable"),
            Some(json!({})),
        )
        .await
        .ok();
    fixture
        .call(
            "POST",
            &path,
            &browser.headers("delete-revoked"),
            Some(json!({})),
        )
        .await
        .ok();
    let listed = fixture
        .call(
            "GET",
            "/api/v1/admin/credentials",
            &browser.headers("list")[..2],
            None,
        )
        .await;
    listed.ok();
    assert!(
        !listed.body["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == credential.as_str())
    );
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM credentials WHERE id=?")
        .bind(&credential)
        .fetch_one(&fixture.state.pool)
        .await
        .unwrap();
    assert_eq!(kept, 1);
    fixture
        .call(
            "POST",
            &path,
            &browser.headers("delete-again"),
            Some(json!({})),
        )
        .await
        .error(StatusCode::NOT_FOUND, "record_not_found");
}

/// Issues a credential for an existing agent principal with the given body and
/// returns the response data (token plus credential attributes).
async fn reissue(
    fixture: &Fixture,
    browser: &Browser,
    principal: &str,
    key: &str,
    body: Value,
) -> Value {
    let result = fixture
        .call(
            "POST",
            &format!("/api/v1/admin/agents/{principal}/credentials"),
            &browser.headers(key),
            Some(body),
        )
        .await;
    result.ok();
    result.body["data"].clone()
}

/// Issues a supervised read-only reviewer, then revokes its only credential
/// the way a restore does; returns the reviewer's principal id.
async fn revoked_read_only_reviewer(fixture: &Fixture, browser: &Browser) -> String {
    let (_, credential) = issue_with(fixture, browser, "reviewer", "supervised", "read").await;
    fixture
        .call(
            "POST",
            &format!("/api/v1/admin/credentials/{credential}/revoke"),
            &browser.headers("revoke-reviewer"),
            Some(json!({})),
        )
        .await
        .ok();
    sqlx::query_scalar("SELECT principal_id FROM credentials WHERE id=?")
        .bind(&credential)
        .fetch_one(&fixture.state.pool)
        .await
        .unwrap()
}

/// Re-issuing for an existing principal without attributes inherits them from
/// its most recent (here revoked) credential, so a read-only reviewer stays
/// read-only after a restore and is refused on a write.
#[tokio::test]
async fn reissued_credentials_inherit_attributes_from_the_previous_credential() {
    let fixture = Fixture::new().await;
    let browser = fixture.login().await;
    let principal = revoked_read_only_reviewer(&fixture, &browser).await;
    let data = reissue(
        &fixture,
        &browser,
        &principal,
        "reissue",
        json!({"name":"after-restore"}),
    )
    .await;
    assert_eq!(data["credential"]["class"], "supervised");
    assert_eq!(data["credential"]["access"], "read");
    let token = data["token"].as_str().unwrap();
    let proof = secret();
    fixture
        .register(token, "restored-session", &proof, "restored-key")
        .await
        .ok();
    let bearer = format!("Bearer {token}");
    let headers = [
        ("authorization", bearer.as_str()),
        ("x-coordinator-session", "restored-session"),
        ("x-coordinator-session-proof", proof.as_str()),
        ("idempotency-key", "restored-task"),
    ];
    fixture
        .call("POST", "/api/v1/projects/any/tasks", &headers, Some(json!({"title":"x","description":"d","acceptance_criteria":["c"],"kind":"code","depends_on":[]})))
        .await
        .error(StatusCode::FORBIDDEN, "operation_not_permitted");
}

/// Explicit attributes on a re-issue override the inherited ones; an omitted
/// attribute is still inherited.
#[tokio::test]
async fn reissued_credentials_accept_an_explicit_write_override() {
    let fixture = Fixture::new().await;
    let browser = fixture.login().await;
    let principal = revoked_read_only_reviewer(&fixture, &browser).await;
    let body = json!({"name":"promoted","access":"write"});
    let data = reissue(&fixture, &browser, &principal, "promote", body).await;
    assert_eq!(data["credential"]["class"], "supervised");
    assert_eq!(data["credential"]["access"], "write");
    let row = sqlx::query("SELECT class,access FROM credentials WHERE id=?")
        .bind(data["credential"]["id"].as_str().unwrap())
        .fetch_one(&fixture.state.pool)
        .await
        .unwrap();
    assert_eq!(row.get::<String, _>("class"), "supervised");
    assert_eq!(row.get::<String, _>("access"), "write");
}
