//! Admission control (P6): agent-created tasks beyond a per-project weekly
//! limit are held.
//!
//! * Every task records its `origin`: `human` or `agent` from the creating
//!   principal, or `service` when the service created it.
//! * A task may carry an `admission_class` (`revert`, `fix_target`, `deflake`
//!   or `refusal_fix`). Fixes are always admitted and do not use the budget.
//! * An agent-created task without a class is admitted only while its limit
//!   has room in the task's own project in the current ISO week (UTC, Monday
//!   through Sunday); other projects' tasks do not count against it. Beyond it
//!   the task is created `planned`, the response says why, and the digest
//!   lists it. Human-created tasks are never held.
//! * There are two limits, counted apart ([`Limit`]): one for tasks marked
//!   `human_delivered`, which spend the owner's attention, and a higher one
//!   for those a supervisor can claim. A human may override either for one
//!   project (`…/admission-budget`).
//! * A held supervisor-eligible task is admitted by the service once a new ISO
//!   week has started, oldest first, up to that week's limit (see
//!   `coordination::open_due_tasks`). A held human-delivered task waits for a
//!   human.
//! * A place once taken is not given back. When an agent marks an open task
//!   human-delivered, or opens a planned one, the task takes a place of the
//!   limit it then falls under or the change is refused ([`claim_place`]), so
//!   switching the mark is no way around either limit.
//! * The end-to-end canary files one task per host and harness per day, which
//!   alone would use the whole weekly budget. A request-only class, `canary`,
//!   exempts such a task: neither counted nor held, recorded in
//!   `budget_exempt`. Only an agent principal the service names with
//!   `--canary-principals` may use it; anyone else is refused, so the class
//!   is no way around the budget.
//! * The fix classes bound agent-proposed work only if an agent cannot grant
//!   itself one. Humans and the service may set any class. An agent may set
//!   one only with `admission_evidence` the service verifies against its own
//!   records (see [`verify_evidence`]), or when the operator names its
//!   principal with `--fix-class-principals`; nobody is named by default.
//!   Otherwise the creation is refused with a 403 and no task, and the agent
//!   can file the task without a class so that the budget counts it.
use crate::{
    auth::Auth,
    error::AppError,
    mutation::Mutation,
    response,
    state::{AppState, Config},
};
use axum::{
    Json, Router,
    extract::{Path, State, rejection::JsonRejection},
    http::HeaderMap,
    routing::get,
};
use coordinator_core::{AdmissionEvidence, timestamp};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{Row, SqliteConnection};

/// Human-delivered agent tasks admitted per project and ISO week unless the
/// service or the project is configured otherwise.
pub const DEFAULT_HUMAN_WEEKLY_BUDGET: i64 = 14;
/// The same for the agent tasks a supervisor can claim.
pub const DEFAULT_SUPERVISOR_WEEKLY_BUDGET: i64 = 100;
/// Largest weekly budget the service accepts.
pub const MAX_WEEKLY_BUDGET: i64 = 10_000;
/// Always-admitted fix classes.
pub const CLASSES: [&str; 4] = ["revert", "fix_target", "deflake", "refusal_fix"];
/// The budget-exempt class of the end-to-end canary; only a designated
/// canary principal may request it.
pub const CANARY_CLASS: &str = "canary";
const DAY_MS: i64 = 86_400_000;
const WEEK_MS: i64 = 7 * DAY_MS;

/// The service's (human-delivered, supervisor-eligible) limits from its
/// settings. `shared` is the older single setting
/// (`COORDINATOR_AGENT_TASK_WEEKLY_BUDGET`): where set, it stands in for each
/// limit that has no setting of its own, so a deployment that restricted the
/// one budget does not get a looser limit of either kind by upgrading.
pub fn service_limits(
    human: Option<i64>,
    supervisor: Option<i64>,
    shared: Option<i64>,
) -> (i64, i64) {
    (
        human.or(shared).unwrap_or(DEFAULT_HUMAN_WEEKLY_BUDGET),
        supervisor
            .or(shared)
            .unwrap_or(DEFAULT_SUPERVISOR_WEEKLY_BUDGET),
    )
}

/// Which weekly limit a budgeted task counts against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    HumanDelivered,
    SupervisorEligible,
}

