# Job/worktree milestone integration contract

Status: implemented milestone contract for backlog item 1. At this historical
slice boundary it did not enable task completion, review, integration, or
artifact uploads; those later service features are listed in
[implementation status](implementation-status.md). The service still does not
perform automatic remote execution.

## HTTP interface (successes use the existing envelope)

GET/POST `/api/v1/resources`: globally shared canonical `key`, `capacity` (1–1000),
`description`; creation human-only, uniqueness by key.
PATCH `/api/v1/resources/{r}` (human-only; any of `key`, `capacity`, `description`):
capacity may not drop below the units currently held and a key may not duplicate
another resource's. DELETE `/api/v1/resources/{r}` (human-only) is refused with
`resource_in_use` once any reservation has referenced the resource, so reservation
history stays intact.
GET/POST `/api/v1/projects/{p}/attempts/{a}/reservations`: create
`{generation,items:[{resource_id,units}]}` atomically, one active reservation per
attempt; same resource identity blocks across projects. All-or-none admission.
POST `/api/v1/projects/{p}/reservations/{r}/release` `{generation,reason}`:
The original owner, or the current recovery owner of the same task using its new
generation, may release only when attached jobs have terminal producer results.
POST `.../reservations/{r}/resolve` `{reason,evidence}`: explicit human resolution
of an uncertain physical resource, retaining provenance and affected job history.
POST `/api/v1/projects/{p}/jobs/{j}/close` `{reason (<=8192),evidence (<=32768)}`:
a human closes one registered, running or unknown job whose reporter is gone,
without resolving its reservation. An agent caller gets the `job_close` human
gate. An unknown job is 404; a terminal (`succeeded`, `failed`, `not_started`) or
already reconciled job is 409 `job_not_live`; a job whose reporter is active is 409
`job_reporter_active`. The reporter is active (`job.reporter.active` is true)
while its credential can authenticate (reporter unexpired, credential live,
principal enabled) and the job is fresh: its last observation is at most 90 s old,
or, if never observed, it was registered at most 90 s ago. In one transaction the
close sets `reconciled_at/by/reason/evidence` on that job only (producer state is
not rewritten), lowers the reporter's `expires_at` and `renew_until` to the
current time so later observations are refused, and records a `job.closed` event
carrying the reason. Sibling jobs and the reservation are unchanged: the closed job
stops blocking release, idle-session closure and the drain job rule, and the
reservation's owner can then release it. An identical retry replays its receipt.
The route is allowed during restore and clock reconciliation, like reservation
resolution. The task page offers **Close job** to a human on such a job.
GET `/api/v1/projects/{p}/reservations`: bounded cursor list with derived held /
recovery-required status. Never free holds on observer/lease/session loss.
GET `/api/v1/resources/{r}/reservations`: the same reservations across projects for
one resource, newest first, with `project_name` and `task_title`, a `cursor`/`limit`
page and an optional `state=held` filter (see the API contract).

POST `/api/v1/projects/{p}/attempts/{a}/jobs`:
`{generation,job_id,producer_id,runner_instance_id,workstation_id,label,
source_revision,source_tree,reservation_id,reporter_id,reporter_proof,
renew_for_seconds}`. Job, producer, runner, reservation and reporter IDs are
UUIDs; workstation_id matches the stable name from session registration. reporter_proof is client-generated random
32 bytes encoded hex, persisted before registration. Store only its verifier;
do not store proof in receipt/event. `renew_for_seconds` 0–3600 (0 disables
delegated renewal); observation authorization lasts seven days, independently
of the task lease. Requires an active owned work-mode attempt, registered clean
checkout, matching workstation, and held reservation belonging to the attempt.
Result `{job,reporter:{id,expires_at,renew_until},renew_after_seconds}` never returns
the proof. Job IDs and producer IDs are unique; repeat IDs never mean relaunch.
GET `/api/v1/projects/{p}/jobs[?cursor=...]` and `/jobs/{j}` expose producer state,
last observation/freshness, source identity, reservation, and terminal result.

