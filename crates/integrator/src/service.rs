//! Typed calls to the coordinator's integrator routes (P4 S1/S2, and the
//! revert routes of S4). Every call uses the `class=integrator` bearer
//! credential and no session. Refusals (non-2xx replies with an error code)
//! are returned as values, not errors, because most of them steer the loop
//! rather than stop it. Any other failure to get an answer from the service
//! is a [`ServiceFailure`], which aborts the cycle (see [`is_service_failure`]).
use crate::state::target_key;
use anyhow::{Context, Result, anyhow};
use coordinator_client::{ApiResponse, CoordinatorClient};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

/// One approved, pins-current subject waiting for integration.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct QueueItem {
    pub subject_task_id: String,
    pub submission_id: String,
    pub title: String,
    pub priority: i64,
    pub candidate_revision: String,
    pub candidate_ref: Option<String>,
    pub reviewed_base: String,
    pub repository_url: String,
    pub target_branch: String,
    #[serde(default)]
    pub results: Vec<ResultRecord>,
    /// Set when the subject is a mechanical revert task (its id): a
    /// reproduced check failure then reports the revert not mechanical
    /// instead of revising it.
    #[serde(default)]
    pub revert_task_id: Option<String>,
    /// Landings on this item's target that a revert undid; a no-op that
    /// re-lands one of their commits is revised `reverted_in_history`.
    #[serde(default)]
    pub reverted: Vec<RevertedLanding>,
}

/// The landing range of a result a revert task (not canceled) targets.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct RevertedLanding {
    pub revert_task_id: String,
    pub result_id: String,
    pub landing_range: Vec<String>,
    #[serde(default)]
    pub repository_url: Option<String>,
    #[serde(default)]
    pub target_branch: Option<String>,
}

/// A revert task awaiting the integrator's mechanical candidate.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct RevertItem {
    /// The revert task id.
    pub id: String,
    pub title: String,
    pub priority: i64,
    #[serde(default)]
    pub repository_url: Option<String>,
    #[serde(default)]
    pub target_branch: Option<String>,
    pub target: RevertTarget,
}

/// The published result a revert undoes.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct RevertTarget {
    pub submission_id: String,
    pub result_id: String,
    pub original_task_id: String,
    pub r: String,
    pub t0: String,
    pub c: String,
    #[serde(default)]
    pub landing_range: Vec<String>,
}

impl RevertItem {
    /// The target the reverted result landed on; `None` when the service
    /// names no repository or branch for it.
    pub fn target(&self) -> Option<Target> {
        Some(Target {
            repository_url: self.repository_url.clone()?,
            target_branch: self.target_branch.clone()?,
        })
    }
}

/// A mechanical revert candidate (`POST …/integrator/reverts/{id}/candidate`).
#[derive(Debug, Clone, Serialize)]
pub struct RevertCandidate {
    pub t0: String,
    pub candidate_commit: String,
    pub candidate_tree: String,
    pub mechanical: bool,
    pub candidate_ref: String,
}

/// A pinned result: R computed from target tip T0 and candidate C.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct ResultRecord {
    pub id: String,
    pub submission_id: String,
    pub t0: String,
    pub t0_tree: String,
    pub c: String,
    pub r: String,
    pub r_tree: String,
    pub landing_range: Vec<String>,
    pub roster: Value,
    /// Set while push authority is outstanding for this result.
    #[serde(default)]
    pub authority_expires_at: Option<String>,
}

impl QueueItem {
    /// The target this item integrates into.
    pub fn target(&self) -> Target {
        Target {
            repository_url: self.repository_url.clone(),
            target_branch: self.target_branch.clone(),
        }
    }
}

/// A (repository, branch) pair the project integrates into.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct Target {
    pub repository_url: String,
    pub target_branch: String,
}

impl Target {
    /// The key this target's tip, freeze and episodes are stored under.
    pub fn key(&self) -> String {
        target_key(&self.repository_url, &self.target_branch)
    }
}