impl Limit {
    /// The limit of a task with this `human_delivered` mark.
    pub fn of(human_delivered: bool) -> Self {
        if human_delivered {
            Self::HumanDelivered
        } else {
            Self::SupervisorEligible
        }
    }

    /// The database and wire spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::HumanDelivered => "human_delivered",
            Self::SupervisorEligible => "supervisor_eligible",
        }
    }

    /// The spelling in messages.
    fn label(self) -> &'static str {
        match self {
            Self::HumanDelivered => "human-delivered",
            Self::SupervisorEligible => "supervisor-eligible",
        }
    }
}

/// Where a task came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Human,
    Agent,
    Service,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Human => "human",
            Self::Agent => "agent",
            Self::Service => "service",
        }
    }

    /// The origin of a task created by a principal of this kind.
    pub fn of_principal(kind: &str) -> Self {
        if kind == "agent" {
            Self::Agent
        } else {
            Self::Human
        }
    }
}

/// The start (UTC Monday 00:00, in milliseconds) of the ISO week holding `now`.
pub fn week_start(now: i64) -> i64 {
    let days = now.div_euclid(DAY_MS);
    // 1970-01-01 was a Thursday, three days after that week's Monday.
    (days - (days + 3).rem_euclid(7)) * DAY_MS
}

pub fn validate_class(class: Option<&str>) -> Result<(), AppError> {
    match class {
        Some(class) if class != CANARY_CLASS && !CLASSES.contains(&class) => {
            Err(AppError::bad_request(
                "admission_class must be revert, fix_target, deflake, refusal_fix or canary.",
            ))
        }
        _ => Ok(()),
    }
}

fn unbacked(class: &str, why: &str) -> AppError {
    AppError::forbidden(&format!(
        "An agent may set the {class} admission class only with admission_evidence the          service can verify, or when the operator designates its principal. {why} \
         Create the task without a class to have the weekly budget count it."
    ))
}

/// Checks that an agent's `evidence` backs `class` in `project` against the
/// service's own records: `revert` needs a result of the project that landed
/// (`result_id`); `fix_target` a result with a failed check receipt
/// (`result_id`, optionally one `check_name`) or a `fix_target` integrator
/// report (`report_id`); `deflake` a `flaky` integrator report (`report_id`).
/// `refusal_fix` has no record to verify, so it needs the designation.
async fn verify_evidence(
    c: &mut SqliteConnection,
    project: &str,
    class: &str,
    evidence: Option<&AdmissionEvidence>,
) -> Result<(), AppError> {
    let Some(evidence) = evidence else {
        return Err(unbacked(class, "No admission_evidence was given."));
    };
    let backed: i64 = match (class, evidence) {
        (
            "revert",
            AdmissionEvidence {
                result_id: Some(result),
                check_name: None,
                report_id: None,
            },
        ) => {
            sqlx::query_scalar(
                "SELECT count(*) FROM integrator_results r WHERE r.id=? AND r.project_id=? AND EXISTS(\
                 SELECT 1 FROM integrator_observations o WHERE o.result_id=r.id \
                 AND o.disposition IN ('published','already_contained','published_after_reopen'))",
            )
            .bind(result)
            .bind(project)
            .fetch_one(c)
            .await?
        }
        (
            "fix_target",
            AdmissionEvidence {
                result_id: Some(result),
                check_name,
                report_id: None,
            },
        ) => {
            sqlx::query_scalar(
                "SELECT count(*) FROM integrator_results r WHERE r.id=?1 AND r.project_id=?2 AND EXISTS(\
                 SELECT 1 FROM integrator_receipts f WHERE f.result_id=r.id \
                 AND f.conclusion NOT IN ('success','neutral','skipped') \
                 AND (?3 IS NULL OR f.check_name=?3))",
            )
            .bind(result)
            .bind(project)
            .bind(check_name)
            .fetch_one(c)
            .await?
        }
        (
            "fix_target" | "deflake",
            AdmissionEvidence {
                result_id: None,
                check_name: None,
                report_id: Some(report),
            },
        ) => {
            let kind = if class == "deflake" {
                "flaky"
            } else {
                "fix_target"
            };
            sqlx::query_scalar(
                "SELECT count(*) FROM integrator_reports WHERE id=? AND project_id=? AND kind=?",
            )
            .bind(report)
            .bind(project)
            .bind(kind)
            .fetch_one(c)
            .await?
        }
        _ => 0,
    };
    if backed == 0 {
        return Err(unbacked(
            class,
            "The admission_evidence does not name a matching record of this project.",
        ));
    }
    Ok(())
}

