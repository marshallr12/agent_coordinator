//! Vendor-neutral request types shared by the coordination server and clients.
use serde::{Deserialize, Serialize};
pub mod client_build;
pub use client_build::{CLIENT_BUILD_HEADER, ClientBuild};
pub mod history;
pub use history::*;
pub mod objectives;
pub use objectives::*;
pub mod knowledge;
pub use knowledge::*;
pub mod imports;
pub use imports::*;
pub mod artifacts;
pub use artifacts::*;
pub mod workflow;
pub use workflow::*;

pub const INSTRUCTION_VERSION: &str = "12";
pub const REQUIRED_SECTION: &str = "coordination-v8";

/// Immutable source and target identity embedded in every workspace binary.
pub const BUILD_SOURCE_COMMIT: &str = env!("COORDINATOR_SOURCE_COMMIT");
pub const BUILD_SOURCE_REPOSITORY: &str = env!("COORDINATOR_SOURCE_REPOSITORY");
pub const BUILD_TARGET_OS: &str = env!("COORDINATOR_TARGET_OS");
pub const BUILD_TARGET_ARCH: &str = env!("COORDINATOR_TARGET_ARCH");
pub const BUILD_DIRTY: &str = env!("COORDINATOR_BUILD_DIRTY");
pub const CLIENT_PROTOCOL_VERSIONS: &[&str] = &["v1"];
pub const CLIENT_CAPABILITIES: &[&str] = &["durable_candidate_submission_fields"];
pub const CLIENT_SUPPORTED_TARGETS: &[&str] = &["linux-x86_64", "linux-aarch64", "windows-x86_64"];

pub fn build_identity() -> serde_json::Value {
    serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "source_commit": BUILD_SOURCE_COMMIT,
        "source_repository": BUILD_SOURCE_REPOSITORY,
        "target_os": BUILD_TARGET_OS,
        "target_arch": BUILD_TARGET_ARCH,
        "dirty": BUILD_DIRTY == "true",
    })
}

pub fn client_compatibility() -> serde_json::Value {
    serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "supported_protocol_versions": CLIENT_PROTOCOL_VERSIONS,
        "capabilities": CLIENT_CAPABILITIES,
        "build": build_identity(),
    })
}

pub fn service_client_compatibility() -> serde_json::Value {
    serde_json::json!({
        "required_protocol_versions": CLIENT_PROTOCOL_VERSIONS,
        "required_capabilities": CLIENT_CAPABILITIES,
        "compatible_client": {
            "version": env!("CARGO_PKG_VERSION"),
            "source_commit": BUILD_SOURCE_COMMIT,
            "source_repository": BUILD_SOURCE_REPOSITORY,
            "supported_targets": CLIENT_SUPPORTED_TARGETS,
            "verified_packages": [],
            "provenance": "Build the exact named source commit. No checksummed package is registered for this deployment."
        }
    })
}

/// Whether a client's reported build (the served `client_build` object, or
/// null) is the exact build the service's `compatible_client` names: `matches`,
/// `differs`, or `unknown` when no build was reported (older clients, MCP-
/// registered sessions). This is the build part of the CLI's exact-match rule:
/// version, source commit and repository equal, a supported target, a clean
/// build, and a well-formed contract.
pub fn client_build_status_against(
    build: &serde_json::Value,
    compatible_client: &serde_json::Value,
) -> &'static str {
    use serde_json::Value;
    if !build.is_object() {
        return "unknown";
    }
    fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
        value.get(key)?.as_str()
    }
    let version = text(compatible_client, "version");
    let commit = text(compatible_client, "source_commit");
    let repository = text(compatible_client, "source_repository");
    let well_formed = commit
        .is_some_and(|v| v.len() == 40 && v.bytes().all(|byte| byte.is_ascii_hexdigit()))
        && repository
            .is_some_and(|v| v.starts_with("https://") && !v.contains('@') && !v.contains('?'))
        && version.is_some_and(|v| !v.is_empty());
    let supported = compatible_client
        .get("supported_targets")
        .and_then(Value::as_array)
        .zip(text(build, "target"))
        .is_some_and(|(targets, target)| targets.iter().any(|item| item.as_str() == Some(target)));
    let same = text(build, "version") == version
        && text(build, "commit") == commit
        && text(build, "repository") == repository;
    let clean = build.get("dirty").and_then(Value::as_bool) == Some(false);
    if well_formed && same && supported && clean {
        "matches"
    } else {
        "differs"
    }
}