/// The queue plus the service's current required-check roster, the
/// targets the project integrates into (watched even with no items) and the
/// reverts awaiting a mechanical candidate.
#[derive(Debug, Clone, Deserialize)]
pub struct Queue {
    pub roster: ServiceRoster,
    #[serde(default)]
    pub targets: Vec<Target>,
    pub items: Vec<QueueItem>,
    #[serde(default)]
    pub reverts: Vec<RevertItem>,
}

impl Queue {
    /// The listed targets plus any other target an item or a revert names,
    /// each once.
    pub fn all_targets(&self) -> Vec<Target> {
        let mut all = self.targets.clone();
        let items = self.items.iter().map(QueueItem::target);
        let reverts = self.reverts.iter().filter_map(RevertItem::target);
        for target in items.chain(reverts) {
            if !all.contains(&target) {
                all.push(target);
            }
        }
        all
    }
}

/// The project's required-check identities as the service stores them.
#[derive(Debug, Clone, Deserialize)]
pub struct ServiceRoster {
    pub revision: i64,
    pub required_checks: Vec<Value>,
}

/// A service refusal: its code and structured details.
#[derive(Debug, Clone, PartialEq)]
pub struct Refusal {
    pub code: String,
    pub details: Value,
}

/// Either the reply's `data` or a refusal.
pub type Reply<T> = std::result::Result<T, Refusal>;

/// A new result to pin (`POST …/integrator/results`).
#[derive(Debug, Clone, Serialize)]
pub struct NewResult {
    pub submission_id: String,
    pub t0: String,
    pub t0_tree: String,
    pub c: String,
    pub r: String,
    pub r_tree: String,
    pub landing_range: Vec<String>,
    pub roster: Value,
}

/// One completed check run on R (`POST …/integrator/receipts`).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct Receipt {
    pub result_id: String,
    pub check_name: String,
    pub run_id: i64,
    pub run_attempt: i64,
    pub app_id: i64,
    pub head_sha: String,
    pub workflow_path: String,
    pub workflow_blob: String,
    pub conclusion: String,
}

/// A required check run still queued or in progress on R, as the
/// integrator's latest poll saw it (`POST …/integrator/check-progress`).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ProgressRun {
    pub check_name: String,
    /// `queued` until the job starts, then `in_progress`.
    pub status: &'static str,
    pub run_id: i64,
    pub run_attempt: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
}

/// Attested tip ancestry relative to a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ancestry {
    Contained,
    EqualT0,
    Moved,
}

impl Ancestry {
    /// The wire value of this ancestry.
    fn as_str(self) -> &'static str {
        match self {
            Self::Contained => "contained",
            Self::EqualT0 => "equal_t0",
            Self::Moved => "moved",
        }
    }
}

/// One attested observation (`POST …/integrator/observations`).
pub struct Observation<'a> {
    pub result_id: &'a str,
    pub tip: &'a str,
    pub ancestry: Ancestry,
    pub evidence: &'a str,
    pub nonce: &'a str,
    /// Why the remote refused the push and when the integrator tries again;
    /// sent only with an `equal_t0` observation.
    pub push_refusal: Option<&'a PushRefusalNote>,
}

/// A refused push as the observation reports it.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct PushRefusalNote {
    pub reason: String,
    pub attempts: u32,
    pub retry_after_seconds: u64,
}

/// One finding to report (`POST …/integrator/reports`); the service keeps
/// the first report per (kind, dedupe_key).
#[derive(Debug, Clone, Serialize)]
pub struct NewReport {
    pub kind: &'static str,
    pub dedupe_key: String,
    pub task_id: Option<String>,
    pub submission_id: Option<String>,
    pub result_id: Option<String>,
    pub details: Value,
}

/// A stored report as the service returns it.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct ReportRecord {
    pub id: String,
    pub kind: String,
    /// Set once a human resolved the report.
    #[serde(default)]
    pub resolved_at: Option<String>,
    /// True only for a resolved `privilege_gate` report a human allowed.
    #[serde(default)]
    pub allowed: bool,
}

/// One declared input path with its blob id in R and in X (`None` when the
/// path is absent there).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InputBlobs {
    pub path: String,
    pub r_blob: Option<String>,
    pub x_blob: Option<String>,
}

