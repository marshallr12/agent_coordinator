//! Shared knowledge and scoped decision request/response types.

use serde::{Deserialize, Serialize};

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeScope {
    #[serde(default)]
    pub task_ids: Vec<String>,
    #[serde(default)]
    pub components: Vec<String>,
    #[serde(default)]
    pub environments: Vec<String>,
    #[serde(default)]
    pub versions: Vec<String>,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeProvenance {
    pub summary: String,
    pub source_uri: Option<String>,
    pub source_task_id: Option<String>,
    pub source_submission_id: Option<String>,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeInput {
    pub kind: String,
    pub title: String,
    pub body: String,
    pub status: String,
    pub scope: KnowledgeScope,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub applicability: String,
    pub provenance: KnowledgeProvenance,
    #[serde(default = "project_collection")]
    pub collection: String,
    #[serde(default)]
    pub share_across_projects: bool,
}

fn project_collection() -> String {
    "project".into()
}

/// The lesson shape accepted as part of an immutable submission transaction.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SubmissionLessonInput {
    pub kind: String,
    pub title: String,
    pub body: String,
    pub status: String,
    pub scope: KnowledgeScope,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub applicability: String,
    #[serde(default = "project_collection")]
    pub collection: String,
    #[serde(default)]
    pub share_across_projects: bool,
    #[serde(default)]
    pub provenance_summary: String,
    pub source_uri: Option<String>,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeEditInput {
    pub expected_revision: i64,
    pub title: String,
    pub body: String,
    pub status: String,
    pub scope: KnowledgeScope,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub applicability: String,
    pub provenance: KnowledgeProvenance,
    pub superseded_by_id: Option<String>,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct KnowledgeFeedbackInput {
    pub expected_revision: i64,
    pub useful: bool,
    #[serde(default)]
    pub comment: String,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionTaskInput {
    pub task_id: String,
    pub task_revision: i64,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionInput {
    pub question: String,
    pub options: Vec<String>,
    pub rationale: String,
    pub required_actor: String,
    pub affected_tasks: Vec<DecisionTaskInput>,
    pub policy_revision: i64,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub conditions: String,
    pub expires_at: Option<i64>,
    /// The option the asker recommends; must be one of `options`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommendation: Option<String>,
    /// A reversible decision with a recommendation proceeds with that
    /// recommendation once its cycle has gone unanswered for 24 hours.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub reversible: bool,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionAnswerInput {
    pub expected_generation: i64,
    pub disposition: String,
    pub answer: String,
    pub rationale: String,
    #[serde(default)]
    pub conditions_confirmed: bool,
    /// Evidence that a human gave this answer to the calling agent session.
    /// Accepted only for `required_actor=human` decisions in a project whose
    /// policy sets `allow_relayed_human_answers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<DecisionRelayInput>,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionRelayInput {
    /// The question exactly as it was put to the human.
    pub prompt: String,
    /// The human's reply exactly as given (an option label or free text).
    pub response: String,
}

/// Re-confirm a decision whose scope pins are out of date with its previous
/// answer. A human only; the answer is copied, not chosen again.
#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionReconfirmInput {
    pub expected_generation: i64,
    pub rationale: String,
    /// Required when the previous answer allowed work.
    #[serde(default)]
    pub conditions_confirmed: bool,
}

#[cfg_attr(feature = "json-schema", derive(schemars::JsonSchema))]
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionReopenInput {
    pub expected_generation: i64,
    pub rationale: String,
    pub affected_tasks: Vec<DecisionTaskInput>,
    pub policy_revision: i64,
    #[serde(default)]
    pub environment: String,
    #[serde(default)]
    pub conditions: String,
    pub expires_at: Option<i64>,
}