/// The outcome of admitting one task.
pub struct Admission {
    pub origin: Origin,
    pub class: Option<String>,
    /// True for a canary task, which the weekly budget neither counts nor holds.
    exempt: bool,
    /// True when the weekly budget held the task.
    pub held: bool,
    /// True when the task used one place of the weekly budget.
    consumed: bool,
    /// The limit the task counts against.
    kind: Limit,
    admitted_this_week: i64,
    limit: i64,
    week_start: i64,
}

impl Admission {
    /// The lifecycle the task is created in.
    pub fn lifecycle(&self, requested_planned: bool) -> &'static str {
        if requested_planned || self.held {
            "planned"
        } else {
            "open"
        }
    }

    /// The `admission` object of the creation response.
    pub fn value(&self) -> Value {
        let mut value = json!({
            "origin": self.origin.as_str(),
            "admission_class": self.class.as_deref().or(self.exempt.then_some(CANARY_CLASS)),
            "held": self.held,
            "weekly_budget": {
                "kind": self.kind.as_str(),
                "limit": self.limit,
                "admitted_this_week": self.admitted_this_week,
                "week_start": timestamp(self.week_start),
            },
        });
        if self.held {
            let label = self.kind.label();
            let after = match self.kind {
                Limit::HumanDelivered => {
                    "It is not admitted when the week rolls over: a human must release it by \
                     editing it to planned: false."
                }
                Limit::SupervisorEligible => {
                    "The service admits it, oldest first, once a new ISO week has started and that \
                     week's limit has room. An agent cannot release it; a human can, earlier, by \
                     editing it to planned: false."
                }
            };
            value["reason"] = json!(format!(
                "This agent-created task was held as planned by the {label} limit: {} {label} \
                 agent tasks were already admitted in this project this ISO week (limit {} per \
                 project). {after}",
                self.admitted_this_week, self.limit
            ));
        }
        value
    }
}

/// The tasks of `project` that used a place of the `kind` limit in the ISO
/// week starting at `start`.
async fn admitted_in_week(
    c: &mut SqliteConnection,
    project: &str,
    kind: Limit,
    start: i64,
) -> Result<i64, AppError> {
    let count = match kind {
        Limit::HumanDelivered => {
            "SELECT count(*) FROM tasks WHERE project_id=? AND budget_human_admitted_at>=? AND budget_human_admitted_at<?"
        }
        Limit::SupervisorEligible => {
            "SELECT count(*) FROM tasks WHERE project_id=? AND budget_admitted_at>=? AND budget_admitted_at<?"
        }
    };
    Ok(sqlx::query_scalar(count)
        .bind(project)
        .bind(start)
        .bind(start + WEEK_MS)
        .fetch_one(c)
        .await?)
}

/// The limits a human set for one project; `None` uses the service setting.
#[derive(Clone, Copy, Default)]
struct Overrides {
    human_delivered: Option<i64>,
    supervisor_eligible: Option<i64>,
}

impl Overrides {
    async fn of(c: &mut SqliteConnection, project: &str) -> Result<Self, AppError> {
        let row = sqlx::query(
            "SELECT human_task_weekly_limit,supervisor_task_weekly_limit FROM projects WHERE id=?",
        )
        .bind(project)
        .fetch_optional(c)
        .await?
        .ok_or_else(AppError::not_found)?;
        Ok(Self {
            human_delivered: row.get("human_task_weekly_limit"),
            supervisor_eligible: row.get("supervisor_task_weekly_limit"),
        })
    }

    fn get(self, kind: Limit) -> Option<i64> {
        match kind {
            Limit::HumanDelivered => self.human_delivered,
            Limit::SupervisorEligible => self.supervisor_eligible,
        }
    }
}

fn service_limit(config: &Config, kind: Limit) -> i64 {
    match kind {
        Limit::HumanDelivered => config.human_task_weekly_budget,
        Limit::SupervisorEligible => config.supervisor_task_weekly_budget,
    }
}

