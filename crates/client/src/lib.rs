//! Small, policy-enforcing HTTP client for Agent Coordinator.
//!
//! The client deliberately accepts only a service origin plus API paths. It
//! never follows redirects, so credentials cannot be forwarded to a different
//! origin. HTTP is available only for explicit loopback development.

use std::fmt;
use std::net::IpAddr;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::Duration;

use coordinator_core::client_build::{CLIENT_BUILD_HEADER, ClientBuild};
pub use coordinator_core::client_build::{
    COMPONENT_CLI, COMPONENT_INTEGRATOR, COMPONENT_SUPERVISOR,
};

use reqwest::header::{AUTHORIZATION, CONTENT_LENGTH, CONTENT_TYPE, HeaderMap, HeaderValue};
use reqwest::{Method, StatusCode, Url};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

const SESSION_HEADER: &str = "x-coordinator-session";
const SESSION_PROOF_HEADER: &str = "x-coordinator-session-proof";
const IDEMPOTENCY_HEADER: &str = "idempotency-key";
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

static DEFAULT_COMPONENT: OnceLock<&'static str> = OnceLock::new();

/// Names the component every client built afterwards in this process reports
/// in `X-Coordinator-Client-Build`. Each binary's `main` calls this once;
/// without it clients report `agent-coordinator`. A later call is ignored.
pub fn set_default_component(component: &'static str) {
    let _ = DEFAULT_COMPONENT.set(component);
}

fn build_header(component: &str) -> Option<HeaderValue> {
    HeaderValue::from_str(&ClientBuild::current(component).header_value()?).ok()
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum HttpMethod {
    Get,
    Post,
    Patch,
    Delete,
}

impl HttpMethod {
    fn reqwest(&self) -> Method {
        match self {
            Self::Get => Method::GET,
            Self::Post => Method::POST,
            Self::Patch => Method::PATCH,
            Self::Delete => Method::DELETE,
        }
    }

    pub fn is_mutation(&self) -> bool {
        matches!(self, Self::Post | Self::Patch | Self::Delete)
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct SessionAuth {
    pub id: String,
    pub proof: String,
}

impl fmt::Debug for SessionAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SessionAuth")
            .field("id", &self.id)
            .field("proof", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug)]
pub enum ClientError {
    InvalidOrigin(String),
    InvalidPath(String),
    InvalidHeader(&'static str),
    Transport(reqwest::Error),
    Io(std::io::Error),
    InvalidResponse(String),
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidOrigin(message) => write!(f, "invalid service origin: {message}"),
            Self::InvalidPath(message) => write!(f, "invalid API path: {message}"),
            Self::InvalidHeader(name) => write!(f, "invalid value for {name}"),
            Self::Transport(error) if error.is_timeout() => write!(f, "service request timed out"),
            Self::Transport(_) => write!(f, "service request failed"),
            Self::Io(_) => write!(f, "local file operation failed"),
            Self::InvalidResponse(message) => write!(f, "invalid service response: {message}"),
        }
    }
}

impl ClientError {
    /// A bounded, fixed-vocabulary class of the underlying transport error,
    /// or `None` for errors that are not transport errors. The class is
    /// chosen by inspecting the error's source chain; none of the chain's
    /// text (which can carry the URL) is ever returned, so it is safe to log.
    pub fn transport_class(&self) -> Option<&'static str> {
        match self {
            Self::Transport(error) => Some(classify_transport(error)),
            _ => None,
        }
    }
}

/// Classes returned by [`ClientError::transport_class`].
pub const TRANSPORT_CLASSES: &[&str] = &[
    "timeout",
    "tls",
    "connect",
    "reset",
    "unexpected_eof",
    "http2_stream",
    "incomplete_response",
    "body",
    "decode",
    "request",
    "other",
];

fn classify_transport(error: &reqwest::Error) -> &'static str {
    let mut io_kind = None;
    let mut text = String::new();
    let mut source = std::error::Error::source(error);
    while let Some(cause) = source {
        if io_kind.is_none() {
            io_kind = cause.downcast_ref::<std::io::Error>().map(|io| io.kind());
        }
        text.push_str(&cause.to_string().to_ascii_lowercase());
        text.push('\n');
        source = cause.source();
    }
    classify_parts(
        error.is_timeout(),
        error.is_connect(),
        error.is_body(),
        error.is_decode(),
        error.is_request(),
        io_kind,
        &text,
    )
}

/// The decision table behind [`classify_transport`], over already extracted
/// facts so it can be tested without a network.
fn classify_parts(
    timeout: bool,
    connect: bool,
    body: bool,
    decode: bool,
    request: bool,
    io_kind: Option<std::io::ErrorKind>,
    text: &str,
) -> &'static str {
    use std::io::ErrorKind::{BrokenPipe, ConnectionAborted, ConnectionReset, UnexpectedEof};
    if timeout {
        return "timeout";
    }
    if ["certificate", "tls", "handshake", "rustls", "peer sent no"]
        .iter()
        .any(|needle| text.contains(needle))
    {
        return "tls";
    }
    if connect {
        return "connect";
    }
    if matches!(
        io_kind,
        Some(ConnectionReset | ConnectionAborted | BrokenPipe)
    ) {
        return "reset";
    }
    if [
        "stream error",
        "goaway",
        "http2",
        "h2 protocol",
        "rst_stream",
    ]
    .iter()
    .any(|needle| text.contains(needle))
    {
        return "http2_stream";
    }
    if text.contains("before message completed") || text.contains("incomplete message") {
        return "incomplete_response";
    }
    if io_kind == Some(UnexpectedEof) {
        return "unexpected_eof";
    }
    if decode {
        return "decode";
    }
    if body {
        return "body";
    }
    if request {
        return "request";
    }
    "other"
}

