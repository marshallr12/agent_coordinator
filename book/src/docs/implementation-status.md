# Implementation status

The foundation, job/worktree evidence, reviewed completion, shared-record,
operator-workflow, backup/restore, Linux operational controls, and MCP are implemented.
Linux release acceptance and the final native Windows/Linux workstation exercise
passed; see the retained evidence below.
The complete release remains
defined by [PLAN.md](../PLAN.md); this document records current behavior.

## Working now

- The [native Windows host design and prototype](windows-host-design.md) defines
  a proposed containment/service architecture and a disposable containment
  prototype (`deploy/agentc/windows-containment-probe.py`). The prototype builds
  and tests a Rust/MSVC fixture inside an AppContainer and a less-privileged
  AppContainer, then runs it as three concurrent launches that attack the host
  and each other, and fails closed on any missing or unexpected result. On the
  one evaluated host a launch running as the owner can open the owner's
  registry `Environment` key, so the single-account gate is **blocked**. In
  role-account mode the owner plants canaries and a separate account launches
  the matrix; that cross-account run **passed** the gate for the proposed
  boundary on 2026-11-09 with one temporary standard account. The owner's
  network policy loss run with the prototype launcher **passed** the same
  day: with every firewall profile disabled, a launch inside the proposed
  boundary was still refused every direct TCP, UDP and DNS attempt. Phase 2
  of the design is complete; the item below records the same test run
  through the Rust launcher in phase 3. Launches of one account share a
  window station. No Windows host is
  admitted, and the prototype cannot issue a host acceptance
  receipt.

