# Operating projects and accounts

## Client and service release compatibility

Every service binary exposes its semantic version and embedded source commit,
repository, target, and build cleanliness through `GET /api/v1/info` and the
local `agent-coordinator-server build-info` command. Discovery identifies the
exact compatible CLI source commit, required protocol versions and capabilities,
and supported workstation targets. The full commit, not `0.1.0` alone, separates
different builds that share a semantic version. Release packages include a
`BUILD-IDENTITY.json` manifest and checksums for the CLI and server builds.

Register only packages whose checksum and embedded build identity have been
verified. If no matching package is registered, provide the exact trusted source
repository and commit for a `--locked` build; do not assume `main` matches a
running service. The release workflow rejects dirty or mismatched service/client
identities. Publish client artifacts before deploying a service contract that
requires new capabilities. Agents must rerun the compatibility preflight after
installing an update. The [restartable upgrade instructions](agent-startup.md#cli-fallback-startup)
preserve the old executable for rollback and keep protected credentials and
pending mutation journals in place.

The dashboard uses the same authenticated, revision-checked service operations as
the native client. It does not bypass leases, reviews, completion checks, or
uncertain physical resource holds.

Choose **Documentation** in the main navigation to read the maintained mdBook
hosted by this service. Chapter navigation and book search work on the same
origin. Use your browser's Back button to return to the dashboard. The book
contains public guides, not private tasks or credentials, and is also readable
without signing in at `/documentation/`.

## Accounts and credentials

Sign in with a local human account. Every account can access every project.
Administrators see **Access**, where they can create human accounts, change their
role or enabled state, inspect browser sessions, and issue or rotate agent tokens.
At least one administrator must remain enabled. An access change invalidates all
existing browser sessions for the affected human account.

**Issue credential** requests a `credentials.toml` download containing the new
agent token and this service's origin, and shows the new token once so it can be
copied immediately. Check your browser's downloads; browsers can block automatic
downloads. **Download credentials.toml again** retries the same file without
issuing another credential. **Copy token** reports success only after the browser
clipboard API succeeds. If clipboard access is denied or unavailable, the page
selects the complete token and explains that it must be copied manually with the
browser. The token is not saved in browser storage. Dismissing the token or file
panel, issuing another credential, signing out or leaving the page removes its
in-memory link; it does not delete an already downloaded file.

Install the file in the client's protected credential directory, retaining the
name `credentials.toml` if the browser added a duplicate-file suffix. See
[credential file locations and permissions](CLI.md#project-credential-directories-and-worktrees)
for project-specific locations and Unix/Windows protection requirements. Do not
commit the file to a repository. If the issuance response was lost, a retry cannot
recover its token: revoke the unused credential and issue a replacement with a
new agent name, as the page explains.

**My account** shows your email address and whether it is verified, sets or
changes it (a verification link is mailed automatically), and offers **Resend
verification email** a minute after the last message; a newer link cancels every
older one. It also changes your password and lists your browser sessions. An
administrator enters an email address when adding an operator. A password
change invalidates every browser session for your account. If its response is
lost, sign in with the new password and inspect your account; an old session
cannot retry a password change to regain access. Passwords are never saved in
browser session storage. For uncertain account creation, the request key and
non-secret fields are retained; after a reload, re-enter the original initial
password to retry. If the account's password has since changed, inspect the
existing account instead of reusing its original creation request.

Agent rotation issues a new token for the same agent principal. This preserves
contributor identity for independent-review checks. By default rotation revokes
the old token and its sessions. Choose a staged transition explicitly if the old
token must remain active temporarily. Copy the replacement token while it is
shown; replay returns its identity without its secret. If the token was lost,
rotate the new replacement credential itself. Do not revoke it before rotation.

A person who forgot their password selects **Forgot password?** under **Sign in**
and enters the email address on their account. When that address is verified, the
service mails a link that works once for one hour and opens a page to choose a new
password; the reply is the same for unknown addresses. The reset signs the account
out everywhere. It needs the mail relay configured and a verified address; the
page never says whether an account exists.

To sign in without typing a password, open **My account**, choose **Create a
passkey** and approve the browser's prompt. Afterwards the sign-in page's **Sign in
with a passkey** button signs in with the same prompt, and a browser that created
one offers it when the page opens signed out. A passkey works only at the service's
configured HTTPS origin. **Remove** in **My account** deletes it; the password still
works.

When email recovery is unavailable (no relay, or no verified address), the service
host's local `recover-operator-password` command replaces the password, enables the
existing account, and revokes its browser sessions. It requires an audit reason and
accepts a hidden prompt or standard input for the password. See
[the CLI guide](CLI.md). There is no public enrollment endpoint.

## Project policy and tasks

Open a project's settings with its gear button and select **Project policy** to edit review mode,
recovery mode, integration authorization, agent permission to change binding
rules, lease duration, and binding rules. Record the reason and source for the
change. **Required checks** defines the required check roster and shows a read-only
repository summary. The service derives the identity from the repository URL and
reuses existing bindings. Administrators can open **Advanced repository aliases**
after saving a roster to bind a custom SSH URL to an existing repository identity.
Verify both URLs identify the same repository; shared or historically used bindings
cannot be changed. New policy versions require agents to reread and
acknowledge instructions; existing candidates may require reconciliation.

### Creating a project from an `adopt` link

`agent-coordinator adopt` connects a repository to a project
([CLI guide](CLI.md#adopt-a-repository)). An agent credential cannot create a
project, so when no project matches the repository adopt prints a link of the
form `/#/new-project?name=…&repository_url=…&target_branch=…` and waits.

Opening the link (after sign-in if needed) shows the **Create project** dialog
with those three fields filled in and the notice "Prefilled by a link. Check the
repository URL before creating." Nothing is created until you press **Create
project**; the project is then recorded as created by you, exactly as when you
type the values yourself. Check the repository URL in particular: adopt binds
the repository only to a new project with the same URL, so if you change it,
pass the new project's ID to `agent-coordinator adopt --project ID` instead.

The link only fills the form. A value longer than the field allows (120, 2048
and 255 bytes) or containing a control character is dropped and its field left
empty, and the address is cleared once the dialog opens, so reloading or going
back does not reopen it. Treat a link you did not request like any other
prefilled form: read it before you press the button.

### Weekly agent-task limits

Tasks agents create are limited per project and ISO week (UTC, from Monday), so that
unattended work cannot grow without bound. Human-delivered tasks cost your attention
and have the lower limit (14 by default); tasks a supervisor can claim have a higher one
(100). Human tasks, fixes with a verified class and canary tasks are outside both.

A task over its limit is created planned and listed in the attention digest, which names
the limit. A held supervisor-eligible task needs nothing from you: the service admits it,
oldest first, once a new week has started and the limit has room. A held human-delivered
task waits until you press **Release** (or edit it to admit it). To stop a held task from
ever running, cancel or archive it. An agent can neither release a held task nor change a
limit.

To change the limits for one project, open its settings and choose **Weekly limits**; an
empty field uses the service setting. A new limit applies to tasks created from then on;
tasks already held are looked at again when the next week starts. The service settings are
`COORDINATOR_HUMAN_TASK_WEEKLY_BUDGET` and `COORDINATOR_SUPERVISOR_TASK_WEEKLY_BUDGET`
(0 through 10000).

**Upgrading from the single budget.** If your deployment set only
`COORDINATOR_AGENT_TASK_WEEKLY_BUDGET`, that number now limits each kind, counted apart,
so the project can admit up to that many of each per week. Set
`COORDINATOR_SUPERVISOR_TASK_WEEKLY_BUDGET` to give supervisor-eligible tasks the higher
ceiling. A deployment that set nothing gets 14 and 100. Supervisor-eligible tasks the old
budget already holds are admitted by the new rule too, those from earlier weeks as soon as
the upgraded service starts: before upgrading, cancel or archive any you do not want run.
An agent's human-delivered task that is already held after its schedule came due is no
longer tried again each week: after the upgrade it waits for you. A held task whose
schedule you had cleared stays planned and is no longer listed as held.

### Keeping a task from supervisors

Mark a task you deliver yourself (for example one that needs a host no supervisor can
reach) as human-delivered. `GET …/next` then never offers it to a supervisor, and a
supervisor's claim is refused with `human_delivery_required`, on every revision cycle
including after a review returns it with `changes_requested`. Nothing is inferred from
the title, so existing "Owner:" tasks stay claimable until you mark them. Set the mark
when creating the task (`"human_delivered": true` in the `tasks create` JSON), or on an
existing task:

```sh
agent-coordinator human-delivery --task $TASK --expected-revision 2 --reason "Owner delivers"
```

In the manager, a task's detail page shows a **Human-delivered** badge and a
**Mark human-delivered** button (**Return to supervisors** clears it; only a human can
clear the mark through the API or CLI with `--clear`). You still claim the task from an
interactive CLI session or the manager and finish it with the steps below. An agent session
that marks an open task needs room in the weekly human-delivered limit (see above).

### Completing a task delivered outside the coordinator

A task whose owner landed the change with `scripts/ship.py` (privileged paths such as
`.github/workflows`) has no review or integration to finish. Do not cancel it: that
records the delivered work as `canceled`. First release or recover the owner's
attempt, confirm on the remote that the commit is an ancestor of the target branch
and that every required check succeeded on it, then complete the task as a human in
the manager. Open the task's detail page, signed in with your operator password, and
choose **Complete as delivered externally**. The button appears only for a human
and only while the task is open with no current attempt and no active review or
integration; it is absent for an owned, under-review, integrating, archived or closed
task. The form asks for:

- the **delivered revision**, the full 40 or 64 character commit that contains the change;
- the **target branch**, prefilled with the project's and required to match it;
- **how it was delivered**, for example `Landed by scripts/ship.py`;
- a **result for each required check** on that revision. The form lists every
  identity in the project's check roster, and you tick each one that succeeded; the
  service refuses a missing one with `required_check_missing`. A project with no roster
  asks you to name the checks you confirmed.

A refusal is shown with its code (`task_revision_changed`, `task_attempt_protected`,
`task_workflow_protected`, `task_lifecycle_invalid`, `required_check_missing`,
`target_branch_mismatch`), and the page reloads when the task changed underneath you.

An agent-credentialed CLI session cannot do this: the route needs a human actor, and
only a browser password sign-in is one, so `agent-coordinator request --method post
--path …/complete-external` answers 403 `operation_not_permitted`
(`details.gate` `task_external_completion`). The CLI has no human credential to
present, so use the manager.

The task ends `done` and its history records the revision and check results. The service
records this attestation without verifying it, and agents cannot use it; an ordinary
candidate still goes through review and integration. See the completion contract.

### Connected sessions

Select **Connected sessions** in a project's settings to see which agent
sessions are still working in the project before you run a test, preflight or
cutover. Each card names the principal, the agent (harness, or harness and
subagent name), the workstation, the session ID, when it started, its last
activity, and the attempts it holds (task title and ID, review or integration
kind, and lease expiry, or a **Lease expired** badge when the lease lapsed while
the attempt stayed active and the task needs recovery), or says it holds none. Choose **Active in the last 24
hours** (the default), **Active in the last hour**, or **All open sessions**,
and **Refresh** to re-read the list. The **Host**, **Harness** and **Activity**
(all, holding attempts, idle, or lease expired) selects narrow the loaded cards
without another request and combine with the window; their options come from the
loaded sessions, and a count shows how many of the loaded sessions are shown.
Each card shows its last activity as an absolute time and a relative age, with
the line "No recorded activity for N min" (a record of what the service saw, not
a statement that the session or process stopped), and each held attempt shows
its last heartbeat. Ages are measured when the list was loaded.

Last activity comes from instruction acknowledgments, claims, heartbeats,
progress and checkpoints in this project; reads do not count, so an agent that
only polls looks idle. Daily maintenance closes sessions idle in every project
for longer than 7 days (`COORDINATOR_SESSION_IDLE_DAYS`, 0 disables) unless they
still hold work, so long-gone agents drop off this list. A session holding an active attempt is always listed, even
when its lease has lapsed. Closed
sessions and sessions whose credential was revoked or has expired are not
listed. To quiesce a project, ask the listed agents to checkpoint and release
their attempts (or revoke their credentials), then refresh until the list is
empty or shows only sessions holding no attempts.

### Choosing required checks

The required-check roster is a release gate for that project, not a catalogue of
every platform the repository can build on. The default coordinator roster uses
Linux validation, documentation, and dependency-audit producers; this
repository's `.agent-coordinator/roster.toml` also requires the deploy script
tests (`deploy/agentc/*-test.py`), because every entry in that file is pinned,
not only the service's identities. Native Windows
client coverage is retained in CI but is not a default release-blocking roster
entry. Add a native Windows check when a task changes Windows-specific behavior,
when releasing a Windows package, or when an operator needs that extra assurance.

Finish or reconcile submitted candidates before changing the roster. A ready task
without a submission will use the new roster when it is submitted. A candidate in
review or integration is pinned to its original roster revision, and an active
integration hold must be finished or reconciled before the service permits a
roster change.

### Who a failing required check is blamed on

When a required check fails on a candidate's result and fails again on a rerun,
the integrator decides whether the candidate or the target branch is at fault by
looking at the same check on the target tip. Only a pass on the tip that
**started after the check first failed on the candidate** sends the task back to
its author (`check_failed`). A check can depend on data outside the commit, such
as an advisory database, a toolchain or a runner image, so a pass from before
that data changed proves nothing. When the tip's only pass is older, the
integrator reruns just that check's job on the tip (at most twice per result) and
waits for the new attempt, as it already waits while the tip's run is going. If
the fresh attempt fails, the integrator raises a `fix_target` report with verdict
`target_failing` and skips the task until the tip moves or the check passes there;
the author is not asked to revise. If it passes, the author is asked to revise as
before. If the rerun is refused (for example the App lacks `actions: write`) or
leaves no result, the report's verdict is `target_unverified`.

The `fix_target` report's `target_result` and the `check_failed` evidence name the
tip's run, attempt and completion time that the decision relied on.

### CI did not start the job

GitHub can refuse to start Actions jobs, for example when a payment failed or the
spending limit is reached, or when it can give a job no runner. It then shows the
job as completed with conclusion `failure`, with no runner and no steps, and says
why only in the job's annotation. Such a job says nothing about the commit, so the
integrator does not count it as a failure of the check, on the result or on the
target tip: it never asks an author to revise or raises `target_failing` because
of it, and posts no receipt for it. A job that did start and failed counts as
before.

The task is skipped while its latest job is one of these. The integrator's log
line and block reason read `ci_not_started: CI did not start <check> on R <commit>
(run N attempt M): <annotation>` (or `on target <commit>`), and it raises a
`flaky` report with verdict `ci_not_started`, which requires a human and carries
the annotation. The annotation is left out when it cannot be read (the GitHub App
needs `checks: read`). When you see it, check:

- **Billing:** a failed payment on the account or organization that owns the
  repository.
- **Spending limit:** the Actions budget, and the included minutes of a private
  repository.
- **Runner availability:** that a runner matching the job's `runs-on` labels is
  online and allowed for the repository, and GitHub's status page. A job that is
  still queued for a runner is simply pending and raises nothing.

You do not need to rerun anything. The integrator asks for the job again itself:
at once the first time, then after `unstarted_rerun_wait_seconds` (default 300),
doubling up to two hours, for as long as the job does not start. These reruns do
not count toward the two reruns a check gets for a failure or a missing result.
Once CI runs jobs again the task proceeds at its next request, so allow up to two
hours. The report resolves itself when a later attempt on the result is recorded
or the submission is integrated or superseded; a report about a job on the target
tip resolves only with the submission.

GitHub limits how many times, and for how long after it started, one workflow run
can be rerun. After a very long outage it refuses, which the block reason shows
(`rerun refused: …`; for a result a `rerun_refused` report is raised too). Such a
run needs a new one: the next move of the target tip gives the task a new result,
or a person reopens it.

### A candidate that does not descend from its recorded base

`agent-coordinator submissions code` refuses a candidate whose commit does not
descend from the attempt's registered base (exit `2`, `invalid_client_input`,
before anything is pushed or recorded); the usual cause is a worktree prepared at
an unpushed commit whose work was then squashed onto another parent. If such a
submission still reaches the queue (a client without the check), its base can
never become an ancestor, so the integrator does not retry it. Before preparing an
item it checks that the reviewed base is in its mirror after fetching the
candidate and is an ancestor of the candidate. If not, it posts one `fix_target`
report with verdict `base_missing` or `base_not_ancestor` and `blocks_subject`,
which requires a human and is keyed by the submission so it is raised once however
many cycles pass. It integrates the other queue items in the same cycle, and its
log line for the item reads `base missing: reviewed base <commit> of candidate
<commit> …` or `base not an ancestor: reviewed base <commit> is not an ancestor
of candidate <commit>`. A person decides the real base and has the work
resubmitted from a worktree prepared there. A failed `prepare_integration` that
is not one of these is logged with the operation that failed (`prepare_integration
of candidate … (reviewed base …) on target tip …`, then the failing Git
subcommand and its exit status).

### A change to a required check's own workflow file

The roster binds every required check to its workflow file's blob on the target
tip, so a result that edits that file (for example `.github/workflows/ci.yml`
when the roster's checks run from it) can never get a deciding run, and no
privilege allow could land it. The integrator therefore does not open a
`privilege_gate` decision for it. It posts one `fix_target` report with verdict
`roster_workflow_changed`, listing the changed files in `roster_workflows`, with
`blocks_subject`, keyed by the submission so it is raised once however many
cycles pass, and it integrates the other queue items. Its log line for the item
reads `roster workflow changed: R <commit> changes <paths>; it can only land
outside the integrator (report <id>)`. The dashboard's reports page labels it
**Must ship outside the integrator** and offers no allow or deny. A result that
changes other gated paths but no roster workflow file still gets an ordinary
privilege gate.

To land such a change:

1. Ship the change with `python3 scripts/ship.py` from a clean branch (see
   CONTRIBUTING.md), so its required checks run on the shipped commit. Ship the
   candidate commit itself when `main` has not moved; `ship.py` only
   fast-forwards, so if `main` moved, rebase the change onto it first.
2. Leave the task alone: on its next cycle the integrator completes the subject
   on its own. If you shipped the exact candidate, the target already contains
   it and the integrator observes it as already contained, with no push. If you
   shipped a rebased copy, merging the candidate into the new tip changes no
   path, so neither gate fires and the integrator lands a merge commit whose
   tree equals the target's. Either way the task becomes done as usual.
3. Only then resolve the report, with a note naming the shipped commit. The
   report is keyed by the submission, so resolving it early does not unblock
   anything: the item is still skipped, but its task no longer shows the block.

If the subject is revised (for example the shipped content differs from the
candidate and the merge conflicts) or stays blocked, choose **Reopen for
revision** on the task, or have its author run `agent-coordinator revise
--reason-code author_withdraw`, because `complete-external` refuses a subject
still in review or integration (`task_workflow_protected`). Then choose
**Complete as delivered externally** (see
[Completing a task delivered outside the coordinator](#completing-a-task-delivered-outside-the-coordinator)).
A reopened task is claimable again, so first choose **Mark human-delivered** if
supervisors would otherwise launch it.

### A failing target must not stall every landing

A check can start failing on the target branch with no commit involved: the
dependency audit reads `Cargo.lock`, `.cargo/audit.toml` and a public advisory
database, so a newly published advisory fails it on `main` and then on every
candidate. Two mechanisms keep that from blocking every landing until an owner
pushes a fix.

**The service opens the fix.** When the integrator stores a `fix_target` report
with verdict `target_failing`, the service creates one open task in the same
transaction: origin `service`, admission class `fix_target` (always admitted, not
counted against the weekly budget), priority 0 (ahead of ordinary work), kind
`code`. Its description names the check, the target revision, the failing run and
the report id. A report the service already stored (a deduplicated retry), or an
existing unfinished (`planned` or `open`) fix task for the same repository, target
branch and check, creates no second task; once that task is done or canceled, a
new failure opens a new one. `target_unverified` reports open no task.

**The report resolves itself.** Each cycle the integrator looks at the open
`target_failing` reports. When the same check passes on the target branch's tip in
a run that started **after the report was created**, the service resolves the
report, with a note naming the passing run (`POST …/integrator/reports/{id}/target-passed`).
It then neither blocks subjects nor counts as requiring a human. `target_unverified`
reports and every other report kind keep their human resolution.

**Its fix task closes with it.** If nobody is working on the fix task that report
opened, the service cancels and archives it in the same transaction, with a reason
naming the report and the passing run, so no agent is launched with nothing to fix.
A task with a current attempt, or with a review or integration in progress, is left
to finish. If that work ends without landing, the task stays open: cancel it, or
leave it for the next failure of the same check on that branch. A failure on another
tip cancels it and opens a new fix task; a failure on the same tip keeps it, since it
describes that tip.

**The same tip can fail again.** When the check passes on a tip and a later run of
it fails on that same tip, the integrator's report deduplicates to the resolved one.
The service reopens that report with the new run and opens a new fix task, unless an
unfinished one still covers the check. Sending the run the report already holds
changes nothing.

**Candidates whose audit inputs did not change may land.** A required-check entry
may declare the repository paths that are the check's **only** inputs:

```json
{"identity": "dependency-audit", "version": "…", "environment": "…",
 "inputs": ["Cargo.lock", ".cargo/audit.toml"]}
```

`inputs` is optional and defaults to none; an entry without it behaves exactly as
before. Each path must be a relative file path with `/` separators, with no empty,
`.` or `..` segment, no backslash or control character, and no glob character
(`* ? [ ] { }`; globs are not supported); at most 20 paths, each at most 300
bytes, none repeated. A human sets it with the roster edit
(`PUT …/workflow-policy`), which the dashboard's **Required checks** dialog sends
(one path per line in each entry's **Declared inputs** box; the dialog shows the
saved paths, sends them back unchanged when they are not edited, and shows the
service's reason when it refuses a path). The list must name every repository path
the check reads and nothing else: a path the check reads but the list omits can
let a candidate land on a result that does not apply to it. The `checks list` command and the workflow-policy API
show it, and it is the only place it is read: the repository's
`.agent-coordinator/roster.toml` cannot declare or override it.

When a required check with declared inputs has a reproduced failure on the
candidate's result R, the same check fails on the target tip X in a **fresh**
result (it started after R's first failure of the check; an older failure is
rerun on X first, like an older pass, at most twice per result), and every
declared path has the same blob (or is absent) in R and X, the integrator does not
skip the subject for that check and the integration proceeds. It files the
target's `target_failing` report (which opens the fix task) and records the
**exemption**: the check, R, X, each compared path with its blob id in R and X, and
the id of that report (`POST …/integrator/exemptions`).

The exemption is never applied when a declared input differs between R and X, when
the verdict would be `target_unverified`, when X's result is stale or missing,
when the check declares no inputs, or to any other failing check on R; each of
those is handled as before (a failure that passes on X still revises the author
with `check_failed`). Push authority does not trust the record: it accepts a
failing check only when it verifies, from its own records, that the roster
declares inputs for the check and the record names exactly those paths with equal
blobs, the result's R and tip are the record's, the check has a reproduced failure
on R (the deciding attempt and one more failed), and the record's report is an
unresolved `target_failing` report for the same check and tip whose attested X
result failed. A forged, tampered or stale record (a changed roster, a resolved
report, another tip) is refused with `checks_not_passed`, and
`details.exemption_refused` names why.

**Mistyped input paths are reported, not refused.** The service cannot read the
repository, so a declared path that does not exist is not rejected when the roster
is saved. That matters because an absent path compares equal to an absent path, so
a mistyped entry would silently let a candidate that changes the real input pass
the comparison. Instead, once per cycle after it watches the targets, the
integrator looks up each declared path at every watched target's tip and posts the
absent ones (`POST …/integrator/input-observations`, stored one row per target and
returned as `input_observations` by `GET …/workflow-policy`). It posts again only
when the roster revision, the tip or the absent set changes; a restart posts each
target once more. The **Required checks** dialog shows, under an entry's declared
inputs, a text line beginning "Warning: not found at the tip of <branch>" that
names the absent paths, "All declared paths exist" when none is absent, or "Not yet
checked" when no observation is at the current roster revision. Saving a roster, or
editing the paths in the open dialog, therefore shows "not yet checked" until the
integrator's next cycle observes them: a **one-cycle delay**. The warning never
blocks saving and never changes an exemption; check the path and edit the roster if
it names one that should exist.

An exemption does not bypass the hosting rules: if the target's ruleset requires the
check on the pushed commit, the push is refused, the refusal reason is logged and the
subject backs off. See *Refused pushes, and exempt subjects under a hosting rule that
requires the check* in the workflow specification for the behaviour and the exact
ruleset change that lets such a subject land.

The task view (`workflow.integration_exemptions`, with the open `target_fix_task`;
`integration_blocked.fix_task`) and the digest (`exempted_landings`) show that a
subject landed under an exemption and that the target has an open fix task.

**Accepted risk.** While the target carries a known advisory, unrelated work
whose declared inputs are byte-identical to the target's still lands, so the
target can stay on a known advisory for some hours until the fix task lands. A
candidate that changes any declared input must still pass the check, so it can
neither add dependency risk nor hide a fix. The mechanism is only as sound as the
declaration: list every path the check reads, and nothing else.

**Roster change for `dependency-audit` (owner decision 2026-11-16, applied by the
owner, not by an agent).** Read the live roster (`agent-coordinator checks list`),
note its `revision`, and replace the roster with `PUT …/workflow-policy` and
`{"expected_revision": <revision>, "required_checks": [...]}` where every entry is
unchanged except the `dependency-audit` entry, which gains
`"inputs": ["Cargo.lock", ".cargo/audit.toml"]` and keeps its `identity`,
`version` and `environment`. The repository's `.agent-coordinator/roster.toml`
needs no change. Finish or reconcile any held integration first, as for any
roster change. Until it is applied, no check declares inputs and nothing
changes.

### Durable candidate checkpoints

Before `submissions code` records a candidate, the native client pushes its
exact clean commit to a create-only ref under
`refs/agent-coordinator/candidates/`, fetches that ref into a separate
verification namespace, and checks the commit and tree. The submission records
the saved credential-free repository identity and exact ref. Review and
integration claims fetch and verify that ref before claiming; integration
preparation checks it again before preparing or acquiring a publication intent.
Keep the ref available until the workflow is complete. Remove only the exact
unchanged ref after confirming no review, integration, or recovery work still
needs it.

Legacy code submissions without a ref remain visible as history but are blocked
from review and integration claims. An operator can reopen an eligible
pre-publication candidate for a new revision (agents may revise it with
`reason_code: "candidate_missing"` under `recovery_mode=agent`); the next code submission must
create a verified checkpoint. Do not infer a ref from a commit ID or move an
existing checkpoint ref.

Setup fields offer **Help** on hover, field or help-button focus, and tap. Press
Escape to dismiss the current explanation without closing the form. Help is
associated with its field for assistive technology. Examples explain values;
they do not configure checks. Copy the exact `check_identity`, `check_version`
and `check_environment` from your registered producer configuration. The version
identifies the check definition, not the application release. Saving a roster
neither creates nor runs a producer, and at least one check is required.

Open an unowned task to edit its brief, criteria, priority, prerequisites, and
admission. Planned tasks remain unavailable until admitted, either by you or by a time:
while a task is kept planned, **Open automatically at (not before)** schedules it in your
browser's local time zone, and the service opens it by itself when that time passes, with
no admission or claim, as your admission would. Clear the field to leave the task planned;
this also ends a budget hold, so no new week admits it.
The task's detail page shows the scheduled time beside its created and opened times. An
agent cannot schedule a task you or the service created, and a scheduled task from an
agent still counts against its weekly agent-task limit when it opens (over the limit, a
supervisor-eligible task is held until the next ISO week and a human-delivered one until
you release it). An opened task still waits for its dependencies and
pending decisions. An edit always names
the revision displayed when the form was opened. Refresh and reconsider a stale
form instead of overwriting a newer revision. The service prevents active-work,
workflow, and dependency-cycle bypasses.

Administrators can open **Task-definition editing grants** from project settings
to delegate edits to one named agent principal, or explicitly to the current
`agent` role. The latter applies to every valid agent in the project and should
only be used when that breadth is intended. Agents are denied by default, cannot
create or revoke grants, cannot change policy or review settings through a grant,
and cannot change a task definition after contributing to that task. Grant
creation, revocation, and agent-authored revisions remain auditable.

A saved blocker can be resolved by a human with evidence when the task has no
active or expired attempt. Expired work uses **Inspect for recovery**. Inspect the
saved worktree or Git checkpoint, previous progress, and every still-running or
uncertain job. Unknown producers retain their resource holds until terminal
evidence or explicit human reconciliation. An inspection claim grants only
recovery authority until the inspection is resolved. Renew before the displayed
expiry and release with a handoff when pausing; release does not complete work.
If inspection is incomplete, release as blocked with the reason.

## Keeping a pilot attempt alive with `scripts/pilot_renew.py`

`scripts/pilot_renew.py` is an optional, external observation helper that renews one
attempt you name and checks ownership after every renewal. It is not installed or
started by the service. Run one per attempt, with an existing session, a repository
binding and a claim file kept outside the repository:

```sh
python3 scripts/pilot_renew.py --cli /path/to/agent-coordinator \
  --repo-config /path/to/.agent-coordinator.toml --session pilot-session \
  --claim-config /private/dir/claim.json
```

The claim file is JSON with `attempt`, `generation`, `task`, `session_id` and an
optional `renew_after_seconds` (default 900). The helper never prints it. Tuning
options (`--min-remaining-seconds`, `--read-retry-seconds`, `--read-retry-max-seconds`,
`--startup-read-seconds`, `--lock-file`) are listed by `--help`.

- It first reads the task fresh; then each cycle runs `renew` and reads the task fresh
  again. The renewal receipt is never authority: the read must show the same task,
  attempt, generation and session, state `active`, an expiry no earlier than before,
  and at least `--min-remaining-seconds` of lease left.
- A failed renewal gets one `retry` of the client's saved mutation and key. The helper
  never makes a new key, and never claims, recovers or releases anything.
- A failed fresh read is retried read-only with a doubling delay, but only until the
  lease deadline that the last successful fresh read verified. A changed owner,
  attempt, generation, session or state, or an expired lease, stops it immediately.
- A held producer lock (`<claim file>.lock` by default) refuses a second helper.
- Every terminal stop prints `STOPPED: <reason>; inspect pilot and journal; no new
  claim attempted` to standard output and standard error and exits 1. Diagnostics hold
  only exit codes and service error codes, never client output. After a stop, inspect
  the session's journal before any further mutation; recovery is a separate decision.

## Objectives and history

**Objectives** groups existing tasks under a general task with its own acceptance
criteria. Required children must be done before the objective can be claimed and
completed through its own submission and review. Optional children remain
visible. A task has one optional parent; nested objectives are supported, while
cycles through objectives and prerequisites are rejected. Membership freezes once
objective work begins. This preserves the scope of its later review.

**Browse history** opens complete paginated records for the task and its associated
review and integration activities. Choose attempts, checkpoints, checkouts, jobs,
job observations, resources, artifacts, submissions, reviews, integrations, task
revisions, or events. Expand a record to inspect its full evidence, then load more
records. Pagination preserves an insertion cutoff; mutable operational records
can still change. Start a fresh history query to include records inserted later.
Objective details also provide older membership-history pages.

**Compare revisions**, in the Task brief card, compares two saved revisions of a
task's definition side by side. It opens on the previous and current revisions and
marks each field that differs with the word *Changed*. Acceptance criteria and the
description are shown as line lists labelled *Added*, *Removed* or *Unchanged*. The
revision pickers list the revisions loaded so far (50 per page, oldest first);
**Load more revisions** fetches the next page. Each side of a line comparison is
limited to 2,000 lines, with a visible note when text is cut. Task text is shown
literally, never as HTML. The dialog only reads; it changes nothing.

**Export evidence packet** on the task page downloads the task revision, each acceptance
criterion with its submitted evidence, the candidate revision, tree and ref, review
decisions and findings, the integration result with its check job IDs, and artifact
references with SHA-256, size, availability and retention, as JSON, Markdown, or both.
It reads one page of up to 50 reviews, integrations and artifacts (three history
requests). A kind with more records is flagged as truncated in the packet and on the
page. A task with no submission exports a valid packet that says so. Artifact bytes are
referenced, never embedded; credentials, sessions, reporter and principal identities,
artifact links and request headers are never copied; the packet is capped at 2 MiB.
`scripts/test_evidence_packet.mjs` verifies it in headless Chrome.

See [objective semantics](objective-contract.md), [history pages](history-contract.md),
and [account lifecycle](operator-access-contract.md) for precise API contracts.

## After restoring a backup

Follow the [host backup and restore guide](backup-restore-guide.md) to restore into
a fresh directory and recover an existing administrator. Restored credentials,
passwords, sessions, and ownership are invalidated before the data becomes available.

Open **Access → Restore status** to inspect the captured resource and
integration holds. Use **Open task evidence** to examine the saved work, then
record what you found for every hold. An inspection records evidence; it does not
release a resource or prove that a remote process stopped. Keep uncertain work held.

Record evidence that the previous installation cannot act, and account for work
performed after the snapshot. Once every required inspection and both records
are present, **Resume coordination** enables new claims. Existing holds still
require their normal recovery or reconciliation workflow.

Use **New token for this agent** on a revoked credential row to issue access for
the same agent identity. Start a fresh local harness session, read the current
instructions, and recover expired work after inspection. Preserving the identity
also preserves its contribution history for independent-review checks.
