mod adopt;
mod artifact_transfer;
mod autonomy_window;
mod candidate_checkpoint;
mod config;
mod file_lock;
mod integrator_reports;
mod job_state;
mod lifecycle;
mod mcp_client;
mod operator;
mod session_adoption;
mod sessions;
mod shared;
mod state;
mod wip_checkpoint;
mod worktree;

use std::env;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use coordinator_client::{ApiResponse, ClientError, CoordinatorClient, HttpMethod, SessionAuth};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use state::{OrientationVersion, PendingMutation, SessionState};
use uuid::Uuid;

#[derive(Parser)]
#[command(
    name = "agent-coordinator",
    version,
    about = "Native Agent Coordinator client"
)]
struct Cli {
    /// Repository binding. Defaults to .agent-coordinator.toml in this directory or a parent.
    #[arg(long, global = true, env = "AGENT_COORDINATOR_REPO_CONFIG")]
    repo_config: Option<PathBuf>,

    /// Local harness-session name. Set a different value for every independent harness.
    #[arg(long, global = true, env = "AGENT_COORDINATOR_SESSION")]
    session: Option<String>,

    /// Protected directory containing this runner's session state and mutation journals.
    #[arg(long, global = true, env = "AGENT_COORDINATOR_STATE_DIR")]
    state_dir: Option<PathBuf>,

    /// Permit plain HTTP only when the service is on a loopback address.
    #[arg(long, global = true, env = "AGENT_COORDINATOR_ALLOW_INSECURE_LOOPBACK")]
    allow_insecure_loopback: bool,

    /// Emit the complete response as compact JSON instead of a human-readable summary.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Adopt a repository: connect an existing Git repository to a coordinator project.
    ///
    /// Links the matching project (or waits for you to create it in the
    /// dashboard), writes `.agent-coordinator.toml` and the instruction block
    /// for Claude Code and Codex, verifies, and commits. Sends only GET
    /// requests and needs no binding or --session. Unrelated to
    /// `session adopt-mcp`, which adopts an MCP session.
    #[command(alias = "scaffold")]
    Adopt(adopt::AdoptArgs),
    /// Diagnose, migrate, adopt, or close this harness's protected session; none renews ownership.
    Session {
        #[command(subcommand)]
        command: session_adoption::SessionCommand,
    },
    /// List open agent sessions connected to the bound project (who is still working).
    Sessions {
        #[command(subcommand)]
        command: sessions::SessionsCommand,
    },
    /// Launch a trusted MCP client with this connected harness's credentials in its environment.
    McpClient(mcp_client::LaunchArgs),
    /// Group child tasks under a general objective with its own completion evidence.
    Objectives {
        #[command(subcommand)]
        command: operator::ObjectivesCommand,
    },
    /// Read or revise current project policy and inspect its history.
    Policy {
        #[command(subcommand)]
        command: operator::PolicyCommand,
    },
    /// Inspect or administer project-scoped task-definition editing grants.
    TaskDefinitionGrants {
        #[command(subcommand)]
        command: operator::TaskDefinitionGrantCommand,
    },
    /// Search bounded project context and explicitly shared knowledge.
    Context(shared::ContextArgs),
    /// Read and revise shared lessons, facts, and historical context.
    Knowledge {
        #[command(subcommand)]
        command: shared::KnowledgeCommand,
    },
    /// Inspect scoped decisions and preserve their answers.
    Decisions {
        #[command(subcommand)]
        command: shared::DecisionsCommand,
    },
    /// Inspect evidence artifacts and register external links or uploads.
    Artifacts {
        #[command(subcommand)]
        command: shared::ArtifactsCommand,
    },
    /// Preview and explicitly apply bounded Markdown source imports.
    Imports {
        #[command(subcommand)]
        command: shared::ImportsCommand,
    },
    /// Export a service-authoritative Markdown snapshot.
    Export(ListArgs),
    /// Compare this executable with the service's anonymous compatibility contract.
    Compatibility,
    /// Show local version, source commit, target, protocols, and capabilities as JSON.
    ClientInfo,
    /// Create or resume this harness session and return project orientation. Never claims work.
    Connect(ConnectArgs),
    /// List or create projects.
    Projects {
        #[command(subcommand)]
        command: ProjectsCommand,
    },
    /// List or create tasks in the bound project.
    Tasks {
        #[command(subcommand)]
        command: TasksCommand,
    },
    /// Claim one explicit task or the next eligible task.
    Claim(ClaimArgs),
    /// Renew an active attempt lease.
    Renew(AttemptGenerationArgs),
    /// Save a checkpoint without implicitly renewing the lease.
    Checkpoint(CheckpointArgs),
    /// Release an attempt without marking its task complete.
    Release(AttemptInputArgs),
    /// Prepare and register a separate clean Git worktree.
    Worktree {
        #[command(subcommand)]
        command: WorktreeCommand,
    },
    /// List and reserve named shared resources.
    Resources {
        #[command(subcommand)]
        command: ResourcesCommand,
    },
    /// Inspect or release reservations held by attempts.
    Reservations {
        #[command(subcommand)]
        command: ReservationsCommand,
    },
    /// Run and inspect durable local jobs.
    Jobs {
        #[command(subcommand)]
        command: JobsCommand,
    },
    /// Inspect the human-managed required-check roster.
    Checks {
        #[command(subcommand)]
        command: ChecksCommand,
    },
    /// Submit immutable implementation or general-work evidence.
    Submissions {
        #[command(subcommand)]
        command: SubmissionsCommand,
    },
    /// List, claim, and decide review activities.
    Reviews {
        #[command(subcommand)]
        command: ReviewsCommand,
    },
    /// List, claim, publish, and finish integration activities.
    Integrations {
        #[command(subcommand)]
        command: IntegrationsCommand,
    },
    /// List and read the integrator's reports (read-only; a human resolves them).
    IntegratorReports {
        #[command(subcommand)]
        command: integrator_reports::IntegratorReportsCommand,
    },
    /// Read the project's autonomy metrics for the exact window [start, end) (--json exports the complete reply).
    AutonomyWindow(autonomy_window::AutonomyWindowArgs),
    /// Revise (reopen) a task's current submission with a reason code and evidence.
    Revise(lifecycle::ReviseArgs),
    /// Clear a task's blocker with a rationale (agents: needs recovery_mode=agent).
    Unblock(lifecycle::LifecycleArgs),
    /// Cancel an open or planned task with a rationale and optional replacement.
    ///
    /// Who may: a human always. An agent session may cancel a task whose origin
    /// is `agent` or `service` (see `tasks show`); on a `human`-origin task it
    /// needs the project's agent_rule_editing delegation. A revert task follows
    /// the same rule by its own origin (its creator's, or `service` for an
    /// automatic revert), but an agent that contributed to the reverted change
    /// is refused with `revert_author_conflict`.
    ///
    /// A task waiting for review or integration is canceled in one step: the
    /// queued activities are canceled with the reason, and the submission and
    /// reviews stay as history. Refused while an attempt is live
    /// (`task_attempt_protected`), and with `task_workflow_protected` while a
    /// review or integration is claimed or needs recovery, once a publication
    /// intent exists or while a publication's outcome is unknown.
    Cancel(lifecycle::CancelArgs),
    /// Archive a task so it leaves the queue but keeps its records.
    ///
    /// Who may: a human always. An agent session may archive only a task whose
    /// origin is `agent` or `service` (revert tasks included, by their own origin,
    /// unless it contributed to the reverted change: `revert_author_conflict`);
    /// a `human`-origin task is a human gate. Refused while an attempt or
    /// review/integration work is active.
    Archive(lifecycle::LifecycleArgs),
    /// Restore an archived task to the queue.
    ///
    /// Who may: a human always. An agent session may restore only a task whose
    /// origin is `agent` or `service` (revert tasks included); a `human`-origin
    /// task is a human gate.
    Restore(lifecycle::LifecycleArgs),
    /// Delete a canceled or planned task that has no history.
    ///
    /// Who may: a human always. An agent session may delete only a task whose
    /// origin is `agent` or `service` (revert tasks included); a `human`-origin
    /// task is a human gate. Refused with `task_history_protected` when the task has
    /// attempts, dependencies, objective links or workflow links: archive it.
    Delete(lifecycle::LifecycleArgs),
    /// Mark a task human-delivered (or clear the mark) so supervisors never claim it.
    ///
    /// Who may: a human or an interactive session may mark; only a human may
    /// clear (`--clear`). A supervisor may do neither. The task's revision does
    /// not change, so a submission under review stays current.
    HumanDelivery(lifecycle::HumanDeliveryArgs),
    /// Release a task the revise limit parked, so agents may claim it again.
    ///
    /// Who may: a human only; agent credentials are refused. The task must be
    /// open and parked now (`revise_limit_reached`). Revises made before this
    /// action stop counting toward the limit; later ones count as usual. The
    /// task's revision does not change.
    Unpark(lifecycle::UnparkArgs),
    /// Record an explicit recovery inspection and disposition.
    Recovery {
        #[command(subcommand)]
        command: RecoveryCommand,
    },
    /// Send a bounded API request. POST requests use durable mutation state.
    Request(RequestArgs),
    /// Retry the exact pending mutation and its saved idempotency key.
    Retry,
    #[command(name = "__job-guardian", hide = true)]
    JobGuardian(JobGuardianArgs),
}

#[derive(Subcommand)]
enum WorktreeCommand {
    /// Create a new worktree and register it to the current attempt.
    Prepare(WorktreePrepareArgs),
}

#[derive(Args)]
struct WorktreePrepareArgs {
    #[arg(long)]
    attempt: String,
    #[arg(long)]
    generation: u64,
    /// Existing clean checkout of the configured repository.
    #[arg(long, default_value = ".")]
    source: PathBuf,
    /// New worktree directory. Its parent must already exist.
    #[arg(long)]
    path: PathBuf,
    /// New local branch for this attempt.
    #[arg(long)]
    branch: String,
    /// Commit-ish to resolve and check out exactly.
    #[arg(long)]
    base: String,
}

#[derive(Subcommand)]
enum ResourcesCommand {
    /// List resources configured by human administrators.
    List(ListArgs),
    /// Atomically reserve the complete resource set in a JSON file.
    Reserve(AttemptInputArgs),
    /// Release a reservation after all attached jobs are terminal.
    Release(ReservationReleaseArgs),
}

#[derive(Subcommand)]
enum ReservationsCommand {
    /// List reservations and their held or recovery-required state.
    List(ListArgs),
    /// Release a reservation after all attached jobs are terminal.
    Release(ReservationReleaseArgs),
}

#[derive(Args)]
struct ReservationReleaseArgs {
    #[arg(long)]
    reservation: String,
    #[arg(long)]
    generation: u64,
    #[arg(long)]
    reason: String,
}

#[derive(Subcommand)]
enum JobsCommand {
    /// List remotely registered jobs without starting anything.
    List(ListArgs),
    /// Inspect one remotely registered job without starting anything.
    Status(JobStatusArgs),
    /// Register and start one durable local producer.
    Run(JobRunArgs),
    /// Reattach reporting to an existing local producer; never launches one.
    Reconnect(JobLocalArgs),
    /// Inspect protected local job state; never launches one.
    Inspect(JobLocalArgs),
}

#[derive(Subcommand)]
enum ChecksCommand {
    /// Show the exact required identity, version, and environment tuples.
    List,
}

#[derive(Subcommand)]
enum SubmissionsCommand {
    /// Submit a clean committed code candidate from the attempt's prepared checkout.
    Code(CodeSubmissionArgs),
    /// Submit acceptance evidence for a general task without Git fields.
    General(GeneralSubmissionArgs),
}

#[derive(Subcommand)]
enum ReviewsCommand {
    /// List review activities for one subject task without claiming them.
    List(WorkflowListArgs),
    /// Inspect one review activity without claiming it.
    Status(ActivityArgs),
    /// Claim one exact review activity and immutable submission.
    Claim(ActivityClaimArgs),
    /// Renew a claimed review activity.
    Renew(ActivityAttemptArgs),
    /// Release a claimed review activity with a JSON handoff.
    Release(ActivityAttemptInputArgs),
    /// Record an immutable agent review decision.
    Decide(ReviewDecisionArgs),
}

#[derive(Subcommand)]
enum IntegrationsCommand {
    /// List integration activities for one subject task without claiming them.
    List(WorkflowListArgs),
    /// Inspect one integration activity without claiming it.
    Status(ActivityArgs),
    /// Claim one exact approved integration activity and immutable submission.
    Claim(ActivityClaimArgs),
    /// Renew a claimed integration activity.
    Renew(ActivityAttemptArgs),
    /// Release a claimed integration activity with a JSON handoff.
    Release(ActivityAttemptInputArgs),
    /// Prepare an exact local integration result and register publication intent.
    Prepare(IntegrationPrepareArgs),
    /// Publish the prepared result with a fresh authority check and Git CAS.
    Publish(IntegrationOperationArgs),
    /// Observe the remote target after an interrupted or uncertain publication.
    Reconcile(IntegrationOperationArgs),
    /// Submit fresh, exact remote observation evidence for guarded agent reconciliation.
    ReconcileAgent(IntegrationAgentReconcileArgs),
    /// Register exact publication and check-job receipts and finish integration.
    Finish(IntegrationFinishArgs),
}

#[derive(Args)]
struct CodeSubmissionArgs {
    #[arg(long)]
    attempt: String,
    #[arg(long)]
    generation: u64,
    #[arg(long)]
    task_revision: u64,
    #[arg(long)]
    project_policy_revision: u64,
    #[arg(long)]
    workflow_policy_revision: u64,
    /// Prepared worktree registered for this attempt.
    #[arg(long)]
    checkout: PathBuf,
    /// Caller-selected ref under refs/agent-coordinator/candidates/.
    /// Defaults to a stable ref derived from this attempt ID. Refused while
    /// AGENT_COORDINATOR_CANDIDATE_PUSH_SOCKET is set: the helper fixes the ref.
    #[arg(long)]
    candidate_ref: Option<String>,
    /// JSON evidence without kind or Git identity fields.
    #[arg(long)]
    input: PathBuf,
}

#[derive(Args)]
struct GeneralSubmissionArgs {
    #[arg(long)]
    attempt: String,
    #[arg(long)]
    generation: u64,
    #[arg(long)]
    task_revision: u64,
    #[arg(long)]
    project_policy_revision: u64,
    /// JSON summary, acceptance evidence, and handoff without Git fields.
    #[arg(long)]
    input: PathBuf,
}

#[derive(Args)]
struct WorkflowListArgs {
    /// Subject task (ID or unique prefix of at least 8 characters) whose current workflow activities should be listed.
    #[arg(long)]
    task: String,
}

#[derive(Args)]
struct ActivityArgs {
    /// Activity ID, or a unique prefix of at least 8 characters.
    #[arg(long)]
    activity: String,
}

#[derive(Args)]
struct ActivityClaimArgs {
    /// Activity ID, or a unique prefix of at least 8 characters.
    #[arg(long)]
    activity: String,
    /// Submission ID, or a unique prefix of at least 8 characters.
    #[arg(long)]
    submission: String,
    #[arg(long)]
    project_policy_revision: u64,
    #[arg(long)]
    workflow_policy_revision: u64,
    /// Clean local repository or worktree into which the candidate ref is fetched before claiming code review or integration work.
    #[arg(long)]
    candidate_checkout: Option<PathBuf>,
    /// Independence this review claim asserts; with distinct_launch the service refuses a reviewer whose launch a recorded contributor shares.
    #[arg(long, value_parser = ["distinct_launch", "distinct_host", "distinct_vendor"])]
    review_independence: Option<String>,
}

#[derive(Args)]
struct ActivityAttemptArgs {
    #[arg(long)]
    activity: String,
    #[arg(long)]
    attempt: String,
    #[arg(long)]
    generation: u64,
}

#[derive(Args)]
struct ActivityAttemptInputArgs {
    #[command(flatten)]
    authority: ActivityAttemptArgs,
    /// JSON handoff, or - for standard input.
    #[arg(long)]
    input: PathBuf,
}

#[derive(Args)]
struct ReviewDecisionArgs {
    #[command(flatten)]
    authority: ActivityAttemptArgs,
    /// Submission ID, or a unique prefix of at least 8 characters.
    #[arg(long)]
    submission: String,
    /// JSON decision, summary, and findings, or - for standard input.
    #[arg(long)]
    input: PathBuf,
}

#[derive(Args)]
struct IntegrationPrepareArgs {
    #[command(flatten)]
    authority: ActivityAttemptArgs,
    #[arg(long)]
    submission: String,
    /// Isolated checkout registered for the integration attempt.
    #[arg(long)]
    checkout: PathBuf,
    /// Exact full remote target revision expected before publication.
    #[arg(long)]
    expected_target: String,
    /// Exact full candidate revision from the immutable submission.
    #[arg(long)]
    candidate: String,
}

#[derive(Args)]
struct IntegrationOperationArgs {
    #[arg(long)]
    activity: String,
    #[arg(long)]
    attempt: String,
    #[arg(long)]
    generation: u64,
}

#[derive(Args)]
struct IntegrationAgentReconcileArgs {
    #[arg(long)]
    activity: String,
    #[arg(long)]
    attempt: String,
    #[arg(long)]
    generation: u64,
    /// Confirm the old local publication command has exited and released its durable journal lock.
    #[arg(long, default_value_t = false)]
    publisher_stopped: bool,
    /// Describe how termination/isolation was confirmed; this is recorded as workstation evidence.
    #[arg(long)]
    evidence: String,
}

#[derive(Args)]
struct IntegrationFinishArgs {
    #[command(flatten)]
    authority: IntegrationOperationArgs,
    /// JSON summary and check_job_ids, or - for standard input.
    #[arg(long)]
    input: PathBuf,
}

#[derive(Args)]
struct JobStatusArgs {
    #[arg(long)]
    job: String,
}

#[derive(Args)]
struct JobLocalArgs {
    #[arg(long)]
    job: String,
}

#[derive(Args)]
struct JobRunArgs {
    #[arg(long)]
    attempt: String,
    #[arg(long)]
    generation: u64,
    #[arg(long)]
    reservation: String,
    /// Prepared worktree registered for the attempt.
    #[arg(long)]
    checkout: PathBuf,
    /// Integration activity whose prepared result is checked by this job.
    #[arg(long)]
    activity: Option<String>,
    /// JSON file containing label, program, argv, and optional environment/log limit.
    #[arg(long)]
    input: PathBuf,
    /// Maximum seconds of delegated attempt renewal; zero disables renewal.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(u16).range(0..=3600))]
    renew_for_seconds: u16,
    /// Harness PID whose exact process lifetime bounds delegated renewal.
    #[arg(long)]
    watch_pid: Option<u32>,
}

#[derive(Args)]
struct JobGuardianArgs {
    #[arg(long)]
    state_file: PathBuf,
    #[arg(long, value_enum)]
    mode: GuardianModeArg,
}

#[derive(Clone, Copy, ValueEnum)]
enum GuardianModeArg {
    Run,
    Observe,
}

