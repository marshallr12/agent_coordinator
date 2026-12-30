# Service deployment examples

These examples configure one service process with SQLite on a local filesystem.
Caddy terminates HTTPS; the service accepts only loopback listener addresses and
ignores forwarded headers. For checksum verification, package layout, supported
binary platform, upgrade boundaries, and removal, start with the
[Linux release installation guide](../docs/linux-installation.md).

The installable examples remain canonical files in the repository rather than
book chapters:

- [server service](https://github.com/marshallr12/agent_coordinator/blob/main/deploy/agent-coordinator.service)
- [hourly backup service](https://github.com/marshallr12/agent_coordinator/blob/main/deploy/agent-coordinator-backup.service)
  and [timer](https://github.com/marshallr12/agent_coordinator/blob/main/deploy/agent-coordinator-backup.timer)
- [daily maintenance service](https://github.com/marshallr12/agent_coordinator/blob/main/deploy/agent-coordinator-maintenance.service)
  and [timer](https://github.com/marshallr12/agent_coordinator/blob/main/deploy/agent-coordinator-maintenance.timer)
- [service environment example](https://github.com/marshallr12/agent_coordinator/blob/main/deploy/service.env.example)
- [Caddy configuration example](https://github.com/marshallr12/agent_coordinator/blob/main/deploy/Caddyfile.example)

1. Verify and extract the reviewed release package. Install its
   `agent-coordinator-server` and `agent-coordinator` binaries under
   `/usr/local/bin`. Assets and migrations are embedded in the server.
2. Create an unprivileged `agent-coordinator` system account and group, a
   `/var/lib/agent-coordinator` directory owned by that account with mode 0700,
   and `/etc/agent-coordinator` owned by root.
3. Copy `service.env.example` to `/etc/agent-coordinator/service.env`, set the
   real HTTPS origin, and protect it with mode 0640 and group `agent-coordinator`.
4. As the service account, initialize the administrator before starting the
   service (the password is entered through a hidden prompt):

   ```sh
   sudo -u agent-coordinator /usr/local/bin/agent-coordinator-server \
     --database /var/lib/agent-coordinator/coordinator.sqlite3 \
     --public-origin https://coordinator.example.com \
     init-admin --username admin
   ```

   Automation may add `--password-stdin` and supply the password through a
   protected pipe. There is deliberately no password command-line argument.
   Initialization succeeds only on an empty installation; it is not an account
   recovery command. Use **My account** for password changes, or the audited host
   `recover-operator-password` command described in [the operator guide](../docs/operator-guide.md)
   for account recovery.
5. Install `agent-coordinator.service` under `/etc/systemd/system`, reload
   systemd, and enable/start the service. Install Caddy with the matching public
   hostname from `Caddyfile.example`. Permit public HTTPS to Caddy and keep port
   8080 private. Configure DNS and normal certificate issuance for that hostname.
   Validate the actual configuration with `caddy validate --config /etc/caddy/Caddyfile`
   before reloading Caddy; see its [request-body size limit documentation](https://caddyserver.com/docs/caddyfile/directives/request_body).
6. Open the HTTPS site, sign in, and issue a named agent credential. The token
   is displayed once. If that response is lost, retry the same request/key to
   recover its identity, then rotate that credential under **Access** to issue
   a replacement for the same agent principal. A token is never replayed.
7. Create the separate backup repository and install the hourly backup units:

   ```sh
   sudo install -d -o agent-coordinator -g agent-coordinator -m 0700 \
     /var/lib/agent-coordinator-backups
   sudo install -o root -g root -m 0644 \
     deploy/agent-coordinator-backup.service \
     deploy/agent-coordinator-backup.timer \
     /etc/systemd/system/
   sudo systemctl daemon-reload
   sudo systemctl start agent-coordinator-backup.service
   ```

   Confirm that the first oneshot succeeded and verify its reported snapshot.
   Timer activation alone is not backup evidence. Configure an alert for a failed
   backup unit and stale verified-snapshot age. See the
   [backup and restore guide](../docs/backup-restore-guide.md) for retention,
   advisory-locked off-server copies, restore authority invalidation, and the
   required recovery exercise.

   Enable the persistent schedule only after the first snapshot passes
   verification:

   ```sh
   sudo systemctl enable --now agent-coordinator-backup.timer
   ```

Install the [daily maintenance timer](../docs/retention-contract.md#daily-maintenance-timer)
for bounded replay/health payload compaction. Permanent task and lesson history
remains stored. Follow the [clock recovery guide](../docs/clock-safety-contract.md)
if the service reports a clock reconciliation pause.

For local development only, use
`--public-origin http://127.0.0.1:8080 --allow-insecure-loopback`. The explicit
opt-in permits a non-Secure development cookie solely for a loopback origin.
HTTPS uses a Secure, HttpOnly, SameSite=Strict cookie with a 12-hour absolute
lifetime and a `__Host-` prefix. Browser writes require the exact configured
Origin, `X-CSRF-Token`, and `Idempotency-Key` headers. Login requires the origin
but has no idempotency receipt because it creates a fresh browser session.

Password hashes use Argon2id with 19 MiB memory, two iterations, and one lane,
matching the [OWASP password-storage minimum reviewed on 2026-09-09](https://cheatsheetseries.owasp.org/cheatsheets/Password_Storage_Cheat_Sheet.html).
Password checks run away from async workers, with at most two concurrent checks.
Sign-in is limited to five attempts per username and 30 total attempts per minute,
using a bounded in-process table and monotonic time. Restart resets that limiter;
use proxy/network controls for internet-scale traffic. The service does not trust
client-supplied forwarding headers to bypass its global limit.

The server stores only credential/session verifiers and redacts issued tokens
from mutation receipts and events. Do not enable HTTP access logs that record
headers, bodies, or query strings. Protect the database, its WAL files, artifacts,
and every backup snapshot as credentials. Database initialization uses mode 0600;
systemd uses umask 0077. The installed backup repository is local protection only.
Do not claim host-loss protection until a complete destination copy has passed
destination-side verification, and do not claim the one-hour restore target until
the documented recovery exercise has measured it end to end.


## Production deploy drain check

Run `scripts/drain_check.py` as the last step before a production deploy swaps
the service, with the service stopped from taking new work and the deploy's own
task, attempt, job and reservation ids at hand:

```sh
python3 -I scripts/drain_check.py /var/lib/agent-coordinator/coordinator.sqlite3 \
  --task "$TASK_ID" --attempt "$ATTEMPT_ID" --job "$JOB_ID" --reservation "$RESERVATION_ID"
```

It opens the database read-only, prints a count for every category (another
task's current attempt in any state, unreconciled jobs, held reservations, held
integrations, active integrations, recovery-required activities and
unresolved publication intents) and the ids and states of each blocking or
parked row, never task text or credentials. Its non-job categories follow
`deploy/agentc/integrator-preflight.py`: a task's current attempt blocks even
when expired, blocked or submitted, and a publication intent blocks until it has
a reconciliation or a result that is not `uncertain`. It exits 0 when drained, 1 while anything blocks, and 2 when it
could not read the database; the deploy proceeds only on 0. The deploy's own
task, attempt, job and reservation, and integration activities for its own task,
never block it.

A recovery-required activity is reported on a `parked` line and does not block:
it runs nothing, holds no lease and survives a service restart unchanged, so
swapping the service cannot harm it. The final line says how many rows were
parked.

A job blocks the drain only when its state is not `succeeded`, `failed` or
`not_started` and its `reconciled_at` is unset, which is the service's own rule
for a live job (a reconciled job keeps its last state forever, so state alone
does not make it live).

The script's tests are `deploy/agentc/drain-check-test.py`, which the *Deploy
script tests* job runs with every other `deploy/agentc/*-test.py`; run
`python3 -I deploy/agentc/drain-check-test.py` after changing the script.

The same categories are visible before the swap without database access. As a
human administrator, `GET /api/v1/admin/drain-status` (with the deploy's own ids as
the `task`, `attempt`, `job` and `reservation` query parameters) and the
administration page's *Deploy drain* card show every blocking and parked row with
its project, holder and age, from one snapshot at the service clock. This is advisory
and read-only: the script stays the gate, reading the database itself, and a
deploy still proceeds only on its exit status 0. If the endpoint cannot be read,
the card shows that error instead of a verdict. `deploy/agentc/drain-cases.json`
holds the cases the script's test and the endpoint's test both assert, so change a
predicate in both places and add a case there. The task that added them performs
no deployment.

## Supervised launch seed layout

`deploy/agentc/host-setup.sh` installs the B2 protected seed layout. The state
root and each role parent are root-owned. Role parents and `claude-config/`
are mode 0750 with the role group; their ancestors must be root-owned and
not group/world-writable. Each mutable child (`runs/`, `clones/`, `home/`,
`codex-home/`, `coordinator/`, `verification/`, `downloads/`) is separately
role-owned mode 0700. A role cannot replace the protected config directory.

The persistent Claude directory contains only root-owned, mode 0444 generated
`settings.json` and a root-owned mode 0444 `CLAUDE.md` generated by
`agentc-supervisor instructions --role`; it holds no login. The generated
`CLAUDE.md` tells both roles to wait for background commands with the
harness's own output and notification tools and never to poll the harness's
temp (`$RUN/tmp`) from a shell loop: candidate-shell hides that directory
(candidate code must not read it), so such a loop would never see the output.
This instruction route was chosen over mounting the harness's task directory
read-only because its path embeds the harness's user id, working-directory
slug and session, which the supervisor does not control, and the directory
may not exist when the sandbox starts. The root-owned mode 0444 Cargo seed at
`/etc/agentc/cargo-config.toml` contains exactly:

```toml
[net]
git-fetch-with-cli = false
```

Preparation requires that baseline and copies it to each run's private
`state/cargo/config.toml`. Each run gets separate mode 0700 home, coordinator
state, and Cargo registry/git caches; there is no writable shared-cache fallback.
Launch preflight checks seed contents, ownership, all protected ancestors,
private state permissions, and absolute canonical paths below the selected
role's `runs/` and `clones/`. Public preparation rejects symlink escapes and
linked generated outputs before writing them. Only the five most recent known
terminal state directories are retained; interrupted or unknown runs remain.

The installer seals an existing real role parent without recursively changing
ownership. It rejects symlinks, unexpected Claude config entries, and linked or
non-regular Claude files with an owner-repair instruction. A leftover
`claude-config/.credentials.json` from the retired `claude auth login` flow is
overwritten with zeros (`shred`, where installed) and deleted, and the
installer logs the removal. Protected seeds are replaced
with fresh root-owned inodes. Existing shared role Cargo caches are unused and
are left for owner cleanup. Run the installer only after stopping role processes;
this phase does not fence an already running agent.

### Claude token for agent accounts

Agent accounts authenticate Claude with a long-lived token from
`claude setup-token` (decision U27), never with `claude auth login`. Claude
refreshes a `claude auth login` credential only after creating the lock
directory `.oauth_refresh.lock` in its configuration directory. `claude-config`
is root-owned and read-only to the role, so the lock fails and that login
expires within hours. Making `claude-config` writable would reopen the
persistence hole the protected seed layout closes (R-P3b.1): a role could then
plant settings or instructions that later launches load.

As the owner, run the pinned binary once per role, so each role has its own
token that can be revoked alone:

```sh
/opt/agentc/bin/claude setup-token
sudo install -o root -g agentc-impl -m 0440 /dev/stdin /var/lib/agentc/impl/claude-token
```

`install` waits on standard input without a prompt: paste the token, then
press Ctrl-D twice without pressing Enter, which stores the token alone.
Repeat with `agentc-rev` and `/var/lib/agentc/rev/claude-token`. The file sits in the role parent, outside
`claude-config`, as `root:agentc-<role>` mode 0440: the role can read it but not
change or replace it. At spawn the supervisor reads it and passes it to Claude
as `CLAUDE_CODE_OAUTH_TOKEN`; no credential file is mounted into the sandbox.
The supervisor refuses a launch whose token file is missing, is not owned by
root and the role's agent group with mode 0440, or, once trailing whitespace is
dropped, is empty, longer than 4096 bytes, or holds any whitespace, control or
non-ASCII byte. Preflight also reports a leftover
`claude-config/.credentials.json` as a problem.

The token is inference-only and long-lived. Renew it with `claude setup-token`
and the same `install` command before it expires. If it is ever exposed, revoke
it at claude.ai and install a new one. `host-setup.sh`
never creates or prints a token. On each run it holds an existing root-owned
one at `root:agentc-<role>` 0440, and refuses a symlink, a multiply-linked file
or a token with any other owner with an owner-repair instruction. It warns when
the token is the containment suite's leftover dummy, comparing only a file of
exactly the dummy's size. `--uninstall` overwrites each token with zeros and
deletes it.

## Claude runtime write confinement

B3 wraps Claude launches in root-owned, non-setuid Bubblewrap. The default
binary is `/usr/bin/bwrap`; the owner installs a compatible distribution package
(Bubblewrap 0.8 or newer). Launch preflight checks the binary and its protected
ancestors and exercises the required kernel features. Missing user/PID namespace,
nested-userns disabling, or `close_range(CLOSE_RANGE_CLOEXEC)` support blocks the
launch. The installer does not change kernel policy or grant setuid privileges.

Ubuntu 24.04 and newer set `kernel.apparmor_restrict_unprivileged_userns=1`.
Its `bwrap-userns-restrict` profile strips capabilities from everything
`/usr/bin/bwrap` starts, so the reviewer's nested candidate sandbox fails
preflight (`unpriv_bwrap` denies `sys_admin`). A local override cannot lift that
deny. Run host-setup with `APPARMOR_BWRAP=1` to opt in to an agentc-only
Bubblewrap instead:

- it copies `/usr/bin/bwrap` to `/opt/agentc/bin/bwrap` as `root:agentc-bwrap`
  with mode `0750`, and adds only `agentc-impl` and `agentc-rev` to that group;
- it loads `/etc/apparmor.d/agentc-bwrap`, whose children inherit it;
- it sets `bubblewrap` in `supervisor.toml` to the copy.

The host-wide restriction stays on for every other account. The copy does not
follow distribution updates, so re-run host-setup after a Bubblewrap upgrade.
The containment suite fails while the copy differs from `/usr/bin/bwrap`, or
while the group holds anyone but the two role accounts. A setup run without
`APPARMOR_BWRAP=1` removes the copy, the profile and the group, as does
`--uninstall`.

The opt-in gives the role accounts what an unrestricted host (such as Debian)
already allows: a user namespace with capabilities inside it. Claude launches
stay fenced: the implementer sandbox and the reviewer's nested candidate
sandbox both disable further user namespaces, and Codex reviewers are
refused. Codex implementers, which run without Bubblewrap, can reach the copy
like any program on a Debian host can reach `/usr/bin/bwrap`.

The host root and run directory are read-only. The role's other runs are hidden:
an empty tmpfs replaces its `runs/` directory and only the launch's own run is
bound back. The implementer's current clone
is writable; the reviewer's clone remains read-only. Each launch separately
mounts its home, Cargo home, coordinator state, temporary directory, and build
directory writable. Their parents stay read-only, so an agent cannot rename the
Cargo directory around its read-only config overlay. The root Cargo seed and
persistent Claude settings are mounted over the per-launch Cargo config and
both persistent and generated Claude settings. `CLAUDE.md` remains read-only.
Nothing in the persistent Claude directory is writable, and the launch gets
its login only as `CLAUDE_CODE_OAUTH_TOKEN`. Stdout and stderr use private files opened by the supervisor;
run metadata, prompt, lifecycle markers, and output paths remain read-only to
filesystem writes from the sandbox. Claude's stdin is a sealed Linux memory
snapshot of at most 16 MiB, with writing, growth, shrinking, and seal changes
disabled. The host prompt file descriptor is closed before spawn, so reopening
fd 0 through procfs cannot modify the original prompt. Oversized prompts or
unavailable memfd sealing fail closed; Codex's stdin behavior is unchanged.

New local clones use `--no-hardlinks`. Preflight refuses multiply-linked files,
special files, or cross-device descendants inside writable trees. Mount roots and seed
paths cannot contain symlinks. Repository symlinks are retained, but their targets
remain subject to the mount boundary. Before exec, the supervisor marks every
descriptor above stderr close-on-exec so inherited host file or directory handles
cannot bypass read-only mounts. Claude gets a fresh PID namespace and procfs,
an isolated `/dev`, no capabilities, no-new-privileges, and a new terminal
session. Implementer launches also get disabled nested user namespaces and a
read-only procfs; reviewer launches keep both available only so they can start
the candidate sandbox below. Namespace teardown kills detached
children; only an observed wrapper exit makes the run eligible for retention.

Each Claude launch also gets its own network namespace (R-P3b.4), so it cannot
reach any host loopback listener, whether the other agent account's or the owner's.
It still needs two host services, which the supervisor relays into the namespace
on their usual loopback ports. One is the egress proxy (`egress_listen`). The
other is a verifying reviewer's staging coordinator, when its URL is on loopback.
For each service, the launching supervisor listens on a Unix socket in
`$RUN/net` and connects only to that service's address, so the host firewall
still applies. Inside the namespace, `agentc-supervisor netns-relay` listens on
the same port, forwards to the socket and runs the harness. Nothing else crosses
into the namespace; a launch's own test servers stay private to it. Relayed ports
must be IPv4 loopback addresses with a port of at least 1024, because the relay
binds them unprivileged. A staging URL that names loopback in a form the relay
cannot carry faithfully is refused rather than silently left unrelayed: userinfo,
IPv6, shorthand IPv4 such as `127.1`, or a default or privileged port. Preflight
requires the supervisor binary in `bin_dir` to be root-owned, starts a namespace
once, and runs that binary's relay with the launch's ports, which refuses an
older binary without the relay. Codex launches are not wrapped and still use the host
namespace, so the firewall keeps its loopback ephemeral-range rule for them. This protects processes launched through
the supervisor. An already running, unconfined process with the same host uid
must be stopped before adoption; it is not fenced by another process's mounts.
Codex retains its existing native workspace-write profile and persistent
`CODEX_HOME`; these B3 checks do not establish additional Codex confinement.

## Reviewer candidate-code isolation

A reviewer builds and tests the implementer's candidate, so its Bash commands
may run hostile `build.rs`, test or UI-script code. Claude reviewer launches set
`CLAUDE_CODE_SHELL_PREFIX` to a generated `$RUN/candidate-shell`, read-only inside
the launch, and Claude Code runs every Bash command through it. Each command runs
in a second, nested Bubblewrap: the whole state directory is replaced by an empty
tmpfs, and only the current clone (read-only), the candidate's own home and
temporary directory, the run's Cargo home and build directory (writable), and
`verification.json` return. The
Claude configuration stays readable for shell snapshots and holds no login; the
role's `claude-token` lies under the hidden state directory, and
`CLAUDE_CODE_OAUTH_TOKEN` is unset. Coordinator state, other runs and clones, Codex state and the
verification login stay hidden; provider, GitHub and TypeSafe key variables are
unset; procfs is read-only and no further user namespace can be created. Each
command gets its own PID namespace, so a process it backgrounds ends with it.
Preflight starts the nested sandbox once and fails closed if the kernel refuses.

The reviewer's generated `settings.json` also keeps Claude Code's own Bash
sandbox on. That sandbox is active only on hosts with `socat` installed. When it
is active, it sends Bash network traffic through its own proxy, which in `-p`
mode refuses every host missing from `sandbox.network.allowedDomains` with
`CONNECT 403`. The egress proxy never sees those requests. The reviewer list is
therefore exactly the Cargo registry: `crates.io`, `index.crates.io` and
`static.crates.io`. The egress allowlist still applies on top of this list.
The same sandbox also makes everything outside the clone and its own temp
read-only, including the run's Cargo home, build directory and candidate
home. The settings therefore grant `sandbox.filesystem.allowWrite` on the
role's `<state_dir>/rev/runs`; Claude Code takes no globs there, and every run
shares one persistent file. That grant widens nothing: this outer sandbox
already hides other runs and keeps this run read-only apart from its own
writable directories. Without both settings, a reviewer on a `socat` host
cannot fetch or cache dependencies, and every Rust gate it runs fails.

Two more reviewer settings keep `candidate-shell` and the workspace tests
working under that sandbox (probed live on Claude Code 2.1.303 and 2.1.319,
2026-11-06):

- `sandbox.allowNestedUserNamespaces`: `candidate-shell` is a nested
  Bubblewrap and needs its own user namespace. From 2.1.319, Claude's sandbox
  denies one by default, and every reviewer command fails with
  `bwrap: No permissions to create new namespace`. Claude warns that the
  setting lets commands get around its file deny rules, but a reviewer's file
  isolation comes from the outer sandbox and `candidate-shell`, not from
  Claude's sandbox. Candidate code itself still cannot nest: `candidate-shell`
  keeps `--disable-userns`. 2.1.303 nests either way and ignores the key.
- `sandbox.network.allowAllUnixSockets`: the sandbox otherwise blocks
  creating any Unix socket, so tests that serve on one fail with
  `Operation not permitted`. The per-path `allowUnixSockets` list has no
  effect on Linux, so this is the narrowest setting that works. Candidate
  code can then connect to host socket files the reviewer uid may open (the
  system D-Bus socket, for example); the network namespace still hides
  abstract sockets. That is the same socket access as on a host without
  `socat`, where Claude's sandbox is inactive.

The containment suite drives the real pinned Claude, with its sandbox on and
the installed reviewer settings, through one Bash command without an LLM: a
loopback stand-in API (`fake-messages-api.py`, kept beside the suite) answers
with that tool call. The command must start a Bubblewrap with
`candidate-shell`'s flags and bind a Unix socket; on a host without `socat`
the suite notes that the sandbox is inactive instead. After a supervisor
upgrade that changes these settings, re-run host-setup before launching
reviewers: preflight refuses a reviewer whose installed `settings.json`
differs from the generated one.

Codex has no equivalent per-command hook, so Codex reviewer launches are refused.
Candidate code can no longer read the long-lived verification login. Instead,
per run (decisions U18 and U22), the supervisor signs in to the staging
coordinator with that login before the harness starts. It hands candidate
commands only the new browser session's cookie, in a read-only
`$RUN/verification-session.json`, and signs the session out when the launch
ends. A missed sign-out, such as a supervisor crash, is bounded by the
coordinator's fixed 12-hour session lifetime. If sign-in fails, the launch
fails. The reviewer harness itself no longer sees the logins either: its
sandbox mounts an empty tmpfs over the reviewer's `verification` directory.
Loopback staging is reached directly; any other staging host must use https
and is reached through the egress proxy. This uses the Agent Coordinator's
own login API, so it serves coordinator staging only.

Candidate code gets a private home mounted over the harness's `$HOME`, so planted
`.gitconfig` or `.profile` files never reach the harness's own git and login
shells. The build and Cargo directories remain shared with the harness, so a
candidate command could move the harness's tracked working directory into one of
them, where a git command the harness runs outside the prefix might apply a
candidate-written filter with the reviewer's login. To prevent that,
`candidate-shell` resets the tracked directory to the clone after every command.
It runs a command only if the command ends with Claude Code's
`pwd -P >| <file>` step naming a file directly inside the harness's `$RUN/tmp`,
and otherwise refuses it with exit status 126. Once the nested sandbox has
exited and none of its processes remain, it writes the clone's path to that
file. Candidate commands get their own `$RUN/candidate-tmp` as `TMPDIR`, and the
harness's `$RUN/tmp` is an empty, throwaway tmpfs inside the nested sandbox, so no
candidate process, including a concurrent background command, can rewrite the
file. As a result, `cd` does not persist between reviewer Bash commands. An
instrumented owner run (a git shim logging its working directory) must still
confirm this against the pinned Claude Code release.

By default Claude Code moves a Bash call to the background after 10 minutes and
stops it 10 minutes later, less than a cold build and test run can take. A
reviewer launch therefore sets `BASH_MAX_TIMEOUT_MS` to a minute more than
`candidate-shell`'s own limit on one command.

Each command also gets its own sandbox and PID namespace, so a command a reviewer
starts in the background (`cmd &`) is killed when its call returns. Every
process other than the command's shell that is still alive when the command ends
is named in a warning on stderr (`Background jobs do not survive a
candidate-shell call`); the exit status is unchanged. The reviewer contract tells
reviewers to run the gate in the foreground with the Bash tool's maximum
`timeout`. A command running past 35 minutes is stopped with exit status 252 and a
message, and once two commands in a row were stopped, `candidate-shell` refuses
every further command (exit status 126) and tells the reviewer to return its
verdict, so a review that cannot make progress ends in bounded time. The count
lives in `$RUN/tmp/candidate-stuck`, outside the nested sandbox, and any command
that ends in time resets it.

Local tests exercise actual Bubblewrap with a mock Bash harness, including
cross-run writes, seed replacement, hard links, inherited descriptors, and child
cleanup. The root containment suite also uses mock harnesses. For each role it
runs one real `agentc-supervisor launch` from a temporary root-owned bin
directory whose `claude` is a mock: inside the launch's network namespace it
must reach the egress proxy through the relay (for the reviewer, also from a
candidate command) and must not reach the network directly. A second bin
directory whose supervisor cannot relay must fail preflight. A role with no
`claude-token` gets a dummy one (`root:agentc-<role>` mode 0440) for the run,
so these mock legs pass preflight before the owner installs real tokens. On
exit the suite removes only the dummies it created, and only while they still
hold the dummy text. If that cleanup never ran (SIGKILL, power loss), the next
run reports the leftover dummy as a `FAIL` with the command that removes it. The
suite never prints a token and compares an existing one with the dummy only
when its size matches. If installing a dummy fails, the suite removes its
partial file and stops. For each role the
suite checks the token's owner and mode, that only that role can read it and
nobody can write it, that the launch received `CLAUDE_CODE_OAUTH_TOKEN`, and
that a reviewer candidate command can neither read the token file nor see that
variable. With a dummy it prints a `NOTE` that real-token authentication is not
exercised. For every role it checks that `claude-config` refuses new entries,
including the `.oauth_refresh.lock` directory. Host installation,
authenticated Claude runs, and nested harness/browser sandbox compatibility
remain owner verification work. No authenticated harness or
native Codex success is claimed by these tests.

The real-Bubblewrap tests (the `sandbox` unit tests and the `launch_relay` and
`netns_relay` integration tests) run `/usr/bin/bwrap` unless
`AGENTC_TEST_BWRAP` names another binary. With `--cargo-test`, the suite sets it
to `/opt/agentc/bin/bwrap` when host-setup installed that copy, because Ubuntu's
AppArmor restriction refuses the unconfined `/usr/bin/bwrap` to `agentc-impl`.
Inside `codex sandbox`, Bubblewrap cannot nest: the uid mapping hides its root
ownership and user namespaces are unavailable. The suite's Codex leg therefore
sets `AGENTC_TEST_NESTED_SANDBOX=1`, and those tests return early with a
`note: skipping <test>` line, written straight to stderr so it appears in the
leg's log without `--nocapture`. The suite fails the leg if that log has no such
note. `CODEX_SANDBOX` or
`CODEX_SANDBOX_NETWORK_DISABLED` has the same effect. Without one of these
variables, a Bubblewrap that cannot run fails the tests; the launch-time
Bubblewrap checks are unchanged.

### The in-launch gate

The supervisor also sets `AGENTC_TEST_NESTED_SANDBOX=1` in the environment of
every launch, implementer and reviewer, Claude and Codex, so the gate a role
runs inside its sandbox skips what that sandbox cannot provide. Besides the
real-Bubblewrap tests (no nested user namespaces there), the `push_helper`
tests and the `preflight` push-socket test skip because their fixtures live
under `/tmp` for short socket paths, and a launch's `/tmp` is the host's,
mounted read-only. The `sandbox` mount-audit test skips because it binds a
socket deep under `$TMPDIR`, and a launch's long `$TMPDIR` pushes that path
past the kernel's 108-byte limit. Each skip prints its
`note: skipping <test>: <reason> (AGENTC_TEST_NESTED_SANDBOX is set)` line.

Both role contracts define that in-launch gate: `cargo fmt --all -- --check`,
`cargo clippy --workspace --all-targets --locked -- -D warnings` and
`cargo test --workspace --locked` (or the repository's own equivalents), plus
any other gate script that can run in the sandbox, with each nested skip
reported as skipped rather than passed. The reviewer judges "full gate green"
by that gate. The skipped tests are not dropped: the project's required checks run
them on an ordinary runner, and the integrator requires those checks green on the
integrated revision before it lands anything. Outside a launch, without a
marker, every one of these tests runs and fails loudly when its host resource
is missing.

To reproduce a launch's view locally, run the workspace tests in a read-only
Bubblewrap root as your own account, with the variable set and only the
target, home and temporary directories writable, for example
`bwrap --unshare-user --disable-userns --unshare-net --ro-bind / / --proc /proc --dev /dev --bind <target> <target> --bind <tmp> <tmp> --setenv TMPDIR <tmp> --setenv AGENTC_TEST_NESTED_SANDBOX 1 cargo test --workspace --locked --no-fail-fast`
from the checkout (prebuild the tests first, since the sandbox has no
network), or under `codex sandbox` as the containment suite's Codex leg does.

### Reviewer headless browser

A verifying reviewer gets the configured `browser` as `CHROME_BIN`. Host-setup
installs Playwright's Chromium headless shell for it and writes its path to
`browser` in `supervisor.toml`. The shell is pinned to Playwright v1.63.0's
`chromium-headless-shell` (Chrome for Testing 153.0.8010.12, browser revision
1243) for x86-64 and ARM64:

| Architecture | Download | SHA-256 |
| --- | --- | --- |
| x86-64 | <https://cdn.playwright.dev/builds/cft/153.0.8010.12/linux64/chrome-headless-shell-linux64.zip> | `a9da028861a0cf789ff25c2fed45f5f1aaf969ed9247835b6a7821a4f7af9d1d` |
| ARM64 | <https://cdn.playwright.dev/builds/cft/153.0.8010.12/linux-arm64/chrome-headless-shell-linux-arm64.zip> | `d433c45172c7836e38124fe545f767b02210bfb43a6262f08a297473a8e91c99` |

The x86-64 zip is byte-identical to Google's Chrome for Testing build of the
same version. Host-setup downloads the zip as root, refuses it unless the
checksum matches, and unpacks it `root:root` (directories `0755`, files
`0644`) under `/opt/agentc/browsers/1243/`, with a `.manifest` of every file's
SHA-256. A re-run re-hashes the tree against that manifest (about two seconds),
reinstalls it if any file changed, is missing or was added, and deletes other
revisions. When the dynamic loader cannot
resolve one of the shell's libraries, host-setup installs Playwright's Chromium
runtime package list with `apt-get` (the `t64` names on Ubuntu 24.04+ and
Debian 13+), plus `fonts-liberation`. With `APPARMOR_BWRAP=1` it also loads
`/etc/apparmor.d/agentc-browser`. Like Ubuntu's own profile for Chrome, that
profile is unconfined except that it allows user namespaces, so the shell can
start its own sandbox under the restriction. It attaches only to the pinned
executable, but grants user namespaces to every account that runs it. So, as
with the agentc Bubblewrap copy, host-setup first makes the executable
`root:agentc-bwrap` mode `0750`, runnable only by `agentc-impl` and
`agentc-rev`, and then loads the profile. Implementers keep access for their
own UI checks. Without `APPARMOR_BWRAP=1`, host-setup unloads the profile first
and then makes the executable `root:root` mode `0755`.

`browser` is chosen in this order:

1. the pinned headless shell, when installed;
2. a non-snap `/usr/bin/chromium`, `/usr/bin/chromium-browser` or
   `/usr/bin/google-chrome`;
3. the in-code default, `/usr/bin/chromium`.

A snap wrapper is never chosen. Ubuntu's `chromium-browser` is one: a snap
cannot run as `agentc-rev` outside a login session. Set `HEADLESS_SHELL=0` to
skip the shell, for example on a host without UI verification: host-setup then
deletes `/opt/agentc/browsers` and the profile, so `browser` falls back to a
system browser. Architectures other than x86-64 and ARM64 get the same
treatment. `--uninstall` also removes both. The containment suite fails if
`browser` is a snap wrapper. It also fails if the pinned shell's mode is wrong:
`750 root:agentc-bwrap` with the profile loaded, else `755 root:root`. With the
profile, it also fails if `agentc-egress` or `agentc-push` can run the shell.
With a staging coordinator running, the suite also has `agentc-rev` render the
staging dashboard with that browser.

## Implementer candidate-push helper

An implementer launch publishes its candidate through `agentc-push`, a helper
that runs as its own unprivileged account and alone can read the push App key
(decision U25). Root starts both the helper and the launch with
`agentc-supervisor launch-root`, which takes the same launch arguments as
`launch` plus `--task <id>` (required for an implementer):

```sh
sudo /opt/agentc/bin/agentc-supervisor launch-root --role implementer --harness claude \
  --clone <clone> --run <run> --task <task-id>
```

`launch-root` refuses to run unless it is root, and checks the host first:
the installed `agentc-supervisor` must be root-owned and not
group/world-writable and the role account must exist; for an implementer, so
must the helper binary, its root-owned configuration file and the helper
account. It then creates a per-launch
directory, `<state_dir>/push/<session-id>/` (root, mode 0711), which holds
`sock/` (helper account and implementer group, mode 2750, so the helper's 0660
socket `sock/push.sock` is reachable only by the helper and implementer
accounts and root) and `work/`
(helper account, mode 0700, the helper's home and private repository). Only
root writes `<state_dir>/push`, so no agent account can rename or replace a
path root creates or removes there. The run directory must already exist and
the published socket path may be at most 93 bytes, because the helper first
binds a slightly longer staging name.

It digests every token in the implementer's coordinator credential files,
`$RUN/state/coordinator/credentials.toml` and
`<state_dir>/impl/coordinator/credentials.toml` when present, and passes the
SHA-256 digests to the helper as `--known-digest`, so a candidate carrying that
token is refused. These files and the helper's log, `$RUN/push-helper.log`
(root-owned, mode 0600), are opened one path component at a time without
following symlinks. The helper runs as the helper account with only `PATH`,
`LANG` and `HOME` (its `work/` directory) set and `--parent-pid` naming
`launch-root`, which waits up to 10 seconds for the socket and fails the launch
if the helper exits first. The launch then runs as the implementer, with only
`PATH`, `LANG` and the role's home as `HOME`, as `agentc-supervisor launch
--session-id <id> --task <task-id> --push-socket <socket>`. The session id is
also the helper's launch id, so the candidate ref is
`refs/agent-coordinator/candidates/<task-id>/<session-id>`; it publishes one
commit there and never moves it. `checkpoint --push-wip` requests instead go to
create-only refs `refs/agent-coordinator/candidates/wip/<task-id>/<session-id>/<sha>`,
which the helper also derives itself, never updates or deletes, and which do not
spend the candidate. The request cannot name any other ref. `launch` checks
that the socket is an implementer's, absolute, at most 93 bytes long and a
socket in a launch's `sock/` directory directly under `<state_dir>/push`, and
exports it as `AGENT_COORDINATOR_CANDIDATE_PUSH_SOCKET`. A Claude launch's
sandbox replaces `<state_dir>/push` with an empty tmpfs and binds back only its
own socket directory, read-only, so it cannot reach another launch's helper.

Codex launches are not sandboxed this way: they run in the host namespace as
the implementer account, which is in every implementer socket directory's
group, so file permissions alone would let a Codex implementer reach the
helper of any other implementer launch running at the same time (each run's
`.state-started` file holds its session id). The helper therefore serves only
its own launch: for every connection it reads the client's process id from
the socket (`SO_PEERCRED`) and walks the parent ids in `/proc` up to the
`launch-root` that spawned it, refusing any other client with "connection is
not from this helper's launch" before minting a token or reading the request.
Leftover processes stay inside that tree, since `launch` is their subreaper. A
client whose process id or ancestry cannot be read is refused. The check names
the client process at connect time; with no pidfd for the peer on the
supported kernels, a client that exits and whose process id is reused by a
process of the launch in between is not excluded, which a separate launch
cannot arrange on purpose. The check reads `/proc`, so a host that mounts it
with `hidepid` makes the helper refuse every client: safe, but every push fails.
Codex implementers share one account in the host namespace, so on a kernel
with `kernel.yama.ptrace_scope=0` one could attach to a process of a
concurrent launch and connect from inside that launch's tree. Ubuntu sets
`ptrace_scope` to 1, but Debian leaves it at 0 (mxmini reads 0), so set
`kernel.yama.ptrace_scope=1` in `/etc/sysctl.d/` on every supervised host before
running Codex implementers concurrently.

Every harness, Codex included, starts with `no_new_privs`, so no setuid,
setgid or file-capability binary can raise its privileges. The `launch`
command is the child subreaper of its harness: processes the harness leaves
running, even detached with `setsid` or a double fork, are re-parented to it
and killed, whole tree at once, once the harness exits and before the run is
marked finished, or as soon as a launch is refused (a preflight probe's
leftovers included). The supervisor reports on standard error what it
found, by command name, in one informational line such as
`agentc-supervisor: reaped 3 exited launch processes (bwrap x3)`. Exited
processes are expected: each Bubblewrap run (the two preflight sandbox
probes, the project setup when one is configured, and the harness) exits as
soon as its PID-namespace init reports the command's status, usually without
reaping that init. By then the init has exited and the kernel has killed
everything else in the namespace; the init re-parents to `launch` as a
zombie and is only reaped, so a Claude launch reports up to one per
Bubblewrap run. A `killed N leftover launch processes (…)` part instead
names processes that were still running, such as a Codex harness's detached
children, and is worth a look when it recurs. Preflight version checks and
sandbox probes also run with `no_new_privs`, so a probe passes only if the
launch itself can run.
`launch-root` is a subreaper too, so a Codex harness that kills its own
`launch` process (they share an account) still has its leftovers killed when
`launch-root` finishes.

When the launch ends, whatever its outcome, `launch-root` sends the helper
SIGTERM, kills it if it has not exited within 5 seconds, removes the per-launch
directory and exits with the launch's exit code; a failure to stop the helper
or remove the directory is reported as a warning and does not replace that
code. If `launch-root` itself is killed, the helper ends with it (it asks for a
parent-death signal). The next implementer `launch-root` removes any
per-launch directory whose lock no running `launch-root` holds, and any
half-built `.new-` directory. It sweeps and builds while holding
`<state_dir>/push/.sweep` locked, so concurrent `launch-root` runs never sweep
each other's directories. A reviewer launch gets no helper: `launch-root` only runs
it as the reviewer account.

The `[push_helper]` table in `/etc/agentc/supervisor.toml` overrides the
in-code defaults shown below. The helper binary must be root-owned with
root-owned, non-group-writable parents; on Debian `/usr/local/bin` is often
group `staff` and group-writable, so the default is beside the other pinned
binaries. `deploy/agentc/host-setup.sh` installs it there and writes this table
above the `KEEP` line, where each re-run replaces it:

```toml
[push_helper]
program = "/opt/agentc/bin/agentc-push"
# config = "/etc/agentc/push.toml"
# user = "agentc-push"
```

### Setting up the helper host

`deploy/agentc/host-setup.sh` prepares everything except the App key:

- the `agentc-push` system account, with its own group, no home and no login
  shell. If the account already exists, the script stops with an
  owner-repair message unless its uid is not 0 and not that of `agentc-impl`,
  `agentc-rev` or `agentc-egress`, its shell is `nologin` or `false`, and its
  only group is `agentc-push`;
- `/opt/agentc/bin/agentc-push` (root, mode 0755), copied from `PUSH`, which
  defaults to `agentc-push` beside `SUPERVISOR`;
- `<state_dir>/push` (root, mode 0711);
- `/etc/agentc/push.toml` (root, group `agentc-push`, mode 0640), written only
  when absent, from `PUSH_APP_ID` (default 5168037), `PUSH_INSTALLATION_ID`
  (default 167333814) and `PUSH_REPOSITORY` (default `REPO_URL`, this
  repository); `private_key` keeps its default, `/etc/agentc/push-app.pem`. An
  existing file is never rewritten; the script stops unless it is a root-owned,
  single-link regular file that is not group/world-writable and `agentc-push`
  can read;
- if `/etc/agentc/push-app.pem` exists, mode 0400 and then owner
  `agentc-push:agentc-push`, so only the helper account can read it. The script
  never reads, prints, copies, creates or fetches the key; it refuses a symlink
  or a hard-linked key.

The helper account is not in the agent firewall's uid set: it reaches
`api.github.com` and `github.com` directly, not through the egress proxy.

The owner's one-time steps on the helper host:

1. Build the binaries, including the helper (part of the `agentc-integrator`
   package):

   ```sh
   cargo build --release --locked -p agentc-supervisor -p agentc-integrator -p coordinator-cli
   ```

2. Place the push App's private key at `/etc/agentc/push-app.pem` (root, mode
   0400), never in the repository. Each host gets its own key generated in the
   App's settings.
3. Run `sudo SUPERVISOR=target/release/agentc-supervisor
   CLI=target/release/agent-coordinator deploy/agentc/host-setup.sh` (or re-run
   it after placing the key, which hands the key to `agentc-push`). Without a
   key it prints that step instead; launches still start, but every candidate
   push fails.
4. Run `sudo deploy/agentc/containment-suite.sh`.

`host-setup.sh --uninstall` first, while the agent firewall is still in
place, retires the agent and `agentc-push` accounts: it disables their
lingering, kills every process running under them (real or effective uid),
and removes their crontabs, `at` jobs and the files they own in `/tmp`,
`/var/tmp` and `/dev/shm` (symlinks themselves, never their targets), then
deletes them. It then stops the egress service, retires the egress account
the same way, removes the firewall and, by explicit path, the files and
directories the script installs. It warns about anything it could not remove. It keeps
`/etc/agentc/push-app.pem` for the owner to delete: once `/etc/agentc` and its
parents are root-owned and not group/world-writable, a single-link regular key
is returned to root (mode 0400), and a symlinked or hard-linked one is left
untouched and reported. It also leaves anything else in `/opt/agentc`,
`/var/lib/agentc` and `/etc/agentc`, such as the integrator's binary, state, configuration and keys,
or an owner-placed `shadow-credentials.toml`. Each of those directories is
removed only once empty.

Local tests run `launch-root`'s steps as the test's own account against stub
helper and supervisor programs. Switching accounts needs root, so the root
containment suite covers it. Its push leg runs real implementer `launch-root`s
from a temporary bin directory whose `claude` is a mock and whose helper
configuration cannot mint a token (no key file, an unreachable https API), so
nothing reaches GitHub. With the helper serving, it checks:

- the helper process runs as `agentc-push` with exactly that account's groups;
- the socket is mode 0660 `agentc-push:agentc-impl`, in a mode 2750
  `sock/` directory of a mode 0711 root launch directory;
- `agentc-impl` can connect to the socket and `agentc-rev` cannot;
- inside the sandbox, the mock harness gets
  `AGENT_COORDINATOR_CANDIDATE_PUSH_SOCKET`, can connect to it, and sees no
  launch directory under `<state_dir>/push` but its own, holding only `sock/`.

After the launch it checks that `launch-root` exited 0, the launch directory is
gone and the helper exited. A first `launch-root`, killed with SIGKILL while its
harness waits, must take its helper with it and leave its directory, which the
next `launch-root` must sweep. When `/etc/agentc/push-app.pem` exists, it must be
mode 0400 `agentc-push:agentc-push`, readable by `agentc-push` and by neither
agent account; without it those checks are skipped.

## Bringing up a supervised host

This is the owner's ordered checklist for preparing a host to run supervised
launches, such as oracle-1 as the primary pilot host (decision U6). Steps
that have background link to the section that explains it. All steps that
need root are the owner's; an agent only prepares commands and reads the
pasted output. Stop at the first step that fails.

Prerequisites: at least one of the owner's `claude` and `codex` at
`~/.local/bin`. Each one found is installed, pinned and prepared for both role
accounts; one that is absent is skipped, with one line saying so, and
leaves no `/opt/agentc/bin` copy, no pin and no role setup (the containment
suite reports its checks as SKIP). host-setup refuses, before changing the
host, when neither is installed or when a role in `supervisor.toml` or
`E2E_HARNESSES` names one that is not. Without Claude, set `[run] harness =
"codex"`. Bubblewrap 0.8 or newer, and, for UI verification, `node` on `PATH` or
named by `NODE=`. The installer downloads the pinned reviewer
[headless browser](#reviewer-headless-browser) and may `apt-get` its libraries.

1. **Build on the host from one clean revision.** The published release
   packages are x86-64 only, so an ARM64 host such as oracle-1 builds its own
   binaries. Use a clean, detached checkout of the current `main`:

   ```sh
   git -C ~/src/agent_coordinator fetch origin
   git -C ~/src/agent_coordinator worktree add --detach ~/src/worktrees/agentc-host origin/main
   cd ~/src/worktrees/agentc-host && export CARGO_TARGET_DIR=$PWD/target
   cargo build --release --locked -p agentc-supervisor -p agentc-integrator -p coordinator-cli
   ```

   The `agentc-integrator` package also builds the `agentc-push` helper. An
   integrator already installed on the host
   ([integrator cutover](../docs/integrator-cutover.md)) keeps its own binary,
   state and configuration; nothing here touches them.
2. **Stop role processes,** then run the installer. On Ubuntu 24.04 and newer,
   opt in to the agentc-only AppArmor profile
   ([write confinement](#claude-runtime-write-confinement)):

   ```sh
   sudo APPARMOR_BWRAP=1 SUPERVISOR=target/release/agentc-supervisor \
     CLI=target/release/agent-coordinator deploy/agentc/host-setup.sh
   ```

   It must exit 0. Keep its printed manual steps.
3. **Per-role Claude tokens.** Check that `/var/lib/agentc/impl/claude-token` and
   `/var/lib/agentc/rev/claude-token` are `root:agentc-<role>` mode 0440. If a
   role has none, or the installer warned about a leftover dummy, install one
   ([Claude token](#claude-token-for-agent-accounts)). Codex roles log in
   with the `codex login` command the installer printed.
4. **Push App key.** Each host gets its own key, generated in the push App's
   settings. Place it at `/etc/agentc/push-app.pem` (root, mode 0400), then
   re-run step 2 so it is handed to `agentc-push`
   ([helper host](#setting-up-the-helper-host)).
5. **Coordinator credentials.** In the dashboard, issue `class=supervised`
   credentials for the project: write access for the implementer and read
   access for the reviewer. Save each as
   `/var/lib/agentc/<role>/coordinator/credentials.toml` (mode 0600, owned
   by the role).
6. **Staging for UI verification.** The simplest setup runs the staging
   coordinator on this host, which candidates reach on loopback through the
   launch relay; an https staging coordinator on another host is reached
   through the egress proxy instead
   ([reviewer isolation](#reviewer-candidate-code-isolation)).
   Run `deploy/agentc/staging.py up` as the owner, run the
   commands `deploy/agentc/staging.py credentials` prints, and add its
   `[verification.<project-id>]` entry below the `KEEP` line in
   `/etc/agentc/supervisor.toml`.
7. **Containment suite,** including the build-under-containment leg:

   ```sh
   sudo deploy/agentc/containment-suite.sh --cargo-test
   ```

   Pass means rc 0 and no `FAIL`. A `NOTE` about a dummy token means step 3
   is unfinished. `SKIP` is acceptable only for a leg whose input this host
   lacks by design; record the reason. A harness that is neither installed
   nor pinned has all its checks reported as `SKIP`; one that is pinned but
   missing, or reports another version, still `FAIL`s.
8. **Record the evidence** outside Git. Paste the installer's and the suite's
   summaries, with the binaries' commit, into the bring-up task, then remove
   the build worktree with `git worktree remove`.

A host prepared this way can run `agentc-supervisor launch-root` by hand, or
claim work unattended with the live loop below.

## Live supervisor loop

`agentc-supervisor run` (as root) is the P3b pilot-core loop for one host.
Each poll it:

1. refuses to claim while the filesystem holding `/var/lib/agentc` has less
   than `[run] min_free_mib` free (default 20480);
2. reads `next` for the implementer with
   `/var/lib/agentc/impl/coordinator/credentials.toml`, for the project named
   by `.agent-coordinator.toml` on the mirror's `[run] branch` (default
   `main`), or by `[run.binding]` when the host configuration sets it
   ([staging](#running-the-loop-against-staging));
3. for a `claim_task` suggestion, fetches `/var/lib/agentc/mirror.git` and,
   as `agentc-impl`, clones its branch head to `impl/clones/<session>` and
   prepares `impl/runs/<session>`. The clone gets a repository-local commit
   identity from `[run] git_name` and `git_email` (default `agentc
   implementer` / `agentc-impl@agentc.invalid`), since the agent may not run
   `git config`. The loop copies the credential into the run's
   coordinator state (`state/coordinator/credentials.toml`, or
   `state/coordinator/<project_name>/config/credentials.toml` when the
   binding sets `project_name`, which is where the CLI then looks);
4. as `agentc-impl`, connects a coordinator session named after the launch
   and claims the task with `agent-coordinator claim`; the launch gets the
   same session through `AGENT_COORDINATOR_SESSION`;
5. writes the launch record `/var/lib/agentc/launches/<session>.json` (the
   attempt, its generation and this boot's id). Then, in the same session as
   `agentc-impl`, it runs `agent-coordinator worktree prepare`, which adds
   the attempt's checkout as a worktree of the clone at
   `impl/clones/<session>/agentc-checkout` (branch `agentc/<session>`, at
   the cloned revision; the clone's `info/exclude` hides it) and registers
   it for the attempt, so `submissions code --checkout` accepts it. It writes
   the prompt: the implementer contract
   (`crates/supervisor/contracts/implementer.md`, at most 1,500 words) with
   the attempt, its generation and the checkout filled in, the task title
   inside `<task-title>` tags and the repository's `AGENTS.md` and
   `CONTRIBUTING.md` appended inside `<repository-instructions>` tags as
   data. Closing tags inside the data are defused, whatever their case. The
   agent commits in the checkout and submits with `submissions code`, which
   publishes the candidate through the push helper. A failed registration or
   prompt releases the attempt with a handoff. The loop then spawns `launch-root` in a
   process group of its own, and adds the launch's pid and `/proc` start time
   to the record;
6. renews the attempt while the launch runs (see below), and releases it with
   a handoff summary once the launch exits or fails to start; an attempt the
   agent already submitted or released is left as it is;
7. removes the clone and the run directory once the run is terminal (or never
   started), then the record; a started run without a terminal record is kept
   for recovery;
8. rewrites `/var/lib/agentc/heartbeat.json` (poll count, time, outcome) after
   every poll, and every 30 seconds while an implementer or reviewer launch
   runs, adding `"launch": {"role", "task"}`. A poll's heartbeat has a `state`:
   `idle` (nothing offered), `stopped` (a host-wide admission stop: recovery
   pending, disk, kill switch, vendor or cost admission, or the total strike
   limit; `stop` gives the reason and `next` was not asked), `held` (every task
   `next` could offer is held on this host by its own strikes; `hold` names the
   first holds), `launched` or `failed`. `skipped_holds` lists (at most 20, with
   `skipped_hold_count` the full number) the locally held tasks the poll passed
   over, whether or not it then launched something else. While a launch runs the
   heartbeat says `"state": "busy"` and `"outcome": "Busy"`, and the previous
   poll's outcome moves to `last_outcome`, so an earlier `Refused` or `Held`
   result is never mistaken for the host's present state. The poll count stays
   that of the last finished poll. The heartbeat holds task ids and reasons
   only, never credentials, session proofs or harness logs. A heartbeat older
   than the canary's 300 seconds therefore means a hung or stopped supervisor,
   not a long launch.

Renewal is progress-gated. At the service's `renew_after_seconds` cadence the
loop renews only while `launch-root` is alive, `$RUN/events.jsonl` (the
harness's event stream) changed in the last 15 minutes, the
attempt's last checkpoint is under 60 minutes old, and the launch is within
`[run] budget_minutes` (default 240). The checkpoint age comes from the
service's own claim and renew responses (`last_progress_at` against
`expires_at` less `lease_remaining_ms`), so it needs no extra call and no
local clock. Once a gate fails, the loop logs why, stops renewing and
drains the launch: SIGTERM to its process group, SIGKILL after `[run]
drain_seconds` (default 30), then a release whose handoff names the reason.
A hung harness therefore cannot hold the loop. A renewal the service
refuses for good (error `lease_expired`, `operation_not_permitted` or
`record_not_found`: the agent submitted or released the attempt, or it
expired or changed hands) drains the launch the same way at once. The loop
reads the attempt's state from the task: an attempt the agent submitted
counts as success and is not released (its cost is still recorded), while
any other ended attempt gets the usual release with the reason in its
handoff. Every other renewal failure (a network error, a 5xx, an unresolved
CLI journal) is logged with the CLI's exit code, error code and bounded
message, and retried under the same gates after a short backoff: 30 seconds,
doubling for each consecutive failure, capped at 5 minutes and at the cadence,
and reset by the next successful renewal. No retry runs once the launch drains.
A host suspend counts as elapsed time: after a suspend longer than 15 minutes the launch is drained
on resume (its lease has usually lapsed during the suspend anyway). A project
can also cap attempts on the service with the policy's `max_attempt_seconds`.

Before each poll the loop settles the records an earlier poll or loop left.
A launch recorded on this boot whose pid still runs with the recorded start
time may be alive: it is never respawned, and the loop claims nothing while
it lives. A record without a pid (the loop died between writing the record
and spawning) counts as alive for two minutes. Any other recorded launch has
its attempt released (unless that was done) and its clone, run and record
removed. A release that the service gave no answer to, for example while there is
no network, is tried again at every poll until it is answered; a request of the
session that was left unanswered before it is sent again first. If the lease
ran out meanwhile, the service refuses the release, the launch counts as settled
and the loop claims again; that task waits for a recovery. After five
releases that failed in another way the loop logs an error and leaves that
record alone until it restarts. To clear a stuck record by hand, check that
no `launch-root` for its session runs, release the attempt with
`agent-coordinator release` (or let the lease lapse), then remove
`/var/lib/agentc/launches/<session>.json`,
`/var/lib/agentc/impl/clones/<session>` and
`/var/lib/agentc/impl/runs/<session>`.

SIGTERM or SIGINT drains the loop the same way: it claims nothing new, drains
the running launch, releases the attempt with a handoff checkpoint and exits.
The unit uses `KillMode=mixed`, so systemd signals only the loop and kills
what is left only after it exits.

`agentc-impl` owns `coordinator/` and `runs/`, so root never follows a
symlink there. The credential is read, and the run's credential copy and
prompt are created, one path component at a time from the root-owned
`/var/lib/agentc/impl` without following a symlink. The file read must be a
regular, single-link file owned by `agentc-impl` of at most 64 KiB; a FIFO
is refused without blocking. Errors name the path, never the contents. The
instruction files are read as size-bounded blobs from the root-owned mirror
at the cloned revision, never from the clone. The event stream's modification
time is read the same way, from a regular file owned by `agentc-impl`, and
so are the run's `.state-started` and `.state-terminal.json` markers. The
clone and run are removed through a directory opened without following
symlinks. Launch records live in the root-owned state directory. Every
coordinator command run as `agentc-impl` (connect, claim, renew, release)
reads the repository binding from `/var/lib/agentc/coordinator-binding.toml`
(`AGENT_COORDINATOR_REPO_CONFIG`), a root-owned copy of the mirror's
`.agent-coordinator.toml` (or of `[run.binding]`), never the clone's
role-writable copy. The loop refuses to start when the binding's origin is
plain `http` to a host that is not loopback, or plain `http` on loopback
without `[run] allow_insecure_loopback = true`; only then do its own client,
its role commands and the reviewer's commands get
`AGENT_COORDINATOR_ALLOW_INSECURE_LOOPBACK`. An `https` origin never does,
whatever the setting.

### Admission, cost and project setup

After the disk check, each poll admits a claim only when all of these hold:

- the kill switch is not set: while `/var/lib/agentc/kill-switch` (`[health]
  kill_switch`) exists, in any form, the loop claims nothing, so creating it
  stops new claims within one poll. A path that cannot be checked (any error
  but "not found") counts as set. A running launch is not interrupted;
- the implementer has spent less than `[health] implementer_daily_usd`
  (default 150; 0 disables) in the last 24 hours, by the cost ledger;
- a vendor is usable. The `[run]` harness comes first, then the optional
  `[health.fallback]` (harness, model, effort). A vendor is skipped while a
  rate limit marks it exhausted, once its credential has expired, or when its
  own sign-in check fails: `claude auth status` with the role's token, or
  `codex login status`, run as `agentc-impl`. Only the check's exit code is
  used. A Codex vendor is also skipped for a project with a setup command
  (see below). The launch runs, and connects its session, with the chosen
  vendor, which its launch record keeps.

#### Choosing the vendor by remaining usage

By default a launch runs with `[run]` and changes vendor only after a failure,
as above. With `[health.selection] mode = "usage"` (implementers) or
`[health.reviewer_selection] mode = "usage"` (reviewers; the two are set
independently, and each uses its own role's account and credential) the
supervisor chooses before each claim the vendor whose account has more usage
left in its current limit window. The existing rules apply first to every
candidate and are not weakened: kill switch, daily caps, exhausted marks (a
reviewer's marks are its own, `reviewer-claude` and `reviewer-codex`),
credential expiry, the sign-in check, and that the harness is installed; a
vendor they rule out is never chosen. `mode = "claude"` or `"codex"` fixes a
role to one vendor, which is never switched, not even after a 429. With
`mode = "off"`, the default, and for a reviewer with no
`[health.reviewer_selection]`, nothing changes. Each vendor's model and effort
come from `[health.selection.claude]` / `.codex` (or the reviewer's), else from
`[run]` or `[health.fallback]` when they name that harness; a vendor with no
model is not a candidate.

**What each vendor reports.** The supervisor uses only the vendor's own CLI
or documented interface, as the role, and spends no inference to measure:

| Vendor | Figure | Where it comes from |
| --- | --- | --- |
| Codex | `usedPercent`, window length and reset time of the `primary` and `secondary` windows | `codex app-server`, JSON-RPC `account/rateLimits/read`, started as the role with its own `CODEX_HOME`; at most once per `cache_minutes` |
| Claude | utilization (fraction used) and reset time of the 5-hour and 7-day windows | none on demand: the role's long-lived token cannot read the account's usage endpoint, and the `anthropic-ratelimit-unified-*` headers come only with an inference request. The last `rate_limit_event` in a launch's own event stream carries them; the supervisor keeps the last one a launch of that role wrote |

The reading is the window with the least left. Readings are cached in
`/var/lib/agentc/usage.json` with the time they were read and the window's
reset time, so a poll inside `cache_minutes` (default 10) queries no vendor. A
reading older than `stale_minutes` (default 60), or whose window has reset
since, counts as unknown, as does a vendor that gives no figure or whose query
failed.

**The rule**, in order: a vendor known to have less than
`min_remaining_percent` (default 10) left is passed over while another is
known to have at least that much; if every remaining candidate has a fresh
reading, the one with more left wins, readings within one percentage point
tying; if any is unknown, `order` (default `claude`, `codex`) decides. An
unknown vendor is neither preferred nor excluded, and the 429 path remains the
backstop. The heartbeat (the poll's `vendor` entry and the busy `launch.vendor`
entry), the launch record and the cost ledger's `selection` entry give the
vendor that ran, the deciding rule (`fixed`, `only_usable`,
`below_minimum_skipped`, `more_remaining`, `tie_by_order`, `unknown_by_order`)
and every reading it saw, including the vendors ruled out and why. A reviewer's
connect identity (`agentc-supervisor-reviewer-<harness>`), its cost row and its
verdict parsing follow the harness that ran. All settings have in-code
defaults and appear commented in `supervisor.toml`.

Once a day the loop logs a warning for each credential expiring within
`[health] expiry_warn_days` (default 14). A Claude token's expiry is its
`claude-token` file's modification time plus `token_lifetime_days` (default
365); Codex refreshes its own login.

When a launch ends, the loop reads its `$RUN/events.jsonl`. A rejected Claude
`rate_limit_event`, a failed result reporting a 429 or usage limit, or a Codex
`error` or `turn.failed` naming one marks that vendor exhausted in
`/var/lib/agentc/vendors.json` until the reset time the event names, else for
`[health] exhausted_minutes` (default 60); the following polls route to the
fallback, or refuse, until then. Tool output is never inspected. The launch's
tokens and dollars (Claude's own `total_cost_usd`; Codex usage priced with the
`[shadow.prices]` table, or "unpriced") are appended to
`/var/lib/agentc/costs.jsonl` with the project, task, session and attempt,
and the release handoff ends with the same figure. A launch the agent already
submitted or released keeps only the ledger entry. The ledger stays the source
of truth, and the loop also reports its rows to the coordinator (below). Recovery does the same for
a launch that ended while no loop watched it, before removing its run, under
the vendor its record names; the record notes that the cost is in the ledger,
so a retried release never counts it twice.

After every poll the loop sends the ledger rows the coordinator has not yet
accepted to `POST /projects/<project>/telemetry/cost-rows` of each row's
project (rows without a project go to the main binding's), with the
implementer's credential, so the console can show cost per task and per day
per project and host. A row's identity is the SHA-256 of its ledger line, so
the coordinator stores it once per project and host however often it arrives.
`/var/lib/agentc/costs.reported` (mode 0600) lists the identities it accepted;
a coordinator that is down, or answers an error, leaves the rows unsent and
the loop tries again ten minutes later, so nothing is lost and nothing is
duplicated. A row the coordinator refuses as invalid is skipped for good (it
stays in the ledger). Deleting `costs.reported` only makes the next pass resend
everything, which the coordinator ignores. `sudo agentc-supervisor
report-costs` runs one pass by hand and prints `{accepted, duplicates,
rejected, quarantined, pending}`; on a host that has run without reporting, it
is the backfill that imports the existing ledger once. Run it with the loop
stopped or idle: both only append to `costs.reported` and `costs.quarantined`.

Diagnosing rows that stay `pending`: every failed batch logs `report costs:
<reason>; project <id>, <n> row(s): <row id prefix> (task <id>, attempt <id>);
…`, so the log names the project and the rows. A 404 coded `record_not_found`
is retried every ten minutes, because a coordinator that predates the
telemetry routes answers it too; if the project is known to exist, check the
coordinator's version. A coordinator that has the routes but not the project
answers 404 `project_not_found` (with `details.project_id`). Those rows are
quarantined, not retried: the pass appends one JSON line per row to
`/var/lib/agentc/costs.quarantined` (mode 0600) with the `project`, `task_id`,
`attempt_id`, `role`, `usd`, `occurred_at_ms`, `quarantined_at_ms`, and the
`reason`, logs `quarantined in …/costs.quarantined`, and counts the rows as
`quarantined` instead of `pending`. The rows are not added to `costs.reported`
and stay in `costs.jsonl`, so nothing is marked delivered or discarded. A row
the coordinator refused as invalid gets a line there too (`kind` `rejected`),
recording why. To recover, first find out why the project is missing (removed
for good, a coordinator restored from an older backup, or a row from another
coordinator). If the rows are orphaned, leave the file as it is: they are
never sent again. If the project is back, delete the lines of that project
from `costs.quarantined` (or the file) and run `sudo agentc-supervisor
report-costs`; the coordinator stores each row once however often it arrives.

A launch whose harness exits 0 although the agent neither submitted nor
released its attempt (a broken shell, a refused tool, an agent that gave up)
is counted in `/var/lib/agentc/unsubmitted.json`, per task and in total, until
a launch submits. After `[run] empty_exit_limit` (default 2) such launches of
one task, the loop stops claiming that task; after `[run] empty_exit_total_limit`
(default 5) in a row across all tasks it claims nothing and reports `Refused`.
`0` turns a limit off. A held task does not block other work: each poll sends the
held tasks (at most 64, most strikes first, then by id, the same list for every
project) to `next` as `exclude_tasks`, so the next independent ready task in
the project is offered and claimed, while a held task is never claimed or
launched and selection never changes a count in `unsubmitted.json`. A service
that ignores the parameter, or more than 64 holds, can still offer a held
task; it is passed over, with no second `next` call. When every task `next`
could offer is held, the poll reports `Held: task ... is held ...` (state
`held` in the heartbeat) and polls again at the normal interval; the
`skipped_holds` and `Held` text name the tasks. Strikes survive a supervisor
restart, because they live in `unsubmitted.json`. To release a task, first
inspect it: read `unsubmitted.json`, the task's attempt history and the retained
logs in `unsubmitted/<session>/`, and confirm the cause (a missing
prerequisite, a broken tool or an unclear task) is fixed. Then remove only that
task's entry from `unsubmitted.json` (set its `tasks` count to 0 and leave
`total` alone) or, once the host itself is repaired, remove the file; do not
reset strikes merely to advance the queue. The total limit stays a host-wide
stop until the operator has fixed the cause and removed `unsubmitted.json`. The release
handoff of every launch that ended without a submission carries the agent's
final message (the Claude `result`, else its last text, or Codex's last
`agent_message`; at most 1000 characters) and says where the launch's logs
are kept: a tail (at most 1 MiB each) of `events.jsonl` and `stderr.log` in
`/var/lib/agentc/unsubmitted/<session>/`, mode 0700 and 0600, owned by root,
newest 20 kept. Nothing else from the run directory, the clone or the role's
home is copied.

A Claude launch that was killed before it wrote its `result` event (a reviewer
that reached its time limit, an implementer stopped after its drain period)
has no reported total. Its row instead sums the usage of the launch's
`assistant` events (a message repeated across content blocks counts once),
prices it from the default or `[shadow.prices]` table, and carries
`"usd_estimated": true`. The price is that of the model the `assistant` events
report (`message.model`; a dated id such as `claude-haiku-4-5-20251001` uses
the `claude-haiku-4-5` entry), because the configured model may be `default`,
which names no real model; the row's `priced_model` says so when that differs
from `model`. Failing that, the configured model's entry and then a `default`
entry of `[shadow.prices]` price it. If none has a price, `usd` stays `null`
and the row carries `usd_unpriced_reason`, which the supervisor also logs. The
estimate counts toward the role's daily cap like any other row, and the
handoff's cost sentence ends "estimated". A launch with a `result` event is
costed exactly as before and its row has no `usd_estimated` field.

A reviewer launch's cost is recorded the same way, as one `role` `rev` row
(task under review, reviewer session, tokens, dollars) once the launch ends,
so the reviewer's `[health] reviewer_daily_usd` cap counts it. The loop keeps a
root-owned record, `/var/lib/agentc/reviews/<session>.json`, from before the
launch spawns until its cost is in the ledger and its run is removed; a record
left by a supervisor that stopped meanwhile is settled on the next poll, and
the ledger holds at most one reviewer row per session.

A host may configure a project setup command, keyed by coordinator project id:

```toml
[setup.<project-id>]
command = ["cargo", "fetch", "--locked"]
cache_paths = ["/var/cache/agentc/cargo"]
timeout_seconds = 900
```

`launch` runs the command in the clone after preflight and before the
harness, inside the launch's own Bubblewrap sandbox, environment and network
namespace, with its output in `$RUN/setup.log`. A non-zero exit or a timeout
refuses the launch. Each cache path must be an existing absolute directory,
reached without symlinks and owned by `agentc-impl`; it is bound writable, at
the same path, into the sandbox of the setup and of the harness. Codex
launches have no Bubblewrap boundary, so admission never routes a project
with a setup command to Codex, and `launch` refuses such a launch. The repository cannot add a command or a cache:
both come only from the host's configuration.

### Reviewer launches

With `[run] reviewer = true` each poll first takes one review. Root reads
reviewer `next`, the subject task and its submission with the reviewer
principal's write credential, `/var/lib/agentc/verdict/home/credentials.toml`
(a root-owned mode 0700 directory, so no launch can read it; the loop refuses
to start otherwise). It connects a fresh session there and claims the review
with `agent-coordinator reviews claim`, which verifies the candidate in a
root-owned clone of the mirror. It fetches the candidate ref into the mirror
as `refs/heads/agentc-review/<session>` and, as `agentc-rev`, clones it to
`rev/clones/<session>` and prepares `rev/runs/<session>`. The prompt is the
reviewer contract (`crates/supervisor/contracts/reviewer.md`) with the
criteria and submission as JSON data whose `<` are escaped, then the base
revision's instruction files. The reviewer launch gets no coordinator
credential. While it runs, the supervisor renews the review's lease at the
service's cadence, trying a failed renewal again after a minute. The launch is
killed after 90 minutes, or at once when the service says the review is no
longer this reviewer's. It is also killed before the lease the service last
granted, at the claim or at a renewal, can run out: ten minutes before, or with
a quarter of the time left when that lease had less than 40 minutes to run. The
review is then released. A renewal the service never answered is sent again
before the verdict or the release.

The reviewer judges the in-launch gate (formatter, linter and tests) with
each nested-sandbox skip reported as skipped. Any other failure is a finding
unless the reviewer proves it pre-existing: it reruns the failing test(s) on
the base revision, for example in a temporary worktree, and cites both results.
A failure that also occurs on the base is a `pre-existing failure:` entry in
`findings` (test name, candidate result, base result); it does not by itself
block approval and is posted as advisory. One that passes on the base, or that
could not be run there, requests changes.

The launch must end with the structured verdict of the review schema:
`decision`, `summary`, `findings`, `criteria_evidence` and
`amendment_decision` (null unless the submission carries an `ac_amendment`).
Root reads Codex's `last.md` or the `structured_output` of Claude's final
`result` event. An approval needs non-empty evidence for every acceptance
criterion (the amended ones when it accepts the amendment, M5). A verdict
that fails this check, cannot be parsed, or that the service refuses is not
posted: the review is released and queued again. Otherwise root posts it with
`reviews decide`, findings as `required` (changes requested) or `advisory`
(approval), the evidence in the summary, and `review_independence =
distinct_launch` recorded on the decision. The `amendment_decision` is sent
only when the submission carries an `ac_amendment`; an approval must decide
it, and with requested changes an `accepted` amendment is left undecided (the
service accepts only `rejected` there). Before claiming, root checks that the
subject's current submission is the one `next` offered; if the claim reply
names no attempt, root releases the activity's current attempt rather than
hold the review for its lease. After `[run] review_attempts` (default 3)
failed verdicts in a row for one submission, the loop stops claiming it and
logs why, until it restarts. That hold is local to the loop and kept in memory:
each review poll sends the held submissions (at most 64, most failures first)
to `next` as `exclude_submissions`, so an independent review behind a held one
is offered and claimed instead, while a held submission is never claimed or
launched and its count is not reset. A replacement submission has a new
identity and is judged on its own failures. Held submissions the service passed
over are logged (`passed over held submissions ...`); when only held reviews
remain the poll logs `Held` naming them (at most 64) and claims nothing, once
per poll. The clone, run and mirror branch are removed after every review. No review is taken while the reviewer has reached `[health]
reviewer_daily_usd` (default 50) in the ledger below, which counts reviewer
launches' cost.

`--once` polls a single time. Recovery claims, continuation claims for work
longer than `max_attempt_seconds` and the other-vendor audit sample are not
part of this loop yet.
`host-setup.sh` installs the `agentc-run` systemd unit without enabling it.
It requires the firewall and egress units and restarts after a crash. To opt
in:

```sh
sudo systemctl enable --now agentc-run
```

On a host without systemd (sysvinit, for example MX Linux) it installs
`/etc/init.d/agentc-run` instead, also without enabling it. The script starts
after `agentc-firewall` and `agentc-egress` and runs the loop through
`/opt/agentc/bin/agentc-run-sysv`, which does what the unit's
`Restart=on-failure` and `KillMode=mixed` do: a crash restarts the loop after
30 s, and a stop passes SIGTERM to the loop for its drain. After 120 s the
wrapper is killed and then whatever is left in its process group. The loop
logs to `/var/log/agentc-run.log`. To opt in:

```sh
sudo update-rc.d agentc-run defaults && sudo service agentc-run start
```

Re-running `host-setup.sh` rewrites the script but leaves its rc links (and so
the opt-in) alone.

Run `sudo deploy/agentc/sysvinit-check.sh` after `host-setup.sh`, whether or not
you have opted in. It checks these pieces live on such a host without touching
the real loop: with a fake supervisor it confirms that `insserv` accepts the
boot order (dry run), that a crash restarts the loop, that a stop drains it and
kills what is left in its process group, and that cron runs `agentc-cron` with
an environment file. The fake loop has its own name (`agentc-run-check`),
pidfile and log, in a temporary directory, so `/etc/init.d/agentc-run`, its rc
links, `/run/agentc-run.pid` and `/var/log/agentc-run.log` are neither read nor
changed, even while the real loop runs. The check creates and removes only
`/etc/init.d/agentc-run-check` (for the `insserv` dry run, which adds no rc
links) and `/etc/cron.d/agentc-sysvinit-check`, and refuses to start if either
is left over from an interrupted check.

#### Quiet hours

On a host that is also someone's workstation (decision U6: mxmini as the
secondary supervisor), `QUIET_HOURS` limits claiming to a local-time window:

```sh
sudo QUIET_HOURS=22:00-07:00 deploy/agentc/host-setup.sh
```

`/etc/cron.d/agentc-quiet-hours` then runs `/opt/agentc/bin/agentc-quiet-hours`
every minute. Outside the window it creates `/var/lib/agentc/kill-switch`
holding `quiet-hours`, so the loop claims nothing new while running launches
finish; inside the window it removes that switch. It never removes a switch
with any other content, so to hold the host stopped through the window, write
something else into the file (`echo owner | sudo tee /var/lib/agentc/kill-switch`).
Re-running `host-setup.sh` without `QUIET_HOURS` keeps the current window;
`QUIET_HOURS=` turns quiet hours off and drops a switch they set. It works
under either init system; setup fails without a cron daemon.

Two daily jobs need the loop to claim, so keep their start inside the window:
the end-to-end canary (`E2E_CALENDAR`, default 00:00) would wait for the window
and time out, and the updater (systemd hosts, 00:00 plus up to an hour) refuses
to run while any kill switch is set. Setup warns when either starts outside
`QUIET_HOURS`; `22:00-07:00` covers both. While the updater holds its own
switch, quiet hours leave it alone, and the loop may claim for up to a minute
after the updater removes it outside the window, until the next check.

The name follows decision U6 (the host supervises in its owner's quiet hours),
so the window is when work is allowed. The coordinator's own
`COORDINATOR_QUIET_HOURS` (see the API contract) is different: it names hours
removed from the stall clock.

On start, the loop removes terminal runs that an earlier loop left behind,
so do not keep evidence from hand-run implementer launches under
`impl/runs/` while the unit runs.

### Attention budget: digest and canary

`deploy/agentc/attention.py` reads the service as the supervisor's credential
(a file holding only the bearer token):

```sh
attention.py digest --url URL --project ID --token-file TOKEN \
    --mail-to you@example.org --smtp-host localhost
attention.py canary --url URL --project ID --token-file TOKEN \
    --heartbeat /var/lib/agentc/heartbeat.json --ntfy-topic TOPIC --max-hri 3
```

`host-setup.sh` installs the script as `/opt/agentc/bin/attention.py` and
schedules both from systemd timers. A host without systemd runs them from
`/etc/cron.d/agentc` instead (see [Timers without systemd](#timers-without-systemd)).
The canary checks `/healthz`, the supervisor's own `next` call (10 s budget), that the
heartbeat is under 300 s old, and, with `--max-hri`, the HRI count. A failing
check sends one ntfy page and stays quiet until it recovers; a page that could
not be delivered exits 2 and is retried by the next run. `NTFY_TOKEN`, when set,
authenticates to ntfy. `deploy/agentc/attention-test.py` tests both against
local fake servers.

One slow or lost request does not fail a check. A request that times out, is
reset or is refused is retried: up to `ATTENTION_PROBE_ATTEMPTS` requests in all
(default 3, `--probe-attempts`, 2 s apart, each limited to
`ATTENTION_PROBE_TIMEOUT` seconds, default 15), and only when every attempt fails
does the check fail (`digest probe failed (TimeoutError)`) and page. Each retry
is logged as `canary: digest request failed (TimeoutError); retry 1 of 2`. A
digest request that answers but takes longer than `ATTENTION_DIGEST_BUDGET`
seconds (default 5, `--digest-budget`, `0` turns it off) is logged as
`canary: digest request took 25.3s (budget 5s)` in the unit's journal and never
pages, so a still-slow digest stays visible. An HTTP error status is an answer
and is not retried. See
[the hourly transfer on the 1-GB VM](../docs/backup-restore-guide.md#the-hourly-transfer-on-the-1-gb-vm)
for the cause of the 2026-11 timeouts.

#### Digest read tracking and the neglect page

The service records when the owner last read the digest (`last_read_at` in
`GET .../digest`, kept per project). Two things count as a read, and nothing
else does (in particular the canary's and the mailer's own reads of the digest
API do not):

- opening **Project settings → Attention digest** in the dashboard, as a human;
- pressing **I read this** on the page behind the link in the emailed digest.
  `attention.py digest --mail-to` asks the service for a signed link and adds it
  to the mail only; the text printed to the journal carries none. The link is an
  HMAC-signed token for one project that expires after 7 days. It can do exactly
  one thing, record a read: it is not a login, a session or an API credential,
  and it is useless for any other project or route. Only a human or the
  project's **designated digest sender** can obtain a link: an ordinary agent
  credential that asks for one gets the digest without it, because a read
  silences the neglect page and agents must not be able to do that. The link
  names the principal that minted it, and the read it records keeps that
  principal. See [Designating the digest sender](#designating-the-digest-sender). Opening the link only shows
  a button, so a mail scanner that fetches it records nothing. Anyone holding
  the mail can use the link until it expires, so treat it as you treat the mail.
  There is no tracking pixel.

#### Designating the digest sender

The digest timer reads the digest as the agent principal behind
`/etc/agentc/attention-token`, so that principal must be the project's digest
sender or the emailed digest carries no "I read this" link (the mail then says
so on stderr, in the journal). Designation is the owner's: no agent credential
can set it. On the service host, as the service account, name the agent that
owns the attention token (its principal name, shown on the dashboard's Access
page) and the project id:

```sh
sudo -u agent-coordinator /usr/local/bin/agent-coordinator-server \
  --database /var/lib/agent-coordinator/coordinator.sqlite3 \
  designate-digest-sender --project PROJECT_ID --agent ATTENTION_AGENT_NAME \
  --reason 'Digest timer credential'
```

`--clear` (instead of `--agent`) removes the designation. A project has one
sender; designating another replaces it. A human administrator can make the
same change through `POST /api/v1/projects/{id}/digest/sender`. Designate a
principal used only for the digest timer, not the supervisor's or an
implementer's: every credential of the designated principal may mint links.
Rotating its token keeps the designation, while clearing it also voids the
links it already mailed. Verify with `GET .../digest`, which reports
`digest_sender`, and by checking that the next mailed digest contains the link.

The canary compares `last_read_at` with the clock on every run. When the digest
has gone unread for more than `ATTENTION_NEGLECT_DAYS` days (default 3,
`--neglect-days`; `0` turns the check off) it fails the `digest` check, which
sends **one** ntfy page like any failing check and stays quiet while the lapse
continues. A new read ends the lapse; the next page needs another full N days
without a read. A digest that was never read counts from the canary's first run
(recorded in its state file, `canary-state.json`). The check shows as exit
status 1 of `agentc-canary.service` while it fails, like the other checks.

The canary also reads the open integrator reports. A red target branch stops
all integration in the project, so a `fix_target` report with `blocks_subject`
(verdict `target_failing` or `target_unverified`) that has stayed open for more
than `ATTENTION_TARGET_BLOCK_MINUTES` minutes (default 30,
`--target-block-minutes`; `0` turns the check off) fails a `target:REPORT`
check and sends **one** ntfy page. The page names the project, the target
revision, the failing check and how many subjects wait behind the block (counted
from the tasks waiting in integration whose workflow view points at the report;
`unknown` if that cannot be read). The page is not repeated until
`ATTENTION_TARGET_REPAGE_MINUTES` minutes (default 360, `--target-repage-minutes`)
have passed since the last one for that report, and a different blocking report
pages at once. When the report is resolved the check clears without a page and
the canary sends a single low-priority "recovered" note (retried on the next run
if ntfy is unreachable). The daily digest still lists the report; this page
supplements it, so a blocked target no longer waits for the digest.

#### Timers and settings

| Unit | Runs | Default schedule |
| --- | --- | --- |
| `agentc-canary.timer` → `agentc-canary.service` | `attention.py canary` | 2 minutes after boot, then every 10 minutes (`OnUnitActiveSec`) |
| `agentc-digest.timer` → `agentc-digest.service` | `attention.py digest` | daily (`OnCalendar=daily`, `Persistent=true`, so a missed run happens at boot) |

Both services are oneshot units that run as root (the agent firewall filters
only the two agent uids, so they can reach ntfy, SMTP and the coordinator),
under `NoNewPrivileges`, `ProtectSystem=strict` and `PrivateTmp`, writing only
under `/var/lib/agentc` (the canary's paged-set file
`/var/lib/agentc/canary-state.json`). Change a schedule by re-running
host-setup with `CANARY_INTERVAL=5min` or `DIGEST_CALENDAR='*-*-* 07:30:00'`
(any `OnUnitActiveSec` or `OnCalendar` value).

Settings live in `/etc/agentc/attention.env`, which host-setup writes once and
never overwrites. Every option has a default in `attention.py`, so the file
shows those entries commented out; a command-line flag still wins over the
environment. The owner supplies only:

- `ATTENTION_NTFY_TOPIC`: the ntfy topic the canary pages (required for the
  canary timer). Add `NTFY_TOKEN` for a protected topic.
- `ATTENTION_SMTP_HOST` and `ATTENTION_MAIL_TO`: mail the digest; without them
  the digest only prints to the journal (`journalctl -u agentc-digest`).
- `ATTENTION_SMTP_USER` and `ATTENTION_SMTP_PASSWORD_FILE`, with
  `ATTENTION_SMTP_TLS` and `ATTENTION_SMTP_PORT` when the relay needs a login
  (see [Mailing the digest through Gmail](#mailing-the-digest-through-gmail)).
- the coordinator token file, `/etc/agentc/attention-token`: the supervisor's
  bearer token alone, installed with
  `sudo install -o root -g root -m 0400 /dev/stdin /etc/agentc/attention-token`.
  host-setup holds it at `root:root` 0400 (tightening a group- or
  other-readable one) and refuses a token that is not root-owned; the
  canary and digest units run as root, and no implementer or reviewer launch
  can read it. attention.py refuses a token file other users can read.

Defaulted entries (commented in the file): `ATTENTION_URL`
(`https://agents.sithbit.com`), `ATTENTION_PROJECT`, `ATTENTION_TOKEN_FILE`,
`ATTENTION_HEARTBEAT` (`/var/lib/agentc/heartbeat.json`),
`ATTENTION_HEARTBEAT_MAX_AGE` (300 seconds), `ATTENTION_NTFY_URL`
(`https://ntfy.sh`), `ATTENTION_STATE`, `ATTENTION_MAX_HRI` (unset: no HRI
check), `ATTENTION_HOURS` (24), `ATTENTION_NEGLECT_DAYS` (3),
`ATTENTION_TARGET_BLOCK_MINUTES` (30), `ATTENTION_TARGET_REPAGE_MINUTES` (360), `ATTENTION_SMTP_TLS` (`starttls` when a password
file is set, otherwise `none`), `ATTENTION_SMTP_PORT` (587 with `starttls`, 465
with `tls`, 25 with `none`) and `ATTENTION_MAIL_FROM`.

host-setup enables a timer only once what it needs exists (the token file; for
the canary also a non-empty `ATTENTION_NTFY_TOPIC`), so an unconfigured host
does not fail every ten minutes. After filling in the file and the token,
re-run host-setup (or `sudo systemctl enable --now agentc-canary.timer
agentc-digest.timer`). `host-setup.sh --uninstall` stops the timers and removes
the four units, `attention.env`, `attention.py` and the canary state file; the
token file is kept and handed back to `root:root` 0400, like the push key.
`deploy/agentc/host-setup-test.py` checks the generated units and the
uninstall list without root.

#### Mailing the digest through Gmail

The host has no mail server, so the digest goes through an authenticated relay.
For Gmail:

1. On the Google account that will send the mail, turn on 2-Step Verification,
   then create an app password (Google Account → Security → App passwords).
   Google shows the 16-character password once; the account's normal password
   does not work for SMTP.
2. Install it as its own file, owned by root and readable by no one else (the
   digest runs as root and refuses a file other users can read). Paste the
   password, then press Ctrl-D:

   ```sh
   sudo install -o root -g root -m 0400 /dev/stdin /etc/agentc/smtp-password
   ```

   Never put the password in `attention.env`, on a command line, or in the
   repository.
3. In `/etc/agentc/attention.env` set:

   ```sh
   ATTENTION_SMTP_HOST=smtp.gmail.com
   ATTENTION_SMTP_USER=you@gmail.com
   ATTENTION_SMTP_PASSWORD_FILE=/etc/agentc/smtp-password
   ATTENTION_MAIL_FROM=you@gmail.com
   ATTENTION_MAIL_TO=you@example.org
   ```

   `ATTENTION_SMTP_TLS` defaults to `starttls` (port 587) once a password file is
   set; `tls` is implicit TLS on port 465, and `none` (port 25, no login) is for
   a local relay. The certificate and host name are always verified, and the
   login is refused over `none`. Gmail rewrites the From address to the account's
   own, so use that address.
4. Send one now: `sudo systemctl start agentc-digest.service`, then
   `journalctl -u agentc-digest`. A refused login exits non-zero and logs only
   `mail not sent (SMTPAuthenticationError 535)`; check the app password and
   that 2-Step Verification is on. Revoke the app password in the Google
   account to cut off mail; rotate it by reinstalling the file.

#### Testing that paging works

Force a failing check and confirm the page arrives:

1. Point a one-off canary run at a heartbeat file that does not exist, with
   its own paged-set file, using the same environment file:

   ```sh
   sudo systemd-run --wait --pipe \
     -p EnvironmentFile=/etc/agentc/attention.env \
     -p Environment=ATTENTION_HEARTBEAT=/nonexistent \
     -p Environment=ATTENTION_STATE=/var/lib/agentc/canary-test.json \
     /usr/bin/python3 -I /opt/agentc/bin/attention.py canary
   ```

   It exits 1, prints `canary: supervisor: supervisor heartbeat unreadable
   (FileNotFoundError)` and sends one ntfy page titled "agentc canary failed".
2. Run it again: it stays quiet, because that failure was already paged. Delete
   `/var/lib/agentc/canary-test.json` when done.
3. With the timer's real settings, stop the loop (`sudo systemctl stop
   agentc-run`); within 5 minutes plus one timer period the heartbeat is stale,
   `systemctl start agentc-canary.service` exits 1 and pages. Restart
   `agentc-run` afterwards. A page that could not be delivered exits 2 and is
   retried by the next run.

Use a separate `ATTENTION_STATE` file for hand tests so they do not rearm or
mask the timer's own paged set.

### Daily end-to-end canary per host and harness

The attention canary above only probes liveness. `deploy/agentc/e2e-canary.py`
exercises the whole loop: it creates one trivial task in the host's own canary
project (append one line to `CANARY.md`) and waits for it to reach `done`,
which needs the supervisor to claim it, launch the harness, get a review and
have the integrator land it. Each run appends a line to
`/var/lib/agentc/e2e-canary.jsonl` with the host, harness, `outcome` (`ok`,
`failed`, `timeout`), `duration_seconds`, the task id and the harness the cost
ledger shows serving it. The run also reports its result to the coordinator
(`POST /projects/<project>/telemetry/canary-results`, with the canary token),
so the console can show canary history per project and host: the results file
stays the source, `/var/lib/agentc/e2e-canary.jsonl.reported` (`E2E_REPORTED`)
lists the rows the coordinator accepted, every run resends the rest, and a
failed report only logs a line and never changes the exit status. `e2e-canary.py
--backfill --project <id>` reports an existing results file once without
running a canary; `E2E_NO_REPORT=1` or `--no-report` turns reporting off. A
task that is not `done` within 90 minutes
(`E2E_TIMEOUT_MINUTES`), is canceled, or cannot be created sends an ntfy page
titled "agentc e2e canary failed" and exits 1; an undelivered page exits 2. The
page names the project and the task by name and id, so the task is easy to find
in the web UI (the project id alone when its name cannot be read).
The run fails too when `costs.jsonl` shows a harness other than the requested
one served the task, so a fallback vendor never passes for the primary.

Each supervised host has its own canary project and its supervisor serves it
(a second binding, below), so the service needs no routing. Until a supervisor
serves a second project, the canary runs in the shared project instead (see
[shared-project mode](#shared-project-mode-and-the-canary-priority)). The
canary cannot choose the harness: the
supervisor picks the vendor for every launch (`[run] harness`, then
`[health.fallback]`), and the canary only reads `costs.jsonl` afterwards. The
routing is therefore the owner's to arrange, and it is not automatic:

- A host whose supervisor has one `[run] harness` canaries that harness only.
  Leave `E2E_HARNESSES` at its default or set it to that harness.
- A host that should canary both harnesses needs its canary project served with
  each of them in turn, for example by switching the supervisor's `[run]
  harness` (and restarting it) between the daily runs. Nothing in host-setup does
  that, and every `E2E_HARNESSES` instance uses the same `E2E_PROJECT`. A harness
  listed without that arrangement makes its daily run page with "served by ...,
  not ...": the intended signal that the routing is missing, never a false pass.
- While the primary vendor is exhausted and `[health.fallback]` serves the
  canary task, the primary's run pages for the same reason.

#### Shared-project mode and the canary priority

A host whose supervisor has no `[run.canary_binding]` points `E2E_PROJECT` at
the project the supervisor already serves, the dogfood project. The canary task
is then one more ready task in that project's queue, and `next` hands out ready
tasks ordered by priority, then oldest-ready time, then id. The canary therefore
asks for the highest priority the service accepts, `0` (urgent): `E2E_PRIORITY`
(or `--priority`; `0` through `3`; the in-code default is `0`, shown commented in
`e2e-canary.env`). A priority 0 canary is claimed ahead of every P1-P3 task, so
the 90-minute `E2E_TIMEOUT_MINUTES` measures the pipeline (claim, launch, review,
landing) and not the backlog, and it does not need the 1440-minute stopgap.
Priority alone suffices and the supervisor needs no canary special case: the
only work that can still go first is an older urgent task, which an owner who
files P0 work expects to run first and which the supervisor claims one launch at
a time anyway. If such urgent work is long-running, a canary can still wait for
it; lower `E2E_PRIORITY` only to make the canary yield deliberately. With a
second binding the canary project is polled before the main one, so the order is
explicit there too.

The shared mode keeps the canary out of the dogfood figures without any setup
of its own: its task is in the `canary` admission class, which the digest (human
interventions, stalled tasks, ready work and the progress clock; integrator
reports about it are not listed) and the weekly agent-task budget both leave
out. In `costs.jsonl` its rows are told apart by task id: every canary run
records its task id in `e2e-canary.jsonl`, and a per-task cost or
interventions-per-task report drops those ids. Rows of a dedicated canary
project carry `"canary": true` themselves.

#### A second project binding: the canary project beside the main one

`[run.canary_binding]` in `/etc/agentc/supervisor.toml` makes the one `agentc-run`
loop serve the host's canary project alongside its main project (the mirror's
binding or `[run.binding]`):

```toml
[run.canary_binding]
service_url = "https://agents.sithbit.com"   # must equal the main binding's
project_id = "<canary project id>"
# project_name = "<credential directory>"    # optional, as for [run.binding]
# mirror = "/var/lib/agentc/mirror-canary.git"  # the default
```

Both projects live on one coordinator (the loop refuses another origin or the
main project's id), reached with the same implementer and reviewer
credentials. Each poll runs the reviewer side in each project, then asks `next`
in the canary project first and the main project second, so a ready canary task
is claimed ahead of other work whatever its priority; if the canary project has
nothing, or its `next` fails, the main project is polled in the same pass. A
launch still takes the loop until it ends, as before. What is per project:

- the repository mirror: `refresh_canary_mirror` in `host-setup.sh` keeps
  `/var/lib/agentc/mirror-canary.git` current when the script runs with
  `CANARY_REPO_URL=<the canary repository>` (clones and reviews start from it);
- the installed binding copy the CLI reads, `coordinator-binding-canary.toml`
  beside `coordinator-binding.toml`, and the reviewer-side credential copy when
  `project_name` is set (the loop keeps the copies of both bindings);
- the launch record (`project`), so a crashed canary launch is released in the
  canary project after a restart; records without it belong to the main project;
- the candidate-push helper configuration. The helper writes one repository, so a
  canary repository needs its own `push.toml` naming it, installed root-owned
  like `push.toml` and listed under `[push_helper.project_configs]` by project
  id; launches of other projects keep `[push_helper] config`;
- the setup command and verification environment, which were already keyed by
  project id, and the ledger rows (`project`, plus `canary: true`).

Mirror Git commands use an invocation-local `core.sharedRepository=0644`: new
refs and objects remain readable by the isolated role UIDs even when the
supervisor uses `umask 0077`, while only the mirror owner can write them. This
does not change the process umask or credential and launch-state permissions.
They also set `maintenance.autoDetach=false` and `gc.autoDetach=false`: Git 2.47
and later let `git fetch` leave `git maintenance run --auto --detach` running
after it returns, and its repack can delete objects a role's clone of the mirror
has already listed. With the settings the maintenance finishes inside the fetch,
under the same override; Git versions that do not know a key ignore it.
An older supervisor can leave root-owned `0600` refs or `0700` directories
behind; an unprivileged clone may then report a misleading "null OID" error.
Inspect ownership and permissions before treating that message as corruption.
Installing the fix prevents new inaccessible mirror entries; an operator must
also restore read/search permissions on verified repository data left by the
older process, preserving root-only writes and keeping credentials outside the
repair. Retain the original failures, then verify a fresh canary in its normal
scheduled window before starting a new observation period.

Each project also needs an integrator instance. `integrator-host-setup.sh` now
installs two unit templates, `agentc-integrator@` (`/etc/agentc/integrator.toml`,
`daemon.lock`) and `agentc-integrator-canary@` (`/etc/agentc/integrator-canary.toml`,
written once with `state_dir = "/var/lib/agentc/integrator/canary"` and
credential paths under its own unit name, `daemon-canary.lock`). Put the canary
project id into the second file's `projects`, supply the credentials as for the
first instance, and start `agentc-integrator-canary@shadow` before `@run`, as the
cutover runbook does for the main one. Nothing is enabled or started by the
script. With this in place U31's per-host canary project works without
rebinding the supervisor: set `E2E_PROJECT` to the canary project, which can
keep a lower priority since nothing else shares its queue.

`deploy/agentc/e2e-canary-test.py` covers the priority setting, the supervisor
tests (`run_loop::tests`, `config`, `binding`) cover the second binding's
ordering, failure isolation, recovery, installed copies and ledger marks.

#### Project setup (once per host)

`deploy/agentc/canary-setup.py` creates the project and the repository seed:

```sh
deploy/agentc/canary-setup.py --repository-url git@github.com:OWNER/agentc-canary-HOST.git \
  --seed-dir ~/agentc-canary-seed --host HOST --username OPERATOR
```

Create the empty GitHub repository first. The script reads the operator
password from `--password-file`, `CANARY_SETUP_PASSWORD` or a prompt, creates
`canary-HOST` with the autonomy policy (agent or human review, automatic
integration) and the required check `canary-diff-check:v1:any` (override with
`--required-check`), and writes a one-commit `main` into `--seed-dir`: the
project's `.agent-coordinator.toml`, `CANARY.md`, a roster mapping the check to
the seed's `.github/workflows/canary.yml` (`git diff --check`). It never pushes.
It prints the remaining steps: push the seed, install an agent token that may
create tasks in the project at `/etc/agentc/e2e-canary-token` (root-owned),
name that agent's principal in the coordinator's `COORDINATOR_CANARY_PRINCIPALS`
(see below), point the host's supervisor at the project (`[run.canary_binding]` beside the main
binding, reviewer launches on; or `[run.binding]` for a supervisor dedicated to
it) and fill in the environment file.

The canary creates its task with `admission_class: "canary"`, which keeps it out
of the coordinator's weekly agent-task budget (a daily canary alone would admit
seven tasks a week, more than the default budget of five, and would hold every
genuine agent-filed task). The coordinator accepts that class only from an agent
principal whose name is listed in `COORDINATOR_CANARY_PRINCIPALS`
(comma-separated, `--canary-principals`; unset by default, so nobody may). Set
it in the service environment to the canary token's agent name and restart the
service; a canary token whose principal is not listed gets a 403 and the run
fails and pages. Any other agent that sends the class is refused the same way.

#### Timers and settings

`host-setup.sh` installs `e2e-canary.py` beside `attention.py` (it imports
it), the templates `agentc-e2e-canary@.service` and `agentc-e2e-canary@.timer`,
and `/etc/agentc/e2e-canary.env`, written once and never overwritten. One timer
instance runs per harness in `E2E_HARNESSES` (space separated, default
`claude`, or the installed one on a host without Claude; known: `claude`,
`codex`; each must be installed): `agentc-e2e-canary@claude.timer` starts
`agentc-e2e-canary@claude.service` at `OnCalendar=daily` (`Persistent=true`).
All instances take one lock, `/var/lib/agentc/locks/e2e-canary.lock`, so harnesses
run in turn. The lock files (this one and `update.lock`) live in
`/var/lib/agentc/locks`, root-owned `0700`, and are root-owned `0600`: `flock(2)`
needs only an open descriptor, so a lock file an agent account or other local
user could open is a lock it could hold, silently stopping updates and canaries.
host-setup creates the directory and files on every run, and on an upgrade
deletes the old `/var/lib/agentc/update.lock` and `e2e-canary.lock` (root, `0644`,
openable by every launch). `containment-suite.sh` checks that both role accounts
are refused. The service runs as root under `NoNewPrivileges`,
`ProtectSystem=strict` and `PrivateTmp`, writing only under `/var/lib/agentc`.
Change the schedule by re-running host-setup with
`E2E_CALENDAR='*-*-* 03:00:00'`.

The owner supplies `E2E_PROJECT` (printed by `canary-setup.py`),
`E2E_NTFY_TOPIC` (plus `NTFY_TOKEN` for a protected topic) and, beyond the
default, `E2E_HARNESSES`, in the environment file, and the token file.
Everything else has a default in `e2e-canary.py`, shown commented in the file:
`E2E_URL`, `E2E_TOKEN_FILE` (`/etc/agentc/e2e-canary-token`), `E2E_NTFY_URL`,
`E2E_PRIORITY` (0, urgent), `E2E_TIMEOUT_MINUTES` (90), `E2E_POLL_SECONDS` (20), `E2E_RESULTS`,
`E2E_LEDGER` (`/var/lib/agentc/costs.jsonl`), `E2E_HOST` (the hostname),
`E2E_REPORTED` (the results path plus `.reported`) and `E2E_NO_REPORT`.
host-setup enables a harness's timer only once the token file, `E2E_PROJECT`
and `E2E_NTFY_TOPIC` exist, so re-run it after filling them in (or `sudo
systemctl enable --now agentc-e2e-canary@claude.timer`). `host-setup.sh
--uninstall` stops the timers and removes the templates, environment file,
script and lock; the token and the results file are kept.

Run one now and read the result:

```sh
sudo systemctl start agentc-e2e-canary@claude.service   # blocks until done or timeout
sudo tail -n 1 /var/lib/agentc/e2e-canary.jsonl
```

To test paging, run it with `-p Environment=E2E_TIMEOUT_MINUTES=0.1` through
`systemd-run` as in the attention test above, with the supervisor stopped; the
run times out and pages. `deploy/agentc/e2e-canary-test.py` tests a green run, a
timeout, a canceled or uncreatable task, a wrong-harness run and the setup
script against fake servers, and `host-setup-test.py` checks the generated
units and the uninstall list; neither starts a real harness. A live green run
per host and harness is owner evidence, recorded from the results file.

### Timers without systemd

On a host without systemd, `host-setup.sh` writes the ready timers as
`/etc/cron.d/agentc` entries, by the same rules that enable the systemd
timers: the attention canary and digest once their token (and, for the
canary, the ntfy topic) are set, and one end-to-end canary job per configured
harness once that canary is configured. The schedules come from the same
settings, translated to cron: `CANARY_INTERVAL` as `Nmin` (N dividing 60) or
`Nh`, and the calendars as `hourly`, `daily`, `weekly` or `'*-*-* HH:MM'`;
setup fails on any other form rather than drop a job. Each entry runs
`/opt/agentc/bin/agentc-cron`, which loads the job's environment file as
systemd's `EnvironmentFile=` would (literal values, one pair of surrounding
quotes removed, nothing expanded) and logs to `/var/log/agentc-<name>.log`.
Unlike the timers, cron does not catch up on a run missed while the host was
off (`Persistent=true`), and the jobs run without the units' sandboxing
(`ProtectSystem=strict` and the rest). The updater has no cron job (above).

### Host updater: verified pull updates with rollback

`deploy/agentc/agentc-update.py`, installed by host-setup as
`/opt/agentc/bin/agentc-update`, keeps a supervised Linux host (systemd only:
it drains and restarts `agentc-run` with `systemctl`, so a sysvinit host gets no
updater job)
on the project's latest release. The `agentc-update.timer` (daily with up to an
hour of random delay, `Persistent=true`) starts `agentc-update.service`, a
root oneshot that is not sandboxed, because it replaces files under
`/opt/agentc` and `/etc/agentc`, drops to `agentc-impl` for the preflight and
runs `containment-suite.sh`. A Windows Scheduled Task is deferred until a
Windows host supervises.

#### The release it installs

The updater reads `GET <UPDATE_API_URL>/repos/<UPDATE_REPO>/releases/latest`
and expects these assets (a draft or prerelease, a tag that is not a version
and a non-HTTPS URL are all refused):

- `agentc-host-<version>-linux-<arch>.tar.gz`, one top directory holding
  `bin/agentc-supervisor`, `bin/agent-coordinator`, `bin/agentc-push` and its own
  `SHA256SUMS` (every file, no extras). It may also carry `harness.json`
  (`{"claude": {"file": "harness/claude", "version": "2.1.0"}, ...}`) with the
  harness binaries it names, and `scripts/containment-suite.sh` with the
  `scripts/fake-messages-api.py` it runs (without it the suite fails).
- `SHA256SUMS`, the release asset listing the archive's SHA-256.
- A GitHub build attestation for the archive, checked with `gh attestation
  verify <file> --repo <repo>` (`UPDATE_ATTEST_COMMAND`). Root needs a `gh`
  login (`sudo gh auth login`); a missing `gh` or a refusal rejects the release.

Nothing live changes until the release has passed all three checks (the asset
SHA256SUMS line, the attestation, and the bundle's own manifest) and unpacked
into `/opt/agentc/releases/<version>/`, next to the previous releases. The
unpacker takes only regular files and directories, refuses paths that leave the
directory and bounds the member count and size. The repository's release
workflow builds and attests native x86-64 and aarch64 core bundles and publishes
them for version-tag pushes after release acceptance; manual dispatch runs do
not publish. See the [host updater release contract](../docs/build-release-package.md#host-updater-release-contract).
These bundles contain no vendor harness binaries. With no published matching
asset the updater reports `no-release` and leaves the host unchanged.

#### One run

1. It refuses to start unless `agentc-run` is active, no kill switch is set by
   the owner, and the canary is configured (`E2E_PROJECT`); it takes
   `/var/lib/agentc/locks/update.lock` and the canary lock
   `/var/lib/agentc/locks/e2e-canary.lock`, so a scheduled canary never overlaps it.
2. A release is acted on only if it is newer than what the updater installed. The
   state file `/var/lib/agentc/update-state.json` records the supervisor's hash;
   binaries that host-setup re-pinned no longer match it and count as unknown, so
   the next run installs the latest release over them.
3. **Drain.** It creates the kill switch (`[health] kill_switch`, default
   `/var/lib/agentc/kill-switch`), waits until the heartbeat shows no launch for
   `UPDATE_SETTLE_SECONDS`, then stops `agentc-run`. A launch is never cut off: past
   `UPDATE_DRAIN_TIMEOUT_MINUTES` (240) the run is *deferred* to the next tick,
   having changed nothing.
4. **Switch.** The old `agentc-supervisor`, `agent-coordinator` and `agentc-push`
   are saved under `/opt/agentc/releases/rollback-core-*`, then each file in
   `/opt/agentc/bin` is replaced by an atomic rename.
5. **Check.** `agentc-supervisor preflight` runs as `agentc-impl` on a fresh clone of
   the mirror for each canary harness; the kill switch is removed, `agentc-run`
   starts, and `e2e-canary.py` runs for each harness in `E2E_HARNESSES`. Real
   tasks may be claimed by the new version while the canary runs.
6. **Promote or roll back.** If everything passes the release is recorded as
   installed. If the switch, preflight, restart or canary fails, the run drains
   again (forced after the timeout), restores the saved binaries, restarts
   `agentc-run`, remembers the release as rejected (it is not retried until a newer
   one appears or `--retry`), pages through ntfy and exits 1. A rollback that
   itself fails is paged as `ROLLBACK FAILED` and exits 2: the host needs the owner.

#### Harness updates

If the release carries `harness.json` and a harness differs from the one in
`/opt/agentc/bin`, a second, staged step follows a promoted core: while drained,
the new `claude`/`codex` (a harness the host does not have is never staged or
pinned) is copied beside the live one and must report its
declared version as `agentc-impl`; it is then renamed into place and the `[pinned]`
entries in `/etc/agentc/supervisor.toml` are rewritten (nothing else in the file
changes). The harness is promoted only when **preflight, the end-to-end canary and
the release's `containment-suite.sh`** all pass. Otherwise the previous binary and
the previous `supervisor.toml` come back, a page is sent, and the core update
stays: the harness release is remembered as rejected. `UPDATE_HARNESS=0` turns
the step off.

#### Settings

Every setting has a default in `agentc-update.py`, shown commented in
`/etc/agentc/update.env` (written once, never overwritten). The service also
reads `/etc/agentc/e2e-canary.env` for `E2E_PROJECT`, `E2E_HARNESSES`,
`E2E_NTFY_TOPIC` and `E2E_TIMEOUT_MINUTES`.

| Variable | Default |
| --- | --- |
| `UPDATE_REPO` | `marshallr12/agent_coordinator` |
| `UPDATE_API_URL` | `https://api.github.com` |
| `UPDATE_ATTEST_COMMAND` | `gh attestation verify {file} --repo {repo}` |
| `UPDATE_DRAIN_TIMEOUT_MINUTES` | 240 |
| `UPDATE_CANARY_WAIT_MINUTES` | 180 (two harnesses at the canary's 90-minute timeout; 0 never waits) |
| `UPDATE_SETTLE_SECONDS`, `UPDATE_POLL_SECONDS` | 10, 15 |
| `UPDATE_KEEP` | 3 release directories, besides those a rollback needs |
| `UPDATE_HARNESS` | 1 |
| `UPDATE_NTFY_TOPIC`, `UPDATE_NTFY_URL` | `E2E_NTFY_TOPIC`, `https://ntfy.sh` |
| `UPDATE_MIRROR_BRANCH` | `main` |
| `UPDATE_AS_IMPL` | `setpriv` to `agentc-impl` with an empty environment |
| `UPDATE_CANARY_COMMAND` | `python3 -I /opt/agentc/bin/e2e-canary.py --harness {harness} --timeout-minutes {timeout}`; never wrap it in `flock` on `e2e-canary.lock`: the updater already holds that lock, so a wrapped command would wait on it forever |
| `UPDATE_SUITE_COMMAND` | the release's `scripts/containment-suite.sh` |

The timer's schedule is `UPDATE_CALENDAR` when host-setup runs (default
`daily`). host-setup enables the timer only where the end-to-end canary is ready
(see above); `UPDATE_TIMER=0` installs it but never enables it. Before the
first release that carries an `agentc-host` bundle for the host's architecture
exists (`releases/latest` answers 404, or the latest release has no such
asset), an enabled timer is harmless: each run records outcome `no-release` in
`update.jsonl`, logs one journal line, exits 0 and changes nothing. A malformed
release answer, a checksum or attestation failure and any other fetch failure
still exit 2. `sudo python3 -I
/opt/agentc/bin/agentc-update --check` reports what a run would do and changes
nothing; `--retry` clears the rejected releases. Each run appends a line to
`/var/lib/agentc/update.jsonl`.

The updater and the canary timers both default to `daily`, so a canary may
still be running when the updater starts. The updater takes the canary lock
(`locks/e2e-canary.lock`) and waits for it up to `UPDATE_CANARY_WAIT_MINUTES` (180:
two harnesses at the canary's 90-minute timeout); only a canary that outlasts
that wait defers the run to the next tick. `0` never waits.

#### Manual rollback

```sh
sudo python3 -I /opt/agentc/bin/agentc-update --rollback core      # binaries
sudo python3 -I /opt/agentc/bin/agentc-update --rollback harness   # claude/codex and pins
```

Both drain the same way, restore what the last update saved, run preflight (no
canary) and restart `agentc-run`, and mark the release left as rejected so the
timer does not reinstall it. With the updater unavailable, do the same by hand:
`echo owner | sudo tee /var/lib/agentc/kill-switch` (not `touch`: a switch that
[quiet hours](#quiet-hours) created stays theirs and goes when the window opens),
wait for `heartbeat.json` to show no
`launch`, `sudo systemctl stop agentc-run`, copy each file from
`/opt/agentc/releases/rollback-core-<time>/bin/` over the one in
`/opt/agentc/bin` (`sudo install -o root -g root -m 0755 <saved> <live>`; for a
harness also restore `supervisor.toml` from `rollback-harness-<time>/`), run
`sudo /opt/agentc/bin/agentc-supervisor preflight` with a spec as in
`containment-suite.sh`, `sudo systemctl start agentc-run` and `sudo rm
/var/lib/agentc/kill-switch`. `host-setup.sh --uninstall` removes the timer,
units, script, state, lock and `/opt/agentc/releases`; the results file is kept.

`deploy/agentc/agentc-update-test.py` runs the updater end to end against a
fake release server, systemctl, supervisor, canary and containment suite: a good
release promoted, a failing canary and a failing preflight rolled back and not
retried, a refused attestation, SHA256SUMS mismatch and path escape, a running
launch deferring the run, and good, suite-failing and mis-versioned harnesses.
`host-setup-test.py` checks the generated units, settings and uninstall list. No
real release, `gh`, systemd or harness is involved; a live run on a host is
owner evidence.

### Running the loop against staging

`[run.binding]` in `/etc/agentc/supervisor.toml` replaces the mirror's
binding without editing the mirror or any clone:

```toml
[run]
allow_insecure_loopback = true

[run.binding]
service_url = "http://127.0.0.1:18080"
project_id = "<staging project id>"
# project_name = "<credential directory>"
```

All three sides use it: the loop's own `next`, its role commands (connect,
claim, renew, release), and the reviewer side. For an implementer launch the
loop claimed, `launch` also exports `AGENT_COORDINATOR_REPO_CONFIG` (the
root-owned copy) to the harness, so the agent's own CLI calls go to the same
coordinator rather than the clone's `.agent-coordinator.toml`, and
`AGENT_COORDINATOR_ALLOW_INSECURE_LOOPBACK=true` only for a permitted
loopback `http` origin. A Claude launch reaches a loopback coordinator
through the launch relay (endpoint `coordinator`); Codex reaches it directly
through the firewall's staging port. With `project_name`, the loop copies the
implementer's credential into `<project_name>/config/` of the run's
coordinator state and the reviewer principal's into
`verdict/home/<project_name>/config/`; the source files stay where they are.
At startup the loop removes any other `verdict/home/<name>/` holding a copy
of the reviewer principal's credential, so a changed or removed
`project_name` leaves no stale copy behind; it never follows a symlink there.

The loop keeps cloning from `/var/lib/agentc/mirror.git`, and the push helper
keeps publishing candidates to its GitHub repository. Because the CLI reads a
published candidate back from the project's `repository_url`, which must
also equal the clone's origin, the staging project must use the mirror's
origin URL as its repository; `staging.py project` creates such a project.
The bootstrap project's local bare remote is not reachable from launches.
Staging candidates therefore land in the GitHub repository under
`refs/agent-coordinator/candidates/<staging task id>/<session>`, never on a
branch; nothing integrates them, since the integrator works only with the
production coordinator.

The owner's steps for one claim-to-submission run on mxmini (root steps
need `sudo`; stop at the first failure):

1. Install binaries built from a `main` that includes `[run.binding]` (steps
   1-2 of [bringing up a host](#bringing-up-a-supervised-host)), and keep the
   loop's unit stopped: `sudo systemctl stop agentc-run`.
2. Start staging from the same build:
   `deploy/agentc/staging.py up`.
3. Install the staging credentials with the commands
   `deploy/agentc/staging.py credentials` prints. They replace each role's
   `credentials.toml`; to keep a production entry, merge the two
   `[[credentials]]` entries into one file (entries are keyed by origin).
4. Create the pilot project with the mirror's origin as its repository:

   ```sh
   ORIGIN=$(sudo git -C /var/lib/agentc/mirror.git config --get remote.origin.url)
   deploy/agentc/staging.py project --repository-url "$ORIGIN"
   ```

   It also gives the project the placeholder required-check roster
   `staging-diff-check:v1:any` (a code submission needs a workflow policy;
   `--required-check IDENTITY:VERSION:ENVIRONMENT`, repeatable, replaces
   it) and prints an `AGENTC_STAGING_BINDING=...` line and the
   `[run.binding]` table. Add that table, with `allow_insecure_loopback = true` under
   `[run]`, below the `KEEP` line of `/etc/agentc/supervisor.toml`. Leave
   `[run] reviewer` off for this run.
5. Create one trivial task in it as the staging owner (use the printed
   binding path):

   ```sh
   export AGENTC_STAGING_BINDING=<printed path>
   deploy/agentc/staging.py cli owner --json tasks create --input - <<'EOF'
   {"title": "Staging pilot: add staging-pilot.txt",
    "description": "Create staging-pilot.txt at the repository root holding the single line `staging pilot`. Change nothing else. This staging pilot task needs only `git diff --check` as its gate. Push the candidate and submit.",
    "acceptance_criteria": ["staging-pilot.txt holds exactly `staging pilot`", "No other file changes"]}
   EOF
   ```

   Note the task id it prints.
6. Run one poll as root and keep its output:

   ```sh
   sudo /opt/agentc/bin/agentc-supervisor run --once 2>&1 | tee ~/staging-pilot-run.log
   ```

   It claims the task, launches, renews while the harness works, releases
   the attempt if the agent did not submit, and cleans up; it returns when
   the launch ends. It must report `Launched { task: "<task id>", exit_code: 0 }`.
7. Record the evidence in the task's "Knowledge & evidence", outside Git:
   - claim and submission: `deploy/agentc/staging.py cli owner --json
     request --method get --path
     /api/v1/projects/<project id>/tasks/<task id>/workflow` shows the
     attempt and a submission with `candidate_ref` and
     `candidate_revision`;
   - launch: the run log above, `sudo cat /var/lib/agentc/heartbeat.json`, and
     the task's line in `sudo tail -n 3 /var/lib/agentc/costs.jsonl`;
   - push candidate: `git ls-remote "$ORIGIN"
     'refs/agent-coordinator/candidates/<task id>/*'` names the
     `candidate_revision`.
8. Restore production: remove `[run.binding]` and `allow_insecure_loopback`
   from `/etc/agentc/supervisor.toml` and put back the production
   `credentials.toml` files if step 3 replaced them. The next loop start
   reinstalls the mirror's binding.

To check that the unit starts after a reboot without claiming anything,
set the kill switch first, then reboot:

```sh
echo owner | sudo tee /var/lib/agentc/kill-switch   # not touch: see Quiet hours
sudo systemctl enable agentc-run
sudo reboot
# after the reboot:
systemctl is-active agentc-run
sudo journalctl -b -u agentc-run --no-pager | head -n 20
sudo cat /var/lib/agentc/heartbeat.json
```

`active`, and a heartbeat written after the boot with a `Refused` outcome
naming the kill switch, is the evidence. Remove the kill switch (and disable
the unit) as the pilot plan requires afterwards.