Reporter bearer namespace: `acr_<reporter UUID>.<proof>`; no agent token or
session headers in a guardian. Only these paths accept that bearer:
GET `/api/v1/reporters/{id}` returns its named job and a `reporter` object with
current renewal/observation authority, `launch_allowed`, and `lease_remaining_ms`
(not its proof). Launch requires a current live work attempt, active parent session
and credential, registered producer, and held reservation. Guardians query this
immediately before spawning and subtract request elapsed time plus a safety margin.
A registration receipt does not provide fresh launch authority. POST `.../{id}/observations`
`{sequence,producer_id,state,pid,process_started_at,exit_code,inputs_unchanged,
summary}` where state is `registered|running|succeeded|failed|unknown|not_started`.
Sequence positive and strictly increasing; duplicate same sequence/body replays,
changed same sequence conflicts, old observations never overwrite newer/terminal.
PID is optional metadata, never sole identity. Terminal observations require
exit_code for succeeded/failed; not_started requires an explicit local failure
before launch; unknown is nonterminal. Observations may continue after attempt
expiry or session closure while parent credential/principal and reporter remain
authorized. Never automatically release a hold from an observation.
POST `.../{id}/renew` `{generation}` caps each renewal extension at renew_until without shortening an
existing lease, and
requires current attempt/generation, active parent session, and live deadline.
A reporter cannot create tasks/sessions, checkpoint, expand scope, or renew its
own window. Normal bearer credentials cannot impersonate reporter requests.

The middleware calls `jobs::ReporterAuth::authenticate(parts,state)` for paths
beginning `/api/v1/reporters/`, before decoding bodies. Its `verify(connection,now)`
returns the parent Actor after checking subordinate/parent authorization. The mutation module
provides `Mutation::begin_reporter(state,auth,headers,operation,input)` with the
same immediate-transaction, receipt/event guarantees and reporter-bound fingerprint.
The coordination module exposes `coordination::{Attempt,owned}` as pub(crate) for service handlers.

The service gates release/ordinary requeue/recovery resolution/checkout changes on
unresolved job/resource evidence, using service helper
`jobs::ensure_attempt_quiescent(connection,project,task_id)` (checks all attempts
of this task for held reservations or nonterminal jobs; descriptive conflict).
Blocked release remains possible and retains holds. Recovery never cancels jobs.

## Native workstations and guardians

CLI prepares a new Git worktree with no automatic reset/stash/cleanup, records
resolved Git-dir identity, branch and full base SHA, and preserves other checkouts.
Persist a local preparation intent before Git worktree creation so retry reconciles
the same path/branch rather than creating a second worktree. Paths with spaces work
on Linux and Windows. Resolve repository identity against configured remote URL;
do not infer a project from a directory basename.

CLI `jobs run` receives a local program/argv JSON file, an attempt/generation,
reservation ID and prepared checkout. Require a clean committed source snapshot
for this milestone. Raw argv/environment/log bytes are not uploaded. Persist
job/producer/runner/reporter identities before registration or local launch.
A guardian subprocess of the installed CLI gets only the scoped reporter token
in a protected job state file. Strip coordinator agent credentials/session env
from guardian and child. It records a durable launch-intent before spawning.
If interrupted after intent, never spawn again; show uncertain/inspect-existing.
An OS file lock serializes guardians, but losing that lock never proves producer
termination. Record PID plus OS process start identity, distinct producer UUID,
and terminal exit journal; PID reuse must never attach to a replacement process.

Jobs inspect/reconnect replays durable
pending observations to the same reporter/job and never launches a producer.
Capture terminal result and input stability even offline; log files are local,
explicit, bounded, and protected. Unknown observation state retains resources.

Supported producer commands run their work in the foreground. The launched
process's exit is evidence about that process, not proof that a detached child,
remote build, or hardware operation ended. A launcher that returns before such
work finishes must not be used as a completion witness; keep the resource held
and inspect/resolve the external work separately. Jobs do not provide OS sandboxing
or physical fencing.

Optional renewal requires an explicitly supplied harness PID captured with its
OS start identity. The guardian stops renewal when that exact harness exits,
authorization expires, or renewal window ends, while job reporting may continue.
No anonymous forever-renewing helper and no automatic agent/task launching.