impl From<GuardianModeArg> for coordinator_local::GuardianMode {
    fn from(value: GuardianModeArg) -> Self {
        match value {
            GuardianModeArg::Run => Self::Run,
            GuardianModeArg::Observe => Self::Observe,
        }
    }
}

#[derive(Subcommand)]
enum RecoveryCommand {
    /// Inspect an attempt and its saved work/job evidence without changing it.
    Inspect(RecoveryInspectArgs),
    /// Record inspected saved-work/job evidence and its explicit disposition.
    Resolve(AttemptInputArgs),
}

#[derive(Args)]
struct RecoveryInspectArgs {
    #[arg(long)]
    attempt: String,
}

#[derive(Args)]
struct ConnectArgs {
    /// Stable project-scoped subagent name; reuse across reconnects.
    #[arg(long, requires = "parent_session")]
    subagent: Option<String>,
    /// Registered parent session ID (public identity, not its proof).
    #[arg(long, requires = "subagent")]
    parent_session: Option<String>,
    #[arg(long, default_value = "agent-coordinator-cli")]
    harness: String,
    #[arg(long)]
    workstation: Option<String>,
    #[arg(long = "capability")]
    capabilities: Vec<String>,
}

#[derive(Subcommand)]
enum ProjectsCommand {
    /// List projects; --archived lists only the archived ones.
    List(ProjectListArgs),
    Create(InputArgs),
    /// Archive a project so it leaves the project list but keeps its records (humans only).
    Archive(ProjectArchiveArgs),
    /// Restore an archived project to the project list (humans only).
    Restore(ProjectArchiveArgs),
}

#[derive(Args)]
struct ProjectListArgs {
    #[command(flatten)]
    page: ListArgs,
    /// List archived projects instead of active ones.
    #[arg(long)]
    archived: bool,
}

#[derive(Args)]
struct ProjectArchiveArgs {
    /// Project id; defaults to the bound project.
    #[arg(long)]
    project: Option<String>,
    #[arg(long)]
    reason: String,
}

#[derive(Subcommand)]
enum TasksCommand {
    /// List tasks; the filters take comma-separated values and --archived lists archived tasks.
    List(TaskListArgs),
    Create(InputArgs),
    /// Read a task, its current ownership, and recent evidence.
    Show(operator::TaskArgs),
    /// Page through complete task and workflow evidence by record kind.
    History(operator::HistoryArgs),
    /// Edit an unowned task using its expected revision. Optional JSON kind (code/general) changes its kind; omission preserves it.
    Edit(operator::TaskInput),
}

#[derive(Args)]
struct InputArgs {
    /// JSON file, or - for standard input.
    #[arg(long)]
    input: PathBuf,
}

#[derive(Args)]
struct ListArgs {
    /// Opaque cursor returned by the previous page.
    #[arg(long)]
    cursor: Option<String>,
    /// Requested page size (1 through 200).
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=200))]
    limit: Option<u16>,
}

#[derive(Args)]
struct TaskListArgs {
    #[command(flatten)]
    page: ListArgs,
    /// Only these lifecycles: planned, open, done, canceled, superseded (comma-separated).
    #[arg(long)]
    lifecycle: Option<String>,
    /// Only these work statuses: ready, blocked, in_progress, recovery_required, waiting_review, waiting_integration, integrating, validating, planned, done, canceled, superseded (comma-separated). A page may be short or empty while next_cursor is set; keep following it.
    #[arg(long)]
    work_status: Option<String>,
    /// Only these origins: human, agent, service (comma-separated).
    #[arg(long)]
    origin: Option<String>,
    /// Only these kinds: code, general (comma-separated).
    #[arg(long)]
    kind: Option<String>,
    /// Leave out done tasks.
    #[arg(long)]
    exclude_done: bool,
    /// List archived tasks (canceled tasks are always archived or deleted).
    #[arg(long)]
    archived: bool,
}

#[derive(Args)]
struct ClaimArgs {
    /// Claim ordinary work or inspect an expired attempt for recovery.
    #[arg(long, value_enum, default_value = "work")]
    mode: ClaimMode,
    /// Claim the next eligible task.
    #[arg(long, conflicts_with = "task", required_unless_present = "task")]
    next: bool,
    /// Claim this task ID, or a unique prefix of at least 8 characters.
    #[arg(long, conflicts_with = "next", required_unless_present = "next")]
    task: Option<String>,
    /// Required current task revision when --task is used.
    #[arg(long, requires = "task")]
    revision: Option<u64>,
}

#[derive(Copy, Clone, ValueEnum)]
enum ClaimMode {
    Work,
    Recovery,
}

impl ClaimMode {
    fn as_str(self) -> &'static str {
        match self {
            Self::Work => "work",
            Self::Recovery => "recovery",
        }
    }
}

#[derive(Args)]
struct AttemptGenerationArgs {
    #[arg(long)]
    attempt: String,
    #[arg(long)]
    generation: u64,
}

#[derive(Args)]
struct AttemptInputArgs {
    #[arg(long)]
    attempt: String,
    #[arg(long)]
    generation: u64,
    /// JSON file, or - for standard input.
    #[arg(long)]
    input: PathBuf,
}

/// `checkpoint` arguments: the attempt input plus the optional WIP push.
#[derive(Args)]
struct CheckpointArgs {
    #[command(flatten)]
    attempt: AttemptInputArgs,
    /// Push the prepared worktree's clean commit to a durable WIP ref and
    /// record its full SHA as the checkpoint `revision`.
    #[arg(long)]
    push_wip: bool,
}

#[derive(Copy, Clone, ValueEnum)]
enum RequestMethod {
    Get,
    Post,
    Patch,
}

#[derive(Args)]
struct RequestArgs {
    #[arg(long, value_enum)]
    method: RequestMethod,
    /// Absolute /api/v1 path. Query strings and redirects are refused.
    #[arg(long)]
    path: String,
    /// JSON file, or - for standard input. Required for POST and PATCH.
    #[arg(long)]
    input: Option<PathBuf>,
}

struct ContextData {
    binding_path: PathBuf,
    binding: config::RepositoryBinding,
    origin: String,
    client: CoordinatorClient,
    credential_digest: String,
}

#[derive(Debug)]
struct Failure {
    exit: u8,
    output: Value,
}

impl Failure {
    fn local(exit: u8, code: &str, message: impl Into<String>, retryable: bool) -> Self {
        Self {
            exit,
            output: json!({
                "error": {
                    "code": code,
                    "message": message.into(),
                    "details": {},
                    "next_actions": [],
                    "retryable": retryable
                }
            }),
        }
    }

    fn invalid(error: impl std::fmt::Display) -> Self {
        Self::local(2, "invalid_client_input", error.to_string(), false)
    }

    fn temporary(error: impl std::fmt::Display) -> Self {
        Self::local(7, "transport_failure", error.to_string(), true)
    }

