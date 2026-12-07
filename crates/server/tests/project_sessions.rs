//! `GET /api/v1/projects/{p}/sessions`: which open agent sessions are bound
//! to a project, how recently each acted, and which attempts each holds.
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode},
};
use coordinator_core::timestamp;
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

/// One hour in milliseconds.
const HOUR: i64 = 3_600_000;

/// A deterministic service clock.
struct TestClock(AtomicI64);
impl Clock for TestClock {
    /// The fixed test time.
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
    /// Test time never advances on its own.
    fn use_monotonic_elapsed(&self) -> bool {
        false
    }
}

/// A seeded principal: an agent with a registered session, or a human with
/// a browser session.
#[derive(Clone)]
struct Caller {
    token: String,
    session: String,
    proof: String,
    principal: String,
    credential: String,
    human: bool,
}

/// A service over a temporary database with one administrator.
struct Fixture {
    state: AppState,
    app: Router,
    _dir: tempfile::TempDir,
    admin: Caller,
}

impl Fixture {
    /// Opens a fresh service on the deterministic clock.
    async fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let mut state = AppState::open(Config {
            database_path: dir.path().join("sessions.sqlite3"),
            public_origin: "http://127.0.0.1:8080".into(),
            allow_insecure_loopback: true,
            ..Config::default()
        })
        .await
        .unwrap();
        state.clock = Arc::new(TestClock(AtomicI64::new(1_800_000_000_000)));
        let admin = seed(&state, true, "sessions-admin").await;
        Self {
            app: router(state.clone()),
            state,
            _dir: dir,
            admin,
        }
    }

    /// Seeds an agent with an open session.
    async fn agent(&self, name: &str) -> Caller {
        seed(&self.state, false, name).await
    }

    /// Calls the API as `c` with a fresh idempotency key.
    async fn call(&self, c: &Caller, method: &str, path: &str, body: Value) -> (StatusCode, Value) {
        send(self.app.clone(), Some(c), method, path, body).await
    }

    /// Creates a project and returns its id.
    async fn project(&self, name: &str) -> String {
        let body = json!({"name":name,"repository_url":format!("https://example.test/{name}.git"),"target_branch":"main"});
        let (s, v) = self
            .call(&self.admin, "POST", "/api/v1/projects", body)
            .await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v["data"]["id"].as_str().unwrap().into()
    }

    /// Creates a general task in project `p` as `c`.
    async fn task(&self, c: &Caller, p: &str, title: &str) -> Value {
        let body = json!({"title":title,"description":"sessions test","acceptance_criteria":["listed"],"kind":"general"});
        let path = format!("/api/v1/projects/{p}/tasks");
        let (s, v) = self.call(c, "POST", &path, body).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v["data"].clone()
    }

    /// Acknowledges project `p`'s instructions for `c`'s session.
    async fn ack(&self, c: &Caller, p: &str) {
        let body = json!({"project_id":p,"policy_revision":1,"instruction_version":coordinator_core::INSTRUCTION_VERSION,"sections":[coordinator_core::REQUIRED_SECTION]});
        let path = format!("/api/v1/sessions/{}/instruction-acknowledgments", c.session);
        let (s, v) = self.call(c, "POST", &path, body).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }

    /// Claims task `t` for work as `c` and returns the attempt.
    async fn claim(&self, c: &Caller, p: &str, t: &Value) -> Value {
        self.ack(c, p).await;
        let body = json!({"task_id":t["id"],"expected_task_revision":t["revision"],"mode":"work","policy_revision":1,"instruction_version":coordinator_core::INSTRUCTION_VERSION});
        let path = format!("/api/v1/projects/{p}/claims");
        let (s, v) = self.call(c, "POST", &path, body).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        v["data"]["claim"]["attempt"].clone()
    }

    /// Records a checkpoint on attempt `a` as `c`.
    async fn checkpoint(&self, c: &Caller, p: &str, a: &Value) {
        let path = format!("/api/v1/projects/{p}/attempts/{}/checkpoints", id(a));
        let body =
            json!({"generation":a["generation"],"summary":"Working","current_action":"Testing"});
        let (s, v) = self.call(c, "POST", &path, body).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }

    /// Submits attempt `a` on task `t` and returns its agent review activity.
    async fn submit(&self, c: &Caller, p: &str, t: &Value, a: &Value) -> Value {
        let path = format!("/api/v1/projects/{p}/attempts/{}/submissions", id(a));
        let body = json!({"generation":a["generation"],"task_revision":t["revision"],"project_policy_revision":1,"workflow_policy_revision":0,"kind":"general","summary":"ready","acceptance_evidence":[{"criterion":"listed","evidence":"verified"}],"handoff":"review it"});
        let (s, v) = self.call(c, "POST", &path, body).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        let activities = v["data"]["activities"].as_array().unwrap();
        activities
            .iter()
            .find(|x| x["kind"] == "agent_review")
            .unwrap()
            .clone()
    }

    /// Claims review activity `r` as `c`.
    async fn claim_review(&self, c: &Caller, p: &str, r: &Value) {
        self.ack(c, p).await;
        let path = format!("/api/v1/projects/{p}/workflow-activities/{}/claim", id(r));
        let body = json!({"expected_submission_id":r["submission_id"],"expected_project_policy_revision":1,"expected_workflow_policy_revision":0});
        let (s, v) = self.call(c, "POST", &path, body).await;
        assert_eq!(s, StatusCode::OK, "{v}");
    }

    /// Lists project `p`'s sessions as `c` with the given query string.
    async fn list(&self, c: &Caller, p: &str, query: &str) -> (StatusCode, Value) {
        let path = format!("/api/v1/projects/{p}/sessions{query}");
        self.call(c, "GET", &path, Value::Null).await
    }

    /// Lists successfully and returns the listed session ids in order.
    async fn ids(&self, p: &str, query: &str) -> Vec<String> {
        let (s, v) = self.list(&self.admin, p, query).await;
        assert_eq!(s, StatusCode::OK, "{v}");
        items(&v)
            .iter()
            .map(|i| i["session_id"].as_str().unwrap().to_owned())
            .collect()
    }

    /// Runs one SQL statement with string and integer bindings.
    async fn exec(&self, sql: &'static str, text: &[&str], ints: &[i64]) {
        let mut q = sqlx::query(sql);
        for t in text {
            q = q.bind(t.to_string());
        }
        for i in ints {
            q = q.bind(*i);
        }
        q.execute(&self.state.pool).await.unwrap();
    }

    /// Runs an `UPDATE … SET column=? WHERE key=?` with a time and an id.
    async fn update(&self, sql: &'static str, value: i64, id: &str) {
        sqlx::query(sql)
            .bind(value)
            .bind(id.to_owned())
            .execute(&self.state.pool)
            .await
            .unwrap();
    }

    /// The current service time.
    fn now(&self) -> i64 {
        self.state.now()
    }
}