/// A failing check on R the integrator attests as exempt
/// (`POST …/integrator/exemptions`): its declared inputs are identical in R
/// and the target tip X, and the check fails on X too (`report_id` names the
/// target's `target_failing` report).
#[derive(Debug, Clone, Serialize)]
pub struct NewExemption {
    pub result_id: String,
    pub identity: String,
    pub check_name: String,
    pub r: String,
    pub x: String,
    pub report_id: String,
    pub inputs: Vec<InputBlobs>,
}

/// One check's declared input paths that are absent at the observed tip.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct MissingInputs {
    pub identity: String,
    pub missing: Vec<String>,
}

/// The declared input paths absent at a target's tip for one roster revision
/// (`POST …/integrator/input-observations`).
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct InputObservation {
    pub repository_url: String,
    pub target_branch: String,
    pub x: String,
    pub roster_revision: i64,
    pub checks: Vec<MissingInputs>,
}

/// A passing run of a check on the target tip, which resolves the open
/// `target_failing` report of that check
/// (`POST …/integrator/reports/{id}/target-passed`).
#[derive(Debug, Clone, Serialize)]
pub struct TargetPassed {
    pub x: String,
    pub run_id: i64,
    pub run_attempt: i64,
    pub conclusion: String,
    pub started_at: String,
}

/// An open report as the list route returns it.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct OpenReport {
    pub id: String,
    pub created_at: String,
    pub details: Value,
}

/// One page of reports.
#[derive(Debug, Deserialize)]
struct ReportPage {
    items: Vec<OpenReport>,
}

/// A failure to get an answer from the service: transport, an error status
/// that is not a coded 403/409 refusal (such as 401 or 500), or an
/// undecodable reply. It aborts the cycle instead of skipping one subject
/// (see [`crate::integrate::failed`]).
#[derive(Debug)]
pub struct ServiceFailure(String);

impl std::fmt::Display for ServiceFailure {
    /// Writes the failure's message.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ServiceFailure {}

/// True when `error` or any error in its source chain is a [`ServiceFailure`].
pub fn is_service_failure(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| cause.is::<ServiceFailure>())
}

/// Integrator API for one coordinator origin.
pub struct Service {
    client: CoordinatorClient,
}

#[derive(Deserialize)]
struct CredentialFile {
    #[serde(default)]
    credentials: Vec<CredentialEntry>,
}

#[derive(Deserialize)]
struct CredentialEntry {
    origin: String,
    token: String,
}

/// What an integrator revise cites: the result whose receipts reproduce a
/// `check_failed`, and the published result whose landing moved the target
/// under a `conflict` (the service may then serialize the subject after that
/// landing's task instead of parking it).
#[derive(Debug, Default, Clone, Copy)]
pub struct Cite<'a> {
    /// The result whose receipts reproduce a `check_failed`.
    pub result_id: Option<&'a str>,
    /// The published result whose landing moved the target (`conflict`).
    pub moved_by_result_id: Option<&'a str>,
}