/// The `kind` limit in force for `project`.
async fn limit(
    c: &mut SqliteConnection,
    config: &Config,
    project: &str,
    kind: Limit,
) -> Result<i64, AppError> {
    Ok(Overrides::of(c, project)
        .await?
        .get(kind)
        .unwrap_or_else(|| service_limit(config, kind)))
}

/// Both limits of `project` in the ISO week holding `now`: what is in force,
/// the places taken, and the project's override and the service setting behind
/// it.
pub(crate) async fn usage(
    c: &mut SqliteConnection,
    config: &Config,
    project: &str,
    now: i64,
) -> Result<Value, AppError> {
    let start = week_start(now);
    let overrides = Overrides::of(c, project).await?;
    let mut value = json!({"week_start": timestamp(start)});
    for kind in [Limit::HumanDelivered, Limit::SupervisorEligible] {
        let service = service_limit(config, kind);
        value[kind.as_str()] = json!({
            "limit": overrides.get(kind).unwrap_or(service),
            "admitted_this_week": admitted_in_week(c, project, kind, start).await?,
            "override": overrides.get(kind),
            "service_limit": service,
        });
    }
    Ok(value)
}

/// What the weekly budget decides for a planned task that is to be opened.
pub(crate) enum ScheduledAdmission {
    /// Open the task; `counted` is true when it takes a place of the budget.
    Open { counted: bool },
    /// The limit is spent for this week; the task stays as it is.
    Hold,
}

/// Applies the weekly budget to an opening at `now`. Only an agent-origin
/// task without an admission class is budgeted, as at creation; a human's or the
/// service's task is always opened. A task that already holds a place of its
/// limit in the current week (it was admitted, then returned to planned) takes
/// no second one. `task` needs `origin`, `admission_class`, `budget_exempt`,
/// `human_delivered`, `budget_admitted_at` and `budget_human_admitted_at`.
pub(crate) async fn admit_scheduled(
    c: &mut SqliteConnection,
    config: &Config,
    project: &str,
    task: &sqlx::sqlite::SqliteRow,
    now: i64,
) -> Result<ScheduledAdmission, AppError> {
    let budgeted = task.get::<String, _>("origin") == Origin::Agent.as_str()
        && task.get::<Option<String>, _>("admission_class").is_none()
        && task.get::<Option<String>, _>("budget_exempt").is_none();
    if !budgeted {
        return Ok(ScheduledAdmission::Open { counted: false });
    }
    let kind = Limit::of(task.get("human_delivered"));
    let place = match kind {
        Limit::HumanDelivered => "budget_human_admitted_at",
        Limit::SupervisorEligible => "budget_admitted_at",
    };
    let start = week_start(now);
    let holds_place = task
        .get::<Option<i64>, _>(place)
        .is_some_and(|at| at >= start && at < start + WEEK_MS);
    if holds_place {
        return Ok(ScheduledAdmission::Open { counted: false });
    }
    if admitted_in_week(c, project, kind, start).await? >= limit(c, config, project, kind).await? {
        return Ok(ScheduledAdmission::Hold);
    }
    Ok(ScheduledAdmission::Open { counted: true })
}

/// Records that `task` took a place, at `now`, of the limit its mark puts it
/// under.
pub(crate) async fn take_place(
    c: &mut SqliteConnection,
    task: &str,
    now: i64,
) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE tasks SET budget_admitted_at=CASE WHEN human_delivered=0 THEN ?1 ELSE budget_admitted_at END,\
         budget_human_admitted_at=CASE WHEN human_delivered=1 THEN ?1 ELSE budget_human_admitted_at END WHERE id=?2",
    )
    .bind(now)
    .bind(task)
    .execute(c)
    .await?;
    Ok(())
}