    fn state_access(error: state::StateAccessError) -> Self {
        let operation = error.stage().code();
        let path = error.path().display().to_string();
        let io_error_kind = format!("{:?}", error.io_kind());
        let os_error_code = error.raw_os_error();
        Self {
            exit: 7,
            output: json!({
                "error": {
                    "code": "session_state_access_failure",
                    "message": error.to_string(),
                    "details": {
                        "operation": operation,
                        "path": path,
                        "io_error_kind": io_error_kind,
                        "os_error_code": os_error_code
                    },
                    "next_actions": [{"action": "run_session_diagnose"}],
                    "retryable": true
                }
            }),
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    coordinator_client::set_default_component(coordinator_client::COMPONENT_CLI);
    let cli = Cli::parse();
    let compact = cli.json;
    match run(&cli).await {
        Ok(output) => {
            if compact {
                print_json(&output, true);
            } else {
                print_human(&cli.command, &output);
            }
            ExitCode::SUCCESS
        }
        Err(failure) => {
            if compact {
                print_json(&failure.output, true);
            } else {
                print_human(&cli.command, &failure.output);
            }
            ExitCode::from(failure.exit)
        }
    }
}

fn print_json(value: &Value, compact: bool) {
    let rendered = if compact {
        serde_json::to_string(value)
    } else {
        serde_json::to_string_pretty(value)
    };
    match rendered {
        Ok(rendered) => println!("{rendered}"),
        Err(_) => println!(
            "{{\"error\":{{\"code\":\"output_failure\",\"message\":\"could not encode JSON output\"}}}}"
        ),
    }
}

fn print_human(command: &Command, value: &Value) {
    if let Some(error) = value.get("error") {
        let code = error.get("code").and_then(Value::as_str).unwrap_or("error");
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("request failed");
        println!("Error ({code}): {message}");
        if let Some(help_path) = error.pointer("/details/help_path").and_then(Value::as_str) {
            println!("Help: {help_path}");
        }
        if let Some(help) = error.pointer("/details/service_help/data") {
            println!("Setup:");
            print_json(help, false);
        }
        if let Some(operation) = error.pointer("/details/operation").and_then(Value::as_str) {
            println!("Operation: {operation}");
        }
        if let Some(kind) = error
            .pointer("/details/io_error_kind")
            .and_then(Value::as_str)
        {
            println!("I/O kind: {kind}");
        }
        if let Some(code) = error
            .pointer("/details/os_error_code")
            .and_then(Value::as_i64)
        {
            println!("OS code: {code}");
        }
        if error
            .pointer("/details/required_actor")
            .and_then(Value::as_str)
            == Some("human")
        {
            let gate = error
                .pointer("/details/gate")
                .and_then(Value::as_str)
                .unwrap_or("human");
            println!("Only a human can clear this ({gate}); report it instead of retrying.");
        }
        if let Some(hint) = lifecycle::refusal_hint(code) {
            println!("Hint: {hint}");
        }
        if let Some(actions) = error.get("next_actions").and_then(Value::as_array) {
            for action in actions {
                if let Some(name) = action.get("action").and_then(Value::as_str) {
                    println!("Next: {name}");
                }
            }
        }
        return;
    }

    match command {
        Command::Projects {
            command: ProjectsCommand::List(_),
        } => print_project_table(value),
        Command::Tasks {
            command: TasksCommand::List(_),
        } => print_task_table(value),
        Command::Tasks {
            command: TasksCommand::Show(_),
        } => print_task_detail(value),
        Command::Session {
            command: session_adoption::SessionCommand::Close(_),
        } => match value.pointer("/data/id").and_then(Value::as_str) {
            Some(id) => println!("Closed session {id}."),
            None => print_json(value.get("data").unwrap_or(value), false),
        },
        Command::Sessions { .. } => sessions::print_table(value),
        Command::IntegratorReports {
            command: integrator_reports::IntegratorReportsCommand::List(_),
        } => integrator_reports::print_table(value),
        Command::IntegratorReports {
            command: integrator_reports::IntegratorReportsCommand::Show(_),
        } => integrator_reports::print_detail(value),
        Command::AutonomyWindow(_) => autonomy_window::print_summary(value),
        Command::Adopt(_) => adopt::print_report(value),
        Command::Connect(_) => print_connection(value),
        Command::Claim(_) => print_claim(value),
        Command::Export(_) => {
            if let Some(markdown) = value.pointer("/data/markdown").and_then(Value::as_str) {
                println!("{markdown}");
                print_next_cursor(value);
            } else {
                print_json(value, false);
            }
        }
        Command::Knowledge { .. }
        | Command::Decisions { .. }
        | Command::Artifacts { .. }
        | Command::Context(_) => shared::print_records(value),
        _ => {
            println!("Result:");
            print_json(value.get("data").unwrap_or(value), false);
        }
    }
}

fn print_project_table(value: &Value) {
    let items = value
        .pointer("/data/items")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if items.is_empty() {
        println!("No projects.");
    } else {
        println!("ID\tNAME\tTARGET BRANCH\tREPOSITORY");
        for item in items {
            println!(
                "{}\t{}\t{}\t{}",
                field(item, "id"),
                field(item, "name"),
                field(item, "target_branch"),
                field(item, "repository_url")
            );
        }
    }
    print_next_cursor(value);
}

fn print_task_table(value: &Value) {
    let items = value
        .pointer("/data/items")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    if items.is_empty() {
        println!("No tasks.");
    } else {
        println!("ID\tPRIORITY\tLIFECYCLE\tWORK\tTITLE");
        for item in items {
            println!(
                "{}\t{}\t{}\t{}\t{}",
                field(item, "id"),
                field(item, "priority"),
                field(item, "lifecycle"),
                field(item, "work_status"),
                field(item, "title")
            );
        }
    }
    print_next_cursor(value);
}

/// A short task summary, including the origin that decides who may cancel, archive,
/// restore or delete it, followed by the complete record.
fn print_task_detail(value: &Value) {
    let task = value.get("data").unwrap_or(value);
    for line in task_summary(task) {
        println!("{line}");
    }
    println!("\nResult:");
    print_json(task, false);
}

fn task_summary(task: &Value) -> Vec<String> {
    let mut lines = vec![
        format!("Task: {} — {}", field(task, "id"), field(task, "title")),
        format!("Origin: {}", field(task, "origin")),
        format!(
            "Lifecycle: {} (work {}), revision {}",
            field(task, "lifecycle"),
            field(task, "work_status"),
            field(task, "revision")
        ),
    ];
    if task.get("archived_at").is_some_and(|v| !v.is_null()) {
        lines.push(format!("Archived: {}", field(task, "archived_at")));
    }
    if task.get("human_delivered").and_then(Value::as_bool) == Some(true) {
        lines.push("Human-delivered: supervisors never receive or claim this task".to_owned());
    }
    lines
}

fn print_next_cursor(value: &Value) {
    if let Some(cursor) = value.pointer("/data/next_cursor").and_then(Value::as_str) {
        println!("Next cursor: {cursor}");
    }
}

fn print_connection(value: &Value) {
    let data = value.get("data").unwrap_or(value);
    let resumed = data
        .get("resumed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    println!(
        "Session: {} ({})",
        field(data, "local_session"),
        if resumed { "resumed" } else { "created" }
    );
    let orientation = data.get("orientation").unwrap_or(&Value::Null);
    if let Some(project) = orientation.get("project") {
        println!(
            "Project: {} ({})",
            field(project, "name"),
            field(project, "id")
        );
    }
    println!("Policy revision: {}", field(orientation, "policy_revision"));
    println!(
        "Instruction version: {}",
        field(orientation, "instruction_version")
    );
    if let Some(instructions) = orientation.get("instructions").and_then(Value::as_str) {
        println!("\nInstructions:\n{instructions}");
    }
    if orientation
        .get("instructions_complete")
        .and_then(Value::as_bool)
        == Some(false)
    {
        println!("\nInstructions are incomplete; follow the continuation steps before claiming.");
    }
    if let Some(candidates) = orientation.get("candidates").and_then(Value::as_array)
        && !candidates.is_empty()
    {
        println!("\nCandidate tasks:");
        for candidate in candidates {
            let task = candidate.get("task").unwrap_or(candidate);
            println!("{}\t{}", field(task, "id"), field(task, "title"));
        }
    }
    if let Some(active) = orientation.get("active_attempts").and_then(Value::as_array)
        && !active.is_empty()
    {
        println!("\nActive attempts:");
        for attempt in active {
            println!(
                "{}\ttask {}\tgeneration {}\texpires {}",
                field(attempt, "id"),
                field(attempt, "task_id"),
                field(attempt, "generation"),
                field(attempt, "expires_at")
            );
        }
    }
}

fn print_claim(value: &Value) {
    let claim = value.pointer("/data/claim").unwrap_or(&Value::Null);
    if claim.is_null() {
        println!("No eligible task was claimed.");
        if let Some(reasons) = value.pointer("/data/reasons").and_then(Value::as_array) {
            for reason in reasons {
                println!("Reason: {}", scalar(reason));
            }
        }
        return;
    }
    let task = claim.get("task").unwrap_or(&Value::Null);
    let attempt = claim.get("attempt").unwrap_or(&Value::Null);
    println!(
        "Claimed task: {} — {}",
        field(task, "id"),
        field(task, "title")
    );
    println!(
        "Attempt: {} (generation {}, expires {})",
        field(attempt, "id"),
        field(attempt, "generation"),
        field(attempt, "expires_at")
    );
    if let Some(authority) = value.pointer("/data/current_authority") {
        println!("Current authority:");
        print_json(authority, false);
    }
}

fn field(value: &Value, name: &str) -> String {
    value.get(name).map(scalar).unwrap_or_else(|| "-".into())
}

fn scalar(value: &Value) -> String {
    match value {
        Value::Null => "-".into(),
        Value::String(value) => value.replace(['\t', '\n', '\r'], " "),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        _ => serde_json::to_string(value).unwrap_or_else(|_| "?".into()),
    }
}

async fn run(cli: &Cli) -> std::result::Result<Value, Failure> {
    if let Command::JobGuardian(args) = &cli.command {
        let outcome = coordinator_local::run_guardian(&args.state_file, args.mode.into())
            .await
            .map_err(Failure::temporary)?;
        return serde_json::to_value(outcome).map_err(Failure::invalid);
    }
    if matches!(
        &cli.command,
        Command::Session {
            command: session_adoption::SessionCommand::Diagnose
        }
    ) {
        return session_adoption::diagnose_local(cli);
    }
    if matches!(&cli.command, Command::ClientInfo) {
        return Ok(coordinator_core::client_compatibility());
    }
    if matches!(&cli.command, Command::Compatibility) {
        return compatibility_report(cli).await;
    }
    if let Command::Adopt(args) = &cli.command {
        return adopt::run(cli, args).await;
    }
    let context = build_context(cli).await?;
    match &cli.command {
        Command::Adopt(_) => unreachable!("handled before any binding is read"),
        Command::Session { command } => session_adoption::run(cli, &context, command).await,
        Command::Sessions { command } => sessions::run(cli, &context, command).await,
        Command::McpClient(args) => mcp_client::launch(cli, &context, args).await,
        Command::Objectives { command } => operator::objectives(cli, &context, command).await,
        Command::Policy { command } => operator::policy(cli, &context, command).await,
        Command::TaskDefinitionGrants { command } => {
            operator::task_definition_grants(cli, &context, command).await
        }
        Command::Connect(args) => {
            ensure_compatible(&context).await?;
            connect(cli, &context, args).await
        }
        Command::Compatibility => unreachable!("handled before authenticated context"),
        Command::ClientInfo => unreachable!("handled before authenticated context"),
        Command::Projects { command } => match command {
            ProjectsCommand::List(args) => {
                let mut query = list_query(&args.page);
                if args.archived {
                    query.push(("archived", "true".into()));
                }
                finish(
                    context
                        .client
                        .get_query("/api/v1/projects", &query, None)
                        .await,
                )
            }
            ProjectsCommand::Archive(args) | ProjectsCommand::Restore(args) => {
                let action = if matches!(command, ProjectsCommand::Archive(_)) {
                    "archive"
                } else {
                    "restore"
                };
                let project = args
                    .project
                    .as_deref()
                    .unwrap_or(&context.binding.project_id);
                validate_segment("project", project).map_err(Failure::invalid)?;
                let path = format!("/api/v1/projects/{project}/{action}");
                mutate(cli, &context, &path, json!({"reason": args.reason}), true).await
            }
            ProjectsCommand::Create(input) => {
                let body = read_json(&input.input).map_err(Failure::invalid)?;
                mutate(cli, &context, "/api/v1/projects", body, true).await
            }
        },
        Command::Tasks { command } => {
            let path = format!("/api/v1/projects/{}/tasks", context.binding.project_id);
            match command {
                TasksCommand::List(args) => {
                    let (path, query) = task_list_request(&path, args);
                    finish(context.client.get_query(&path, &query, None).await)
                }
                TasksCommand::Create(input) => {
                    let body = read_json(&input.input).map_err(Failure::invalid)?;
                    mutate(cli, &context, &path, body, true).await
                }
                TasksCommand::History(args) => operator::history(cli, &context, args).await,
                TasksCommand::Show(args) => operator::task_show(cli, &context, args).await,
                TasksCommand::Edit(args) => {
                    operator::task_write(cli, &context, args, "", HttpMethod::Patch).await
                }
            }
        }
        Command::Claim(args) => {
            ensure_compatible(&context).await?;
            claim(cli, &context, args).await
        }
        Command::Renew(args) => {
            let path = attempt_path(&context, &args.attempt, "renew").map_err(Failure::invalid)?;
            mutate(
                cli,
                &context,
                &path,
                json!({"generation": args.generation}),
                true,
            )
            .await
        }
        Command::Checkpoint(args) => checkpoint(cli, &context, args).await,
        Command::Release(args) => {
            let body =
                input_with_generation(&args.input, args.generation).map_err(Failure::invalid)?;
            let path =
                attempt_path(&context, &args.attempt, "release").map_err(Failure::invalid)?;
            mutate(cli, &context, &path, body, true).await
        }
        Command::Worktree { command } => match command {
            WorktreeCommand::Prepare(args) => prepare_worktree(cli, &context, args).await,
        },
        Command::Resources { command } => match command {
            ResourcesCommand::List(args) => finish(
                context
                    .client
                    .get_query("/api/v1/resources", &list_query(args), None)
                    .await,
            ),
            ResourcesCommand::Reserve(args) => {
                let body = input_with_generation(&args.input, args.generation)
                    .map_err(Failure::invalid)?;
                let path = attempt_path(&context, &args.attempt, "reservations")
                    .map_err(Failure::invalid)?;
                mutate(cli, &context, &path, body, true).await
            }
            ResourcesCommand::Release(args) => release_reservation(cli, &context, args).await,
        },
        Command::Reservations { command } => match command {
            ReservationsCommand::List(args) => {
                let path = format!(
                    "/api/v1/projects/{}/reservations",
                    context.binding.project_id
                );
                let optional = optional_state(cli, &context)?;
                let session = optional.as_ref().map(|(_, _, state)| &state.session);
                finish(
                    context
                        .client
                        .get_query(&path, &list_query(args), session)
                        .await,
                )
            }
            ReservationsCommand::Release(args) => release_reservation(cli, &context, args).await,
        },
        Command::Jobs { command } => jobs_command(cli, &context, command).await,
        Command::Checks { command } => match command {
            ChecksCommand::List => {
                let path = format!(
                    "/api/v1/projects/{}/workflow-policy",
                    context.binding.project_id
                );
                let optional = optional_state(cli, &context)?;
                let session = optional.as_ref().map(|(_, _, state)| &state.session);
                finish(context.client.get(&path, session).await)
            }
        },
        Command::Submissions { command } => submissions_command(cli, &context, command).await,
        Command::Context(args) => shared::context(cli, &context, args).await,
        Command::Knowledge { command } => shared::knowledge(cli, &context, command).await,
        Command::Decisions { command } => shared::decisions(cli, &context, command).await,
        Command::Artifacts { command } => shared::artifacts(cli, &context, command).await,
        Command::Imports { command } => shared::imports(cli, &context, command).await,
        Command::Export(args) => shared::export(cli, &context, args).await,
        Command::Reviews { command } => reviews_command(cli, &context, command).await,
        Command::Integrations { command } => integrations_command(cli, &context, command).await,
        Command::IntegratorReports { command } => {
            integrator_reports::run(cli, &context, command).await
        }
        Command::AutonomyWindow(args) => autonomy_window::run(cli, &context, args).await,
        Command::Revise(args) => lifecycle::revise(cli, &context, args).await,
        Command::Unblock(args) => lifecycle::unblock(cli, &context, args).await,
        Command::Cancel(args) => lifecycle::cancel(cli, &context, args).await,
        Command::Archive(args) => lifecycle::archive(cli, &context, args).await,
        Command::Restore(args) => lifecycle::restore(cli, &context, args).await,
        Command::HumanDelivery(args) => lifecycle::human_delivery(cli, &context, args).await,
        Command::Unpark(args) => lifecycle::unpark(cli, &context, args).await,
        Command::Delete(args) => lifecycle::delete(cli, &context, args).await,
        Command::Recovery { command } => match command {
            RecoveryCommand::Inspect(args) => {
                validate_segment("attempt", &args.attempt).map_err(Failure::invalid)?;
                let path = format!(
                    "/api/v1/projects/{}/attempts/{}",
                    context.binding.project_id, args.attempt
                );
                let optional = optional_state(cli, &context)?;
                let session = optional.as_ref().map(|(_, _, state)| &state.session);
                finish(context.client.get(&path, session).await)
            }
            RecoveryCommand::Resolve(args) => {
                let body = input_with_generation(&args.input, args.generation)
                    .map_err(Failure::invalid)?;
                let path = attempt_path(&context, &args.attempt, "recovery-resolution")
                    .map_err(Failure::invalid)?;
                mutate(cli, &context, &path, body, true).await
            }
        },
        Command::Request(args) => request(cli, &context, args).await,
        Command::Retry => retry(cli, &context).await,
        Command::JobGuardian(_) => unreachable!("guardian handled before loading credentials"),
    }
}

/// Records a checkpoint; with `--push-wip`, first pushes the WIP commit and
/// adds its SHA as `revision`.
async fn checkpoint(
    cli: &Cli,
    context: &ContextData,
    args: &CheckpointArgs,
) -> std::result::Result<Value, Failure> {
    let input = &args.attempt;
    let mut body =
        input_with_generation(&input.input, input.generation).map_err(Failure::invalid)?;
    let path = attempt_path(context, &input.attempt, "checkpoints").map_err(Failure::invalid)?;
    if args.push_wip {
        let revision = wip_checkpoint::push(context, &input.attempt, input.generation)?;
        insert_fields(&mut body, [("revision", json!(revision))]).map_err(Failure::invalid)?;
    }
    mutate(cli, context, &path, body, true).await
}

async fn release_reservation(
    cli: &Cli,
    context: &ContextData,
    args: &ReservationReleaseArgs,
) -> std::result::Result<Value, Failure> {
    validate_segment("reservation", &args.reservation).map_err(Failure::invalid)?;
    if args.reason.trim().is_empty() {
        return Err(Failure::invalid("--reason must not be empty"));
    }
    let path = format!(
        "/api/v1/projects/{}/reservations/{}/release",
        context.binding.project_id, args.reservation
    );
    mutate(
        cli,
        context,
        &path,
        json!({"generation": args.generation, "reason": args.reason}),
        true,
    )
    .await
}

async fn submissions_command(
    cli: &Cli,
    context: &ContextData,
    command: &SubmissionsCommand,
) -> std::result::Result<Value, Failure> {
    match command {
        SubmissionsCommand::Code(args) => {
            ensure_compatible(context).await?;
            submit_code(cli, context, args).await
        }
        SubmissionsCommand::General(args) => {
            validate_segment("attempt", &args.attempt).map_err(Failure::invalid)?;
            let mut body = submission_evidence(&args.input).map_err(Failure::invalid)?;
            insert_fields(
                &mut body,
                [
                    ("generation", json!(args.generation)),
                    ("task_revision", json!(args.task_revision)),
                    (
                        "project_policy_revision",
                        json!(args.project_policy_revision),
                    ),
                    ("workflow_policy_revision", json!(0)),
                    ("kind", json!("general")),
                ],
            )
            .map_err(Failure::invalid)?;
            let path =
                attempt_path(context, &args.attempt, "submissions").map_err(Failure::invalid)?;
            mutate(cli, context, &path, body, true).await
        }
    }
}

async fn submit_code(
    cli: &Cli,
    context: &ContextData,
    args: &CodeSubmissionArgs,
) -> std::result::Result<Value, Failure> {
    validate_segment("attempt", &args.attempt).map_err(Failure::invalid)?;
    let (_session_lock, session_path, mut session) = load_required_state(cli, context)?;
    let detail_path = format!(
        "/api/v1/projects/{}/attempts/{}",
        context.binding.project_id, args.attempt
    );
    let attempt = finish(
        context
            .client
            .get(&detail_path, Some(&session.session))
            .await,
    )?;
    require_current_work_attempt(&attempt, args.generation)?;
    let prepared =
        worktree::load_for_attempt(&context.origin, &context.binding.project_id, &args.attempt)
            .map_err(Failure::invalid)?;
    if prepared.generation != args.generation {
        return Err(Failure::local(
            5,
            "stale_generation",
            "the prepared worktree belongs to a different attempt generation",
            false,
        ));
    }
    let checkout = std::fs::canonicalize(&args.checkout).map_err(Failure::invalid)?;
    if checkout != prepared.destination {
        return Err(Failure::invalid(
            "--checkout does not match the saved worktree for this attempt",
        ));
    }
    let registered = registered_checkout(&attempt)?.ok_or_else(|| {
        Failure::local(
            5,
            "checkout_not_registered",
            "register the prepared worktree before submitting code",
            false,
        )
    })?;
    if registered.get("path").and_then(Value::as_str) != prepared.destination.to_str() {
        return Err(Failure::local(
            5,
            "checkout_mismatch",
            "the attempt's registered checkout does not match the prepared local worktree",
            false,
        ));
    }
    if session.pending.is_some() {
        return Err(Failure::local(
            5,
            "pending_mutation",
            "an earlier mutation is unresolved; run `agent-coordinator retry` before pushing a candidate ref",
            false,
        ));
    }
    let (candidate_revision, candidate_tree) =
        worktree::current_snapshot(&prepared).map_err(Failure::invalid)?;
    let project = bound_project(context, Some(&session.session)).await?;
    let repository = project
        .get("repository_url")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("project response omitted repository_url"))?;
    if repository != prepared.repository_url {
        return Err(Failure::local(
            5,
            "repository_binding_changed",
            "the prepared worktree no longer matches the configured repository",
            false,
        ));
    }
    let workflow_path = format!(
        "/api/v1/projects/{}/workflow-policy",
        context.binding.project_id
    );
    let workflow_policy = finish(
        context
            .client
            .get(&workflow_path, Some(&session.session))
            .await,
    )?;
    let policy_data = workflow_policy.get("data").unwrap_or(&workflow_policy);
    if policy_data.get("revision").and_then(Value::as_u64) != Some(args.workflow_policy_revision) {
        return Err(Failure::local(
            5,
            "workflow_policy_changed",
            "the required-check policy changed; refresh it before pushing or submitting the candidate",
            false,
        ));
    }
    let candidate_remote = policy_data
        .get("canonical_repository_key")
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .ok_or_else(|| {
            Failure::temporary("workflow policy omitted canonical repository identity")
        })?;
    let default_ref = format!("refs/agent-coordinator/candidates/{}", args.attempt);
    let checkpoint = candidate_checkpoint::checkpoint(
        &candidate_checkpoint::CheckpointRequest {
            checkout: &prepared.destination,
            repository,
            base_revision: &prepared.base_revision,
            explicit_ref: args.candidate_ref.as_deref(),
            default_ref: &default_ref,
            credential_digest: &context.credential_digest,
        },
        candidate_checkpoint::helper_socket_from_env()?.as_deref(),
    )?;
    let candidate_ref = checkpoint.reference.clone();
    if checkpoint.revision != candidate_revision || checkpoint.tree != candidate_tree {
        return Err(Failure::local(
            5,
            "candidate_changed",
            "the verified remote checkpoint does not match the clean submitted worktree",
            false,
        ));
    }
    let mut body = submission_evidence(&args.input).map_err(Failure::invalid)?;
    insert_fields(
        &mut body,
        [
            ("generation", json!(args.generation)),
            ("task_revision", json!(args.task_revision)),
            (
                "project_policy_revision",
                json!(args.project_policy_revision),
            ),
            (
                "workflow_policy_revision",
                json!(args.workflow_policy_revision),
            ),
            ("kind", json!("code")),
            ("repository", json!(repository)),
            ("base_revision", json!(prepared.base_revision)),
            ("candidate_revision", json!(candidate_revision)),
            ("candidate_tree", json!(candidate_tree)),
            ("candidate_remote", json!(candidate_remote)),
            ("candidate_ref", json!(candidate_ref)),
        ],
    )
    .map_err(Failure::invalid)?;
    let path = attempt_path(context, &args.attempt, "submissions").map_err(Failure::invalid)?;
    let response = persist_and_send(
        context,
        &session_path,
        &mut session,
        HttpMethod::Post,
        &path,
        body,
        true,
    )
    .await?;
    require_success(response)
}

fn submission_evidence(path: &Path) -> Result<Value> {
    let body = read_json(path)?;
    reject_fields(
        &body,
        &[
            "generation",
            "task_revision",
            "project_policy_revision",
            "workflow_policy_revision",
            "kind",
            "repository",
            "base_revision",
            "candidate_revision",
            "candidate_tree",
            "candidate_remote",
            "candidate_ref",
        ],
    )?;
    Ok(body)
}

async fn reviews_command(
    cli: &Cli,
    context: &ContextData,
    command: &ReviewsCommand,
) -> std::result::Result<Value, Failure> {
    match command {
        ReviewsCommand::List(args) => workflow_list(cli, context, args, "review").await,
        ReviewsCommand::Status(args) => activity_status(cli, context, &args.activity).await,
        ReviewsCommand::Claim(args) => activity_claim(cli, context, args).await,
        ReviewsCommand::Renew(args) => activity_renew(cli, context, args, "review").await,
        ReviewsCommand::Release(args) => activity_release(cli, context, args, "review").await,
        ReviewsCommand::Decide(args) => {
            let mut body = read_json(&args.input).map_err(Failure::invalid)?;
            reject_fields(&body, &["generation", "submission_id"]).map_err(Failure::invalid)?;
            let activity =
                resolve_id(cli, context, IdKind::Activity, &args.authority.activity).await?;
            let submission = resolve_id(cli, context, IdKind::Submission, &args.submission).await?;
            insert_fields(
                &mut body,
                [
                    ("generation", json!(args.authority.generation)),
                    ("submission_id", json!(submission)),
                ],
            )
            .map_err(Failure::invalid)?;
            activity_mutation(cli, context, &activity, "review", body).await
        }
    }
}

async fn integrations_command(
    cli: &Cli,
    context: &ContextData,
    command: &IntegrationsCommand,
) -> std::result::Result<Value, Failure> {
    match command {
        IntegrationsCommand::List(args) => workflow_list(cli, context, args, "integration").await,
        IntegrationsCommand::Status(args) => activity_status(cli, context, &args.activity).await,
        IntegrationsCommand::Claim(args) => activity_claim(cli, context, args).await,
        IntegrationsCommand::Renew(args) => activity_renew(cli, context, args, "integration").await,
        IntegrationsCommand::Release(args) => {
            activity_release(cli, context, args, "integration").await
        }
        IntegrationsCommand::Prepare(args) => prepare_integration(cli, context, args).await,
        IntegrationsCommand::Publish(args) => publish_integration(cli, context, args).await,
        IntegrationsCommand::Reconcile(args) => reconcile_integration(cli, context, args).await,
        IntegrationsCommand::ReconcileAgent(args) => {
            reconcile_agent_integration(cli, context, args).await
        }
        IntegrationsCommand::Finish(args) => finish_integration(cli, context, args).await,
    }
}

async fn prepare_integration(
    cli: &Cli,
    context: &ContextData,
    args: &IntegrationPrepareArgs,
) -> std::result::Result<Value, Failure> {
    validate_segment("activity", &args.authority.activity).map_err(Failure::invalid)?;
    validate_segment("attempt", &args.authority.attempt).map_err(Failure::invalid)?;
    validate_segment("submission", &args.submission).map_err(Failure::invalid)?;
    let (_session_lock, session_path, mut session) = load_required_state(cli, context)?;
    let publication_intent_path =
        activity_operation_path(context, &args.authority.activity, "publication-intent")?;
    if let Some(pending) = &session.pending
        && (pending.method != HttpMethod::Post
            || pending.path != publication_intent_path
            || !pending.include_session_id)
    {
        return Err(Failure::invalid(format!(
            "an earlier mutation is unresolved ({}); run `agent-coordinator retry` before changing local Git state",
            pending.path
        )));
    }
    let activity_body =
        remote_integration_context(context, &session.session, &args.authority.activity).await?;
    let submission =
        require_integration_activity(&activity_body, &args.authority, Some(&args.submission))?;
    if submission.get("candidate_revision").and_then(Value::as_str) != Some(&args.candidate) {
        return Err(Failure::local(
            5,
            "candidate_mismatch",
            "--candidate does not match the immutable submission",
            false,
        ));
    }
    let candidate_base = submission
        .get("base_revision")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("submission omitted base_revision"))?;
    require_fresh_attempt(context, &session.session, &args.authority).await?;
    let project = bound_project(context, Some(&session.session)).await?;
    let repository = project
        .get("repository_url")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("project response omitted repository_url"))?;
    let target_branch = project
        .get("target_branch")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("project response omitted target_branch"))?;
    if submission.get("repository").and_then(Value::as_str) != Some(repository)
        || submission.get("target_branch").and_then(Value::as_str) != Some(target_branch)
    {
        return Err(Failure::local(
            5,
            "submission_repository_mismatch",
            "the immutable submission does not match the configured repository target",
            false,
        ));
    }
    let prepared_worktree = worktree::load_for_attempt(
        &context.origin,
        &context.binding.project_id,
        &args.authority.attempt,
    )
    .map_err(Failure::invalid)?;
    if prepared_worktree.generation != args.authority.generation {
        return Err(Failure::local(
            5,
            "stale_generation",
            "the prepared worktree belongs to another attempt generation",
            false,
        ));
    }
    let checkout = std::fs::canonicalize(&args.checkout).map_err(Failure::invalid)?;
    if checkout != prepared_worktree.destination {
        return Err(Failure::invalid(
            "--checkout does not match the saved worktree for this integration attempt",
        ));
    }
    if submission.get("kind").and_then(Value::as_str) == Some("code") {
        let candidate_ref = submission
            .get("candidate_ref")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                Failure::local(
                    5,
                    "candidate_checkpoint_missing",
                    "this legacy code submission has no durable candidate ref; revise it with --reason-code candidate_missing (or ask an operator to reopen it) for a checkpointed submission",
                    false,
                )
            })?;
        let candidate_tree = submission
            .get("candidate_tree")
            .and_then(Value::as_str)
            .ok_or_else(|| Failure::temporary("submission omitted candidate tree"))?;
        coordinator_local::git_workflow::fetch_candidate_checkpoint(
            &checkout,
            repository,
            candidate_ref,
            &args.candidate,
            candidate_tree,
        )
        .map_err(Failure::invalid)?;
    }
    let state_file =
        integration_state_file(context, &args.authority.activity, &args.authority.attempt)
            .map_err(Failure::invalid)?;
    coordinator_local::git_workflow::prepare_integration(
        coordinator_local::git_workflow::PrepareIntegration {
            state_file: &state_file,
            checkout: &checkout,
            configured_remote: repository,
            target_branch,
            expected_target: &args.expected_target,
            candidate_base,
            candidate: &args.candidate,
        },
    )
    .map_err(Failure::invalid)?;
    let prepared =
        coordinator_local::git_workflow::materialize_prepared_result(&state_file, repository)
            .map_err(Failure::invalid)?;
    if submission.get("candidate_tree").and_then(Value::as_str)
        != Some(prepared.candidate_tree.as_str())
    {
        return Err(Failure::local(
            5,
            "candidate_tree_mismatch",
            "the local candidate tree does not match the immutable submission",
            false,
        ));
    }
    let result = prepared
        .result
        .as_deref()
        .ok_or_else(|| Failure::temporary("local integration preparation omitted result"))?;
    let result_tree = prepared
        .result_tree
        .as_deref()
        .ok_or_else(|| Failure::temporary("local integration preparation omitted result tree"))?;
    let body = json!({
        "generation": args.authority.generation,
        "submission_id": args.submission,
        "observed_target_revision": prepared.expected_target,
        "observed_target_tree": prepared.expected_target_tree,
        "result_revision": result,
        "result_tree": result_tree
    });
    if let Some(existing) = activity_record(&activity_body)
        .get("intent")
        .filter(|value| !value.is_null())
    {
        require_matching_fields(
            existing,
            &body,
            &[
                "observed_target_revision",
                "observed_target_tree",
                "result_revision",
                "result_tree",
            ],
        )
        .map_err(Failure::invalid)?;
        if let Some(pending) = &session.pending {
            if pending.body != body {
                return Err(Failure::invalid(
                    "saved publication-intent request does not match the local integration intent",
                ));
            }
            session.pending = None;
            state::save(&session_path, &session).map_err(Failure::invalid)?;
        }
        return Ok(json!({
            "data": {
                "integration": prepared,
                "publication_intent": existing,
                "reconciled": true
            }
        }));
    }
    let response = persist_and_send(
        context,
        &session_path,
        &mut session,
        HttpMethod::Post,
        &publication_intent_path,
        body,
        true,
    )
    .await?;
    let remote = require_success(response)?;
    Ok(json!({"data":{"integration":prepared,"publication_intent":data(&remote)}}))
}

