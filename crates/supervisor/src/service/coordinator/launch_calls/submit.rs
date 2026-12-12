//! Recording an implementer launch's submission for it (phase 8, step 8d).
//!
//! A Windows launch holds no coordinator token, so it cannot submit as a
//! Linux launch does. It publishes its commit through the publication
//! broker and asks the host to record the submission. The host takes from
//! the launch only its account of the work ([`evidence`]). Everything
//! else is the host's own: the attempt and generation are the lease the
//! loop holds, the candidate ref is the one the broker fixes for the
//! launch ([`candidate_ref`]), and the commit and tree are read from the
//! remote ([`Candidates`]), which also checks that the commit is built on
//! the commit the launch's clone was made at.
//!
//! The service wants a checkout registered before a code submission. The
//! host registers the launch's clone under names that say what it is; a
//! second try finds it registered and goes on, so a submission the
//! service refused for its evidence can be sent again without another
//! push. A submission the service recorded, but whose answer was lost on
//! the way, is found by the attempt's state: once that is `submitted`,
//! every later try is answered as recorded ([`Submitter::recorded`]).
//!
//! The project is looked for in the first page of the service's list of
//! projects, which is all the CLI's `request` can read; the task and
//! policy revisions sent are the current ones, as a Linux launch sends
//! them, and the service refuses them when they are no longer the ones
//! the claim pinned.
use super::super::{CliOutput, LOST_EXIT};
use super::{Answer, LiveLaunch, Refusal, RoleAccess, data_of, refused_by_service};
use crate::run_loop::renewal;
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};

/// Where the publication broker writes candidates: `<this>/<task>/<launch>`.
pub const CANDIDATE_REFS: &str = "refs/agent-coordinator/candidates";
/// The only fields a launch's submission may hold, each required.
const EVIDENCE: [&str; 3] = ["summary", "acceptance_evidence", "handoff"];
/// The service's code for an attempt whose checkout is registered already.
const REGISTERED: &str = "checkout_registered";
/// The state of an attempt whose submission the service holds.
const SUBMITTED: &str = "submitted";

/// The commit a launch published and the commit's tree, as the remote
/// holds them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Published {
    pub revision: String,
    pub tree: String,
}

/// Reads published candidates from the remote.
pub trait Candidates: Send + Sync {
    /// What the remote holds at `reference`, which must be a commit built
    /// on `base`. An error when there is none, or it cannot be read.
    fn published(&self, reference: &str, base: &str) -> Result<Published>;
}

/// The ref the publication broker publishes `launch`'s candidate of
/// `task` to.
pub fn candidate_ref(task: &str, launch: &str) -> String {
    format!("{CANDIDATE_REFS}/{task}/{launch}")
}

/// The launch's account of its work in `submission`: exactly the fields
/// in [`EVIDENCE`], or `None` when one is missing or another is there.
pub fn evidence(submission: &Map<String, Value>) -> Option<Map<String, Value>> {
    let known = submission
        .keys()
        .all(|key| EVIDENCE.contains(&key.as_str()));
    let whole = EVIDENCE.iter().all(|key| submission.contains_key(*key));
    (known && whole).then(|| submission.clone())
}

/// A published candidate: its ref, what the remote holds there, and the
/// commit it is built on.
pub(super) type Candidate<'a> = (&'a str, &'a Published, &'a str);

/// What the service says of the project and the task now.
struct Facts {
    repository: String,
    remote: String,
    project_policy: u64,
    workflow_policy: u64,
    task_revision: u64,
}

/// One submission in the making: whose it is and how the service is
/// reached.
pub(super) struct Submitter<'a> {
    pub project: &'a str,
    pub workstation: &'a str,
    pub access: &'a RoleAccess,
    pub launch: &'a str,
    pub live: &'a LiveLaunch,
}

