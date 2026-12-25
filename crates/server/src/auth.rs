use argon2::{
    Algorithm, Argon2, Params, PasswordHash, PasswordHasher, PasswordVerifier, Version,
    password_hash::SaltString,
};
use axum::{
    Json, Router,
    extract::{FromRequestParts, Path, Query, State},
    http::{HeaderMap, HeaderValue, Method, header, request::Parts},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{Row, SqliteConnection};
use subtle::ConstantTimeEq;

use crate::{
    credential_attributes::{self, CredentialAccess, CredentialAttributes, CredentialClass},
    error::AppError,
    mutation::Mutation,
    response,
    state::AppState,
};

const SESSION_LIFETIME_MS: i64 = 12 * 60 * 60 * 1000;
const SECURE_COOKIE: &str = "__Host-coordinator";
const LOCAL_COOKIE: &str = "coordinator_local";
pub const SESSION_HEADER: &str = "x-coordinator-session";
pub const PROOF_HEADER: &str = "x-coordinator-session-proof";

pub fn digest(value: &str) -> String {
    hex::encode(Sha256::digest(value.as_bytes()))
}
pub fn secret() -> String {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).expect("Operating system randomness unavailable");
    hex::encode(bytes)
}

#[derive(Clone, Serialize)]
pub struct Actor {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub role: String,
    pub credential_id: Option<String>,
    pub session_id: Option<String>,
    /// Class and access of the agent credential; `None` for browser sessions.
    pub credential_attributes: Option<CredentialAttributes>,
}

#[derive(Clone)]
enum Credential {
    Bearer {
        token_hash: String,
        session: Option<(String, String)>,
        allow_closed: bool,
    },
    Browser {
        token_hash: String,
        csrf: String,
    },
}

/// Credential verifiers intentionally do not implement Debug or Serialize.
#[derive(Clone)]
pub struct Auth {
    pub actor: Actor,
    credential: Credential,
}

impl Auth {
    pub(crate) fn require_browser(&self) -> Result<(), AppError> {
        if !matches!(self.credential, Credential::Browser { .. }) {
            return Err(AppError::forbidden(
                "This operation requires a human browser session.",
            ));
        }
        Ok(())
    }

    pub async fn verify(
        &self,
        connection: &mut SqliteConnection,
        now: i64,
    ) -> Result<Actor, AppError> {
        match &self.credential {
            Credential::Bearer {
                token_hash,
                session,
                allow_closed,
            } => {
                let row = sqlx::query("SELECT p.id,p.name,p.kind,p.role,c.id AS credential_id,c.class,c.access FROM credentials c JOIN principals p ON p.id=c.principal_id WHERE c.token_hash=? AND c.revoked_at IS NULL AND (c.expires_at IS NULL OR c.expires_at>?) AND p.disabled_at IS NULL AND p.kind='agent' AND p.role='agent'")
                    .bind(token_hash).bind(now).fetch_optional(&mut *connection).await?.ok_or_else(AppError::auth_required)?;
                let mut actor = Actor {
                    id: row.get("id"),
                    name: row.get("name"),
                    kind: row.get("kind"),
                    role: row.get("role"),
                    credential_id: Some(row.get("credential_id")),
                    session_id: None,
                    credential_attributes: Some(CredentialAttributes::from_columns(
                        row.get("class"),
                        row.get("access"),
                    )),
                };
                if let Some((id, proof_hash)) = session {
                    let session = sqlx::query("SELECT proof_hash,closed_at FROM agent_sessions WHERE id=? AND principal_id=? AND credential_id=?")
                        .bind(id).bind(&actor.id).bind(&actor.credential_id).fetch_optional(&mut *connection).await?.ok_or_else(AppError::auth_required)?;
                    let stored: String = session.get("proof_hash");
                    if !constant_eq(&stored, proof_hash)
                        || (!allow_closed && session.get::<Option<i64>, _>("closed_at").is_some())
                    {
                        return Err(AppError::auth_required());
                    }
                    actor.session_id = Some(id.clone());
                }
                Ok(actor)
            }
            Credential::Browser { token_hash, .. } => {
                let row = sqlx::query("SELECT p.id,p.name,p.kind,p.role,b.id AS session_id FROM browser_sessions b JOIN principals p ON p.id=b.principal_id WHERE b.token_hash=? AND b.revoked_at IS NULL AND b.expires_at>? AND p.disabled_at IS NULL AND p.kind='human'")
                    .bind(token_hash).bind(now).fetch_optional(&mut *connection).await?.ok_or_else(AppError::auth_required)?;
                Ok(Actor {
                    id: row.get("id"),
                    name: row.get("name"),
                    kind: row.get("kind"),
                    role: row.get("role"),
                    credential_id: None,
                    session_id: Some(row.get("session_id")),
                    credential_attributes: None,
                })
            }
        }
    }

