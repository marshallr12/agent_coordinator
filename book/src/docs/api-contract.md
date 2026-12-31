# Proposed HTTP and CLI contract

Status: design, not an implemented API. Names and examples below are the proposed
first-release interface. Implementation will publish matching OpenAPI schemas,
CLI help, and service-delivered agent instructions from shared contract types.

## Conventions

Use `/api/v1` for the JSON API over HTTPS. IDs are opaque strings. Project IDs
are explicit in project operations; there is no global current project. Dates
are UTC RFC 3339 values; revision and ownership-generation fields are integers.
Pagination uses opaque cursors with a proposed default of 50 and maximum of 200
items. Responses include `request_id` and `server_time`.

`server_time` is the UTC wall-clock observation when the response is emitted,
for correlation and display. It can be behind protected coordinator time during
a clock incident; never calculate lease authority as `expires_at - server_time`.
Use server-computed `lease_remaining_ms` and `renew_after_seconds`, subtract local
monotonic request elapsed time and a safety margin, and honor explicit authority
validity flags. See [clock safety](clock-safety-contract.md).

Authenticate agents with `Authorization: Bearer <agent-token>`. Browser sessions
use the cookie/CSRF contract in [onboarding-contract.md](onboarding-contract.md).
Never put authentication or session secrets in query strings. Resolve
authentication before disclosing whether a requested project/record exists.

Every retryable mutation requires an `Idempotency-Key` generated and persisted
before the first request. The key is scoped to principal, method, and operation
path. Its stored request fingerprint includes relevant input, expected revisions,
session identity, and a verifier for any submitted secret, never raw secrets.
Reusing the key with different input is a conflict. Receipt access still checks
current authentication and authorization.

Propose retaining full mutation receipts for at least 30 days, plus compact
principal/operation/key/fingerprint tombstones after that. A retry after receipt
expiry returns `idempotency_receipt_expired` and reconciliation instructions;
it cannot execute the old operation as new. A principal's tombstones can be
removed when the principal is permanently retired and all credentials revoked.

Use these HTTP/error families:

| HTTP status | Representative code | Client action |
| --- | --- | --- |
| 400 | `invalid_request` | Correct the indicated field |
| 401 | `authentication_required` | Show public setup help or reconnect with configured credentials |
| 403 | `operation_not_permitted` | Show the missing operation permission; do not re-enroll an already authenticated client |
| 404 | `record_not_found` | Reconcile the authenticated project's binding/reference |
| 409 | `claim_conflict`, `revision_conflict`, `lease_expired`, `policy_changed` | Follow the supplied current-state and next-action links |
| 413 | `payload_too_large` | Reduce/split the report or use an external artifact link |
| 422 | `requirements_unsatisfied` | Address explicit blockers or validation details |
| 429 | `rate_limited` | Honor `Retry-After`; a delayed retry never extends an expired lease |
| 503 | `temporarily_unavailable` | Back off, retain the original mutation key, and observe the existing lease deadline |

An error body contains `error.code`, a concise `error.message`, structured
`error.details`, `error.next_actions`, and `retryable`. Never recommend blind
retries for expired authority, denied permission, or missing verification.

## Public help, credentials, and sessions

`GET /api/v1/info` returns product/API/instruction versions and public setup help.
`GET /api/v1/help/authentication` returns human-readable enrollment steps and
non-secret configuration examples. Neither returns private project information.
An unauthenticated private request returns the same useful help reference:

```json
{
  "request_id": "request-example",
  "server_time": "2026-09-09T18:00:00Z",
  "error": {
    "code": "authentication_required",
    "message": "Configure this workstation's agent credential, then reconnect.",
    "details": {"help_path": "/api/v1/help/authentication"},
    "next_actions": [{"action": "show_operator_setup_help"}],
    "retryable": false
  }
}
```