async fn publish_integration(
    cli: &Cli,
    context: &ContextData,
    args: &IntegrationOperationArgs,
) -> std::result::Result<Value, Failure> {
    let (_session_lock, _, session) = load_required_state(cli, context)?;
    if let Some(pending) = &session.pending {
        return Err(Failure::invalid(format!(
            "an earlier mutation is unresolved ({}); run `agent-coordinator retry` before publishing",
            pending.path
        )));
    }
    let project = bound_project(context, Some(&session.session)).await?;
    let repository = project
        .get("repository_url")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("project response omitted repository_url"))?
        .to_owned();
    let state_file =
        integration_state_file(context, &args.activity, &args.attempt).map_err(Failure::invalid)?;
    let activity = args.activity.clone();
    let authority = ActivityAttemptArgs {
        activity: args.activity.clone(),
        attempt: args.attempt.clone(),
        generation: args.generation,
    };
    let session_auth = &session.session;
    let outcome = coordinator_local::git_workflow::publish_prepared(
        &state_file,
        &repository,
        |publication| async move {
            validate_publication_authority(
                context,
                session_auth,
                &activity,
                &authority,
                &publication,
            )
            .await
        },
    )
    .await
    .map_err(Failure::temporary)?;
    Ok(json!({"data":{"publication":outcome}}))
}

async fn reconcile_integration(
    cli: &Cli,
    context: &ContextData,
    args: &IntegrationOperationArgs,
) -> std::result::Result<Value, Failure> {
    let (_, _, session) = load_required_state(cli, context)?;
    let project = bound_project(context, Some(&session.session)).await?;
    let repository = project
        .get("repository_url")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("project response omitted repository_url"))?;
    let state_file =
        integration_state_file(context, &args.activity, &args.attempt).map_err(Failure::invalid)?;
    let outcome = coordinator_local::git_workflow::reconcile_publication(&state_file, repository)
        .map_err(Failure::temporary)?;
    Ok(json!({"data":{"publication":outcome}}))
}

async fn reconcile_agent_integration(
    cli: &Cli,
    context: &ContextData,
    args: &IntegrationAgentReconcileArgs,
) -> std::result::Result<Value, Failure> {
    let (_session_lock, session_path, mut session) = load_required_state(cli, context)?;
    if session.pending.is_some() {
        return Err(Failure::invalid(
            "an earlier mutation is unresolved; run `agent-coordinator retry` before reconciliation",
        ));
    }
    if !args.publisher_stopped || args.evidence.trim().is_empty() {
        return Err(Failure::invalid(
            "agent reconciliation requires --publisher-stopped and concrete --evidence",
        ));
    }
    let detail = remote_integration_context(context, &session.session, &args.activity).await?;
    let activity = activity_record(&detail);
    let submission = detail
        .pointer("/data/submission")
        .ok_or_else(|| Failure::temporary("workflow response omitted submission"))?;
    let intent = coordinator_local::git_workflow::load_integration_intent(
        &integration_state_file(context, &args.activity, &args.attempt)
            .map_err(Failure::invalid)?,
    )
    .map_err(Failure::invalid)?;
    let remote = submission
        .get("repository")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("submission omitted repository"))?;
    if submission.get("id").and_then(Value::as_str)
        != activity.get("submission_id").and_then(Value::as_str)
        || activity
            .pointer("/intent/result_revision")
            .and_then(Value::as_str)
            != intent.result.as_deref()
        || activity
            .pointer("/intent/result_tree")
            .and_then(Value::as_str)
            != intent.result_tree.as_deref()
        || activity
            .pointer("/intent/observed_target_revision")
            .and_then(Value::as_str)
            != Some(intent.expected_target.as_str())
        || activity
            .pointer("/intent/observed_target_tree")
            .and_then(Value::as_str)
            != Some(intent.expected_target_tree.as_str())
    {
        return Err(Failure::local(
            5,
            "publication_intent_mismatch",
            "local journal does not match the current immutable service intent",
            false,
        ));
    }
    let project = bound_project(context, Some(&session.session)).await?;
    let target_branch = project
        .get("target_branch")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("project omitted target_branch"))?;
    if intent.target_branch != target_branch {
        return Err(Failure::local(
            5,
            "publication_target_mismatch",
            "local journal target differs from the current project target",
            false,
        ));
    }
    let publication =
        coordinator_local::git_workflow::reconcile_publication(&intent.state_file, remote)
            .map_err(Failure::temporary)?;
    let (disposition, revision, tree) = match publication {
        coordinator_local::git_workflow::PublicationOutcome::Published { revision } => (
            "published",
            revision,
            intent
                .result_tree
                .clone()
                .ok_or_else(|| Failure::temporary("local journal omitted result tree"))?,
        ),
        coordinator_local::git_workflow::PublicationOutcome::NotPublished {
            observed: Some(revision),
            ..
        } => (
            "not_published",
            revision,
            intent.expected_target_tree.clone(),
        ),
        coordinator_local::git_workflow::PublicationOutcome::TargetMoved { .. } => {
            return Err(Failure::local(
                5,
                "publication_target_moved",
                "the target moved; retain the hold and use human reconciliation",
                false,
            ));
        }
        coordinator_local::git_workflow::PublicationOutcome::Uncertain { .. }
        | coordinator_local::git_workflow::PublicationOutcome::NotPublished {
            observed: None,
            ..
        } => {
            return Err(Failure::local(
                5,
                "publication_uncertain",
                "the exact outcome is not established; retain the hold and use human reconciliation",
                false,
            ));
        }
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| Failure::temporary("local clock is before Unix epoch"))?
        .as_millis();
    let observed_at =
        i64::try_from(now).map_err(|_| Failure::temporary("local clock value is out of range"))?;
    let body = json!({
        "attempt_id": args.attempt, "generation": args.generation,
        "submission_id": submission["id"], "disposition": disposition,
        "canonical_repository_key": submission["canonical_repository_key"], "target_branch": target_branch,
        "observed_target_revision": revision, "observed_target_tree": tree, "observed_at": observed_at,
        "local_journal_verified": true, "publisher_stopped": true, "evidence": args.evidence
    });
    let path =
        activity_operation_path(context, &args.activity, "agent-publication-reconciliation")?;
    let response = persist_and_send(
        context,
        &session_path,
        &mut session,
        HttpMethod::Post,
        &path,
        body,
        true,
    )
    .await?;
    Ok(data(&require_success(response)?))
}

async fn finish_integration(
    cli: &Cli,
    context: &ContextData,
    args: &IntegrationFinishArgs,
) -> std::result::Result<Value, Failure> {
    validate_segment("activity", &args.authority.activity).map_err(Failure::invalid)?;
    validate_segment("attempt", &args.authority.attempt).map_err(Failure::invalid)?;
    let supplied = read_json(&args.input).map_err(Failure::invalid)?;
    allow_fields(&supplied, &["submission_id", "check_job_ids", "summary"])
        .map_err(Failure::invalid)?;
    let expected_submission_id = supplied
        .get("submission_id")
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| anyhow!("submission_id must be one string"))
        })
        .transpose()
        .map_err(Failure::invalid)?;
    if let Some(submission_id) = expected_submission_id {
        validate_segment("submission_id", submission_id).map_err(Failure::invalid)?;
    }
    let check_job_ids = supplied
        .get("check_job_ids")
        .and_then(Value::as_array)
        .filter(|items| !items.is_empty())
        .ok_or_else(|| Failure::invalid("finish input requires a non-empty check_job_ids array"))?
        .clone();
    if check_job_ids.iter().any(|id| {
        id.as_str()
            .is_none_or(|id| validate_segment("check job", id).is_err())
    }) {
        return Err(Failure::invalid(
            "every check_job_ids entry must be one job ID",
        ));
    }
    let summary = supplied
        .get("summary")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| Failure::invalid("finish input requires a non-empty summary"))?
        .to_owned();
    let (_session_lock, session_path, mut session) = load_required_state(cli, context)?;
    let activity_authority = ActivityAttemptArgs {
        activity: args.authority.activity.clone(),
        attempt: args.authority.attempt.clone(),
        generation: args.authority.generation,
    };
    let activity_body =
        remote_integration_context(context, &session.session, &args.authority.activity).await?;
    let submission = require_integration_activity(&activity_body, &activity_authority, None)?;
    let submission_id = submission
        .get("id")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("workflow response omitted submission.id"))?
        .to_owned();
    validate_segment("submission_id", &submission_id).map_err(Failure::invalid)?;
    if expected_submission_id.is_some_and(|expected| expected != submission_id) {
        return Err(Failure::local(
            5,
            "submission_mismatch",
            "submission_id does not match the integration activity's immutable submission",
            false,
        ));
    }
    let project = bound_project(context, Some(&session.session)).await?;
    let repository = project
        .get("repository_url")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("project response omitted repository_url"))?;
    let state_file =
        integration_state_file(context, &args.authority.activity, &args.authority.attempt)
            .map_err(Failure::invalid)?;
    let publication =
        coordinator_local::git_workflow::reconcile_publication(&state_file, repository)
            .map_err(Failure::temporary)?;
    let coordinator_local::git_workflow::PublicationOutcome::Published { revision } = publication
    else {
        return Err(Failure::local(
            5,
            "publication_not_confirmed",
            "the configured remote does not confirm the exact prepared result",
            false,
        ));
    };
    let intent = coordinator_local::git_workflow::load_integration_intent(&state_file)
        .map_err(Failure::invalid)?;
    let result_tree = intent
        .result_tree
        .as_deref()
        .ok_or_else(|| Failure::temporary("integration intent omitted result_tree"))?;
    let result_body = json!({
        "generation": args.authority.generation,
        "submission_id": submission_id,
        "publication_state": "published",
        "observed_target_revision": intent.expected_target,
        "result_revision": revision,
        "result_tree": result_tree,
        "check_job_ids": check_job_ids,
        "summary": summary
    });
    let existing_result = activity_record(&activity_body)
        .get("result")
        .filter(|value| !value.is_null());
    if let Some(existing) = existing_result {
        require_matching_fields(
            existing,
            &result_body,
            &[
                "publication_state",
                "observed_target_revision",
                "result_revision",
                "result_tree",
                "check_job_ids",
                "summary",
            ],
        )
        .map_err(Failure::invalid)?;
        if let Some(pending) = &session.pending {
            let result_path =
                activity_operation_path(context, &args.authority.activity, "integration-result")?;
            if pending.path == result_path {
                if pending.method != HttpMethod::Post
                    || pending.body != result_body
                    || !pending.include_session_id
                {
                    return Err(Failure::invalid(
                        "saved integration-result request does not match the local result and selected checks",
                    ));
                }
                session.pending = None;
                state::save(&session_path, &session).map_err(Failure::invalid)?;
            }
        }
    } else {
        let response = persist_and_send(
            context,
            &session_path,
            &mut session,
            HttpMethod::Post,
            &activity_operation_path(context, &args.authority.activity, "integration-result")?,
            result_body,
            true,
        )
        .await?;
        require_success(response)?;
    }
    let observation = coordinator_local::git_workflow::observe_remote_target(
        &intent.checkout,
        repository,
        &intent.target_branch,
    )
    .map_err(Failure::temporary)?;
    if observation.revision.as_deref() != Some(&revision) {
        return Err(Failure::local(
            5,
            "published_target_changed",
            "the remote target moved before finalization",
            false,
        ));
    }
    let finalize_body = json!({
        "generation": args.authority.generation,
        "submission_id": submission_id,
        "observed_target_revision": revision,
        "observed_target_tree": result_tree
    });
    let response = persist_and_send(
        context,
        &session_path,
        &mut session,
        HttpMethod::Post,
        &activity_operation_path(context, &args.authority.activity, "finalize")?,
        finalize_body,
        true,
    )
    .await?;
    require_success(response)
}

async fn workflow_list(
    cli: &Cli,
    context: &ContextData,
    args: &WorkflowListArgs,
    activity_kind: &str,
) -> std::result::Result<Value, Failure> {
    let task = resolve_id(cli, context, IdKind::Task, &args.task).await?;
    validate_segment("task", &task).map_err(Failure::invalid)?;
    let (_, _, session) = load_required_state(cli, context)?;
    let path = format!(
        "/api/v1/projects/{}/tasks/{task}/workflow",
        context.binding.project_id
    );
    let mut body = finish(context.client.get(&path, Some(&session.session)).await)?;
    if let Some(activities) = body
        .pointer_mut("/data/activities")
        .and_then(Value::as_array_mut)
    {
        activities.retain(|activity| {
            let kind = activity.get("kind").and_then(Value::as_str);
            match activity_kind {
                "review" => matches!(
                    kind,
                    Some("agent_review" | "human_review" | "either_review")
                ),
                expected => kind == Some(expected),
            }
        });
    }
    Ok(body)
}

async fn activity_status(
    cli: &Cli,
    context: &ContextData,
    activity: &str,
) -> std::result::Result<Value, Failure> {
    let activity = resolve_id(cli, context, IdKind::Activity, activity).await?;
    validate_segment("activity", &activity).map_err(Failure::invalid)?;
    let (_, _, session) = load_required_state(cli, context)?;
    let path = format!(
        "/api/v1/projects/{}/workflow-activities/{activity}",
        context.binding.project_id
    );
    finish(context.client.get(&path, Some(&session.session)).await)
}

async fn activity_claim(
    cli: &Cli,
    context: &ContextData,
    args: &ActivityClaimArgs,
) -> std::result::Result<Value, Failure> {
    let activity = resolve_id(cli, context, IdKind::Activity, &args.activity).await?;
    let submission = resolve_id(cli, context, IdKind::Submission, &args.submission).await?;
    validate_segment("activity", &activity).map_err(Failure::invalid)?;
    validate_segment("submission", &submission).map_err(Failure::invalid)?;
    let (_session_lock, session_path, mut state) = load_required_state(cli, context)?;
    acknowledge_current_orientation(context, &session_path, &mut state).await?;
    let path = activity_operation_path(context, &activity, "claim")?;
    if let Some(pending) = &state.pending {
        if pending.path != path {
            return Err(Failure::local(
                5,
                "pending_mutation",
                "an earlier mutation is unresolved; run `agent-coordinator retry` before claiming workflow work",
                false,
            ));
        }
    } else {
        verify_candidate_before_claim(
            context,
            &state.session,
            &activity,
            &submission,
            args.candidate_checkout.as_deref(),
        )
        .await?;
    }
    let response = persist_and_send(
        context,
        &session_path,
        &mut state,
        HttpMethod::Post,
        &path,
        activity_claim_body(args, &submission),
        true,
    )
    .await?;
    require_success(response)
}

/// The workflow-activity claim body, carrying `review_independence` only
/// when asserted so older services keep accepting it.
fn activity_claim_body(args: &ActivityClaimArgs, submission: &str) -> Value {
    let mut body = json!({
        "expected_submission_id": submission,
        "expected_project_policy_revision": args.project_policy_revision,
        "expected_workflow_policy_revision": args.workflow_policy_revision
    });
    if let Some(independence) = &args.review_independence {
        body["review_independence"] = json!(independence);
    }
    body
}

