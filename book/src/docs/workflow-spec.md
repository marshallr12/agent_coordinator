# Proposed workflow specification

Status: historical implementation design. The current service implements the
workflow using the contracts and routes listed in
[implementation status](implementation-status.md); some design-stage names and
state shapes below differ from that implementation. This chapter preserves the
reasoning beneath the confirmed product choices in [PLAN.md](../PLAN.md).
Projects can permit automatic integration or require human authorization, and
can delegate binding-rule changes to agents. The service stores bounded
logs/reports; source checkpoints remain in Git remotes.

## Task outcome and available work

A task represents an outcome. Its kind is `code`, `general`, `objective`,
`agent_review`, `human_review`, or `integration`. Agents normally create code or
general tasks. An objective groups required children. Review and integration
tasks are linked workflow activities, created transactionally from a submission
and the applicable project policy, with stable identities preventing duplicates.
A revert is a `code` task that undoes one published integration result on an
integrator-owned project; its task view carries a `revert` target and the
original task's view names it in `reverted_by`. While the integrator computes
its candidate nobody claims or unblocks it, and a review that requests
changes on that candidate cancels the revert (see the API contract,
"Reverts").

Persist a task lifecycle of `planned`, `open`, `done`, `canceled`, or `superseded`.
Expose a derived work status alongside it, so agents do not have to infer
readiness from raw records:

Human operators may cancel unowned `planned` or `open` tasks, archive tasks for
separate browsing, and restore archived tasks to the ordinary task listing.
Archiving preserves lifecycle and history. The default task endpoint excludes
archived and soft-deleted tasks before pagination; `/tasks/archived` is a
separate project-scoped listing. Deletion is soft and limited to canceled or
planned tasks with no attempt, dependency, objective, or workflow history.
Canceling a task also retires it from the queue: a task with no attempt,
dependency, objective, or workflow history, and no replacement, is soft-deleted;
any other canceled task is archived instead, so its history stays browsable. The
cancel response reports which with `deleted` or `archived`. Active attempts and
review/integration workflows block lifecycle changes, with one exception: cancel
also closes review and integration work that is only queued, in the same
transaction, and keeps the submission and reviews as history. It is refused while
such work is claimed or needs recovery, once a publication intent exists, or while
a publication's outcome is unknown.

A task's `opened_at` records when it became open: `null` while `planned`, the
creation time for a task created open and the admission time for a planned task
admitted later. It is stamped once and is not the queue-ordering `ready_since`, which
is also reset on unblock, on a review that returns the task and when its
dependencies finish. See the task views in the [API contract](api-contract.md).

A `planned` task may carry a `not_before` time. When the service clock passes it the
service admits the task itself (`planned` to `open`, with a task revision and a
`task.opened_by_schedule` event naming the human who scheduled it); dependency, decision
and objective gates and the weekly agent-task limits apply as for any admission. See
*Scheduled opening* in the [API contract](api-contract.md).

| Work status | Meaning and next action |
| --- | --- |
| `planned` | Outcome is recorded but not admitted to the work queue |
| `ready` | The task can be claimed; a candidate listing grants no ownership |
| `in_progress` | A current unexpired attempt owns this task |
| `waiting_review` | A submitted candidate needs one or more linked reviews |
| `waiting_integration` | Review requirements are satisfied; the linked integration task is pending |
| `integrating` | The linked integration attempt is preparing or publishing a result |
| `validating` | The integrated result is being checked; the deliverable is still incomplete |
| `blocked` | An explicit dependency, decision, capability, resource, or verification issue prevents the next action |
| `recovery_required` | An expired owner or uncertain external effect requires reconciliation |
| `done` | This task kind's required outcome is accepted |
| `canceled` | Work was deliberately stopped; this does not satisfy a dependency |
| `superseded` | A replacement/duplicate relationship closes the record; the replacement is explicit |

The response also includes structured blockers, current attempt, submission,
linked activities, and exact next actions. It never uses a status string as a
substitute for these facts. These statuses describe the selected task: a code
task can be waiting for review while its linked review task is in progress.

Task records also carry a read-only `processing` object that says whether
anyone is acting on the status right now, so a list can tell a queued review
from a claimed one without opening the task. It is `null` unless the task is
`in_progress`, `waiting_review` or, as described below, an integrator-owned
`waiting_integration`. Its `stage` is `in_progress` (a live,
authorized, unexpired attempt owns the task), `in_review` (a required review
activity is claimed under a live lease), `awaiting_reviewer` (every pending
review is queued and unclaimed) or `review_lease_expired` (a claimed review's
lease lapsed and needs recovery). `active` is true only for the first two.
`holders` lists the lease holder's `name`, `harness`, `workstation` and
`lease_expires_at`; a value the service did not record is `null`, never a
guess. A live lease proves a claim, not that the holder's process is running.
The dashboard animates a status icon only while `active` is true, labels every
stage in text, and shows `holders` in a tooltip that opens on hover and focus.