impl Submitter<'_> {
    /// Records the submission of `candidate` with the launch's
    /// `evidence`. A try the service did not take is answered as recorded
    /// when the attempt is submitted all the same: an earlier try's
    /// answer was lost.
    pub fn submit(&self, evidence: Map<String, Value>, candidate: Candidate<'_>) -> Answer {
        let answer = self.send(evidence, candidate);
        match answer.refusal() {
            Some(_) if self.recorded() => Answer::Data(json!({"submitted": true})),
            _ => answer,
        }
    }

    /// Whether the service holds a submission of the launch's attempt.
    fn recorded(&self) -> bool {
        let detail = self.access.api.task(self.project, &self.live.task);
        let state = detail
            .ok()
            .and_then(|d| renewal::attempt_state(&d, &self.live.lease.attempt));
        state.as_deref() == Some(SUBMITTED)
    }

    /// Registers the clone and posts the submission of `published` at
    /// `reference` on `base` with the launch's `evidence`.
    fn send(
        &self,
        evidence: Map<String, Value>,
        (reference, published, base): Candidate<'_>,
    ) -> Answer {
        let facts = match self.facts() {
            Ok(facts) => facts,
            Err(error) => return unavailable("read the project", &error),
        };
        if let Some(refused) = self.register(base) {
            return refused;
        }
        let body = body(evidence, &facts, self.live, (reference, published, base));
        answer_of(self.post("submissions", &body), "record the submission")
    }

    /// Runs the CLI's `request` in the launch's session, once more when
    /// the first run's response is lost: the CLI then completes the same
    /// mutation.
    fn request(&self, method: &str, path: &str, input: &[u8]) -> Result<CliOutput> {
        let mut args = vec!["request".to_owned(), format!("--method={method}")];
        args.push(format!("--path={path}"));
        if !input.is_empty() {
            args.push("--input=-".to_owned());
        }
        let run = || self.access.cli.run(&self.live.session, &args, input);
        match run()? {
            lost if lost.code == Some(LOST_EXIT) => run(),
            first => Ok(first),
        }
    }

    /// The `data` the service answers a read of `path` with.
    fn get(&self, path: &str) -> Result<Value> {
        let output = self.request("get", path, b"")?;
        ensure!(output.succeeded(), "the read of {path} was refused");
        let mut body: Value = serde_json::from_slice(&output.stdout)?;
        Ok(body.get_mut("data").map(Value::take).unwrap_or(body))
    }

    /// Posts `body` to `what` of the launch's attempt.
    fn post(&self, what: &str, body: &Value) -> Result<CliOutput> {
        let (project, attempt) = (self.project, &self.live.lease.attempt);
        let path = format!("/api/v1/projects/{project}/attempts/{attempt}/{what}");
        self.request("post", &path, body.to_string().as_bytes())
    }

    /// Reads the project, its workflow policy and the task.
    fn facts(&self) -> Result<Facts> {
        let project = project_in(&self.get("/api/v1/projects")?, self.project)?;
        let path = format!("/api/v1/projects/{}/workflow-policy", self.project);
        let (policy, task) = (
            self.get(&path)?,
            self.access.api.task(self.project, &self.live.task)?,
        );
        Ok(Facts {
            repository: text(&project, "repository_url")?,
            remote: text(&policy, "canonical_repository_key")?,
            project_policy: number(&project, "policy_revision")?,
            workflow_policy: number(&policy, "revision")?,
            task_revision: number(&task, "revision")?,
        })
    }

    /// Registers the launch's clone, made at `base`, as the attempt's
    /// checkout. `None` once it is registered, now or by an earlier try.
    fn register(&self, base: &str) -> Option<Answer> {
        let body = json!({
            "generation": self.live.lease.generation,
            "workstation_id": self.workstation,
            "identity": format!("agentc-launch:{}", self.launch),
            "path": format!("agentc-launch:{}/clone", self.launch),
            "branch": format!("agentc/{}", self.launch),
            "base_revision": base,
            "clean": true,
        });
        match self.post("checkout", &body) {
            Ok(output) if output.succeeded() => None,
            Ok(output) if output.failure().code == REGISTERED => None,
            other => Some(answer_of(other, "register the clone")),
        }
    }
}

/// The submission the service records: the launch's `evidence` and the
/// host's own facts.
fn body(
    mut evidence: Map<String, Value>,
    facts: &Facts,
    live: &LiveLaunch,
    (reference, published, base): Candidate<'_>,
) -> Value {
    let own = json!({
        "generation": live.lease.generation, "task_revision": facts.task_revision,
        "project_policy_revision": facts.project_policy,
        "workflow_policy_revision": facts.workflow_policy, "kind": "code",
        "repository": facts.repository, "base_revision": base,
        "candidate_revision": published.revision, "candidate_tree": published.tree,
        "candidate_remote": facts.remote, "candidate_ref": reference,
    });
    evidence.extend(own.as_object().cloned().unwrap_or_default());
    Value::Object(evidence)
}

/// The project `id` in the service's list of projects.
fn project_in(listed: &Value, id: &str) -> Result<Value> {
    let items = listed.get("items").unwrap_or(listed).as_array();
    let found = items
        .into_iter()
        .flatten()
        .find(|project| project["id"] == id);
    found.cloned().context("the service lists no such project")
}

/// The text `field` of `value`, which must not be empty.
fn text(value: &Value, field: &str) -> Result<String> {
    let found = value[field].as_str().filter(|text| !text.is_empty());
    found
        .map(str::to_owned)
        .with_context(|| format!("the service named no {field}"))
}

/// The number `field` of `value`.
fn number(value: &Value, field: &str) -> Result<u64> {
    value[field]
        .as_u64()
        .with_context(|| format!("the service named no {field}"))
}

/// The answer for one CLI run that was to `action`: the service's data,
/// its refusal, or that it could not be asked.
fn answer_of(run: Result<CliOutput>, action: &str) -> Answer {
    match run {
        Ok(output) if output.succeeded() => data_of(&output.stdout),
        Ok(output) => refused_by_service(&output.failure().code),
        Err(error) => unavailable(action, &error),
    }
}

/// Logs why the coordinator could not be asked to `action`, and refuses.
pub(super) fn unavailable(action: &str, error: &anyhow::Error) -> Answer {
    eprintln!("agentc-supervisor launch calls: {action}: {error:#}");
    Answer::refused(Refusal::CoordinatorUnavailable)
}