impl Service {
    /// Builds a client from the matching entry of a CLI-format credentials file.
    pub fn from_credential_file(
        path: &Path,
        origin: &str,
        insecure_loopback: bool,
    ) -> Result<Self> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let file: CredentialFile =
            toml::from_str(&text).with_context(|| format!("parse {}", path.display()))?;
        let entry = file
            .credentials
            .into_iter()
            .find(|c| origin.is_empty() || c.origin == origin)
            .with_context(|| format!("no matching credential in {}", path.display()))?;
        let client = CoordinatorClient::new(&entry.origin, entry.token, insecure_loopback)
            .map_err(|error| anyhow!("coordinator client: {error}"))?;
        Ok(Self { client })
    }

    /// Reads the queue (also the integrator heartbeat).
    pub async fn queue(&self, project: &str) -> Result<Reply<Queue>> {
        let path = format!("/api/v1/projects/{project}/integrator/queue");
        let response = self.client.get(&path, None).await.map_err(transport)?;
        decode(response)
    }

    /// Pre-cutover queue view, without recording a live heartbeat.
    pub async fn shadow_queue(&self, project: &str) -> Result<Reply<Queue>> {
        let path = format!("/api/v1/projects/{project}/integrator/queue");
        let response = self
            .client
            .get_query(&path, &[("shadow", "true".into())], None)
            .await
            .map_err(transport)?;
        decode(response)
    }

    /// Pins a result; replays of the same (submission, t0) return the stored row.
    pub async fn record_result(
        &self,
        project: &str,
        result: &NewResult,
    ) -> Result<Reply<ResultRecord>> {
        let body = json!(result);
        self.post(project, "results", &body, &body_key("result", &body, ""))
            .await
    }

    /// Posts one check-run receipt for a result.
    pub async fn record_receipt(&self, project: &str, receipt: &Receipt) -> Result<Reply<Value>> {
        let body = json!(receipt);
        self.post(project, "receipts", &body, &body_key("receipt", &body, ""))
            .await
    }

    /// Replaces the result's snapshot of unfinished required check runs. A
    /// poll posts it with the time as `nonce`, so an unchanged snapshot is a
    /// fresh observation and not a replay of the last one.
    pub async fn record_progress(
        &self,
        project: &str,
        result: &ResultRecord,
        runs: &[ProgressRun],
        nonce: &str,
    ) -> Result<Reply<Value>> {
        let body = json!({"result_id": result.id, "head_sha": result.r, "runs": runs});
        self.post(
            project,
            "check-progress",
            &body,
            &body_key("progress", &body, nonce),
        )
        .await
    }

    /// Asks for push authority; `data.granted` may be false (back to review).
    pub async fn push_authority(&self, project: &str, result_id: &str) -> Result<Reply<Value>> {
        let key = format!("authority-{}", uuid::Uuid::new_v4());
        self.post(
            project,
            "push-authority",
            &json!({"result_id": result_id}),
            &key,
        )
        .await
    }

    /// Attests the observed target tip relative to a result. `nonce` names
    /// the authority grant being ended (empty when none was issued), so an
    /// identical observation after a later grant is not replayed from the
    /// earlier one's idempotency record.
    pub async fn observe(
        &self,
        project: &str,
        observation: &Observation<'_>,
    ) -> Result<Reply<Value>> {
        let mut body = json!({"result_id": observation.result_id, "tip": observation.tip,
            "ancestry": observation.ancestry.as_str(), "evidence": observation.evidence});
        if let (Some(refusal), Ancestry::EqualT0) = (observation.push_refusal, observation.ancestry)
        {
            body["push_refusal"] = json!(refusal);
        }
        let key = body_key("observe", &body, observation.nonce);
        self.post(project, "observations", &body, &key).await
    }

    /// Sends the subject back to its implementer (`conflict`, `check_failed`
    /// or `reverted_in_history`) with what the revise cites.
    pub async fn revise(
        &self,
        project: &str,
        submission: &str,
        (reason, evidence): (&str, &str),
        cite: Cite<'_>,
    ) -> Result<Reply<Value>> {
        let body = json!({"submission_id": submission, "reason_code": reason,
            "evidence": evidence, "result_id": cite.result_id,
            "moved_by_result_id": cite.moved_by_result_id});
        let key = format!("revise-{}", uuid::Uuid::new_v4());
        self.post(project, "revise", &body, &key).await
    }

    /// Records the mechanical candidate of revert task `id`; a replay of the
    /// same candidate for the same tip returns the same submission.
    pub async fn revert_candidate(
        &self,
        project: &str,
        id: &str,
        candidate: &RevertCandidate,
    ) -> Result<Reply<Value>> {
        let body = json!(candidate);
        let key = body_key("revert-candidate", &body, id);
        self.post(project, &format!("reverts/{id}/candidate"), &body, &key)
            .await
    }

    /// Reports that revert task `id` cannot be reverted mechanically on tip
    /// `t0` (`reason` is `conflict` or `check_failed`).
    pub async fn not_mechanical(
        &self,
        project: &str,
        id: &str,
        (t0, reason, evidence): (&str, &str, &str),
    ) -> Result<Reply<Value>> {
        let body = json!({"t0": t0, "reason": reason, "evidence": evidence});
        let key = body_key("not-mechanical", &body, id);
        self.post(
            project,
            &format!("reverts/{id}/not-mechanical"),
            &body,
            &key,
        )
        .await
    }

    /// Reports a finding and returns the stored row, including any human
    /// resolution. Deduplication is the service's (kind, dedupe_key) rule,
    /// so every call uses a fresh idempotency key: a replayed key would
    /// return the reply stored before a later resolution.
    pub async fn report(&self, project: &str, report: &NewReport) -> Result<Reply<ReportRecord>> {
        let key = format!("report-{}", uuid::Uuid::new_v4());
        self.post(project, "reports", &json!(report), &key).await
    }

    /// Records that a failing check on R is exempt (declared inputs
    /// identical to the target's); the service verifies it again before it
    /// grants push authority. A replay returns the stored record.
    pub async fn record_exemption(
        &self,
        project: &str,
        exemption: &NewExemption,
    ) -> Result<Reply<Value>> {
        let body = json!(exemption);
        self.post(
            project,
            "exemptions",
            &body,
            &body_key("exemption", &body, ""),
        )
        .await
    }

    /// Reports which declared input paths are absent at a target's tip; the
    /// service keeps the newest observation per target. Advisory only.
    pub async fn record_input_observation(
        &self,
        project: &str,
        observation: &InputObservation,
    ) -> Result<Reply<Value>> {
        let body = json!(observation);
        // An upsert of the newest observation: a fresh key per call, so a
        // replayed receipt never stands in for a later write.
        let key = format!("input-observation-{}", uuid::Uuid::new_v4());
        self.post(project, "input-observations", &body, &key).await
    }

    /// The project's open `fix_target` reports, oldest first.
    pub async fn open_target_reports(&self, project: &str) -> Result<Reply<Vec<OpenReport>>> {
        let path = format!("/api/v1/projects/{project}/integrator/reports");
        let query = [("open", "true".into()), ("kind", "fix_target".into())];
        let response = self
            .client
            .get_query(&path, &query, None)
            .await
            .map_err(transport)?;
        let page: Reply<ReportPage> = decode(response)?;
        Ok(page.map(|page| page.items.into_iter().rev().collect()))
    }

    /// Tells the service that the report's check passed on the target tip in
    /// a run that started after the report was created.
    pub async fn target_passed(
        &self,
        project: &str,
        report: &str,
        passed: &TargetPassed,
    ) -> Result<Reply<Value>> {
        let body = json!(passed);
        let key = body_key("target-passed", &body, report);
        self.post(
            project,
            &format!("reports/{report}/target-passed"),
            &body,
            &key,
        )
        .await
    }

    /// Records the files of a commit a human shipped to the target, so the
    /// service's `next` steers agents away from them for a day.
    pub async fn human_ship(
        &self,
        project: &str,
        commit: &str,
        files: &[String],
    ) -> Result<Reply<Value>> {
        let body = json!({"commit": commit, "files": files});
        let key = body_key("human-ship", &body, commit);
        self.post(project, "human-ships", &body, &key).await
    }

    /// POSTs to `…/integrator/<route>` with an idempotency key.
    async fn post<T: DeserializeOwned>(
        &self,
        project: &str,
        route: &str,
        body: &Value,
        key: &str,
    ) -> Result<Reply<T>> {
        let path = format!("/api/v1/projects/{project}/integrator/{route}");
        let response = self
            .client
            .mutate(&path, body, key, None)
            .await
            .map_err(transport)?;
        decode(response)
    }
}