Browser sign-in/out and password-change endpoints operate on local human
accounts. Admin endpoints manage principals and issue/revoke tokens. First-admin
creation and account recovery use a host-local command, never public enrollment.
All issued agent tokens have agent identity; an agent token cannot record a human
review. A project may opt into `allow_subagent_reviews` through its human-managed
policy. Omission in a policy update preserves the current setting; the default is
false and delegated agent rule editing cannot change it. Session registration
accepts optional `subagent: {project_id, name, parent_session_id}`. The server
returns `subagent_identity_id` and the registration fields on session reads.
Names map to durable identities within a project and principal; parent identity
is immutable, and a new identity requires an active same-principal parent.
An owning attempt can register delegated helpers using checkpoint
`contributor_session_ids`. Contributor exclusion is enforced at review claim and
decision, across sessions of the same subagent identity. A claim or decision
asserting `review_independence` `distinct_launch` is also refused
(`reviewer_shares_launch`) when the reviewer shares a launch (parent-session
root) with a contributor of the subject or its landing range, or when either
launch is nested beyond the 64-hop walk cap. The preconditions preview of a
review activity adds `distinct_launch_eligible` and
`distinct_launch_unmet_preconditions` for an agent caller, so a reviewer can
check the assertion before claiming. This is a trusted harness
policy; shared credentials cannot attest independent reasoning. See the
[CLI examples](CLI.md#subagent-identities-and-reviews).

An agent token cannot record a human
approval even when a human operator created it.

Credential issuance displays a newly generated token once. Its mutation receipt
retains the issued credential ID and metadata, never a replayable token value.
If the issuing response is lost, replay returns the original issuance identity
with `secret_unavailable` and instructions to revoke that unused credential and
issue a replacement. It cannot silently create a second token or claim the old
secret can be recovered from its verifier.

For a harness session, the client generates and saves a session ID and a random
session proof before `POST /api/v1/sessions`. Send the proof in
`X-Coordinator-Session-Proof`; store only its verifier on the service. Return the
session ID and state without echoing the proof. Identical retries can recover the
session without a stored replayable secret. The session records its principal,
issuing credential, workstation, harness label/version, and declared capabilities.

Subsequent ownership operations send `X-Coordinator-Session` and the proof header
in addition to the agent token. A session belongs to its issuing credential;
revocation invalidates its authority. `GET /api/v1/sessions/{id}` reconciles it;
`POST /api/v1/sessions/{id}/close` closes it explicitly. Compaction and ordinary
turn completion do not close it or create another session automatically.

Host storage maintenance also closes **idle** sessions, by default after 7 days
without recorded activity in any project (see the
[retention contract](retention-contract.md#idle-agent-sessions)). A session that
holds an active attempt (even one whose lease lapsed), a live job reporter, a held
reservation, an unreconciled job or an open subagent session is never closed this
way. Each closure records an `agent_session_closed` event (no project) whose data
names `reason: "idle"`, the session's last activity and the idle period.

An explicit `POST /api/v1/sessions/{id}/close` (body `{}` or `{"force": true}`) closes
only the authenticated session itself, and refuses with `409` while the session still
holds work: `session_close_blocked` names its active attempts (even one whose lease
lapsed), held reservations, and live or uncertain jobs (a live reporter, or an
unreconciled job that is not `succeeded`, `failed` or `not_started`) in
`error.details.blockers`, each as `{ids, truncated}`. `force` never overrides it. A session named as the
designated reviewer of a queued or claimed agent or either review is refused with
`409 session_designated_reviewer` (`error.details.designated_reviews`) unless the body
sends `force: true`; closing it then leaves each such review needing a human. A refusal closes
nothing and records no receipt. A successful close records `agent_session_closed` with
`reason: "explicit"` and the `force` flag; repeating a close of an already closed session
under its saved key replays the receipt.

A closed session, however it was closed, can never be reopened. `GET
/api/v1/sessions/{id}` still answers it with `closed_at` set; registering its ID
again returns `409 session_closed`; every other request that authenticates with
it is refused as `401 authentication_required`. The client registers a fresh
session identity and proof. `agent-coordinator connect` (and its `mcp-client`
launcher) does this automatically for a closed saved session; a standalone MCP
adapter reports `session_state: "closed"` and its host provisions a new session.

### Connected sessions per project

`GET /api/v1/projects/{project_id}/sessions?active_within_hours=24` lists the
open agent sessions bound to a project so an owner can see who is still working
and quiesce them before a test, preflight or cutover. Any authenticated
principal may read it, including read-only agent credentials and human browser
sessions; an unknown project is `404`. It is derived from existing records:

- A session is **bound** to the project when it acknowledged the project's
  instructions or holds any attempt (work, recovery, review or integration) in
  it. Only sessions that are not closed, whose credential is neither revoked
  nor expired, and whose principal is enabled are listed.
- `last_activity_at` is the newest of the session's registration, its
  instruction acknowledgment for this project, and, for its attempts in this
  project, their claim, heartbeat, progress and end times and their
  checkpoints. Reads never count as activity.
- `active_within_hours` (integer `0`–`8760`, default `24`) keeps sessions whose
  last activity falls inside the window; `0` lists every open bound session. A
  session that holds an active attempt in the project is always listed, even
  when that attempt's lease has lapsed. Other values are `400`.

Items are ordered by `last_activity_at` (newest first), then session ID, and
capped at 500 with `truncated: true` when more match. Session proofs and token
verifiers are never returned.

#### Reported client builds

Every `CoordinatorClient` request carries `X-Coordinator-Client-Build:
<component>/<version> commit=<40-hex|unknown> repository=<url> dirty=<true|false>
target=<os>-<arch>`, built from the executable's embedded build identity.
`component` is `agent-coordinator`, `agentc-supervisor` or `agentc-integrator`.
It is a header, not a request field, so older services ignore it. The service
parses it strictly (at most 512 bytes, that exact grammar with single spaces);
a missing or malformed header stores nothing, never refuses a request, and is
never part of a mutation fingerprint or the `session_conflict` check, so a retry
with an upgraded client replays normally. It is recorded only inside existing
writes: `POST /api/v1/sessions` (both the new and the resumed branch), any
session-authenticated mutation (updated only when the build changed), the
non-shadow `GET .../integrator/queue` heartbeat (a `?shadow=true` read records
nothing) and `POST .../telemetry/caps`.

Each item of the sessions list, and `GET /api/v1/sessions/{id}`, carries
`client_build` — `{component, version, commit, repository, dirty, target,
reported_at}` (`reported_at` is when that build was first recorded for the
session) — or `null` when none was reported. The list adds top-level
`integrator` (`{last_seen_at, build}`, both `null` until the integrator has
heartbeat and reported) and `supervisor_hosts` (`[{host, reported_at, build}]`
ordered by host, `build` `null` when the host reported none). A build is what
the client says about itself; it is not authenticated.

Read-time build status. Each item also carries `client_build_status`:
`matches` when its recorded build equals the service's version, source commit
and source repository (`service_build`, the same identity as
`client_compatibility.compatible_client`), has a supported target and is clean;
`differs` when any of those fails; `unknown` when no build was recorded (older
clients, MCP-registered sessions). It is the build part of the CLI's
exact-match rule (`coordinator_core::client_build_status`, which the CLI tests
check against `compatibility_value`), computed on each read from stored data:
no request field, column or protocol change. The list adds top-level
`service_build` (the service's `build_identity()`) and `differing_sessions`
(the count of listed items whose status is `differs`), and the `integrator` and
each `supervisor_hosts` entry carry the same `client_build_status` with
`client_build_status_informational: true`, never counted in
`differing_sessions`. The status is informational: only the CLI refuses a
differing build (at connect, claim and code submission), and the console shows
a "Client differs from service" badge, a summary naming the count and
workstations, and a client-build filter (all, differs, unknown) on the loaded
sessions.

```json
{"project_id": "…", "active_within_hours": 24, "generated_at": "…",
 "truncated": false,
 "items": [{"session_id": "…",
   "principal": {"id": "…", "name": "builder", "kind": "agent"},
   "harness": "agent-coordinator-cli", "workstation_id": "…",
   "capabilities": ["git"], "subagent": null, "credential_id": "…",
   "started_at": "…", "last_activity_at": "…",
   "held_attempts": [{"attempt_id": "…", "task_id": "…", "task_title": "…",
     "generation": 1, "mode": "work", "activity_kind": "agent_review",
     "subject_task_id": "…", "expires_at": "…", "last_heartbeat_at": "…",
     "lease_expired": false}]}]}
```

`subagent` is `{"name", "parent_session_id"}` for a subagent session.
`activity_kind` and `subject_task_id` name the workflow activity (review or
integration) a held attempt claims, and are `null` for ordinary task work.
`held_attempts` lists every attempt still in state `active`, including one
whose lease lapsed before it was expired or recovered: `lease_expired` is
`true` when `expires_at` is not after the service time. The session may still
be running and the task needs recovery, so it matters when quiescing. The CLI
exposes the list as `agent-coordinator sessions list`.

The CLI implements this as `agent-coordinator connect`, returning orientation
and current ownership. It reads repository binding and protected local session
state. First connection creates a session; resume reconciles the saved one. The
underlying HTTP workflow remains fully documented for clients without the CLI.

## Orientation and claiming

`GET /api/v1/projects` lists all active projects for every authenticated principal;
`?archived=true` lists only archived projects instead. `POST
/api/v1/projects/{project_id}/archive` and `.../restore` (body `{"reason": "..."}`,
human operators only) hide a project from the default list and bring it back; an
archived project reports `archived_at`, keeps every record, and refuses claims, new
tasks and policy changes with `project_archived` (409). Archiving is refused with
`project_active` (409) while a task is claimed or a review or integration is in
flight, and archiving or restoring in the wrong state returns `project_archived` or
`project_not_archived`.
`GET /api/v1/projects/{project_id}/orientation` returns current rules, policy and
instruction versions, session work, recovery candidates, blockers/decisions,
relevant lessons, candidate tasks, and next actions. Required rules may require
pagination; `instructions_complete: false` prevents new work until acknowledged.
Workflow subjects include service-known precondition blockers and hints for
candidate merge preflight and reopen or agent revise.
`GET /api/v1/projects/{project_id}/id-lookup?kind=task|activity|submission&prefix=...`
resolves an id prefix for any authenticated reader. The prefix is 8 to 36 characters
of `[0-9a-f-]`; anything else, and any other `kind`, is `400 invalid_request`, and an
unknown project is `404`. It is a primary-key range scan over that project's
tasks (archived included, never a deleted task), workflow activities (named and
stated by their activity task) or submissions (titled by their subject task; `state`
is `current` or `superseded`); another project's record is never returned. The
reply is `data.matches`, at most 10 `{id,title,state,archived}` in id order, and
`data.truncated`, true when more than 10 matched. The CLI uses it so one match is
used, none is `record_not_found` and several are `ambiguous_id`; a full UUID is never
looked up.
`POST /api/v1/sessions/{id}/instruction-acknowledgments` records the project,
policy/instruction revisions, and required section IDs the client has received
and read. Claims require the current complete acknowledgment. This establishes
protocol acknowledgment, not proof that a model understood the prose.

`GET /api/v1/projects/{project_id}/preconditions/{task_or_activity_id}` is a
read-only inspection of current unmet claim/review/integration preconditions.
Task detail and orientation workflow subjects surface the same service-known
blockers. Results are observations and can become stale immediately; guarded
claim and mutation endpoints remain authoritative. Code integration also returns
a local merge-preflight hint: the service cannot inspect workstation Git or
determine whether an immutable candidate conflicts with the current remote target.
A candidate whose submission is superseded or whose task's judged fields changed
must be reopened by an operator or revised by an agent (`reason_code`
`requirements_changed`). Refusals and preconditions that only a human can clear keep
`operation_not_permitted` and add `details.required_actor: "human"` and a
`details.gate` name, or `required_actor: "human"` on the precondition.

**Task dependencies.** `GET /api/v1/projects/{project_id}/tasks/{task_id}` keeps
`depends_on`, the sorted array of prerequisite task IDs, unchanged. It also returns
`prerequisites`, one `{id, title, work_status, lifecycle}` object per prerequisite in
the same order, and `dependents`, the same object for each task that lists this task as
a prerequisite, ordered by task ID. `dependents` holds at most 50 entries;
`dependents_truncated` is `true` when more exist. Both lists are direct relations only,
never a transitive walk, and omit deleted tasks.

**Task kind corrections.** `PATCH /api/v1/projects/{project_id}/tasks/{task_id}`
accepts optional `kind` (`code` or `general`) with the existing `TaskEdit`
definition and `expected_revision`. Omission preserves the kind and old saved
request fingerprints. The same unowned open/planned/blocked eligibility,
delegated editing rights, and agent contributor restrictions apply. A kind
change is refused with `task_kind_workflow_protected` (409) while a submission
or its review/integration activities exist for the current attempt generation,
even if reopened for revision. Objectives remain General and revert tasks remain Code; changing these fixed
contracts returns `task_kind_fixed` (409). The accepted transaction increments the task
revision, saves its definition and actor, and records `old_kind`, `new_kind`,
and `actor_id` in the `task.edited` event. Correct a misclassified task through
this edit path instead of canceling it and creating a replacement.

**Last progress.** Every task view, including each item of
`GET /api/v1/projects/{project_id}/tasks`, carries `last_progress_at`: the RFC 3339
`created_at` of the newest checkpoint saved for any attempt of the task, or `null`
when the task has no checkpoint. It is read-only, does not change the task revision, and
lets a client sort a list without requesting each task's detail.

**Task list filters.** `GET /api/v1/projects/{project_id}/tasks` and
`GET …/tasks/archived` (archived tasks only; a canceled task is always archived or
deleted, so `lifecycle=canceled` belongs on the archived route) accept `cursor`, `limit`
(1–200), `exclude_done` and four optional filters whose values are comma-separated
alternatives, ANDed across filters. `lifecycle`: `planned`, `open`, `done`, `canceled`,
`superseded`. `origin`: `human`, `agent`, `service`. `kind`: `code`, `general`.
`work_status`: `ready`, `blocked`, `in_progress`, `recovery_required`, `waiting_review`,
`waiting_integration`, `integrating`, `validating`, `planned`, `done`, `canceled`,
`superseded`. An unknown or empty value is a 400 `invalid_request`. Tasks stay in id
order and `cursor` is the id after which to resume. `lifecycle`, `origin` and `kind` are
database predicates, so a page holds `limit` matches and `next_cursor` is null only after
the last one. `work_status` is computed per task, so the service scans id-ordered tasks
(narrowed to open ones for every status other than `planned`, `done`, `canceled` and
`superseded`) and stops after at most 1,000 scanned tasks. **A page can therefore be
shorter than `limit`, or empty, while `next_cursor` is non-null; keep following
`next_cursor` until it is null.** No matching task is skipped or repeated across pages.
`coordinator_tasks_list` accepts the same filters except `archived` in its `query`.

**Opened time.** Every task read (the REST task views and lists, `agent-coordinator
tasks show --json` and the MCP task tools, which return the same task object)
carries `opened_at`: the RFC 3339 time the task became open (claimable), or `null`
while it is planned. A task created open has `opened_at` equal to `created_at`; a
task created `planned` takes the time of the edit that admits it (`planned: false`,
including a human's release of a task a weekly limit held, and the service's own
admission of one when a new week starts). It is set once, in
the same transaction as the admission, and never changed by later edits that leave
the task open, by an unblock, by a review that returns the task for revision, by
dependency completion or by a claim; editing an open task back to `planned` clears
it, and the next admission records its own time. `opened_at` differs from
`ready_since`, which orders the queue and is reset on unblock, when dependencies
finish and when a review returns the task: `ready_since` is still the creation time
of an admitted task and the queue order is unchanged. Migration `0049` added the
column and backfilled it: `null` for planned tasks, otherwise the creation time of
the task's earliest saved revision whose lifecycle is `open` (the admission time for
a task created planned), else `created_at` when no revision shows it open (for
example a task that went from planned straight to done or canceled, or a service
activity task). The backfill is therefore approximate for those historical rows: a
task that was planned and then closed without ever being opened reads `created_at`.
Going forward such a task keeps `opened_at` `null` (it was never open); this includes a
planned task that an import closes. The dashboard task detail shows it beside the
created time, or "Opened time not recorded" when it is `null` on a task that is no
longer planned.

**Scheduled opening.** A planned task may carry `not_before`, an RFC 3339 time; every task
read shows it (`null` when none) beside `not_before_by`, the principal who set it. Set,
change or clear it with the task `PATCH` (`TaskEdit`, also `agent-coordinator tasks edit`
and MCP `coordinator_task_edit`): `"not_before": "2026-12-01T09:00:00Z"` sets it, `null`
clears it and leaves the task planned (ending a budget hold, see *Held tasks*), and omitting
the field keeps the current schedule and old saved request fingerprints. A time that does not parse is `invalid_request`
(400); a non-null `not_before` together with `"planned": false` is
`not_before_requires_planned` (409), because admitting the task by hand ends its schedule.
Only a human may set, change or clear `not_before` on a human-origin or service-origin
task: an agent is refused with `operation_not_permitted` (403) and `details.gate`
`task_schedule_human_only`. On an agent-origin task a human may, and an agent may only
with the task-definition grant and the contributor rules of any definition change. Once
the service clock reaches `not_before` the service opens the task by itself, exactly as a
human admission would and without a claim or any admission call: `lifecycle` `open`,
`opened_at` the moment it is opened (not `not_before`), `not_before` cleared, `origin`
unchanged, the task revision incremented and saved with the schedule's author as its
actor (the saved revision carries `scheduled_opening` naming the service as the opener),
and one `task.opened_by_schedule` event whose actor is the principal who set the schedule
and whose data has `opened_by: "service"`, `scheduled_by`, `not_before`, `origin` and the
revisions. Opening runs under the SQLite writer lock after the clock is sampled, before
any authenticated request is served (so the task is open on the next read by any client,
including MCP and the CLI) and also at startup and every minute. Because it clears the
schedule in the same transaction, a restart repeats nothing. A restored service opens
due tasks only after restore reconciliation (and any clock reconciliation) completes, then
once. An opened task is claimable only when it is otherwise ready: unmet dependencies,
required children, a pending scoped decision or a block hold it as for any open task. The
weekly agent-task limits still apply to an agent-origin task without an admission class
(see *Task origin and admission*): opening takes a place of the limit its `human_delivered`
mark puts it under, unless the task already holds one this week, and when that limit is
spent the task stays planned, `held_by_budget` is true, a `task.schedule_held` event records
it and the digest lists it. The service tries a supervisor-eligible task again when the next
ISO week begins; a human-delivered one waits for a human. A human can release either with an
edit.

**Unparking a task.** `POST /api/v1/projects/{project_id}/tasks/{task_id}/unpark`
with `{"reason"}` (1–4096 bytes) releases an open task the revise limit parks for
agents, so they may claim and revise it again before the 24-hour window lapses. Only a
human may do it: any agent, supervised or integrator credential is refused with 403
(`details.required_actor: "human"`, `details.gate: "unpark"`). A task the limit does not
park now is refused with 409 `task_not_parked`. The service records the time on the task
(`tasks.unparked_at`); agent revises recorded at or before it stop counting toward
`REVISE_LIMIT` and `SERIALIZED_REVISE_CAP`, revises after it count as usual, and the
task's revision and judged fields do not change. The response carries `task_id`,
`unparked`, `unparked_at`, `reason` and the revises that stopped counting
(`cleared_counted_revises_24h`, `cleared_agent_revises_24h`). The same transaction
records a `task.unparked` event (actor, reason and those counts) and the idempotency
receipt. `agent-coordinator unpark --task --reason` and the task page's *Unpark task*
button (shown to a human on a parked task) send the request.

**Human-delivered tasks.** Every task view carries `human_delivered` (default `false`).
`POST /api/v1/projects/{project_id}/tasks` accepts `human_delivered: true` to create a
task a human delivers, and `POST …/tasks/{task_id}/human-delivery` with
`{"expected_revision", "human_delivered", "reason"}` marks or unmarks an existing
open or planned task. The mark does not change the task's revision, its judged
fields or a submission under review. A human may set and clear it; an interactive
agent session may only set it; a supervised or read-only credential may do neither
(403 `operation_not_permitted`, `details.gate` `human_delivery`). Nothing infers the
mark from a title, kind or origin, and existing tasks keep `false`. For a supervised or
read-only (shadow) credential, a marked task has the unmet precondition
`human_delivery_required` (`required_actor: "human"`), so `GET …/next` never offers it
and counts it in `human_queue`, including when a review returns it to ready with
`changes_requested` (`revision_needed`). A supervisor's explicit claim is refused with
403 `human_delivery_required` (`details.required_actor` `human`, `details.gate`
`human_delivery`), and a next-eligible claim skips the task. A human or an
interactive session claims it as usual, and a human completes it in the manager
(`complete-external`, which a CLI agent session cannot call).

**Naming a reviewer.** The submission body of a human-delivered task (see above) may
carry an optional `reviewer: {"principal_id", "session_id"?}`; `session_id` may be
omitted. The submission stores it (`designated_reviewer` on the submission and on its
review activities, with `available` on the activity) and it binds the submission's
`agent_review` or `either_review` activities, including any replacement queued for the
same submission when the review set is reconciled. Only the named principal, and only the
named session when one is given, may claim and decide such an activity. Every other
caller, a supervisor and a human included, has the unmet precondition
`designated_reviewer_required`, so `GET …/next?role=reviewer` never offers it to them,
and their claim or review decision is refused with 403 `designated_reviewer_required`.
Naming only a principal lets any of its sessions claim that has not contributed to the
task, as `contributed()` judges it. That includes the submitter's own principal when the
project sets `allow_subagent_reviews`, so a review subagent registered after the
submission can claim while the submitter's own session is still refused with 409
`reviewer_not_independent`. A submission is refused, and creates nothing, when: the task
is not human-delivered, or the project's review mode queues no `agent_review` or
`either_review` (409 `designated_reviewer_not_allowed`); the principal is unknown, disabled
or not an agent, or the session is unknown, closed or another principal's (409
`designated_reviewer_invalid`); the named session is the submitter's own or has contributed
(409 `reviewer_not_independent`); or the submitter's principal is named without a session
on a project without `allow_subagent_reviews` (409 `designated_reviewer_cannot_claim`).
When the named session closes (or the named principal is disabled) the activity reports
`designated_reviewer_unavailable` with `required_actor: "human"`; a human reopens the
submission through `POST …/workflow/reopen`, and a resubmission without a reviewer goes
to the ordinary review queue. A submission without `reviewer` is unchanged, and so is its
receipt fingerprint.

**Task origin and admission.** `POST /api/v1/projects/{project_id}/tasks` accepts an optional `admission_class`
(`revert`, `fix_target`, `deflake` or `refusal_fix`; anything else is a 400).
Every task view carries `origin` (`human`, `agent` or `service`), `admission_class`
(or null), `held_by_budget` (true while a held task is still planned) and `held_by_limit`
(`human_delivered` or `supervisor_eligible`, the limit that held it; `null` otherwise).

**Weekly limits.** An agent-created task without a class counts against one of two
limits, each per project and ISO week (UTC, Monday through Sunday), counted apart:

| Limit | Tasks | Default | Service setting |
|---|---|---|---|
| `human_delivered` | marked `human_delivered` | 14 | `--human-task-weekly-budget`, `COORDINATOR_HUMAN_TASK_WEEKLY_BUDGET` |
| `supervisor_eligible` | all others | 100 | `--supervisor-task-weekly-budget`, `COORDINATOR_SUPERVISOR_TASK_WEEKLY_BUDGET` |

Each setting is 0 through 10000. The older `--agent-task-weekly-budget`
(`COORDINATOR_AGENT_TASK_WEEKLY_BUDGET`) stands in for whichever of the two has no setting
of its own, so a deployment that sets only it keeps that number as the limit of each kind
(0 still holds every unclassed agent task). The two are counted apart, so such a
deployment can admit up to that number of each.

A task is admitted while its limit has room; otherwise it is created `planned`. The creation
response adds `admission`: `origin`, `admission_class`, `held`, `weekly_budget` (`kind`,
the limit that applies; `limit`; `admitted_this_week`; `week_start`) and, when held,
`reason`, which names the limit. Objectives are tasks and follow the same rule, as
supervisor-eligible. Human-created tasks, tasks with a class and tasks created `planned`
are never held and take no place at creation. Service-created reverts (`revert`) and the
follow-up of a revise that lost to a landed push (`fix_target`) set their class; a re-land
is created planned without one.

**Held tasks.** Once a new ISO week has started, the service admits the supervisor-eligible
tasks held in an earlier week, oldest first, up to that week's limit, at the same times it
opens scheduled tasks (before any authenticated request, at startup and every minute). Each
gets a new revision and a `task.admitted_by_budget` event (the creator as actor,
`opened_by: "service"`, `limit`, `held_at`, `origin` and the revisions). The admission
clears the hold in the same transaction, so a restart admits nothing twice. Those that do
not fit stay held until a later week; raising a limit does not admit them sooner. A held
task with a `not_before` follows its schedule instead (above). A held human-delivered task
stays `planned` until a human edits it to `planned: false`, or gives it a new `not_before`,
which ends the hold and applies the limit again at that time. Clearing the `not_before` of a
held task (`"not_before": null`) ends the hold too, whether the task was held at creation or
when its schedule came due: it stays `planned`, `held_by_budget` is false, and the service
does not admit it at a later week. Cancel or archive a held task that should not run.

**Changing the mark, and agent edits.** A place once taken is not given back. When an agent
session marks an open task `human_delivered`, the task takes a place of the human-delivered
limit, and when a granted agent's edit opens a planned task it takes a place of the limit it
falls under; with no room the change is refused (403, `details.gate` `admission_budget`)
and nothing changes. A task already holding that limit's place this week takes no second
one. Marking a held task leaves it held. A human who
clears the mark of a held task makes it supervisor-eligible, so the rule for those admits it:
at once if it was held in an earlier week and the limit has room. An agent cannot release a held task or set, change
or clear its `not_before` (same gate), and only a human can clear a mark. A human's edit or
mark is never refused by a limit and takes no place.

**Per-project limits.** `GET /api/v1/projects/{project_id}/admission-budget` (any
authenticated reader) returns `week_start` and, under `human_delivered` and
`supervisor_eligible`, the `limit` in force, `admitted_this_week`, the project's `override`
(or `null`) and the `service_limit`. `PUT` on the same path with
`{"human_delivered": 20, "supervisor_eligible": null}` sets the overrides; both fields are
required, `null` uses the service setting, and each value is 0 through 10000. Only a human
may (403 for every agent credential, supervised and integrator ones included). It records a
`project.admission_budget_set` event with the previous values.

A human or the service may set any class. An agent may set `revert`,
`fix_target` or `deflake` only with `admission_evidence` that the service
verifies against its own records of the project: `{"result_id"}` for a landed
integration result (`revert`) or one with a failed check receipt (`fix_target`,
optionally with `check_name`), or `{"report_id"}` for a `fix_target` (`fix_target`)
or `flaky` (`deflake`) integrator report. `refusal_fix` has no such record. An
agent the operator names with `--fix-class-principals`
(`COORDINATOR_FIX_CLASS_PRINCIPALS`, comma-separated; empty by default) may set
any fix class without evidence. For any other agent, a class without matching
evidence gets a 403 `operation_not_permitted` and nothing is created; the same
task without a class is budgeted. Unknown evidence fields are a 400.

The end-to-end canary is exempt. `admission_class` also accepts `canary`, which
only an agent principal named in `--canary-principals` (or
`COORDINATOR_CANARY_PRINCIPALS`, comma-separated; empty by default) may use; any
other creator, human or agent, gets a 403 and nothing is created. A `canary`
task is always admitted, is not counted in `admitted_this_week` and is never
held; task views and the `admission` object report `admission_class: "canary"`.
A canary principal's tasks without the class are budgeted like any agent's.
The digest leaves canary tasks out of every figure below: they are never
stalled tasks, never ready work for the stalled-queue rule, never task progress,
and integrator reports about them are not listed among the human interventions.

`GET /api/v1/projects/{project_id}/digest?hours=N` (default 24, at most 336)
is the attention-budget summary: `proceeded_decisions` (reversible decisions the
service answered with their recommendation in the window; each lists
`affected_task_ids` and `affected_tasks`, the same tasks as `task_id` and `title`),
`pending_reversible_decisions` (with `proceeds_at`), and `hri`, the
human-required interventions: `count`, `stalled_tasks`, `lapsed_activities`,
`stalled_queue`, `parked_tasks` and `items`. Two stall rules exist, and each stall item names the rule that fired in
`rule`. `repeated_attempt_failures` (code `stalled_task`, counted in
`stalled_tasks`): a task is stalled when it is open and its last three attempts
all ended (released, blocked, expired or canceled) without a submission.
`no_progress` (code `stalled_queue`, counted in `stalled_queue`): the project has
ready work (an open, unarchived, unblocked task with its dependencies done, no
live attempt, and not waiting on review or integration) that a supervisor could
claim, and no task progress,
meaning a claim, checkpoint, submission, review decision or integration
authorization or result, for more than N hours. The idle clock starts at the
later of the last progress and the time the oldest ready task became ready (never
before that task's `opened_at`, so a planned task admitted long after creation is not
counted as stalled for the time it was planned), so an empty queue, or one that just
filled, does not count. Three kinds of task are not ready work here, as in `next`:
a `human_delivered` task; a task scoped by a decision that is unanswered, denied,
deferred, expired or stale; and an objective with a required child that is not
done. Once the decision is allowed or the child is done the task counts again.
One continuing stall is
one item, with `ready_tasks`, `idle_hours`, `threshold_hours`,
`last_progress_at` and `stalled_since`; it clears on the next progress. N
defaults to 6 hours and is set with `--stall-hours` or `COORDINATOR_STALL_HOURS`
(1 through 336). `--quiet-hours START-END` or `COORDINATOR_QUIET_HOURS`, in UTC
hours such as `22-07`, removes those hours from the idle clock; they are unset
by default. A workflow activity whose attempt lease lapsed while the activity is still `active` is a
human-required item with code `activity_lease_lapsed` and rule `lease_lapsed` (counted in
`lapsed_activities`): `activity_id`, `activity_kind`, `activity_task_id`, `task_id` (the
subject), `title`, `lease_expired_at`, `target_held` and `publication_intent`. The activity
reads `recovery_required` everywhere it is shown; its integration hold and publication intent
are kept for guarded reconciliation, never released or discarded by the lapse. A task the revise limit parks is a human-required item too, so that
a task agents may no longer claim or revise is not left waiting unseen. Every open,
non-canary task with `REVISE_LIMIT` (3) agent revises not serialized after a landing,
or `SERIALIZED_REVISE_CAP` (6) agent revises of any kind, in the last 24 hours is
listed with code `revise_limit_reached` (counted in `parked_tasks`), `required_actor:
"human"`, `task_id`, `title`, `park_reason` (`subject_parked` or `serialized_cap`),
`revise_count` (the revises that count toward the limit that parks it),
`counted_revises_24h`, `agent_revises_24h`, `parked_at` (when the revise that
reached the limit was made), `oldest_revise_leaves_window_at` (when the oldest
counted revise leaves the 24-hour window) and `unparks_at` (when the task is
released if no further revise is made, or when a human unparks it, see below). The item is computed on demand by the same
rule that refuses agent claims and revises, so it disappears once the task is no
longer parked. Open human-required integrator reports are the other items; each
carries `task_title`, the title of the task its report names (`null` when it names
none). Wherever the digest text mentions a task, the title comes first and the id
follows in parentheses. The digest
also carries `held_agent_tasks` (the project's agent-created tasks a weekly
limit held as planned, oldest first: `task_id`, `title`, `priority`,
`held_at` (the last time a limit held it), `held_by_limit`, `human_delivered` and
`not_before`, which is `null` when the task is not scheduled) and `agent_task_weekly_budget`
(`week_start` and, under `human_delivered` and `supervisor_eligible`, what
`GET …/admission-budget` returns for that limit), and
`last_read_at`, when it was last read (`null` if never).
Reads are recorded in two ways only. A human opening the digest in the dashboard
sends `POST /api/v1/projects/{project_id}/digest/read` (`{}`, an idempotent
mutation; agent credentials get `operation_not_permitted`), and `GET ...digest`
itself never counts as a read. `GET ...digest?ack_link=true` adds `ack_link`:
`url` and `expires_at` of a signed acknowledgement link, valid for 7 days, but
only for a human or for the project's designated digest sender; any other
agent credential gets the digest with `ack_link: null`, because a read silences
the digest-neglect page and agents must not be able to do that. The digest also
reports `digest_sender`, the agent principal id designated for the project
(`null` by default). A human administrator designates or clears it with
`POST /api/v1/projects/{project_id}/digest/sender` (`{"principal_id": "<agent
principal id>"}` or `{"principal_id": null}`, an idempotent mutation; the target
must be an enabled agent principal and agents get `forbidden`), and the host
operator with `agent-coordinator-server designate-digest-sender` (see the
deployment runbook). The
link's token is `<expiry ms>.<minter principal id>.<HMAC-SHA256 of purpose,
project, expiry and minter>` under a key the service generates; it is a bearer
capability for one effect and no credential. A read recorded through it keeps
the minting principal (`digest_reads.minted_by`), and the link stops working
when its minter is no longer a human or the designated sender (it is refused
as `digest_link_invalid`). `GET .../digest/ack?token=` answers a page with an "I read this"
button (so a link preview or mail scanner records nothing), and
`POST .../digest/ack` with the form field `token` records the read. Both need no
other credential, and both refuse a token that is malformed or signed for
another project (`digest_link_invalid`, 400) or past its expiry
(`digest_link_expired`, 410). `POST /api/v1/projects/{project_id}/tasks/{task_id}/paths`
with `{"paths": [...]}` replaces the repository-relative paths (files or
directories, at most 50) a task touches. The integrator records the files of
out-of-band commits without an agent trailer with
`POST /api/v1/projects/{project_id}/integrator/human-ships`
(`{"commit", "files"}`, integrator credentials only), and `next` (implementer)
skips a task whose declared paths equal or contain, or sit inside, a file
recorded in the last 24 hours, counting it under `skipped.path_overlap`. Claims
by explicit task are not affected.

`GET /api/v1/projects/{project_id}/next?role=implementer|reviewer` is a read-only
answer to "what should a launch of this role do now". It walks the same
candidates and preconditions a claim would check and returns at most one
`action` (`claim_task`, `recover_task` or `claim_review`) with an exact `call`
template (method, path and body) and the equivalent CLI command. Recoverable
work comes before new work; reviews are ordered by subject priority and must be
independent of the caller. `caller_steps` lists preconditions the caller clears
itself (acknowledging current instructions); `human_queue` counts inspected
candidates that only a human can unblock, and `skipped` counts every blocking
precondition code seen. For every role, `human_queue_items` lists the project's open integrator
reports that need a human, each with `required_actor: "human"`, the report kind
as `gate`, the report and its resolve `call`. It also lists, after the reports, the project's
open non-canary tasks the revise limit parks, as the digest's `revise_limit_reached`
items below. With no action,
`retry_after_seconds` suggests a poll interval.

`next` accepts two optional, comma-separated exclusion lists that let a caller
hold work back locally without changing it: `exclude_tasks` (role `implementer`)
and `exclude_submissions` (role `reviewer`, matched against the review's
`submission_id`). The filter is applied in the candidate queries, before the
50-candidate window is cut and in the same priority order, so an eligible task
or review behind any number of held candidates is reachable. A list holds at
most 64 distinct ids, each a canonical lowercase UUID, and its value is at most
2,368 bytes; a malformed, empty-element, duplicate or oversized list, a list
for the wrong role, or either list with `role=integrator` is `400
invalid_request`. An id the project does not have, or one that is not a
candidate, is accepted and matches nothing, and an empty value is the same as
omitting the parameter, which keeps the previous behavior exactly. The response
adds `excluded_candidates`: the excluded ids that would otherwise have been
candidates (tasks, or review submissions), in candidate order, at most 50 per
kind of work (the window); it is `[]` when nothing was held back. Exclusions
are read-only and apply to the one call: nothing is stored, no task, review,
dependency, policy or strike changes, and other callers see no difference. They
never grant eligibility: the guarded claim endpoints re-check ownership,
independence, policy, budgets and every precondition for whatever is claimed.
Callers that ignore `excluded_candidates` stay compatible, and a service
without the parameter ignores it, so a caller must still check what it is
offered against its own holds. Read-access credentials may call it, so a shadow supervisor can log
what it would launch without holding write authority.

`GET /api/v1/projects/{project_id}/state-wait` accepts `target_kind=task|activity|job`,
`target_id`, an `after_state_token` returned by task detail/precondition inspection,
activity detail/precondition inspection, or individual job detail, and optional `timeout_seconds` from
1 through 30 (default 15). It polls at 500 ms intervals, releases its database
connection between reads, and returns immediately when the state token changes.
On timeout it returns the latest snapshot with `timed_out: true`. This is an
opt-in long poll for one task `work_status`, workflow activity, or job state; it
does not hold a transaction, reserve resources, or renew ownership. Expected
detection latency is at most about 500 ms plus request/database scheduling.
Tokens from task and activity details include caller-visible eligibility and
unmet-precondition state, so an instruction acknowledgment can wake a task wait
without changing `work_status`. Job tokens use persisted job state and exclude
derived observation age and freshness, so those display values do not wake a
wait by themselves.

`POST /api/v1/projects/{project_id}/claims` accepts exactly one task ID or a
next-eligible selector. For an explicit task, include its expected revision.
For next-eligible work, supply permitted kinds, capabilities, and the policy/
instruction versions read. The server applies the same eligibility checks to
both forms. `mode` is `work` or `recovery`.

```json
{
  "task_id": "task-example",
  "expected_task_revision": 4,
  "mode": "work",
  "policy_revision": 3,
  "instruction_version": "1"
}
```

A successful claim returns the task, attempt ID, ownership generation, server
lease deadline, remaining lease duration sampled before sending the response,
renewal recommendation, and worktree/resource preparation steps. The client
subtracts elapsed monotonic request time and a safety margin from the returned
remaining duration. It does not assume its wall clock matches the service.

A specific competing claim returns 409 with current status and alternatives.
Next-eligible selection with no available work returns 200 with `claim: null`,
structured queue reasons, and a suggested next check. An empty queue is normal.
Retrying a successful claim retrieves its original receipt and current authority
status; it cannot return a different task as a substitute.

CLI equivalents are `tasks list`, `claim --task <id> --revision <n>`, and
`claim --next`, with explicit project binding and JSON output available.

## Deterministic integrator (P4, additive)

A project's human-managed policy carries `integration_owner`: `agent` (default;
agents integrate through the workflow activities above) or `integrator`. Only a
human may change it; omitting it on `PATCH …/policy` keeps the current value.
The integrator authenticates with an agent credential of class `integrator`
(see the operator access contract). That class may call only the routes below,
and only that class may call them, except that any reader may list integrator
reports and only a human resolves one.

- `GET /api/v1/projects/{project_id}/integrator/queue` lists approved code
  subjects in integration whose submission is current and whose judged task
  fields still match the pinned digest, by subject priority and then time in
  integration. Each item carries the candidate revision, tree and ref, the
  reviewed base, the pinned task digest and any results already recorded for it
  (each with `authority_expires_at`, set while its push authority is outstanding,
  so the integrator can observe that result before pinning a newer one);
  the response adds the current required-check roster and `targets`, the
  distinct `{repository_url, target_branch}` pairs the project integrates
  into: the project's configured repository and branch first, then any other
  pair a listed item's submission pinned. The integrator watches every target
  each cycle, with or without queued items. Each item also carries `reverted`:
  `{revert_task_id, result_id, repository_url, target_branch, landing_range}`
  for every result of the project on the item's repository and target branch
  that a revert task (not canceled) targets, so the integrator can refuse a
  no-op (`r` equal to `t0`) whose candidate commits intersect a reverted
  landing, and `revert_task_id`: the subject's own task id when it is a
  revert task in `mechanical` mode (null otherwise), so the integrator
  reports a reproduced check failure of that candidate `not-mechanical`
  rather than revising it. The response adds `reverts`, the revert tasks awaiting a mechanical
  candidate (see Reverts below): `{id, task_id, result_id, r, title, priority,
  repository_url, target_branch, target}`, where `id` is the revert task id
  and `target` is `{submission_id, result_id, original_task_id, r, t0, c,
  landing_range, reason, evidence}`. Each call records the
  integrator heartbeat. Projects still owned by agents answer
  `integration_owned_by_agents`.
- `POST /api/v1/projects/{project_id}/integrator/results` pins one integration
  result `r` (with its tree, the target tip `t0` and tree it was computed on, the
  landing range and the roster read from `t0`) per submission and `t0`. Sending
  the same result again returns the stored one; a different `r` for the same pair
  is `result_conflict`, and a `c` that is not the submission's candidate is
  `candidate_changed`. A new no-op result (`r` equal to `t0`) whose `c` or
  landing range shares a commit with the landing range, on the same
  repository and target branch, of a result a revert task (not canceled)
  targets is refused with `candidate_reverted_in_history`
  (`details.reverted_results` and the shared `details.commits`): re-land
  candidates must be new commits. Results that are not no-ops are unaffected. The roster is
  `{"required_checks":[{"identity","check_name","workflow_path","workflow_blob"}]}`.
- `POST /api/v1/projects/{project_id}/integrator/receipts` records one GitHub
  Actions check run observed on `r` (`head_sha` must equal `r`, otherwise
  `receipt_head_mismatch`). A run attempt is recorded once; a different outcome
  for it is `receipt_conflict`. The response names the deciding run for that
  check and workflow blob: the latest attempt of the latest run.

- `POST /api/v1/projects/{project_id}/integrator/check-progress` with
  `{result_id, head_sha, runs:[{check_name, status, run_id?, run_attempt?,
  started_at?}]}` replaces the result's snapshot of required check runs that are
  still `queued` or `in_progress` (at most 100; completed runs are receipts).
  `head_sha` must equal `r` (`progress_head_mismatch`) and every `check_name`
  must be in the result's roster (`progress_check_not_required`). The snapshot
  and its time feed the `processing` object that task lists and details show for
  a `waiting_integration` task (see the workflow specification); it grants no
  authority, owner or lease, and the integrator posts it best-effort on each poll.
- `POST /api/v1/projects/{project_id}/integrator/push-authority` with
  `{result_id}` authorizes pushing `r`. It refuses `checks_not_passed` (details
  list `pending` and `failed` roster checks) unless every roster check has a
  deciding run with the roster's workflow blob that concluded `success`,
  `skipped` or `neutral` (as a GitHub required check passes); `protected_check_missing`
  when the roster drops a check in the project's workflow policy;
  `stacked_on_unapproved` when the landing range carries commits of another
  task's submission that is neither approved nor integrated; `observation_required`
  while another result of the submission holds authority;
  `integration_target_held` while another integration holds the target;
  `privilege_gate_unresolved` while a `privilege_gate` report on the result
  is open; and `privilege_gate_denied` once a human resolved one with `deny`
  (both name the report as `details.report_id`). A result with no
  `privilege_gate` report, or whose report carries the decision `allow`,
  passes. If an approving reviewer contributed to another task whose commits the landing range
  carries, the approval is voided, a replacement review is queued (that reviewer
  cannot claim it) and the response is `{"granted":false,"refusal":"approver_is_contributor"}`.
  Otherwise it takes the submission's integration hold and returns
  `{granted:true, r, t0, deciding_runs, roster_ids, protected_ids, expires_at}`;
  authority stays outstanding until the next observation.
- `POST /api/v1/projects/{project_id}/integrator/observations` with
  `{result_id, tip, ancestry, evidence}` records what the integrator saw at the
  target; the service cannot reach the Git host, so it trusts this attestation.
  `contained` (r is in the tip) completes the subject and its integration and
  readies dependents (`published`, or `already_contained` when `r` equals `t0`;
  `published_after_reopen` if a human reopened the submission meanwhile); a
  published revert whose reason is `defect` also proposes its re-land task;
  `equal_t0` (`not_published`) and `moved` (`target_moved`, compute a new result
  on the new tip) end the authority and release the hold. Only the result
  holding the submission's push authority can be observed while it is
  outstanding (another result is `observation_required`), and `r` is observed
  `published` only while its result holds authority (otherwise
  `authority_not_issued`). Never infer publication from a push exit code.
  An `equal_t0` observation may add `push_refusal` `{reason, attempts,
  retry_after_seconds}` when the remote refused the push. It is advisory and
  never refuses an observation: it is ignored for any other ancestry, the
  reason is truncated to 1024 characters, `retry_after_seconds` is clamped to
  0 to 86400 and `attempts` to at least 1, and an unusable value is dropped. The
  service stores the reason, the attempt count and the retry time (its own
  clock plus the wait) with the observation (migration `0053`). An integrator
  that omits the field is still accepted.
- `POST /api/v1/projects/{project_id}/integrator/revise` with
  `{submission_id, reason_code, evidence, result_id?, moved_by_result_id?}`
  sends a candidate back to its author; only `conflict`, `check_failed` and
  `reverted_in_history` are accepted, never while push authority is
  outstanding (`observation_required`). `reverted_in_history` sends back a
  candidate whose no-op result `results` refuses with `candidate_reverted_in_history`;
  its `evidence` names the shared commits. The service verifies it: the
  submission's candidate commit, or the landing range of a result recorded
  for it, must share a commit with the landing range, on the same repository
  and target branch, of a result a revert task (not canceled) targets,
  otherwise `not_reverted_in_history`. The integrator sends it instead of
  pinning a no-op result whose candidate commit or landing range meets a
  landing listed in the item's `reverted`, and when `results` refuses with
  `candidate_reverted_in_history`, citing `details.commits`. It counts
  toward the limits below like any integrator revise and never serializes.
  A `conflict` revise may name in `moved_by_result_id` the result whose landing
  moved the target: the newest result the integrator published on that target
  since the candidate's reviewed base. The service resolves it to that
  result's task only when it is a result of this project with a `published`
  observation, and otherwise ignores it. The response carries
  `serialized_after` (a task id, or null), `park_reason` (or null) and, under
  `revise`, the resolved `landing_task_id`. A subject parks for agents (the
  unmet `revise_limit_reached` precondition; agent claims are refused with that
  code) once it has, in the last 24 hours, three agent revises not serialized
  after a landing, or six agent revises of any kind. A revise that leaves the
  subject below the first limit only records the landing. The revise that
  would reach it is serialized when it is a `conflict` citing a landing task
  that no serialized revise of the subject cited in the last 24 hours: the
  subject gains a dependency on the landing task (already satisfied when that
  task is done), the revise applies without counting toward the limit, and
  `serialized_after` names the landing task, so the subject stays claimable.
  Otherwise that revise applies and parks the subject, and `park_reason` says
  why: the reason is not `conflict` (`not_a_conflict`), the landing is missing
  or unresolved (`landing_unknown`), is the subject's own task
  (`landing_is_subject`), is cited by a serialized revise in the window
  (`landing_repeated`, a persistent cycle), or would close a dependency cycle
  (`dependency_cycle`). A revise that reaches the cap of six revises
  reports `serialized_cap`. A revise of a subject that is already parked is
  refused with `details.gate: "revise_limit_reached"` and `details.park_reason`
  (`subject_parked`, or `serialized_cap`). A `check_failed` revise must name
  in `result_id` a result of that submission on which one roster check, under
  the roster's workflow blob, is reproduced: its deciding run concluded
  `failure` or `timed_out`, and at least two of its attempts did. Otherwise
  it is refused with `check_failure_not_reproduced` (details give each roster
  identity's deciding conclusion and failure count under `checks`), or not
  found when the result is not the submission's.
- `POST /api/v1/projects/{project_id}/integrator/reports` with
  `{kind, dedupe_key, task_id?, submission_id?, result_id?, details}` records a
  finding for the digest. `kind` is `privilege_gate`, `flaky`, `fix_target`,
  `unreviewed_landing`, `target_rewritten` or `ruleset_missing`; a
  `privilege_gate` report must name its `result_id`. The first report per kind
  and `dedupe_key` wins: sending it again returns the stored report, whatever
  its `details`, including any resolution (the one exception, a `target_failing`
  report that resolved itself and fails again, is described below). The service sets `requires_human`
  for `privilege_gate`, `target_rewritten` and `ruleset_missing`, and for any
  report whose `details.blocks_subject` is `true` (the integrator sets it on
  `fix_target` reports and on `flaky` reports that leave a subject blocked:
  `no_result`, `rerun_refused` and `ci_not_started`), so a subject never waits
  unseen. The one
  exception is a `fix_target` report for which the service opened its own fix
  task (below): its `requires_human` is `false` while an agent can still do that
  task, and `true` again when it cannot. A
  `reverted_in_history` revise the service refuses with
  `not_reverted_in_history` is a `fix_target` report with `verdict`
  `not_reverted_in_history`, and the integrator skips the subject. A queue item
  whose `reviewed_base` is absent from the integrator's mirror after it fetched
  the candidate, or is not an ancestor of the candidate, can never be
  integrated (both are permanent facts about an immutable submission), so the
  integrator does not prepare it: it posts one `fix_target` report with
  `verdict` `base_missing` or `base_not_ancestor`, `details.reviewed_base`,
  `details.candidate` and `blocks_subject`, keyed `<submission id>:candidate_base`
  so repeated cycles add nothing, and skips the item while it integrates the
  others. It does not revise: no revise reason fits, and the author cannot know
  the real base without a human deciding it. The integrator's cycle log line
  for the item names the cause and both commit IDs. The
  integrator raises `privilege_gate`, failing closed, when any path that
  differs between the target tip and the result lies under `.github/`, is the
  `.github` entry itself, `.gitmodules` or a `CODEOWNERS` file, or is in
  the local-action scope read from the target tip (paths compared ignoring
  letter case). That scope holds the directories named by `uses: ./<dir>` in
  files under `.github/` and in the referenced actions' definitions, the paths a referenced action's `main`, `pre`,
  `post` and local `image` name, and the targets of symbolic links under
  `.github/` or a scope directory. Reading the scope from the target tip is
  safe because every change the result makes under `.github/` is gated
  anyway. A `uses` value the integrator cannot read as a plain path (an
  alias, an escape, an expression) makes the whole repository the scope
  (`unparsed_local_action_reference`), and a gated path that cannot be read
  is `unreadable`. The report lists each gated path with reason codes that
  hint at what changed (for example `adds_secrets`, `removes_permissions`,
  `triggers_changed`, `changed_ci_definition` or `changed_local_action`);
  the codes do not decide the gate. It pushes that result only once
  the report shows `allowed: true`. A result that changes the workflow file of
  any check in its own roster (a path that differs between the target tip and
  the result and equals a roster `workflow_path`, compared exactly, as the
  gate compares them for `required_check_workflow`) gets no `privilege_gate`
  report: the roster binds every check to its workflow file's blob at `t0`, so
  no run of the result can be a deciding run and an allow could never lead to
  a landing. The integrator instead posts one `fix_target` report with
  `verdict` `roster_workflow_changed`, `details.r`, `details.t0`,
  `details.roster_workflows` (each roster workflow path the result changes),
  `blocks_subject` and a `reason`, naming the subject, the submission and the
  result, keyed `<submission id>:roster_workflow` so repeated cycles add
  nothing, and skips the item while it integrates the others. This happens
  whether or not the result also changes other gated paths. The report names
  no `repository_url` or `target_branch`, so it blocks only its own subject,
  and the service opens no fix task for it. Such a change can only land
  outside the integrator: its owner ships it with `scripts/ship.py`, and once
  the target holds it the integrator completes the subject on its own. For the
  exact candidate the result equals the tip and is observed as already
  contained (no push); for a rebased copy the merge of the candidate into the
  new tip changes no path, so neither gate fires and the integrator lands a
  merge commit whose tree equals the tip's. A human resolves the report only
  after that, since resolving it does not unblock the item. If the subject is
  instead revised or stays blocked, a human reopens the submission (or its
  author revises it with `author_withdraw`) and completes the task with
  `complete-external`. The subject's `next_actions` give that route. It raises `ruleset_missing` (once per
  freeze episode, which ends when the rules are back) and `target_rewritten`
  when it freezes a target. Its tip monitor compares each target's tip with
  the tip it recorded last: a tip that does not descend from it is
  `target_rewritten`; a forward move the integrator did not make itself is an
  out-of-band landing. A result's own landing range (the commits from the
  tip `t0` of that result up to its `r`) counts as the integrator's when the
  service granted this integrator push authority for that result; every
  other commit of the move is out-of-band. If any of those
  carries an agent trailer (a `Claude-Session` trailer, or a
  `Co-authored-by` trailer naming Claude or Codex or the address
  `noreply@anthropic.com` or `noreply@openai.com`), it raises
  `unreviewed_landing`, keyed by target, `from` and `to`, with `details`
  `{repository_url, target_branch, from, to, integrator_results, flagged,
  flagged_count, unflagged_count}`; `flagged` lists flagged commits as
  `{sha, subject, trailers}`, cut to fit the details size limit
  (`flagged_count` is the total). The
  report does not block anything; it feeds post-hoc review through the
  digest. Commits without an agent trailer are the user's own work and are
  not reported. Trailer detection is best effort and not a security
  control: a session can strip its trailers, and commits of unknown
  provenance are not detected. When a move has flagged commits, its new tip
  becomes the recorded tip only once the report is stored or refused
  (`409`/`403`); until then the target's items wait
  (`tip_move_unsettled`), so nothing is integrated on that tip, and the next
  cycle reports the whole move from the recorded tip. Flake attribution counts a check's attempts on
  `r` as GitHub does: `success`, `skipped` and `neutral` pass, `failure` and
  `timed_out` fail, and any other conclusion (such as `cancelled`) has no
  result; the latest attempt decides. When it failed for the first time or
  had no result, the integrator reruns that workflow run's failed jobs
  (never a run whose jobs all passed; the GitHub App needs the
  `actions: write` permission) and posts a receipt for every attempt. A pass
  after a failure is a `flaky` report and the result proceeds. A check that two
  reruns of its run leave undecided (its latest attempt has no result, or is
  its only failure), or a rerun request GitHub refuses, is a `flaky` report with `verdict` `no_result` or `rerun_refused`
  and skips the subject; `flaky` reports are keyed by result, check and
  verdict (a refused rerun by result and run). A job CI never started (GitHub
  shows it `failure` with `runner_id` 0 and no steps) has no result, on `r` and
  on the tip: it gets no receipt, the integrator asks for it again with a wait
  that doubles up to two hours and no limit on the count, and skips the subject
  with a `flaky` report, `verdict` `ci_not_started`, whose details carry `r`,
  `x` (only for a job on the tip), `check_name`, `run_id`, `run_attempt`,
  `annotation` (`null` when unread) and `blocks_subject`. The service resolves
  an open `ci_not_started` or `rerun_refused` report when the result is
  integrated or superseded, or when it records a receipt for a newer attempt of
  the report's run (of the report's `check_name`, when it names one). A failure
  is reproduced once
  the deciding attempt and at least one earlier attempt failed; it revises
  the author with `check_failed` only when the same check's latest attempt
  with a result on the target tip passed and started after the check's first
  failure on `r`, and waits while the tip's run is still going. A pass that
  started earlier may predate a change outside the commit (an advisory
  database, a toolchain or runner image), so it does not attribute: the
  integrator reruns that one job on the tip (`POST …/actions/jobs/{job_id}/rerun`,
  at most twice per result; a refusal that only means the run is going waits)
  and waits for the new attempt. When the latest attempt failed, or the tip
  has no result for the check (or its only pass is still stale after the
  reruns or the rerun is refused), the integrator raises `fix_target` with
  `verdict` `target_failing` or `target_unverified` (one per target, tip,
  verdict and check) whose details carry `target_result` (`run_id`,
  `run_attempt`, `conclusion`, `started_at`, `completed_at`, `stale`) and skips
  the subject until the tip moves or the check passes there. A `check_failed`
  revise names the tip's run, attempt and completion time it relied on. A mechanical
  revert's candidate has no author: when its failure is reproduced and passes
  on the tip, the integrator reports the revert `not-mechanical` with reason
  `check_failed` instead of revising it.
- When the service stores a `fix_target` report with `verdict` `target_failing`
  that names its `repository_url`, `target_branch` and `check_name`, it opens
  one task in the same transaction (origin `service`, `admission_class`
  `fix_target`, priority 0, kind `code`) whose description names the check, the
  target revision, the failing run and the report id, and the reply carries its
  `fix_task_id`. A replayed report, or an unfinished (`planned` or `open`)
  fix task for the same repository, target branch and check, opens no task;
  `target_unverified` and every other kind open none.
- A `fix_target` report whose own fix task the service opened (the report named
  by `integrator_fix_tasks.report_id`) reads `requires_human: false` while that
  task can still be done by an agent, and is then left out of the human queue
  (`next`'s `human_queue_items`), the digest's human-required items, the
  dashboard's blocker list and the human-required counts of the autonomy
  telemetry and the autonomy window. The task can be done by an agent while its
  lifecycle is `open` or `done` (a landed fix waits for the check to pass on the
  target), it is not archived, has no `blocked_reason` (the routine one of a submission in
  the completion workflow does not count), and the revise limit does not park it. When it is `planned`, `canceled` or `superseded`, archived,
  blocked, or parked, the report reads `requires_human: true` and enters the
  human queue; when the task becomes workable again the flag follows, because
  the service derives it from the task whenever the report is read. A task
  that has pending scoped decisions still counts as workable here. A
  `fix_target` report for which no task was opened (the report names no
  repository, branch or check, an unfinished task already covered its target,
  the verdict is not `target_failing`) keeps the flag it was stored with.
  Resolving freezes the flag: an automatic resolution stores `false` when the
  service was handling the report at that moment and keeps `true` otherwise; a
  human's resolution leaves the stored flag, so a person's action still counts.
- `POST /api/v1/projects/{project_id}/integrator/reports/{report_id}/target-passed`
  with `{x, run_id, run_attempt, conclusion, started_at}` (integrator only;
  `conclusion` is `success`, `skipped` or `neutral`) resolves an open
  `target_failing` report because its check passed on the target tip `x` in a
  run that started after the report was created (otherwise `pass_not_fresh`),
  with a resolution note naming the run, `resolution_kind` `automatic`, and the
  `requires_human` it was frozen with. In the same transaction the fix task this
  report opened is canceled and archived when it is `planned` or `open`, holds
  no attempt (an expired one awaiting recovery counts as held) and has no review
  or integration in progress; its `task.canceled` event's reason names the
  report and the passing run, and the reply's `closed_fix_task_id` is its id,
  otherwise `null`. A task being worked on is left alone and stays open; if it is
  still unfinished and idle when a new `target_failing` report is stored for the
  same repository, branch and check, it is canceled then and that report opens a
  new one. Another kind or verdict is
  `report_not_resolvable`; a resolved report is `report_already_resolved`.
- A `target_failing` report that resolved automatically is reopened when a report
  with its `dedupe_key` (the same target, tip and check) attests another
  `target_result` run (`run_id`, `run_attempt`) than the one it holds: the check
  failed again on that tip. It keeps its id, takes the new `details`, reads as
  created now and unresolved, records `integrator.report_reopened`, and opens a
  fix task under the rule above (the reply carries `fix_task_id`), unless an
  unfinished one still covers the check, including one left open at the
  resolution. Sending the run it holds, or resending after a human resolved the
  report, changes nothing.
- `POST /api/v1/projects/{project_id}/integrator/exemptions` with
  `{result_id, identity, check_name, r, x, report_id, inputs:[{path, r_blob,
  x_blob}]}` (integrator only) records that a failing check on `r` is exempt
  because its declared inputs are identical in `r` and the target tip `x` while
  the check fails on `x` too. The service refuses it (`exemption_refused`,
  `details.reason`) unless the current roster declares `inputs` for the
  `identity`, `inputs` names exactly those paths with equal blobs (`null` means
  absent) in `r` and `x`, `r` and `x` are the result's `r` and `t0`, the check
  has a reproduced failure on `r`, and `report_id` is an unresolved
  `target_failing` report of the same check and `x` whose attested result is a
  failure. One record per result and check; a replay returns the stored one.
  Push authority repeats every one of those checks and counts the failing check
  as passed only under such a record, listing it as `deciding_runs[].exemption`;
  otherwise `checks_not_passed` names the check under `details.failed` and any
  refused record under `details.exemption_refused`.
- `POST /api/v1/projects/{project_id}/integrator/input-observations` with
  `{repository_url, target_branch, x, roster_revision, checks:[{identity,
  missing:[path]}]}` (integrator only, integrator-owned projects only) reports
  which declared input paths of each roster check do not exist in the tree of the
  target tip `x`, as the integrator's mirror sees it (the service has no
  repository tree read). `x` is a full hexadecimal revision; each `missing` list
  follows the declared-input path rules (plain relative paths, none repeated, at
  most 20 per identity); `checks` names each identity at most once and at most
  100 checks. The service stores one row per project and target: a newer
  observation replaces the older one (an upsert, not a history), and the call
  never changes a roster, an exemption or push authority. It is advisory only.
  `GET …/workflow-policy` returns `input_observations`, each `{repository_url,
  target_branch, x, roster_revision, observed_at, checks}`. An observation whose
  `roster_revision` is older than the policy's `revision` describes an earlier
  roster; clients treat it as not yet checked. The integrator posts only when the
  (target, roster revision, tip, missing set) differs from its process's last
  post, after it watches the targets in a cycle, so a saved roster is observed on
  the integrator's next cycle, not at save time.
- While a subject is in integration and an open `requires_human` report blocks
  it, the task's workflow view (`workflow` in `tasks show`, the workflow route,
  orientation and the console task page) carries `integration_blocked`, else
  `null`: `{report_id, kind, verdict, target_revision, result_revision,
  check_name, repository_url, target_branch, created_at, requires_human,
  fix_task, action}`, from the newest such report. A report the service handles
  with its own fix task still blocks the subject; its `requires_human` is then
  `false`. A report blocks the subject when it names the current
  submission, one of its results, or only the task; a `fix_target` report with
  `blocks_subject` also blocks every subject of the same repository and target
  branch, because the target is what needs fixing (`target_revision` is the
  failing tip, `check_name` the failing check). `next_actions` then holds
  `action` (fix the target, see the report, resolve it) instead of the claim
  guidance (for a `target_failing` report it names the open fix task, which
  `integration_blocked.fix_task` carries as `{task_id, title}` or `null`, and says the
  report resolves itself). `blockers` and `work_status` are unchanged. The field is
  `null` again once the report is resolved or the subject integrates. The same
  `workflow` also carries `integration_exemptions`: the exemptions recorded on the
  current submission's results, each `{exemption_id, identity, check_name, r, x,
  report_id, inputs, result_id, recorded_at, subject_task, target_fix_task}`,
  and the digest lists those of its window as `exempted_landings`.
- `GET /api/v1/projects/{project_id}/integrator/reports` lists a project's
  reports, newest first, for any authenticated reader. `open=true` keeps only
  unresolved ones (every report carries `resolution_kind`: `automatic` when the
  service resolved it from its own records, `human` when a person did, null
  while it is open; a report resolved before the field existed keeps its stored
  `requires_human` and has `human` when its kind is one only a person resolves,
  `automatic` when a `flaky` or `fix_target` report was resolved by an agent
  principal, and null when a `flaky` or `fix_target` report was resolved by a
  human principal, because a person's resolution and an automatic closure made
  inside a person's workflow mutation both record that person); `limit` is 1 to 1000 (default 200); `before=<report_id>`
  continues after that report, and each page's `next_before` is the cursor of
  the following page (null on the last). `task_id=<task_id>` keeps only
  reports about that task. `kind=<kind>` keeps only reports of that kind and
  `check_name`, `repository_url` and `target_branch` keep only reports whose
  details name exactly that check, repository or target branch; every filter
  combines with the others, with `open` and with paging. An unknown `kind`, or
  a `check_name` or `target_branch` over 512 bytes, a `repository_url` over
  2,048 bytes or a `task_id` over 100 bytes, is a 400 `bad_request`. An unknown
  `before` is `not_found`.
- `GET /api/v1/projects/{project_id}/integrator/reports/{report_id}` returns one
  report in the shape of a list item, for any authenticated reader. An unknown
  ID, or a report of another project, is `not_found`. The native
  `integrator-reports list` and `show` commands and the MCP tools
  `coordinator_integrator_reports_list` and `coordinator_integrator_report_get`
  read these two routes; none of them resolves a report.
- `POST /api/v1/projects/{project_id}/integrator/reports/{report_id}/resolve`
  with `{note, decision?}` is human-only (other callers get the
  `integrator_report_resolution` gate) and records `resolution_kind` `human`. A `privilege_gate` report needs
  `decision` `allow` (its result may be pushed; the report then shows
  `allowed: true`) or `deny`; other kinds take no decision. A resolved report
  is `report_already_resolved`.
- Every report carries `bulk_resolvable`: true for an open report that is not a
  `privilege_gate` and is stored with `requires_human=0`. It reads the stored
  column, not the served `requires_human`, which is `false` for an open report
  whose own fix task the service can still finish; such a `fix_target` report
  is stored with `requires_human=1` and is not bulk resolvable.
- `POST /api/v1/projects/{project_id}/integrator/reports/bulk-resolve` with
  `{report_ids, note}` (1 to 100 distinct report IDs, a note of at most 2,000
  bytes) is human-only (other callers get the `integrator_report_resolution`
  gate; an integrator credential is refused by its class scope, since this is
  not an integrator-only operation). In one mutation it resolves every named
  report as a single resolution would (`resolution_kind` `human`, the shared
  note, no decision) and records one `integrator.report_resolved` event per
  report; it returns `{project_id, resolved}` with the resolved reports in
  request order, and a replay with the same idempotency key returns the stored
  result. It is all or nothing: if any report is unknown (another project's
  report is unknown too), already resolved, a `privilege_gate`, or stored with
  `requires_human=1`, the call changes nothing and is a 409
  `reports_not_bulk_resolvable` whose `details.reports` lists each such report
  as `{report_id, reason}` with `reason` one of `unknown`, `already_resolved`,
  `privilege_gate` or `requires_human`. The dashboard's reports page offers a
  checkbox on each `bulk_resolvable` report, for a human only, and one
  "Resolve selected" button with one note dialog.
- The service expires stale flaky reports. A sweep (hourly, and in the same
  shape as the decision-timeout sweep: it waits for a ready service and a safe
  clock) resolves an open `flaky` report that is stored with `requires_human=0`,
  was recorded more than N days ago, and whose `details.check_name` has no
  `flaky` report of any state recorded in the project within the last N days.
  A flaky report the integrator marked as blocking (`no_result`,
  `rerun_refused`, `ci_not_started`) is stored with `requires_human=1` and is never touched. The
  report is resolved with `resolution_kind` `automatic`, `resolved_by` the
  principal that recorded it (the same rule the `resolution_kind` backfill
  uses), a note saying that no newer flaky report for the check was seen in N
  days, and an `integrator.report_expired` event. N defaults to 14 and is set
  with `--flaky-report-expiry-days` or `COORDINATOR_FLAKY_REPORT_EXPIRY_DAYS`
  (0 through 365); 0 disables the sweep.
- `GET /api/v1/projects/{project_id}/next?role=integrator` returns the queue head
  as an `integrate` action (integrator credentials only).

On integrator-owned projects the agent and human integration routes (claiming or
authorizing an integration activity, publication intents, integration results,
finalize, both publication reconciliations) refuse with
`integration_owned_by_integrator` (`details.required_actor` is `integrator`). An
agent revise that arrives while push authority is outstanding is recorded and
answered with `revise_deferred: true`: it applies if the push does not land, and
becomes a follow-up task if it does; for `author_withdraw` the follow-up is a
revert task (priority 0, reason `author_withdraw`, the withdraw request as its
evidence, review required), or the open revert of that result when one exists.
Only a `published` observation creates that revert; after `already_contained`
nothing new landed, and the follow-up is an ordinary task. When a human reopen
superseded the submission meanwhile, the observation resolves the deferred
revise as moot (`revise.resolution` is `moot`): it is neither applied nor
followed up, whether or not the push landed.
A human reopen always applies immediately. Until a project is switched,
nothing in the agent integration path changes.

### Reverts

A revert task undoes one published integration result R. It is an ordinary
`code` task whose task view carries `revert`: `{result_id, submission_id,
original_task_id, r, reason, evidence, review_required, mode, not_mechanical,
rejection, reland_task_id, created_by, created_at, candidates}` (null on other
tasks). `candidates` lists the integrator's attested candidates `{t0,
submission_id, candidate_commit, candidate_tree, attestation, attested_by,
attested_at}`, so reviewers see what they judge. Every task
view also carries `reverted_by`, the id of the newest revert of that task
that is not canceled (or null); the original task stays `done`. No admission
limit applies to reverts.

- `POST /api/v1/projects/{project_id}/reverts` with `{result_id, reason,
  evidence?, note?, priority?}` creates a revert on an integrator-owned
  project. `reason` is `defect`, `author_withdraw`, `audit_rejection` or
  `human`; `priority` defaults to 1. `result_id` must name a result of this
  project (otherwise not found) with a `published` observation whose task is
  `done` (otherwise `result_not_published`). A second revert of a result
  whose revert task is still planned or open is `revert_exists`
  (`details.revert_task_id`); reverting a revert's own result is allowed. A
  human's revert needs no review and records a `revert.escaped_defect_canary`
  event. An agent's revert needs a reason other than `human` (otherwise the
  `revert_without_evidence` human gate) and non-empty `evidence`, text or
  JSON (otherwise `revert_evidence_required`); its candidate needs the
  project's reviews and at least an agent review even when `review_mode` is
  `none`. That review judges the decision to revert and its evidence, not the
  inverse diff. The creator (for an automatic revert, the author whose
  withdraw lost to the push) and every contributor of the reverted task are
  recorded as contributors to the revert, so none of them can review it
  (`reviewer_not_independent`).
- While `mode` is `mechanical` only the integrator produces the candidate:
  claiming or unblocking the task is refused with `revert_awaits_integrator`,
  it is skipped by next-eligible claims, and a revise of its candidate blocks
  it again and returns it to the queue's `reverts`. Apart from the
  integrator's candidate or not-mechanical report, its only exit is canceling
  the task. A revert task follows the task lifecycle rules by its own origin
  (its creator's, or `service` for an automatic revert): an agent session may
  cancel, archive, restore or delete an agent- or service-origin revert under
  the same lifecycle guards as any other task, while a human-origin revert
  needs the human (or `agent_rule_editing` for cancel). A canceled or archived
  revert leaves the integrator's queue and takes no candidate
  (`revert_not_open`), and the original's `reverted_by` no longer names it;
  restoring an archived revert is refused with `revert_exists` while another
  open revert of the result exists. An agent session may cancel or archive
  a revert only when it is independent of the reverted change; otherwise the
  call is refused with `revert_author_conflict` (409) and an independent agent
  or a human must do it. The reverted change is the reverted task and every
  task of a submission in the revert's landing range: a submission whose
  candidate or own landing range shares a commit with the result's
  `landing_range_json`, plus the contributor tasks the result recorded. The
  actor must pass the same contributor checks as a reviewer of that work
  (`workflow::contributed`: no recorded contribution by principal, session or
  shared subagent identity, including checkpoint `contributor_session_ids`)
  and, because a cancel or archive cannot assert an independence level, the
  `distinct_launch` check (`workflow::shares_launch`: no launch shared with a
  contributor, failing closed beyond the 64-hop walk cap); `distinct_host` and
  `distinct_vendor` are not enforced by the service. Humans are unaffected.
  Restore and delete are not covered: restoring an archived revert returns it
  to the integrator's queue and deleting a canceled one only hides a revert
  that is already retired, so neither lets the author suppress the revert. The
  revert task stays
  blocked while it waits for its candidate and is listed under the queue's
  `reverts`. The integrator computes the candidate
  itself on the target's current tip X, in a disposable worktree:
  `git revert -m 1 R` when R is its merge into `t0`, otherwise the landed
  range `t0..R` reverted as one step. It commits with a pinned identity and
  date and the message `Revert "<candidate subject>"` with the trailers
  `Agent-Coordinator-Revert-Task` and `Agent-Coordinator-Reverted-Result`,
  and without the host's global or system Git configuration, so the same X
  and R always give the same commit. A known limit: the target's own
  `.gitattributes`, including merge drivers such as the builtin `union`,
  still apply to the revert (they are reviewed repository content). A clean
  revert is pushed create-only to
  `refs/agent-coordinator/candidates/reverts/<task_id>/<X>` and recorded
  with the candidate route below, `t0` being X. A revert that conflicts on
  X, whose R is not in X's history, or that would change nothing on X is
  reported `not-mechanical` with reason `conflict`, its evidence naming the
  conflicting paths, or saying that R is not in the target history or is
  already undone; the integrator never proposes an empty candidate. A
  refusal of either post (such as `revert_candidate_conflict`) skips the
  revert for that cycle; the next cycle computes it again. The integrator
  works reverts before ordinary items, one revert or item per cycle, and
  skips those of a held target.
- `POST /api/v1/projects/{project_id}/integrator/reverts/{task_id}/candidate`
  with `{t0, candidate_commit, candidate_tree, mechanical: true,
  candidate_ref?}` records that candidate as the revert's code submission,
  created by the integrator with the attestation `mechanical` and based on
  `t0`. The submission enters review (an agent's revert) or integration (a
  human's) and then follows the integrator path above. Sending the same
  commit and tree for the same `t0` again returns the same submission
  (`candidate_submission_id`) while that submission is still the revert's
  candidate in review or integration; once a revise or reopen sent that
  candidate back, the same commit and tree are recorded as a new submission.
  A different candidate for that `t0` is `revert_candidate_conflict`. Other refusals: `revert_not_mechanical`,
  `revert_not_open`, `revert_claimed`, `revert_candidate_exists` (a candidate
  is already in review or integration) and `workflow_policy_required`.
- `POST /api/v1/projects/{project_id}/integrator/reverts/{task_id}/not-mechanical`
  with `{t0, reason, evidence}` (`reason` is `conflict` or `check_failed`)
  reports that the revert cannot be computed mechanically. The service
  supersedes any candidate still in review or integration (refused with
  `observation_required` while its push authority is outstanding) and turns
  the revert into ordinary implementation work: undo the original's
  behaviour while keeping the changes integrated after it, with review
  required. The same `t0` and `reason` again replay; anything else is
  `revert_not_mechanical`. A capped cascade of further reverts is future
  work.
- A review that requests changes on a mechanical revert's candidate rejects
  the decision to revert: the revert task is canceled (a new task
  revision, recorded in its history), its `rejection`
  records the review (`activity_id`, `reviewer_id`, `summary`,
  `rejected_at`), it leaves the queue and the original's `reverted_by` no
  longer names it. A human may create a new revert. A revert converted to
  implementation work is revised like any code change instead.
- When a revert whose reason is `defect` is observed `published`, the
  service creates a planned (not yet admitted) re-land task seeded with the
  original's description, its candidate reference and its acceptance
  criteria, plus the revert evidence as one more criterion; the revert's
  `reland_task_id` names it.

## Supervisor telemetry (cost and canary)

Supervisor hosts report launch cost and end-to-end canary results so the
console can show autonomy health per project. Each host's own files
(`costs.jsonl`, `e2e-canary.jsonl`) stay the durable source; the service stores
only what hosts report, per project, attributed to the reporting principal and
`host`. All paths are under `/api/v1/projects/{project_id}/telemetry`.

- `POST /cost-rows` with `{host, rows}` (1 to 200 rows) records launch cost
  rows. A row is `{row_id, role, harness, model, input_tokens,
  cached_input_tokens, output_tokens, usd, usd_estimated, canary, task_id,
  session_id, attempt_id, occurred_at_ms}`: `role` is `impl` or `rev`, `usd`
  is dollars or null when the launch was unpriced (stored as exact millionths),
  `canary` marks a row of the host's canary project, and `task_id`,
  `session_id` and `attempt_id` are the host's claims, not checked against the
  service's records. Unknown fields are refused.
- Every telemetry route answers `404 project_not_found` with
  `details.project_id` for a project the service does not have, so a host can
  tell a missing project (rows are quarantined, not retried) from a
  coordinator without the route (a 404 with another code, retried).
- `POST /canary-results` with `{host, rows}` records end-to-end canary runs. A
  row is `{row_id, harness, outcome, duration_seconds, detail, task_id,
  served_by, occurred_at_ms}`: `outcome` is `ok`, `failed` or `timeout`, and
  `served_by` is the list of harnesses the host's ledger shows for the task, or
  null.
- Both writes are idempotent twice over. The usual `Idempotency-Key` replays the
  saved reply. Independently, `row_id` (the host's stable identity of one
  ledger row; the supervisor and `e2e-canary.py` use the SHA-256 of the ledger
  line) is unique per project and host, so a retry under a new key, a batch of
  other composition or a re-imported ledger stores each row once; the first
  report of a row wins. The reply is `{project_id, host, kind, accepted,
  duplicates}`. The write, its receipt and one `telemetry.cost_reported` or
  `telemetry.canary_reported` event (host and counts only) commit together.
- Authorization: reporting needs an agent credential with write access, so a
  human session, a read-only credential (shadow and reviewer principals) and the
  integrator credential are refused with `403`; a missing credential is `401`.
  An unknown project is `not_found`. Reads accept any authenticated reader.
- `GET /cost?group_by=task|day&host=&since_ms=&until_ms=&include_canary=&limit=`
  returns the project's launch cost per task (default) or per UTC day, most
  recent group first. Each item has `impl` and `rev` figures `{launches, usd,
  unpriced_launches, estimated_launches, input_tokens, cached_input_tokens,
  output_tokens}`, `total_usd` and `last_at`, plus `task_id` and the task's
  `title` (null for an unknown task) or `day` (`YYYY-MM-DD`). `totals` sums
  every matching row; `truncated` says `limit` (1 to 1000, default 100) cut
  groups off. Rows of a canary project and of budget-exempt (canary) tasks are
  left out unless `include_canary=true`, as the digest leaves them out.
- `GET /canaries?host=&harness=&outcome=&since_ms=&limit=&before=` returns the
  canary history, newest run first (`limit` 1 to 1000, default 100; `before` is
  a result `id` and an unknown one is `not_found`; `next_before` continues),
  and `latest`, the newest result of every host and harness the project has
  seen.
- `POST /caps` with `{host, impl_daily_usd, rev_daily_usd}` records the daily
  spend caps (dollars per 24 hours; 0 means no cap, null means not reported)
  the host enforces per role, replacing that host's earlier report. It follows
  the write rules above (`403` for a human, read-only or integrator
  credential; unknown fields are refused) and emits one
  `telemetry.caps_reported` event. `agentc-supervisor` reports its `[health]`
  caps for each project it serves.
- `GET /autonomy?days=N` (default 14, at most 90) returns the figures the
  console's Autonomy view shows besides cost and canaries, from the service's
  own records, leaving out canary (budget-exempt) tasks as the digest does:
  `finished` (`count`, `by_day`: code or general tasks whose workflow reached
  done); `human_required` (`count`, `by_day`, `per_finished_task`, null when
  nothing finished, and its two sources, `integrator_reports`, human-required
  reports opened in the window, and `parked_subjects`, subjects an integrator
  revise parked; an open `fix_target` report whose own fix task an agent can
  still do is not counted); `parked` (`count` and `items`: the open tasks the revise
  limit holds from agents now, with `agent_revises_24h` and
  `counted_revises_24h`); `reviews` (`submissions_reviewed`,
  `approved_first_pass`, a task's first submission with no change requested;
  `revised`, a submission with a requested change; `disagreements`, a
  submission one reviewer approved and another sent back; `decisions`); and
  `caps`, the latest report of each host; and `scheduled_openings`, the
  planned, scheduled tasks (`not_before` set; not archived, deleted or canary)
  in `not_before`, then id order: `count` (all of them), `within_7_days` (those
  opening after now and no later than seven days from now), `overdue` (those
  whose `not_before` has passed, which a weekly agent-task limit is holding),
  `items` (up to 100, each with `task_id`, `title`, `origin`, `not_before`,
  `not_before_by`, `held_by_budget` and `held_by_limit`) and `truncated`. Stalls have no
  recorded start, so
  they are not part of `human_required`; the digest reports the current ones.
  Reads accept any authenticated reader.
- `GET /autonomy/window?start_ms=&end_ms=` returns exact fixed-window autonomy
  metrics for the half-open interval `[start_ms, end_ms)` in milliseconds since
  the epoch. Both parameters are required. **The start is included and the end is
  excluded**: a record stamped exactly at `start_ms` counts and one stamped
  exactly at `end_ms` does not, so adjacent windows `[a, b)` and `[b, c)` sum to
  `[a, c)`, and `end_ms == start_ms` is an empty window. The window is at most 92
  days wide and must be closed; an `end_ms` after the service's clock is refused
  with `400 window_not_closed`, and a missing, reversed or too wide window with
  `400 invalid_request`. Every section except `current_state` is computed only
  from the window and from records stamped before `end_ms`, so the same
  query returns the same figures whenever it is asked (a retained audit fixture
  reproduces); it never reads the clock. The rolling `GET /autonomy` read is
  unchanged. The reply (`schema: "autonomy-window-v2"`, with
  `window.bounds` `"start inclusive, end exclusive"`) keeps its sources apart:
  - `value`: tasks that reached done in the window (`workflow_subjects.updated_at`
    where the phase is done, plus `task.completed_externally` events for tasks
    not already counted), as `completed` (`count`, `by_origin` human, agent and
    service, `completed_externally`, `by_day`); `human_origin` (`count`,
    `per_day` over the exact window width); and `latency` (`count`,
    `median_seconds`, `p90_seconds`, `max_seconds`, nearest rank). `latency.basis`,
    `all` and `human_origin` keep their v1 meaning, task `created_at` to
    completion, for all tasks and for human-origin ones. `latency.judged` is
    `"ready_to_done"`, the figure to judge by, and three blocks, each
    `{basis, all, human_origin}` of the same figures, report the completions
    counted in `completed`: `ready_to_done` (the task's `opened_at`, when it last
    became ready, to completion; completions with no `opened_at` are left out,
    never back-filled with `created_at`, and counted in `without_opened_at`),
    `created_to_done` (the same figures as `all` and `human_origin`) and
    `first_claim_to_done` (the task's first work attempt created before
    `end_ms` to completion; completions with no such attempt, such as those a
    human completed externally, are left out and counted in `without_claim`). A
    task created planned and opened later has a shorter ready-to-Done than
    created-to-Done; a task created open has equal ones.
  - `direct_push`: coverage over an explicit denominator, the non-canary code
    tasks completed in the window (general tasks and external completions are
    reported separately as not applicable). Each of `integrator_direct_push`
    (integrator observations `published` or `published_after_reopen`),
    `agent_integration_published`, `already_contained_only` and
    `no_publication_evidence` has `count`, `ratio` (null with an empty
    denominator) and its `evidence`. `status` is `partial` while any completed
    task has no publication evidence. Push time is `unavailable`: the service
    records when the integrator or an agent reported the observation, and git
    author or commit timestamps are neither stored nor used as push times.
    Evidence recorded after `end_ms` is ignored.
  - `attention_events`: the project's audit events in the window by the class of
    the credential behind each (`by_class`: `interactive`, `human_session`,
    `supervised`, `integrator`, `job_reporter` and `unclassified`, an agent
    credential with no recorded class, such as an event from before classes were
    recorded), and `by_kind` with each kind's events and distinct records.
    `interventions.events` is the raw count of interactive and human-session
    events, not a count of distinct interventions. `classification.status` is
    `partial` while `unclassified` events exist; `audit_log` gives the earliest
    event and whether it precedes the window start.
  - `integrator_signals`: human-required integrator reports opened in the window.
  - `episodes.stalls`: stall episodes reconstructed from attempt history, three
    or more consecutive attempts of a task that ended without a submission,
    one episode however many nightly digest readings saw it. An episode starts
    when the third attempt ends and ends when an attempt submits; attempts that
    ended at or after `end_ms` count as running. `started_in_window` counts them,
    `items` lists up to 100 (`truncated` says more exist), `carried_in` counts
    those that started earlier and had no submitting attempt before the window
    (a task canceled meanwhile is still counted), and `attempts_without_end_time`
    counts attempts whose end was not recorded. `episodes.parks` lists subjects
    an integrator revise parked, by revise time.
  - `reserved_exclusions`: canary (budget-exempt) tasks are left out of every
    figure above and counted here by section (`completions`, `attention_events`,
    `human_required_reports`, `parked_subjects`, `stall_episodes`). Events are
    attributed to a canary task when their record is the task, or a submission
    or attempt of it.
  - `hri`: the human-required total as recorded attention, never a bare
    success label. `components` lists the sources (interactive and human events,
    human-required reports, parked subjects, stall episodes started). `status` is
    `complete` only when every source was available; otherwise it is `partial`,
    `count` is null, `lower_bound` is what the available sources recorded,
    `outcome` is `unknown` and `unavailable_sources` names each missing source
    (the audit log not reaching the window start, unclassified events, attempts
    without an end time). A complete zero reads `outcome: "none_recorded"`.
  - `current_state`: the only query-time section. `as_of` is the clock, and
    `stalled_tasks` and `parked` are the digest's current views of tasks that
    stalled or are parked now. Do not compare it with the windowed sections.

## Canceling a task

`POST /api/v1/projects/{project_id}/tasks/{id}/cancel` takes
`{"expected_revision", "reason", "replacement_task_id"?}`. It ends an `open` or
`planned` task, including one that waits for review or integration. In that case one
transaction supersedes the current submission, cancels its queued review and
integration activities and their activity tasks (cancel code `task_canceled`, with
the caller's reason as the detail), releases any integration hold and cancels the
task, so neither the task nor an activity is claimable in between. The submission,
its reviews, its candidate ref and the task's events stay readable; `GET
…/tasks/{id}/workflow` reports `work_status` `canceled` and no next action.

A human may always cancel. An agent session may cancel a task whose `origin` is
`agent` or `service`, and a `human`-origin task only when the project delegates
`agent_rule_editing`; it may not cancel a revert of a change that it or its launch
contributed to (`revert_author_conflict`).

A live attempt on the task is refused with 409 `task_attempt_protected`. Review and
integration work refuses with 409 `task_workflow_protected`, and `details.cause`
says why:

| `details.cause` | Meaning |
| --- | --- |
| `activity_claimed` | A review or integration activity is claimed |
| `activity_needs_recovery` | A claimed activity's authority lapsed, or the activity is `recovery_required` |
| `publication_intent` | A publication intent exists that was not reconciled as `not_published` |
| `publication_unknown` | A publication was reported `uncertain` or reconciled as `target_moved` and not settled, or the integrator holds push authority |
| `workflow_activity` | The task named is itself a review or integration activity; cancel the task it belongs to |

As for a reopen, unresolved resource holds or job observations of an earlier attempt
refuse with `attempt_evidence_unresolved`. Archive, restore, delete and
`complete-external` do not close queued work: they still refuse it with
`task_workflow_protected`.

## Attempt operations

All paths below are under `/api/v1/projects/{project_id}`. Attempts have their
own IDs and ownership generation; ownership-dependent input must name the
expected generation. Authorized historical reads/late notes do not require a
live ownership grant. Human review uses browser authentication and CSRF with a
human-owned review attempt; it does not require an agent-token session proof.

| Operation | Endpoint | Required content |
| --- | --- | --- |
| Inspect current work | `GET /attempts/{id}` | Returns current authority and historical outcome |
| Renew | `POST /attempts/{id}/renew` | Generation and health observation; no invented progress |
| Register checkout | `POST /attempts/{id}/checkout` | Workstation, resolved worktree identity, branch, base revision, local path, clean/dirty state |
| Checkpoint | `POST /attempts/{id}/checkpoints` | Generation, summary, current action, next step, blockers, revision/job references |
| Reserve resources | `POST /attempts/{id}/reservations` | Complete requested resource/unit set; grant all or none |
| Delegate reporting | `POST /attempts/{id}/reporters` | Current generation, permitted attempt/job IDs, bounded reporting deadline, client-generated reporter-proof verifier |
| Submit | `POST /attempts/{id}/submit` | Generation, expected task/policy revisions, outcome evidence, handoff, lessons |
| Relinquish | `POST /attempts/{id}/release` | Generation, final checkpoint, ready/blocked disposition and reason |
| Resolve recovery | `POST /attempts/{id}/recovery-resolution` | Generation, inspected evidence, disposition and outstanding holds |
| Add late information | `POST /attempts/{id}/late-notes` | Historical attribution and text/evidence; grants no current authority |

Checkpointing does not implicitly renew ownership. The CLI may explicitly perform
both operations and must report each outcome. This avoids a retry of an old
checkpoint appearing to grant a fresh lease.

A project policy may set `max_attempt_seconds` (0, the default, is no limit;
otherwise 600–604800, changed only by a human). No claim, workflow activity
claim, renewal or job-reporter renewal sets an attempt's lease past its
creation plus that limit, and once the lease already ends at
the limit a renewal is refused with `409 attempt_duration_exceeded`: record a
checkpoint and release with a handoff. Continuation claims that keep the same owner across attempts
are not implemented yet.

A project policy may also set `allow_relayed_human_answers` (default false,
changed only by a human). When true, an agent session may add a `relay` object
(`prompt`, `response`) to `POST .../decisions/{id}/answer` for a
`required_actor=human` decision; the answer is recorded as relayed, as described
in the knowledge contract. Without it the call is refused with
`403 operation_not_permitted`.

Submitting code includes a candidate repository/base/commit/tree identity and
check evidence. Review submission names the immutable reviewed submission and
decision. Integration submission names the target before/after revisions,
publication observation, and verification of the resulting tree. Shared domain
guards reject content that is inappropriate for the task kind or obsolete input.

## Deploy drain status

`GET /api/v1/admin/drain-status` shows what a production deploy drain would refuse
on. It needs a human administrator (browser session); operators and agent
credentials get `403` and an unauthenticated call gets `401`. It is read-only and
advisory: `scripts/drain_check.py`, which reads the database directly, remains the
deploy gate.

The optional query parameters `task`, `attempt`, `job` and `reservation` name the
deploy's own rows and exclude them exactly as the script's flags of the same names
do; an id that is not a valid id, or any other parameter, is `400`. Without them
nothing is excluded.

The seven categories are those of the script, with the same predicates and order,
read in one read transaction so they are one snapshot: `attempts`, `jobs`,
`reservations`, `held_integrations`, `active_integrations`, `recovery_required` and
`publication_intents`. `recovery_required` is `parked`: its rows are listed and
counted but never make `drained` false.

```json
{"generated_at":"2026-10-13T12:30:00.000Z","drained":false,"blocking_count":1,"parked_count":1,
 "categories":[{"name":"jobs","description":"…","parked":false,"count":1,"rows":[
   {"category":"jobs","id":"job-1","ids":{"job":"job-1","attempt":"attempt-1"},"state":"running",
    "project_id":"project-1",
    "holder":{"principal_name":"builder","workstation_id":"ws-1","session_id":"session-1"},
    "started_at":"2026-10-13T11:00:00.000Z","age_seconds":5400}]}]}
```

`id` is the row's primary id (the first id the script prints) and `ids` names both
ids it prints. `holder` comes from the owning attempt's session: the attempt itself,
or the activity task's current attempt for holds, activities and publication
intents; it is `null` when no session is recorded. `started_at` is the attempt's, job's or
reservation's `created_at`, the hold's `acquired_at`, or the activity's or intent's
`created_at`, and `age_seconds` is measured from the service clock at
`generated_at` (never negative). The response carries no task title, description,
evidence, summary or credential. `deploy/agentc/drain-cases.json` holds the cases
that `deploy/agentc/drain-check-test.py` and `crates/server/tests/drain_status.rs`
both assert, so the script and the endpoint report the same rows.

## Jobs, artifacts, knowledge, and decisions

| Surface | Operations and behavior |
| --- | --- |
| Tasks | Create, get/list, revision-checked edit/admit, dependencies, cancel, supersede, human-only `complete-external` for work delivered outside the coordinator; no unrestricted status write |
| Jobs | Register before local launch; append authorized observations; report producer terminal status; inspect without relaunching |
| Artifacts | Explicit bounded upload, authenticated metadata/download, authorized deletion with retained tombstone; external link registration |
| Knowledge | Create/search/get, revision-checked correction and supersession, usefulness feedback, explicit rule adoption under current delegated permission |
| Decisions | Open a scoped question, inspect pending answers, record an answer under the required actor type, preserve the authorization it conveys; reopen with the current scope; a human re-confirms a stale answer in one step (`POST …/decisions/{id}/reconfirm`, offered when the decision view's `reconfirmable` is true) |
| Project policy | Get current/history, revision-checked update under human or delegated agent authority |
| Events | Cursor-based authenticated history, filter by project/task, no credential values |
| Imports | Upload/inspect source, preview mappings/conflicts, then explicitly apply a versioned preview |
| Exports | Generate a snapshot at an identified record/event revision with provenance and generated-file markers |

Job observations have a separate authorized reporter identity and monotonically
increasing observation sequence. They do not require a still-active implementation
lease, but do require current reporter authorization. Late running observations
cannot overwrite a terminal result. Corrections to erroneous terminal reports
are explicit attributed amendments, not silent history replacement.

Task submission may reference only finalized artifacts. Knowledge updates made
independently use revision checks; new lessons included in a task submission are
stored atomically with that submission. Import apply must detect service changes
since its preview rather than overwriting them.

### Decision re-confirmation

`POST /api/v1/projects/{project}/decisions/{id}/reconfirm` is human-only (an agent
caller gets 403 with `required_actor: "human"` and gate `decision_reconfirm`). The
body is `{expected_generation, rationale, conditions_confirmed}`; `rationale` is
required (at most 8192 bytes) and `conditions_confirmed` defaults to false. It opens
generation N+1 at the project's current policy revision and the current revisions of
the same affected tasks, copies environment, conditions and expiry, and records the
previous generation's disposition and answer with the caller as actor. The response is
the decision view with history, and the call emits `decision.reconfirmed`
(`{from_generation, generation}`). Refusals change nothing: 403 for a non-human caller
or an agent-only decision; 409 `generation_conflict`, `decision_expired`,
`decision_unanswered`, `decision_scope_current` (no pin is out of date) or
`policy_hold_conflict`; 400 for an allow without `conditions_confirmed`. A replayed
`Idempotency-Key` returns the stored result. Every decision view carries
`reconfirmable`: true exactly when the route would accept the call from a human with a
correct body. See `knowledge-contract.md`.

### Closing a job whose reporter is gone

`POST /api/v1/projects/{project_id}/jobs/{job_id}/close` with `{reason, evidence}`
(at most 8,192 and 32,768 characters, both required; `Idempotency-Key` required) lets
a human reconcile one registered, running or unknown job whose reporter can no longer
report. An agent caller is refused with the `job_close` human gate; an unknown job is
404; a terminal or already reconciled job is 409 `job_not_live`; and a job with
`reporter.active` true is 409 `job_reporter_active`. Every job view carries
`reporter.active`: true while the reporter can authenticate and the job's last
observation (or, when unobserved, its registration) is at most 90 seconds old. The
close reconciles that job only, ends its reporter's authority, records a `job.closed`
event with the reason and returns the job; sibling jobs and the reservation are
unchanged. A retry with the same key and body replays the receipt. It is allowed
during restore and clock reconciliation.

### Resource reservation trail

`GET /api/v1/resources/{resource_id}/reservations` (any authenticated actor) lists
every reservation that includes the resource, across all projects, newest first
(`created_at` descending, then `id` descending). Query: `limit` (1–200, default 50),
`cursor` (the opaque `next_cursor` of the previous page), and `state=held` to keep
only reservations still holding units (stored state `held`, which includes derived
`recovery_required`). Any other `state` value, a malformed cursor or an out-of-range
`limit` is a 400; an unknown resource is a 404. Each item has the project reservation
shape (`id`, `project_id`, `attempt_id`, `task_id`, `generation`, derived `state`,
`stored_state`, `items`, `created_at`, release and resolution reasons, times and
evidence) plus `project_name` and `task_title`, so a client can open the task in its
own project. The response is `{items, next_cursor}`; `next_cursor` is null on the last
page. It carries no credentials or session proofs. The existing
`reservation_items(resource_id)` index serves the lookup, so no migration is needed.
The dashboard's Resources view uses it for the **History** dialog: one page per open
and per **Load more**, never on a timer.

## CLI behavior and contract checks

Provide JSON input through `--input <file>` or standard input and JSON output
through `--json`. Native PowerShell and Linux-shell examples use the same payload
files. Keep API tokens/session proofs in the protected client configuration or
explicit process environment, not positional command-line arguments or output.

Use exit 0 for success, 2 for invalid input, 3 for authentication/setup required,
4 for denied operations, 5 for state/ownership conflicts, 6 for unsatisfied
requirements, and 7 for temporary transport/service failures. JSON includes the
stable API error code and remedy. The CLI never generates a new mutation key
merely because a response was lost.

Reporter credentials are subordinate to the issuing principal/agent credential.
They permit only the named observations and, when explicitly delegated, bounded
lease renewal. They cannot create sessions or extend their own scope/deadline.
Revoking the parent credential revokes reporters. Attempt expiry stops delegated
renewal; appropriately authorized job observations may continue without
reactivating the expired attempt. Use a separate bearer credential namespace so
reporter credentials cannot be mistaken for full agent API tokens.

Acceptance includes a complete workflow performed once through the CLI and once
through direct HTTP: connect, read instructions, claim, register checkout,
checkpoint/renew, report a job, submit, review, integrate, retrieve lessons.
Exercise lost responses, two-session ownership isolation, revocation, expiry,
stale policy, no-ready-work, and a reviewer who contributed to the candidate.
Every advertised next action and CLI command must match shipped schemas/help.
