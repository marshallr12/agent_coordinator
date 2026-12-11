//! Named task and policy commands share the ordinary durable mutation journal.
use super::*;

#[derive(Args)]
pub(crate) struct RecordArgs {
    #[arg(long)]
    pub(crate) id: String,
}

#[derive(Args)]
pub(crate) struct RecordInput {
    #[arg(long)]
    pub(crate) id: String,
    /// Complete JSON request with its expected revision, or - for stdin.
    #[arg(long)]
    pub(crate) input: PathBuf,
}

/// A task named by a positional ID or `--id`: a full UUID or a unique prefix of
/// at least 8 characters. Giving both is a usage error.
#[derive(Args)]
pub(crate) struct TaskArgs {
    /// Task ID, or a unique prefix of at least 8 characters.
    #[arg(
        value_name = "ID",
        conflicts_with = "id",
        required_unless_present = "id"
    )]
    positional: Option<String>,
    /// Task ID, or a unique prefix of at least 8 characters (same as the positional ID).
    #[arg(long, required_unless_present = "positional")]
    id: Option<String>,
}

impl TaskArgs {
    fn given(&self) -> &str {
        self.positional
            .as_deref()
            .or(self.id.as_deref())
            .unwrap_or_default()
    }
}

/// `TaskArgs` plus the JSON request that carries the task's expected revision.
#[derive(Args)]
pub(crate) struct TaskInput {
    #[command(flatten)]
    task: TaskArgs,
    /// Complete JSON request with its expected revision, or - for stdin.
    #[arg(long)]
    input: PathBuf,
}

#[derive(Subcommand)]
pub(crate) enum PolicyCommand {
    /// Read the current project rules and permission settings in full.
    Show,
    /// Submit a revision-checked policy update, if this principal is authorized.
    Edit(InputArgs),
    /// Read preserved policy revisions and their provenance.
    History(ListArgs),
}

#[derive(Subcommand)]
pub(crate) enum TaskDefinitionGrantCommand {
    /// List active and revoked grants in the bound project.
    List,
    /// Create a human-managed grant from a JSON request file.
    Create(InputArgs),
    /// Revoke a grant using its current revision in a JSON request file.
    Revoke(RecordInput),
}

pub(crate) fn project_path(context: &ContextData, suffix: &str) -> String {
    format!("/api/v1/projects/{}/{}", context.binding.project_id, suffix)
}

pub(crate) fn task_path(context: &ContextData, id: &str, action: &str) -> Result<String> {
    validate_segment("task id", id)?;
    let mut path = project_path(context, &format!("tasks/{id}"));
    if !action.is_empty() {
        path.push('/');
        path.push_str(action);
    }
    Ok(path)
}

pub(crate) async fn get(
    cli: &Cli,
    context: &ContextData,
    path: &str,
    query: &[(&str, String)],
) -> std::result::Result<Value, Failure> {
    let optional = optional_state(cli, context)?;
    let session = optional.as_ref().map(|(_, _, state)| &state.session);
    finish(context.client.get_query(path, query, session).await)
}

pub(crate) async fn task_show(
    cli: &Cli,
    context: &ContextData,
    args: &TaskArgs,
) -> std::result::Result<Value, Failure> {
    let id = resolve_id(cli, context, IdKind::Task, args.given()).await?;
    get(
        cli,
        context,
        &task_path(context, &id, "").map_err(Failure::invalid)?,
        &[],
    )
    .await
}

pub(crate) async fn task_write(
    cli: &Cli,
    context: &ContextData,
    args: &TaskInput,
    action: &str,
    method: HttpMethod,
) -> std::result::Result<Value, Failure> {
    let body = read_json(&args.input).map_err(Failure::invalid)?;
    let id = resolve_id(cli, context, IdKind::Task, args.task.given()).await?;
    let path = task_path(context, &id, action).map_err(Failure::invalid)?;
    mutate_method(cli, context, method, &path, body, true).await
}