impl std::error::Error for ClientError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Transport(error) => Some(error),
            Self::Io(error) => Some(error),
            _ => None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiResponse {
    pub status: u16,
    pub body: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DownloadReceipt {
    pub status: u16,
    pub output: PathBuf,
    pub size_bytes: u64,
    pub sha256: String,
    pub media_type: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DownloadResponse {
    Downloaded(DownloadReceipt),
    Api(ApiResponse),
}

impl ApiResponse {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn status_code(&self) -> Option<StatusCode> {
        StatusCode::from_u16(self.status).ok()
    }
}

#[derive(Clone)]
pub struct CoordinatorClient {
    origin: Url,
    token: Option<String>,
    http: reqwest::Client,
    /// The `X-Coordinator-Client-Build` value; absent only when this build's
    /// identity cannot be rendered in the header grammar.
    build: Option<HeaderValue>,
}

impl CoordinatorClient {
    pub fn new(
        service_origin: &str,
        token: impl Into<String>,
        allow_insecure_loopback: bool,
    ) -> Result<Self, ClientError> {
        let origin = validate_origin(service_origin, allow_insecure_loopback)?;
        let token = token.into();
        if token.is_empty() {
            return Err(ClientError::InvalidHeader("authorization"));
        }
        let http = http_client(&origin)?;
        Ok(Self {
            origin,
            token: Some(token),
            http,
            build: build_header(DEFAULT_COMPONENT.get().copied().unwrap_or(COMPONENT_CLI)),
        })
    }

    /// Reports this client's build as `component` instead of the process default.
    pub fn with_component(mut self, component: &str) -> Self {
        self.build = build_header(component);
        self
    }

    pub fn unauthenticated(
        service_origin: &str,
        allow_insecure_loopback: bool,
    ) -> Result<Self, ClientError> {
        let origin = validate_origin(service_origin, allow_insecure_loopback)?;
        let http = http_client(&origin)?;
        Ok(Self {
            origin,
            token: None,
            http,
            build: build_header(DEFAULT_COMPONENT.get().copied().unwrap_or(COMPONENT_CLI)),
        })
    }

    pub fn origin(&self) -> &str {
        self.origin.as_str().trim_end_matches('/')
    }

    pub async fn get(
        &self,
        path: &str,
        session: Option<&SessionAuth>,
    ) -> Result<ApiResponse, ClientError> {
        self.request(HttpMethod::Get, path, None, None, session, true)
            .await
    }

    pub async fn get_query(
        &self,
        path: &str,
        query: &[(&str, String)],
        session: Option<&SessionAuth>,
    ) -> Result<ApiResponse, ClientError> {
        self.request_inner(HttpMethod::Get, path, query, None, None, session, true)
            .await
    }

    pub async fn mutate(
        &self,
        path: &str,
        body: &Value,
        idempotency_key: &str,
        session: Option<&SessionAuth>,
    ) -> Result<ApiResponse, ClientError> {
        self.request(
            HttpMethod::Post,
            path,
            Some(body),
            Some(idempotency_key),
            session,
            true,
        )
        .await
    }

    /// Sends a session-creation mutation. The proof is sent, but the session ID
    /// header is intentionally omitted because the session does not exist yet.
    pub async fn create_session(
        &self,
        body: &Value,
        idempotency_key: &str,
        session: &SessionAuth,
    ) -> Result<ApiResponse, ClientError> {
        self.request(
            HttpMethod::Post,
            "/api/v1/sessions",
            Some(body),
            Some(idempotency_key),
            Some(session),
            false,
        )
        .await
    }

    pub async fn request(
        &self,
        method: HttpMethod,
        path: &str,
        body: Option<&Value>,
        idempotency_key: Option<&str>,
        session: Option<&SessionAuth>,
        include_session_id: bool,
    ) -> Result<ApiResponse, ClientError> {
        self.request_inner(
            method,
            path,
            &[],
            body,
            idempotency_key,
            session,
            include_session_id,
        )
        .await
    }

    /// Streams one already-reserved artifact from a local file. Callers must
    /// persist the exact file snapshot and key before invoking this method.
    pub async fn upload_file(
        &self,
        path: &str,
        file_path: &Path,
        size_bytes: u64,
        idempotency_key: &str,
        session: Option<&SessionAuth>,
    ) -> Result<ApiResponse, ClientError> {
        if size_bytes > MAX_RESPONSE_BYTES as u64 {
            return Err(ClientError::InvalidResponse(
                "artifact upload exceeds 16 MiB".into(),
            ));
        }
        let metadata = tokio::fs::symlink_metadata(file_path)
            .await
            .map_err(ClientError::Io)?;
        if !metadata.is_file() || metadata.file_type().is_symlink() || metadata.len() != size_bytes
        {
            return Err(ClientError::InvalidResponse(
                "artifact upload source is not the exact saved regular file".into(),
            ));
        }
        let url = api_url(&self.origin, path)?;
        let mut headers = self.auth_headers(Some(idempotency_key), session, true)?;
        headers.insert(
            CONTENT_LENGTH,
            HeaderValue::from_str(&size_bytes.to_string())
                .map_err(|_| ClientError::InvalidHeader("content-length"))?,
        );
        headers.insert(
            CONTENT_TYPE,
            HeaderValue::from_static("application/octet-stream"),
        );
        let file = tokio::fs::File::open(file_path)
            .await
            .map_err(ClientError::Io)?;
        let body = reqwest::Body::wrap_stream(tokio_util::io::ReaderStream::new(file));
        let response = self
            .http
            .request(Method::PUT, url)
            .headers(headers)
            .timeout(Duration::from_secs(120))
            .body(body)
            .send()
            .await
            .map_err(ClientError::Transport)?;
        json_response(response).await
    }

    /// Streams a download to a same-directory temporary and publishes it only
    /// if the explicit destination does not already exist.
    pub async fn download_to_path(
        &self,
        path: &str,
        destination: &Path,
        expected_size: u64,
        expected_sha256: &str,
        session: Option<&SessionAuth>,
    ) -> Result<DownloadResponse, ClientError> {
        if expected_size > MAX_RESPONSE_BYTES as u64
            || expected_sha256.len() != 64
            || !expected_sha256
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        {
            return Err(ClientError::InvalidResponse(
                "artifact metadata has an invalid size or SHA-256 digest".into(),
            ));
        }
        if std::fs::symlink_metadata(destination).is_ok() {
            return Err(ClientError::Io(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "download destination already exists",
            )));
        }
        let url = api_url(&self.origin, path)?;
        let headers = self.auth_headers(None, session, true)?;
        let mut response = self
            .http
            .request(Method::GET, url)
            .headers(headers)
            .timeout(Duration::from_secs(120))
            .send()
            .await
            .map_err(ClientError::Transport)?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            return json_response(response).await.map(DownloadResponse::Api);
        }
        if let Some(length) = response.content_length() {
            if length > MAX_RESPONSE_BYTES as u64 {
                return Err(ClientError::InvalidResponse(
                    "artifact download exceeds 16 MiB".into(),
                ));
            }
            if length != expected_size {
                return Err(ClientError::InvalidResponse(
                    "artifact download Content-Length does not match its metadata".into(),
                ));
            }
        }
        let media_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned);
        let parent = destination
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let temporary = tempfile::Builder::new()
            .prefix(".agent-coordinator-download-")
            .tempfile_in(parent)
            .map_err(ClientError::Io)?;
        protect_file(temporary.path())?;
        let writer = temporary.as_file().try_clone().map_err(ClientError::Io)?;
        let mut writer = tokio::fs::File::from_std(writer);
        let mut received = 0_u64;
        let mut hasher = Sha256::new();
        while let Some(chunk) = response.chunk().await.map_err(ClientError::Transport)? {
            received = received.saturating_add(chunk.len() as u64);
            if received > MAX_RESPONSE_BYTES as u64 {
                return Err(ClientError::InvalidResponse(
                    "artifact download exceeds 16 MiB".into(),
                ));
            }
            tokio::io::AsyncWriteExt::write_all(&mut writer, &chunk)
                .await
                .map_err(ClientError::Io)?;
            hasher.update(&chunk);
        }
        let sha256 = format!("{:x}", hasher.finalize());
        if received != expected_size || sha256 != expected_sha256 {
            return Err(ClientError::InvalidResponse(
                "artifact download bytes do not match the recorded size and SHA-256 digest".into(),
            ));
        }
        tokio::io::AsyncWriteExt::flush(&mut writer)
            .await
            .map_err(ClientError::Io)?;
        writer.sync_all().await.map_err(ClientError::Io)?;
        drop(writer);
        temporary
            .persist_noclobber(destination)
            .map_err(|error| ClientError::Io(error.error))?;
        sync_parent(parent)?;
        Ok(DownloadResponse::Downloaded(DownloadReceipt {
            status,
            output: destination.to_owned(),
            size_bytes: received,
            sha256,
            media_type,
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_inner(
        &self,
        method: HttpMethod,
        path: &str,
        query: &[(&str, String)],
        body: Option<&Value>,
        idempotency_key: Option<&str>,
        session: Option<&SessionAuth>,
        include_session_id: bool,
    ) -> Result<ApiResponse, ClientError> {
        let mut url = api_url(&self.origin, path)?;
        if !query.is_empty() {
            let mut pairs = url.query_pairs_mut();
            for (name, value) in query {
                pairs.append_pair(name, value);
            }
        }
        if method.is_mutation() && idempotency_key.is_none() {
            return Err(ClientError::InvalidHeader(IDEMPOTENCY_HEADER));
        }

        let headers = self.auth_headers(idempotency_key, session, include_session_id)?;
        let mut request = self.http.request(method.reqwest(), url).headers(headers);
        if let Some(body) = body {
            request = request.header(CONTENT_TYPE, "application/json").json(body);
        }
        let response = request.send().await.map_err(ClientError::Transport)?;
        json_response(response).await
    }

    fn auth_headers(
        &self,
        idempotency_key: Option<&str>,
        session: Option<&SessionAuth>,
        include_session_id: bool,
    ) -> Result<HeaderMap, ClientError> {
        let mut headers = HeaderMap::new();
        if let Some(build) = &self.build {
            headers.insert(CLIENT_BUILD_HEADER, build.clone());
        }
        if let Some(token) = &self.token {
            let bearer = HeaderValue::from_str(&format!("Bearer {token}"))
                .map_err(|_| ClientError::InvalidHeader("authorization"))?;
            headers.insert(AUTHORIZATION, bearer);
        }
        if let Some(key) = idempotency_key {
            headers.insert(
                IDEMPOTENCY_HEADER,
                HeaderValue::from_str(key)
                    .map_err(|_| ClientError::InvalidHeader(IDEMPOTENCY_HEADER))?,
            );
        }
        if let Some(session) = session {
            if include_session_id {
                headers.insert(
                    SESSION_HEADER,
                    HeaderValue::from_str(&session.id)
                        .map_err(|_| ClientError::InvalidHeader(SESSION_HEADER))?,
                );
            }
            headers.insert(
                SESSION_PROOF_HEADER,
                HeaderValue::from_str(&session.proof)
                    .map_err(|_| ClientError::InvalidHeader(SESSION_PROOF_HEADER))?,
            );
        }

        Ok(headers)
    }
}

async fn json_response(mut response: reqwest::Response) -> Result<ApiResponse, ClientError> {
    let status = response.status().as_u16();
    if (300..400).contains(&status) {
        return Ok(ApiResponse {
            status,
            body: serde_json::json!({
                "error": {
                    "code": "redirect_refused",
                    "message": "the service returned a redirect; update the configured service origin explicitly",
                    "details": {},
                    "next_actions": [],
                    "retryable": false
                }
            }),
        });
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_RESPONSE_BYTES as u64)
    {
        return Err(ClientError::InvalidResponse(format!(
            "HTTP {status} response exceeds 16 MiB"
        )));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(ClientError::Transport)? {
        if bytes.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(ClientError::InvalidResponse(format!(
                "HTTP {status} response exceeds 16 MiB"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| {
        ClientError::InvalidResponse(format!(
            "HTTP {status} did not contain a JSON response body"
        ))
    })?;
    validate_envelope(status, &body)?;
    Ok(ApiResponse { status, body })
}

#[cfg(unix)]
fn protect_file(path: &Path) -> Result<(), ClientError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(ClientError::Io)
}

#[cfg(not(unix))]
fn protect_file(_path: &Path) -> Result<(), ClientError> {
    Ok(())
}

#[cfg(unix)]
fn sync_parent(path: &Path) -> Result<(), ClientError> {
    std::fs::File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(ClientError::Io)
}

#[cfg(not(unix))]
fn sync_parent(_path: &Path) -> Result<(), ClientError> {
    Ok(())
}

/// Transport classes that mean the connection died before any response
/// arrived, so sending the same request again on a new connection is safe:
/// reads change nothing, and every mutation carries an idempotency key.
/// Timeouts, TLS, connect and HTTP-level failures are never replayed.
pub const REPLAYED_CLASSES: &[&str] = &["reset", "incomplete_response", "unexpected_eof"];

/// Extra attempts after the first. Two, because a far side that dropped its
/// connections silently can leave more than one dead connection in the pool.
pub const MAX_REPLAYS: u32 = 2;

/// Whether an attempt failed with one of [`REPLAYED_CLASSES`].
fn failed_before_a_response(error: Option<&(dyn std::error::Error + 'static)>) -> bool {
    error
        .and_then(|error| error.downcast_ref::<reqwest::Error>())
        .is_some_and(|error| REPLAYED_CLASSES.contains(&classify_transport(error)))
}

/// The service host as a replay scope. reqwest compares it with each
/// request's URI host; IPv6 brackets and letter case are ignored so the
/// two spellings of one host cannot disagree.
struct ServiceHost(String);

impl ServiceHost {
    /// A host without IPv6 brackets.
    fn bare(host: &str) -> &str {
        host.trim_start_matches('[').trim_end_matches(']')
    }
}

impl<'a> PartialEq<&'a str> for ServiceHost {
    fn eq(&self, other: &&'a str) -> bool {
        Self::bare(&self.0).eq_ignore_ascii_case(Self::bare(other))
    }
}

/// The replay policy for requests to the service host: a request whose
/// connection was reset or closed before a response is sent again, at most
/// [`MAX_REPLAYS`] times and within the request's overall timeout. A body
/// that cannot be cloned (a streamed upload) is never replayed by reqwest.
fn replay_policy(host: ServiceHost) -> reqwest::retry::Builder {
    reqwest::retry::for_host(host)
        .max_retries_per_request(MAX_REPLAYS)
        .classify_fn(|attempt| {
            if failed_before_a_response(attempt.error()) {
                attempt.retryable()
            } else {
                attempt.success()
            }
        })
}

/// Builds the HTTP client for one validated service origin.
fn http_client(origin: &Url) -> Result<reqwest::Client, ClientError> {
    let host = ServiceHost(origin.host_str().unwrap_or_default().to_owned());
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(30))
        .retry(replay_policy(host))
        .build()
        .map_err(ClientError::Transport)
}

pub fn normalize_origin(
    service_origin: &str,
    allow_insecure_loopback: bool,
) -> Result<String, ClientError> {
    validate_origin(service_origin, allow_insecure_loopback)
        .map(|url| url.as_str().trim_end_matches('/').to_owned())
}

fn validate_origin(input: &str, allow_insecure_loopback: bool) -> Result<Url, ClientError> {
    let mut url = Url::parse(input)
        .map_err(|_| ClientError::InvalidOrigin("expected an absolute URL".into()))?;
    if !url.username().is_empty() || url.password().is_some() {
        return Err(ClientError::InvalidOrigin(
            "credentials are not allowed in the URL".into(),
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(ClientError::InvalidOrigin(
            "query strings and fragments are not allowed".into(),
        ));
    }
    if url.path() != "/" && !url.path().is_empty() {
        return Err(ClientError::InvalidOrigin(
            "the origin must not include a path".into(),
        ));
    }
    if url.host_str().is_none() {
        return Err(ClientError::InvalidOrigin("a host is required".into()));
    }

    match url.scheme() {
        "https" => {}
        "http" if allow_insecure_loopback && is_loopback(&url) => {}
        "http" => {
            return Err(ClientError::InvalidOrigin(
                "HTTP is allowed only for loopback development with explicit opt-in".into(),
            ));
        }
        _ => return Err(ClientError::InvalidOrigin("HTTPS is required".into())),
    }
    url.set_path("/");
    Ok(url)
}

fn is_loopback(url: &Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<IpAddr>()
            .map(|address| address.is_loopback())
            .unwrap_or(false)
}

fn api_url(origin: &Url, path: &str) -> Result<Url, ClientError> {
    if !(path == "/healthz" || path == "/api/v1" || path.starts_with("/api/v1/")) {
        return Err(ClientError::InvalidPath(
            "only /healthz and /api/v1 paths are allowed".into(),
        ));
    }
    if path.contains('?') || path.contains('#') || path.starts_with("//") {
        return Err(ClientError::InvalidPath(
            "query strings, fragments, and network paths are not allowed".into(),
        ));
    }
    if path
        .split('/')
        .any(|segment| segment == "." || segment == "..")
    {
        return Err(ClientError::InvalidPath(
            "dot path segments are not allowed".into(),
        ));
    }
    let mut url = origin.clone();
    url.set_path(path);
    Ok(url)
}

fn validate_envelope(status: u16, body: &Value) -> Result<(), ClientError> {
    let object = body.as_object().ok_or_else(|| {
        ClientError::InvalidResponse(format!("HTTP {status} JSON body is not an object"))
    })?;
    let common = object.get("request_id").and_then(Value::as_str).is_some()
        && object.get("server_time").and_then(Value::as_str).is_some();
    let shape = if (200..300).contains(&status) {
        object.contains_key("data")
    } else {
        object
            .get("error")
            .and_then(Value::as_object)
            .is_some_and(|error| {
                error.get("code").and_then(Value::as_str).is_some()
                    && error.get("message").and_then(Value::as_str).is_some()
            })
    };
    if common && shape {
        Ok(())
    } else {
        Err(ClientError::InvalidResponse(format!(
            "HTTP {status} did not match the coordinator response envelope"
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    #[test]
    fn origin_policy_requires_https_or_explicit_loopback() {
        assert!(validate_origin("https://coordinator.example", false).is_ok());
        assert!(validate_origin("http://coordinator.example", true).is_err());
        assert!(validate_origin("http://127.0.0.1:8080", false).is_err());
        assert!(validate_origin("http://127.0.0.1:8080", true).is_ok());
        assert!(validate_origin("https://user:secret@example.test", false).is_err());
        assert!(validate_origin("https://example.test/prefix", false).is_err());
    }

    #[test]
    fn paths_cannot_escape_the_api() {
        let origin = validate_origin("https://example.test", false).unwrap();
        assert!(api_url(&origin, "/api/v1/projects").is_ok());
        assert!(api_url(&origin, "//attacker.test/api/v1").is_err());
        assert!(api_url(&origin, "/api/v1/../admin").is_err());
        assert!(api_url(&origin, "/api/v1/projects?token=x").is_err());
    }

    #[test]
    fn only_complete_coordinator_envelopes_are_accepted() {
        assert!(validate_envelope(200, &serde_json::json!({})).is_err());
        assert!(
            validate_envelope(
                200,
                &serde_json::json!({
                    "data": {}, "request_id": "r", "server_time": "2026-09-09T00:00:00Z"
                })
            )
            .is_ok()
        );
        assert!(
            validate_envelope(
                409,
                &serde_json::json!({
                    "error": {"code": "claim_conflict", "message": "busy"},
                    "request_id": "r", "server_time": "2026-09-09T00:00:00Z"
                })
            )
            .is_ok()
        );
    }

    #[tokio::test]
    async fn redirects_are_returned_and_never_followed() {
        let destination = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let destination_address = destination.local_addr().unwrap();
        let reached_destination = Arc::new(AtomicBool::new(false));
        let flag = reached_destination.clone();
        let destination_task = tokio::spawn(async move {
            if tokio::time::timeout(Duration::from_millis(300), destination.accept())
                .await
                .is_ok()
            {
                flag.store(true, Ordering::SeqCst);
            }
        });

        let source = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let source_address = source.local_addr().unwrap();
        let source_task = tokio::spawn(async move {
            let (mut stream, _) = source.accept().await.unwrap();
            let mut input = [0_u8; 2048];
            let _ = stream.read(&mut input).await.unwrap();
            let reply = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{destination_address}/api/v1/info\r\nContent-Type: application/json\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}"
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
        });

        let client =
            CoordinatorClient::new(&format!("http://{source_address}"), "test-secret", true)
                .unwrap();
        let response = client.get("/api/v1/info", None).await.unwrap();
        assert_eq!(response.status, 302);
        source_task.await.unwrap();
        destination_task.await.unwrap();
        assert!(!reached_destination.load(Ordering::SeqCst));
    }

    /// Serves one request, answering with a coordinator-style empty reply, and
    /// returns the raw request head it received.
    async fn request_head(client: impl FnOnce(String) -> CoordinatorClient) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut input = [0_u8; 4096];
            let read = stream.read(&mut input).await.unwrap();
            let body = r#"{"data":{},"request_id":"r","server_time":"2026-09-09T00:00:00Z"}"#;
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&input[..read]).into_owned()
        });
        let client = client(format!("http://{address}"));
        client.get("/api/v1/info", None).await.unwrap();
        server.await.unwrap()
    }

    fn build_line(head: &str) -> String {
        head.lines()
            .find_map(|line| {
                let (name, value) = line.split_once(": ")?;
                name.eq_ignore_ascii_case("x-coordinator-client-build")
                    .then(|| value.to_owned())
            })
            .unwrap_or_else(|| panic!("no client build header in {head:?}"))
    }

    #[tokio::test]
    async fn every_request_names_its_component_and_embedded_build() {
        for component in [COMPONENT_CLI, COMPONENT_SUPERVISOR, COMPONENT_INTEGRATOR] {
            let head = request_head(|origin| {
                CoordinatorClient::new(&origin, "test-secret", true)
                    .unwrap()
                    .with_component(component)
            })
            .await;
            let line = build_line(&head);
            let parsed = ClientBuild::parse(&line).expect("well-formed header");
            assert_eq!(parsed, ClientBuild::current(component), "{line}");
            assert!(line.starts_with(&format!("{component}/")), "{line}");
        }
        // An unauthenticated client reports one too, and the default is the CLI.
        let head =
            request_head(|origin| CoordinatorClient::unauthenticated(&origin, true).unwrap()).await;
        let parsed = ClientBuild::parse(&build_line(&head)).unwrap();
        assert_eq!(parsed.component, COMPONENT_CLI);
        assert_eq!(parsed.version, env!("CARGO_PKG_VERSION"));
    }

    #[tokio::test]
    async fn ordinary_json_responses_are_bounded_before_buffering() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut input = [0_u8; 2048];
            let _ = stream.read(&mut input).await.unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 16777217\r\nConnection: close\r\n\r\n",
                )
                .await
                .unwrap();
        });
        let client =
            CoordinatorClient::new(&format!("http://{address}"), "test-secret", true).unwrap();
        let error = client.get("/api/v1/info", None).await.unwrap_err();
        assert!(matches!(error, ClientError::InvalidResponse(_)));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn download_streams_to_a_new_file_without_overwriting() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut input = [0_u8; 2048];
            let _ = stream.read(&mut input).await.unwrap();
            stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 14\r\nConnection: close\r\n\r\nartifact bytes",
                )
                .await
                .unwrap();
        });
        let client =
            CoordinatorClient::new(&format!("http://{address}"), "test-secret", true).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let output = directory.path().join("artifact.txt");
        let digest = format!("{:x}", Sha256::digest(b"artifact bytes"));
        let result = client
            .download_to_path(
                "/api/v1/projects/p/artifacts/a/content",
                &output,
                14,
                &digest,
                None,
            )
            .await
            .unwrap();
        let DownloadResponse::Downloaded(receipt) = result else {
            panic!("expected a downloaded file")
        };
        assert_eq!(receipt.size_bytes, 14);
        assert_eq!(receipt.sha256, digest);
        assert_eq!(std::fs::read(&output).unwrap(), b"artifact bytes");
        let error = client
            .download_to_path(
                "/api/v1/projects/p/artifacts/a/content",
                &output,
                14,
                &digest,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(error, ClientError::Io(_)));
        assert_eq!(std::fs::read(&output).unwrap(), b"artifact bytes");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn download_rejects_size_and_digest_mismatches_before_publishing() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut input = [0_u8; 2048];
                let _ = stream.read(&mut input).await.unwrap();
                stream
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 14\r\nConnection: close\r\n\r\nartifact bytes",
                    )
                    .await
                    .unwrap();
            }
        });
        let client =
            CoordinatorClient::new(&format!("http://{address}"), "test-secret", true).unwrap();
        let directory = tempfile::tempdir().unwrap();
        let wrong_size = directory.path().join("wrong-size.bin");
        let digest = format!("{:x}", Sha256::digest(b"artifact bytes"));
        let error = client
            .download_to_path(
                "/api/v1/projects/p/artifacts/a/content",
                &wrong_size,
                15,
                &digest,
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(error, ClientError::InvalidResponse(_)));
        assert!(!wrong_size.exists());

        let wrong_digest = directory.path().join("wrong-digest.bin");
        let error = client
            .download_to_path(
                "/api/v1/projects/p/artifacts/a/content",
                &wrong_digest,
                14,
                &"0".repeat(64),
                None,
            )
            .await
            .unwrap_err();
        assert!(matches!(error, ClientError::InvalidResponse(_)));
        assert!(!wrong_digest.exists());
        server.await.unwrap();
    }

    async fn class_of(address: std::net::SocketAddr) -> &'static str {
        let client =
            CoordinatorClient::new(&format!("http://{address}"), "test-secret", true).unwrap();
        let error = client.get("/api/v1/info", None).await.unwrap_err();
        let class = error.transport_class().expect("a transport error");
        assert!(TRANSPORT_CLASSES.contains(&class));
        class
    }

    /// The socket stays bound without listening, so its port refuses every
    /// connection and the system cannot give it to anyone else. A freed port
    /// could go to another test, or to the client itself as its own source
    /// port, which then connects to itself.
    #[tokio::test]
    async fn refused_connections_are_classed_as_connect() {
        let held = tokio::net::TcpSocket::new_v4().unwrap();
        held.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        assert_eq!(class_of(held.local_addr().unwrap()).await, "connect");
        drop(held); // Held until here: the port must outlive the attempt.
    }

    /// A complete success envelope on a connection the server keeps open.
    fn ok_reply() -> Vec<u8> {
        let body = r#"{"data":{},"request_id":"r","server_time":"t"}"#;
        let head = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: ";
        format!("{head}{}\r\n\r\n{body}", body.len()).into_bytes()
    }

    /// Whether `seen` holds a whole request: its head and Content-Length body.
    fn request_complete(seen: &[u8]) -> bool {
        let text = String::from_utf8_lossy(seen);
        let Some((head, body)) = text.split_once("\r\n\r\n") else {
            return false;
        };
        let length = head.lines().find_map(|line| {
            let line = line.to_ascii_lowercase();
            let value = line.strip_prefix("content-length:")?;
            value.trim().parse::<usize>().ok()
        });
        body.len() >= length.unwrap_or(0)
    }

    /// Reads one whole request as text, so a later close cannot race the send.
    async fn read_request(stream: &mut TcpStream) -> String {
        let mut seen = Vec::new();
        let mut chunk = [0_u8; 2048];
        while !request_complete(&seen) {
            let count = stream.read(&mut chunk).await.unwrap();
            assert!(count > 0, "the client closed in the middle of a request");
            seen.extend_from_slice(&chunk[..count]);
        }
        String::from_utf8(seen).unwrap()
    }

    /// Closes with RST instead of FIN: a zero linger does not block.
    fn reset(stream: TcpStream) {
        #[allow(deprecated)]
        stream.set_linger(Some(Duration::ZERO)).unwrap();
    }

    /// The failure seen in production: the server answers one request, then
    /// resets the kept-alive connection when the next request arrives, and
    /// serves whatever comes on a new connection. Returns the request it
    /// reset and the request it then answered.
    fn serve_then_reset_once(listener: TcpListener) -> tokio::task::JoinHandle<(String, String)> {
        tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            read_request(&mut first).await;
            first.write_all(&ok_reply()).await.unwrap();
            let lost = read_request(&mut first).await;
            reset(first);
            let (mut second, _) = listener.accept().await.unwrap();
            let replayed = read_request(&mut second).await;
            second.write_all(&ok_reply()).await.unwrap();
            (lost, replayed)
        })
    }

    /// Reads a request on every connection and then ends it with `end`,
    /// counting the connections, until the test aborts the task.
    fn refuse_every_request(
        listener: TcpListener,
        end: fn(TcpStream),
    ) -> (tokio::task::JoinHandle<()>, Arc<AtomicUsize>) {
        let attempts = Arc::new(AtomicUsize::new(0));
        let seen = attempts.clone();
        let server = tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                read_request(&mut stream).await;
                seen.fetch_add(1, Ordering::SeqCst);
                end(stream);
            }
        });
        (server, attempts)
    }

    async fn loopback_client() -> (CoordinatorClient, TcpListener) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let client = CoordinatorClient::new(&origin, "test-secret", true).unwrap();
        (client, listener)
    }

    #[tokio::test]
    async fn a_read_reset_on_a_reused_connection_succeeds_on_a_new_one() {
        let (client, listener) = loopback_client().await;
        let server = serve_then_reset_once(listener);
        client.get("/api/v1/info", None).await.unwrap();
        let reply = client.get("/api/v1/info", None).await.unwrap();
        assert!(reply.is_success());
        let (lost, replayed) = server.await.unwrap();
        assert_eq!(lost, replayed);
    }

    #[tokio::test]
    async fn a_reset_mutation_is_replayed_with_the_same_key_and_body() {
        let (client, listener) = loopback_client().await;
        let server = serve_then_reset_once(listener);
        client.get("/api/v1/info", None).await.unwrap();
        let body = serde_json::json!({"summary": "saved"});
        let reply = client.mutate("/api/v1/tasks", &body, "key-1", None).await;
        assert!(reply.unwrap().is_success());
        let (lost, replayed) = server.await.unwrap();
        assert_eq!(lost, replayed);
        assert!(replayed.contains("idempotency-key: key-1\r\n"));
        assert!(replayed.ends_with(r#"{"summary":"saved"}"#));
    }

    /// The class of the error left after every permitted attempt failed.
    async fn class_after(client: &CoordinatorClient) -> &'static str {
        let error = client.get("/api/v1/info", None).await.unwrap_err();
        error.transport_class().expect("a transport error")
    }

    #[tokio::test]
    async fn a_peer_that_keeps_closing_is_tried_three_times_then_incomplete() {
        let (client, listener) = loopback_client().await;
        let (server, attempts) = refuse_every_request(listener, drop);
        assert_eq!(class_after(&client).await, "incomplete_response");
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        server.abort();
    }

    #[tokio::test]
    async fn a_peer_that_keeps_resetting_is_tried_three_times_then_reset() {
        let (client, listener) = loopback_client().await;
        let (server, attempts) = refuse_every_request(listener, reset);
        assert_eq!(class_after(&client).await, "reset");
        assert_eq!(attempts.load(Ordering::SeqCst), 3);
        server.abort();
    }

    #[test]
    fn the_replay_scope_matches_one_host_in_either_spelling() {
        let host = ServiceHost("[::1]".into());
        assert!(host == "::1" && host == "[::1]");
        assert!(ServiceHost("Agents.Example".into()) == "agents.example");
        assert!(ServiceHost("agents.example".into()) != "other.example");
    }

    #[test]
    fn only_connection_level_classes_are_replayed() {
        for class in TRANSPORT_CLASSES {
            let expected = ["reset", "incomplete_response", "unexpected_eof"].contains(class);
            assert_eq!(REPLAYED_CLASSES.contains(class), expected, "{class}");
        }
    }

    #[tokio::test]
    async fn a_truncated_body_is_classed_as_body_and_leaks_nothing() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut input = [0_u8; 2048];
            let _ = stream.read(&mut input).await.unwrap();
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{\"data\"")
                .await
                .unwrap();
        });
        let client =
            CoordinatorClient::new(&format!("http://{address}"), "test-secret", true).unwrap();
        let error = client
            .get_query("/api/v1/info", &[("x", "secret".into())], None)
            .await
            .unwrap_err();
        let class = error.transport_class().unwrap();
        assert!(["body", "incomplete_response", "unexpected_eof"].contains(&class));
        assert!(!class.contains("secret") && !class.contains("127.0.0.1"));
        server.await.unwrap();
    }

    #[test]
    fn only_transport_errors_have_a_class() {
        assert_eq!(ClientError::InvalidHeader("x").transport_class(), None);
    }

    #[test]
    fn the_decision_table_names_tls_http2_and_timeouts() {
        use std::io::ErrorKind;
        let class = |timeout, connect, io, text| {
            classify_parts(timeout, connect, false, false, false, io, text)
        };
        assert_eq!(class(true, true, None, "tls"), "timeout");
        assert_eq!(
            class(false, true, None, "invalid certificate: expired"),
            "tls"
        );
        assert_eq!(
            class(false, false, None, "received fatal alert: handshake"),
            "tls"
        );
        assert_eq!(
            class(false, false, None, "stream error received: refused"),
            "http2_stream"
        );
        assert_eq!(
            class(false, false, None, "http2 error: goaway"),
            "http2_stream"
        );
        assert_eq!(
            class(false, false, Some(ErrorKind::ConnectionReset), "x"),
            "reset"
        );
        assert_eq!(
            class(false, false, Some(ErrorKind::UnexpectedEof), "x"),
            "unexpected_eof"
        );
        assert_eq!(class(false, false, None, "x"), "other");
        for case in [true, false] {
            let name = classify_parts(false, false, case, !case, false, None, "");
            assert!(TRANSPORT_CLASSES.contains(&name));
        }
    }
}
