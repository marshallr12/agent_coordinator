pub mod account_email;
pub mod admission;
pub mod artifacts;
pub mod attention;
pub mod auth;
pub mod autonomy;
mod autonomy_window;
pub mod backup;
mod client_build;
pub mod context_rerank;
pub mod coordination;
pub mod credential_attributes;
pub mod discovery;
mod documentation;
pub mod drain_status;
pub mod error;
mod file_lock;
pub mod history;
pub mod id_lookup;
pub mod imports;
pub mod integrator;
pub mod integrator_authority;
pub mod integrator_fix;
pub mod integrator_observe;
pub mod integrator_progress;
pub mod integrator_reports;
pub mod integrator_reverts;
mod integrator_serialize;
pub mod jobs;
pub mod knowledge;
pub mod maintenance;
pub mod mcp;
pub mod mutation;
pub mod next;
pub mod objectives;
pub mod operator_access;
pub mod passkey;
pub mod password_reset;
pub mod project_sessions;
mod recovery_evidence;
pub mod restore;
mod revert_rules;
pub mod reverts;
pub mod session_close;
pub mod session_idle;
pub mod state;
pub mod state_wait;
pub mod telemetry;
mod unpark;
pub mod workflow;

use axum::{
    Json, Router,
    body::Body,
    extract::{DefaultBodyLimit, Request, State},
    http::{HeaderValue, Method, StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use state::AppState;

pub fn response(data: Value) -> Json<Value> {
    Json(
        json!({"data":data,"request_id":uuid::Uuid::new_v4().to_string(),"server_time":chrono::Utc::now().to_rfc3339()}),
    )
}

pub fn router(state: AppState) -> Router {
    rest_router(state.clone()).merge(mcp::routes(state))
}

pub(crate) fn rest_router(state: AppState) -> Router {
    Router::new()
        .merge(coordination::routes())
        .merge(workflow::routes())
        .merge(next::routes())
        .merge(attention::routes())
        .merge(admission::routes())
        .merge(account_email::routes())
        .merge(password_reset::routes())
        .merge(passkey::routes())
        .merge(integrator::routes())
        .merge(integrator_authority::routes())
        .merge(integrator_fix::routes())
        .merge(integrator_observe::routes())
        .merge(integrator_progress::routes())
        .merge(integrator_reports::routes())
        .merge(integrator_reverts::routes())
        .merge(telemetry::routes())
        .merge(reverts::routes())
        .merge(unpark::routes())
        .merge(jobs::routes())
        .merge(auth::routes())
        .merge(artifacts::routes())
        .merge(imports::routes())
        .merge(knowledge::routes())
        .merge(history::routes())
        .merge(id_lookup::routes())
        .merge(state_wait::routes())
        .merge(objectives::routes())
        .merge(operator_access::routes())
        .merge(drain_status::routes())
        .merge(project_sessions::routes())
        .merge(restore::routes())
        .route(
            "/healthz",
            get(|| async { response(json!({"status":"ok"})) }),
        )
        .route("/api/v1/info", get(info))
        .route("/api/v1/help/authentication", get(authentication_help))
        .route("/documentation", get(documentation::redirect))
        .route("/documentation/", get(documentation::index))
        .route("/documentation/{*path}", get(documentation::file))
        .route(
            "/",
            get(|| async {
                asset(
                    "text/html; charset=utf-8",
                    include_str!("../../../web/index.html"),
                )
            }),
        )
        .route(
            "/app.js",
            get(|| async {
                asset(
                    "text/javascript; charset=utf-8",
                    include_str!("../../../web/app.js"),
                )
            }),
        )
        .route(
            "/style.css",
            get(|| async {
                asset(
                    "text/css; charset=utf-8",
                    include_str!("../../../web/style.css"),
                )
            }),
        )
        .fallback(|| async { error::AppError::not_found() })
        .layer(DefaultBodyLimit::max(state.config.json_body_limit_bytes))
        // Router-wide middleware includes unmatched private paths and runs
        // before route/path/query/body decoding or existence disclosure.
        .layer(middleware::from_fn_with_state(state.clone(), protect))
        .with_state(state)
}

async fn protect(State(state): State<AppState>, request: Request, next: Next) -> Response {
    let (mut parts, body) = request.into_parts();
    let documentation_read = matches!(parts.method, Method::GET | Method::HEAD)
        && documentation::is_path(parts.uri.path());
    let public_read = matches!(parts.method, Method::GET | Method::HEAD)
        && (documentation_read
            || matches!(
                parts.uri.path(),
                "/" | "/app.js"
                    | "/style.css"
                    | "/healthz"
                    | "/api/v1/info"
                    | "/api/v1/help/authentication"
            ));
    let login = parts.method == Method::POST && parts.uri.path() == "/api/v1/auth/login";
    let ack_link = attention::is_ack_link(&parts.method, parts.uri.path());
    let verify_link = account_email::is_verify_link(&parts.method, parts.uri.path())
        || password_reset::is_recovery_request(&parts.method, parts.uri.path())
        || passkey::is_sign_in_request(&parts.method, parts.uri.path());
    let mut result = if parts.uri.path().starts_with("/api/v1/reporters/") {
        match jobs::ReporterAuth::authenticate(&parts, &state).await {
            Ok(auth) => {
                parts.extensions.insert(auth);
                next.run(Request::from_parts(parts, body)).await
            }
            Err(error) => error.into_response(),
        }
    } else if !public_read && !login && !ack_link && !verify_link {
        match auth::Auth::authenticate(&parts, &state).await {
            Ok(auth) => {
                parts.extensions.insert(auth);
                // A planned task whose not-before time passed is open before this request reads it.
                if let Err(error) = coordination::open_due_tasks(&state).await {
                    tracing::warn!(code = error.code, "Scheduled task opening failed");
                }
                next.run(Request::from_parts(parts, body)).await
            }
            Err(error) => error.into_response(),
        }
    } else {
        next.run(Request::from_parts(parts, body)).await
    };
    // Axum's built-in extraction/method errors also use the stable envelope;
    // their raw parser messages can include caller-controlled input.
    if result.status().is_client_error()
        && !result
            .headers()
            .get(header::CONTENT_TYPE)
            .is_some_and(|v| v.as_bytes().starts_with(b"application/json"))
    {
        let error = match result.status() {
            StatusCode::PAYLOAD_TOO_LARGE => error::AppError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "payload_too_large",
                "The request body exceeds the configured route limit.",
            ),
            StatusCode::METHOD_NOT_ALLOWED => error::AppError::new(
                StatusCode::METHOD_NOT_ALLOWED,
                "method_not_allowed",
                "This HTTP method is not available for that route.",
            ),
            StatusCode::NOT_FOUND => error::AppError::not_found(),
            _ => error::AppError::bad_request(
                "The request body, path, or query could not be decoded.",
            ),
        };
        result = error.into_response();
    }
    let headers = result.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    headers.insert(
        "permissions-policy",
        HeaderValue::from_static("camera=(), microphone=(), geolocation=()"),
    );
    headers.insert("content-security-policy", HeaderValue::from_static("default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'self'; base-uri 'none'; frame-ancestors 'none'; form-action 'self'; object-src 'none'"));
    if documentation_read {
        headers.insert(
            "content-security-policy",
            HeaderValue::from_static(documentation::CSP),
        );
    }
    if state.config.secure_cookie() {
        headers.insert(
            "strict-transport-security",
            HeaderValue::from_static("max-age=31536000"),
        );
    }
    result
}

fn asset(content_type: &'static str, body: &'static str) -> Response {
    let mut result = Response::new(Body::from(body));
    result
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    result
}
async fn info() -> Json<Value> {
    response(
        json!({"product":"Agent Coordinator","version":env!("CARGO_PKG_VERSION"),"api_version":"v1","instruction_version":coordinator_core::INSTRUCTION_VERSION,
        "build":coordinator_core::build_identity(),
        "client_compatibility":coordinator_core::service_client_compatibility(),
        "implementation_stage":"mcp","authentication_help":"/api/v1/help/authentication",
        "mcp":{"path":"/mcp","transport":"Streamable HTTP","stateless":true},
        "available_features":["local_admin_login","agent_credentials","agent_sessions","projects","project_policy","tasks","task_dependencies","orientation","precondition_inspection","state_change_long_poll","claims","renewals","checkpoints","release","checkout_registration","recovery_inspection","resources","reservations","jobs","scoped_reporters","events","submission","review","integration","artifacts","knowledge","decisions","markdown_import_export","operator_accounts","password_change","passkeys","browser_session_revocation","agent_token_rotation","objectives","task_history","backup_restore","restore_reconciliation","clock_reconciliation","storage_maintenance","mcp"],
        "unavailable_features":[],
        "agent_startup":discovery::agent_startup()}),
    )
}
async fn authentication_help() -> Json<Value> {
    response(
        json!({"title":"Connect to Agent Coordinator","message":"Ask the service administrator to enroll your workstation. Every authenticated person and agent can access all projects; credential administration requires a human administrator.",
        "browser_steps":["The host operator initializes the first administrator with the local init-admin command.","Open this service over HTTPS and sign in with your local username and password.","An administrator can create human accounts and issue, rotate, and revoke agent credentials under Access. Use My account to change a password and revoke browser sessions."],
        "agent_steps":["Obtain a workstation credential from a human administrator.","Store the credential outside repositories and bind it to this service's trusted HTTPS origin.","Use Authorization: Bearer <agent-token>. Never put credentials in a URL.","Generate and persist a random session ID and a random 32-byte session proof before registering a session.","Send X-Coordinator-Session and X-Coordinator-Session-Proof with the agent token for subsequent session work."],
        "mcp_steps":["Prefer a configured authenticated MCP connection for coordination; no native CLI is required. Supply protected bearer/session/proof headers from the host configuration.","Inspect coordinator_session_get or register a newly provisioned session with coordinator_session_register; read and acknowledge complete orientation before claiming.","Use coordinator_claim, coordinator_attempt_renew, coordinator_checkpoint and coordinator_attempt_release. Persist mutation keys and arguments before sending; reuse them on uncertainty.","When policy permits, automatically use an eligible stable non-contributing subagent for review. Treat its result as intermediate, refresh live workflow state, and continue without another user prompt unless the user explicitly requested review-only or stop.","Local worktree/job/Git operations require native capabilities. Adopt the same quiescent protected session with session adopt-mcp or checkpoint/release before claiming through another session.","Read data.agent_startup.guide at /api/v1/info for full startup, missing-client and transition instructions."],
        "mcp_path":"/mcp","mcp_transport":"stateless Streamable HTTP","mcp_public_oauth_enrollment":false,
        "mcp_authentication_note":"This deployment uses administrator-issued opaque bearer credentials. It does not provide public enrollment or an OAuth authorization server.",
        "startup_guide":"/api/v1/info#data.agent_startup.guide",
        "bootstrap_snippet":discovery::agent_startup()["local_bootstrap"],
        "registration_path":"/api/v1/sessions","sign_in_path":"/api/v1/auth/login","public_registration":false,
        "mutation_requirement":"Persist an Idempotency-Key and the request before each authenticated mutation. Retry uncertain requests with the same key."}),
    )
}