pub(crate) async fn policy(
    cli: &Cli,
    context: &ContextData,
    command: &PolicyCommand,
) -> std::result::Result<Value, Failure> {
    match command {
        PolicyCommand::Show => {
            let mut result = get(cli, context, &project_path(context, "orientation"), &[]).await?;
            let project = result.pointer("/data/project").cloned().ok_or_else(|| {
                Failure::temporary(anyhow!("orientation omitted its project policy"))
            })?;
            result["data"] = project;
            Ok(result)
        }
        PolicyCommand::Edit(args) => {
            let body = read_json(&args.input).map_err(Failure::invalid)?;
            mutate_method(
                cli,
                context,
                HttpMethod::Patch,
                &project_path(context, "policy"),
                body,
                true,
            )
            .await
        }
        PolicyCommand::History(args) => {
            get(
                cli,
                context,
                &project_path(context, "policy/history"),
                &list_query(args),
            )
            .await
        }
    }
}

pub(crate) async fn task_definition_grants(
    cli: &Cli,
    context: &ContextData,
    command: &TaskDefinitionGrantCommand,
) -> std::result::Result<Value, Failure> {
    let path = project_path(context, "task-definition-grants");
    match command {
        TaskDefinitionGrantCommand::List => get(cli, context, &path, &[]).await,
        TaskDefinitionGrantCommand::Create(input) => {
            let body = read_json(&input.input).map_err(Failure::invalid)?;
            mutate(cli, context, &path, body, true).await
        }
        TaskDefinitionGrantCommand::Revoke(args) => {
            validate_segment("grant id", &args.id).map_err(Failure::invalid)?;
            let body = read_json(&args.input).map_err(Failure::invalid)?;
            mutate(cli, context, &format!("{path}/{}", args.id), body, true).await
        }
    }
}

#[derive(Subcommand)]
pub(crate) enum ObjectivesCommand {
    /// List objectives in this project.
    List(ListArgs),
    /// Read an objective and its children.
    Show(ObjectiveShowArgs),
    /// Create a general task grouping with its own acceptance criteria.
    Create(InputArgs),
    /// Replace child membership before objective work begins.
    Children(RecordInput),
}

#[derive(Args)]
pub(crate) struct ObjectiveShowArgs {
    #[arg(long)]
    id: String,
    #[command(flatten)]
    page: ListArgs,
}

#[derive(Args)]
pub(crate) struct HistoryArgs {
    #[command(flatten)]
    task: TaskArgs,
    #[arg(long, value_parser = ["attempts", "checkpoints", "checkouts", "jobs", "job_observations", "resources", "artifacts", "submissions", "reviews", "integrations", "task_revisions", "events"])]
    kind: String,
    #[command(flatten)]
    page: ListArgs,
}

pub(crate) async fn history(
    cli: &Cli,
    context: &ContextData,
    args: &HistoryArgs,
) -> std::result::Result<Value, Failure> {
    let mut query = list_query(&args.page);
    query.push(("kind", args.kind.clone()));
    let id = resolve_id(cli, context, IdKind::Task, args.task.given()).await?;
    get(
        cli,
        context,
        &task_path(context, &id, "history").map_err(Failure::invalid)?,
        &query,
    )
    .await
}

pub(crate) async fn objectives(
    cli: &Cli,
    context: &ContextData,
    command: &ObjectivesCommand,
) -> std::result::Result<Value, Failure> {
    let path = project_path(context, "objectives");
    match command {
        ObjectivesCommand::List(args) => get(cli, context, &path, &list_query(args)).await,
        ObjectivesCommand::Show(args) => {
            validate_segment("objective id", &args.id).map_err(Failure::invalid)?;
            get(
                cli,
                context,
                &format!("{path}/{}", args.id),
                &list_query(&args.page),
            )
            .await
        }
        ObjectivesCommand::Create(args) => {
            let body = read_json(&args.input).map_err(Failure::invalid)?;
            mutate(cli, context, &path, body, true).await
        }
        ObjectivesCommand::Children(args) => {
            validate_segment("objective id", &args.id).map_err(Failure::invalid)?;
            let body = read_json(&args.input).map_err(Failure::invalid)?;
            mutate_method(
                cli,
                context,
                HttpMethod::Patch,
                &format!("{path}/{}/children", args.id),
                body,
                true,
            )
            .await
        }
    }
}