/// Holds an agent's change that opens `task`, or moves an open one to the
/// other limit, to that limit. Call it inside the mutation after the change is
/// written; a refusal rolls the change back.
pub(crate) async fn claim_place(
    m: &mut Mutation,
    config: &Config,
    project: &str,
    task: &str,
) -> Result<(), AppError> {
    let row = sqlx::query(
        "SELECT origin,admission_class,budget_exempt,human_delivered,budget_admitted_at,budget_human_admitted_at FROM tasks WHERE id=?",
    )
    .bind(task)
    .fetch_one(&mut *m.tx)
    .await?;
    match admit_scheduled(&mut m.tx, config, project, &row, m.now).await? {
        ScheduledAdmission::Open { counted: false } => Ok(()),
        ScheduledAdmission::Open { counted: true } => take_place(&mut m.tx, task, m.now).await,
        ScheduledAdmission::Hold => {
            let label = Limit::of(row.get("human_delivered")).label();
            Err(AppError::human_gate(
                "admission_budget",
                &format!(
                    "The project's weekly {label} agent-task limit is reached, so an agent cannot \
                     add this task to it. A human can make this change."
                ),
            ))
        }
    }
}

/// Decides whether a task created by `m`'s actor in `project` is held by that
/// project's limit for its `human_delivered` mark. Call
/// it inside the mutation, after the replay check, and then [`record`] the
/// result on the inserted task.
pub async fn admit(
    m: &mut Mutation,
    config: &Config,
    project: &str,
    requested_planned: bool,
    human_delivered: bool,
    class: Option<&str>,
    evidence: Option<&AdmissionEvidence>,
) -> Result<Admission, AppError> {
    let kind = Limit::of(human_delivered);
    let limit = limit(&mut m.tx, config, project, kind).await?;
    let origin = Origin::of_principal(&m.actor.kind);
    let exempt = class == Some(CANARY_CLASS);
    if exempt && !(origin == Origin::Agent && config.canary_principals.contains(&m.actor.name)) {
        return Err(AppError::forbidden(
            "Only an agent principal the service designates as a canary may use the canary admission class.",
        ));
    }
    let class = class.filter(|_| !exempt);
    if let Some(class) = class
        && origin == Origin::Agent
        && !config.fix_class_principals.contains(&m.actor.name)
    {
        verify_evidence(&mut m.tx, project, class, evidence).await?;
    }
    let start = week_start(m.now);
    let budgeted = origin == Origin::Agent && class.is_none() && !exempt;
    let admitted_this_week = if budgeted {
        admitted_in_week(&mut m.tx, project, kind, start).await?
    } else {
        0
    };
    let within = admitted_this_week < limit;
    Ok(Admission {
        origin,
        class: class.map(str::to_owned),
        exempt,
        held: budgeted && !requested_planned && !within,
        consumed: budgeted && !requested_planned && within,
        kind,
        admitted_this_week: admitted_this_week
            + i64::from(budgeted && !requested_planned && within),
        limit,
        week_start: start,
    })
}

/// Stores the admission outcome on the inserted task, whose `human_delivered`
/// mark is already written.
pub async fn record(m: &mut Mutation, task: &str, admission: &Admission) -> Result<(), AppError> {
    sqlx::query(
        "UPDATE tasks SET origin=?,admission_class=?,budget_exempt=?,budget_held_at=?,budget_held_limit=? WHERE id=?",
    )
    .bind(admission.origin.as_str())
    .bind(&admission.class)
    .bind(admission.exempt.then_some(CANARY_CLASS))
    .bind(admission.held.then_some(m.now))
    .bind(admission.held.then_some(admission.kind.as_str()))
    .bind(task)
    .execute(&mut *m.tx)
    .await?;
    if admission.consumed {
        take_place(&mut m.tx, task, m.now).await?;
    }
    Ok(())
}

/// Marks a task the service created itself (a revert, a follow-up, a re-land);
/// a fix carries its class and is never held.
pub async fn record_service(
    m: &mut Mutation,
    task: &str,
    class: Option<&str>,
) -> Result<(), AppError> {
    sqlx::query("UPDATE tasks SET origin='service',admission_class=? WHERE id=?")
        .bind(class)
        .bind(task)
        .execute(&mut *m.tx)
        .await?;
    Ok(())
}

/// The project limit routes.
pub fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/v1/projects/{project}/admission-budget",
        get(read_budget).put(set_budget),
    )
}

/// `GET …/admission-budget`: both limits of the project and their use this week.
async fn read_budget(
    State(state): State<AppState>,
    _auth: Auth,
    Path(project): Path<String>,
) -> Result<Json<Value>, AppError> {
    let now = state.now();
    let mut c = state.pool.acquire().await?;
    Ok(response(usage(&mut c, &state.config, &project, now).await?))
}