    pub(crate) async fn authenticate(parts: &Parts, state: &AppState) -> Result<Self, AppError> {
        let bearer = one_header(&parts.headers, header::AUTHORIZATION.as_str())?;
        let cookie = session_cookie(&parts.headers, state)?;
        if bearer.is_some() && cookie.is_some() {
            return Err(AppError::auth_required());
        }
        let session = one_header(&parts.headers, SESSION_HEADER)?;
        let proof = one_header(&parts.headers, PROOF_HEADER)?;
        let credential = if let Some(bearer) = bearer {
            let token = bearer
                .strip_prefix("Bearer ")
                .filter(|t| valid_secret(t))
                .ok_or_else(AppError::auth_required)?;
            let supplied_session = match (session, proof) {
                (Some(id), Some(proof)) if valid_id(id) && valid_secret(proof) => {
                    Some((id.to_owned(), digest(proof)))
                }
                (None, None) => None,
                (None, Some(proof))
                    if parts.method == Method::POST
                        && parts.uri.path() == "/api/v1/sessions"
                        && valid_secret(proof) =>
                {
                    None
                }
                _ => return Err(AppError::auth_required()),
            };
            // A closed session may inspect its state or replay closure, but it
            // cannot authenticate any operation that grants work authority.
            let allow_closed = session.is_some_and(|id| {
                (parts.method == Method::GET
                    && parts.uri.path() == format!("/api/v1/sessions/{id}"))
                    || (parts.method == Method::POST
                        && parts.uri.path() == format!("/api/v1/sessions/{id}/close"))
            });
            Credential::Bearer {
                token_hash: digest(token),
                session: supplied_session,
                allow_closed,
            }
        } else if let Some(cookie) = cookie {
            if session.is_some() || proof.is_some() {
                return Err(AppError::auth_required());
            }
            Credential::Browser {
                token_hash: digest(&cookie),
                csrf: csrf_token(&cookie),
            }
        } else {
            return Err(AppError::auth_required());
        };
        let mut auth = Self {
            actor: Actor {
                id: String::new(),
                name: String::new(),
                kind: String::new(),
                role: String::new(),
                credential_id: None,
                session_id: None,
                credential_attributes: None,
            },
            credential,
        };
        let clock = state.authoritative_now().await?;
        auth.actor = auth
            .verify(&mut *state.pool.acquire().await?, clock.now)
            .await?;
        if !matches!(parts.method, Method::GET | Method::HEAD | Method::OPTIONS)
            && let Credential::Browser { csrf, .. } = &auth.credential
        {
            require_origin(&parts.headers, state)?;
            if !one_header(&parts.headers, "x-csrf-token")?
                .is_some_and(|supplied| constant_eq(supplied, csrf))
            {
                return Err(AppError::forbidden(
                    "A valid CSRF token is required for browser changes.",
                ));
            }
        }
        Ok(auth)
    }

    fn browser_data(&self) -> Value {
        let csrf = match &self.credential {
            Credential::Browser { csrf, .. } => Some(csrf),
            _ => None,
        };
        json!({"actor": self.actor, "csrf_token": csrf})
    }
}

impl FromRequestParts<AppState> for Auth {
    type Rejection = AppError;
    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        if let Some(auth) = parts.extensions.get::<Auth>() {
            return Ok(auth.clone());
        }
        Self::authenticate(parts, state).await
    }
}

fn constant_eq(a: &str, b: &str) -> bool {
    bool::from(a.as_bytes().ct_eq(b.as_bytes()))
}
fn valid_secret(value: &str) -> bool {
    (32..=512).contains(&value.len())
        && value
            .bytes()
            .all(|c| c.is_ascii_graphic() && c != b';' && c != b',')
}
pub(crate) fn valid_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
}
fn csrf_token(cookie: &str) -> String {
    digest(&format!("coordinator-browser-csrf-v1:{cookie}"))
}
fn one_header<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, AppError> {
    let mut values = headers.get_all(name).iter();
    let first = values.next();
    if values.next().is_some() {
        return Err(AppError::auth_required());
    }
    first
        .map(|v| v.to_str().map_err(|_| AppError::auth_required()))
        .transpose()
}
fn session_cookie(headers: &HeaderMap, state: &AppState) -> Result<Option<String>, AppError> {
    let name = if state.config.secure_cookie() {
        SECURE_COOKIE
    } else {
        LOCAL_COOKIE
    };
    let mut found = None;
    for header in headers.get_all(header::COOKIE) {
        for pair in header
            .to_str()
            .map_err(|_| AppError::auth_required())?
            .split(';')
        {
            if let Some((key, value)) = pair.trim().split_once('=')
                && key == name
            {
                if found.is_some() || !valid_secret(value) {
                    return Err(AppError::auth_required());
                }
                found = Some(value.to_owned());
            }
        }
    }
    Ok(found)
}
pub(crate) fn require_origin(headers: &HeaderMap, state: &AppState) -> Result<(), AppError> {
    if one_header(headers, "origin")? != Some(state.config.public_origin.as_str()) {
        return Err(AppError::forbidden(
            "Browser changes must originate from the configured service origin.",
        ));
    }
    Ok(())
}
fn cookie_header(state: &AppState, token: &str, clear: bool) -> HeaderValue {
    let name = if state.config.secure_cookie() {
        SECURE_COOKIE
    } else {
        LOCAL_COOKIE
    };
    let secure = if state.config.secure_cookie() {
        "; Secure"
    } else {
        ""
    };
    HeaderValue::from_str(&format!(
        "{name}={token}; Path=/; HttpOnly; SameSite=Strict; Max-Age={}{secure}",
        if clear { 0 } else { SESSION_LIFETIME_MS / 1000 }
    ))
    .expect("Generated cookie contains only safe characters")
}