async fn verify_candidate_before_claim(
    context: &ContextData,
    session: &SessionAuth,
    activity_id: &str,
    expected_submission_id: &str,
    candidate_checkout: Option<&Path>,
) -> std::result::Result<(), Failure> {
    let activity_path = format!(
        "/api/v1/projects/{}/workflow-activities/{activity_id}",
        context.binding.project_id
    );
    let activity_response = context
        .client
        .get(&activity_path, Some(session))
        .await
        .map_err(client_failure)?;
    let activity_body = require_success(activity_response)?;
    let activity = activity_record(&activity_body);
    if activity.get("submission_id").and_then(Value::as_str) != Some(expected_submission_id) {
        return Err(Failure::local(
            5,
            "submission_mismatch",
            "the workflow activity no longer points to the requested submission",
            false,
        ));
    }
    let subject = activity
        .get("subject_task_id")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("workflow activity omitted its subject task"))?;
    let workflow_path = format!(
        "/api/v1/projects/{}/tasks/{subject}/workflow",
        context.binding.project_id
    );
    let workflow_response = context
        .client
        .get(&workflow_path, Some(session))
        .await
        .map_err(client_failure)?;
    let workflow_body = require_success(workflow_response)?;
    let submission = workflow_body
        .pointer("/data/submission")
        .filter(|value| !value.is_null())
        .ok_or_else(|| Failure::temporary("subject workflow omitted its immutable submission"))?;
    if submission.get("id").and_then(Value::as_str) != Some(expected_submission_id) {
        return Err(Failure::local(
            5,
            "submission_superseded",
            "the subject now has a different immutable submission",
            false,
        ));
    }
    if submission.get("kind").and_then(Value::as_str) != Some("code") {
        return Ok(());
    }
    let candidate_ref = submission
        .get("candidate_ref")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            Failure::local(
                5,
                "candidate_checkpoint_missing",
                "this legacy code submission has no durable candidate ref; revise it with --reason-code candidate_missing (or have an operator reopen it) for a new checkpointed submission",
                false,
            )
        })?;
    let candidate_remote = submission
        .get("candidate_remote")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("code submission omitted candidate remote identity"))?;
    let revision = submission
        .get("candidate_revision")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("code submission omitted candidate revision"))?;
    let tree = submission
        .get("candidate_tree")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("code submission omitted candidate tree"))?;
    let project = bound_project(context, Some(session)).await?;
    let repository = project
        .get("repository_url")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("project response omitted repository URL"))?;
    let policy_path = format!(
        "/api/v1/projects/{}/workflow-policy",
        context.binding.project_id
    );
    let policy_response = context
        .client
        .get(&policy_path, Some(session))
        .await
        .map_err(client_failure)?;
    let policy_body = require_success(policy_response)?;
    let policy = policy_body.get("data").unwrap_or(&policy_body);
    if policy
        .get("canonical_repository_key")
        .and_then(Value::as_str)
        != Some(candidate_remote)
    {
        return Err(Failure::local(
            5,
            "candidate_remote_stale",
            "the candidate checkpoint identity no longer matches the pinned project policy",
            false,
        ));
    }
    let checkout = candidate_checkout.ok_or_else(|| {
        Failure::local(
            5,
            "candidate_checkout_required",
            "pass --candidate-checkout with a clean clone of the configured repository so the client can fetch the candidate before claiming",
            false,
        )
    })?;
    coordinator_local::git_workflow::fetch_candidate_checkpoint(
        checkout,
        repository,
        candidate_ref,
        revision,
        tree,
    )
    .map_err(Failure::invalid)?;
    Ok(())
}

async fn activity_renew(
    cli: &Cli,
    context: &ContextData,
    args: &ActivityAttemptArgs,
    expected_kind: &str,
) -> std::result::Result<Value, Failure> {
    require_activity_attempt(cli, context, args, expected_kind).await?;
    let path = attempt_path(context, &args.attempt, "renew").map_err(Failure::invalid)?;
    mutate(
        cli,
        context,
        &path,
        json!({"generation": args.generation}),
        true,
    )
    .await
}

async fn activity_release(
    cli: &Cli,
    context: &ContextData,
    args: &ActivityAttemptInputArgs,
    expected_kind: &str,
) -> std::result::Result<Value, Failure> {
    require_activity_attempt(cli, context, &args.authority, expected_kind).await?;
    let body =
        input_with_generation(&args.input, args.authority.generation).map_err(Failure::invalid)?;
    activity_mutation(cli, context, &args.authority.activity, "release", body).await
}

async fn require_activity_attempt(
    cli: &Cli,
    context: &ContextData,
    args: &ActivityAttemptArgs,
    expected_kind: &str,
) -> std::result::Result<Value, Failure> {
    let body = activity_status(cli, context, &args.activity).await?;
    let activity = body
        .pointer("/data/activity")
        .or_else(|| body.get("data"))
        .unwrap_or(&body);
    let kind = activity.get("kind").and_then(Value::as_str);
    let kind_matches = match expected_kind {
        "review" => matches!(
            kind,
            Some("agent_review" | "human_review" | "either_review")
        ),
        expected => kind == Some(expected),
    };
    if !kind_matches {
        return Err(Failure::local(
            5,
            "activity_kind_mismatch",
            "the workflow activity has a different kind",
            false,
        ));
    }
    let attempt = activity
        .get("current_attempt")
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            Failure::local(
                5,
                "activity_not_owned",
                "the workflow activity has no current attempt",
                false,
            )
        })?;
    if attempt.get("id").and_then(Value::as_str) != Some(&args.attempt)
        || attempt.get("generation").and_then(Value::as_u64) != Some(args.generation)
    {
        return Err(Failure::local(
            5,
            "activity_attempt_mismatch",
            "the activity's current attempt or generation does not match",
            false,
        ));
    }
    Ok(body)
}

async fn activity_mutation(
    cli: &Cli,
    context: &ContextData,
    activity: &str,
    operation: &str,
    body: Value,
) -> std::result::Result<Value, Failure> {
    validate_segment("activity", activity).map_err(Failure::invalid)?;
    let path = format!(
        "/api/v1/projects/{}/workflow-activities/{activity}/{operation}",
        context.binding.project_id
    );
    mutate(cli, context, &path, body, true).await
}

async fn remote_activity(
    context: &ContextData,
    session: &SessionAuth,
    activity: &str,
) -> std::result::Result<Value, Failure> {
    validate_segment("activity", activity).map_err(Failure::invalid)?;
    let path = format!(
        "/api/v1/projects/{}/workflow-activities/{activity}",
        context.binding.project_id
    );
    finish(context.client.get(&path, Some(session)).await)
}

async fn remote_integration_context(
    context: &ContextData,
    session: &SessionAuth,
    activity_id: &str,
) -> std::result::Result<Value, Failure> {
    let detail = remote_activity(context, session, activity_id).await?;
    let activity = activity_record(&detail);
    let subject = activity
        .get("subject_task_id")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("integration activity omitted subject_task_id"))?;
    validate_segment("subject task", subject).map_err(Failure::invalid)?;
    let workflow_path = format!(
        "/api/v1/projects/{}/tasks/{subject}/workflow",
        context.binding.project_id
    );
    let workflow = finish(context.client.get(&workflow_path, Some(session)).await)?;
    let submission = workflow
        .pointer("/data/submission")
        .filter(|value| !value.is_null())
        .ok_or_else(|| Failure::temporary("subject workflow omitted its current submission"))?;
    Ok(json!({"data":{"activity":activity,"submission":submission}}))
}

fn activity_record(body: &Value) -> &Value {
    body.pointer("/data/activity")
        .or_else(|| body.get("data"))
        .unwrap_or(body)
}

fn submission_record(body: &Value) -> Option<&Value> {
    body.pointer("/data/submission")
        .or_else(|| activity_record(body).get("submission"))
        .filter(|value| !value.is_null())
}

fn require_integration_activity<'a>(
    body: &'a Value,
    authority: &ActivityAttemptArgs,
    submission_id: Option<&str>,
) -> std::result::Result<&'a Value, Failure> {
    let activity = activity_record(body);
    if activity.get("id").and_then(Value::as_str) != Some(&authority.activity)
        || activity.get("kind").and_then(Value::as_str) != Some("integration")
    {
        return Err(Failure::local(
            5,
            "integration_activity_mismatch",
            "the service response does not describe the requested integration activity",
            false,
        ));
    }
    if activity
        .pointer("/current_authority/valid")
        .and_then(Value::as_bool)
        != Some(true)
    {
        return Err(Failure::local(
            5,
            "integration_authority_not_current",
            "the integration activity does not grant current authority",
            false,
        ));
    }
    let attempt = activity
        .get("current_attempt")
        .filter(|value| !value.is_null())
        .ok_or_else(|| {
            Failure::local(
                5,
                "integration_not_owned",
                "the integration activity has no current attempt",
                false,
            )
        })?;
    if attempt.get("id").and_then(Value::as_str) != Some(&authority.attempt)
        || attempt.get("generation").and_then(Value::as_u64) != Some(authority.generation)
    {
        return Err(Failure::local(
            5,
            "integration_attempt_mismatch",
            "the current integration attempt or generation does not match",
            false,
        ));
    }
    let submission = submission_record(body)
        .ok_or_else(|| Failure::temporary("integration activity omitted its submission"))?;
    if submission_id.is_some_and(|id| submission.get("id").and_then(Value::as_str) != Some(id)) {
        return Err(Failure::local(
            5,
            "submission_mismatch",
            "the integration activity names a different immutable submission",
            false,
        ));
    }
    Ok(submission)
}

async fn require_fresh_attempt(
    context: &ContextData,
    session: &SessionAuth,
    authority: &ActivityAttemptArgs,
) -> std::result::Result<Value, Failure> {
    validate_segment("attempt", &authority.attempt).map_err(Failure::invalid)?;
    let path = format!(
        "/api/v1/projects/{}/attempts/{}",
        context.binding.project_id, authority.attempt
    );
    let body = finish(context.client.get(&path, Some(session)).await)?;
    require_current_work_attempt(&body, authority.generation)?;
    Ok(body)
}

async fn validate_publication_authority(
    context: &ContextData,
    session: &SessionAuth,
    activity_id: &str,
    authority: &ActivityAttemptArgs,
    publication: &coordinator_local::git_workflow::PublicationAuthorizationContext,
) -> Result<coordinator_local::git_workflow::FreshPublicationAuthority> {
    let authority_check_started = Instant::now();
    let attempt_path = format!(
        "/api/v1/projects/{}/attempts/{}",
        context.binding.project_id, authority.attempt
    );
    let attempt_response = context
        .client
        .get(&attempt_path, Some(session))
        .await
        .context("read current integration attempt")?;
    if !attempt_response.is_success() {
        bail!(
            "service refused fresh integration authority (HTTP {})",
            attempt_response.status
        );
    }
    let attempt_data = attempt_response
        .body
        .get("data")
        .unwrap_or(&attempt_response.body);
    let attempt = attempt_data.get("attempt").unwrap_or(attempt_data);
    ensure_attempt_authority(attempt_data, attempt, authority.generation)?;
    let lease_remaining_ms = attempt_data
        .get("lease_remaining_ms")
        .and_then(Value::as_u64)
        .context("attempt response omitted lease_remaining_ms")?;

    let activity_path = format!(
        "/api/v1/projects/{}/workflow-activities/{activity_id}",
        context.binding.project_id
    );
    let activity_response = context
        .client
        .get(&activity_path, Some(session))
        .await
        .context("read current integration activity")?;
    if !activity_response.is_success() {
        bail!(
            "service refused fresh publication authority (HTTP {})",
            activity_response.status
        );
    }
    let body = &activity_response.body;
    let activity = activity_record(body);
    if activity.get("id").and_then(Value::as_str) != Some(activity_id)
        || activity.get("kind").and_then(Value::as_str) != Some("integration")
    {
        bail!("fresh authority named a different integration activity");
    }
    let current = activity
        .get("current_attempt")
        .context("integration activity has no current attempt")?;
    if current.get("id").and_then(Value::as_str) != Some(&authority.attempt)
        || current.get("generation").and_then(Value::as_u64) != Some(authority.generation)
    {
        bail!("fresh authority named a different integration attempt");
    }
    if activity
        .pointer("/current_authority/valid")
        .and_then(Value::as_bool)
        != Some(true)
    {
        bail!("fresh integration activity authority is not valid");
    }
    if activity.get("publication_allowed").and_then(Value::as_bool) != Some(true) {
        bail!("the service has not authorized publication for the exact required checks");
    }
    let subject = activity
        .get("subject_task_id")
        .and_then(Value::as_str)
        .context("integration activity omitted subject task")?;
    let workflow_path = format!(
        "/api/v1/projects/{}/tasks/{subject}/workflow",
        context.binding.project_id
    );
    let workflow_response = context
        .client
        .get(&workflow_path, Some(session))
        .await
        .context("read current immutable submission")?;
    if !workflow_response.is_success() {
        bail!(
            "service refused current submission evidence (HTTP {})",
            workflow_response.status
        );
    }
    let submission = workflow_response
        .body
        .pointer("/data/submission")
        .context("subject workflow omitted submission")?;
    if submission.get("candidate_revision").and_then(Value::as_str)
        != Some(publication.candidate.as_str())
    {
        bail!("fresh authority named a different candidate");
    }
    if submission.get("target_branch").and_then(Value::as_str)
        != Some(publication.target_branch.as_str())
    {
        bail!("fresh authority named a different target branch");
    }
    let intent = activity
        .get("intent")
        .filter(|value| !value.is_null())
        .context("publication intent is not registered")?;
    for (name, expected) in [
        (
            "observed_target_revision",
            publication.expected_target.as_str(),
        ),
        (
            "observed_target_tree",
            publication.expected_target_tree.as_str(),
        ),
        ("result_revision", publication.result.as_str()),
        ("result_tree", publication.result_tree.as_str()),
    ] {
        if intent.get(name).and_then(Value::as_str) != Some(expected) {
            bail!("registered publication intent does not match local {name}");
        }
    }
    let conservative_remaining =
        Duration::from_millis(lease_remaining_ms).saturating_sub(authority_check_started.elapsed());
    coordinator_local::git_workflow::FreshPublicationAuthority::valid_for(conservative_remaining)
}

fn ensure_attempt_authority(data: &Value, attempt: &Value, generation: u64) -> Result<()> {
    if attempt.get("generation").and_then(Value::as_u64) != Some(generation)
        || attempt.get("state").and_then(Value::as_str) != Some("active")
        || attempt.get("mode").and_then(Value::as_str) != Some("work")
        || data.get("authority_valid").and_then(Value::as_bool) != Some(true)
    {
        bail!("integration attempt authority is no longer current");
    }
    Ok(())
}

fn activity_operation_path(
    context: &ContextData,
    activity: &str,
    operation: &str,
) -> std::result::Result<String, Failure> {
    validate_segment("activity", activity).map_err(Failure::invalid)?;
    Ok(format!(
        "/api/v1/projects/{}/workflow-activities/{activity}/{operation}",
        context.binding.project_id
    ))
}

fn integration_state_file(context: &ContextData, activity: &str, attempt: &str) -> Result<PathBuf> {
    validate_segment("activity", activity)?;
    validate_segment("attempt", attempt)?;
    let mut digest = Sha256::new();
    digest.update(context.origin.as_bytes());
    digest.update([0]);
    digest.update(context.binding.project_id.as_bytes());
    digest.update([0]);
    digest.update(activity.as_bytes());
    digest.update([0]);
    digest.update(attempt.as_bytes());
    Ok(config::coordinator_home()?
        .join("integrations")
        .join(format!("{}.json", hex::encode(digest.finalize()))))
}

async fn prepare_worktree(
    cli: &Cli,
    context: &ContextData,
    args: &WorktreePrepareArgs,
) -> std::result::Result<Value, Failure> {
    validate_segment("attempt", &args.attempt).map_err(Failure::invalid)?;
    let (_session_lock, session_path, mut state) = load_required_state(cli, context)?;
    let attempt_path = format!(
        "/api/v1/projects/{}/attempts/{}",
        context.binding.project_id, args.attempt
    );
    let attempt_response = context
        .client
        .get(&attempt_path, Some(&state.session))
        .await
        .map_err(client_failure)?;
    let attempt_body = require_success(attempt_response)?;
    require_current_work_attempt(&attempt_body, args.generation)?;
    let project = bound_project(context, Some(&state.session)).await?;
    let repository_url = project
        .get("repository_url")
        .and_then(Value::as_str)
        .ok_or_else(|| Failure::temporary("project response omitted repository_url"))?;

    let prepared = worktree::prepare(worktree::PrepareRequest {
        service_origin: &context.origin,
        project_id: &context.binding.project_id,
        attempt_id: &args.attempt,
        generation: args.generation,
        repository_url,
        source: &args.source,
        destination: &args.path,
        branch: &args.branch,
        base: &args.base,
    })
    .map_err(Failure::invalid)?;
    let identity = prepared
        .git_dir_identity
        .as_ref()
        .and_then(|path| path.to_str())
        .ok_or_else(|| Failure::invalid("resolved Git directory is not valid UTF-8"))?;
    let local_path = prepared
        .destination
        .to_str()
        .ok_or_else(|| Failure::invalid("worktree path is not valid UTF-8"))?;
    let body = json!({
        "generation": args.generation,
        "workstation_id": state.workstation_id,
        "identity": identity,
        "path": local_path,
        "branch": prepared.branch,
        "base_revision": prepared.base_revision,
        "clean": true
    });
    let register_path = format!(
        "/api/v1/projects/{}/attempts/{}/checkout",
        context.binding.project_id, args.attempt
    );
    if let Some(existing) = registered_checkout(&attempt_body)? {
        let matches = [
            "workstation_id",
            "identity",
            "path",
            "branch",
            "base_revision",
        ]
        .iter()
        .all(|field| existing.get(field) == body.get(field));
        if !matches {
            return Err(Failure::local(
                5,
                "checkout_registered",
                "the attempt already has a different registered checkout",
                false,
            ));
        }
        if let Some(pending) = &state.pending {
            if pending.method != HttpMethod::Post
                || pending.path != register_path
                || pending.body != body
                || !pending.include_session_id
            {
                return Err(Failure::invalid(format!(
                    "an earlier mutation is unresolved ({}); run `agent-coordinator retry`",
                    pending.path
                )));
            }
            state.pending = None;
            state::save(&session_path, &state).map_err(Failure::invalid)?;
        }
        return Ok(json!({
            "data": {
                "worktree": prepared,
                "registration": existing,
                "reconciled": true
            }
        }));
    }
    let response = persist_and_send(
        context,
        &session_path,
        &mut state,
        HttpMethod::Post,
        &register_path,
        body,
        true,
    )
    .await?;
    let remote = require_success(response)?;
    Ok(json!({
        "data": {
            "worktree": prepared,
            "registration": data(&remote)
        },
        "response": remote
    }))
}

fn require_current_work_attempt(body: &Value, generation: u64) -> std::result::Result<(), Failure> {
    let data = body.get("data").unwrap_or(body);
    let attempt = data.get("attempt").unwrap_or(data);
    if attempt.get("generation").and_then(Value::as_u64) != Some(generation) {
        return Err(Failure::local(
            5,
            "stale_generation",
            "the attempt generation no longer matches",
            false,
        ));
    }
    if attempt.get("state").and_then(Value::as_str) != Some("active")
        || attempt.get("mode").and_then(Value::as_str) != Some("work")
        || data.get("authority_valid").and_then(Value::as_bool) != Some(true)
    {
        return Err(Failure::local(
            5,
            "ownership_not_current",
            "the attempt is not a current owned work attempt; no local Git state was changed",
            false,
        ));
    }
    Ok(())
}

fn registered_checkout(body: &Value) -> std::result::Result<Option<&Value>, Failure> {
    match body
        .pointer("/data/checkout")
        .or_else(|| body.get("checkout"))
    {
        None | Some(Value::Null) => Ok(None),
        Some(value @ Value::Object(_)) => Ok(Some(value)),
        Some(_) => Err(Failure::temporary(
            "attempt response contained an invalid checkout record",
        )),
    }
}

