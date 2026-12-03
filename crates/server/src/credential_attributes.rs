//! Agent credential attributes: `class` (who drives the credential) and
//! `access` (whether it may change coordination state).
//!
//! `class=supervised` marks credentials held by unattended, supervisor-launched
//! agents; every event records the class so autonomy can be measured from the
//! audit log. `access=read` credentials (reviewer and shadow host principals)
//! may inspect state and manage their own session, but every other mutation is
//! refused before it touches coordination state.
//!
//! `class=integrator` marks the deterministic integrator's credential. It is
//! scoped both ways: it may only call the integrator routes, and only it may
//! (resolving an integrator report is the one integrator write left to humans).
use serde::{Deserialize, Serialize};

use crate::{auth::Actor, error::AppError};

/// Who drives a credential: a human-attended harness or the supervisor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialClass {
    #[default]
    Interactive,
    Supervised,
    Integrator,
}

/// Whether a credential may change coordination state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CredentialAccess {
    #[default]
    Write,
    Read,
}

/// The attributes stored on one agent credential.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
pub struct CredentialAttributes {
    #[serde(default)]
    pub class: CredentialClass,
    #[serde(default)]
    pub access: CredentialAccess,
}

impl CredentialClass {
    /// True for the default, `interactive`.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The database and wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Interactive => "interactive",
            Self::Supervised => "supervised",
            Self::Integrator => "integrator",
        }
    }
}

impl CredentialAccess {
    /// True for the default, `write`.
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// The database and wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Write => "write",
            Self::Read => "read",
        }
    }
}

impl CredentialAttributes {
    /// Decodes the stored columns; unknown values fail closed as read-only
    /// interactive so a corrupted row can never gain write authority.
    pub fn from_columns(class: &str, access: &str) -> Self {
        let class = match class {
            "supervised" => CredentialClass::Supervised,
            "integrator" => CredentialClass::Integrator,
            _ => CredentialClass::Interactive,
        };
        let access = match access {
            "write" => CredentialAccess::Write,
            _ => CredentialAccess::Read,
        };
        Self { class, access }
    }
}

/// Operations a read-only credential may perform: managing its own session.
fn allowed_for_read_access(operation: &str) -> bool {
    operation == "POST /api/v1/sessions"
        || (operation.starts_with("POST /api/v1/sessions/")
            && (operation.ends_with("/close")
                || operation.ends_with("/instruction-acknowledgments")))
}

/// True when the caller holds a read-only agent credential. Browser sessions
/// and reporters carry no attributes and are never read-only here.
fn is_read_only(actor: &Actor) -> bool {
    actor
        .credential_attributes
        .is_some_and(|a| a.access == CredentialAccess::Read)
}

/// Refuses a mutation from a read-only credential unless it only manages the
/// caller's own session. Browser sessions and reporters carry no attributes.
pub fn require_write_access(actor: &Actor, operation: &str) -> Result<(), AppError> {
    if is_read_only(actor) && !allowed_for_read_access(operation) {
        return Err(AppError::forbidden(
            "This credential is read-only; it may inspect state and manage its own session only.",
        ));
    }
    Ok(())
}

/// Refuses subagent identities to read-only credentials (R-P3b.5(d), U20):
/// they may register their own top-level session but never create or resume
/// a subagent identity, which would extend agent identity from a read key.
pub fn require_subagent_access(actor: &Actor) -> Result<(), AppError> {
    if is_read_only(actor) {
        return Err(AppError::forbidden(
            "This credential is read-only; it cannot register subagent sessions.",
        ));
    }
    Ok(())
}

/// True for the integrator-only API surface: every integrator write except
/// a human's resolution of an integrator report.
fn integrator_operation(operation: &str) -> bool {
    operation.starts_with("POST /api/v1/projects/")
        && operation.contains("/integrator/")
        && !report_resolution(operation)
}