pub(crate) fn clear_browser_cookie(state: &AppState) -> HeaderValue {
    cookie_header(state, "", true)
}

fn argon2() -> Argon2<'static> {
    // OWASP minimum reviewed 2026-09-09: Argon2id, 19 MiB, t=2, p=1.
    Argon2::new(
        Algorithm::Argon2id,
        Version::V0x13,
        Params::new(19 * 1024, 2, 1, None).expect("Valid Argon2 parameters"),
    )
}
fn hash_password_sync(password: &str) -> Result<String, AppError> {
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|_| AppError::internal())?;
    let salt = SaltString::encode_b64(&salt).map_err(|_| AppError::internal())?;
    argon2()
        .hash_password(password.as_bytes(), &salt)
        .map(|hash| hash.to_string())
        .map_err(|_| AppError::internal())
}

pub async fn hash_password(password: String) -> Result<String, AppError> {
    tokio::task::spawn_blocking(move || hash_password_sync(&password))
        .await
        .map_err(|_| AppError::internal())?
}

pub(crate) async fn hash_password_bounded(
    state: &AppState,
    password: String,
) -> Result<String, AppError> {
    let permit = state
        .password_workers
        .clone()
        .try_acquire_owned()
        .map_err(|_| AppError::rate_limited())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        hash_password_sync(&password)
    })
    .await
    .map_err(|_| AppError::internal())?
}

pub(crate) async fn verify_password(
    state: &AppState,
    password: String,
    encoded_hash: String,
) -> Result<bool, AppError> {
    let permit = state
        .password_workers
        .clone()
        .try_acquire_owned()
        .map_err(|_| AppError::rate_limited())?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        PasswordHash::new(&encoded_hash)
            .ok()
            .is_some_and(|hash| argon2().verify_password(password.as_bytes(), &hash).is_ok())
    })
    .await
    .map_err(|_| AppError::internal())
}

/// Host-local bootstrap only; never mounted as an HTTP route.
pub async fn init_admin(
    state: &AppState,
    username: &str,
    password: String,
) -> Result<String, AppError> {
    validate_name(username)?;
    if !(12..=1024).contains(&password.len()) {
        return Err(AppError::bad_request(
            "The password must contain 12 to 1024 bytes.",
        ));
    }
    let hash = hash_password(password).await?;
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    let clock = state.sample_clock(&mut tx).await?;
    if clock.incident_detected {
        tx.commit().await?;
        return Err(crate::state::clock_reconciliation_error());
    }
    if clock.incident_active {
        return Err(crate::state::clock_reconciliation_error());
    }
    let existing: i64 = sqlx::query_scalar("SELECT count(*) FROM principals")
        .fetch_one(&mut *tx)
        .await?;
    if existing != 0 {
        return Err(AppError::conflict(
            "already_initialized",
            "Administrator initialization is only available for an empty installation.",
        ));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let now = clock.now;
    sqlx::query("INSERT INTO principals(id,name,kind,role,password_hash,created_at) VALUES(?,?,'human','admin',?,?)")
        .bind(&id).bind(username).bind(hash).bind(now).execute(&mut *tx).await?;
    sqlx::query("INSERT INTO events(actor_id,kind,record_id,data_json,created_at) VALUES(?,'admin_initialized',?,'{}',?)")
        .bind(&id).bind(&id).bind(now).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(id)
}

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/auth/login", post(login))
        .route("/api/v1/auth/logout", post(logout))
        .route("/api/v1/me", get(me))
        .route("/api/v1/admin/credentials", get(credentials))
        .route("/api/v1/admin/agents", post(create_agent))
        .route(
            "/api/v1/admin/credentials/{id}/revoke",
            post(revoke_credential),
        )
        .route(
            "/api/v1/admin/credentials/{id}/delete",
            post(delete_credential),
        )
        .route("/api/v1/sessions", post(create_session))
        .route("/api/v1/sessions/{id}", get(get_session))
        .route("/api/v1/sessions/{id}/close", post(close_session))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Login {
    username: String,
    password: String,
}
async fn login(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(input): Json<Login>,
) -> Result<Response, AppError> {
    require_origin(&headers, &state)?;
    if input.username.len() > 100 || input.password.len() > 1024 {
        return Err(AppError::auth_required());
    }
    if !state
        .login_limits
        .lock()
        .map_err(|_| AppError::internal())?
        .admit(&input.username)
    {
        return Err(AppError::rate_limited());
    }
    let permit = state
        .password_workers
        .clone()
        .try_acquire_owned()
        .map_err(|_| AppError::rate_limited())?;
    let row = sqlx::query("SELECT id,password_hash FROM principals WHERE name=? AND kind='human' AND disabled_at IS NULL")
        .bind(&input.username).fetch_optional(&state.pool).await?;
    let hash: String = row
        .as_ref()
        .map(|r| r.get("password_hash"))
        .unwrap_or_else(|| state.dummy_password_hash.as_ref().clone());
    let original_hash = hash.clone();
    let verified = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        PasswordHash::new(&hash).ok().is_some_and(|hash| {
            argon2()
                .verify_password(input.password.as_bytes(), &hash)
                .is_ok()
        })
    })
    .await
    .map_err(|_| AppError::internal())?;
    if !verified {
        return Err(AppError::auth_required());
    }
    let row = row.ok_or_else(AppError::auth_required)?;
    let id: String = row.get("id");
    let mut tx = state.pool.begin_with("BEGIN IMMEDIATE").await?;
    let clock = state.sample_clock(&mut tx).await?;
    if clock.incident_detected {
        tx.commit().await?;
        return Err(crate::state::clock_reconciliation_error());
    }
    if clock.incident_active {
        return Err(crate::state::clock_reconciliation_error());
    }
    // Re-check under the write lock in case account revocation or a future
    // password change raced the deliberately off-thread password calculation.
    let row = sqlx::query("SELECT name,role FROM principals WHERE id=? AND password_hash=? AND disabled_at IS NULL AND kind='human'")
        .bind(&id).bind(original_hash).fetch_optional(&mut *tx).await?.ok_or_else(AppError::auth_required)?;
    let (actor, token) = issue_browser_session(
        &mut tx,
        id,
        row.get("name"),
        row.get("role"),
        clock.now,
        json!({}),
    )
    .await?;
    tx.commit().await?;
    Ok(signed_in_response(&state, actor, &token))
}