/// A retry-safe idempotency key: the route prefix and a digest of the body
/// (and a nonce), so a changed body never collides with an earlier request.
fn body_key(prefix: &str, body: &Value, nonce: &str) -> String {
    let digest = Sha256::digest(format!("{body}\n{nonce}").as_bytes());
    format!("{prefix}-{}", &hex::encode(digest)[..48])
}

/// Wraps a transport error without its (possibly credential-bearing) source,
/// naming only its bounded class (`connect`, `reset`, `tls`, …) so the journal
/// says why the request failed.
fn transport(error: coordinator_client::ClientError) -> anyhow::Error {
    ServiceFailure(transport_message(&error)).into()
}

/// The journal text for a failed request: the client's message plus the
/// error class, never the error's source chain (it can carry the URL).
fn transport_message(error: &coordinator_client::ClientError) -> String {
    match error.transport_class() {
        Some(class) => format!("coordinator request failed: {error} ({class})"),
        None => format!("coordinator request failed: {error}"),
    }
}

/// Splits a response into data, a coded refusal, or a [`ServiceFailure`].
fn decode<T: DeserializeOwned>(response: ApiResponse) -> Result<Reply<T>> {
    if response.is_success() {
        let data = response.body.get("data").cloned().unwrap_or(Value::Null);
        let decoded = serde_json::from_value(data)
            .map_err(|error| ServiceFailure(format!("decode service reply: {error}")))?;
        return Ok(Ok(decoded));
    }
    let error = &response.body["error"];
    match error["code"].as_str() {
        Some(code) if response.status == 409 || response.status == 403 => Ok(Err(Refusal {
            code: code.to_string(),
            details: error["details"].clone(),
        })),
        code => Err(ServiceFailure(format!(
            "service error {} {}",
            response.status,
            code.unwrap_or("unknown")
        ))
        .into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn response(status: u16, body: Value) -> ApiResponse {
        ApiResponse { status, body }
    }

    #[test]
    fn conflicts_become_refusals_and_other_errors_fail() {
        let conflict = json!({"error": {"code": "result_conflict", "details": {"x": 1}}});
        let reply: Reply<Value> = decode(response(409, conflict)).unwrap();
        assert_eq!(reply.unwrap_err().code, "result_conflict");
        let missing = json!({"error": {"code": "record_not_found"}});
        assert!(decode::<Value>(response(404, missing)).is_err());
    }

    #[test]
    fn only_failures_to_reach_the_service_are_service_failures() {
        let down = json!({"error": {"code": "internal"}});
        let failure = decode::<Value>(response(500, down)).unwrap_err();
        assert!(is_service_failure(&failure.context("post a receipt")));
        let garbled = decode::<i64>(response(200, json!({"data": "x"}))).unwrap_err();
        assert!(is_service_failure(&garbled));
        assert!(!is_service_failure(&anyhow!("remote ref is not at R")));
    }

    #[tokio::test]
    async fn the_journal_line_names_the_class_and_nothing_else() {
        use tokio::io::AsyncReadExt;
        use tokio::net::{TcpListener, TcpSocket};
        // Bound without listening: the port refuses connections and cannot be
        // given to anyone else, as a freed port could.
        let held = TcpSocket::new_v4().unwrap();
        held.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let address = held.local_addr().unwrap();
        let refused =
            CoordinatorClient::new(&format!("http://{address}"), "tok-secret", true).unwrap();
        let error = refused.get("/api/v1/info", None).await.unwrap_err();
        let line = format!("{:#}", transport(error));
        assert_eq!(
            line,
            "coordinator request failed: service request failed (connect)"
        );
        drop(held);

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        // The client replays a request closed without an answer, so the
        // peer stays silent on every connection until the test ends.
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut input = [0_u8; 2048];
                let _ = stream.read(&mut input).await.unwrap();
            }
        });
        let silent =
            CoordinatorClient::new(&format!("http://{address}"), "tok-secret", true).unwrap();
        let error = silent
            .get_query("/api/v1/info", &[("q", "secret".into())], None)
            .await
            .unwrap_err();
        let line = format!("{:#}", transport(error));
        assert!(line.ends_with("(incomplete_response)"), "{line}");
        assert!(
            !line.contains("tok-secret") && !line.contains("secret") && !line.contains("127.0.0.1")
        );
        server.abort();
    }

    #[test]
    fn keys_follow_the_body_and_nonce() {
        let a = body_key("receipt", &json!({"check_name": "a"}), "");
        let b = body_key("receipt", &json!({"check_name": "b"}), "");
        assert_ne!(a, b);
        assert_ne!(a, body_key("receipt", &json!({"check_name": "a"}), "n"));
        assert!(a.len() <= 128);
    }

    #[test]
    fn success_returns_data() {
        let reply: Reply<Value> =
            decode(response(200, json!({"data": {"granted": true}}))).unwrap();
        assert_eq!(reply.unwrap()["granted"], true);
    }
}