async fn bound_project(
    context: &ContextData,
    session: Option<&SessionAuth>,
) -> std::result::Result<Value, Failure> {
    let mut cursor: Option<String> = None;
    loop {
        let mut query = vec![("limit", "200".to_owned())];
        if let Some(value) = &cursor {
            query.push(("cursor", value.clone()));
        }
        let response = context
            .client
            .get_query("/api/v1/projects", &query, session)
            .await
            .map_err(client_failure)?;
        let body = require_success(response)?;
        let page = body.get("data").unwrap_or(&body);
        if let Some(project) = page
            .get("items")
            .and_then(Value::as_array)
            .and_then(|items| {
                items.iter().find(|item| {
                    item.get("id").and_then(Value::as_str) == Some(&context.binding.project_id)
                })
            })
        {
            return Ok(project.clone());
        }
        cursor = page
            .get("next_cursor")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if cursor.is_none() {
            return Err(Failure::local(
                5,
                "project_binding_missing",
                "the repository's bound project is not available from this service",
                false,
            ));
        }
    }
}

async fn jobs_command(
    cli: &Cli,
    context: &ContextData,
    command: &JobsCommand,
) -> std::result::Result<Value, Failure> {
    match command {
        JobsCommand::List(args) => {
            let path = format!("/api/v1/projects/{}/jobs", context.binding.project_id);
            let optional = optional_state(cli, context)?;
            let session = optional.as_ref().map(|(_, _, state)| &state.session);
            finish(
                context
                    .client
                    .get_query(&path, &list_query(args), session)
                    .await,
            )
        }
        JobsCommand::Status(args) => remote_job(context, cli, &args.job).await,
        JobsCommand::Run(args) => run_job(cli, context, args).await,
        JobsCommand::Reconnect(args) => {
            validate_segment("job", &args.job).map_err(Failure::invalid)?;
            let intent = job_state::load_by_job(&args.job).map_err(Failure::invalid)?;
            validate_local_job_binding(context, &intent)?;
            let summary =
                coordinator_local::inspect_job(&intent.state_file).map_err(Failure::invalid)?;
            let executable = env::current_exe().map_err(Failure::invalid)?;
            coordinator_local::start_guardian(
                &executable,
                &intent.state_file,
                coordinator_local::GuardianMode::Observe,
            )
            .map_err(Failure::temporary)?;
            Ok(json!({
                "data": {
                    "job": summary,
                    "guardian_started": true,
                    "mode": "observe"
                }
            }))
        }
        JobsCommand::Inspect(args) => {
            validate_segment("job", &args.job).map_err(Failure::invalid)?;
            let intent = job_state::load_by_job(&args.job).map_err(Failure::invalid)?;
            validate_local_job_binding(context, &intent)?;
            let summary =
                coordinator_local::inspect_job(&intent.state_file).map_err(Failure::invalid)?;
            serde_json::to_value(json!({"data":{"job":summary}})).map_err(Failure::invalid)
        }
    }
}

fn validate_local_job_binding(
    context: &ContextData,
    intent: &job_state::RunIntent,
) -> std::result::Result<(), Failure> {
    if intent.service_origin != context.origin || intent.project_id != context.binding.project_id {
        return Err(Failure::invalid(
            "local job state does not belong to the repository's bound project and service",
        ));
    }
    Ok(())
}

async fn remote_job(
    context: &ContextData,
    cli: &Cli,
    job_id: &str,
) -> std::result::Result<Value, Failure> {
    validate_segment("job", job_id).map_err(Failure::invalid)?;
    let path = format!(
        "/api/v1/projects/{}/jobs/{job_id}",
        context.binding.project_id
    );
    let optional = optional_state(cli, context)?;
    let session = optional.as_ref().map(|(_, _, state)| &state.session);
    finish(context.client.get(&path, session).await)
}

async fn run_job(
    cli: &Cli,
    context: &ContextData,
    args: &JobRunArgs,
) -> std::result::Result<Value, Failure> {
    validate_segment("attempt", &args.attempt).map_err(Failure::invalid)?;
    validate_segment("reservation", &args.reservation).map_err(Failure::invalid)?;
    if (args.renew_for_seconds > 0) != args.watch_pid.is_some() {
        return Err(Failure::invalid(
            "--renew-for-seconds and --watch-pid must be supplied together",
        ));
    }
    let (_session_lock, session_path, mut session) = load_required_state(cli, context)?;
    if let Some(pending) = &session.pending {
        return Err(Failure::invalid(format!(
            "an earlier mutation is unresolved ({}); run `agent-coordinator retry` before starting or resuming a job",
            pending.path
        )));
    }
    let attempt_path = format!(
        "/api/v1/projects/{}/attempts/{}",
        context.binding.project_id, args.attempt
    );
    let attempt_response = context
        .client
        .get(&attempt_path, Some(&session.session))
        .await
        .map_err(client_failure)?;
    let attempt_body = require_success(attempt_response)?;
    require_current_work_attempt(&attempt_body, args.generation)?;

    let prepared =
        worktree::load_for_attempt(&context.origin, &context.binding.project_id, &args.attempt)
            .map_err(Failure::invalid)?;
    let requested_checkout = std::fs::canonicalize(&args.checkout).map_err(Failure::invalid)?;
    if requested_checkout != prepared.destination {
        return Err(Failure::invalid(
            "--checkout does not match the saved worktree for this attempt",
        ));
    }
    if prepared.generation != args.generation {
        return Err(Failure::local(
            5,
            "stale_generation",
            "the prepared worktree belongs to a different attempt generation",
            false,
        ));
    }
    let checkout = registered_checkout(&attempt_body)?.ok_or_else(|| {
        Failure::local(
            5,
            "checkout_not_registered",
            "register the prepared worktree before starting a job",
            false,
        )
    })?;
    if checkout.get("path").and_then(Value::as_str) != prepared.destination.to_str() {
        return Err(Failure::local(
            5,
            "checkout_mismatch",
            "the attempt's registered checkout does not match the prepared local worktree",
            false,
        ));
    }
    let (source_revision, source_tree) = if let Some(activity) = &args.activity {
        validate_segment("activity", activity).map_err(Failure::invalid)?;
        let project = bound_project(context, Some(&session.session)).await?;
        let repository = project
            .get("repository_url")
            .and_then(Value::as_str)
            .ok_or_else(|| Failure::temporary("project response omitted repository_url"))?;
        let state_file =
            integration_state_file(context, activity, &args.attempt).map_err(Failure::invalid)?;
        let integration = coordinator_local::git_workflow::load_integration_intent(&state_file)
            .map_err(Failure::invalid)?;
        if integration.phase == coordinator_local::git_workflow::IntegrationPhase::PushIntent {
            return Err(Failure::local(
                5,
                "publication_uncertain",
                "reconcile the durable push intent before starting another required check",
                false,
            ));
        }
        if integration.checkout != prepared.destination {
            return Err(Failure::local(
                5,
                "integration_checkout_mismatch",
                "the integration intent belongs to a different checkout",
                false,
            ));
        }
        let snapshot = coordinator_local::git_workflow::capture_clean_snapshot(
            &prepared.destination,
            repository,
        )
        .map_err(Failure::invalid)?;
        if snapshot.git_dir != integration.git_dir
            || snapshot.common_git_dir != integration.common_git_dir
            || snapshot.remote != integration.remote
        {
            return Err(Failure::local(
                5,
                "integration_checkout_identity_changed",
                "the integration checkout or configured repository identity changed",
                false,
            ));
        }
        let result = integration
            .result
            .as_deref()
            .ok_or_else(|| Failure::invalid("integration result is not prepared"))?;
        let result_tree = integration
            .result_tree
            .as_deref()
            .ok_or_else(|| Failure::invalid("integration result tree is not prepared"))?;
        if snapshot.revision != result || snapshot.tree != result_tree {
            return Err(Failure::local(
                5,
                "integration_result_not_materialized",
                "the clean checkout is not at the exact prepared integration result",
                false,
            ));
        }
        let authority = ActivityAttemptArgs {
            activity: activity.clone(),
            attempt: args.attempt.clone(),
            generation: args.generation,
        };
        let detail = remote_integration_context(context, &session.session, activity).await?;
        require_integration_activity(&detail, &authority, None)?;
        (snapshot.revision, snapshot.tree)
    } else {
        worktree::current_snapshot(&prepared).map_err(Failure::invalid)?
    };
    let input = job_state::read_program(&args.input).map_err(Failure::invalid)?;
    if args.activity.is_some() != input.check_identity.is_some() {
        return Err(Failure::invalid(
            "--activity and the complete check identity/version/environment tuple must be supplied together",
        ));
    }
    let harness = match args.watch_pid {
        Some(pid) => Some(
            coordinator_local::capture_process_identity(pid)
                .map_err(Failure::invalid)?
                .ok_or_else(|| {
                    Failure::invalid("--watch-pid is not the exact identity of a running process")
                })?,
        ),
        None => None,
    };
    let mut intent = job_state::load_or_create(job_state::NewRunIntent {
        service_origin: &context.origin,
        project_id: &context.binding.project_id,
        session_id: &session.session.id,
        attempt_id: &args.attempt,
        generation: args.generation,
        reservation_id: &args.reservation,
        checkout: &prepared.destination,
        source_revision: &source_revision,
        source_tree: &source_tree,
        input: input.clone(),
        renew_for_seconds: args.renew_for_seconds,
        watch_pid: args.watch_pid,
        job_id: Uuid::new_v4().to_string(),
        producer_id: Uuid::new_v4().to_string(),
        runner_instance_id: Uuid::new_v4().to_string(),
        reporter_id: Uuid::new_v4().to_string(),
        reporter_proof: random_secret().map_err(Failure::invalid)?,
    })
    .map_err(Failure::invalid)?
    .0;

    let summary = if intent.initialized {
        if !intent.state_file.is_file() {
            return Err(Failure::local(
                5,
                "local_job_state_missing",
                "the durable job journal is missing; the producer may already have run, so it will not be launched again",
                false,
            ));
        }
        coordinator_local::inspect_job(&intent.state_file).map_err(Failure::invalid)?
    } else {
        let initialized =
            coordinator_local::initialize_launch_state(coordinator_local::InitializeJob {
                state_file: intent.state_file.clone(),
                identities: coordinator_local::JobIdentities {
                    job_id: intent.job_id.clone(),
                    producer_id: intent.producer_id.clone(),
                    runner_instance_id: intent.runner_instance_id.clone(),
                    reporter_id: intent.reporter_id.clone(),
                },
                command: coordinator_local::CommandSpec {
                    program: input.program.clone(),
                    args: input.argv.clone(),
                    working_directory: prepared.destination.clone(),
                    environment: input.environment.clone(),
                },
                source: coordinator_local::SourceSnapshot {
                    checkout: prepared.destination.clone(),
                    revision: source_revision.clone(),
                    tree: source_tree.clone(),
                },
                log_limit_bytes: input.log_limit_bytes,
                harness,
            })
            .map_err(Failure::invalid)?;
        job_state::mark_initialized(&mut intent).map_err(Failure::invalid)?;
        initialized
    };

    let remote = if summary.registered {
        reconcile_remote_job(context, &session.session, &intent).await?
    } else {
        register_job(context, &session_path, &mut session, &intent).await?
    };
    let summary = coordinator_local::inspect_job(&intent.state_file).map_err(Failure::invalid)?;
    if !summary.registered {
        return Err(Failure::local(
            5,
            "job_registration_incomplete",
            "the local job is not durably bound to its scoped reporter",
            true,
        ));
    }
    let executable = env::current_exe().map_err(Failure::invalid)?;
    coordinator_local::start_guardian(
        &executable,
        &intent.state_file,
        coordinator_local::GuardianMode::Run,
    )
    .map_err(Failure::temporary)?;
    Ok(json!({
        "data": {
            "job": summary,
            "remote_job": data(&remote),
            "guardian_started": true,
            "mode": "run"
        },
        "response": remote
    }))
}

async fn register_job(
    context: &ContextData,
    session_path: &Path,
    session: &mut SessionState,
    intent: &job_state::RunIntent,
) -> std::result::Result<Value, Failure> {
    let path = attempt_path(context, &intent.attempt_id, "jobs").map_err(Failure::invalid)?;
    let mut body = json!({
        "generation": intent.generation,
        "job_id": intent.job_id,
        "producer_id": intent.producer_id,
        "runner_instance_id": intent.runner_instance_id,
        "workstation_id": session.workstation_id,
        "label": intent.input.label,
        "source_revision": intent.source_revision,
        "source_tree": intent.source_tree,
        "reservation_id": intent.reservation_id,
        "reporter_id": intent.reporter_id,
        "reporter_proof": intent.reporter_proof,
        "renew_for_seconds": intent.renew_for_seconds
    });
    if let (Some(identity), Some(version), Some(environment)) = (
        intent.input.check_identity.as_deref(),
        intent.input.check_version.as_deref(),
        intent.input.check_environment.as_deref(),
    ) {
        let object = body
            .as_object_mut()
            .expect("job registration body is an object");
        object.insert("check_identity".into(), json!(identity));
        object.insert("check_version".into(), json!(version));
        object.insert("check_environment".into(), json!(environment));
    }
    let desired = PendingMutation {
        key: Uuid::new_v4().to_string(),
        method: HttpMethod::Post,
        path,
        body,
        include_session_id: true,
    };
    match &session.pending {
        Some(existing)
            if existing.method == desired.method
                && existing.path == desired.path
                && existing.body == desired.body
                && existing.include_session_id == desired.include_session_id => {}
        _ => {
            session.set_pending(desired).map_err(Failure::invalid)?;
            state::save(session_path, session).map_err(Failure::invalid)?;
        }
    }
    let response = send_saved_policy(context, session_path, session, false).await?;
    let remote = require_success(response)?;
    record_job_registration(context, intent, &remote)?;
    reconcile_remote_job(context, &session.session, intent).await?;
    session.pending = None;
    state::save(session_path, session).map_err(Failure::invalid)?;
    Ok(remote)
}

fn record_job_registration(
    context: &ContextData,
    intent: &job_state::RunIntent,
    response: &Value,
) -> std::result::Result<(), Failure> {
    let data = response.get("data").unwrap_or(response);
    let reporter = data.get("reporter").ok_or_else(|| {
        Failure::temporary("job registration response omitted reporter authority")
    })?;
    if reporter.get("id").and_then(Value::as_str) != Some(&intent.reporter_id) {
        return Err(Failure::temporary(
            "job registration response named a different reporter",
        ));
    }
    let renewal = if intent.renew_for_seconds == 0 {
        None
    } else {
        Some(coordinator_local::RenewalConfig {
            generation: intent.generation as i64,
            renew_after_seconds: data
                .get("renew_after_seconds")
                .and_then(Value::as_u64)
                .ok_or_else(|| {
                    Failure::temporary("job registration response omitted renew_after_seconds")
                })?,
            renew_until: reporter
                .get("renew_until")
                .and_then(Value::as_str)
                .ok_or_else(|| Failure::temporary("job registration response omitted renew_until"))?
                .to_owned(),
        })
    };
    let bearer = format!("acr_{}.{}", intent.reporter_id, intent.reporter_proof);
    coordinator_local::record_registration(
        &intent.state_file,
        coordinator_local::ReporterRegistration::new(
            &context.origin,
            context.client.origin().starts_with("http://"),
            bearer,
            renewal,
        )
        .map_err(Failure::invalid)?,
    )
    .map_err(Failure::invalid)?;
    Ok(())
}

async fn reconcile_remote_job(
    context: &ContextData,
    session: &SessionAuth,
    intent: &job_state::RunIntent,
) -> std::result::Result<Value, Failure> {
    let path = format!(
        "/api/v1/projects/{}/jobs/{}",
        context.binding.project_id, intent.job_id
    );
    let response = context
        .client
        .get(&path, Some(session))
        .await
        .map_err(client_failure)?;
    let body = require_success(response)?;
    let data = body.get("data").unwrap_or(&body);
    let job = data.get("job").unwrap_or(data);
    for (name, expected) in [
        ("id", intent.job_id.as_str()),
        ("producer_id", intent.producer_id.as_str()),
        ("source_revision", intent.source_revision.as_str()),
        ("source_tree", intent.source_tree.as_str()),
        ("reservation_id", intent.reservation_id.as_str()),
    ] {
        if job.get(name).and_then(Value::as_str) != Some(expected) {
            return Err(Failure::local(
                5,
                "job_identity_mismatch",
                format!("remote job does not match saved local {name}"),
                false,
            ));
        }
    }
    Ok(body)
}

async fn build_context(cli: &Cli) -> std::result::Result<ContextData, Failure> {
    let (binding_path, binding) =
        config::binding(cli.repo_config.as_deref()).map_err(Failure::invalid)?;
    let binding_path = std::fs::canonicalize(binding_path).map_err(Failure::invalid)?;
    validate_segment("project_id", &binding.project_id).map_err(Failure::invalid)?;
    let origin =
        coordinator_client::normalize_origin(&binding.service_url, cli.allow_insecure_loopback)
            .map_err(client_failure)?;

    let token = match config::token(
        &origin,
        binding.project_name.as_deref(),
        cli.allow_insecure_loopback,
    ) {
        Ok(token) => token,
        Err(error) => {
            let help = CoordinatorClient::unauthenticated(
                &binding.service_url,
                cli.allow_insecure_loopback,
            )
            .map_err(client_failure)?
            .get("/api/v1/help/authentication", None)
            .await;
            let help = help.ok().map(|response| response.body);
            return Err(Failure {
                exit: 3,
                output: json!({
                    "error": {
                        "code": "authentication_required",
                        "message": error.to_string(),
                        "details": {
                            "help_path": "/api/v1/help/authentication",
                            "service_help": help
                        },
                        "next_actions": [{"action": "show_operator_setup_help"}],
                        "retryable": false
                    }
                }),
            });
        }
    };
    let credential_digest = hex::encode(Sha256::digest(token.as_bytes()));
    let client = CoordinatorClient::new(&binding.service_url, token, cli.allow_insecure_loopback)
        .map_err(client_failure)?;
    Ok(ContextData {
        binding_path,
        binding,
        origin,
        client,
        credential_digest,
    })
}

async fn compatibility_report(cli: &Cli) -> std::result::Result<Value, Failure> {
    let (_, binding) = config::binding(cli.repo_config.as_deref()).map_err(Failure::invalid)?;
    let service =
        CoordinatorClient::unauthenticated(&binding.service_url, cli.allow_insecure_loopback)
            .map_err(client_failure)?;
    let response = service
        .get("/api/v1/info", None)
        .await
        .map_err(client_failure)?;
    compatibility_value(&require_success(response)?)
}

async fn check_compatibility(context: &ContextData) -> std::result::Result<Value, Failure> {
    let response = context
        .client
        .get("/api/v1/info", None)
        .await
        .map_err(client_failure)?;
    compatibility_value(&require_success(response)?)
}