/// Starts a browser session for an account whose credential the caller has
/// just verified under the writer lock. The caller commits.
pub(crate) async fn issue_browser_session(
    tx: &mut SqliteConnection,
    id: String,
    name: String,
    role: String,
    now: i64,
    event_data: Value,
) -> Result<(Actor, String), AppError> {
    let token = secret();
    let session_id = uuid::Uuid::new_v4().to_string();
    // Bound retained session verifiers and active sign-ins for each account.
    sqlx::query("DELETE FROM browser_sessions WHERE principal_id=? AND (expires_at<=? OR revoked_at IS NOT NULL)")
        .bind(&id).bind(now).execute(&mut *tx).await?;
    sqlx::query("UPDATE browser_sessions SET revoked_at=? WHERE principal_id=? AND id NOT IN (SELECT id FROM browser_sessions WHERE principal_id=? AND revoked_at IS NULL ORDER BY expires_at DESC LIMIT 9)")
        .bind(now).bind(&id).bind(&id).execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO browser_sessions(id,principal_id,token_hash,expires_at,created_at) VALUES(?,?,?,?,?)",
    )
    .bind(&session_id)
    .bind(&id)
    .bind(digest(&token))
    .bind(now + SESSION_LIFETIME_MS)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    sqlx::query("INSERT INTO events(actor_id,kind,record_id,data_json,created_at) VALUES(?,'browser_signed_in',?,?,?)")
        .bind(&id).bind(&session_id).bind(event_data.to_string()).bind(now).execute(&mut *tx).await?;
    let actor = Actor {
        id,
        name,
        kind: "human".into(),
        role,
        credential_id: None,
        session_id: Some(session_id),
        credential_attributes: None,
    };
    Ok((actor, token))
}

pub(crate) fn signed_in_response(state: &AppState, actor: Actor, token: &str) -> Response {
    let mut result =
        response(json!({"actor":actor,"csrf_token":csrf_token(token)})).into_response();
    result
        .headers_mut()
        .insert(header::SET_COOKIE, cookie_header(state, token, false));
    result
}

async fn me(auth: Auth) -> Json<Value> {
    response(auth.browser_data())
}
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Empty {}
async fn logout(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Json(input): Json<Empty>,
) -> Result<Response, AppError> {
    if !matches!(auth.credential, Credential::Browser { .. }) {
        return Err(AppError::forbidden(
            "Browser sign-out requires a browser session.",
        ));
    }
    let mut mutation =
        Mutation::begin(&state, &auth, &headers, "POST /api/v1/auth/logout", &input).await?;
    if let Some(replay) = &mutation.replay {
        return Ok(response(replay.clone()).into_response());
    }
    let id = mutation
        .actor
        .session_id
        .clone()
        .ok_or_else(AppError::auth_required)?;
    sqlx::query("UPDATE browser_sessions SET revoked_at=? WHERE id=?")
        .bind(mutation.now)
        .bind(&id)
        .execute(&mut *mutation.tx)
        .await?;
    let data = mutation
        .finish(json!({"signed_out":true}), None, "browser_signed_out", &id)
        .await?;
    let mut result = response(data).into_response();
    result
        .headers_mut()
        .insert(header::SET_COOKIE, cookie_header(&state, "", true));
    Ok(result)
}