- The supervisor reaches the operating system through a
  [host-runtime interface](windows-host-design.md#host-runtime-interface-and-windows-backend)
  (`prepare`, `start`, `observe`, `request_stop`, `terminate`, `recover`,
  `cleanup`). The Linux backend is the previous implementation, moved behind
  it unchanged. A Windows backend reproduces the prototype's launch boundary
  in Rust and is served to a driver by the hidden `agentc-supervisor
  windows-runner` subcommand, which journals each launch before it starts and
  never starts a journaled launch again. The workspace builds on native
  Windows. On the one evaluated host the containment matrix run through that
  backend as the owner's account matched the prototype's single-account
  result. Run as a separate temporary standard account on 2026-11-09, the
  matrix through that backend **passed** the gate for the proposed boundary,
  and a launch stayed refused every direct connection in a baseline network
  round and in one with the firewall profiles disabled. That is the
  [acceptance run](windows-host-design.md#role-account-run-through-the-launcher-2026-11-09)
  of phase 3 of the Windows host. The
  backend does not switch accounts. In that phase it supported no provider
  harness and no supervisor loop, and a stopped firewall service was untested;
  steps 8a, 8d and 8e of phase 8 added or tested those.

- Phase 4a of the Windows host added, in code, a platform-neutral
  [service lifecycle core](windows-host-design.md#phase-4a-service-lifecycle-core-scm-binding-and-the-runner-service)
  (running, stop and preshutdown, the end of admission, a drain to a
  monotonic deadline, termination and a quiescence check), a Service Control
  Manager binding behind the hidden `agentc-supervisor windows-service`
  subcommand, and the role runner served over a named pipe that is created as
  the first instance, rejects remote clients, admits only one configured
  client SID and serves nothing until Windows has confirmed the connected
  client's identity. At start it judges every journaled launch and reclaims
  those that ended; at stop or preshutdown it refuses new launches, asks each
  to stop, terminates the rest at the deadline and reports stopped only after
  the ends Windows confirmed are journaled. **No service was installed,
  started or configured on any machine, and nothing here is machine
  accepted**: boot, logoff, stop, preshutdown, reboot and crash behavior under
  the Service Control Manager is phase 4c's owner-run acceptance, and the
  supervisor's own service loop over the pipe is phase 4b's. The Windows-only
  modules were written without a Windows compiler; their first native build
  and test run, in review on 2026-11-10, found that the pipe could not
  identify any client, which the revision fixed. The supervisor crate's
  tests now pass on native Windows, and the lifecycle core's on Linux too.

- The first part of phase 4b added the supervisor's side of that pipe: a
  [client](windows-host-design.md#phase-4b-first-part-the-supervisors-pipe-client-and-remote-host-runtime)
  that refuses a pipe the configured runner account does not own, and a host
  runtime that drives launches only through typed requests to the runner and
  never takes a failed or unreadable answer for an ended launch. It is
  tested on native Windows in one account.

- The second part of phase 4b added the
  [supervisor's own service role](windows-host-design.md#phase-4b-second-part-the-supervisor-service-the-stand-in-and-the-4c-runbook):
  the existing live loop under the Service Control Manager binding, ending
  through the loop's own drain and recovery. Without a harness, the
  default on Windows, it claims nothing and says why in its
  heartbeat. An acceptance stand-in, off by default, replaces the coordinator
  with a queue directory and a ledger flushed before each effect, and a
  command judges that ledger for a second launch or a release without an
  ended launch.

- Task `76685e6b` changed how the supervisor
  [settles a launch the runner no longer holds](windows-host-design.md#settling-a-launch-the-runner-no-longer-holds),
  after the third 4c run's runner-crash round. It now releases and cleans up
  a launch that a restarted runner reclaimed, and the restarted runner
  removes that launch's directories. A drain that terminated a launch waits
  at most 10 more seconds and otherwise leaves the attempt unreleased for
  recovery, so a service stop ends. A repeated failure is logged once a
  minute, the stand-in judge also reports a started launch that was never
  released or never cleaned up, and the runner reads back its preshutdown
  limit instead of trying to set it. This is tested on native Windows and
  Linux, and the fourth 4c run below ran it under the Service Control
  Manager.

- Phase 4c's [machine run](windows-host-design.md#phase-4c-machine-run-2026-11-11)
  on MiniAir, 2026-11-11, installed both services under their own virtual
  service accounts from an exact recorded build. They started, ran, connected
  over the runner's pipe with the supervisor admitted by SID, and stopped
  cleanly under the Service Control Manager. The run then **stopped at the
  first unknown**: the runner cannot make a launch as a service, because the
  service's logon session already has the window station the launcher insists
  on creating (`station_not_ours`). A refused prepare also leaves its launch
  directories behind. Task `7f6f242d` addresses both. Neither service may set
  its own preshutdown limit, so the runbook now sets it at installation. **No
  lifecycle round was run and nothing is machine accepted.**

- The Windows launcher now
  [takes over a window station](windows-host-design.md#the-station-of-a-runner-that-is-a-service)
  that existed before it ran, as a service's does, once Windows confirms the
  station is the runner's own session's, the runner's process runs in it and
  is alone in that session, and its owner is trusted; it rewrites the access
  list and reads it back. Any other existing station is still refused. This
  is tested on native Windows in a service-like logon session; it first ran
  under the Service Control Manager in the two runs below. A prepare that fails or is refused
  removes the directories it made, and a cleanup reports whether it removed
  anything.

- Phase 4c's [second machine run](windows-host-design.md#phase-4c-second-machine-run-2026-11-12)
  on MiniAir, 2026-11-12, installed both services again from the build that
  carries the take-over, with the preshutdown limit set at installation. The
  runner **still cannot make a launch as a service**: Windows refuses its
  account full access to the window station of its logon session (error 5),
  so the take-over refuses before it checks anything. The refusal left no
  directory behind and the ledger recorded it, which the first run did not
  show. **No lifecycle round was run and nothing is machine accepted.**

- Task `8981c84a` read that station under the Service Control Manager on
  MiniAir, 2026-11-12
  ([record](windows-host-design.md#station-observation-and-step-6-2026-11-12)).
  The runner's own account owns it and may rewrite its access list and
  label, but is not granted four station rights, so only an open with every
  right failed. The launcher now opens an existing station with the rights
  the take-over uses, and a refusal says what Windows shows about the
  station: owner, access list, label, granted rights and the session's other
  processes. With that build **the runner made one launch as a service**:
  prepare, start, exit seen, release and cleanup, with nothing left. The
  service-like test session now makes its station with the observed
  security. The acceptance stand-in waits after a failed prepare instead of
  asking again at every poll, and gives a launch the `LOCALAPPDATA` name
  Windows requires. **One launch is not acceptance**: no second launch, no
  restart into a rewritten station and no lifecycle round has run, and the
  third 4c run is its own task.

- Phase 4c's [third machine run](windows-host-design.md#phase-4c-third-machine-run-2026-11-13)
  on MiniAir, 2026-11-13, installed both services from `main` at `103e640`.
  Step 6 passed three times under the Service Control Manager, including a
  second launch in the same station and a launch after the runner was
  stopped and started. Of the lifecycle rounds, **supervisor stop and
  supervisor crash passed**. Runner stop **cannot run as written**: Windows
  refuses to stop the runner while the supervisor, which depends on it,
  runs (error 1051). **Runner crash failed**: the launch ended and the
  restarted runner reclaimed it, but the supervisor never released the
  attempt and then would not stop, so the removal needed a restart. Child
  crash, logoff, reboot and power loss were not run; task `76685e6b`
  follows. Everything the run created was removed. **Nothing is machine
  accepted.**

- Phase 4c's [fourth machine run](windows-host-design.md#phase-4c-fourth-machine-run-2026-11-14)
  on MiniAir, 2026-11-14, installed both services from `main` at `29d97e9`,
  which holds task `76685e6b`'s change. Step 6 passed three times, and
  **every lifecycle round passed**: supervisor stop, runner stop (redefined
  to expect Windows' refusal, error 1051), supervisor crash, runner crash,
  child crash, logoff, reboot with preshutdown and power loss. After the
  reboot and the power loss both services ran and settled the earlier launch
  before anyone signed in, and no launch was started twice. The reboot round
  passed on its second attempt: in the first, Windows' automatic restart
  sign-on signed the owner in before the services started, and the runbook
  now has it turned off first. Both services, both trees and both service
  profiles were removed. The run covers the acceptance stand-in only, not a
  real coordinator or provider harness.

- Windows phase 5 (task `61fe9ca2`) has
  [observed](windows-host-design.md#native-claude-code-command-paths-2026-11-14)
  how native Claude Code 2.1.325 runs commands and
  [proposes a candidate runner](windows-host-design.md#proposed-candidate-runner).
  Three steps are implemented: a parser of the recorded command form and a
  capability record per host, role, harness and build; pipe admission by
  package SID; and a reviewer launch's candidate launch in the Windows
  runner. On Linux the record gives the answers it gave before. On Windows it
  admits a Claude reviewer only for the recorded build, with only routed
  tools and a ready candidate runner. The phase first closed **blocked**:
  [Git Bash does not start in an AppContainer](windows-host-design.md#git-bash-does-not-start-in-an-appcontainer-2026-11-14).
  Task `d8ae17f5` then found that a pinned busybox-w32 shell
  [starts there](windows-host-design.md#a-posix-shell-that-starts-in-an-appcontainer-2026-11-16)
  and that native Claude Code 2.1.325 accepts it behind a prefix that does
  what the proposed shim does, observed uncontained. With that shell the
  candidate's native tests pass on MiniAir. Task `9cf04a5c` added the
  candidate pipe's threads and the `windows-candidate-shell` shim; a
  harness-shaped command runs through them from a real reviewer launch in a
  native test. A second native test shows a synthetic credential, the
  reviewer's process and pipe, another launch and the runner out of the
  candidate's reach, and the runner refuses to start a launch whose
  candidate runner is broken. In one owner-attended run, native Claude Code
  2.1.326
  [ran inside a contained reviewer launch](windows-host-design.md#native-claude-code-in-a-contained-reviewer-launch-2026-11-17)
  and its Bash command went through the prefix and the shim into the
  candidate. The capability record admits only that build. Step 8d added
  the driver that calls the record; it is off by default.

- Phase 7 step 7a of the Windows host added the installer core:
  `agentc-supervisor windows-host install` registers the services (five
  since step 8b)
  stopped, each under its own virtual account with bounded recovery, a
  preshutdown limit and a required-privileges list, makes the state tree
  with complete access lists, writes a configuration that carries only what
  has no default, and copies the push App's key where only the publication
  account can read it; `windows-host status` reports drift and changes
  nothing. Only what differs is changed, a link or a directory someone else
  owns is refused before anything changes, and every change is journaled.
  The [design](windows-host-design.md#phase-7-steps) records it and the
  [Windows host installation](windows-installation.md) chapter is the
  operator's view. **No Windows host is admitted.** The gap report is step 7d.

- Phase 7 step 7b added `windows-host update`, `rollback` and `uninstall`.
  An update is run by the new release, which must be the SHA-256 and commit
  the owner names; it keeps the installed release beside it, stops the
  services, switches, starts them and checks each, and puts the kept
  release back if a check fails. Every stage is journaled before the next,
  so an interrupted update is finished or undone by the next run, never
  left half applied, and a rolled-back release is not installed again
  unasked. `uninstall` removes the services, both trees (never through a
  link) and the services' account profiles, which Windows often keeps
  loaded until a restart, and leaves WSL alone. With the owner's consent a
  native test ran all three against four throwaway services that Windows
  started; see [step 7b](windows-host-design.md#step-7b-update-rollback-and-uninstall-2026-11-24).

- Phase 7 step 7c ran the installer's owner-attended acceptance on MiniAir
  on 2026-11-24, from a release build of `1f4ecdc`, with the acceptance
  stand-in as the only workload. `install` was idempotent and repaired
  deliberate drift; the installed services ran a launch that both installed
  brokers admitted and whose candidate was pushed; the stop, crash, logoff
  and reboot-without-logon rounds, an update during a launch, a forced
  failed update and a killed one, and the uninstall (its service profiles
  after a restart) all ended as designed, and the machine was left as the
  run found it. This accepts the installer, not a host: no coordinator
  loop or provider harness ran. See
  [step 7c](windows-host-design.md#step-7c-owner-attended-installer-acceptance-on-miniair-2026-11-24).

- Phase 7 step 7d is the host acceptance
  [gap report](windows-host-design.md#step-7d-host-acceptance-gap-report-2026-11-25):
  every row of the Linux parity map and every criterion of the Windows host
  task, classed against the host step 7c installed. None is demonstrated in
  full on the installed host; the rows the installed services did show are
  the installer itself, the services running without WSL, the stand-in
  launch through both brokers and the lifecycle rounds. Phase 7 is complete
  for the installer only. Phase 8, planned as nine human-delivered tasks
  (steps 8a to 8i), holds the real coordinator loop, the role-account
  question, coordinator credentials for launches, a provider harness
  driver, a WFP policy, resource caps and quiet hours, pinned tool profiles
  with a hardened clone and the browser checks, the workspace build inside
  a launch, and the full host acceptance.

- Phase 8 step 8a runs the coordinator loop in the installed Windows
  supervisor service: with `[windows_supervisor.coordinator]` enabled it
  claims, renews, checkpoints and releases a coordinator project's tasks
  through the pinned CLI, as an agent principal of its own whose credential
  and CLI state only the supervisor's account, the system and the
  administrators can open, and has the installed runner launch a fixture
  for each; `windows-host` installs and removes the credential and the CLI.
  On MiniAir the installed services ran it on 2026-11-26 and 27 through
  probe, lifecycle, supervisor-crash, runner-crash, reboot and uninstall
  rounds. The workload of that step was the fixture. See
  [step 8a](windows-host-design.md#step-8a-the-coordinator-loop-on-the-installed-host-2026-11-27).

- Phase 8 step 8h ran the host acceptance rounds on MiniAir from 2026-12-25 to
  27, on a host installed from `f6b3724`, with the real coordinator loop and
  native Claude Code in both roles. It is a **blocker report**: of the
  parity map's 14 rows 1 is demonstrated in full, 2 are met by the owner's
  decisions and 11 are shown in part. Twelve blockers are listed, among them the
  positive control on the reviewer's harness, clipboard and atoms between
  launches of one role, a rename race, the network policy's own effect,
  crashes of the brokers and of the reviewer's runner under a harness launch,
  a network loss or any other interruption during a provider request or a push,
  and a lapsed attempt recovered without a person.
  **No Windows host is admitted**, the host was uninstalled afterwards, and
  the parent task stays incomplete. See
  [step 8h](windows-host-design.md#step-8h-host-acceptance-report-2026-12-27).

- Phase 8 step 8j ran the twelve blockers of step 8h on MiniAir on 2026-12-29, on a
  host installed from `eb4e64b`, with 48 Claude Code launches. Six are shown;
  four are shown but for a named part, one in part, and one was tried with the
  result that the workspace does not build under the default limits. Six defects
  of the host have a task, among them a host that stops claiming until it is
  restarted when a launch ends early in a long network loss. **No Windows host is
  admitted**, the host was uninstalled afterwards, and the parent task stays
  incomplete. See [step 8j](windows-host-design.md#step-8j-the-blockers-of-step-8h-run-2026-12-29).

- Phase 8 step 8k ran what was left of blockers 6, 8 and 9, and the fixes of step
  8j's findings, on MiniAir on 2026-12-31, on a host installed from `1dbb147`, with
  30 Claude Code launches. Blocker 9 is shown, and blocker 6 but for two hook events
  that the owner accepts as not shown, its launch at step 8j's commit only. Of blocker
  8 nineteen cells were left then: twelve with a sign-out, a restart or a power cut, which
  need the owner there, and seven crashes of step 8j that are not shown to have hit an
  open provider request. **No Windows host is
  admitted**, the host is still installed with its services stopped, and the parent
  task stays incomplete. See [step 8k](windows-host-design.md#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31).

- Phase 8 step 8l ran the seven crashes that step 8k had left of blocker 8, on
  the same host on 2027-01-01, with 14 Claude Code launches. Each struck a launch
  that had no tool call open and had written nothing of an answer; for five of them an
  answer had likely reached the machine already. Of the twelve cells with a sign-out, a
  restart or a power cut the owner accepts seven as not shown; the other five are to
  be run with the owner there and had not been run on that day. **No Windows host is
  admitted**, and the parent task stays incomplete. See
  [step 8l](windows-host-design.md#step-8l-the-seven-crashes-at-an-open-request-2027-01-01).

- Reviewer candidate shells accept both flat harness cwd files and the bounded
  `tmp/claude-UID/cwd-ID` layout. The nested directory is recreated inside the
  isolated tmpfs; the host harness directory stays hidden. Invalid paths,
  symlinks and nonregular cwd targets are refused before candidate execution,
  and the host target is checked again before resetting the tracked directory.

- A reviewer launch gets the submission's artifacts. Before it starts, the
  supervisor reads each `artifact_ids` entry with the reviewer principal's
  client (the credential stays in the root-only verdict home), downloads
  uploads into a root-only `<state_dir>/verdict/evidence/<session>` directory
  (size and SHA-256 are checked, then checked again), and copies them without
  following symlinks into `$RUN/evidence/<artifact id>`, never under the
  artifact's display name. `$RUN/evidence/manifest.json` lists every artifact
  with its `status`: `downloaded`, `external_link`, `unavailable` (gone, not
  available, or a size or digest mismatch, with a `reason`) or `over_cap`
  (at most 100 files, 16 MiB each and 64 MiB in total). None of these fails
  the review, and no partial or mismatched file is left. The outer sandbox
  keeps `$RUN` read-only, and `candidate-shell` binds `$RUN/evidence`
  read-only. The prompt names the manifest, and the reviewer contract tells
  reviewers to recompute figures from the artifacts or their own runs. No
  credential or environment variable is added, and cleanup removes the
  staging directory and `$RUN/evidence`. This is source behavior; it has not
  been deployed.

- The integrator has a pre-cutover shadow command and queue view, with host
  setup and local evidence gates described in the [cutover runbook](integrator-cutover.md).
  These are source behavior; the production shadow day, rulesets and ownership
  cutover remain operator work and are not claimed complete.
- Dashboard project settings show the current integration owner and let a human
  change it after an explicit confirmation with a recorded reason; a held
  integration refuses the change. A per-project integrator reports page lists
  reports (open or all, paged) and lets a human resolve one with a note, plus
  allow or deny for a privilege gate. A human can also resolve several
  non-blocking reports at once (`POST …/integrator/reports/bulk-resolve`,
  all or nothing, on reports marked `bulk_resolvable`), and the service
  resolves an open non-blocking flaky report automatically once it is older
  than 14 days (`--flaky-report-expiry-days`, 0 disables) with no newer flaky
  report for its check (`scripts/test_report_housekeeping.mjs` checks the
  reports page in headless Chrome).
  Any reader can also list and show reports through the read-only
  `integrator-reports` CLI commands and the MCP tools
  `coordinator_integrator_reports_list` and `coordinator_integrator_report_get`.
- The integrator does not ask a human to allow a result that changes the
  workflow file of a check in its own roster, which no allow could land (the
  roster binds each check to that file's blob at T0). It posts one `fix_target`
  report per submission with verdict `roster_workflow_changed` and the changed
  paths, skips the item while it integrates the others, and the subject's
  `next_actions` give the route: ship the change with `scripts/ship.py`, after
  which the integrator completes the subject on its own (as already contained
  for the exact candidate, or by landing a merge that changes nothing for a
  rebased copy), with reopen and `complete-external` only if the subject is
  revised or stays blocked instead. The dashboard labels the report
  **Must ship outside the integrator** on the reports page and the task page,
  with no allow or deny (`scripts/test_report_ship_outside.mjs` checks both in
  headless Chrome), and the shadow pass logs it as `WouldShipOutside`.

- A target that fails a required check no longer needs a human to clear every
  landing: the service opens one always-admitted fix task when a `target_failing`
  report is stored, resolves that report itself once the check passes on the
  tip in a later run (the report is not requires-human, and so not a human
  intervention, while that task can still be done by an agent; it becomes
  requires-human when the task is canceled, archived, blocked or parked, and
  every report records in `resolution_kind` whether it was resolved
  automatically or by a person), and a required-check entry may declare its `inputs`, so a
  candidate whose declared inputs equal the target's lands under a recorded,
  independently verified exemption (see the
  [operator guide](operator-guide.md#a-failing-target-must-not-stall-every-landing)).
  No roster entry declares inputs until the owner applies the documented roster
  change, and production deployment is a separate owner-directed step.
  When a report resolves itself, its own fix task is canceled in the same
  transaction unless someone is working on it.

- A required check whose job CI never started (billing, spending limit, no
  runner) is no result for the integrator, not a failure: it revises no author
  and raises no `target_failing` report, asks for the job again at a paced rate
  until it runs, and says so in the block reason and a `ci_not_started` report
  with GitHub's annotation (see the
  [operator guide](operator-guide.md#ci-did-not-start-the-job)). Production
  deployment is a separate owner-directed step.

- When the hosting service refuses the integrator's push (for example a ruleset
  that requires the status check on the pushed commit, which an exemption cannot
  satisfy), the integrator records a bounded, credential-free reason in its
  journal and in the observation's evidence and backs off for that target tip
  and result instead of retrying every cycle. The cause in production was not
  confirmed from push output; the first refusal after deployment records it.
  The observation also carries the reason, attempt count and wait as
  `push_refusal` (stored by migration `0053`), and the task's integration
  status (`processing.last_refused_push`, list and details) and the dashboard's
  integrator activity show the last refused push and the earliest next try. See
  the [workflow specification](workflow-spec.md) for the behaviour and the
  ruleset change the owner would have to make.

- Supervisor hosts report launch cost rows and end-to-end canary results to the
  service per project, idempotently and attributed to the reporting principal and
  host, and the service aggregates them: cost per task and per day (implementer
  and reviewer) and canary history with the latest result per host and harness
  (see the [API contract](api-contract.md#supervisor-telemetry-cost-and-canary)).
  `agentc-supervisor` sends unsent `costs.jsonl` rows after every poll and
  `e2e-canary.py` sends each run's result, with the host files kept as the source
  and unsent rows retried (rows of a project the service reports as
  `project_not_found` are quarantined in `costs.quarantined`, with the reason,
  instead of retried); `agentc-supervisor report-costs` and
  `e2e-canary.py --backfill` import existing files once. The supervisor also
  reports its per-role daily spend caps (`POST .../telemetry/caps`), and
  `agent-coordinator`, `agentc-supervisor` and `agentc-integrator` report their
  build commit in an `X-Coordinator-Client-Build` header that the service records
  per session, for the integrator heartbeat and per supervisor host, and the
  connected-sessions page shows (`client_build`, `integrator`, `supervisor_hosts`;
  see the [API contract](api-contract.md#reported-client-builds)), with a
  read-time `client_build_status` (`matches`, `differs` or `unknown`) per
  session, `service_build` and `differing_sessions`, the same informational
  status on the integrator and supervisor hosts, and a "Client differs from
  service" badge, summary line and client-build filter in the console, and
  `GET .../telemetry/autonomy` counts finished tasks, human-required
  interventions, review outcomes and parked tasks from the service's own
  records, and `GET .../telemetry/autonomy/window` answers the same question for
  an exact `[start_ms, end_ms)` window (start included, end excluded, independent
  of query time; schema `autonomy-window-v2`) with interactive versus supervised and integrator events, reserved canary
  exclusions, historical stall and park episodes, human-origin throughput and
  latency (created, ready and first-claim to Done, judged by ready to Done),
  direct-push coverage with its denominator, and a human-required total
  withheld whenever a source is unavailable. `agent-coordinator autonomy-window
  --start T --end T` prints that read's summary, and with `--json` the complete
  reply as an export. The console's per-project
  **Autonomy** view (opened from the project settings or the summary on each
  project card) shows the rolling figures with the digest, and links every figure
  to the record it comes from. Its **Exact window** card shows the exact-window
  read for two UTC inputs (by default the last seven full UTC days), fetched only
  by **Read window** (**Refresh** reads the same window again; polling never
  does): the window as returned with its bounds, completions by origin and day,
  latency to Done (ready to Done as the judged figure with `without_opened_at`
  and `without_claim` when the reply has it, otherwise created to Done with a
  note that ready to Done is not reported), the human-required count and `hri`
  status, stall and park episodes, and the canary exclusions; a
  `window_not_closed` or `invalid_request` reply shows its message in that card.
  `scripts/test_autonomy_window.mjs` covers it.

- The Autonomy view's canary card shows a host-by-day grid of the last 14 UTC days
  above the latest-per-host table: one row per (host, harness) seen in the fetched
  results or in `latest`, one column per day with the oldest on the left. A cell
  reads OK, Failed (any failed or timed-out run that day, even beside an ok run),
  Missing (no run that day), Not yet (today without a run) or Not loaded (days
  older than the oldest loaded result when the fetch stopped with `next_before`
  still set; never Missing), each with a symbol, text and an accessible name, and
  each row counts its missing and failed days. The page reads
  `telemetry/canaries?since_ms=<00:00Z thirteen days ago>&limit=1000` and follows
  `next_before` with `before=` for at most five pages; the grid and the two tables
  scroll inside the card at narrow widths. The history table still lists the
  first 20 fetched results. `scripts/test_canary_grid.mjs` covers it.

- Standalone `agent-coordinator-mcp` stdio adapter with protected, locked, atomic
  mutation journals and exact retry through the service. Native CLI installation
  is not required for coordination. Direct HTTP hosts still need their own
  verified persistence; see [adapter requirements](mcp-guide.md#standalone-durable-adapter).

- Optional `project_name` in repository bindings selects a protected project
  credential directory independently of worktree location. Legacy bindings keep
  shared lookup; explicit selection fails closed and environment precedence remains.
- Human-controlled `allow_subagent_reviews` permits registered non-contributing
  project subagents to review parent work. Durable identity survives new sessions;
  helper contribution checkpoints preserve exclusion. Default principal independence
  and human reviews remain enforced. This is trusted harness identity, not proof
  of independent reasoning. See [configuration and examples](CLI.md).

- Anonymous `/api/v1/info` serves the versioned, OS-independent
  [agent startup guide](agent-startup.md), including MCP-first connection selection, credential discovery, native
  fallback, automatic task claiming, recovery, and review requirements.
  Missing CLI does not block MCP coordination. Native `session adopt-mcp` verifies
  and saves the same quiescent MCP session for local operations, without claiming
  or renewing work. The short repository bootstrap needs no backlog file. Public discovery contains
  no private project state; authenticated orientation and tasks remain authoritative.

- A Google Cloud installation at [agents.sithbit.com](https://agents.sithbit.com)
  uses an e2-micro in South Carolina, persistent SQLite storage, Caddy HTTPS,
  Cloudflare's IPv6 proxy, and verified hourly off-server backups. Public sign-in,
  CSRF protection, restart, and an initial independent restore were exercised.
  See [deployment details](deploy-gcp-e2-micro.md) and the live handoff for exact
  package identities, free-tier limits, and capacity/recovery scope. No repository
  is automatically bound and no agent is automatically enrolled.

- Authenticated stateless Streamable HTTP at `/mcp` with 62 typed tools routed
  through the existing REST authorization and mutation checks. A protected native
  launcher shares the exact saved harness identity with a trusted foreground MCP
  client and its native CLI children. See the [MCP guide](mcp-guide.md).

- Axum HTTP service with embedded vanilla JavaScript/CSS dashboard; SQLite WAL,
  foreign keys, migrations, transactional event records and mutation receipts.
- The dashboard refreshes in place: polls, reloads and finished mutations patch
  only the nodes whose data changed and keep focus, selection, open disclosures
  and scroll position; polling pauses in a hidden tab, behind a dialog and during
  a pending mutation. See [Web UI refresh behavior](web-ui-refresh.md).
- A human operator can archive a project from its settings page or with
  `agent-coordinator projects archive`, and restore it from the Archived projects
  view or `projects restore`. Archived projects leave the project list, keep their
  records and refuse new claims, tasks and policy changes until restored.
- Each main dashboard view has an address (`#/projects/<id>/tasks`, `/completed`,
  `/archived`, `/task/<task id>`, `/settings`, `/reports`, `/sessions`, `/digest`,
  `/autonomy`, and `#/archived-projects`, `#/shared`, `#/resources`, `#/admin`), so the browser's Back
  and Forward buttons walk the views visited and a link opens its view after
  sign-in. Open dialogs are not part of the address. See
  [Web UI refresh behavior](web-ui-refresh.md#address-history).
- The task queue and Completed tasks views filter by Kind, Origin and Delivery
  mode together with Status and search, in the browser over the loaded list. See
  [Web UI refresh behavior](web-ui-refresh.md#task-filters).
- Local administrator initialization and password sign-in; Argon2id hashes,
  protected browser cookies, origin/CSRF checks, bounded login attempts, and
  human-admin issuance/revocation of separately named agent credentials.
- Multiple projects visible to every authenticated principal. Human operators
  create projects and control delegation. Agents create tasks and can change
  project rules when explicitly delegated; they cannot grant themselves permissions.
- Tasks with acceptance criteria, priorities, immutable definition revisions,
  planned/open lifecycle, same-project prerequisites and cycle rejection.
  Listings are observations. A transactional claim is the only ownership grant.
- Read-only precondition inspection for task, review, and integration claims.
  Task and orientation workflow subjects surface known blockers, including
  reviewer independence, changed task requirements (reopen or agent revise), and a local Git
  merge-preflight hint. An authenticated bounded long poll waits up to 30 seconds
  for one task status or workflow activity state token, checking at 500 ms
  intervals without holding a database transaction or renewing work. The service
  cannot inspect remote Git state or determine merge conflicts.
- Separate harness sessions with random persisted proofs bound to the issuing
  credential. One current attempt per task, monotonic ownership generations,
  renewable deadlines, separate heartbeat/progress timestamps, and revocation
  checks after acquiring the database writer lock.
- Checkpoints and release handoffs; release requeues or blocks a task and never
  marks it complete. Expired/revoked ownership requires a recovery claim and an
  explicit saved-work/job inspection record. A project can restrict recovery to
  humans. The human can resolve and release inspected work for an agent to claim.
- Clean-checkout registration with workstation/identity conflict checks and
  readable checkout metadata. Each implementation attempt should use its own
  worktree. The service records client attestations; it does not inspect a remote
  filesystem or execute Git itself.
- Task queue and Completed sorting in the dashboard: a **Sort** select (Priority
  then oldest, Oldest first, Newest first, Longest ready, Most recent progress,
  Least recent progress, Next scheduled opening) orders the whole filtered list client-side, with the
  task id as the final tie-break and tasks without progress last for the progress
  sorts. Task list items carry `last_progress_at` (newest checkpoint time or
  `null`), so no per-task detail request is made. The choice is kept in
  `localStorage` (`agent-coordinator.task-sort`) and falls back to the default
  when storage is unavailable. `scripts/test_task_sort.mjs` covers it.
- Scheduled openings in the dashboard: a planned task row with `not_before`
  says "Opens <time>" (or "Scheduled, held by" the weekly limit that holds it), the
  **Next scheduled opening** sort puts scheduled planned tasks soonest first and
  the rest last, a line above the queue counts the planned tasks opening in the
  next 7 days from the loaded list and its button applies Status Planned and that
  sort, and the Autonomy view's **Scheduled openings** card reads the
  `scheduled_openings` section of `GET .../telemetry/autonomy`.
  `scripts/test_upcoming_openings.mjs` covers the page.
- Saved task views in the dashboard: a **Views** control under the task toolbar
  saves the current status, kind, origin, delivery, search and sort under a name
  (at most 60 characters, 20 per project), applies, renames and deletes it
  (delete asks for confirmation), and marks the active view and when the toolbar
  differs from it. Views live in `localStorage` (`agent-coordinator.task-views`)
  per signed-in actor and project; every loaded value is checked against the
  toolbar's options and invalid entries are ignored. They hold no task data or
  secrets, and applying one makes no request. When storage throws, views last for
  the page only and a note says so. `scripts/test_task_views.mjs` covers it.
- Project scaffolding: `agent-coordinator adopt` (alias `scaffold`) connects an
  existing Git repository to a project in one run, as specified in
  [project scaffolding design](project-scaffolding-design.md). It needs no
  binding and no session, sends only `GET` requests, links the project whose
  repository URL matches or waits for a human to create it from a prefilled
  dashboard link (`#/new-project?…`), writes `.agent-coordinator.toml` and the
  managed instruction block in `AGENTS.md`/`CLAUDE.md`, verifies, commits only
  its own files and never pushes. It can then start an interactive Claude Code
  or Codex session with the compiled-in migration kit to move `HANDOFF.md` and
  `BACKLOG.md` into coordinator records. The CLI's unit and whole-command tests
  run against a loopback stand-in for the service; `scripts/adopt_smoke.py`
  (part of `scripts/smoke.py`) runs the built CLI against the built service,
  `scripts/test_new_project_link.mjs` checks the dashboard route in headless
  Chrome, and `scripts/migrate_kit_test.py` covers the migration helper. The
  interactive migration session itself is exercised only by a person. Not
  built: project creation without a human, credential issuance from the CLI,
  and enrolling a workstation that has no credential.
- Public authentication help and service-delivered project instructions with
  version acknowledgments. Task/project/event lists use bounded cursor pages.
- Native CLI with origin-bound credentials, separate local harness sessions,
  JSON output, durable pending requests, and same-key retries. The dashboard
  supports project/task creation, task and checkpoint inspection, and credential
  administration; it has responsive layouts and no third-party scripts.
- Native worktree preparation with durable intent, remote identity and clean-source
  checks. Repeating preparation reconciles the same checkout; it never resets or
  deletes existing work.
- Global named capacity resources and atomic multi-resource reservations shared
  across projects. Holds survive task expiry, credential revocation, session loss,
  and missing observations. Ordinary release/recovery cannot bypass unresolved work.
- Locally launched jobs with stable producer identities, a durable launch journal,
  bounded local logs, and a detached guardian. Reconnect observes the existing job;
  uncertain launch intent never authorizes another producer. Linux boot/start time
  and Windows process creation time distinguish process identity from a reused PID.
- Scoped job reporter credentials, ordered idempotent observations, and optional
  bounded task renewal tied to a specific live harness. Observation authority and
  task ownership are separate. The service never launches workstation processes.
- Dashboard resource administration and task job/hold evidence, including explicit
  human reconciliation with recorded termination/isolation evidence, a **Close job**
  action (`POST …/jobs/{job}/close`) for one live job whose reporter expired or went
  quiet for over 90 seconds (it reconciles that job only, refuses its reporter
  afterwards and leaves the reservation to its owner; checked by
  `scripts/test_job_close.mjs`), and a per-resource
  History dialog (current holds, then released/resolved reservations across projects,
  one page at a time) backed by `GET /api/v1/resources/{id}/reservations`.
  Each job's bounded observation history can be searched, filtered by state and
  downloaded as JSON from the task page (capped at 2,000 observations or 2 MiB).
- Immutable code/general submissions pinned to task and policy revisions, with
  acceptance evidence, handoffs, and full Git commit/tree identities for code.
  Active jobs and unresolved physical holds prevent submission.
- Independent agent, human, both, or either review. The either mode uses one
  shared review activity that an eligible agent or a human can claim and approve.
  Schema 18 preserves existing projects, review records, and history cursors;
  existing project policy selections are unchanged. Contributor principals and sessions
  cannot perform an independent agent review. Findings and decisions stay bound to
  the exact submission; requested changes require a new candidate and fresh reviews.
- An explicit human-managed required-check roster with repository identity derived
  from supported GitHub clone URLs, preservation of saved bindings, and an
  administrator alias flow for custom hosts.
  Integration holds serialize every project sharing that repository/target pair.
  Projects can permit automatic integration or require a human authorization.
- Native integration prepares a candidate-containing result in an isolated worktree,
  validates registered producers against its exact commit/tree and check roster,
  and requires fresh service authority before a compare-and-swap Git publication.
  Once push intent is saved, retry only observes; it cannot launch another push.
- Code tasks become done and release dependents only after required approval,
  known publication, exact successful check receipts, fresh remote observation,
  and resource quiescence. General tasks finish after their required reviews.
- Dashboard submission evidence, review decisions, human review/authorization,
  publication reconciliation, and project review/check settings. Publication
  reconciliation preserves the original evidence and requires a new integration
  activity and fresh validation; it never fabricates a successful check.
- Revisioned lessons, facts, rejected approaches, and checkpoints; applicability,
  explicit cross-project sharing, provenance, usefulness feedback, and immutable
  revision history. Submission lessons and finalized artifact references commit
  atomically with the immutable submission and retain their original revisions.
- Plain-text FTS context search with bounded records, full current binding rules,
  explicit budget/truncation guidance, and current scoped decisions. Rule changes
  record provenance and preserve policy history.
- Scoped decisions with typed allow/deny/defer answers, required actor, exact
  task/policy revisions, environment, conditions, expiry, and reopening history.
  Blocks apply to selection, work, review, integration, and displayed authority;
  inspection, checkpointing, and release remain possible while work is blocked.
- Decision re-confirmation: `POST .../decisions/{id}/reconfirm` lets a human carry an
  answered decision's previous answer forward to a new generation at the current task
  and policy revisions in one step, when a pin is out of date (a priority-only edit, a
  judged-field edit, or a project policy revision). Every decision view carries
  `reconfirmable`, and the dashboard offers **Re-confirm** beside **Reopen**. There is
  no CLI or MCP command for it yet.
- Relayed human answers: a human-only project policy switch
  `allow_relayed_human_answers` (default off) lets an agent session record the
  reply a human gave it for a `required_actor=human` decision. The answer keeps the
  relaying session, the verbatim prompt and response, and the enabling human
  principal and policy revision; the dashboard and `decisions show` mark it as
  relayed. Without the switch or the `relay` evidence the agent is still refused.
- Attention budget (P3b): a decision may carry a recommendation and be marked
  reversible, and `serve` answers it with that recommendation after 24 hours
  unanswered (`timed_out`), except that a `required_actor=human` decision times
  out only when a human created or last reopened it; `GET .../digest` lists those decisions and the
  human-required interventions, which include stalled tasks (three consecutive
  attempts without a submission, rule `repeated_attempt_failures`) and a stalled
  queue (claimable ready work and no task progress for more than 6 hours, rule
  `no_progress`, configurable, quiet hours excluded; human-delivered tasks,
  tasks gated by an unallowed decision and objectives with an unfinished
  required child are not ready work) and every open non-canary task
  the revise limit parks (code `revise_limit_reached`, also listed in `next`'s
  `human_queue_items`, gone once the task is no longer parked); tasks may declare paths and `next` skips a
  task overlapping files the integrator saw land out of band in the last 24
  hours. `deploy/agentc/attention.py` renders and mails the digest and runs a
  canary that pages through ntfy once per failing check; the digest mail and the
  ntfy topic are host configuration, not exercised by CI. `host-setup.sh`
  installs the script with the `agentc-canary` (every 10 minutes) and
  `agentc-digest` (daily) systemd timers; `deploy/agentc/host-setup-test.py`
  checks the generated units and the uninstall list without root.
  `deploy/agentc/e2e-canary.py` is a daily end-to-end canary: it creates a
  trivial task in the host's own canary project (`canary-setup.py` creates it
  once), waits for it to reach `done` within a deadline, appends the host,
  harness, outcome and duration to a results file and pages through ntfy on
  failure or timeout; `host-setup.sh` installs an `agentc-e2e-canary@<harness>`
  daily timer per configured harness. The task is created at `E2E_PRIORITY`
  (default 0, urgent), so a canary in the shared dogfood project is claimed
  before P1-P3 work. The supervisor can serve a second project,
  `[run.canary_binding]`, on the same coordinator (canary project polled first,
  own mirror, installed binding copy, reviewer side, launch record, optional
  `[push_helper.project_configs]` entry), and `integrator-host-setup.sh`
  installs a second integrator unit template for it. The digest and its human
  interventions leave canary tasks out, and ledger rows of the canary project
  are marked. Tests cover all of this against fakes; live runs per host and
  harness, and a live second-project loop, are owner evidence and have not been
  recorded.
  `deploy/agentc/agentc-update.py` (installed as `agentc-update` with an
  `agentc-update.timer`) is a root-owned pull updater for Linux/systemd hosts: it
  fetches the latest release, verifies the SHA256SUMS asset, the build attestation
  and the bundle manifest, installs side by side, drains the supervisor, switches,
  runs preflight and the end-to-end canary and rolls back by itself on failure;
  harness binaries are staged and promoted only when preflight, the canary and
  `containment-suite.sh` pass. `agentc-update-test.py` covers it end to end
  against fakes. The release workflow builds native x86-64 and aarch64 core host
  bundles with internal and release checksums and GitHub build provenance, and
  publishes them only for version tags after release acceptance. `--check`
  verifies an available bundle in temporary storage without installing it. See
  the [host release contract](build-release-package.md#host-updater-release-contract).
  A live host promotion has not been recorded; a Windows host updater is deferred.
- Digest read tracking and the neglect page: the service stores a per-project
  `last_read_at` for the digest (`digest_reads`), set by a human opening the
  digest page in the dashboard or by the signed, expiring "I read this" link in
  the emailed digest; reading the digest through the API does not count. The
  canary pages through ntfy once when the digest has gone unread for more than
  `ATTENTION_NEGLECT_DAYS` days (default 3) and again only after a new read and
  another lapse; `deploy/agentc/attention-test.py` covers it with a fake clock.
  Only a human or the project's designated digest sender (one agent principal,
  set by a human administrator through the API or on the host with
  `designate-digest-sender`; none by default) can obtain an ack link, so an
  ordinary agent credential cannot mark the digest read. The link names its
  minter and a read through it records that principal.
- Target-block page: the canary reads the open integrator reports and pages
  through ntfy once when a `fix_target` report with `blocks_subject`
  (`target_failing` or `target_unverified`) has stayed open longer than
  `ATTENTION_TARGET_BLOCK_MINUTES` (default 30). The page names the project, the
  target revision, the failing check and the number of subjects waiting behind
  the block; it repeats only after `ATTENTION_TARGET_REPAGE_MINUTES` (default
  360), and a resolved report sends one recovered note instead of a page. The
  digest still lists the report. `deploy/agentc/attention-test.py` covers it with
  a fake clock.
- Unparking: a human releases a task the revise limit parked with
  `POST .../tasks/{task}/unpark`, `agent-coordinator unpark` or the task page's
  *Unpark task* button. Agent credentials are refused with the `unpark` human gate; a
  task that is not parked is refused with `task_not_parked`. Revises recorded before
  the action stop counting (`tasks.unparked_at`), so the task is claimable at once; a
  `task.unparked` event records the actor and reason.
- Human-delivered tasks: a task carries `human_delivered` (set at creation or with
  `POST .../tasks/{task}/human-delivery`, `agent-coordinator human-delivery` or the
  console). `GET .../next` never offers it to a supervised or read-only credential, a
  supervisor's explicit claim is refused with `human_delivery_required`, and the rule
  holds after a `changes_requested` review returns the task to ready. An interactive
  session or a human still claims it. Existing tasks are unmarked; nothing is inferred
  from titles.
- Scheduled opening: a planned task may carry `not_before` (set with the task `PATCH`, the
  dashboard edit dialog or `tasks edit`; migration `0050`). When the service clock passes it
  the service opens the task itself (task revision and `task.opened_by_schedule` event, the
  scheduler as actor, `opened_at` the opening time), before any authenticated request, at
  startup and every minute; the weekly agent-task limits still hold an agent-origin task
  (`task.schedule_held`; a supervisor-eligible one is retried the next ISO week). See the API contract. A human can also use
  the Task queue's *Schedule openings…* dialog to set, move or clear the openings of several
  planned tasks at once, by hand or from a first time plus spacing. It adds no endpoint: for each
  checked task, one at a time, it reads the task, skips it if its revision or ownership changed
  since the list, and otherwise sends the usual edit `PATCH` with the task's own definition and
  prerequisites unchanged. A refusal is shown for that task only; an uncertain result stops the
  batch and leaves the rest not attempted. `scripts/test_bulk_schedule.mjs` covers it.
- Deploy drain status: `GET /api/v1/admin/drain-status` (human administrators only) and the
  administration page's *Deploy drain* card show what `scripts/drain_check.py` would refuse on,
  with project, holder and age per row, from one read snapshot; `recovery_required` rows are
  parked and never set `drained` false. It is advisory: the script remains the deploy gate.
  `deploy/agentc/drain-cases.json` is asserted by both the script's test and
  `crates/server/tests/drain_status.rs`; `scripts/test_drain_status.mjs` covers the card. See
  the API contract and the deploy guide.
- Admission control (P6): tasks record their `origin` (`human`, `agent` or
  `service`) and may carry an `admission_class` (`revert`, `fix_target`,
  `deflake`, `refusal_fix`); service-created reverts and revise follow-ups set
  it. An agent-created task without a class counts against one of two weekly limits,
  per project and ISO week: 14 human-delivered tasks (`COORDINATOR_HUMAN_TASK_WEEKLY_BUDGET`)
  and 100 supervisor-eligible ones (`COORDINATOR_SUPERVISOR_TASK_WEEKLY_BUDGET`); the older
  `COORDINATOR_AGENT_TASK_WEEKLY_BUDGET` stands in for whichever is not set. A human may
  override either for one project (`GET`/`PUT .../admission-budget`, and *Weekly limits* in
  project settings). Later tasks are created `planned`; the response, task views
  (`held_by_limit`), digest (`held_agent_tasks`, each with its `not_before`) and dashboard
  name the limit. The service admits held supervisor-eligible tasks oldest first once a new
  ISO week has started; held human-delivered ones wait for a human, and clearing a held
  task's schedule ends the hold so that it stays planned. An agent's
  human-delivered mark on an open task, or a granted agent's edit opening a planned one,
  needs a place of the limit. The dashboard shows a held badge in the queue and on task
  detail, lists the held tasks in the digest and gives a human a Release button that reads
  the task and sends the unchanged definition with `planned: false` (a conflict reloads);
  `scripts/test_held_tasks.mjs` covers it and the limits dialog. Human tasks and classed tasks are never held. Humans and the service may set
  any class; an agent may set one only with `admission_evidence` the service
  verifies (a landed result for `revert`, a failed check receipt or
  `fix_target` report for `fix_target`, a `flaky` report for `deflake`) or when
  the operator names it in `--fix-class-principals`
  (`COORDINATOR_FIX_CLASS_PRINCIPALS`, empty by default; `refusal_fix` has no
  verifiable record). Otherwise the class is refused (403) and nothing is
  created. The request-only `canary` class used by `e2e-canary.py`: the service refuses it
  (403) unless the creator is an agent principal named in `--canary-principals`
  (`COORDINATOR_CANARY_PRINCIPALS`), and a canary task neither uses nor is held
  by the budget (`tasks.budget_exempt`). Server tests in `tests/attention.rs`
  cover each limit reached while the other has room, the overrides and who may set them,
  admission at a new week across a restart, mark changes, the migration, seven canary tasks in a week leaving the budget untouched, an
  ordinary agent being refused, each fix class refused without evidence,
  admitted with it and set by a human, and two projects each admitting 14 tasks with
  a 15th held in only one of them.
- Artifact links and streaming uploads with exact size/SHA-256, configurable quota
  and disk reserve, bounded concurrency, explicit expiry/deletion metadata, and
  safe storage reconciliation. Native upload journals preserve exact bytes and
  keys; retries reauthenticate and downloads verify digest before publishing a
  new file without overwriting existing output.
- Immutable Markdown previews and human-gated historical apply. Stable source
  identities, event/revision conflict checks, and durable historical evidence
  prevent reimports from reopening completed work or completing active attempts.
  Bounded, snapshot-consistent Markdown exports retain complete provenance.
- Dashboard and CLI access to lessons, decisions, context, artifact metadata,
  imports, and exports; the dashboard includes correction, human decision answers,
  rule editing/history, readable import previews, and snapshot downloads.
- Human account creation, revision-checked access changes, self-service password
  changes, browser-session inspection/revocation, and audited host password recovery.
  Agent credential rotation preserves the agent principal and returns the new secret once.
- Account email addresses: required when an administrator adds an account, set or
  changed in **My account**, verified through a single-use 24-hour link sent by
  the configured SMTP relay, with a resend action (one minute apart) that
  invalidates earlier links. Opening a verification link verifies the address
  on the initial request, without a confirmation button. Verification and
  password-reset emails include HTML anchor links and plain-text alternatives
  in a MIME multipart message. Existing administrators were recorded as verified
  with `marshall.rosenstein@gmail.com` by migration 42. Sign-in is not
  gated on verification. A **Forgot password?** link on the sign-in page mails a
  single-use link, valid for one hour, to a verified address; it opens a page that
  sets a new password and signs the account out everywhere (migration 43). Live
  delivery through Gmail has not been exercised from CI; it needs the relay
  settings in `service.env.example` and a human-delivered check.
- Passkey sign-in for human accounts (migration 45). **My account** lists an
  account's passkeys, creates one through the browser's WebAuthn prompt, and
  removes one. The sign-in page has **Sign in with a passkey**, which starts the
  same browser session as a password sign-in, and offers to sign in with the
  password and then set a passkey up; a browser that already created one starts
  the passkey prompt when the page opens signed out. The button stays enabled
  while that automatic prompt is open; clicking it replaces the automatic prompt
  with a new one. The service accepts ES256
  credentials with user verification, requests no attestation, keeps only the
  public key, and uses a one-time challenge valid for five minutes. It needs the
  configured public origin's host to be the relay party id, so a browser must open
  the service at that origin. Verified by `crates/server/tests/passkey.rs` and by
  `scripts/passkey_smoke.mjs` in headless Chrome with a virtual authenticator;
  hardware and synced-passkey providers have not been exercised.
- Full policy editing, planned-task admission, inspected human recovery and blocker
  resolution, with matching native task, policy, objective, and history commands.
- Objectives with required/optional children, revisioned membership frozen once work
  starts, combined dependency-cycle checks, and their own acceptance/review workflow.
- Complete task evidence pagination across 12 record kinds, including associated
  review/integration activities, with bounded pages and scoped insertion snapshots.
- Linux systemd and Caddy examples, locked dependencies, and Linux/Windows CI.
- Online SQLite/artifact backups with exact digest and database verification,
  self-contained snapshots, retention of the newest snapshot of each of the 5
  most recent days, and hourly systemd units.
- Fresh-directory restore invalidates credentials, passwords, sessions, reporters,
  ownership, and integration authorization before publication. A pause requires
  hold inspections, old-installation fencing, and post-snapshot gap reconciliation.
  Unknown jobs and physical/integration holds remain preserved. The dashboard
  records the checklist and can issue a fresh token for the same agent identity.

- Durable clock rollback detection expires task and reporter authority while
  preserving physical and integration holds. The dashboard and host command
  record time reconciliation; restored snapshots preserve their creation-time
  cutoff. Concurrent read authentication can share a newly committed clock sample,
  while every mutation retains its own writer-lock time and ownership checks.
- Bounded host maintenance compacts expired receipt results and redundant old
  running-observation summaries. Permanent request identities and semantic
  history remain intact. Daily systemd units provide scheduled maintenance.
  Maintenance also closes agent sessions idle for longer than 7 days (configurable,
  0 disables) that hold no attempt, job, reporter, reservation or open subagent,
  recording an event for each; the native CLI reconnects with a fresh session.
- Known-prefix version-1 snapshots from schema 12 onward verify without source
  changes and migrate only inside a private restore copy. Native release tooling
  verifies package checksums, offline links, systemd/HTTPS installation, and
  reproducibility. The packaged server passed the sustained constrained workload below.

## Deliberate limits of this milestone

Completion is enforced through workflow activities; there is no unrestricted
status edit. Configure at least one required check; repository identity is derived or reused
before submitting code. Check identity, version, and environment are registered
metadata, and all workstation evidence remains a client attestation. A malicious
credential can lie about source or a producer; this service is not remote attestation.
Independent review rejects every contributing principal as well as its sessions;
it cannot establish whether separately enrolled credentials use the same model.

Jobs and submissions require clean committed source snapshots. The CLI does not
upload source: publish candidate checkpoints to an appropriate Git remote and
fetch them on the receiving workstation before review or integration. Logs remain bounded on the workstation and can be uploaded explicitly as
service artifacts; publishing source checkpoints remains a Git operation. A guardian lost after launch may leave an unknown
result even if the process has exited. Reconnection never invents an exit result;
inspect the journal, surviving process, and physical resource before reconciliation.

Lifecycle-hook adapters remain later work. Workstation reports are
client attestations, not remote filesystem inspection or hardware fencing.
Supported commands do their work in the foreground; a launcher exiting does not
verify completion of detached child or external work. Retain holds for that work.

Human administrators manage human access and agent credentials through the dashboard.
Host recovery requires access to the service host and records the supplied reason.
A lost token response never replays the secret: rotate the replacement credential
again using its returned identity. Account-creation retries retain their original
key and require the original password, which the dashboard never persists; the
same administrator can authenticate again to reconcile that request safely.

A human can complete an open, unowned task whose change the owner landed outside the
coordinator (`scripts/ship.py`) with `POST .../tasks/{task}/complete-external`. The
task ends `done`, and the delivered revision, target branch and required-check
results are recorded as the human's attestation (the service does not reach the
repository). Agents are refused with the `task_external_completion` human gate, so
the manager's task detail page offers a human-only **Complete as delivered externally**
control (delivered revision, target branch, reason, roster-prefilled check results,
service refusal codes shown); the CLI cannot reach the route.

Instruction version 7 added clock reconciliation and receipt-retention guidance.
Instruction version 8 clarifies automatic non-contributing subagent review,
explicit-only scope narrowing, and mandatory parent continuation after child review
results. Instruction version 9 adds agent `revise`, `unblock` and `cancel` under the
project's delegation switches and the `required_actor: "human"` labels. Instruction
version 10 adds the agent `archive`, `restore` and `delete` guidance: an agent session
may use them, and `cancel`, on tasks whose origin is `agent` or `service`, and
`tasks show` prints the origin. Instruction version 11 drops the human-only
exception for revert tasks: they follow the same origin rule (an agent or
service-origin revert may be canceled, archived, restored and deleted by an
agent). Instruction version 12 adds that an agent that contributed to the
reverted change, or shares a launch with a contributor, is refused canceling or
archiving the revert (`revert_author_conflict`); an independent agent or a human
does it. Instruction version 13 adds that `cancel` also closes a task's queued
review and integration work in one step, and when it refuses. Existing
sessions must fetch and acknowledge the new instructions before new claims.

JSON requests default to 1 MiB and can be configured lower; artifact bytes use a
separate 16 MiB hard limit. Task details return the latest 50 attempts,
100 checkpoints, 50 checkouts, and bounded job/resource evidence; old records remain stored, with complete history
pagination available separately. Mutation receipts replay for 30 days; expired keys
remain reserved so a late retry cannot duplicate an old operation. Artifact retention cleanup and storage quota enforcement are implemented;
host maintenance compacts replay payloads and redundant old health summaries.
Permanent semantic events, task/handoff/lesson history, and request identities are
retained; this bounds maintenance work, not total historical storage.

Lease timing uses protected service time. Hosts should maintain synchronized time;
a material rollback pauses new authority until reconciliation, and a restore
invalidates existing authority. A rollback during downtime that remains above
the last durable observation cannot be detected without a trusted external clock.
The selected Google Cloud host, public hostname, and off-server destination
are recorded in [the deployment guide](deploy-gcp-e2-micro.md). Additional
installations still require their own operator choices. The native Windows
workstation acceptance used a disposable Linux service and temporary HTTPS tunnel;
it does not establish those production choices.

## Evidence and next work

The server tests cover authentication boundaries, revocation, session isolation,
instruction versions, project boundaries, dependency-cycle rollback, a concurrent
claim race, exact deadline expiry, recovery fencing, stale response replay, and
ownership persistence across restart. The combined smoke exercise tests the built
CLI and service with two independent harnesses and two projects, isolated worktree
preparation, duplicate-free reconnect, job evidence, and explicit capacity release.
Job tests exercise global capacity, reporter authority after task/session loss,
parent revocation, bounded renewal, terminal observations, and human reconciliation.

Workflow regressions also exercise independent review, concurrent conflicting
review decisions, exact-source checks, a cross-project integration claim race,
revoked ownership, manual recovery at the deadline, and complete publication
reconciliation followed by a replacement integration and fresh checks.

The dashboard was checked with disposable data at desktop and phone widths:
human review and completion, code review and authorization, check-roster editing,
stale-candidate recovery, preserved history, responsive layout, and sign-out.

Linux workspace checks, the real service/CLI smoke exercise, native Windows
client/CLI/local-runner tests, and the locked dependency audit passed for workflow
implementation commit `5e6f19b` in
[CI run 34424382043](https://github.com/marshallr12/agent_coordinator/actions/runs/34424382043).
The same revision passed all 84 local workspace tests, warnings-denied Clippy,
formatting, JavaScript syntax checks, and the complete smoke exercise.
No production deployment or actual off-server transfer is claimed. Later
capacity and recovery evidence appears below.

Use [automatic agent startup](agent-startup.md) to discover and claim current work
from the authenticated service. [Implementation history](implementation-history.md)
and [HANDOFF.md](../HANDOFF.md) retain historical evidence, not the task queue.

### Shared-record review evidence

All 114 workspace tests pass locally (the full suite plus focused checks after
the final context/selection additions), along with warnings-denied Clippy,
formatting, JavaScript syntax, workspace build, and the final service/CLI smoke.
The combined workspace tests cover atomic submission lessons/artifacts, scoped
work selection, decision expiry and stale authority replay, knowledge correction
and feedback, FTS applicability, historical import conflicts and reimports,
export bounds/provenance, artifact quota/expiry/revocation/concurrent cleanup,
and native transfer integrity. The complete built smoke exercise also covers
knowledge correction/context, human-required decisions, historical apply,
provenance-bearing export, exact upload retry, and download bytes/no-overwrite.

Browser verification with disposable data covered literal HTML as inert text,
lesson revision 2 and feedback, denied/reopened/allowed decisions, policy-change
invalidation, planned/done imported task states, context search, rule provenance,
artifact links, export, project selection, and responsive layout without
horizontal overflow at approximately 390 CSS pixels. No browser errors were
reported. Implementation commit `ca59ee0` passed Linux format/Clippy/tests/build,
the full service/CLI exercise, native Windows client/CLI/local tests, and the
locked dependency audit in
[CI run 34431398271](https://github.com/marshallr12/agent_coordinator/actions/runs/34431398271).
The earlier CI link above applies to the prior milestone.

The operator-initiated native Windows workstation acceptance in item 7 is complete.


### Operator-workflow review evidence

All 129 workspace tests pass, along with warnings-denied Clippy, formatting,
JavaScript syntax checks, the workspace build, and the complete built service/CLI
smoke exercise. Additional regressions cover account access races, the last
administrator, password/session invalidation, same-principal token rotation,
reauthenticated account-creation replay, objective gates/cycles/revisions, and
complete history pagination with exact workflow evidence and credential redaction.

Browser checks covered policy changes, task admission, history revisions,
objective membership, inspected recovery, blocked release and human resolution,
account disabling, token rotation, session revocation, password change and new
sign-in. A proxy dropped an account-creation response after commit; after session
expiry and reauthentication, re-entering the original password recovered exactly
one account and one receipt. Final embedded assets matched their source, no browser
errors were reported, and the phone view fit 375 CSS pixels without overflow.

History cursors use insertion row identifiers. Future database maintenance must
preserve those identifiers or explicitly invalidate outstanding cursors; never
silently reuse them after an in-place VACUUM or a restore.

Implementation commit `865365d` passed Linux workspace checks and smoke, native
Windows client/CLI/local-runner tests, and the dependency audit in
[CI run 34440915688](https://github.com/marshallr12/agent_coordinator/actions/runs/34440915688).
The final audit clarification labels host password recovery's initiator separately
from its target account and passed a focused regression and workspace Clippy.

### Backup and restore review evidence

All 140 workspace tests pass, along with warnings-denied Clippy, formatting,
JavaScript checks, the workspace build, and the full existing smoke exercise.
New regressions cover exact manifest/database artifact membership, digest damage,
missing and symlinked files, retention buckets, artifact cleanup locks, repository
overlap rejection, standalone verification without parent mutation, atomic
no-overwrite publication, and read-only backup schema checks.

Restore tests cover old credential/session/reporter rejection, globally reserved
pre-restore mutation keys, repeated restore of a paused snapshot, preserved holds
and unknown jobs, complete reconciliation gates, and fresh manual integration
authorization with prior evidence retained. Independent source review found no
remaining authority blocker; the main agent reviewed and tested the combined code.

The built service/CLI restore exercise completed in 6.9 seconds after the final
storage changes. It captured a live database and pinned artifact, verified a
copied bundle, refused an existing destination, stopped the original service,
restored into an absent directory, rejected old access, recovered the administrator,
preserved a checkpoint and hold, completed reconciliation, and reconnected the
same agent principal with a fresh token/session and a higher recovery generation.
The copied bundle was another local directory, not a real off-server destination.

Browser checks covered task evidence links, multiline inspection evidence, both
reconciliation attestations, resuming coordination without releasing a hold, and
same-agent credential replacement with the secret cleared before inspection.
The layout fit 375 CSS pixels without horizontal overflow; no browser errors
were reported. The fixture and browser tab were closed afterward.

Snapshots are full independent copies and can consume roughly 53 times live
database/artifact storage, plus working space. Engine limits and the cooperative
45-minute deadline are documented in the backup contract. The rehearsal is not
a production-size restore benchmark or proof of host-loss protection. Installation
requires destination-side verification and a measured recovery exercise.

Backup/restore implementation `283d9d0` passed Linux workspace checks and both
smoke exercises, native Windows client/CLI/local-runner tests, and the dependency
audit in [CI run 34445152452](https://github.com/marshallr12/agent_coordinator/actions/runs/34445152452).

### Linux operations acceptance evidence

Candidate `a16d879` passed all 160 workspace tests, formatting, warnings-denied
Clippy, build, both service/CLI smoke exercises, native Windows client/local-runner
checks, and dependency audit in
[standard CI](https://github.com/marshallr12/agent_coordinator/actions/runs/34459987850).
[Release CI](https://github.com/marshallr12/agent_coordinator/actions/runs/34459987847)
passed byte-identical native Linux/Windows packages, Ubuntu 24.04 systemd/HTTPS
installation, restart/reconnect, both timers, and verified backup.

The capacity job downloaded the accepted Linux package and verified its archive
and executable identities. That exact server completed 90,000 requests over
30 minutes at 50 requests/second with 20 projects, 50 sessions, and 100,000
historical tasks. Overall p95 was 20.974 ms and p99 was 21.695 ms. Every operation
met the 500 ms p95 limit; there were no unexpected errors, all 50 sessions renewed
360 times, and exact ownership and artifact checks passed. The shared two-CPU /
4-GiB / no-swap scope peaked at 664.1 MiB; server RSS peaked at 84.6 MiB.
The concurrent upload and online backup overlapped during traffic. The captured
snapshot restored with integrity, history, and authority invalidation verified
in 6.511 seconds; that measurement stops at the reconciliation pause.

The actual prior executable upgraded a schema-12 database to schema 16 while
preserving principals, credentials, sessions, an active attempt, and checkpoints.
Instruction version 6 was rejected for new claims until version 7 acknowledgment.
Its old snapshot verified unchanged and restored with the new executable while
invalidating old credentials, sessions, and ownership. Historical search remained
available. The separate small end-to-end restore smoke passed in 7.3 seconds.
Browser checks covered clock pause, multiline recovery evidence, reconciliation,
and a 375-pixel layout without console errors or overflow.

Main-agent review is complete. The [retained acceptance evidence](linux-capacity-evidence.md)
includes the complete sanitized capacity report and its identity. The mdBook
consolidation and actual native Windows workstation exercise are complete;
CI did not replace the workstation exercise. Production deployment, off-server
transport, and full operator-led recovery remain installation checks.

### MCP review evidence

Candidate `cd9a633` passed all 182 workspace tests, formatting, warnings-denied
Clippy, workspace build, and both smoke exercises. Official rmcp 3.2.0 clients
exercise modern discovery and legacy initialization over real TCP. Twelve wire
regressions cover authentication, revocation after admission, policy, independent
review, competing claims, exact shared REST receipts, session/generation guards,
and clock/lease semantics. The live launcher exercise shares one saved harness
with native CLI commands and MCP, writes a checkpoint, rejects a second launcher,
and verifies that connection traffic does not renew ownership.

Main-agent review is complete. Linux workspace checks and smoke, native Windows
client/CLI/local-runner tests, and the dependency audit passed in
[CI run 34468585302](https://github.com/marshallr12/agent_coordinator/actions/runs/34468585302). Compatibility is established for the exercised protocol
and SDK paths, not every vendor GUI. OAuth-only clients lacking protected custom
headers cannot connect directly. Git, job launch/reporting, and binary transfer
remain native operations; the service does not execute workstation commands.

### Documentation review evidence

The server embeds its pinned mdBook output and serves it at `/documentation/`.
The dashboard's main navigation links to this public book; no runtime filesystem
directory or external documentation site is required. Inline initialization scripts
are emitted as local assets at build time, preserving the console's strict script
policy. Documentation permits inline styles and local fonts for the mdBook theme;
the dashboard's security policy remains unchanged. This describes the source
implementation, not confirmation that a production rollout has occurred.

The 35-chapter mdBook consolidates the canonical guides and preserved design
records. Root live records are included at build time; prior document paths retain
compatibility links. Pinned mdBook 0.5.4 checks verify exact chapter coverage,
source/include rules, generated targets, fragments, and assets. Main-agent browser
review covered navigation, search, live handoff content, desktop layout, and a
390-pixel phone view without page overflow or JavaScript errors.

Package checks verify checksums, offline Markdown links, bounded member counts
and expanded size, and a complete book build from an extracted archive. The final
local structural fixture used stripped copies of the current debug binaries;
it does not replace the retained Linux release/capacity evidence. Documentation
CI passed on main commit `ebf72f7` in
[documentation run 34487173043](https://github.com/marshallr12/agent_coordinator/actions/runs/34487173043).
The same commit passed Linux formatting, warnings-denied Clippy, all workspace
tests, the workspace build, both service/CLI smoke exercises, native Windows
client/CLI/local-runner tests, and the locked dependency audit in
[coordination run 34487175859](https://github.com/marshallr12/agent_coordinator/actions/runs/34487175859).
The earlier billing-blocked attempts ran no steps and are superseded by these
passing runs. Main review and the hosted validation follow-up are complete. The
operator-initiated Windows workstation exercise in final item 7 is complete.
Local-file book navigation and search passed with networking disabled.

### Native Windows workstation acceptance evidence

The accepted `agent-coordinator 0.1.0` Windows x86-64 CLI from
[release run 34459987847](https://github.com/marshallr12/agent_coordinator/actions/runs/34459987847)
ran natively on workstation `MINIAIR` against a disposable service on Linux
workstation `mxmini` through a temporary Cloudflare HTTPS tunnel. The archive
SHA-256 was
`be5e96ec6f8843a63c8be319d9b4f9745f4e0870bebbbc160c2c24f69dc32a1d`,
matching the downloaded checksum, and the exercised executable SHA-256 was
`40240c59aeaf012aba6721f378e9dec57419ceb8833aec0187391c3bccb1111d`.

Distinct Windows and Linux principals and sessions exercised two isolated
projects. Windows completed a claim, checkpoint, and general submission in the
second project. The contributing Windows principal could not perform its own
independent agent review; the Linux principal reviewed and approved the exact
submission, which completed the subject while the first project's race task
remained isolated.

For the cross-workstation race, Linux and Windows submitted an ordinary claim for
the same task and revision at a published barrier. Linux received generation 2
ownership and Windows received `claim_conflict` against that existing attempt.
Linux checkpointed the observed one-owner result and released the task ready. For
recovery, Windows checkpointed a separate task and closed its dedicated session;
Linux then claimed recovery, recorded its inspection, and released the task ready
without reviving the closed Windows session. Session and credential counts remained
stable through Linux completion.

The sanitized rendezvous and completion records are retained in
[commit `c017a69`](https://github.com/marshallr12/agent_coordinator/commit/c017a69152aaf52778bc3e48825446b700a18903).
The one-time encrypted credential handoff was deleted after use, and the disposable
public service and tunnel were shut down after the exercise. This evidence is
specific to the exercised workstations, accepted package, temporary route, and
disposable data. It is not a claim of production deployment, permanent network
exposure, hardware attestation, or off-server backup protection.