fn compatibility_value(info: &Value) -> std::result::Result<Value, Failure> {
    let data = info.get("data").unwrap_or(info);
    let Some(contract) = data.get("client_compatibility") else {
        return Err(upgrade_required(
            json!({"reason":"service_compatibility_contract_missing","service_version":data.get("version")}),
        ));
    };
    let client = coordinator_core::client_compatibility();
    let required_protocols = contract
        .get("required_protocol_versions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let required_capabilities = contract
        .get("required_capabilities")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let compatible_client = contract.get("compatible_client").unwrap_or(&Value::Null);
    let expected_commit = compatible_client
        .get("source_commit")
        .and_then(Value::as_str);
    let expected_repository = compatible_client
        .get("source_repository")
        .and_then(Value::as_str);
    let expected_version = compatible_client.get("version").and_then(Value::as_str);
    let source_commit = client
        .pointer("/build/source_commit")
        .and_then(Value::as_str);
    let source_repository = client
        .pointer("/build/source_repository")
        .and_then(Value::as_str);
    let target = format!(
        "{}-{}",
        coordinator_core::BUILD_TARGET_OS,
        coordinator_core::BUILD_TARGET_ARCH
    );
    let supported_targets = compatible_client
        .get("supported_targets")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let contract_well_formed = expected_commit.is_some_and(|value| {
        value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
    }) && expected_repository.is_some_and(|value| {
        value.starts_with("https://") && !value.contains('@') && !value.contains('?')
    }) && expected_version.is_some_and(|value| !value.is_empty())
        && !required_protocols.is_empty()
        && !required_capabilities.is_empty()
        && !supported_targets.is_empty();
    let supported_protocols = client
        .get("supported_protocol_versions")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let capabilities = client
        .get("capabilities")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let checks = json!({
        "contract_well_formed": contract_well_formed,
        "version_matches": expected_version == client.get("version").and_then(Value::as_str),
        "source_commit_matches": expected_commit.is_some() && expected_commit == source_commit,
        "source_repository_matches": expected_repository.is_some() && expected_repository == source_repository,
        "supported_target": supported_targets.iter().any(|item| item.as_str() == Some(&target)),
        "protocols": required_protocols.iter().all(|required| supported_protocols.contains(required)),
        "capabilities": required_capabilities.iter().all(|required| capabilities.contains(required)),
        "clean_build": client.pointer("/build/dirty").and_then(Value::as_bool) == Some(false),
    });
    let compatible = checks
        .as_object()
        .is_some_and(|values| values.values().all(|value| value.as_bool() == Some(true)));
    let report = json!({
        "compatible": compatible,
        "client": client,
        "service": {"version":data.get("version"),"build":data.get("build"),"requirements":contract},
        "checks": checks,
        "next_actions": if compatible { json!([]) } else { json!(["Install or build the exact compatible client identified by service.client_compatibility.compatible_client.","Verify with agent-coordinator compatibility --json before connecting or claiming new work.","If no trusted artifact or build tool is available, continue only safe operations for existing ownership and report the workstation blocker."]) }
    });
    if compatible {
        Ok(report)
    } else {
        Err(upgrade_required(report))
    }
}

async fn ensure_compatible(context: &ContextData) -> std::result::Result<(), Failure> {
    check_compatibility(context).await.map(|_| ())
}

fn upgrade_required(details: Value) -> Failure {
    Failure {
        exit: 6,
        output: json!({"error":{"code":"client_upgrade_required","message":"This CLI is not an exact compatible client for the running service.","details":details,"next_actions":[{"action":"run_compatibility_diagnostic","command":"agent-coordinator compatibility --json"},{"action":"install_verified_compatible_client"}],"retryable":false}}),
    }
}

async fn connect(
    cli: &Cli,
    context: &ContextData,
    args: &ConnectArgs,
) -> std::result::Result<Value, Failure> {
    let local_session = required_session(cli)?;
    if args.harness.trim().is_empty() {
        return Err(Failure::invalid("--harness must not be empty"));
    }
    let session_path = state::path_for(
        cli.state_dir.as_deref(),
        &context.origin,
        &context.binding.project_id,
        local_session,
    )
    .map_err(Failure::invalid)?;
    let _session_lock = state::lock(&session_path).map_err(Failure::state_access)?;
    let existing = state::load(&session_path).map_err(Failure::invalid)?;
    let resumed = existing.is_some();
    let requested_subagent = args
        .subagent
        .as_ref()
        .map(|name| coordinator_core::SubagentInput {
            name: name.clone(),
            project_id: context.binding.project_id.clone(),
            parent_session_id: args
                .parent_session
                .clone()
                .expect("clap requires parent session"),
        });
    let mut state = match existing {
        Some(state) => state,
        None => {
            let workstation = args.workstation.clone().unwrap_or_else(default_workstation);
            let session = SessionAuth {
                id: Uuid::new_v4().to_string(),
                proof: random_secret().map_err(Failure::invalid)?,
            };
            SessionState::new(
                context.origin.clone(),
                context.binding.project_id.clone(),
                local_session.to_owned(),
                context.credential_digest.clone(),
                session,
                workstation,
                args.harness.clone(),
                args.capabilities.clone(),
            )
        }
    };
    if resumed {
        if requested_subagent.is_some() && state.subagent != requested_subagent {
            return Err(Failure::invalid(
                "This saved session has a different subagent identity. Resume its original identity or choose an unused local session name.",
            ));
        }
    } else {
        state.subagent = requested_subagent;
    }
    validate_state(context, local_session, &state)?;

    if let Some(pending) = &state.pending {
        if pending.path != "/api/v1/sessions" {
            return Err(Failure::invalid(format!(
                "an earlier mutation is unresolved ({}); run `agent-coordinator retry --session {local_session}` before connect",
                pending.path
            )));
        }
        let response = send_saved(context, &session_path, &mut state).await?;
        require_success(response)?;
    } else if !resumed {
        register_session(context, &session_path, &mut state).await?;
    }

    let mut session_body = fetch_session(context, &state).await?;
    let mut replaced_session_id = None;
    if session_closed(&session_body) {
        replaced_session_id =
            Some(replace_closed_session(context, &session_path, &mut state).await?);
        session_body = fetch_session(context, &state).await?;
    }
    let orientation_response = context
        .client
        .get(
            &format!(
                "/api/v1/projects/{}/orientation",
                context.binding.project_id
            ),
            Some(&state.session),
        )
        .await
        .map_err(client_failure)?;
    let orientation_body = require_success(orientation_response)?;
    state.orientation = parse_orientation(&orientation_body);
    state::save(&session_path, &state).map_err(Failure::invalid)?;

    Ok(json!({
        "data": {
            "resumed": resumed,
            "replaced_closed_session_id": replaced_session_id,
            "local_session": local_session,
            "session": data(&session_body),
            "orientation": data(&orientation_body)
        },
        "responses": {
            "session": session_body,
            "orientation": orientation_body
        }
    }))
}

/// Registers `state`'s session (and any subagent identity) through the
/// durable mutation journal, so an interrupted registration retries exactly.
async fn register_session(
    context: &ContextData,
    session_path: &Path,
    state: &mut SessionState,
) -> std::result::Result<(), Failure> {
    let mut body = json!({
        "session_id": state.session.id,
        "workstation_id": state.workstation_id,
        "harness": state.harness,
        "capabilities": state.capabilities,
    });
    if let Some(subagent) = &state.subagent {
        body["subagent"] = serde_json::to_value(subagent).map_err(Failure::invalid)?;
    }
    let pending = PendingMutation {
        key: Uuid::new_v4().to_string(),
        method: HttpMethod::Post,
        path: "/api/v1/sessions".into(),
        body,
        include_session_id: false,
    };
    state.set_pending(pending).map_err(Failure::invalid)?;
    state::save(session_path, state).map_err(Failure::invalid)?;
    let response = send_saved(context, session_path, state).await?;
    require_success(response)?;
    Ok(())
}

/// Reads the service's record of `state`'s session; allowed even when closed.
async fn fetch_session(
    context: &ContextData,
    state: &SessionState,
) -> std::result::Result<Value, Failure> {
    let response = context
        .client
        .get(
            &format!("/api/v1/sessions/{}", state.session.id),
            Some(&state.session),
        )
        .await
        .map_err(client_failure)?;
    require_success(response)
}

/// Whether a session read reports the session closed (explicitly, by
/// credential rotation, or by the service's idle-session maintenance).
pub(crate) fn session_closed(session_body: &Value) -> bool {
    !data(session_body)
        .get("closed_at")
        .is_none_or(Value::is_null)
}

/// Replaces a closed saved session with a fresh session identity and proof
/// under the same local name, keeping its workstation, harness, capabilities
/// and subagent identity, clears the local `closed` marker, and returns the
/// closed session's id. A closed session can never be reopened. Maintenance
/// closes only idle sessions without attempts, jobs or reservations; an
/// explicit close or a credential rotation closes a session regardless.
pub(crate) async fn replace_closed_session(
    context: &ContextData,
    session_path: &Path,
    state: &mut SessionState,
) -> std::result::Result<String, Failure> {
    if state.pending.is_some() {
        return Err(Failure::invalid(
            "The saved session is closed but has an unresolved mutation; run retry first.",
        ));
    }
    let fresh = SessionAuth {
        id: Uuid::new_v4().to_string(),
        proof: random_secret().map_err(Failure::invalid)?,
    };
    let closed = std::mem::replace(&mut state.session, fresh);
    state.orientation = None;
    state.acknowledged = None;
    state.closed = false;
    register_session(context, session_path, state).await?;
    Ok(closed.id)
}

async fn claim(
    cli: &Cli,
    context: &ContextData,
    args: &ClaimArgs,
) -> std::result::Result<Value, Failure> {
    if args.task.is_some() && args.revision.is_none() {
        return Err(Failure::invalid("--revision is required with --task"));
    }
    let task = match &args.task {
        Some(given) => Some(resolve_id(cli, context, IdKind::Task, given).await?),
        None => None,
    };
    let (_session_lock, session_path, mut state) = load_required_state(cli, context)?;
    let orientation = acknowledge_current_orientation(context, &session_path, &mut state).await?;

    let mut body = Map::new();
    body.insert("mode".into(), Value::String(args.mode.as_str().to_owned()));
    body.insert(
        "policy_revision".into(),
        Value::Number(orientation.policy_revision.into()),
    );
    body.insert(
        "instruction_version".into(),
        Value::String(orientation.instruction_version),
    );
    if let Some(task) = task {
        body.insert("task_id".into(), Value::String(task));
        body.insert(
            "expected_task_revision".into(),
            Value::Number(args.revision.expect("validated above").into()),
        );
    }
    let path = format!("/api/v1/projects/{}/claims", context.binding.project_id);
    let response = persist_and_send(
        context,
        &session_path,
        &mut state,
        HttpMethod::Post,
        &path,
        Value::Object(body),
        true,
    )
    .await?;
    require_success(response)
}

async fn acknowledge_current_orientation(
    context: &ContextData,
    session_path: &Path,
    state: &mut SessionState,
) -> std::result::Result<OrientationVersion, Failure> {
    let orientation = state.orientation.clone().ok_or_else(|| {
        Failure::invalid("run connect before claiming so current instructions can be returned")
    })?;
    if !orientation.instructions_complete {
        return Err(Failure::invalid(
            "orientation is incomplete; reconnect and read all required instruction sections before claiming",
        ));
    }

    if state.acknowledged.as_ref().map(|version| {
        (
            version.policy_revision,
            &version.instruction_version,
            &version.sections,
        )
    }) != Some((
        orientation.policy_revision,
        &orientation.instruction_version,
        &orientation.sections,
    )) {
        let acknowledge_path = format!(
            "/api/v1/sessions/{}/instruction-acknowledgments",
            state.session.id
        );
        let acknowledge_body = json!({
            "project_id": context.binding.project_id,
            "policy_revision": orientation.policy_revision,
            "instruction_version": orientation.instruction_version,
            "sections": orientation.sections,
        });
        let response = persist_and_send(
            context,
            session_path,
            &mut *state,
            HttpMethod::Post,
            &acknowledge_path,
            acknowledge_body,
            true,
        )
        .await?;
        require_success(response)?;
        state.acknowledged = Some(orientation.clone());
        state::save(session_path, state).map_err(Failure::invalid)?;
    }
    Ok(orientation)
}

async fn request(
    cli: &Cli,
    context: &ContextData,
    args: &RequestArgs,
) -> std::result::Result<Value, Failure> {
    match args.method {
        RequestMethod::Get => {
            if args.input.is_some() {
                return Err(Failure::invalid("--input is not accepted for GET requests"));
            }
            let optional = optional_state(cli, context)?;
            let session = optional.as_ref().map(|(_, _, state)| &state.session);
            finish(context.client.get(&args.path, session).await)
        }
        RequestMethod::Post => {
            let input = args
                .input
                .as_ref()
                .ok_or_else(|| Failure::invalid("--input is required for POST requests"))?;
            let body = read_json(input).map_err(Failure::invalid)?;
            mutate(cli, context, &args.path, body, true).await
        }
        RequestMethod::Patch => {
            let input = args
                .input
                .as_ref()
                .ok_or_else(|| Failure::invalid("--input is required for PATCH requests"))?;
            let body = read_json(input).map_err(Failure::invalid)?;
            mutate_method(cli, context, HttpMethod::Patch, &args.path, body, true).await
        }
    }
}

async fn retry(cli: &Cli, context: &ContextData) -> std::result::Result<Value, Failure> {
    // A closed session may still hold a repeated `session close` to replay.
    let (_session_lock, path, mut state) = load_saved_state(cli, context)?;
    if state.pending.is_none() {
        return Err(Failure::invalid(
            "this harness session has no pending mutation",
        ));
    }
    let pending = state.pending.clone().expect("checked above");
    let closes_session = session_adoption::closes_own_session(&state, &pending);
    let pending_path = Some(pending.path.clone());
    let job_intent = if is_job_registration(&pending.path) {
        let job_id = pending
            .body
            .get("job_id")
            .and_then(Value::as_str)
            .ok_or_else(|| Failure::invalid("saved job registration omitted job_id"))?;
        Some(job_state::load_by_job(job_id).map_err(Failure::invalid)?)
    } else {
        None
    };
    let response = send_saved_policy(context, &path, &mut state, job_intent.is_none()).await?;
    if response.is_success()
        && let Some(intent) = &job_intent
    {
        record_job_registration(context, intent, &response.body)?;
        reconcile_remote_job(context, &state.session, intent).await?;
        state.pending = None;
        state::save(&path, &state).map_err(Failure::invalid)?;
    }
    if response.is_success()
        && pending_path
            .as_deref()
            .is_some_and(|path| path.ends_with("/instruction-acknowledgments"))
    {
        state.acknowledged = state.orientation.clone();
        state::save(&path, &state).map_err(Failure::invalid)?;
    }
    if response.is_success() && closes_session {
        session_adoption::mark_closed(&path, &mut state)?;
    }
    require_success(response)
}

fn is_job_registration(path: &str) -> bool {
    path.starts_with("/api/v1/projects/") && path.contains("/attempts/") && path.ends_with("/jobs")
}

async fn mutate(
    cli: &Cli,
    context: &ContextData,
    path: &str,
    body: Value,
    include_session_id: bool,
) -> std::result::Result<Value, Failure> {
    mutate_method(
        cli,
        context,
        HttpMethod::Post,
        path,
        body,
        include_session_id,
    )
    .await
}

async fn mutate_method(
    cli: &Cli,
    context: &ContextData,
    method: HttpMethod,
    path: &str,
    body: Value,
    include_session_id: bool,
) -> std::result::Result<Value, Failure> {
    let (_session_lock, session_path, mut state) = load_required_state(cli, context)?;
    let response = persist_and_send(
        context,
        &session_path,
        &mut state,
        method,
        path,
        body,
        include_session_id,
    )
    .await?;
    require_success(response)
}

async fn persist_and_send(
    context: &ContextData,
    session_path: &Path,
    state: &mut SessionState,
    method: HttpMethod,
    path: &str,
    body: Value,
    include_session_id: bool,
) -> std::result::Result<ApiResponse, Failure> {
    let desired = PendingMutation {
        key: Uuid::new_v4().to_string(),
        method,
        path: path.to_owned(),
        body,
        include_session_id,
    };
    match &state.pending {
        Some(existing)
            if existing.method == desired.method
                && existing.path == desired.path
                && existing.body == desired.body
                && existing.include_session_id == desired.include_session_id => {}
        _ => {
            state.set_pending(desired).map_err(Failure::invalid)?;
            state::save(session_path, state).map_err(Failure::invalid)?;
        }
    }
    send_saved(context, session_path, state).await
}

async fn send_saved(
    context: &ContextData,
    session_path: &Path,
    state: &mut SessionState,
) -> std::result::Result<ApiResponse, Failure> {
    send_saved_policy(context, session_path, state, true).await
}

async fn send_saved_policy(
    context: &ContextData,
    session_path: &Path,
    state: &mut SessionState,
    clear_success: bool,
) -> std::result::Result<ApiResponse, Failure> {
    let pending = state
        .pending
        .clone()
        .ok_or_else(|| Failure::invalid("no pending mutation is saved"))?;
    let response = context
        .client
        .request(
            pending.method,
            &pending.path,
            Some(&pending.body),
            Some(&pending.key),
            Some(&state.session),
            pending.include_session_id,
        )
        .await;
    let response = match response {
        Ok(response) => response,
        Err(error) => {
            // The pending request was saved before I/O and deliberately remains
            // intact because the service may have committed before connection loss.
            return Err(client_failure(error));
        }
    };
    if mutation_response_is_definitive(response.status) && (clear_success || !response.is_success())
    {
        state.pending = None;
        state::save(session_path, state).map_err(Failure::invalid)?;
    }
    Ok(response)
}

fn mutation_response_is_definitive(status: u16) -> bool {
    !(status == 429 || (300..400).contains(&status) || status >= 500)
}

/// Loads and locks this harness's saved session for a command that presents
/// its proof, refusing one that `session close` has closed.
fn load_required_state(
    cli: &Cli,
    context: &ContextData,
) -> std::result::Result<(state::SessionLock, PathBuf, SessionState), Failure> {
    let loaded = load_saved_state(cli, context)?;
    if loaded.2.closed {
        return Err(Failure::local(
            3,
            "session_closed",
            format!(
                "session {} was closed with `session close`; run connect to register a fresh session",
                loaded.2.local_session
            ),
            false,
        ));
    }
    Ok(loaded)
}

/// Loads and locks this harness's saved session, closed or not; fails when
/// no state exists or it belongs to another binding, credential or name.
fn load_saved_state(
    cli: &Cli,
    context: &ContextData,
) -> std::result::Result<(state::SessionLock, PathBuf, SessionState), Failure> {
    let local_session = required_session(cli)?;
    let path = state::path_for(
        cli.state_dir.as_deref(),
        &context.origin,
        &context.binding.project_id,
        local_session,
    )
    .map_err(Failure::invalid)?;
    let lock = state::lock(&path).map_err(Failure::state_access)?;
    let state = state::load(&path)
        .map_err(Failure::invalid)?
        .ok_or_else(|| {
            Failure::invalid(format!(
                "no local state exists for session {local_session}; run connect first"
            ))
        })?;
    validate_state(context, local_session, &state)?;
    Ok((lock, path, state))
}

fn optional_state(
    cli: &Cli,
    context: &ContextData,
) -> std::result::Result<Option<(state::SessionLock, PathBuf, SessionState)>, Failure> {
    if cli.session.is_none() {
        return Ok(None);
    }
    load_required_state(cli, context).map(Some)
}

fn validate_state(
    context: &ContextData,
    local_session: &str,
    state: &SessionState,
) -> std::result::Result<(), Failure> {
    if state.service_origin != context.origin
        || state.project_id != context.binding.project_id
        || state.local_session != local_session
        || state.credential_digest != context.credential_digest
    {
        return Err(Failure::invalid(
            "local session state does not match the repository binding and requested session",
        ));
    }
    Ok(())
}

fn required_session(cli: &Cli) -> std::result::Result<&str, Failure> {
    let session = cli.session.as_deref().ok_or_else(|| {
        Failure::invalid(
            "--session (or AGENT_COORDINATOR_SESSION) is required so independent harnesses never share ownership",
        )
    })?;
    if session.trim().is_empty() {
        return Err(Failure::invalid("--session must not be empty"));
    }
    Ok(session)
}

fn parse_orientation(body: &Value) -> Option<OrientationVersion> {
    let data = body.get("data")?;
    Some(OrientationVersion {
        policy_revision: data.get("policy_revision")?.as_u64()?,
        instruction_version: data.get("instruction_version")?.as_str()?.to_owned(),
        sections: data
            .get("required_sections")?
            .as_array()?
            .iter()
            .map(|value| value.as_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()?,
        instructions_complete: data.get("instructions_complete")?.as_bool()?,
    })
}

fn data(value: &Value) -> Value {
    value.get("data").cloned().unwrap_or_else(|| value.clone())
}

fn require_success(response: ApiResponse) -> std::result::Result<Value, Failure> {
    if response.is_success() {
        Ok(response.body)
    } else {
        Err(Failure {
            exit: exit_for_status(response.status),
            output: response.body,
        })
    }
}

fn finish(
    response: std::result::Result<ApiResponse, ClientError>,
) -> std::result::Result<Value, Failure> {
    require_success(response.map_err(client_failure)?)
}

/// The record kinds the service's `id-lookup` endpoint can resolve.
#[derive(Copy, Clone)]
enum IdKind {
    Task,
    Activity,
    Submission,
}

impl IdKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Task => "task",
            Self::Activity => "activity",
            Self::Submission => "submission",
        }
    }
}