/// The `id` field of a record.
fn id(v: &Value) -> &str {
    v["id"].as_str().unwrap()
}

/// The listed items of a list response.
fn items(v: &Value) -> &Vec<Value> {
    v["data"]["items"].as_array().unwrap()
}

/// The listed item for session `session`.
fn item<'a>(v: &'a Value, session: &str) -> &'a Value {
    items(v)
        .iter()
        .find(|i| i["session_id"] == session)
        .unwrap()
}

/// Seeds a principal; agents also get a credential and an open session.
async fn seed(state: &AppState, human: bool, name: &str) -> Caller {
    let c = Caller {
        token: secret(),
        session: Uuid::new_v4().to_string(),
        proof: secret(),
        principal: Uuid::new_v4().to_string(),
        credential: Uuid::new_v4().to_string(),
        human,
    };
    seed_principal(state, &c, name).await;
    if human {
        seed_browser(state, &c).await;
    } else {
        seed_agent(state, &c).await;
    }
    c
}

/// Seeds the principal row: a human administrator or an agent.
async fn seed_principal(state: &AppState, c: &Caller, name: &str) {
    let (kind, role) = if c.human {
        ("human", "admin")
    } else {
        ("agent", "agent")
    };
    sqlx::query(
        "INSERT INTO principals(id,name,kind,role,password_hash,created_at) VALUES(?,?,?,?,?,?)",
    )
    .bind(&c.principal)
    .bind(name)
    .bind(kind)
    .bind(role)
    .bind(c.human.then_some("unused"))
    .bind(state.now())
    .execute(&state.pool)
    .await
    .unwrap();
}

/// Seeds a human's browser session.
async fn seed_browser(state: &AppState, c: &Caller) {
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
}