/// `client_build_status_against` the running service's own contract.
pub fn client_build_status(build: &serde_json::Value) -> &'static str {
    client_build_status_against(build, &service_client_compatibility()["compatible_client"])
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectInput {
    pub name: String,
    pub repository_url: String,
    pub target_branch: String,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskInput {
    pub title: String,
    #[serde(default)]
    pub description: String,
    pub acceptance_criteria: Vec<String>,
    #[serde(default = "code")]
    pub kind: String,
    #[serde(default = "normal")]
    pub priority: i64,
    #[serde(default)]
    pub depends_on: Vec<String>,
    #[serde(default)]
    pub planned: bool,
    /// Marks the task as delivered by a human: supervisors never receive it
    /// from `next` and cannot claim it, while an interactive CLI session or
    /// the manager still can.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub human_delivered: bool,
    /// Marks an always-admitted fix: `revert`, `fix_target`, `deflake` or
    /// `refusal_fix`. A task without a class created by an agent counts
    /// against the weekly admission budget; an agent may set a class only
    /// with `admission_evidence` the service can verify, or when the operator
    /// designated it for the class.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission_class: Option<String>,
    /// Records the service-verifiable reason for `admission_class`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission_evidence: Option<AdmissionEvidence>,
}

/// What an agent cites to back an `admission_class`: `result_id` names an
/// integration result of the project (a landed revision for `revert`, one with
/// a failed check receipt for `fix_target`, optionally narrowed by
/// `check_name`), and `report_id` names an integrator report of the project
/// (`fix_target` or `flaky` kind, for `fix_target` and `deflake`).
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct AdmissionEvidence {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub report_id: Option<String>,
}
fn code() -> String {
    "code".into()
}
fn normal() -> i64 {
    2
}
fn work() -> String {
    "work".into()
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ClaimInput {
    pub task_id: Option<String>,
    pub expected_task_revision: Option<i64>,
    #[serde(default = "work")]
    pub mode: String,
    pub policy_revision: i64,
    pub instruction_version: String,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Acknowledgment {
    pub project_id: String,
    pub policy_revision: i64,
    pub instruction_version: String,
    pub sections: Vec<String>,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RenewInput {
    pub generation: i64,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointInput {
    pub generation: i64,
    pub summary: String,
    #[serde(default)]
    pub current_action: String,
    #[serde(default)]
    pub next_step: String,
    #[serde(default)]
    pub blockers: Vec<String>,
    /// Register delegated helpers before they contribute to this task.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contributor_session_ids: Vec<String>,
    /// Full 40-hex commit SHA of the work-in-progress commit already pushed to
    /// a durable ref. Recovery verifies against it instead of attestations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revision: Option<String>,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ReleaseInput {
    pub generation: i64,
    pub summary: String,
    #[serde(default)]
    pub blocked: bool,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RecoveryInput {
    pub generation: i64,
    pub disposition: String,
    pub summary: String,
    /// Local attestations, required only when the expired attempt's latest
    /// checkpoint recorded no revision (a legacy checkpoint).
    #[serde(default)]
    pub saved_work_checked: bool,
    #[serde(default)]
    pub running_jobs_checked: bool,
    /// The full commit SHA the recoverer fetched from the expired attempt's
    /// work-in-progress ref; it must equal the recorded checkpoint revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_revision: Option<String>,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CheckoutInput {
    pub generation: i64,
    pub workstation_id: String,
    pub identity: String,
    pub path: String,
    pub branch: String,
    pub base_revision: String,
    pub clean: bool,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PolicyInput {
    pub expected_revision: i64,
    pub review_mode: String,
    pub recovery_mode: String,
    pub lease_seconds: i64,
    pub rules: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub provenance: String,
    pub agent_rule_editing: bool,
    pub automatic_integration: bool,
    /// Omission preserves the current policy for older clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_subagent_reviews: Option<bool>,
    /// `agent` (default) or `integrator`: who integrates approved code
    /// subjects. Human-only; omission preserves the current owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_owner: Option<String>,
    /// The longest an attempt may hold its task, in seconds: 0 (off) or
    /// 600 to 604800. Human-only; omission preserves the current limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_attempt_seconds: Option<i64>,
    /// Let agent sessions record, as relayed, the answers a human gives them
    /// to `required_actor=human` decisions. Human-only; omission preserves
    /// the current setting.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_relayed_human_answers: Option<bool>,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskEdit {
    pub expected_revision: i64,
    pub title: String,
    pub description: String,
    pub acceptance_criteria: Vec<String>,
    pub priority: i64,
    pub depends_on: Vec<String>,
    pub planned: bool,
    /// Omission preserves the current kind and older idempotent request payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// RFC 3339 time at which the service opens this planned task by itself.
    /// Omission keeps the current schedule, `null` clears it.
    #[serde(
        default,
        deserialize_with = "present_or_null",
        skip_serializing_if = "Option::is_none"
    )]
    pub not_before: Option<Option<String>>,
}

/// Distinguishes an absent field (`None`) from an explicit `null` (`Some(None)`).
fn present_or_null<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

/// Human-managed authority for an agent principal or role to edit task definitions.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskDefinitionGrantInput {
    pub target_kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_principal_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_role: Option<String>,
}

/// Revision-checked revocation of a human-managed task-definition grant.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskDefinitionGrantRevoke {
    pub expected_revision: i64,
}

pub fn timestamp(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or(chrono::DateTime::UNIX_EPOCH)
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

/// Milliseconds since the epoch of `text`: an RFC 3339 time (`2026-11-01T00:00:00Z`,
/// any offset) or a bare integer of epoch milliseconds. The inverse of [`timestamp`]
/// for the times it writes; none for anything else, including a time that does
/// not fit in milliseconds.
pub fn parse_timestamp(text: &str) -> Option<i64> {
    let text = text.trim();
    if !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()) {
        return text.parse().ok();
    }
    chrono::DateTime::parse_from_rfc3339(text)
        .ok()
        .map(|time| time.timestamp_millis())
}

/// Stable harness registration; resume proof is supplied only in an HTTP header.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SessionInput {
    pub session_id: String,
    pub workstation_id: String,
    pub harness: String,
    pub capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<SubagentInput>,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct SubagentInput {
    pub project_id: String,
    /// Stable name reused across this subagent's sessions.
    pub name: String,
    pub parent_session_id: String,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UnblockInput {
    pub expected_revision: i64,
    pub reason: String,
}

/// Cancel a task at an exact revision with a rationale and an optional replacement.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct TaskCancelInput {
    pub expected_revision: i64,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement_task_id: Option<String>,
}

#[cfg(test)]
mod timestamp_tests {
    use super::{parse_timestamp, timestamp};

    #[test]
    fn parses_what_timestamp_writes_and_epoch_milliseconds() {
        for ms in [0, 1, 1_793_491_200_123] {
            assert_eq!(parse_timestamp(&timestamp(ms)), Some(ms));
            assert_eq!(parse_timestamp(&ms.to_string()), Some(ms));
        }
        assert_eq!(
            parse_timestamp("2026-11-01T00:00:00Z"),
            Some(1_793_491_200_000)
        );
        for bad in ["", "now", "-1", "1.5", "2026-11-01", "2026-11-01 00:00:00"] {
            assert_eq!(parse_timestamp(bad), None, "{bad}");
        }
    }
}

#[cfg(test)]
mod client_build_status_tests {
    use super::{client_build_status, client_build_status_against};
    use serde_json::{Value, json};

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    fn contract() -> Value {
        json!({"version":"0.1.2","source_commit":COMMIT,"source_repository":"https://example.test/r.git","supported_targets":["linux-x86_64","windows-x86_64"]})
    }

    fn build() -> Value {
        json!({"component":"agent-coordinator","version":"0.1.2","commit":COMMIT,"repository":"https://example.test/r.git","dirty":false,"target":"linux-x86_64","reported_at":"2026-01-01T00:00:00Z"})
    }

    #[test]
    fn matches_only_the_exact_clean_supported_build() {
        assert_eq!(
            client_build_status_against(&build(), &contract()),
            "matches"
        );
        for (key, value) in [
            ("version", json!("0.1.3")),
            ("commit", json!("fedcba9876543210fedcba9876543210fedcba98")),
            ("repository", json!("https://example.test/other.git")),
            ("target", json!("linux-riscv64")),
            ("dirty", json!(true)),
            ("dirty", Value::Null),
        ] {
            let mut changed = build();
            changed[key] = value;
            assert_eq!(
                client_build_status_against(&changed, &contract()),
                "differs",
                "{key}"
            );
        }
        let mut missing = build();
        missing.as_object_mut().unwrap().remove("target");
        assert_eq!(
            client_build_status_against(&missing, &contract()),
            "differs"
        );
    }

    #[test]
    fn a_missing_build_is_unknown_and_a_malformed_contract_never_matches() {
        for none in [Value::Null, json!("x"), json!([])] {
            assert_eq!(client_build_status_against(&none, &contract()), "unknown");
        }
        let mut unknown_commit = contract();
        unknown_commit["source_commit"] = json!("unknown");
        let mut same = build();
        same["commit"] = json!("unknown");
        assert_eq!(
            client_build_status_against(&same, &unknown_commit),
            "differs"
        );
        assert_eq!(client_build_status(&Value::Null), "unknown");
    }
}