pub(crate) fn admin(actor: &Actor) -> Result<(), AppError> {
    if actor.kind != "human" || actor.role != "admin" {
        return Err(AppError::forbidden(
            "A human administrator is required for credential administration.",
        ));
    }
    Ok(())
}
fn agent(actor: &Actor) -> Result<(), AppError> {
    if actor.kind != "agent" || actor.role != "agent" || actor.credential_id.is_none() {
        return Err(AppError::forbidden(
            "This operation requires an agent credential.",
        ));
    }
    Ok(())
}
pub(crate) fn validate_name(name: &str) -> Result<(), AppError> {
    if name.is_empty()
        || name.len() > 100
        || name.trim() != name
        || name.chars().any(char::is_control)
    {
        return Err(AppError::bad_request(
            "name must contain 1 to 100 bytes without control characters or surrounding whitespace.",
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
struct Page {
    cursor: Option<String>,
}
async fn credentials(
    State(state): State<AppState>,
    auth: Auth,
    Query(page): Query<Page>,
) -> Result<Json<Value>, AppError> {
    admin(&auth.actor)?;
    if page.cursor.as_ref().is_some_and(|cursor| !valid_id(cursor)) {
        return Err(AppError::bad_request("Invalid cursor."));
    }
    let rows = sqlx::query("SELECT c.id,c.name AS credential_name,p.name,c.principal_id,c.issued_by,c.created_at,c.revoked_at,c.expires_at,c.class,c.access FROM credentials c JOIN principals p ON p.id=c.principal_id WHERE c.deleted_at IS NULL AND c.id>? ORDER BY c.id LIMIT 201")
        .bind(page.cursor.unwrap_or_default()).fetch_all(&state.pool).await?;
    let next = if rows.len() > 200 {
        Some(rows[199].get::<String, _>("id"))
    } else {
        None
    };
    let items: Vec<_> = rows.iter().take(200).map(|row| json!({"id":row.get::<String,_>("id"), "name":row.get::<String,_>("name"), "credential_name":row.get::<String,_>("credential_name"), "principal_name":row.get::<String,_>("name"), "principal_id":row.get::<String,_>("principal_id"), "issued_by":row.get::<Option<String>,_>("issued_by"), "created_at":timestamp(row.get("created_at")), "revoked_at":row.get::<Option<i64>,_>("revoked_at").map(timestamp), "expires_at":row.get::<Option<i64>,_>("expires_at").map(timestamp), "class":row.get::<String,_>("class"), "access":row.get::<String,_>("access")})).collect();
    Ok(response(json!({"items":items,"next_cursor":next})))
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct NewAgent {
    name: String,
    /// Omitted means `interactive`; skipped when default so fingerprints of
    /// pre-attribute retries are unchanged.
    #[serde(default, skip_serializing_if = "CredentialClass::is_default")]
    class: CredentialClass,
    /// Omitted means `write`.
    #[serde(default, skip_serializing_if = "CredentialAccess::is_default")]
    access: CredentialAccess,
}
async fn create_agent(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Json(input): Json<NewAgent>,
) -> Result<Json<Value>, AppError> {
    admin(&auth.actor)?;
    validate_name(&input.name)?;
    let mut mutation =
        Mutation::begin(&state, &auth, &headers, "POST /api/v1/admin/agents", &input).await?;
    admin(&mutation.actor)?;
    if let Some(replay) = &mutation.replay {
        let mut data = replay.clone();
        data["secret_unavailable"] = json!(true);
        data["next_action"] = json!(
            "Revoke the unused credential, then issue a replacement with a new agent name and idempotency key."
        );
        return Ok(response(data));
    }
    let principal_id = uuid::Uuid::new_v4().to_string();
    let credential_id = uuid::Uuid::new_v4().to_string();
    let token = secret();
    sqlx::query(
        "INSERT INTO principals(id,name,kind,role,created_at) VALUES(?,?,'agent','agent',?)",
    )
    .bind(&principal_id)
    .bind(&input.name)
    .bind(mutation.now)
    .execute(&mut *mutation.tx)
    .await?;
    sqlx::query("INSERT INTO credentials(id,principal_id,token_hash,name,issued_by,created_at,class,access) VALUES(?,?,?,'initial',?,?,?,?)")
        .bind(&credential_id)
        .bind(&principal_id)
        .bind(digest(&token))
        .bind(&mutation.actor.id)
        .bind(mutation.now)
        .bind(input.class.as_str())
        .bind(input.access.as_str())
        .execute(&mut *mutation.tx)
        .await?;
    let mut data = mutation
        .finish(
            json!({"principal_id":principal_id,"credential_id":credential_id,"name":input.name,"credential_name":"initial","class":input.class,"access":input.access}),
            None,
            "agent_credential_issued",
            &credential_id,
        )
        .await?;
    data["token"] = json!(token);
    Ok(response(data))
}

async fn revoke_credential(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Empty>,
) -> Result<Json<Value>, AppError> {
    admin(&auth.actor)?;
    let mut mutation = Mutation::begin(
        &state,
        &auth,
        &headers,
        &format!("POST /api/v1/admin/credentials/{id}/revoke"),
        &input,
    )
    .await?;
    admin(&mutation.actor)?;
    if let Some(replay) = &mutation.replay {
        return Ok(response(replay.clone()));
    }
    let found = sqlx::query("UPDATE credentials SET revoked_at=COALESCE(revoked_at,?) WHERE id=?")
        .bind(mutation.now)
        .bind(&id)
        .execute(&mut *mutation.tx)
        .await?
        .rows_affected();
    if found == 0 {
        return Err(AppError::not_found());
    }
    sqlx::query("UPDATE agent_sessions SET closed_at=COALESCE(closed_at,?) WHERE credential_id=?")
        .bind(mutation.now)
        .bind(&id)
        .execute(&mut *mutation.tx)
        .await?;
    Ok(response(
        mutation
            .finish(
                json!({"id":id,"revoked":true}),
                None,
                "agent_credential_revoked",
                &id,
            )
            .await?,
    ))
}

async fn delete_credential(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(input): Json<Empty>,
) -> Result<Json<Value>, AppError> {
    admin(&auth.actor)?;
    let mut mutation = Mutation::begin(
        &state,
        &auth,
        &headers,
        &format!("POST /api/v1/admin/credentials/{id}/delete"),
        &input,
    )
    .await?;
    admin(&mutation.actor)?;
    if let Some(replay) = &mutation.replay {
        return Ok(response(replay.clone()));
    }
    let row = sqlx::query("SELECT revoked_at,deleted_at FROM credentials WHERE id=?")
        .bind(&id)
        .fetch_optional(&mut *mutation.tx)
        .await?
        .ok_or_else(AppError::not_found)?;
    if row.get::<Option<i64>, _>("deleted_at").is_some() {
        return Err(AppError::not_found());
    }
    if row.get::<Option<i64>, _>("revoked_at").is_none() {
        return Err(AppError::conflict(
            "credential_not_revoked",
            "Revoke the credential before deleting it.",
        ));
    }
    sqlx::query("UPDATE credentials SET deleted_at=? WHERE id=?")
        .bind(mutation.now)
        .bind(&id)
        .execute(&mut *mutation.tx)
        .await?;
    Ok(response(
        mutation
            .finish(
                json!({"id":id,"deleted":true}),
                None,
                "agent_credential_deleted",
                &id,
            )
            .await?,
    ))
}

async fn create_session(
    State(state): State<AppState>,
    auth: Auth,
    headers: HeaderMap,
    Json(input): Json<coordinator_core::SessionInput>,
) -> Result<Json<Value>, AppError> {
    agent(&auth.actor)?;
    if !valid_id(&input.session_id)
        || !valid_id(&input.workstation_id)
        || input.harness.is_empty()
        || input.harness.len() > 200
        || input.harness.chars().any(char::is_control)
        || input.capabilities.len() > 64
        || input
            .capabilities
            .iter()
            .any(|v| v.is_empty() || v.len() > 128 || v.chars().any(char::is_control))
    {
        return Err(AppError::bad_request(
            "Invalid session identity, workstation, harness, or capabilities.",
        ));
    }
    // Never persist the resume proof, including in idempotency receipts/events.
    let proof_hash = digest(
        one_header(&headers, PROOF_HEADER)?
            .filter(|proof| valid_secret(proof))
            .ok_or_else(|| AppError::bad_request("A random session proof is required."))?,
    );
    let fingerprint = json!({"input":input,"proof_hash":proof_hash});
    let mut mutation = Mutation::begin(
        &state,
        &auth,
        &headers,
        "POST /api/v1/sessions",
        &fingerprint,
    )
    .await?;
    agent(&mutation.actor)?;
    if input.subagent.is_some() {
        credential_attributes::require_subagent_access(&mutation.actor)?;
    }
    if let Some(replay) = &mutation.replay {
        return Ok(response(replay.clone()));
    }
    let existing = sqlx::query("SELECT * FROM agent_sessions WHERE id=?")
        .bind(&input.session_id)
        .fetch_optional(&mut *mutation.tx)
        .await?;
    let subagent_identity =
        resolve_subagent(&mut mutation, input.subagent.as_ref(), existing.is_none()).await?;
    let data = if let Some(existing) = existing {
        if existing.get::<String, _>("principal_id") != mutation.actor.id
            || Some(existing.get::<String, _>("credential_id")) != mutation.actor.credential_id
            || !constant_eq(&existing.get::<String, _>("proof_hash"), &proof_hash)
            || existing.get::<String, _>("workstation_id") != input.workstation_id
            || existing.get::<String, _>("harness") != input.harness
            || serde_json::from_str::<Vec<String>>(&existing.get::<String, _>("capabilities"))?
                != input.capabilities
            || existing.get::<Option<String>, _>("subagent_identity_id") != subagent_identity
            || existing.get::<Option<String>, _>("parent_session_id")
                != input.subagent.as_ref().map(|s| s.parent_session_id.clone())
        {
            return Err(AppError::conflict(
                "session_conflict",
                "That session identity is already registered with different parameters.",
            ));
        }
        if existing.get::<Option<i64>, _>("closed_at").is_some() {
            return Err(AppError::conflict(
                "session_closed",
                "This session is closed. Create a new session identity and proof.",
            ));
        }
        if let Some(build) = crate::client_build::from_headers(&headers) {
            crate::client_build::record_session(
                &mut mutation.tx,
                &input.session_id,
                &build,
                mutation.now,
            )
            .await?;
        }
        let existing = sqlx::query("SELECT * FROM agent_sessions WHERE id=?")
            .bind(&input.session_id)
            .fetch_one(&mut *mutation.tx)
            .await?;
        session_json(&mut mutation.tx, &existing).await?
    } else {
        sqlx::query("INSERT INTO agent_sessions(id,principal_id,credential_id,workstation_id,proof_hash,created_at,capabilities,harness,subagent_identity_id,parent_session_id) VALUES(?,?,?,?,?,?,?,?,?,?)")
            .bind(&input.session_id).bind(&mutation.actor.id).bind(&mutation.actor.credential_id).bind(&input.workstation_id).bind(&proof_hash).bind(mutation.now)
            .bind(serde_json::to_string(&input.capabilities)?).bind(&input.harness).bind(&subagent_identity).bind(input.subagent.as_ref().map(|s| &s.parent_session_id)).execute(&mut *mutation.tx).await?;
        if let Some(build) = crate::client_build::from_headers(&headers) {
            crate::client_build::record_session(
                &mut mutation.tx,
                &input.session_id,
                &build,
                mutation.now,
            )
            .await?;
        }
        let row = sqlx::query("SELECT * FROM agent_sessions WHERE id=?")
            .bind(&input.session_id)
            .fetch_one(&mut *mutation.tx)
            .await?;
        session_json(&mut mutation.tx, &row).await?
    };
    Ok(response(
        mutation
            .finish(data, None, "agent_session_registered", &input.session_id)
            .await?,
    ))
}

async fn resolve_subagent(
    m: &mut Mutation,
    input: Option<&coordinator_core::SubagentInput>,
    new_session: bool,
) -> Result<Option<String>, AppError> {
    let Some(input) = input else {
        return Ok(None);
    };
    validate_name(&input.name)?;
    if input.name.len() > 120 || input.project_id.len() > 128 || input.parent_session_id.len() > 128
    {
        return Err(AppError::bad_request("Invalid subagent identity."));
    }
    let parent = sqlx::query("SELECT s.subagent_identity_id,s.closed_at,c.revoked_at,c.expires_at,i.project_id FROM agent_sessions s JOIN credentials c ON c.id=s.credential_id LEFT JOIN subagent_identities i ON i.id=s.subagent_identity_id WHERE s.id=? AND s.principal_id=?")
        .bind(&input.parent_session_id).bind(&m.actor.id).fetch_optional(&mut *m.tx).await?
        .ok_or_else(|| AppError::bad_request("The parent must be a registered session of this principal."))?;
    if parent
        .get::<Option<String>, _>("project_id")
        .is_some_and(|p| p != input.project_id)
    {
        return Err(AppError::bad_request(
            "The parent subagent belongs to another project.",
        ));
    }
    let parent_identity: Option<String> = parent.get("subagent_identity_id");
    let existing = sqlx::query("SELECT id,parent_identity_id FROM subagent_identities WHERE project_id=? AND principal_id=? AND name=?")
        .bind(&input.project_id).bind(&m.actor.id).bind(&input.name).fetch_optional(&mut *m.tx).await?;
    if let Some(existing) = existing {
        if existing.get::<Option<String>, _>("parent_identity_id") != parent_identity {
            return Err(AppError::conflict(
                "subagent_identity_conflict",
                "A subagent name retains its original parent identity; resume that identity.",
            ));
        }
        return Ok(Some(existing.get("id")));
    }
    if !new_session
        || parent.get::<Option<i64>, _>("closed_at").is_some()
        || parent.get::<Option<i64>, _>("revoked_at").is_some()
        || parent
            .get::<Option<i64>, _>("expires_at")
            .is_some_and(|t| t <= m.now)
    {
        return Err(AppError::bad_request(
            "A new subagent identity requires an active parent session and credential.",
        ));
    }
    let project_exists: i64 = sqlx::query_scalar("SELECT count(*) FROM projects WHERE id=?")
        .bind(&input.project_id)
        .fetch_one(&mut *m.tx)
        .await?;
    if project_exists == 0 {
        return Err(AppError::not_found());
    }
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO subagent_identities(id,project_id,principal_id,name,parent_identity_id,created_by_session_id,created_at) VALUES(?,?,?,?,?,?,?)")
        .bind(&id).bind(&input.project_id).bind(&m.actor.id).bind(&input.name).bind(&parent_identity).bind(&input.parent_session_id).bind(m.now).execute(&mut *m.tx).await?;
    Ok(Some(id))
}

async fn session_json(
    c: &mut SqliteConnection,
    row: &sqlx::sqlite::SqliteRow,
) -> Result<Value, AppError> {
    let identity: Option<String> = row.get("subagent_identity_id");
    let subagent = if let Some(id) = &identity {
        let i = sqlx::query("SELECT project_id,name FROM subagent_identities WHERE id=?")
            .bind(id)
            .fetch_one(c)
            .await?;
        json!({"project_id":i.get::<String,_>("project_id"),"name":i.get::<String,_>("name"),"parent_session_id":row.get::<Option<String>,_>("parent_session_id")})
    } else {
        Value::Null
    };
    Ok(
        json!({"id":row.get::<String,_>("id"),"session_id":row.get::<String,_>("id"),"principal_id":row.get::<String,_>("principal_id"),
        "credential_id":row.get::<String,_>("credential_id"),"workstation_id":row.get::<String,_>("workstation_id"),"subagent_identity_id":identity,"subagent":subagent,
        "harness":row.get::<String,_>("harness"),"capabilities":serde_json::from_str::<Value>(&row.get::<String,_>("capabilities"))?,
        "created_at":timestamp(row.get("created_at")),"closed_at":row.get::<Option<i64>,_>("closed_at").map(timestamp),
        "client_build":crate::client_build::served(row.get("client_build_json"), row.get::<Option<i64>,_>("client_build_at").map(timestamp))}),
    )
}
pub(crate) fn timestamp(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}
async fn get_session(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
) -> Result<Json<Value>, AppError> {
    agent(&auth.actor)?;
    if auth.actor.session_id.as_deref() != Some(&id) {
        return Err(AppError::forbidden(
            "Supply this session's identity and proof to inspect it.",
        ));
    }
    let row = sqlx::query(
        "SELECT * FROM agent_sessions WHERE id=? AND credential_id=? AND principal_id=?",
    )
    .bind(&id)
    .bind(&auth.actor.credential_id)
    .bind(&auth.actor.id)
    .fetch_one(&state.pool)
    .await?;
    Ok(response(
        session_json(&mut *state.pool.acquire().await?, &row).await?,
    ))
}
/// The body of an explicit session close. `force` closes a session that is the
/// designated reviewer of a queued or claimed review, which then needs a
/// human; it never overrides the refusal for held work.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CloseInput {
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    force: bool,
}
async fn close_session(
    State(state): State<AppState>,
    auth: Auth,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(input): Json<CloseInput>,
) -> Result<Json<Value>, AppError> {
    agent(&auth.actor)?;
    if auth.actor.session_id.as_deref() != Some(&id) {
        return Err(AppError::forbidden(
            "Only the authenticated owning session can close itself.",
        ));
    }
    let mut mutation = Mutation::begin(
        &state,
        &auth,
        &headers,
        &format!("POST /api/v1/sessions/{id}/close"),
        &input,
    )
    .await?;
    if let Some(replay) = &mutation.replay {
        return Ok(response(replay.clone()));
    }
    let open: bool = sqlx::query_scalar(
        "SELECT closed_at IS NULL FROM agent_sessions WHERE id=? AND credential_id=?",
    )
    .bind(&id)
    .bind(&mutation.actor.credential_id)
    .fetch_optional(&mut *mutation.tx)
    .await?
    .unwrap_or(false);
    if open {
        crate::session_close::ensure_closable(&mut mutation.tx, &id, mutation.now, input.force)
            .await?;
    }
    sqlx::query(
        "UPDATE agent_sessions SET closed_at=COALESCE(closed_at,?) WHERE id=? AND credential_id=?",
    )
    .bind(mutation.now)
    .bind(&id)
    .bind(&mutation.actor.credential_id)
    .execute(&mut *mutation.tx)
    .await?;
    Ok(response(
        mutation
            .finish_with_event_data(
                json!({"id":id,"session_id":id,"closed":true}),
                &json!({"reason":"explicit","force":input.force}),
                None,
                "agent_session_closed",
                &id,
            )
            .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn salted_argon2id_passwords() {
        let password = "a test password with enough entropy";
        let first = hash_password(password.into()).await.unwrap();
        let second = hash_password(password.into()).await.unwrap();
        assert_ne!(first, second);
        assert!(first.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"));
        assert!(
            argon2()
                .verify_password(password.as_bytes(), &PasswordHash::new(&first).unwrap())
                .is_ok()
        );
        assert!(
            argon2()
                .verify_password(b"incorrect", &PasswordHash::new(&first).unwrap())
                .is_err()
        );
    }
    #[test]
    fn login_budget_bounds_different_names_and_repeated_attempts() {
        let mut limits = crate::state::LoginLimits::default();
        for _ in 0..5 {
            assert!(limits.admit("admin"));
        }
        assert!(!limits.admit("admin"));
        for i in 0..24 {
            assert!(limits.admit(&format!("name-{i}")));
        }
        assert!(!limits.admit("new-name"));
    }
}