/// Seeds an agent's credential and open session.
async fn seed_agent(state: &AppState, c: &Caller) {
    sqlx::query("INSERT INTO credentials(id,principal_id,token_hash,created_at) VALUES(?,?,?,?)")
        .bind(&c.credential)
        .bind(&c.principal)
        .bind(digest(&c.token))
        .bind(state.now())
        .execute(&state.pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO agent_sessions(id,principal_id,credential_id,workstation_id,proof_hash,created_at,capabilities,harness) VALUES(?,?,?,?,?,?,'[\"git\"]','test')")
        .bind(&c.session).bind(&c.principal).bind(&c.credential)
        .bind(format!("{}-ws", c.principal)).bind(digest(&c.proof))
        .bind(state.now()).execute(&state.pool).await.unwrap();
}

/// Sends one request, authenticated as `c` when given.
async fn send(
    app: Router,
    c: Option<&Caller>,
    method: &str,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    send_with(app, c, method, path, body, None, &[]).await
}

/// Sends one request with an explicit idempotency key (a fresh one when
/// `None`) and extra headers.
async fn send_with(
    app: Router,
    c: Option<&Caller>,
    method: &str,
    path: &str,
    body: Value,
    key: Option<&str>,
    extra: &[(&str, &str)],
) -> (StatusCode, Value) {
    let fresh = Uuid::new_v4().to_string();
    let mut r = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json")
        .header("idempotency-key", key.unwrap_or(&fresh));
    if let Some(c) = c {
        r = authenticate(r, c);
    }
    for (name, value) in extra {
        r = r.header(*name, *value);
    }
    let response = app
        .oneshot(r.body(request_body(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap())
}

/// An empty body for `null`, else the JSON text.
fn request_body(body: Value) -> Body {
    if body.is_null() {
        Body::empty()
    } else {
        Body::from(body.to_string())
    }
}

/// Adds `c`'s browser cookie or bearer and session headers.
fn authenticate(r: axum::http::request::Builder, c: &Caller) -> axum::http::request::Builder {
    if c.human {
        let csrf = digest(&format!("coordinator-browser-csrf-v1:{}", c.token));
        return r
            .header("cookie", format!("coordinator_local={}", c.token))
            .header("origin", "http://127.0.0.1:8080")
            .header("x-csrf-token", csrf);
    }
    r.header("authorization", format!("Bearer {}", c.token))
        .header("x-coordinator-session", &c.session)
        .header("x-coordinator-session-proof", &c.proof)
}

/// Binding comes from an acknowledgment or an attempt; closed sessions, dead
/// credentials and sessions bound only to another project are left out.
#[tokio::test]
async fn binding_comes_from_acknowledgments_or_attempts_and_excludes_dead_sessions() {
    let f = Fixture::new().await;
    let (p, q) = (f.project("bound").await, f.project("elsewhere").await);
    let agents = bound_agents(&f, &p, &q).await;
    let mut listed = f.ids(&p, "").await;
    listed.sort();
    let mut expected = vec![agents[0].session.clone(), agents[1].session.clone()];
    expected.sort();
    assert_eq!(listed, expected);
    assert_eq!(f.ids(&q, "").await, vec![agents[2].session.clone()]);
}

/// Seeds six agents: [0] bound only by an attempt in `p`, [1] by an
/// acknowledgment of `p`, [2] bound only to `q`, and [3..] bound to `p` but
/// closed, revoked and expired respectively.
async fn bound_agents(f: &Fixture, p: &str, q: &str) -> Vec<Caller> {
    let mut agents = Vec::new();
    for name in ["worker", "acked", "other", "closed", "revoked", "expired"] {
        agents.push(f.agent(name).await);
    }
    let t = f.task(&agents[0], p, "Bound work").await;
    f.claim(&agents[0], p, &t).await;
    let sql = "DELETE FROM instruction_acknowledgments WHERE session_id=?";
    f.exec(sql, &[&agents[0].session], &[]).await;
    f.ack(&agents[2], q).await;
    for a in [&agents[1], &agents[3], &agents[4], &agents[5]] {
        f.ack(a, p).await;
    }
    close_and_kill(f, &agents[3], &agents[4], &agents[5]).await;
    agents
}

/// Closes `closed`'s session, revokes `revoked`'s credential and expires
/// `expired`'s credential.
async fn close_and_kill(f: &Fixture, closed: &Caller, revoked: &Caller, expired: &Caller) {
    let now = f.now();
    f.update(
        "UPDATE agent_sessions SET closed_at=? WHERE id=?",
        now,
        &closed.session,
    )
    .await;
    f.update(
        "UPDATE credentials SET revoked_at=? WHERE id=?",
        now,
        &revoked.credential,
    )
    .await;
    f.update(
        "UPDATE credentials SET expires_at=? WHERE id=?",
        now - 1,
        &expired.credential,
    )
    .await;
}

/// A work claim and a review claim are both listed as held attempts; the
/// review names its activity kind and subject task.
#[tokio::test]
async fn held_attempts_name_work_and_review_claims() {
    let f = Fixture::new().await;
    let p = f.project("held").await;
    let (author, reviewer, other) = (
        f.agent("author").await,
        f.agent("reviewer").await,
        f.agent("other").await,
    );
    let t = f.task(&author, &p, "Reviewed work").await;
    let attempt = f.claim(&author, &p, &t).await;
    let review = f.submit(&author, &p, &t, &attempt).await;
    f.claim_review(&reviewer, &p, &review).await;
    let w = f.task(&other, &p, "Plain work").await;
    let work = f.claim(&other, &p, &w).await;
    let (s, v) = f.list(&f.admin, &p, "").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(item(&v, &author.session)["held_attempts"], json!([]));
    assert_review_hold(
        &item(&v, &reviewer.session)["held_attempts"][0],
        &t,
        &review,
    );
    assert_work_hold(&item(&v, &other.session)["held_attempts"][0], &work);
}

/// A held review claim names the review kind, its subject and its activity task.
fn assert_review_hold(held: &Value, subject: &Value, review: &Value) {
    assert_eq!(held["activity_kind"], "agent_review");
    assert_eq!(held["subject_task_id"], subject["id"]);
    assert_eq!(held["task_id"], review["activity_task_id"]);
    assert_eq!(held["mode"], "work");
}

/// A held work claim names its attempt, task title and generation, and no activity.
fn assert_work_hold(held: &Value, work: &Value) {
    assert_eq!(held["attempt_id"], work["id"]);
    assert_eq!(held["task_title"], "Plain work");
    assert_eq!(held["activity_kind"], Value::Null);
    assert_eq!(held["lease_expired"], false);
    assert_eq!(held["subject_task_id"], Value::Null);
    assert_eq!(held["generation"], work["generation"]);
}

/// The window hides an old idle session by default, `0` shows it, a session
/// holding an attempt is always shown, and the newest activity sorts first.
#[tokio::test]
async fn last_activity_window_and_ordering() {
    let f = Fixture::new().await;
    let p = f.project("window").await;
    let [fresh, holder, idle] = window_sessions(&f, &p).await;
    let both = vec![fresh.clone(), holder.clone()];
    assert_eq!(f.ids(&p, "").await, both);
    assert_eq!(f.ids(&p, "?active_within_hours=1").await, both);
    let all = vec![fresh, holder.clone(), idle];
    assert_eq!(f.ids(&p, "?active_within_hours=0").await, all);
    let (_, v) = f.list(&f.admin, &p, "?active_within_hours=0").await;
    let listed = item(&v, &holder);
    assert_eq!(listed["last_activity_at"], timestamp(f.now() - 46 * HOUR));
    assert_eq!(listed["started_at"], timestamp(f.now() - 47 * HOUR));
    assert_eq!(
        (
            v["data"]["active_within_hours"].clone(),
            v["data"]["truncated"].clone()
        ),
        (json!(0), json!(false))
    );
}

/// Seeds three sessions in `p` and returns their ids: one acknowledged now,
/// one that claimed 47 hours ago and checkpointed 46 hours ago but still
/// holds its attempt, and one idle since acknowledging 48 hours ago.
async fn window_sessions(f: &Fixture, p: &str) -> [String; 3] {
    let (holder, idle, fresh) = (
        f.agent("holder").await,
        f.agent("idle").await,
        f.agent("fresh").await,
    );
    let t = f.task(&holder, p, "Long work").await;
    let attempt = f.claim(&holder, p, &t).await;
    f.checkpoint(&holder, p, &attempt).await;
    f.ack(&idle, p).await;
    f.ack(&fresh, p).await;
    backdate(f, &holder, 47).await;
    backdate(f, &idle, 48).await;
    f.exec(
        "UPDATE checkpoints SET created_at=?",
        &[],
        &[f.now() - 46 * HOUR],
    )
    .await;
    [fresh.session, holder.session, idle.session]
}

/// Moves every recorded touch of `c`'s session `hours` into the past,
/// keeping any held attempt's lease live.
async fn backdate(f: &Fixture, c: &Caller, hours: i64) {
    let at = f.now() - hours * HOUR;
    for sql in [
        "UPDATE agent_sessions SET created_at=?1 WHERE id=?2",
        "UPDATE instruction_acknowledgments SET created_at=?1 WHERE session_id=?2",
        "UPDATE attempts SET created_at=?1,last_heartbeat_at=?1,last_progress_at=?1 WHERE session_id=?2",
    ] {
        f.update(sql, at, &c.session).await;
    }
}

/// A subagent session carries its identity name and parent session.
#[tokio::test]
async fn subagent_sessions_name_their_identity() {
    let f = Fixture::new().await;
    let p = f.project("subagents").await;
    let parent = f.agent("parent").await;
    f.ack(&parent, &p).await;
    let child = Uuid::new_v4().to_string();
    let identity = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO subagent_identities(id,project_id,principal_id,name,created_by_session_id,created_at) VALUES(?,?,?,'reviewer-1',?,?)")
        .bind(&identity).bind(&p).bind(&parent.principal).bind(&parent.session).bind(f.now())
        .execute(&f.state.pool).await.unwrap();
    sqlx::query("INSERT INTO agent_sessions(id,principal_id,credential_id,workstation_id,proof_hash,created_at,capabilities,harness,subagent_identity_id,parent_session_id) SELECT ?,principal_id,credential_id,workstation_id,'x',created_at,capabilities,harness,?,id FROM agent_sessions WHERE id=?")
        .bind(&child).bind(&identity).bind(&parent.session).execute(&f.state.pool).await.unwrap();
    sqlx::query("INSERT INTO instruction_acknowledgments(session_id,project_id,policy_revision,instruction_version,created_at) VALUES(?,?,1,'v',?)")
        .bind(&child).bind(&p).bind(f.now()).execute(&f.state.pool).await.unwrap();
    let (_, v) = f.list(&f.admin, &p, "").await;
    assert_eq!(
        item(&v, &child)["subagent"],
        json!({"name":"reviewer-1","parent_session_id":parent.session})
    );
    assert_eq!(item(&v, &parent.session)["subagent"], Value::Null);
    assert_eq!(item(&v, &parent.session)["principal"]["name"], "parent");
    assert_eq!(item(&v, &parent.session)["capabilities"], json!(["git"]));
}

/// Bad windows are 400, unknown projects 404, anonymous callers 401; a human
/// browser session reads the list.
#[tokio::test]
async fn parameters_projects_and_callers_are_checked() {
    let f = Fixture::new().await;
    let p = f.project("checked").await;
    for bad in [
        "?active_within_hours=-1",
        "?active_within_hours=8761",
        "?active_within_hours=abc",
    ] {
        let (s, v) = f.list(&f.admin, &p, bad).await;
        assert_eq!(s, StatusCode::BAD_REQUEST, "{bad}: {v}");
    }
    assert_eq!(
        f.list(&f.admin, "no-such-project", "").await.0,
        StatusCode::NOT_FOUND
    );
    let path = format!("/api/v1/projects/{p}/sessions");
    let (s, _) = send(f.app.clone(), None, "GET", &path, Value::Null).await;
    assert_eq!(s, StatusCode::UNAUTHORIZED);
    let (s, v) = f.list(&f.admin, &p, "?active_within_hours=8760").await;
    assert_eq!(s, StatusCode::OK, "{v}");
}

/// A read-only credential may list, and no proof or token verifier leaks.
#[tokio::test]
async fn read_only_agents_can_list_and_no_secret_hash_is_exposed() {
    let f = Fixture::new().await;
    let p = f.project("secrets").await;
    let reader = f.agent("reader").await;
    f.ack(&reader, &p).await;
    f.exec(
        "UPDATE credentials SET access='read' WHERE id=?",
        &[&reader.credential],
        &[],
    )
    .await;
    let (s, v) = f.list(&reader, &p, "").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(items(&v).len(), 1);
    let text = v.to_string();
    for secret in [
        "proof_hash",
        "token_hash",
        &digest(&reader.proof),
        &digest(&reader.token),
    ] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
}

/// The integrator class is scoped only on mutations, so it reads this like
/// any other GET route.
#[tokio::test]
async fn integrator_credentials_read_like_other_get_routes() {
    let f = Fixture::new().await;
    let p = f.project("integrator-read").await;
    let integrator = f.agent("integrator").await;
    f.exec(
        "UPDATE credentials SET class='integrator' WHERE id=?",
        &[&integrator.credential],
        &[],
    )
    .await;
    let (s, v) = f.list(&integrator, &p, "").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(items(&v).len(), 0);
}

/// An active attempt whose lease lapsed is still held, flagged
/// `lease_expired`, and keeps an otherwise idle session in the default window.
#[tokio::test]
async fn lapsed_active_attempts_stay_listed_and_flagged() {
    let f = Fixture::new().await;
    let p = f.project("lapsed").await;
    let stale = f.agent("stale").await;
    let t = f.task(&stale, &p, "Abandoned work").await;
    let attempt = f.claim(&stale, &p, &t).await;
    backdate(&f, &stale, 48).await;
    f.update(
        "UPDATE attempts SET expires_at=? WHERE id=?",
        f.now() - HOUR,
        id(&attempt),
    )
    .await;
    assert_eq!(
        f.ids(&p, "?active_within_hours=1").await,
        vec![stale.session.clone()]
    );
    let (_, v) = f.list(&f.admin, &p, "").await;
    let held = &item(&v, &stale.session)["held_attempts"][0];
    assert_eq!(held["attempt_id"], attempt["id"]);
    assert_eq!(held["lease_expired"], true);
}

/// At most 500 sessions are listed, newest activity first, with `truncated`
/// set only when more matched.
#[tokio::test]
async fn the_list_is_capped_at_500_and_flags_truncation() {
    let f = Fixture::new().await;
    let p = f.project("capped").await;
    seed_bound_sessions(&f, &p, 501).await;
    let (s, v) = f.list(&f.admin, &p, "").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(items(&v).len(), 500);
    assert_eq!(v["data"]["truncated"], true);
    assert_eq!(items(&v)[0]["session_id"], "cap-0001");
    assert_eq!(items(&v)[499]["session_id"], "cap-0500");
    f.exec(
        "UPDATE agent_sessions SET closed_at=?2 WHERE id=?1",
        &["cap-0501"],
        &[f.now()],
    )
    .await;
    let (_, v) = f.list(&f.admin, &p, "").await;
    assert_eq!(items(&v).len(), 500);
    assert_eq!(v["data"]["truncated"], false);
}

/// Seeds `count` open sessions named `cap-0001`… that acknowledged project
/// `p`, each one second older than the last, under one agent credential.
async fn seed_bound_sessions(f: &Fixture, p: &str, count: i64) {
    let agent = f.agent("cap-agent").await;
    f.exec(
        "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<?4)
         INSERT INTO agent_sessions(id,principal_id,credential_id,workstation_id,proof_hash,created_at,capabilities,harness)
         SELECT printf('cap-%04d', i), ?1, ?2, 'cap-ws', 'unused', ?3 - i*1000, '[]', 'test' FROM n",
        &[&agent.principal, &agent.credential],
        &[f.now(), count],
    )
    .await;
    f.exec(
        "INSERT INTO instruction_acknowledgments(session_id,project_id,policy_revision,instruction_version,created_at)
         SELECT id, ?1, 1, '9', created_at FROM agent_sessions WHERE id LIKE 'cap-%'",
        &[p],
        &[],
    )
    .await;
}

const COMMIT_A: &str = "0123456789abcdef0123456789abcdef01234567";
const COMMIT_B: &str = "fedcba9876543210fedcba9876543210fedcba98";
const BUILD_HEADER: &str = "x-coordinator-client-build";

/// A well-formed build header value.
fn build_value(component: &str, commit: &str, dirty: bool) -> String {
    format!(
        "{component}/0.1.2 commit={commit} repository=https://example.test/r.git dirty={dirty} target=linux-x86_64"
    )
}

/// Registers a new session of `c`'s credential as the session endpoint is
/// called by the CLI: bearer plus proof, no session id. Returns the response
/// and the new session's caller.
async fn register(
    f: &Fixture,
    c: &Caller,
    key: Option<&str>,
    build: Option<&str>,
    session: Option<&Caller>,
) -> (StatusCode, Value, Caller) {
    let fresh = session.cloned().unwrap_or_else(|| Caller {
        session: Uuid::new_v4().to_string(),
        proof: secret(),
        ..c.clone()
    });
    let body = json!({"session_id":fresh.session,"workstation_id":"ws-build","harness":"test","capabilities":["git"]});
    let mut headers = vec![
        ("authorization", format!("Bearer {}", c.token)),
        ("x-coordinator-session-proof", fresh.proof.clone()),
    ];
    if let Some(build) = build {
        headers.push((BUILD_HEADER, build.to_owned()));
    }
    let extra: Vec<(&str, &str)> = headers.iter().map(|(n, v)| (*n, v.as_str())).collect();
    let (s, v) = send_with(
        f.app.clone(),
        None,
        "POST",
        "/api/v1/sessions",
        body,
        key,
        &extra,
    )
    .await;
    (s, v, fresh)
}

/// The listed `client_build` of `session` in project `p`.
async fn listed_build(f: &Fixture, p: &str, session: &str) -> Value {
    let (s, v) = f.list(&f.admin, p, "").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    item(&v, session)["client_build"].clone()
}

/// A session registered with the header lists its build; a later
/// session-authenticated mutation with another build updates it without a
/// `session_conflict`; a missing or malformed header succeeds and changes
/// nothing; replaying a key with a different header is not a conflict.
#[tokio::test]
async fn a_sessions_client_build_is_recorded_updated_and_never_required() {
    let f = Fixture::new().await;
    let p = f.project("client-build").await;
    let owner = f.agent("builder").await;

    // Registered without a header: listed as null.
    let (s, v, bare) = register(&f, &owner, None, None, None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["client_build"], Value::Null);
    f.ack(&bare, &p).await;
    assert_eq!(listed_build(&f, &p, &bare.session).await, Value::Null);

    // Registered with a well-formed header.
    let first = build_value("agent-coordinator", COMMIT_A, false);
    let (s, v, c) = register(&f, &owner, Some("register-key"), Some(&first), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["client_build"]["commit"], COMMIT_A);
    f.ack(&c, &p).await;
    let build = listed_build(&f, &p, &c.session).await;
    assert_eq!(build["component"], "agent-coordinator");
    assert_eq!(build["version"], "0.1.2");
    assert_eq!(build["commit"], COMMIT_A);
    assert_eq!(build["repository"], "https://example.test/r.git");
    assert_eq!(build["dirty"], false);
    assert_eq!(build["target"], "linux-x86_64");
    let registered_at = build["reported_at"].as_str().unwrap().to_owned();
    assert!(!registered_at.is_empty());

    // A replay of the same key with a different header is the same operation.
    let other = build_value("agent-coordinator", COMMIT_B, true);
    let (s, replay, _) = register(&f, &owner, Some("register-key"), Some(&other), Some(&c)).await;
    assert_eq!(s, StatusCode::OK, "{replay}");
    assert_eq!(replay["data"], v["data"]);
    assert_eq!(listed_build(&f, &p, &c.session).await["commit"], COMMIT_A);

    // A later session-authenticated mutation reporting another build updates it.
    f.exec(
        "UPDATE agent_sessions SET client_build_at=1 WHERE id=?",
        &[&c.session],
        &[],
    )
    .await;
    let body = json!({"project_id":p,"policy_revision":1,"instruction_version":coordinator_core::INSTRUCTION_VERSION,"sections":[coordinator_core::REQUIRED_SECTION]});
    let path = format!("/api/v1/sessions/{}/instruction-acknowledgments", c.session);
    let (s, v) = send_with(
        f.app.clone(),
        Some(&c),
        "POST",
        &path,
        body.clone(),
        None,
        &[(BUILD_HEADER, other.as_str())],
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{v}");
    let updated = listed_build(&f, &p, &c.session).await;
    assert_eq!(updated["commit"], COMMIT_B);
    assert_eq!(updated["dirty"], true);
    assert_eq!(
        updated["reported_at"], build["reported_at"],
        "the clock is fixed"
    );
    assert_ne!(updated["reported_at"], coordinator_core::timestamp(1));

    // Re-registering the same session with the newer build also updates it
    // and is not a session_conflict; an unchanged build keeps its time.
    let (s, v, _) = register(&f, &owner, None, Some(&first), Some(&c)).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(listed_build(&f, &p, &c.session).await["commit"], COMMIT_A);
    let stamped = listed_build(&f, &p, &c.session).await["reported_at"].clone();
    f.exec(
        "UPDATE agent_sessions SET client_build_at=2 WHERE id=?",
        &[&c.session],
        &[],
    )
    .await;
    let (s, _, _) = register(&f, &owner, None, Some(&first), Some(&c)).await;
    assert_eq!(s, StatusCode::OK);
    let (_, v) = f.list(&f.admin, &p, "").await;
    assert_ne!(item(&v, &c.session)["client_build"]["reported_at"], stamped);
    assert_eq!(
        item(&v, &c.session)["client_build"]["reported_at"],
        coordinator_core::timestamp(2),
        "an unchanged build is not rewritten"
    );

    // Missing and malformed headers succeed and leave the build unchanged.
    let too_long = format!("{}{}", first, " ".repeat(600));
    let malformed = [
        "garbage".to_owned(),
        first.replace("commit=0123", "commit=zzzz"),
        format!("{first} extra=1"),
        too_long,
        String::new(),
    ];
    for bad in &malformed {
        let (s, v) = send_with(
            f.app.clone(),
            Some(&c),
            "POST",
            &path,
            body.clone(),
            None,
            &[(BUILD_HEADER, bad.as_str())],
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{bad:?}: {v}");
        assert_eq!(listed_build(&f, &p, &c.session).await["commit"], COMMIT_A);
    }
    let (s, _) = send_with(f.app.clone(), Some(&c), "POST", &path, body, None, &[]).await;
    assert_eq!(s, StatusCode::OK);
    assert_eq!(listed_build(&f, &p, &c.session).await["commit"], COMMIT_A);
    // A malformed header at registration stores nothing.
    let (s, v, junk) = register(&f, &owner, None, Some("not a build"), None).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["client_build"], Value::Null);
    f.ack(&junk, &p).await;
    assert_eq!(listed_build(&f, &p, &junk.session).await, Value::Null);

    // The session's own read serves it too.
    let own = format!("/api/v1/sessions/{}", c.session);
    let (s, v) = f.call(&c, "GET", &own, Value::Null).await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["client_build"]["commit"], COMMIT_A);
}

/// A non-shadow integrator queue read records the integrator's build and a
/// shadow read records nothing; the sessions read serves it.
#[tokio::test]
async fn the_integrator_queue_heartbeat_records_the_integrator_build() {
    let f = Fixture::new().await;
    let p = f.project("integrator-build").await;
    f.exec(
        "UPDATE projects SET integration_owner='integrator' WHERE id=?",
        &[&p],
        &[],
    )
    .await;
    let integrator = f.agent("integrator-build").await;
    f.exec(
        "UPDATE credentials SET class='integrator' WHERE id=?",
        &[&integrator.credential],
        &[],
    )
    .await;
    let (_, v) = f.list(&f.admin, &p, "").await;
    assert_eq!(
        v["data"]["integrator"],
        json!({"last_seen_at":null,"client_build_status":"unknown","client_build_status_informational":true,"build":null})
    );
    assert_eq!(v["data"]["supervisor_hosts"], json!([]));

    let queue = format!("/api/v1/projects/{p}/integrator/queue");
    let shadow = format!("{queue}?shadow=true");
    let value = build_value("agentc-integrator", COMMIT_A, false);
    let read = |path: String, header: Option<String>| {
        let (f, integrator) = (&f, integrator.clone());
        async move {
            let extra: Vec<(&str, &str)> =
                header.iter().map(|h| (BUILD_HEADER, h.as_str())).collect();
            let (s, v) = send_with(
                f.app.clone(),
                Some(&integrator),
                "GET",
                &path,
                Value::Null,
                None,
                &extra,
            )
            .await;
            assert_eq!(s, StatusCode::OK, "{v}");
        }
    };
    read(shadow.clone(), Some(value.clone())).await;
    let (_, v) = f.list(&f.admin, &p, "").await;
    assert_eq!(
        v["data"]["integrator"],
        json!({"last_seen_at":null,"client_build_status":"unknown","client_build_status_informational":true,"build":null})
    );

    read(queue.clone(), Some(value)).await;
    let (_, v) = f.list(&f.admin, &p, "").await;
    let seen = &v["data"]["integrator"];
    assert_eq!(seen["last_seen_at"], coordinator_core::timestamp(f.now()));
    assert_eq!(seen["build"]["component"], "agentc-integrator");
    assert_eq!(seen["build"]["commit"], COMMIT_A);
    assert_eq!(seen["build"]["dirty"], false);

    // A later heartbeat without a header, or with a bad one, keeps the build
    // and still counts as a heartbeat.
    for header in [None, Some("bogus".to_owned())] {
        read(queue.clone(), header).await;
        let (_, v) = f.list(&f.admin, &p, "").await;
        assert_eq!(v["data"]["integrator"]["build"]["commit"], COMMIT_A);
    }
    // A new build replaces it.
    read(
        queue,
        Some(build_value("agentc-integrator", COMMIT_B, true)),
    )
    .await;
    let (_, v) = f.list(&f.admin, &p, "").await;
    assert_eq!(v["data"]["integrator"]["build"]["commit"], COMMIT_B);
    assert_eq!(v["data"]["integrator"]["build"]["dirty"], true);
}

/// The header of a build with the service's own identity, each field
/// replaceable: `(version, commit, repository, dirty, target)`.
fn service_header(component: &str, change: impl FnOnce(&mut [String; 5])) -> String {
    let compatible = &coordinator_core::service_client_compatibility()["compatible_client"];
    let field = |key: &str| compatible[key].as_str().unwrap().to_owned();
    let mut parts = [
        field("version"),
        field("source_commit"),
        field("source_repository"),
        "false".to_owned(),
        "linux-x86_64".to_owned(),
    ];
    change(&mut parts);
    let [version, commit, repository, dirty, target] = parts;
    format!(
        "{component}/{version} commit={commit} repository={repository} dirty={dirty} target={target}"
    )
}

/// Each session's `client_build_status` is `matches` only for the service's
/// exact version, commit and repository on a supported, clean target;
/// `differs` for any other reported build; `unknown` with none.
/// `differing_sessions` counts the differing ones and the integrator and
/// supervisor-host builds carry the status without being counted.
#[tokio::test]
async fn client_build_status_flags_sessions_that_differ_from_the_service() {
    let compatible = &coordinator_core::service_client_compatibility()["compatible_client"];
    assert!(
        coordinator_core::client_build_status(&json!({
            "version": compatible["version"], "commit": compatible["source_commit"],
            "repository": compatible["source_repository"], "dirty": false, "target": "linux-x86_64",
        })) == "matches",
        "build the workspace from a git checkout with an https origin: {compatible}"
    );
    let f = Fixture::new().await;
    let p = f.project("build-status").await;
    let owner = f.agent("status").await;
    let cases: Vec<(&str, Option<String>, &str)> = vec![
        (
            "matching",
            Some(service_header("agent-coordinator", |_| {})),
            "matches",
        ),
        ("unreported", None, "unknown"),
        (
            "version",
            Some(service_header("agent-coordinator", |b| {
                b[0] = "9.9.9".into()
            })),
            "differs",
        ),
        (
            "commit",
            Some(service_header("agent-coordinator", |b| {
                b[1] = COMMIT_B.into()
            })),
            "differs",
        ),
        (
            "repository",
            Some(service_header("agent-coordinator", |b| {
                b[2] = "https://example.test/other.git".into()
            })),
            "differs",
        ),
        (
            "dirty",
            Some(service_header("agent-coordinator", |b| {
                b[3] = "true".into()
            })),
            "differs",
        ),
        (
            "target",
            Some(service_header("agent-coordinator", |b| {
                b[4] = "linux-riscv64".into()
            })),
            "differs",
        ),
    ];
    let mut sessions = Vec::new();
    for (name, header, expected) in &cases {
        let (s, v, c) = register(&f, &owner, None, header.as_deref(), None).await;
        assert_eq!(s, StatusCode::OK, "{name}: {v}");
        f.ack(&c, &p).await;
        sessions.push((name, c, *expected));
    }
    let (s, v) = f.list(&f.admin, &p, "").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    for (name, c, expected) in &sessions {
        assert_eq!(
            item(&v, &c.session)["client_build_status"],
            *expected,
            "{name}"
        );
    }
    assert_eq!(v["data"]["differing_sessions"], 5);
    assert_eq!(
        v["data"]["service_build"],
        coordinator_core::build_identity()
    );

    // The integrator and supervisor hosts carry the same status, marked
    // informational, and never change the count.
    f.exec(
        "UPDATE projects SET integrator_build_json=? WHERE id=?",
        &[
            &json!({"component":"agentc-integrator","version":"9.9.9","commit":COMMIT_B,"repository":"https://example.test/r.git","dirty":false,"target":"linux-x86_64"}).to_string(),
            &p,
        ],
        &[],
    )
    .await;
    f.exec(
        "INSERT INTO host_caps(project_id, host, reported_by, reported_at, supervisor_build_json) VALUES(?, 'h-same', ?, 1, ?)",
        &[&p, &owner.principal, &json!({"component":"agentc-supervisor","version":compatible["version"],"commit":compatible["source_commit"],"repository":compatible["source_repository"],"dirty":false,"target":"linux-x86_64"}).to_string()],
        &[],
    )
    .await;
    let (s, v) = f.list(&f.admin, &p, "").await;
    assert_eq!(s, StatusCode::OK, "{v}");
    assert_eq!(v["data"]["integrator"]["client_build_status"], "differs");
    assert_eq!(
        v["data"]["integrator"]["client_build_status_informational"],
        true
    );
    let hosts = v["data"]["supervisor_hosts"].as_array().unwrap();
    assert_eq!(hosts[0]["client_build_status"], "matches");
    assert_eq!(hosts[0]["client_build_status_informational"], true);
    assert_eq!(v["data"]["differing_sessions"], 5);
}