/// Both fields are required, so that leaving one out cannot clear it.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct BudgetInput {
    #[serde(deserialize_with = "Option::deserialize")]
    human_delivered: Option<i64>,
    #[serde(deserialize_with = "Option::deserialize")]
    supervisor_eligible: Option<i64>,
}

/// `PUT …/admission-budget`: a human sets or, with `null`, clears the
/// project's override of each limit.
async fn set_budget(
    State(state): State<AppState>,
    auth: Auth,
    Path(project): Path<String>,
    headers: HeaderMap,
    body: Result<Json<BudgetInput>, JsonRejection>,
) -> Result<Json<Value>, AppError> {
    let Json(input) = body.map_err(|_| {
        AppError::bad_request("The JSON body does not match this operation's request schema.")
    })?;
    if [input.human_delivered, input.supervisor_eligible]
        .iter()
        .flatten()
        .any(|limit| !(0..=MAX_WEEKLY_BUDGET).contains(limit))
    {
        return Err(AppError::bad_request(
            "Each limit must be 0 through 10000, or null to use the service setting.",
        ));
    }
    let mut m = Mutation::begin(
        &state,
        &auth,
        &headers,
        &format!("PUT /api/v1/projects/{project}/admission-budget"),
        &input,
    )
    .await?;
    if m.actor.kind != "human" {
        return Err(AppError::human_gate(
            "admission_budget",
            "Only a human can change a project's weekly agent-task limits.",
        ));
    }
    if let Some(value) = m.replay {
        return Ok(response(value));
    }
    let previous = Overrides::of(&mut m.tx, &project).await?;
    let archived: bool =
        sqlx::query_scalar("SELECT archived_at IS NOT NULL FROM projects WHERE id=?")
            .bind(&project)
            .fetch_one(&mut *m.tx)
            .await?;
    if archived {
        return Err(AppError::conflict(
            "project_archived",
            "This project is archived. Restore it before changing its limits.",
        ));
    }
    sqlx::query(
        "UPDATE projects SET human_task_weekly_limit=?,supervisor_task_weekly_limit=? WHERE id=?",
    )
    .bind(input.human_delivered)
    .bind(input.supervisor_eligible)
    .bind(&project)
    .execute(&mut *m.tx)
    .await?;
    let value = usage(&mut m.tx, &state.config, &project, m.now).await?;
    let event = json!({
        "human_delivered": input.human_delivered,
        "supervisor_eligible": input.supervisor_eligible,
        "previous_human_delivered": previous.human_delivered,
        "previous_supervisor_eligible": previous.supervisor_eligible,
    });
    Ok(response(
        m.finish_with_event_data(
            value,
            &event,
            Some(&project),
            "project.admission_budget_set",
            &project,
        )
        .await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weeks_start_on_monday_utc() {
        // 2026-10-05 is a Monday.
        let monday = 1_791_158_400_000;
        assert_eq!(week_start(monday), monday);
        assert_eq!(week_start(monday + 6 * DAY_MS + 86_399_999), monday);
        assert_eq!(week_start(monday + 7 * DAY_MS), monday + WEEK_MS);
        assert_eq!(week_start(monday - 1), monday - WEEK_MS);
        // 1970-01-01 (a Thursday) belongs to the week of Monday 1969-12-29.
        assert_eq!(week_start(0), -3 * DAY_MS);
    }

    #[test]
    fn the_older_single_setting_stands_in_for_each_unset_limit() {
        assert_eq!(service_limits(None, None, None), (14, 100));
        // Set alone, it keeps bounding both kinds.
        assert_eq!(service_limits(None, None, Some(5)), (5, 5));
        assert_eq!(service_limits(None, None, Some(0)), (0, 0));
        // A limit's own setting wins over it.
        assert_eq!(service_limits(Some(3), None, Some(5)), (3, 5));
        assert_eq!(service_limits(None, Some(200), Some(5)), (5, 200));
        assert_eq!(service_limits(Some(3), Some(200), Some(5)), (3, 200));
    }

    #[test]
    fn classes_are_validated() {
        assert!(validate_class(None).is_ok());
        assert!(validate_class(Some("revert")).is_ok());
        assert!(validate_class(Some("canary")).is_ok());
        assert!(validate_class(Some("urgent")).is_err());
    }
}