/// Candidates listed in an `ambiguous_id` failure; the service sends at most this many.
const ID_LOOKUP_LIMIT: usize = 10;

/// Turn the id a user typed into the full id a request carries. A full UUID
/// passes through with no request, so it still works against a service without
/// `id-lookup`. Anything else is a prefix: the service resolves it, and exactly
/// one match is used. This runs before a mutation is journaled, so a retry
/// replays the full id and never looks it up again.
async fn resolve_id(
    cli: &Cli,
    context: &ContextData,
    kind: IdKind,
    given: &str,
) -> std::result::Result<String, Failure> {
    if given.len() == 36 && Uuid::parse_str(given).is_ok() {
        return Ok(given.to_owned());
    }
    let path = format!("/api/v1/projects/{}/id-lookup", context.binding.project_id);
    let query = [
        ("kind", kind.as_str().to_owned()),
        ("prefix", given.to_ascii_lowercase()),
    ];
    let body = {
        let optional = optional_state(cli, context)?;
        let session = optional.as_ref().map(|(_, _, state)| &state.session);
        finish(context.client.get_query(&path, &query, session).await)?
    };
    single_match(kind, given, &body)
}

/// Pick the one record an `id-lookup` answer names, or explain why none is chosen.
fn single_match(kind: IdKind, given: &str, body: &Value) -> std::result::Result<String, Failure> {
    let matches = body
        .pointer("/data/matches")
        .and_then(Value::as_array)
        .ok_or_else(|| Failure::temporary("the id lookup response omitted its matches"))?;
    let kind = kind.as_str();
    match matches.as_slice() {
        [] => Err(Failure::local(
            2,
            "record_not_found",
            format!("no {kind} id starts with {given}"),
            false,
        )),
        [one] => one
            .get("id")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| Failure::temporary("the id lookup response omitted a match id")),
        several => {
            let truncated = body
                .pointer("/data/truncated")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mut message = format!("{given} matches more than one {kind}; use more characters:");
            for candidate in several.iter().take(ID_LOOKUP_LIMIT) {
                message.push_str(&format!(
                    "\n  {}  {}",
                    field(candidate, "id"),
                    field(candidate, "title")
                ));
            }
            if truncated {
                message.push_str(&format!(
                    "\n  (only the first {ID_LOOKUP_LIMIT} are listed; more match)"
                ));
            }
            Err(Failure {
                exit: 2,
                output: json!({"error":{
                    "code":"ambiguous_id",
                    "message":message,
                    "details":{"candidates":several,"truncated":truncated},
                    "next_actions":[],
                    "retryable":false
                }}),
            })
        }
    }
}

fn exit_for_status(status: u16) -> u8 {
    match status {
        401 => 3,
        403 => 4,
        409 => 5,
        422 => 6,
        429 | 500..=599 | 300..=399 => 7,
        _ => 2,
    }
}

fn client_failure(error: ClientError) -> Failure {
    match error {
        ClientError::Transport(_) | ClientError::InvalidResponse(_) => Failure::temporary(error),
        _ => Failure::invalid(error),
    }
}

fn read_json(path: &Path) -> Result<Value> {
    use std::io::Read;
    const LIMIT: u64 = 1024 * 1024;
    let mut bytes = Vec::new();
    if path == Path::new("-") {
        std::io::stdin()
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .context("read JSON from standard input")?;
    } else {
        std::fs::File::open(path)
            .with_context(|| format!("read JSON input {}", path.display()))?
            .take(LIMIT + 1)
            .read_to_end(&mut bytes)
            .context("read JSON request")?;
    }
    if bytes.len() as u64 > LIMIT {
        bail!("JSON input exceeds 1 MiB; split the source into bounded requests");
    }
    let value: Value = serde_json::from_slice(&bytes).context("parse JSON input")?;
    if !value.is_object() {
        bail!("JSON input must be an object");
    }
    Ok(value)
}

fn input_with_generation(path: &Path, generation: u64) -> Result<Value> {
    let mut body = read_json(path)?;
    let object = body
        .as_object_mut()
        .ok_or_else(|| anyhow!("JSON input must be an object"))?;
    if let Some(input_generation) = object.get("generation")
        && input_generation.as_u64() != Some(generation)
    {
        bail!("generation in --input does not match --generation");
    }
    object.insert("generation".into(), Value::Number(generation.into()));
    Ok(body)
}

fn reject_fields(body: &Value, names: &[&str]) -> Result<()> {
    let object = body
        .as_object()
        .ok_or_else(|| anyhow!("JSON input must be an object"))?;
    if let Some(name) = names.iter().find(|name| object.contains_key(**name)) {
        bail!("{name} is derived by the CLI and must be omitted from --input");
    }
    Ok(())
}

fn allow_fields(body: &Value, names: &[&str]) -> Result<()> {
    let object = body
        .as_object()
        .ok_or_else(|| anyhow!("JSON input must be an object"))?;
    if let Some(name) = object.keys().find(|name| !names.contains(&name.as_str())) {
        bail!("unexpected field {name} in --input");
    }
    Ok(())
}

fn require_matching_fields(actual: &Value, expected: &Value, names: &[&str]) -> Result<()> {
    for name in names {
        if actual.get(*name) != expected.get(*name) {
            bail!("recorded integration result does not match requested {name}");
        }
    }
    Ok(())
}

fn insert_fields<const N: usize>(body: &mut Value, fields: [(&str, Value); N]) -> Result<()> {
    let object = body
        .as_object_mut()
        .ok_or_else(|| anyhow!("JSON input must be an object"))?;
    for (name, value) in fields {
        object.insert(name.to_owned(), value);
    }
    Ok(())
}

fn attempt_path(context: &ContextData, attempt: &str, operation: &str) -> Result<String> {
    validate_segment("attempt", attempt)?;
    Ok(format!(
        "/api/v1/projects/{}/attempts/{attempt}/{operation}",
        context.binding.project_id
    ))
}

fn validate_segment(name: &str, value: &str) -> Result<()> {
    if value.is_empty()
        || value == "."
        || value == ".."
        || value.contains('/')
        || value.contains('?')
        || value.contains('#')
    {
        bail!("{name} must be one non-empty URL path segment");
    }
    Ok(())
}

fn list_query(args: &ListArgs) -> Vec<(&str, String)> {
    let mut query = Vec::new();
    if let Some(cursor) = &args.cursor {
        query.push(("cursor", cursor.clone()));
    }
    if let Some(limit) = args.limit {
        query.push(("limit", limit.to_string()));
    }
    query
}

/// The route and query of `tasks list`: --archived selects `.../tasks/archived`.
fn task_list_request<'a>(path: &str, args: &'a TaskListArgs) -> (String, Vec<(&'a str, String)>) {
    let mut query = list_query(&args.page);
    for (name, value) in [
        ("lifecycle", &args.lifecycle),
        ("work_status", &args.work_status),
        ("origin", &args.origin),
        ("kind", &args.kind),
    ] {
        if let Some(value) = value {
            query.push((name, value.clone()));
        }
    }
    if args.exclude_done {
        query.push(("exclude_done", "true".into()));
    }
    let path = if args.archived {
        format!("{path}/archived")
    } else {
        path.to_owned()
    };
    (path, query)
}

fn default_workstation() -> String {
    env::var("HOSTNAME")
        .or_else(|_| env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "unknown-workstation".into())
}

fn random_secret() -> Result<String> {
    let mut bytes = [0_u8; 32];
    getrandom::fill(&mut bytes).map_err(|error| anyhow!("generate session proof: {error}"))?;
    Ok(hex::encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decisions_answer_help_describes_the_relay_flow() {
        use clap::CommandFactory;
        let mut command = Cli::command();
        let answer = command
            .find_subcommand_mut("decisions")
            .and_then(|decisions| decisions.find_subcommand_mut("answer"))
            .expect("decisions answer");
        let help = answer.render_help().to_string();
        for needle in [
            "allow_relayed_human_answers",
            "\"relay\"",
            "decisions list --json",
            "Never answer for the user",
        ] {
            assert!(help.contains(needle), "missing {needle} in {help}");
        }
    }

    fn task_list_request_for(arguments: &[&str]) -> (String, Vec<(String, String)>) {
        let cli = Cli::try_parse_from(
            ["agent-coordinator", "tasks", "list"]
                .into_iter()
                .chain(arguments.iter().copied()),
        )
        .unwrap();
        let Command::Tasks {
            command: TasksCommand::List(args),
        } = &cli.command
        else {
            panic!("tasks list");
        };
        let (path, query) = task_list_request("/api/v1/projects/p/tasks", args);
        (
            path,
            query.into_iter().map(|(k, v)| (k.to_owned(), v)).collect(),
        )
    }

    #[test]
    fn tasks_list_builds_the_filtered_path_and_query() {
        let (path, query) = task_list_request_for(&[]);
        assert_eq!(path, "/api/v1/projects/p/tasks");
        assert!(query.is_empty());
        let (path, query) = task_list_request_for(&[
            "--lifecycle",
            "planned,open",
            "--work-status",
            "ready,blocked",
            "--origin",
            "agent",
            "--kind",
            "code",
            "--exclude-done",
            "--archived",
            "--limit",
            "5",
            "--cursor",
            "c1",
        ]);
        assert_eq!(path, "/api/v1/projects/p/tasks/archived");
        assert_eq!(
            query,
            vec![
                ("cursor".to_owned(), "c1".to_owned()),
                ("limit".to_owned(), "5".to_owned()),
                ("lifecycle".to_owned(), "planned,open".to_owned()),
                ("work_status".to_owned(), "ready,blocked".to_owned()),
                ("origin".to_owned(), "agent".to_owned()),
                ("kind".to_owned(), "code".to_owned()),
                ("exclude_done".to_owned(), "true".to_owned()),
            ]
        );
    }

    #[test]
    fn retryable_service_responses_keep_pending_mutation() {
        assert!(!mutation_response_is_definitive(302));
        assert!(!mutation_response_is_definitive(429));
        assert!(!mutation_response_is_definitive(503));
        assert!(mutation_response_is_definitive(201));
        assert!(mutation_response_is_definitive(409));
    }

    #[test]
    fn status_codes_follow_cli_contract() {
        assert_eq!(exit_for_status(401), 3);
        assert_eq!(exit_for_status(403), 4);
        assert_eq!(exit_for_status(409), 5);
        assert_eq!(exit_for_status(422), 6);
        assert_eq!(exit_for_status(503), 7);
    }

    #[test]
    fn session_lock_failures_keep_structured_windows_diagnostics() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sessions/state.json");
        let _owner = state::lock(&path).unwrap();
        let failure = Failure::state_access(state::lock(&path).err().unwrap());
        assert_eq!(
            failure.output["error"]["code"],
            "session_state_access_failure"
        );
        assert_eq!(
            failure.output["error"]["details"]["operation"],
            "lock_acquisition"
        );
        assert_ne!(
            failure.output["error"]["details"]["io_error_kind"],
            Value::Null
        );
        #[cfg(windows)]
        assert_ne!(
            failure.output["error"]["details"]["os_error_code"],
            Value::Null
        );
        assert!(
            failure.output["error"]["message"]
                .as_str()
                .unwrap()
                .contains("OS code")
        );
    }

    #[test]
    fn absent_checkout_accepts_the_service_null_envelope() {
        assert!(matches!(
            registered_checkout(&json!({"data":{"checkout":null}})),
            Ok(None)
        ));
        assert!(matches!(registered_checkout(&json!({"data":{}})), Ok(None)));
        assert!(matches!(
            registered_checkout(&json!({"data":{"checkout":{"path":"/tmp/worktree"}}})),
            Ok(Some(_))
        ));
        assert!(registered_checkout(&json!({"data":{"checkout":"invalid"}})).is_err());
    }

    #[test]
    fn compatibility_rejects_equal_semver_with_a_different_source_build() {
        let client = coordinator_core::client_compatibility();
        let local_commit = client
            .pointer("/build/source_commit")
            .unwrap()
            .as_str()
            .unwrap();
        let info = json!({
            "data": {
                "version": env!("CARGO_PKG_VERSION"),
                "client_compatibility": {
                    "required_protocol_versions": ["v1"],
                    "required_capabilities": ["durable_candidate_submission_fields"],
                    "compatible_client": {
                        "version": env!("CARGO_PKG_VERSION"),
                        "source_commit": "ffffffffffffffffffffffffffffffffffffffff",
                        "source_repository": coordinator_core::BUILD_SOURCE_REPOSITORY,
                        "supported_targets": [format!("{}-{}", coordinator_core::BUILD_TARGET_OS, coordinator_core::BUILD_TARGET_ARCH)]
                    }
                }
            }
        });
        assert_ne!(local_commit, "ffffffffffffffffffffffffffffffffffffffff");
        let failure = compatibility_value(&info).unwrap_err();
        assert_eq!(failure.output["error"]["code"], "client_upgrade_required");
        assert_eq!(
            failure.output["error"]["details"]["service"]["version"],
            env!("CARGO_PKG_VERSION")
        );
        assert_eq!(
            failure.output["error"]["details"]["checks"]["version_matches"],
            true
        );
        assert_eq!(
            failure.output["error"]["details"]["checks"]["source_commit_matches"],
            false
        );
    }

    /// The service's session list flags a client with
    /// `coordinator_core::client_build_status_against`; the CLI refuses with
    /// `compatibility_value`. On the same build and contract they agree, so a
    /// flagged session is one whose CLI would be refused.
    #[test]
    fn client_build_status_agrees_with_the_cli_exact_match_rule() {
        let build =
            coordinator_core::ClientBuild::current(coordinator_core::client_build::COMPONENT_CLI)
                .to_json();
        let mut contracts = vec![coordinator_core::service_client_compatibility()];
        let local = contracts[0]["compatible_client"].clone();
        let target = format!(
            "{}-{}",
            coordinator_core::BUILD_TARGET_OS,
            coordinator_core::BUILD_TARGET_ARCH
        );
        // The exact local identity on a supported target, then one field at a time changed.
        let exact = json!({
            "version": build["version"], "source_commit": build["commit"],
            "source_repository": build["repository"], "supported_targets": [target],
        });
        for (key, value) in [
            ("", Value::Null),
            ("version", json!("9.9.9")),
            (
                "source_commit",
                json!("ffffffffffffffffffffffffffffffffffffffff"),
            ),
            ("source_repository", json!("https://example.test/other.git")),
            ("source_repository", json!("http://example.test/r.git")),
            ("supported_targets", json!(["plan9-mips"])),
            ("supported_targets", json!([])),
            ("source_commit", json!("unknown")),
        ] {
            let mut compatible = exact.clone();
            if !key.is_empty() {
                compatible[key] = value;
            }
            contracts.push(json!({
                "required_protocol_versions": ["v1"],
                "required_capabilities": ["durable_candidate_submission_fields"],
                "compatible_client": compatible,
            }));
        }
        let mut dirty = build.clone();
        dirty["dirty"] = json!(true);
        let mut checked = 0;
        for contract in &contracts {
            let info = json!({"data":{"version":env!("CARGO_PKG_VERSION"),"client_compatibility":contract}});
            let accepted = compatibility_value(&info).is_ok();
            let status = coordinator_core::client_build_status_against(
                &build,
                &contract["compatible_client"],
            );
            assert_eq!(accepted, status == "matches", "{contract}");
            assert_ne!(
                coordinator_core::client_build_status_against(
                    &dirty,
                    &contract["compatible_client"]
                ),
                "matches",
                "a dirty build never matches: {contract}"
            );
            checked += 1;
        }
        assert_eq!(checked, 9);
        assert_eq!(local["version"], env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn compatibility_reports_legacy_and_missing_capability_contracts_actionably() {
        let legacy = compatibility_value(&json!({"data":{"version":"0.1.0"}})).unwrap_err();
        assert_eq!(legacy.output["error"]["code"], "client_upgrade_required");
        assert_eq!(
            legacy.output["error"]["details"]["reason"],
            "service_compatibility_contract_missing"
        );

        let mut contract = coordinator_core::service_client_compatibility();
        contract["required_capabilities"] = json!(["capability_not_supported"]);
        let info = json!({
            "data": {
                "version": env!("CARGO_PKG_VERSION"),
                "client_compatibility": contract
            }
        });
        let failure = compatibility_value(&info).unwrap_err();
        assert_eq!(failure.output["error"]["code"], "client_upgrade_required");
        assert_eq!(
            failure.output["error"]["details"]["checks"]["capabilities"],
            false
        );
        assert!(
            failure.output["error"]["details"]["next_actions"]
                .as_array()
                .is_some_and(|actions| !actions.is_empty())
        );
    }
}