/// True for `POST …/integrator/reports/{id}/resolve` and `POST
/// …/integrator/reports/bulk-resolve`, which only a human may call.
fn report_resolution(operation: &str) -> bool {
    (operation.contains("/integrator/reports/") && operation.ends_with("/resolve"))
        || operation.ends_with("/integrator/reports/bulk-resolve")
}

/// True when the caller holds an integrator credential.
pub fn is_integrator(actor: &Actor) -> bool {
    actor
        .credential_attributes
        .is_some_and(|a| a.class == CredentialClass::Integrator)
}

/// True when the caller is an unattended launcher: a supervised credential, or
/// a read-only (shadow) credential that mirrors one. Human-delivered tasks are
/// never offered to or claimed by these callers.
pub fn is_supervisor(actor: &Actor) -> bool {
    actor.credential_attributes.is_some_and(|a| {
        a.class == CredentialClass::Supervised || a.access == CredentialAccess::Read
    })
}

/// Keeps the integrator credential and the integrator routes paired: an
/// integrator credential may call nothing else (not even sessions), and no
/// other principal may call the integrator routes.
pub fn require_class_scope(actor: &Actor, operation: &str) -> Result<(), AppError> {
    match (is_integrator(actor), integrator_operation(operation)) {
        (true, false) => Err(AppError::forbidden(
            "This integrator credential may only call the integrator API.",
        )),
        (false, true) => Err(AppError::forbidden(
            "Only an integrator credential may call the integrator API.",
        )),
        _ => Ok(()),
    }
}

/// The class recorded on audit events; `None` for human browser sessions and
/// job reporters, which are not agent credentials.
pub fn event_class(actor: &Actor) -> Option<&'static str> {
    actor.credential_attributes.map(|a| a.class.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_columns_fail_closed() {
        let parsed = CredentialAttributes::from_columns("bogus", "bogus");
        assert_eq!(parsed.class, CredentialClass::Interactive);
        assert_eq!(parsed.access, CredentialAccess::Read);
    }

    #[test]
    fn integrator_class_round_trips_and_is_scoped_both_ways() {
        let parsed = CredentialAttributes::from_columns("integrator", "write");
        assert_eq!(parsed.class.as_str(), "integrator");
        assert!(integrator_operation(
            "POST /api/v1/projects/p/integrator/results"
        ));
        assert!(!integrator_operation("POST /api/v1/projects/p/tasks"));
        assert!(!integrator_operation("POST /api/v1/sessions"));
        assert!(integrator_operation(
            "POST /api/v1/projects/p/integrator/reports"
        ));
        assert!(!integrator_operation(
            "POST /api/v1/projects/p/integrator/reports/r1/resolve"
        ));
    }

    #[test]
    fn bulk_resolve_is_not_an_integrator_only_operation() {
        let operation = "POST /api/v1/projects/p/integrator/reports/bulk-resolve";
        assert!(!integrator_operation(operation));
        let human = Actor {
            id: "h".into(),
            name: "human".into(),
            kind: "human".into(),
            role: "admin".into(),
            credential_id: None,
            session_id: None,
            credential_attributes: None,
        };
        assert!(require_class_scope(&human, operation).is_ok());
        let integrator = Actor {
            credential_attributes: Some(CredentialAttributes {
                class: CredentialClass::Integrator,
                access: CredentialAccess::Write,
            }),
            ..human
        };
        assert!(require_class_scope(&integrator, operation).is_err());
        assert!(
            require_class_scope(&integrator, "POST /api/v1/projects/p/integrator/reports").is_ok()
        );
    }

    #[test]
    fn read_access_allows_only_own_session_management() {
        assert!(allowed_for_read_access("POST /api/v1/sessions"));
        assert!(allowed_for_read_access("POST /api/v1/sessions/s1/close"));
        assert!(allowed_for_read_access(
            "POST /api/v1/sessions/s1/instruction-acknowledgments"
        ));
        assert!(!allowed_for_read_access("POST /api/v1/projects/p/tasks"));
        assert!(!allowed_for_read_access("POST /api/v1/sessions/s1/other"));
    }
}