On a project whose `integration_owner` is `integrator`, a task that is
`waiting_integration` carries `processing.kind` `integration`: an additive
indicator that leaves `work_status` and its filters unchanged and creates no
owner, lease, claim or policy change (`holders` is always empty). The service
derives it from the current code submission's newest integration result for its
exact `candidate_revision`; a result for another candidate, a superseded
submission or a different revision is ignored, so old evidence never makes the
task look active. Its `stage` is `awaiting_checks` (a result is pinned and no
check was reported), `verification_queued` (the integrator reported required
checks that are queued and none is running), `verifying` (at least one required
check is running), `checks_passed` (every required check passed and the result
awaits publication), `checks_failed` (a required check's deciding run did not
pass and no newer run is going), `verification_unknown` (the report of queued or
running checks, or the integrator heartbeat, is more than three minutes old),
`publishing` (push authority is outstanding and unexpired) or
`publication_unconfirmed` (push authority expired before the integrator
observed the target). `active` is true only for `verifying` and `publishing`.
Publication ends, and the indicator disappears, when the integrator's
observation completes the task or returns it to review. The object also names
`submission_id`, `candidate_revision`, `result_id`, `result_revision`,
`result_created_at`, `observed_at` (the integrator's last progress report),
`authority_expires_at`, `checks` (`total`, `passed`, `failed`, `running`,
`queued`, `pending`) and up to 25 `check_runs` (`check_name`, `state`,
`run_id`, `run_attempt`, `conclusion`, `started_at`). A task that is `blocked`,
`done`, `ready` again or superseded, a legacy agent-owned integration, and a
task with no result for its current candidate have `processing` null; their
existing statuses (`integrating`, `validating`, `recovery_required`) are
unchanged. `last_refused_push` is `{reason, attempts, refused_at,
retry_not_before, observation_id}` when the newest observation of that same
result reports a refused push, and null otherwise, so a later observation
without a refusal clears it; it appears only on this object, for the current
submission's result for its exact candidate, in the task list and the task
details alike. For an observation from an integrator that does not report
refusals, the reason is read from its evidence after `; push refused: `, and
`attempts` and `retry_not_before` are null. The dashboard shows it as text:
`Push refused (attempt N): <reason>. Next try not before <time>, or sooner if the
target moves.` The integrator feeds the queued and running state through
`POST …/integrator/check-progress`; completed runs and publication come from
receipts and push authority as before.

### Refused pushes, and exempt subjects under a hosting rule that requires the check

The integrator publishes by a fast-forward push of R to the target, and the
hosting service has the last word. A push the remote refuses leaves the target
unchanged; the integrator then observes it (disposition `not_published`) and
ends its authority. The refusal is never silent and never a tight loop:

- **Reason.** The integrator reads the push's own output (`git push
  --porcelain`: the `remote:` messages, the `!` ref status, `error:` and
  `fatal:` lines) and keeps a single line of at most 400 characters:
  `git push exited with status N: <lines joined by " | ">`. URLs, anything
  with userinfo, token shapes (`ghp_`, `ghs_`, `github_pat_`, …), the word after
  `Authorization`, `Bearer`, `token`, `password` or `secret`, and any other
  opaque string of 32 or more characters (full object ids excepted) are
  replaced before it is stored. The line is written to the journal as
  `push of R refused (attempt N): <reason>`, is the `detail` of that cycle's
  JSON log line, and is sent in the observation's `evidence` after the tip:
  `ls-remote refs/heads/main = <tip>; push refused: <reason>`.
- **Backoff.** The integrator remembers the refusal in `state.json` under the
  target, the result id, R and the tip T0. While all four are unchanged it does
  not build the result again, poll its checks or ask for push authority; it
  skips the subject (`Blocked`, which names the count, the remaining seconds and
  the reason) and works the rest of the queue. The wait is
  `refused_push_wait_seconds` (default 120; 0 means every cycle), doubled for each
  further refusal and capped at one hour. A moved target gives a new T0 and a new
  result, which is attempted at once. A landed result forgets its refusals.
  A subject therefore costs one hold per wait, not one per cycle. 
- **Visibility.** One helper computes the wait for both the backoff and the
  observation. The observation carries `push_refusal` `{reason, attempts,
  retry_after_seconds}` (the same wait the backoff enforces), and the task's
  integration status shows it as `last_refused_push` with `retry_not_before`,
  the service time plus that wait. The target moving makes the integrator try
  sooner.

A `fix_target` report with verdict `target_failing` is not an intervention while
the service's own fix task for it can still be done by an agent: the report reads
`requires_human: false`, stays out of the human queue and the digest's
human-required items, and resolves itself (`resolution_kind` `automatic`) when
the check passes on the target. If that task is canceled, archived, blocked,
parked at the revise limit or otherwise not workable, the report reads
`requires_human: true` and a person is asked to act; it follows the task back
when the task becomes workable. A report for which no task was opened is flagged
as it always was. See the API contract for the exact rule.

An exemption records that a failing check is not the author's doing; it does
not change what the hosting service enforces. When the target's ruleset
requires that status check on the pushed commit, GitHub refuses to advance the
branch to R, whose check is red, whatever the service and the integrator
verified. The exemption is still recorded and the target's fix task still
opens, but the subject cannot land until the check passes on R (that is, until
the fix lands on the target and the subject is integrated on it) or the owner
lets the integrator past that rule. The integrator reads only the *types* of
the rules on the branch, not the checks a rule requires, so it cannot tell
beforehand that a push will be refused; it tries the push once per wait and
reports the refusal as above. Nothing in the integrator or the service changes
a ruleset or the required checks.

Exact change the owner must make for an exempt subject to land while the
target's check is red (the integrator and the service do not make it):
in the repository's ruleset for the target branch (Settings → Rules →
Rulesets), add the integrator's GitHub App to the **bypass list** with mode
**Always** (REST: `bypass_actors` entry `{"actor_id": <the App's id>,
"actor_type": "Integration", "bypass_mode": "always"}`). Keep the
`non_fast_forward` and `required_status_checks` rules in the ruleset: the
integrator freezes pushes when either type is missing. The bypass applies to
every push of the App, so the safeguard becomes the integrator's own gate: a
result is pushed only when every roster check passed on R or is exempt, and the
service verifies that again before it grants authority. Leaving the ruleset as
it is stays safe; exempt subjects then wait for the fix.

Status is derived from authoritative records, including server-time lease
validity. The database must not rely on a periodic job to change `in_progress`
to `recovery_required` before refusing a stale update. Transactional projections
may speed dashboards but cannot grant authority or hide expired ownership.
The API does not accept arbitrary writes to derived status.

An expired current attempt or unresolved external outcome takes precedence over
`ready`. A task waiting for an active linked review/integration displays that
phase and retains any blockers as separate fields. No task becomes complete
merely because all owners have released their attempts.

## Admission and task selection

Task admission requires a title, concrete outcome, acceptance criteria, kind,
project, priority, source/provenance, and any required capabilities or resources.
A code task also needs its repository/target binding. Use a checklist of explicit
criteria; do not require the service to interpret arbitrary prose as executable
tests. Planned tasks can hold incomplete drafts.

Admission is also budgeted. Every task records its `origin`: `human` or `agent`
from the principal that created it, or `service` when the service created it
(reverts, integrator follow-ups, re-lands and internal review/integration
tasks). A task may carry an `admission_class` (`revert`, `fix_target`,
`deflake` or `refusal_fix`) that marks a fix; fixes are always admitted and do
not use the budget. There are two weekly limits, counted apart and per project:
one for tasks marked `human_delivered`, which spend the owner's attention
(default 14), and one for those a supervisor can claim (default 100). The second
is a ceiling too: a supervised task can file further tasks with nobody watching,
and the spend caps bound cost, not scope. An agent-created task without a class
is admitted only while its limit has room in the current ISO week (UTC, Monday
00:00 to the next Monday) in the task's own project; tasks of other projects do
not count against it. Beyond it the task is still created, but as `planned`, and
the creation response carries an `admission` object with `held: true` and a
reason that names the limit; the digest lists it under `held_agent_tasks`. An
agent cannot release it, even with a task-definition grant. Human tasks, tasks
with a class and tasks an agent itself created as `planned` are never held and
take no place at creation.

A human may override each limit for one project; agents, supervisors and the
integrator may not. Otherwise the service settings apply:
`--human-task-weekly-budget` (`COORDINATOR_HUMAN_TASK_WEEKLY_BUDGET`) and
`--supervisor-task-weekly-budget`
(`COORDINATOR_SUPERVISOR_TASK_WEEKLY_BUDGET`), each 0 through 10000, where 0 holds
every unclassed agent task of that kind. The older
`COORDINATOR_AGENT_TASK_WEEKLY_BUDGET` stands in for whichever of the two is not
set, so an upgrade never raises the limit a deployment chose for either kind.
The two are counted apart, so such a deployment can admit up to that number of
each.

A held supervisor-eligible task is admitted by the service once a new ISO week
has started, oldest first, up to that week's limit, and only once. A held
human-delivered task waits for a human, who releases it (`planned: false`) or
schedules it. A held task that carries a `not_before` follows its schedule: it is
tried again after each ISO week starts, unless it is human-delivered. Clearing
that schedule ends the hold, also for a task held at creation: the task stays
planned until a human admits or schedules it, and no new week admits it.

Changing `human_delivered` is no way around either limit. A place once taken is
not given back; an agent that marks an open task human-delivered needs a place of
that limit, as does a granted agent's edit that opens a planned task, and is
refused without one. A held task stays held when marked, and only a human can
clear the mark. The API contract gives the exact rules.

The fix classes (`revert`, `fix_target`, `deflake`, `refusal_fix`) skip the budget,
so an agent cannot grant one to its own task. Who may set each class:

| Class | Human or service | Agent |
|---|---|---|
| `revert` | always | `admission_evidence.result_id` naming a project integration result that landed (published, already contained, or published after reopen) |
| `fix_target` | always | `result_id` naming a project result with a failed check receipt (optionally narrowed by `check_name`), or `report_id` naming a `fix_target` integrator report of the project |
| `deflake` | always | `report_id` naming a `flaky` integrator report of the project |
| `refusal_fix` | always | no record to verify: only a designated principal |
| `canary` | refused | only a designated canary principal |

An agent the operator names with `--fix-class-principals`
(`COORDINATOR_FIX_CLASS_PRINCIPALS`; empty by default) may set any fix class
without evidence. Otherwise an unbacked class is refused with a 403 and no
task is created; the agent can file the task without a class, and the budget
counts it.

The end-to-end canary (one task per host and harness per day, seven or more a
week) would otherwise use the whole budget and hold genuine agent work, so it
has its own route: the request-only `admission_class` `canary`. It is accepted
only from an agent principal the operator designates with
`--canary-principals` (`COORDINATOR_CANARY_PRINCIPALS`); any other creator is
refused with a 403 and no task. A canary task is always admitted and is not
counted against the budget, and the same principal's tasks without the class
are budgeted normally. The canary asks for priority 0 (urgent, the highest the
service accepts), so selection hands it out before every task of priority 1 to 3.

Default priorities are urgent, high, normal, and low. Within a project, selection
filters eligibility and requested task kinds/capabilities, then orders by
priority, oldest-ready time, and stable ID. Ready time resets only when work
actually becomes eligible again, not on a heartbeat or cosmetic edit. There is
no agent-vendor preference or required scheduling model.

Agents search existing and recently closed tasks before creating new work.
An optional stable external source key is unique within its declared source
namespace. Similar titles produce suggestions, not automatic task identity.
The service can prevent duplicate claims and repeated source imports; it cannot
guarantee that separately worded outcomes never overlap.

Normal dependency edges require the prerequisite task to be `done`. Cancellation
and supersession produce an explicit blocker and replacement reference; they do
not silently satisfy the old edge. Authorized dependency edits retain
history. Objectives cannot complete until required children and their own
acceptance criteria are satisfied. Reject parent and dependency cycles, including
concurrent edits that would create a cycle only when combined.

## Attempts and checkpoints

Each attempt belongs to one task, authenticated session, workstation, and
ownership generation. Its state is `active`, `submitted`, `released`, `blocked`,
`expired`, or `canceled`. Only an active, current, unexpired attempt can perform
ownership-dependent mutations. Historical attempts are retained.

For code work, claim first, then prepare/register the separate worktree and
checkpoint the starting repository state before editing. A preparation failure
releases or blocks the attempt with a reason; it does not leave an unreported
reservation. Lease renewal can continue during preparation.

A checkpoint includes a short summary, current action, progress since the last
checkpoint, next step, blockers, and current branch/revision/job references when
relevant. Heartbeat requests need not fabricate a new progress summary. Save
health time and progress time independently.

Explicit relinquishment records a final checkpoint and an outcome. A request to
cancel an active task revokes service authority but retains jobs/resource holds
until their actual disposition is known. Operators see the distinction between
canceled work and a still-running external job.

## Submission, review, and completion

Submitting a code attempt creates an immutable candidate containing the task
revision, policy revision, repository/base/candidate revisions, result summary,
acceptance evidence, handoff, and linked/new lessons. Artifact references include
their accessibility. The submission ends the implementation attempt and admits
the required review activities atomically.

Reviews become eligible from this candidate, not from the code task's `done`
state. This avoids a dependency cycle. Review tasks use their own ownership,
candidate binding, and attribution. A completed review task means a decision
was recorded; its decision may be approval or changes requested. The code task
uses the decision as a guard, not merely the review task's terminal state.

The review modes are `none`, `agent`, `human`, and `both`, with `agent` as the
selected default. Propose one required approval of each enabled type initially.
Human decisions require human authentication; agent review uses the separation
rules in [the coordination contract](coordination-contract.md).

A human-delivered task's submission may name its reviewer: an agent principal and,
optionally, one open session of it. The designation is stored with the immutable
submission, so every review activity for that submission, a replacement included,
carries it. Only the named reviewer may claim and decide an `agent_review` or
`either_review` of it; every other caller, supervisors and humans included, is refused
(`designated_reviewer_required`) and the supervisor's reviewer queue never offers it.
Independence still applies: the submitter's own session is refused, and the submitter's
own principal can be named without a session only where the project allows subagent
reviews, for a review subagent registered after submission. If the named session closes,
the activity reports `designated_reviewer_unavailable` for a human, who reopens the
submission; a resubmission without a reviewer is an ordinary supervised review. The
rules and refusals are in the API contract, "Naming a reviewer".

A changes-requested decision makes a revision attempt eligible, subject to the
project's retry/escalation rules. It does not reopen the completed review task.
A new code submission supersedes the old candidate and creates its own required
activities; old approvals never transfer automatically. Pending obsolete
activities are canceled, while active ones lose authority and retain history.

After the required approvals, a linked integration task becomes eligible under
the selected integration-authorization policy. It reserves the canonical target,
records the observed target and candidate, and prepares the intended result.
Conflicts, a moved target, incomplete checks, and uncertain publication outcomes
have distinct blockers and recovery instructions.

The integration result records its base, resulting commit/tree, publication
observation, verification roster, check outcomes, and reporting actor. Required
checks must apply to the exact integrated tree and configured environment.
Pre-publication testing can count when tree equivalence is verified; checks
whose semantics require a published/deployed state must actually run there.

The final transaction verifies the current candidate and required policy,
applicable approvals, integration evidence, required checks, and ownership.
It completes the integration activity and code task together, records the final
handoff, and reevaluates downstream readiness. Publishing code without satisfying
these checks leaves visible incomplete work. It does not automatically revert
the target or authorize deployment.

General tasks complete from their own acceptance evidence and configured review,
without artificial Git requirements. Objectives complete from their required
children and criteria. They have no implementation worktree of their own.

## Recovery and late information

Recovery is an attempt mode on the affected task, not permission to overwrite
the old attempt. Claiming recovery is atomic and uses a new generation. In manual
projects, an operator must release the recovery hold first. Inspection can read
all retained evidence but cannot bypass reservations held by uncertain jobs.

Record one recovery disposition: resume accessible work, reconcile an already
delivered result, restart with an explanation, or remain blocked. Reconciliation
must satisfy the same completion guards as normal work. A commit found in Git
does not itself establish passed review or verification.

Support append-only late notes and job observations from their authorized
reporters after an attempt expires. They are clearly historical/unaccepted and
cannot renew ownership, approve the current candidate, release another owner's
resources, or complete the task. A current recovery owner may explicitly adopt
applicable evidence after verification.

## Changes to requirements or policy during work

Descriptions, acceptance criteria, dependency sets, and project policy use
revision checks. Cosmetic changes preserve acceptance applicability when marked
as such; substantive changes require explicit reconciliation. An agent cannot
erase or weaken acceptance criteria to make its own submission pass.

A project may explicitly authorize agents to change binding project rules without
human approval. Each change checks the existing delegation, requires the expected
policy revision, and records rationale and actor. Delegation and service credential
administration are separate from editable rule text: changing a rule cannot grant
its author a new administrative identity or fabricate human approval.

A new policy revision prevents new claims/submissions from silently following
the old policy. Existing attempts receive a policy-changed next action and can
checkpoint or relinquish safely; they must reconcile before taking a newly
restricted action. Historical approvals remain tied to their original policy.
The service records the authorized actor's resolution instead of silently
grandfathering or retroactively rewriting every in-progress task.
