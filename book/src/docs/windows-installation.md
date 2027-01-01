# Windows host installation

`agentc-supervisor windows-host install` makes a Windows machine a supervised
host: it registers its services, makes their state tree, writes their
configuration and, when there is a push App, installs its key and, when
there is a coordinator, the supervisor's credentials and the coordinator CLI,
and each role's provider token when its file is given.
`windows-host status` reports how a machine differs from an installed host
and changes nothing. `update` installs a new release and goes back to the old one if the
new one does not come up, `rollback` returns to the kept previous release,
and `uninstall` removes the host.

**What this is not.** An installed host is not an admitted host, and the full
acceptance of [step 8h](windows-host-design.md#step-8h-host-acceptance-report-2026-12-27)
ended in a blocker report; [step 8j](windows-host-design.md#step-8j-the-blockers-of-step-8h-run-2026-12-29)
ran those blockers, [step 8k](windows-host-design.md#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31)
and [step 8l](windows-host-design.md#step-8l-the-seven-crashes-at-an-open-request-2027-01-01) ran what was left of three of them, and none admits a host. The installed supervisor service claims nothing unless the acceptance
stand-in or a coordinator is enabled, and a coordinator's launches run only
the fixture command `install` was given unless the owner turns the harness
driver on by hand (`[windows_supervisor.harness]`, which `install` never
writes; see [step 8d](windows-host-design.md#step-8d-the-provider-harness-driver-2026-12-12)). See
[what is not supported](#what-is-not-supported). Besides its tests, the
installer passed one owner-attended acceptance run on MiniAir, with the
stand-in as the workload, and step 8h installed, updated and removed it again
with a real harness as the workload of some rounds. The first is recorded as
[step 7c](windows-host-design.md#step-7c-owner-attended-installer-acceptance-on-miniair-2026-11-24),
and the coordinator loop ran on the installed host in
[step 8a](windows-host-design.md#step-8a-the-coordinator-loop-on-the-installed-host-2026-11-27).

## Prerequisites

- Windows 11 on x86-64. The one evaluated machine runs Windows 11 Pro.
- An **elevated** session of a member of the Administrators group. Both
  subcommands refuse anything else before they read anything.
- `agentc-supervisor.exe`, built in release mode from the exact commit you
  mean to run, with its SHA-256 recorded:

  ```text
  cargo build --release --locked -p agentc-supervisor
  Get-FileHash target\release\agentc-supervisor.exe -Algorithm SHA256
  ```

  `install` copies the binary it is run from. Run it from the build output or
  from any copy; do not copy it into `C:\Program Files\agentc` yourself.
- The remote candidates are published to. With a push App it must be
  `https://github.com/<owner>/<repo>.git`.
- Optionally a GitHub App that may push: its App id, its installation id on
  that repository and a PEM private key. The App needs `contents: write` and
  `metadata: read` on the selected repository and nothing else.
- Git for Windows on the machine's `PATH`, for the publication service. The
  installer does not install or check it; see
  [the pinned native tools](#the-pinned-native-tools).

No configuration file is needed beforehand, and none is read: the installer
writes it.

## Install

The first run needs what has no default: the remote, and the push App if
there is one.

```text
agentc-supervisor.exe windows-host install ^
    --remote https://github.com/OWNER/REPO.git ^
    --app-id 123456 --installation-id 7654321 ^
    --key-source C:\Users\you\Downloads\private-key.pem
```

Without a push App, give `--remote` alone: the publication service then has
no credentials, which only a local remote accepts.

| Argument | Meaning | Default |
| --- | --- | --- |
| `--remote URL` | The one remote candidates are published to | None; required on the first run |
| `--app-id N`, `--installation-id N` | The push App and its installation, given together and with `--key-source` | No App |
| `--key-source PATH` | The App's PEM private key. It is copied, never moved, shown or logged | No key |
| `--start demand\|auto` | When Windows starts the services | `demand` |
| `--stand-in-fixture ARG...` | Enables the acceptance stand-in with this command. The installer records the command and never runs it. Give it last: everything after it is the command | Stand-in off |
| `--no-stand-in` | Turns the stand-in off again | |
| `--coordinator-url URL` | The coordinator's `https://` origin. With the next four, makes a coordinator project the supervisor's source of work (step 8a): it claims, renews, checkpoints and releases that project's tasks and runs the fixture command for each | Coordinator off |
| `--coordinator-project ID` | The project the supervisor claims from | |
| `--coordinator-credential-source PATH` | The supervisor's own agent credential for that project, the `credentials.toml` the dashboard issues for the agent principal you create for the supervisor. It is the implementer's credential. It is copied, never moved, shown or logged | |
| `--reviewer-credential-source PATH` | The reviewer's credential for that project: a supervised read credential the dashboard issues. Optional until the supervisor makes reviewer launches; only on a host with a coordinator, given with the coordinator's arguments or on a later run. It is copied, never moved, shown or logged | No reviewer credential |
| `--coordinator-cli-source PATH` | The coordinator CLI, `agent-coordinator.exe`, of the build the service names (`agent-coordinator.exe compatibility --json`). It is copied beside the binary and known by the SHA-256 the manifest records; the installer never runs it | |
| `--coordinator-fixture ARG...` | The command every coordinator launch runs, unless the harness driver is turned on (step 8d). The installer records it and never runs it. Give it last: everything after it is the command | |
| `--no-coordinator` | Turns the coordinator off again, and with it the reviewer credential. The credentials, the CLI and the CLI's state stay on disk, with their access lists, until `uninstall` removes them | |
| `--implementer-provider-token-source PATH` | A file holding the implementer role's long-lived Claude token, the one `claude setup-token` prints. It is copied, never moved, shown or logged, to `runner-implementer\provider\claude-token`, which only the implementer runner's account can read. On its own: with or without a coordinator, on the first run or a later one | No implementer token |
| `--reviewer-provider-token-source PATH` | The same for the reviewer role, copied to `runner-reviewer\provider\claude-token`, which only the reviewer runner's account can read. A host may enroll one role only | No reviewer token |
| `--harness-directories` | Makes the mirror's directory and the launch root without a provider token, for an acceptance round of the pinned tools | Made with a provider token |
| `--program-dir PATH` | Where the binary and the configuration go | `C:\Program Files\agentc` |
| `--state-dir PATH` | The root of the services' state | `C:\ProgramData\agentc` |

A coordinator's five arguments go together on the install that turns it on,
and the stand-in must be off; a later run needs only what it changes, such
as another `--coordinator-fixture`, or a first `--reviewer-credential-source`.
The two provider token arguments belong to no such group; like every other
argument they go before a fixture argument, which takes everything after it.
For example, on a host without a push App:

```text
agentc-supervisor.exe windows-host install ^
    --remote https://github.com/OWNER/REPO.git ^
    --coordinator-url https://coordinator.example ^
    --coordinator-project 00000000-0000-0000-0000-000000000000 ^
    --coordinator-credential-source C:\Users\you\Downloads\credentials.toml ^
    --coordinator-cli-source C:\Users\you\.local\bin\agent-coordinator.exe ^
    --coordinator-fixture C:\fixtures\fixture.exe sleeper 180
```

The supervisor holds a task after one launch it released, however that
launch ended short of a stop: a fixture never submits, so the task would
otherwise be claimed again on every poll. A task whose launch was settled
after a crash or restart, or ended by a service stop, is claimed once more.
The holds are in `supervisor\unsubmitted.json`; remove the file to claim a
held task again.

Everything `install` is told is recorded in `installer\manifest.json` below
the state root. A later run needs an argument only to change something:

```text
agentc-supervisor.exe windows-host install
agentc-supervisor.exe windows-host install --start auto
```

`install` prints one JSON report and exits 0 when the machine is an installed
host, and 1 otherwise:

- `applied` lists the changes this run made, in order, each with what was
  found and what was wanted. On an installed host it is empty: a second run
  changes nothing.
- `refusals` lists why nothing was changed, or nothing more.
- `tokens` lists each service's token against the privileges it may hold.

The services are registered **stopped**. Start them yourself, the brokers
first:

```text
sc.exe start agentc-egress
sc.exe start agentc-publication
sc.exe start agentc-runner-implementer
sc.exe start agentc-runner-reviewer
sc.exe start agentc-supervisor
```

## What install refuses

A refusal changes nothing. Fix what it names and run `install` again.

| Refusal | Why |
| --- | --- |
| The session is not elevated | Nothing can be registered or secured without it |
| A directory is a link or reparse point | The installer never follows one, and looks at nothing below it |
| A directory is owned by someone other than the system, administrators or its own service | `C:\ProgramData` lets any local user create a directory and own it; such a directory is never adopted |
| A file is where a directory belongs, or the reverse for the key, a credential or a provider token | |
| The key file cannot be used | It is missing, empty, larger than 64 KiB, not a plain file or a link |
| A key is wanted, none is installed and no `--key-source` was given | |
| A coordinator is asked for without all five of its arguments, with an origin that is not `https://`, or while the stand-in is on | The stand-in and a coordinator are never the source of work together |
| A `--reviewer-credential-source` is given on a host without a coordinator | The reviewer credential is only for a coordinator |
| The `--coordinator-cli-source` file does not exist or cannot be read | |
| The `--coordinator-credential-source` or `--reviewer-credential-source` file cannot be used | It is missing, empty, larger than 64 KiB, not a plain file or a link |
| A credential is wanted, none is installed and its `--coordinator-credential-source` or `--reviewer-credential-source` was not given | |
| The `--implementer-provider-token-source` or `--reviewer-provider-token-source` file cannot be used | It is missing, empty, larger than 64 KiB, not a plain file or a link. The installer does not check that its text is a token: the runner does when it reads it |
| A provider token is wanted, none is installed and its `--implementer-provider-token-source` or `--reviewer-provider-token-source` was not given | |
| An installed provider token is a link, or owned by someone other than the system or administrators; or its `provider` directory is owned by anyone else, its runner included | The directory is made by `install` alone, so a token is never read through one the runner made itself |
| The configuration cannot be loaded | The services could not start from it either; it is left for you to fix or remove, never overwritten |
| The installed binary is another release | Replacing an installed release is [`update`](#update), which keeps the one it replaces; `install` never does it, whether or not the services run |
| An update or rollback has not finished | Run `update` or `rollback` again: it finishes or undoes the open one first |
| The release record cannot be read | `installer\releases.json` is not one the installer wrote |
| The service `agentc-runner` is registered | It is the single runner a host installed before step 8b had for both roles. Run [`uninstall`](#uninstall), which removes it, and install again |

If a change fails part-way, `install` stops with an error. The changes it
made are in `installer\journal.jsonl`; run `install` again and it makes the
rest.

## Identities and access lists

Each service runs as its own virtual account, which Windows creates with the
service. None is an administrator and none is LocalSystem.

| Service | Account | Role | Depends on |
| --- | --- | --- | --- |
| `agentc-egress` | `NT SERVICE\agentc-egress` | Forwards a launch's HTTPS requests to the allowed hosts | |
| `agentc-publication` | `NT SERVICE\agentc-publication` | Publishes an implementer launch's candidate to its own ref | |
| `agentc-runner-implementer` | `NT SERVICE\agentc-runner-implementer` | Makes and contains each implementer launch | |
| `agentc-runner-reviewer` | `NT SERVICE\agentc-runner-reviewer` | Makes and contains each reviewer launch | |
| `agentc-supervisor` | `NT SERVICE\agentc-supervisor` | Runs the loop and answers the publication broker | `agentc-runner-implementer`, `agentc-runner-reviewer` |

Every service has the same registration besides its name and role:

| Setting | Value |
| --- | --- |
| Type | Its own process |
| Start | On demand, or automatic with `--start auto` |
| Recovery | Restart after 60 s, twice, then nothing; the count resets after a day. No failure program |
| Preshutdown time limit | 120 s |
| Required privileges | `SeChangeNotifyPrivilege`, `SeImpersonatePrivilege`. Windows documents that it removes every other privilege from the service's token when it starts it; in the [step 7c run](windows-host-design.md#step-7c-owner-attended-installer-acceptance-on-miniair-2026-11-24) each running service's token held exactly these two |

The reviewer runner is started with `windows-service --role runner-reviewer`
and reads `[windows_reviewer_service]`; the implementer runner is the
subcommand's default role and reads `[windows_service]`. Each prepares only
launches of its own role and refuses any other.

A service's SID is derived from its name (`sc.exe showsid
agentc-runner-implementer` prints it) and is the same on every machine. Each
service is configured with the others' SIDs and with nobody else's: the
egress broker serves both runners and opens a launch only for a role its
runner serves, by the account Windows reports for the runner; the
publication broker serves only the implementer runner, and only for
implementer launches, since a reviewer launch never publishes; each runner
serves only the supervisor and uses a broker's pipe only when that broker's
SID owns it; and the supervisor's authority pipe serves only the publication
broker.
The supervisor's runner pipe is the implementer runner's. The supervisor is
configured with the reviewer runner's pipe and SID too, which it checks at
start and does not use yet.

Every directory has a complete, protected access list: nothing is inherited
from `C:\ProgramData` or `C:\Program Files`. The system and administrators
have full control of all of them.

| Directory | Who else | Holds |
| --- | --- | --- |
| `C:\Program Files\agentc` | `BUILTIN\Users`: read and execute | `agentc-supervisor.exe`, `supervisor.toml`, `agent-coordinator.exe` (only with a coordinator), and `releases\<sha256>\` with each kept release's binary and configuration |
| `C:\Program Files\agentc\tools` | `BUILTIN\Users` and every less-privileged package: read and execute | The [pinned tools](#the-pinned-native-tools), which `pin-tools` puts there; `tool-pins.json` beside it records them |
| `C:\ProgramData\agentc` | Nobody | The state tree |
| `...\installer` | Nobody | `manifest.json`, `journal.jsonl`, `releases.json`, and `update.json` while an update is open |
| `...\runner-implementer`, `...\runner-implementer\stand-in-launches`, `...\runner-implementer\probe-launches` | The implementer runner: modify | Its launch journal, `service.log`, stand-in and probe launch directories |
| `...\runner-reviewer`, `...\runner-reviewer\probe-launches` | The reviewer runner: modify | Its launch journal, `service.log`, probe launch directories |
| `...\runner-implementer\provider` | The implementer runner: read and execute | `claude-token`, the implementer's provider token (the implementer runner: read only). Only with an implementer provider token |
| `...\runner-reviewer\provider` | The reviewer runner: read and execute | `claude-token`, the reviewer's provider token (the reviewer runner: read only). Only with a reviewer provider token |
| `C:\agentc-launches` | Both runners: modify. Every less-privileged package: read the attributes of this directory alone, which Git in a launch needs | The provider harness's launch directories. Outside the state tree, at the root of its drive, named `<prefix>-launches`. Only with a provider token or `--harness-directories`. A host with another prefix or state drive must name it as `launch_root` in `[windows_supervisor.harness]` |
| `...\mirror.git` | The supervisor: modify. Both runners: read and execute | The mirror every harness launch's clone is made from. Only with a provider token or `--harness-directories` |
| `...\supervisor` | The supervisor: modify | Launch records, `heartbeat.json`, `service.log`, `unsubmitted.json`, and the coordinator loop's `ledger.jsonl` |
| `...\supervisor\coordinator` | The supervisor: modify | `credentials.toml`, the implementer's credential (the supervisor: read only), the `binding.toml` the supervisor writes for the CLI, and `state\`, the CLI's session state and mutation journals, which the CLI restricts to the supervisor's account. Only with a coordinator |
| `...\supervisor\coordinator\reviewer` | The supervisor: modify | `credentials.toml`, the reviewer's credential (the supervisor: read only). A `state\` the CLI makes here is restricted to the supervisor's account, and `uninstall` takes it back as it does the coordinator's. Only with a reviewer credential |
| `...\runner-implementer\fixture-launches` | The implementer runner: modify | Coordinator launch directories |
| `...\stand-in`, `...\stand-in\queue` | The supervisor: modify | The stand-in's ledger and queue |
| `...\egress` | The egress broker: full control | `service.log` |
| `...\publication` | The publication broker: full control | `service.log`, and each launch's repository below `work\` |
| `...\publication-key` | The publication broker: read and execute | `push-app.pem` (only with a push App) |

The key file itself is readable by the publication account, the system and
administrators and by nobody else. The egress service checks at every start
that it cannot open it and refuses to run if it can. The file you gave
`--key-source` is left where it was: delete it, or keep it somewhere safe,
once the host works. The key stays registered with the App until you remove
it there.

A launch is meant to read nothing below `C:\Program Files\agentc` but the
pinned tools: it runs in an AppContainer, which a grant to Users does not
reach. In the
[step 7c run](windows-host-design.md#step-7c-owner-attended-installer-acceptance-on-miniair-2026-11-24)
the installed runner's launch was refused the program directory and
`supervisor.toml` with error 5; it tried only to list the one and read the
other.

## The pinned native tools

`install` installs one program, `agentc-supervisor.exe`, and nothing else.
The other native tools a host uses are the owner's to bring, and they are
admitted by content, not by name:

| Tool | Used for | What is recorded |
| --- | --- | --- |
| Git for Windows | The publication service's fetch and push | Found on `PATH`. The evaluated version is 2.56.0.windows.4. It is not pinned by hash |
| busybox-w32 `sh` | The POSIX shell of a reviewer's candidate commands; Git Bash does not start in an AppContainer | BusyBox 1.39.0, release FRP-6354-g5f09fb446, SHA-256 `36b266923fc5765b42f5f981319f39568498fba60b53ccf26e8fc1e575e2a9a9` |
| Claude Code | A reviewer harness | 2.1.326, SHA-256 `44e85ac6d3e36b924a0d631d3f69c13a6907491115d71e97c8eb6160c82b2aed`, kept outside the self-updating installation |

| Git for a launch | The supervisor's mirror, a runner's clones and Git inside a launch | 2.56.1.windows.2, the `git.exe` of Git for Windows' `ucrt64\bin`, SHA-256 `e7a4965b06aa75ac8f1ed6799e19567c30a268e4f12412e748d162c04414d0f0` |

Another build of the shell, the harness or a launch's Git is refused. The
design records how the shell and the harness were
[evaluated](windows-host-design.md#a-posix-shell-that-starts-in-an-appcontainer-2026-11-16).

A host whose supervisor makes harness launches, or the acceptance round of
the tools, takes all of them from one pinned directory. Assemble it
anywhere, with these names:

```text
owner-tools\sh.exe                                        the recorded busybox-w32
owner-tools\bash.exe                                      the same file again
owner-tools\claude.exe                                    the recorded Claude Code
owner-tools\git\bin\git.exe                               ucrt64\bin\git.exe of Git for Windows
owner-tools\git\bin\*.dll                                 the libraries beside it
owner-tools\git\libexec\git-core\git-remote-https.exe    ucrt64\libexec\git-core, for an https:// remote
```

Then, with the supervisor and both runners stopped, in an elevated session:

```text
agentc-supervisor.exe windows-host pin-tools --source C:\path\to\owner-tools
agentc-supervisor.exe windows-host check-tools
```

`pin-tools` copies the directory to `C:\Program Files\agentc\tools` with the
supervisor program it is run from, gives it to the administrators and writes
`C:\Program Files\agentc\tool-pins.json`, the SHA-256 of every file there.
Everything in the directory is copied and pinned, so put nothing else in it.
From then on no launch is made while a file differs from its pin, is missing
or is extra, or while anyone but the system or an administrator may change a
file, the directory or a directory above it. Run `pin-tools` again after you
change a tool, and after every `update`, since the tools hold a copy of the
supervisor program. `check-tools` exits 0 only when the tools are as pinned.

### A toolchain for launches that build

A launch can build and test a Rust workspace only when the pinned tools hold
a toolchain: these four directories beside the tools above. Bring all of them
or none; `pin-tools` refuses a part.

```text
owner-tools\rust\bin, rust\lib                  the Rust toolchain 1.99.1-x86_64-pc-windows-msvc
owner-tools\msvc\bin                            MSVC 14.52.37025, bin\Hostx64\x64, without vctip.exe
owner-tools\msvc\include, msvc\lib              its include and lib\x64
owner-tools\sdk\include\ucrt, um, shared        Windows SDK 10.0.26100.0
owner-tools\sdk\lib\ucrt, um                    its lib\...\x64
owner-tools\vendor                              cargo vendor --locked --versioned-dirs
owner-tools\git\bin\git-receive-pack.exe        beside git.exe in Git for Windows, for tests that use a
owner-tools\git\bin\git-upload-pack.exe         repository on disk
```

`cargo.exe`, `rustc.exe`, `cl.exe`, `link.exe` and `kernel32.Lib` must be the
builds recorded in `windows_installer/toolchain.rs`; the rest is held by the
host's pins. `vctip.exe` is the compiler's telemetry program, and `pin-tools`
refuses it: the compiler starts one for each file, and in a launch, which has
no network, they stay until the launch's bounds are used up.

`pin-tools` adds `tools\cargo\config.toml`, the Cargo home of every launch. It
takes crates from `vendor` and never fetches, and a launch may not change it.
So the vendored crates must be those of the `Cargo.lock` that the launch
builds: run `cargo vendor` and `pin-tools` again when it changes.

With a toolchain, every launch and candidate gets its `PATH`, `INCLUDE`, `LIB`
and `CARGO_HOME`, and builds into its own working directory. Raise the
bounds of a launch in `[windows_supervisor.caps]` for it. A build of this
repository ran with `processes = 128`, `process_memory_mb = 8192` and
`job_memory_mb = 20480`.

The tree of some 28,000 files is hashed before each launch and before its
clone, which took about 20 seconds each time on MiniAir. Pinning it took about
ten minutes.

`install --harness-directories` makes the mirror's directory and the launch
root on a host without a provider token, which an acceptance round of the
tools needs.

## The generated configuration and its defaults

`install` writes `C:\Program Files\agentc\supervisor.toml`. Every setting has
an in-code default, and the installer writes only what differs from it. On a
default installation with a push App the file is, after three comment lines
that say who wrote it:

```toml
[windows_egress]
reviewer_runner_sid = "S-1-5-80-98028746-2285156463-597573916-1049293888-2622348257"
runner_sid = "S-1-5-80-3121910587-1885421601-361127671-679912157-2738331146"

[windows_publication]
app_id = 123456
installation_id = 7654321
remote = "https://github.com/OWNER/REPO.git"
runner_sid = "S-1-5-80-3121910587-1885421601-361127671-679912157-2738331146"
supervisor_sid = "S-1-5-80-3306791472-2437056731-757402864-3670258214-3591831055"

[windows_reviewer_service]
client_sid = "S-1-5-80-3306791472-2437056731-757402864-3670258214-3591831055"
egress_broker_sid = "S-1-5-80-1897209490-1139552037-2514284598-2277624500-1663993593"
egress_control_pipe = "agentc-egress-control"
network_policy = "agentc"
network_policy_accounts = ["S-1-5-80-3121910587-1885421601-361127671-679912157-2738331146", "S-1-5-80-98028746-2285156463-597573916-1049293888-2622348257"]

[windows_service]
client_sid = "S-1-5-80-3306791472-2437056731-757402864-3670258214-3591831055"
egress_broker_sid = "S-1-5-80-1897209490-1139552037-2514284598-2277624500-1663993593"
egress_control_pipe = "agentc-egress-control"
name = "agentc-runner-implementer"
network_policy = "agentc"
network_policy_accounts = ["S-1-5-80-3121910587-1885421601-361127671-679912157-2738331146", "S-1-5-80-98028746-2285156463-597573916-1049293888-2622348257"]
pipe_name = "agentc-runner-implementer"
publication_broker_sid = "S-1-5-80-2610527295-3093505124-3895824955-3994243965-1923114604"
publication_control_pipe = "agentc-publication-control"
serves = "implementer"
state_dir = 'C:\ProgramData\agentc\runner-implementer'

[windows_supervisor]
publication_broker_sid = "S-1-5-80-2610527295-3093505124-3895824955-3994243965-1923114604"
reviewer_runner_sid = "S-1-5-80-98028746-2285156463-597573916-1049293888-2622348257"
runner_pipe = "agentc-runner-implementer"
runner_sid = "S-1-5-80-3121910587-1885421601-361127671-679912157-2738331146"
```

`[windows_service]` is the implementer runner and `[windows_reviewer_service]`
the reviewer runner. The in-code defaults of `[windows_service]` are those of
a single runner for both roles, `agentc-runner` with `serves = "any"`, so the
implementer runner's name, pipe, state directory and `serves` are written, as
is the supervisor's `runner_pipe`. The reviewer runner's in-code defaults are
its own, so only its SIDs and the egress control pipe are written, and the
supervisor's `reviewer_runner_pipe` is its default. The reviewer runner is
given no publication broker: a reviewer launch never publishes. The control
pipes are written because their default is empty, which offers a launch no
broker at all. The reviewer runner's SID, `reviewer_runner_sid`, is written
in `[windows_egress]` and `[windows_supervisor]` because its default is
empty: no reviewer runner, and an egress broker that lets `runner_sid` open
launches of both roles. `[windows_publication]` has no such entry: its
`runner_sid` opens implementer launches only, in every configuration. Each
runner's `network_policy` and `network_policy_accounts` are written because
their defaults are empty, which has a runner ask for no launch network
policy: they name the host's service prefix, from which the policy's keys
follow, and the two runner accounts the policy applies to. A runner that has
them prepares and starts a launch only while the filter engine holds the
whole policy (see [the launch network policy](windows-host-design.md#step-8e-the-launch-network-policy-decided-2026-12-08)).
The host also needs the Windows Defender Firewall service (`MpsSvc`)
running, as Windows has it by default: while that service is stopped
Windows creates no AppContainer profile, so a runner refuses every launch.
Running the host without it is not supported.

With a coordinator, the file also has a `[windows_supervisor.coordinator]`
table: `enabled = true`, `service_url`, `project_id` and `fixture` as
`install` was told, and the paths of the CLI, the coordinator directory, the
launch root and the ledger where they are not the in-code default.

The installer **manages** these entries, in every table: the service names,
state directories and pipe names, the SIDs, the remote, the App's ids and key
path, the egress broker's `must_not_open` list and the whole
`[windows_supervisor.stand_in]` and `[windows_supervisor.coordinator]`
tables. `status` reports a managed entry
whose value differs and `install` puts it back; a managed entry is left out
of the file when its value is the default.

Every other entry is yours: the grace periods and time limits, the egress
allow-list (`egress_allow_extra`), `[run]`, and anything else
`deploy/agentc/supervisor-windows.example.toml` in the repository shows with
its default. `install` keeps them when it rewrites the file. It does not keep
comments.

The preshutdown time limit Windows enforces is the installer's 120 s. If you
raise `preshutdown_timeout_seconds` above it, a runner says so in its log
at start and Windows still ends it at 120 s.

## Status and repair

```text
agentc-supervisor.exe windows-host status
```

`status` takes no inputs: it reads the manifest. It prints the same report
as `install`, with the changes `install` would make under `pending`, and
exits 0 only when there are none, nothing is refused, and every running
service's token could be read and holds exactly the privileges on the list. On a machine with no
manifest it reports that nothing is installed.

Each kind of drift has its own repair, so `install` on a drifted host
changes only what drifted:

| Drift | Change |
| --- | --- |
| A service is not registered | `create_service`, then its recovery, preshutdown limit and privileges |
| Command line, start type, dependencies or account | `set_bin_path`, `set_start_type`, `set_dependencies`, `set_account` |
| Recovery, preshutdown limit or required privileges | `set_recovery`, `set_preshutdown`, `set_privileges` |
| A directory is missing | `create_directory` |
| A directory's, the key's, a coordinator credential's or a provider token's access list differs in any entry | `set_access_list` |
| A managed configuration entry differs | `write_config`, naming the entries |
| The key is missing, or a different `--key-source` is given | `install_key` |
| The coordinator credential is missing, or a different `--coordinator-credential-source` is given | `install_credential` |
| The reviewer credential is missing, or a different `--reviewer-credential-source` is given | `install_reviewer_credential` |
| The implementer's provider token is missing, or a different `--implementer-provider-token-source` is given | `install_implementer_provider_token` |
| The reviewer's provider token is missing, or a different `--reviewer-provider-token-source` is given | `install_reviewer_provider_token` |
| The installed coordinator CLI is missing or has another SHA-256 than the manifest records | `install_cli` |

In `tokens`, `stopped` means the service has no process and so no token to
read. It is not a pass: start the service and run `status` again to see what
its token holds.

## Update

Build the new release and record its SHA-256 and the commit it was built
from, as for an install. Then run `update` from the new build, not from
`C:\Program Files\agentc`:

```text
cd C:\src\agent_coordinator
target\release\agentc-supervisor.exe windows-host update ^
    --sha256 <SHA-256 of that file> --source-commit <full commit>
```

The update is refused, with nothing changed, unless the binary has exactly
that SHA-256, was built from exactly that commit, from a tree with no
uncommitted changes, and the host is one `install` would not refuse. It then
goes through these stages, writing each to `installer\update.json`, flushed
to disk, before the next begins:

1. **Stage and keep.** It copies itself to `releases\<sha256>\` below the
   program directory and checks the copy's digest. It copies the installed
   binary and `supervisor.toml` to `releases\<old sha256>\`.
2. **Stop.** It stops the supervisor, then the implementer and the reviewer
   runner, then the brokers, and waits for each (up to 150 s each). A runner
   stops admitting launches at once, asks each launch to stop, ends what is
   left at its `stop_grace_seconds` deadline and journals each end. A service
   that stops with an error, such as a runner whose launches Windows has not
   confirmed ended, stops the update before anything is switched.
3. **Switch.** It puts the new binary in place and writes the configuration:
   your entries kept, the managed entries as the new release has them.
4. **Start and check.** It starts every service, the brokers first. Each
   must report running within 60 s, write its start line to its
   `service.log` after the update asked it to start, and still run 5 s
   later.
5. **Settle.** Services that were stopped before the update are stopped
   again. The release record now names the new release as current and the
   old one as previous; other kept releases are removed.

If a stage before the checks pass fails, the update is undone: the services
are stopped, the old binary and its configuration are put back, the services
that ran before are started and checked again, and the new release is
recorded as **rolled back**. An update to a rolled-back release is refused
until you ask for it again with `--retry`.

If the update is interrupted, by a crash, a kill or a power loss, the next
`update` or `rollback` finishes it when the checks had passed and otherwise
undoes it, before doing anything else; an undone update whose release had
already been put in place is recorded as rolled back. Either way the
services that ran before the update run again, also after a power loss.
Another program that reads the installed binary or the configuration at the
moment it is replaced, such as a monitor or a virus scanner, makes Windows
refuse the replacement ("Access is denied"). The installer tries again for up
to 10 s. If the file is still held then, the update is undone; if an undo stops
for the same reason, the services stay stopped until you run `update` again,
which finishes it.
The host is never left with one release's binary and the other's
configuration. `install` and `status` refuse while an update is open.

A release older than step 8a cannot read a manifest that names a
coordinator, since it knows no coordinator entry and refuses entries it does
not know; so its `install` and `status`, and an `update` run from it, refuse
such a host. Run `install --no-coordinator` before going back to such a
release: a manifest without a coordinator names no coordinator entry, and
every release reads it. Likewise a release older than step 8c cannot read
a manifest that records a reviewer credential; `--no-coordinator` clears
that entry too. A release older than step 8d's provider token enrollment
cannot read a manifest that records a provider token either, and no
argument clears that entry: going back to such a release takes an
`uninstall` and a new install.

`update` prints one JSON report and exits 0 when the new release is
installed (or was already). Its `outcome` is `updated`, `unchanged`,
`reverted` (with the `reason`) or `refused` (with `refusals`); `resumed` says
that it finished or undid an earlier run's update.

## Rollback

```text
C:\some\copy\agentc-supervisor.exe windows-host rollback
```

`rollback` returns to the kept previous release and the configuration it
ran with, through the same stages, and records the release it left as rolled
back. Afterwards no previous release is kept, so a second `rollback` is
refused. Run it from a copy of the binary outside the program directory: a
binary in the program directory would replace itself.

## Uninstall

```text
C:\some\copy\agentc-supervisor.exe windows-host uninstall
```

`uninstall` stops each registered service, the supervisor first, deletes
each, removes `C:\Program Files\agentc` and `C:\ProgramData\agentc`, and
deletes each service account's profile under `C:\Windows\ServiceProfiles\`.
On a host installed before step 8b it also stops and deletes that host's
single runner, `agentc-runner`, right after the supervisor, and deletes its
account's profile. It also removes the harness launch root
(`C:\agentc-launches`) when there is one, and refuses a link, a file or a
directory someone else owns at that path. Launch directories a runner made
there that it cannot remove are listed under `left`; in step 8h the uninstall
removed those of one launch left behind on purpose.

- It refuses, with nothing changed, a root that is a link, one someone
  else owns, or one that holds anything the installer did not make there,
  so a mistaken `--program-dir` removes nothing.
- Nothing is removed through a link: a link or junction inside the trees
  is removed itself, never what it points to. A file that cannot be
  removed is listed under `left`. Ownership is taken only of the
  coordinator CLI's `supervisor\coordinator\state` and
  `supervisor\coordinator\reviewer\state`, which the CLI restricts to the
  supervisor's account: each is given to the administrators first (with
  the take-ownership privilege, never through a link), then removed.
- The AppContainer profiles the launches made belong to the account of the
  runner that made them, and live in its service profile; they are listed
  under `launch_profiles`, from the launch journals in `runner-implementer`,
  `runner-reviewer` and an earlier host's `runner`, and go with that profile.
- Windows keeps a service account's profile loaded after the service has
  stopped, often until a restart. Such a profile is listed under `pending`:
  restart Windows and run `uninstall` again.
- It is safe to run again at any point; a run on a removed host changes
  nothing and exits 0.
- It never touches WSL: no distribution, no `.wslconfig`, no WSL setting.

The push App's key file goes with the state tree, but the key stays
registered with the App until you delete it in the App's settings on GitHub;
`uninstall` says so under `notes`. Likewise each coordinator credential
file, the supervisor's and, when it is installed, the reviewer's, goes with
the state tree, but its token stays valid until you revoke it on the
coordinator; `notes` names each. Each role's provider token file goes with
the state tree as well, but the token stays valid at the provider until you
revoke it there; `notes` names each of those too. `uninstall` exits 0 only
when nothing of the host is left, so it exits 1 while a service profile is
`pending`.

## Provider enrollment and credentials

The installer stores at most five secrets: the push App's private key,
in a directory only the publication account can read; with a coordinator,
the supervisor's agent credential, the implementer's, which only the
supervisor's account can read; and, when `--reviewer-credential-source` was
given, the reviewer's credential, a supervised read credential issued in the
dashboard, which only the supervisor's account can read too; and each
role's provider token, when its argument was given (see
[identities and access lists](#identities-and-access-lists)). The reviewer
credential is optional until the supervisor makes reviewer launches. The
supervisor hands a coordinator token only to the CLI processes it starts
itself, in their environment; no launch is given it.

A provider token is a role's long-lived Claude token, the one
`claude setup-token` prints. Making it is a separate interactive step the
owner does outside any service; the installer enrolls no provider account
and only copies the file it is given:

```text
agentc-supervisor.exe windows-host install ^
    --implementer-provider-token-source C:\Users\you\implementer-token.txt ^
    --reviewer-provider-token-source C:\Users\you\reviewer-token.txt
```

- The implementer's token is `runner-implementer\provider\claude-token`
  and the reviewer's `runner-reviewer\provider\claude-token`, below the
  state root. Each role is enrolled on its own, and neither needs a
  coordinator.
- Besides the system and administrators, only that role's runner account
  can read the file, and it cannot change it. The other runner, the
  supervisor, the brokers and a launch's AppContainer are granted nothing
  on it or on its directory.
- A runner reads its own role's file when the supervisor's start request
  asks for the role's provider credential, checks that its text is a
  token, and adds it to that harness launch's environment at the start
  and to nothing else. The request carries no token, and the supervisor
  never holds one. A request that asks for it on a host where it is not
  enrolled is refused.
- The file you gave is left where it was: delete it once the host works.
  To replace a token, run `install` with the new file. The token stays
  valid at the provider until you revoke it there.

A runner asks for the token only for a launch of the harness driver, which
is off unless the owner turns it on. No provider harness is admitted; see
[what is not supported](#what-is-not-supported).

## What is not supported

These are not supported, and the installer does not make them so:

- Windows Server, Windows Home, ARM64 and Windows builds other than the
  evaluated one (Windows 11 Pro x86-64, build 26300). A different build needs
  the same acceptance gates.
- Any provider harness or role: the Claude reviewer and implementer and the
  Codex implementer and reviewer are all unsupported on a Windows host, as
  are browser, MCP and auxiliary tools. The design's
  [support matrix](windows-host-design.md#target-and-support-matrix) records
  why. A browser is refused: with a `[verification.<project>]` table for the
  coordinator's project the supervisor stops at its start and says so in its
  log. Have UI criteria reviewed on a Linux host.
- WSL as a host, or as a fallback for a Windows host.
- API billing in place of the owner's provider enrollment.
- Editing `supervisor.toml`'s managed entries, or replacing the installed
  binary, by hand: `install` puts a managed entry back, and only `update`
  replaces a release.

## Logs and diagnostics

| Where | What |
| --- | --- |
| `C:\ProgramData\agentc\installer\journal.jsonl` | One line before and one after every change `install` made, with the run, the time and any failure |
| `C:\ProgramData\agentc\installer\manifest.json` | What `install` was told |
| `C:\ProgramData\agentc\installer\releases.json` | The current release, the kept previous one and every release that was rolled back |
| `C:\ProgramData\agentc\installer\update.json` | Only while an update or rollback is open: its stage and what it needs to finish or undo it |
| `C:\ProgramData\agentc\<service>\service.log` | Each service's own log. A broker logs its token's user, groups and privileges at start; each runner logs its preshutdown limit; with a coordinator, the supervisor logs each claim, renewal, checkpoint and release as `agentc-supervisor coordinator: <event> task=... session=... attempt=... generation=...` |
| `C:\ProgramData\agentc\supervisor\heartbeat.json` | The supervisor loop's state and, when it claims nothing, why |
| `C:\ProgramData\agentc\supervisor\ledger.jsonl` | With a coordinator: every claim, launch, renewal, checkpoint, release and recovery verdict of the coordinator loop, which `agentc-supervisor.exe stand-in-judge --coordinator --ledger <file>` checks |
| `C:\ProgramData\agentc\supervisor\unsubmitted.json` | The tasks the supervisor holds and why; remove it to claim a held task again |
| `C:\ProgramData\agentc\stand-in\ledger.jsonl` | Every claim, launch and release of the acceptance stand-in |
| Windows Application event log, source = the service's name | Why a service failed to start or stopped with an error |

Windows' own tools read the installer's work back independently:

```text
sc.exe qc agentc-runner-implementer
sc.exe qfailure agentc-runner-implementer
sc.exe qprivs agentc-runner-implementer
sc.exe showsid agentc-runner-implementer
icacls C:\ProgramData\agentc\publication-key\push-app.pem
```

Reading the state tree needs an elevated session. Nothing the installer
prints, journals or records contains key or credential bytes.
