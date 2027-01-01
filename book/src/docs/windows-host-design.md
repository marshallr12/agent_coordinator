# Native Windows supervisor: design and prototype

Status: **proposed; phases 1 to 6 and the installer of phase 7 are
delivered; phase 8 ran and ended in a blocker report; no Windows host is
admitted and nothing is approved for unattended execution**. Task
`7011c55f-652e-47d3-a409-7d46420c7eb6` activates a native Windows replacement
for the abandoned WSL host approach. Its first phase, task
`a9126e52-654c-4b26-8a7d-7748261d2c4a`, delivered this design and the
containment prototype; the [delivery phases](#delivery-phases-and-gates)
table lists every later phase and its task. The installed services have run
an acceptance stand-in and, since
[step 8a](#step-8a-the-coordinator-loop-on-the-installed-host-2026-11-27), a
coordinator loop, first with a probe fixture and then with native Claude
Code in both roles. The [step 8h report](#step-8h-host-acceptance-report-2026-12-27)
says, row by row, what the installed host has demonstrated, and
[step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29) what has become of the
blockers it named, with [step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31) and [step 8l](#step-8l-the-seven-crashes-at-an-open-request-2027-01-01) for what was run since; the [step 7d gap report](#step-7d-host-acceptance-gap-report-2026-11-25)
is the same account from before phase 8. This chapter does
not claim that a production Windows sandbox is implemented. The
[current implementation](implementation-status.md) remains authoritative. The
Linux backend remains supported.

Every statement here is one of two kinds. A **proposed** mechanism is design
intent that nothing has exercised. **Demonstrated** behavior was observed by the
prototype on the one evaluated host, under the identity and limits recorded in
[MiniAir findings](#miniair-findings-2026-11-09), or, in the reports of the
later steps, by the installed host. A demonstration on that host
is evidence for this design. It is never host admission.

## Threat model and authority

Treat repository files, build scripts, tests, package hooks, model output and
every worker command as hostile. Assume an attacker can execute arbitrary native
code under its worker token and knows all paths, pipe names, process IDs,
package SIDs and launch IDs. A random name is not an access check. Protect the
workstation user, service processes, provider/coordinator credentials, Git
publication key, role state, other launches (including launches of the same
role), immutable tools, policy and mirrors. Protect reviewer credentials from
the reviewed candidate.

The account a launch runs as matters as much as its package. Windows grants
application packages read access to parts of the launching user's own registry
hive, so a launch that runs as the workstation owner can read the owner's
settings. The prototype demonstrated this. A launch must therefore never run as
the owner or as an account that holds provider, coordinator or publication
credentials.

A window station is part of the boundary. A launch that shares the interactive
window station shares its clipboard, atoms and window messages. Windows gives
an account one unnamed window station per logon session, and only an
administrator may create a named one. Launches that run as one account in one
logon session therefore share a station: their desktops are separate, their
clipboard and atom table are not.

Trust the Windows kernel and administrator-installed service binaries and
policy. Administrator/kernel compromise, physical attacks and side channels are
outside this boundary. Resource exhaustion is bounded, not eliminated. Service
tokens and ACLs are local enforcement; coordinator review independence still
depends on distinct eligible principals and the live project policy.

No service offers remote arbitrary command execution. Work is selected through
the existing authenticated coordinator workflow. A local runner accepts only a
validated launch manifest from its supervisor service identity. Provider
enrollment stays a separate interactive setup operation outside worker state;
since [step 8d](#step-8d-the-provider-harness-driver-2026-12-12) the token it
yields is copied by the installer into state only its role's runner reads.

## Target and support matrix

The **evaluation target** is MiniAir: native Windows 11 Pro x86-64, version
26H2, build 26300.9818, observed 2026-11-09. This is an observation, not a
supported production OS assertion. No Windows edition/build or harness/role
combination is admitted until its exact combination has an acceptance report.
Windows Server, ARM64, Windows Home, older Windows builds and WSL are not
covered by this prototype. A different build needs the same acceptance gates.

| Component | Evaluation choice | Admission state |
| --- | --- | --- |
| Python | Native CPython 3.14, stdlib ctypes probe driver | Experiment driver only |
| Rust/Cargo | Rust 1.99.1, MSVC tools 14.52.37025 and Windows SDK 10.0.26100.0; offline, locked, isolated caches | **In part**: the workspace builds in both kinds of launch of the installed host, and the tests that need what a launch is denied fail there; see [step 8i](#step-8i-the-workspace-built-and-tested-in-a-launch-2026-12-17). No worker profile is admitted |
| Git | Native pinned Git, no hooks, disabled direct push | Unpinned. Since [step 8d](#step-8d-the-provider-harness-driver-2026-12-12) an owner-supplied native Git (2.56.1 in the tests) commits and bundles inside a launch whose directories are below a drive-root directory it may read the attributes of, and the runner clones with it. Since [step 8g](#step-8g-pinned-tools-clones-from-a-mirror-protected-state-2026-12-16) it is pinned by hash with the rest of the tool tree, and a clone is made from a mirror with hooks and direct push off |
| Claude reviewer | Native pinned release with all command paths examined | Unsupported for a host; **one contained run passed**. Phase 5 [observed the command paths](#native-claude-code-command-paths-2026-11-14) of 2.1.325 uncontained. Its Bash tool runs Git Bash, which [does not start in an AppContainer](#git-bash-does-not-start-in-an-appcontainer-2026-11-14); a pinned busybox-w32 shell [does](#a-posix-shell-that-starts-in-an-appcontainer-2026-11-16). On 2026-11-17 build 2.1.326 ran [inside a less-privileged reviewer launch](#native-claude-code-in-a-contained-reviewer-launch-2026-11-17), and its one Bash command went through the prefix and the shim into the candidate. The capability record admits only 2.1.326 by SHA-256, with only routed tools and a ready candidate runner. [Step 8d](#step-8d-the-provider-harness-driver-2026-12-12) built the driver: natively, with a fake provider and a synthetic token, a reviewer launch a real runner prepared completed a conversation through the bridge and its candidate reached nothing of the credential the harness held. Off by default. On 2026-12-18 [one installed run](#step-8d-installed-run-2026-12-18) with the real credential: a reviewer launch on a published candidate approved it through the coordinator, its commands in the candidate and the provider through the egress broker only, and the candidate reached nothing of the credential; the control in the harness was taken only from outside, as the owner. [Step 8h](#step-8h-host-acceptance-report-2026-12-27) ran more launches of the role; no harness is admitted |
| Claude implementer | Native pinned release with all command paths examined | Unsupported. Its Bash tool needs the same shell. Since [step 8d](#step-8d-the-provider-harness-driver-2026-12-12) build 2.1.326 has run natively as a planned implementer behind the bridge against a fake provider, in `bypassPermissions` with the role's deny rules. Off by default. On 2026-12-18 [one installed run](#step-8d-installed-run-2026-12-18) with the real credential: an implementer launch committed, published through the publication broker and submitted through the host, and its direct network attempts were refused; its own output log was not kept. [Step 8h](#step-8h-host-acceptance-report-2026-12-27) ran more launches of the role; no harness is admitted |
| Codex implementer/reviewer | Native pinned release with all command paths examined | Unsupported; no Windows interception evidence |
| Browser | Pinned, in a bounded context of its own | **Unsupported, and refused**: the supervisor service stops at its start when the coordinator's project has a `[verification.<project>]` table ([step 8g](#step-8g-pinned-tools-clones-from-a-mirror-protected-state-2026-12-16)). UI criteria are reviewed on Linux |
| MCP and auxiliary tools | Individually pinned and brokered | Unsupported until alternate execution paths are tested |

Record full executable paths, SHA-256, reported versions, OS revision and source
commit/tree in each acceptance report. An available executable or a generic
AppContainer test does not qualify a harness. Do not substitute API billing for
the owner's provider enrollment model. The [earlier Codex evaluation](codex-reviewer-isolation.md)
is historical Linux evidence, not Windows permission to launch or a WSL fallback.

### Native Claude Code command paths, 2026-11-14

Phase 5 (task `61fe9ca2`) first observed how native Claude Code runs
commands on MiniAir, before building anything on it. The harness was
`C:\Users\marsh\.local\bin\claude.exe`, version 2.1.325, SHA-256
`87e0cb6ae0f4775da388cd3043f4d8097ef961dcddbf55fe90bc61ffc3f57a30`, run as
the owner from an ordinary (not contained) session with a logging
`CLAUDE_CODE_SHELL_PREFIX` script in a scratch directory. These are
**observations of one version as the owner**, not a contained launch.

| Question | Observed |
| --- | --- |
| How the prefix is called | Through Git Bash (`/usr/bin/bash`, GNU bash 5.3 for Cygwin/MSYS), with exactly one argument: the whole wrapped command, `source <shell snapshot> ... && eval '<command>' < /dev/null && pwd -P >\| %TEMP%\claude-XXXX-cwd`. This is the form the Linux candidate shell already expects. The prefix must run it with `bash -c`; executing the argument as a program fails with status 127 |
| Background commands | A `run_in_background` Bash call reaches the prefix the same way |
| Hooks | Every hook command (user and plugin `SessionStart`, `PreToolUse`, `Stop`, `SessionEnd`) also runs through the prefix. A reviewer launch must therefore run with no hooks of its own, or they run as candidate commands |
| The native PowerShell tool | **Bypasses the prefix**: a PowerShell call ran in its own process with no prefix call. On Windows it is a candidate route outside the boundary unless it is not offered |
| Tool allowlist | `--tools Read Glob Grep Bash`, the Linux reviewer allowlist (`role_settings::allow`), leaves exactly those four tools; `--disallowedTools PowerShell` removes only the one named |
| The Linux reviewer flags | With `--safe-mode --setting-sources user --strict-mcp-config --permission-mode dontAsk --permission-prompts none --tools Read Glob Grep Bash` the harness reported tools `Bash, Glob, Grep, Read`, no MCP server (the account's claude.ai connectors did not attach), no user hook ran, and the one Bash call went through the prefix |
| What still loaded | Plugins (language servers among them) and skills installed in the owner's profile. A role account's profile holds none; a launch must still be checked for them |
| The tracked working directory | The cwd file is written by the wrapped command, inside the prefix. As on Linux, the candidate context must not be able to rewrite it after the command, so the shim has to own it |

What this settles: the prefix carries every Bash route that was observed,
and the one route that bypasses it, the PowerShell tool, is not offered under
the reviewer allowlist. What it does not settle: whether any other route
(language-server plugins, file tools reading candidate files with the
harness's rights) executes candidate code, and how the shim behaves under a
contained reviewer token. A Claude reviewer on Windows stays refused until
the candidate runner exists and passes its fixture checks.

### Git Bash does not start in an AppContainer, 2026-11-14

Step 5c found a **blocker** for this proposal and for any contained native
Claude Code launch. On MiniAir, the Git for Windows `bash.exe` (GNU bash
5.3.15, MSYS2 runtime `msys-2.0.dll`), started through the launcher in a
full AppContainer and in a less-privileged one, ends during start-up with
status `0xC0000142` (DLL initialisation failed) after printing

```text
*** fatal error - NtCreateDirectoryObject(\BaseNamedObjects\msys-2.0S5-<key>): 0xC0000022
```

`0xC0000022` is access denied. The runtime makes its shared objects in a
fixed directory under `\BaseNamedObjects` with a native call. Windows moves
an AppContainer's ordinary named objects into the container's own namespace,
but not a native call naming that path, so the token is refused. No setting
of the runtime was found that changes the path. The test
`git_bash_does_not_start_in_an_appcontainer` in
`crates/supervisor/tests/windows_candidate.rs` asserts this, so it will say
when a later runtime starts.

What it means:

- **The candidate** cannot run Git Bash, so the proposal's candidate shell
  needs another shell that starts in an AppContainer.
- **The reviewer harness** cannot either. Native Claude Code runs every Bash
  command, and the shell prefix itself, through Git Bash
  ([observed](#native-claude-code-command-paths-2026-11-14)), so a Claude
  Code launch inside the launch boundary has no working Bash tool. That holds
  for an implementer as much as for a reviewer.

A Claude reviewer and a Claude implementer on Windows stay refused. The
capability record already refuses both, since nothing reports a ready
candidate runner.

### A POSIX shell that starts in an AppContainer, 2026-11-16

Task `d8ae17f5` looked for a shell that does start, on MiniAir, through the
same launcher. Two shells were tried. A look at `PATH` and at the usual places (Git for
Windows, scoop, chocolatey, MSYS2, Cygwin) found no other POSIX shell on the
host, except that Git for Windows also ships `dash.exe` (SHA-256
`a5c7d5d3fd27a5ad356e275f200e49ca277a066001f58dfd709dbc615007e1e6`), which
uses the same `msys-2.0.dll` and was **not tried**.

| Shell | Version and SHA-256 | In an AppContainer through the launcher |
| --- | --- | --- |
| Git for Windows `bash.exe` | GNU bash 5.3.15(2), Git 2.56.0.windows.4; `bash.exe` `5490d0da5e7cf9d92068cc48fcc590f2bcf8564add8ff91c3b5fe541eb2d72e3`, `msys-2.0.dll` `2a89b7c31b323c42e2fb37900af087aeb27417694e630a210bc75b0369410bc7` | **Does not start**, full or less privileged: the [failure above](#git-bash-does-not-start-in-an-appcontainer-2026-11-14), seen again on 2026-11-16 |
| busybox-w32 `sh` | BusyBox 1.39.0, release FRP-6354-g5f09fb446 of 2026-10-27, file `busybox-w64u-FRP-6354-g5f09fb446.exe` (64-bit, Unicode), 683,520 bytes, `36b266923fc5765b42f5f981319f39568498fba60b53ccf26e8fc1e575e2a9a9` | **Starts and runs**, full and less privileged alike |

The busybox-w32 file was downloaded from the publisher's
[download directory](https://frippery.org/files/busybox/) with the owner's
approval of that exact file, and its hash matches the publisher's
`SHA256SUM`. The publisher's signature was not checked. It is one program
with no runtime library of its own, and it runs the shell when its file is
named `sh.exe`. It is kept outside the repository; the tests find it through
`AGENTC_TEST_POSIX_SHELL`, read it once, refuse bytes with another hash and
run only the bytes they checked. Where the variable is unset they say on
standard error that nothing was checked, and the test harness still counts
them as passed. The pin is the tests' own: the runner starts whatever shell
its driver names, and nothing in the product checks a hash yet.

**What ran.** `the_pinned_shell_runs_in_an_appcontainer` in
`crates/supervisor/tests/windows_candidate.rs` copies the file as `sh.exe`
into a directory only the launch's package may read, and starts it with
`-c` and this script, once in a full and once in a less-privileged
AppContainer (`registryRead`, no network capability). The launch sets
`LOCALAPPDATA` and `TMP` to its working directory, sets no `TEMP`, and sets
`PROBE_KEPT` to `as given`:

```text
echo started; echo abc | tr a-c A-C | cat; (exit 3); echo "sub $?";
x=$(echo inner | sed s/inner/captured/); echo "$x";
(sleep 1; echo late > bg) & echo early; wait; echo "waited $?"; cat bg;
case "$LOCALAPPDATA" in *\\Packages\\*\\AC) echo local-replaced;; *) echo local-kept;; esac;
case "$TMP" in *\\AC\\Temp) echo tmp-replaced;; *) echo tmp-kept;; esac;
case "$TEMP" in *\\AC\\Temp) echo temp-added;; *) echo "temp=$TEMP";; esac;
[ -d "$TMP" ] && echo temp-directory || echo no-temp-directory;
echo "other=$PROBE_KEPT";
export TMP=C:/zz; sh -c 'echo "child=$TMP"'; cmd /c "echo cmd=%TMP%"; exit 7
```

Both runs ended with status 7 and printed exactly

```text
started
ABC
sub 3
captured
early
waited 0
late
local-replaced
tmp-replaced
temp-added
no-temp-directory
other=as given
child=C:/zz
cmd=C:/zz
```

So a pipeline, a subshell, a command substitution and a background job that
is waited for all work there, and a program that is not the shell
(`cmd.exe`) starts from it.

**Three things the run showed about the launch, not the shell.**

- **Windows replaces three variables.** A process started in an AppContainer
  does not get the `LOCALAPPDATA`, `TEMP` and `TMP` it was given. It gets
  `<the given LOCALAPPDATA>\Packages\<profile>\AC` and that directory's
  `Temp`, which nothing makes, and `TEMP` appears even where none was set.
  The probe asserts each of these. A variable Windows has no use for arrived
  as given, and so did `PATH` and `SystemRoot` in the one full listing that
  was read by hand and not kept. A value the shell exports does reach its
  children. Step 5c's "exact environment" was therefore never exact for
  these three; no command had run to show it. The candidate's command file
  now sets the three again before the command.
- **The job is not empty the moment the shell ends.** It still counts a
  process for a short time, so the first command of all was reported as
  having left processes running. Which process that is was **not
  identified**; a console host is the likely one. A command now counts as
  having left something only if the job has not emptied after two seconds.
- **The shell does not take Git Bash's options or paths.** It refuses
  `--noprofile` (status 2), so the candidate starts it with the command file
  alone; a shell that is neither interactive nor a login shell reads no
  start-up file. It writes paths as `C:/a/b` and does not know `/c/a/b`.
  Its own applets come before programs on `PATH`: `whoami` ran the applet,
  not `whoami.exe`.

**The candidate's native tests.** With those three changes
`a_reviewers_candidate_runs_commands_in_its_own_package_and_job` and
`a_candidate_command_past_its_time_limit_is_stopped_and_repeats_are_refused`
are no longer ignored and **pass** on MiniAir with this shell: output and
status return, the environment is the candidate's own and holds no
credential of the runner, a background process is reported and ended, the
candidate reads the source and cannot write it, cannot read the reviewer's
control directory, a command past its limit is stopped and the third is
refused, and cleanup removes the candidate's two trees, the source and the
reviewer's working directory. As before, they run in a new logon
session of the developer's account and are a development check, not
acceptance evidence.

**Native Claude Code with this shell.** Observed with the same harness as
[above](#native-claude-code-command-paths-2026-11-14) (2.1.325, SHA-256
`87e0cb6ae0f4775da388cd3043f4d8097ef961dcddbf55fe90bc61ffc3f57a30`), again as the owner from an ordinary session,
**not contained**, with the Linux reviewer flags and a logging prefix.

| Question | Observed |
| --- | --- |
| Whether the harness accepts it | Yes. With `CLAUDE_CODE_GIT_BASH_PATH` naming a copy of the file called `bash.exe`, the harness started and ran its Bash tool through it (`uname -s` in the prefix said `Windows_NT`). Another file name was not tried |
| How the prefix is called | As under Git Bash: one argument, the same wrapped command, with the snapshot and the cwd file still written as `/c/Users/...` |
| The wrapped command run as it is | **Fails.** A prefix that ran its argument with `sh -c` ended with status 2 and no output. Run piece by piece, `source <a file that is not there> 2>/dev/null \|\| true` ends this shell with status 2, as POSIX allows for a special built-in, and the shell opens no `/c/...` path, to read or to write, so neither the snapshot nor the cwd file can work. `\builtin` is not found, which the form already tolerates. The snapshot file named in a later run did not exist once that run had ended; whether the harness wrote and removed it was not observed |
| The command through a prefix that does what the shim does | **Works.** A prefix that kept only the eval'd command, ran that in a fresh shell and wrote the cwd file itself returned `MARKER-42` for `echo marker-$((6*7)) \| tr a-z A-Z`, status 5 and `sub` for `(echo sub; exit 5)`, and ran a `run_in_background` call whose file appeared. A `cd ..` in one call did not carry to the next, since the prefix wrote its own directory |

What this settles: the recorded command form reaches the prefix unchanged
under this shell, and the [proposed shim](#proposed-candidate-runner), which
never runs the snapshot or the harness's own redirection, is what makes it
usable. Without such a prefix the harness's Bash tool does not work under
this shell. **Unverified:** the harness itself running inside an
AppContainer with this shell, hooks under it, whether the harness uses the
shell for anything besides the Bash tool and the prefix, and every release
other than 2.1.325.

A shell therefore **qualifies** for the candidate, and the blocker for the
candidate is gone. Nothing else changed: the capability record still refuses
every Claude launch on Windows, because no candidate runner reports ready.
Steps 5d to 5f were not done by that task; see
[phase 5 steps](#phase-5-steps) for what followed.

### Native Claude Code in a contained reviewer launch, 2026-11-17

Step 5f (task `9cf04a5c`) ran native Claude Code inside a reviewer launch
once, with the owner at the keyboard, at 19:58 UTC.
The harness was a copy of `C:\Users\marsh\.local\bin\claude.exe`, version
**2.1.326**, SHA-256
`44e85ac6d3e36b924a0d631d3f69c13a6907491115d71e97c8eb6160c82b2aed`, kept
outside the repository so that the host's self-update cannot change it. The
recorded 2.1.325 is no longer on the host. The shell was the pinned
busybox-w32 above. The test is
`native_claude_code_runs_a_bash_command_in_its_candidate` in
`crates/supervisor/tests/windows_candidate.rs`. It runs only where both
`AGENTC_TEST_CLAUDE` and `AGENTC_TEST_CLAUDE_LOGIN` are set, so it never
starts unattended, and like the other native tests it runs in a new logon
session of the owner's account.

**The launch.** The runner prepared a reviewer launch with its candidate,
both less privileged. On the owner's one-off decision, the reviewer was given
the `internetClient` capability besides `registryRead`, and a copy of the
owner's `~/.claude/.credentials.json` in `claude-config` in its working
directory, as `CLAUDE_CONFIG_DIR`. The candidate kept `registryRead` alone,
with no network capability. The reviewer's tool directory, which only its
package could read, held the harness, the shell as `sh.exe` and as
`bash.exe` (`CLAUDE_CODE_GIT_BASH_PATH`), the supervisor program as the shim,
and a prefix (`CLAUDE_CODE_SHELL_PREFIX`) that appended its argument count,
`TEMP` and argument to a log in the working directory before it ran the
runner's `candidate-shell`. The settings were the Linux reviewer's
permission rules with Claude's own sandbox off. The command line was the
Linux reviewer flags (`-p --safe-mode --setting-sources user
--permission-mode dontAsk --permission-prompts none --strict-mcp-config
--tools Read Glob Grep Bash`) with `--model sonnet`, asked to run
`echo ran > "$TEMP/harness-ran"; echo marker-$((6*7)) | tr a-z A-Z` once with
the Bash tool. The runner gave the shim, as the reviewer's temp, the `TEMP`
Windows substitutes in an AppContainer (see
[the three variables](#a-posix-shell-that-starts-in-an-appcontainer-2026-11-16)):
`<working directory>\Packages\<the reviewer's profile>\AC\Temp`. The test
made that directory first.

| Question | Observed |
| --- | --- |
| Whether the harness starts and works there | Yes. It ended by itself with status 0 after 12.9 seconds for the whole test, and printed `MARKER-42` |
| Prefix calls | Exactly one, with one argument |
| The `TEMP` the harness exported | The substituted one, `...\reviewer-work\Packages\agentc.test.610b7c00174444fbba7bdc5564599401\AC\Temp`, which is the reviewer's temp the runner gave the shim, so the cwd file was inside it |
| The argument | The recorded form, unchanged: `source /c/.../claude-config/shell-snapshots/snapshot-bash-1794945505866-k1aa7a.sh 2>/dev/null \|\| true && export TEMP='<that temp>' TMP='<that temp>' && <the three resets> && eval 'echo ran > "$TEMP/harness-ran"; echo marker-$((6*7)) \| tr a-z A-Z' < /dev/null && pwd -P >\| /c/.../AC/Temp/claude-16f7-cwd`. `form::parse` accepted it, since a refusal would have ended the call with status 126 and no output |
| Where the command ran | In the candidate: `harness-ran` appeared in the candidate's temp, `candidate-work\tmp`, which the reviewer's package cannot write, so the candidate's own `TEMP` was the one the command saw |
| Identities | The owner's account in a new logon session. The reviewer ran as the AppContainer profile `agentc.test.610b7c00174444fbba7bdc5564599401`, and its candidate as a second, separate profile. Their package SIDs were not printed |
| The credential | The copy was unchanged at the end (no refresh). It and the configuration directory were removed before cleanup, and cleanup deleted both profiles and every tree. The owner's own login still worked afterwards |

What this settles: the command form of 2.1.326 matches the recorded form,
and inside a contained reviewer launch the harness's Bash tool reaches the
candidate only through the prefix and the shim. A Windows reviewer whose
temp is the substituted one passes the shim's cwd check when the runner is
given that temp, which closes the gap noted under step 5d. So
`capability::WINDOWS_CLAUDE` now records 2.1.326 by SHA-256, and only that
build. 2.1.325 is dropped, since its form was seen only outside a launch.

**Unverified:**

- Hooks, plugins and other harness routes inside the launch. `--safe-mode`
  loaded none here, and the profile held none.
- A command that fails, a background command, and more than one call.
- The candidate's reach of the real credential. The step 5e fixture shows a
  synthetic one out of its reach; this run did not probe it.
- Network egress of either launch. The reviewer reached the provider through
  `internetClient`; the candidate's lack of network is its spec, not probed
  in this run.
- A driver that hashes the harness, gives the reviewer the substituted temp
  and makes that directory. The test did those things itself.

### The forms of a command with a `<` in it, 2026-12-28

Step 8h found that the shims refused every here-document: the pinned build
does not close the command's standard input when the command redirects it
itself. Task `666996db` recorded what 2.1.326 (SHA-256
`44e85ac6d3e36b924a0d631d3f69c13a6907491115d71e97c8eb6160c82b2aed`) passes its
prefix for 28 commands, on MiniAir as the owner, outside a launch, with a
prefix that logs its argument and a stand-in for the provider on loopback, so
without a provider call. Every argument had one of three forms:

| Form | Commands that had it |
| --- | --- |
| The form recorded above, with `eval '<command>' < /dev/null` | 10: no `<` at all, a `<` in single quotes alone, a process substitution `<(...)`, an arithmetic `<<` |
| The same without ` < /dev/null`, and nothing in its place | 14: a here-document, `<` from a file, a here-string, a `<` in double quotes, such as an address in a commit message, and `$(cat <<EOF` as quoted text |
| The second form behind a check of the shell's version: `{ case "${BASH_VERSINFO-}" in '2'\|'3') ... \exit 126;; esac; } && source ...` | 4: a here-document inside `$(...)` or backquotes, which is how the build writes most commit messages |

So the `<` in a commit message's address was the cause of the refusals that
step 8h could only infer it for. `form::parse` accepts these three and nothing
else; the check behind a closed input was never seen and is refused. The shim
drops the check: it guards against Bash 2 and 3, and the pinned shell is no
Bash. **In every form the command gets an empty standard input**, since
the shim always runs it with `< /dev/null` and starts the shell without one;
native tests put text on the shim's own input and see that the command does not
get it. The pinned busybox shell ran all 28 with the output their text asks
for; two `git commit` commands were replaced by `printf` of the same message. The 28
arguments are the test vectors in
`crates/supervisor/src/candidate/form_vectors_2_1_326.json`, with the
directories replaced. Another build may use other forms, so a new pin needs
them recorded again.

### Proposed candidate runner

**Mostly a proposal.** It was blocked by
[Git Bash in an AppContainer](#git-bash-does-not-start-in-an-appcontainer-2026-11-14)
until task `d8ae17f5` found
[a shell that starts there](#a-posix-shell-that-starts-in-an-appcontainer-2026-11-16).
Phase 5 builds it in the steps under
[phase 5 steps](#phase-5-steps). Steps 5a and 5b, the parser of the command
form, the capability record and pipe admission by package, are implemented,
and nothing calls them on Windows yet. It reuses the launch boundary:
the candidate is one more launch of the same runner, with its own package,
and each command is one start in a fresh job.

**The shim.** A reviewer launch's `CLAUDE_CODE_SHELL_PREFIX` names
`candidate-shell`, a script the runner writes into the launch's control
directory, which the launch can read and not change. It runs
`agentc-supervisor windows-candidate-shell` with the launch's pipe name, clone
and temp. The shim runs as the reviewer, with the reviewer's token, and does
four things.

1. It matches its one argument against the form recorded above for the pinned
   version: the snapshot `source ... 2>/dev/null || true`, the `TEMP`/`TMP`
   export, the shell option and alias resets, then
   `eval '<command>' < /dev/null && pwd -P >| <cwd file>`, or one of the two
   [forms without the redirection](#the-forms-of-a-command-with-a--in-it-2026-12-28).
   Anything else,
   hook commands among them, is refused with status 126 before anything runs.
   The cwd file must be in the reviewer's temp and named as the Linux
   `candidate::cwd_guard` allows.
2. It sends only the eval'd command to the pipe. The snapshot, the reviewer's
   `TEMP` and the cwd file never reach the candidate. Nothing it needs is
   lost: the snapshot is already allowed to fail, and the candidate gets its
   own environment.
3. It writes the candidate's output and status back to the harness.
4. It writes the clone's path into the cwd file. The shim owns that file, and
   the candidate cannot reach the reviewer's temp, so it cannot rewrite it.

**The pipe.** Each reviewer launch gets `agentc-candidate-<launch>`. Its
access list names the runner's account in full and the reviewer's package
with the client rights of the [runner pipe](#phase-4a-service-lifecycle-core-scm-binding-and-the-runner-service).
The reviewer and the candidate run as the same account, so the account cannot
tell them apart. Admission therefore reads the package SID from the
connection's token and requires it to be exactly the reviewer's. A process of
the account with no package, the candidate's package and another launch's
package are each refused, and the access list keeps the last two from
connecting at all. Background calls also arrive through the shim and may run
beside a foreground one, so the pipe has a small fixed number of instances,
each served by its own thread. A call beyond that number waits, and is
refused with a message saying why once its wait runs out.

**The candidate context.** When the runner prepares a reviewer launch it also
prepares a candidate launch: a second disposable AppContainer profile
(less privileged, the tool capability, `registryRead`, no network
capability), its own control and working directories and its own desktop in
the runner's station. Each command is one start in a fresh job with the
limits of a launch and the time limit of the Linux shell (`CALL_SECONDS`, and
`STUCK_CALLS` before further commands are refused). It runs the pinned
shell (first Git Bash with `--noprofile --norc`, now the pinned busybox-w32
`sh` on the command file alone), from the clone, with an exact environment:
`PATH` to the pinned tools and toolchain, and `HOME`, `TEMP`, `TMP` and
`CARGO_HOME` in the candidate's working directory, `LOCALAPPDATA` and the
system variables Windows needs. Windows replaces `LOCALAPPDATA`, `TEMP` and
`TMP` at the start, so the command file sets them again. Nothing is
inherited, so no variable of the Linux `UNSET` list can reach it. Output and error go to one log the runner
creates and the candidate only inherits. The runner returns at most a fixed
number of bytes of it and says when it cut the rest. When the command ends the
job is ended, so background processes die with the call, as on Linux, and the
shim says so when the job still held any.

**Grants.** The clone gets read access for both packages. The candidate may
write only its own working directory (build output, Cargo home, home and
temp). The reviewer's control directory, temp, state and pipe grant the
candidate's package nothing, so the AppContainer access check refuses it.
Credentials stay out of the registry, because `registryRead` reads the hive
of the account the launch runs as; a key granted only to the reviewer's
package is part of the fixture.

**The capability record.** `candidate::applies` and `candidate::unsupported`
stop testing the harness name alone. A record per host, role, harness and
version says whether candidate code can be isolated and how. Linux keeps its
answers unchanged: a Claude reviewer through Bubblewrap, a Codex reviewer
refused. On Windows a Claude reviewer is admitted only when the harness binary
is a version with recorded evidence (2.1.326, by SHA-256, from the
[contained run](#native-claude-code-in-a-contained-reviewer-launch-2026-11-17)) and the
candidate runner answers a readiness check. A Codex reviewer, any other
version and a missing or broken candidate runner are refused, each with its
reason. The reviewer's command line must hold the Linux reviewer flags and
exactly the tool allowlist `Read Glob Grep Bash`, so the PowerShell tool is
never offered.

**Recovery.** The reviewer launch's journal entry records the candidate
profile too. A launch that ended takes its candidate with it. Reclaim deletes
both profiles. A restarted runner never serves a candidate pipe for a
journaled launch.

**Still open.** Whether a language-server plugin or another harness route
runs candidate code (a role profile holds no plugins, and the launch must
check that it does not). Whether the reviewer's file tools can be pointed at
host files through a junction the candidate makes in its writable tree.
Junctions need no privilege on Windows. The same question exists on Linux
with symbolic links and is not settled there either.

#### Phase 5 steps

Each step builds, passes its tests and is committed on its own.

| Step | Content | Test |
| --- | --- | --- |
| 5a | Parser of the recorded command form and the candidate command it becomes; the capability record, with Linux unchanged | Unit tests on every platform: accepted and refused forms, quoting, cwd-file layouts, the record's answers |
| 5b | Pipe admission by package SID | Native: the reviewer's package is served; no package, another package and the candidate's package are refused |
| 5c | The candidate launch: profile, directories, desktop, grants, journal and reclaim; one start per command with the exact environment, the limits and bounded output | Native: a command runs in the candidate package and job, its output and status return, a timed-out command is stopped |
| 5d | The candidate pipe's threads and the shim subcommand | Native: a harness-shaped command through the shim, the cwd file reset, refusals before anything runs |
| 5e | Fixture checks | Native: a synthetic credential (environment, file, process, handle, registry) is out of the candidate's reach; it cannot open the reviewer's process, state or pipe, or another launch's; a missing or broken runner refuses the launch |
| 5f | A real Bash command from native Claude Code (2.1.325 planned; 2.1.326 on the owner's decision of 2026-11-17, since 2.1.325 left the host) through the prefix in the candidate context; the support matrix, evidence and phases tables | Owner-attended run on MiniAir, the Linux gate on the exact candidate, mdBook build and link checks |

Step 5a is implemented in `crates/supervisor/src/candidate/form.rs` and
`crates/supervisor/src/candidate/capability.rs`. `form::parse` accepts the
recorded argument and keeps only its command; it decodes both
quote-in-quote escapes (`'\''` and `'"'"'`), which is broader than the one
quote-free command that was observed. `form::cwd_file` maps the cwd file to
Windows form and admits only the Linux layouts inside the reviewer's temp.
`capability::decide` is the record; `candidate::applies` and
`candidate::unsupported` are now its Linux answers, and their tests are
unchanged.

Step 5b is implemented in `service::pipe_policy` and the Windows `pipe`.
`Pipe::for_package` makes a launch's candidate pipe with
`package_descriptor`'s access list (the runner's account in full, the
package with the client rights, a low label so a low-integrity
AppContainer client can write). The pipe opens the connection's token once,
while impersonating, and reads its account and package after the revert.
`Admitted::package` serves only the runner's account carrying exactly that
package. The portable tests cover the right package, another package, no
package, an unreadable package, forged SID text and another account. The
native test shows a process of the runner's own account with no package
connecting, being refused and getting no answer. An AppContainer client
being served, and another package being kept out by the access list, need a
real launch and are tested in step 5d.

Step 5c is implemented and **stopped by the blocker**.
`host_runtime::windows::candidate` prepares a reviewer launch's candidate
with it: a second profile (less privileged, refused otherwise), its
directories and desktop, its writable `home`, `tmp`, `cargo`, `target` and
`local`, and the source tree, made new with `sddl::shared_source`, which both
packages may read and neither may change. It is then detached from the
launcher (`Launcher::detach`, `Launcher::retire`) so that pipe threads can
use it. `Candidate::run` writes the command to a file in the candidate's
control directory and starts the shell on that file in a fresh job, with the
exact environment, the log as the only inherited handle, `CALL_SECONDS` and
`STUCK_CALLS` as on Linux, output cut at 1 MiB, and a note when processes were
left running. The runner prepares it from `prepare`'s `candidate` field,
journals it (`CandidateRecord`) and retires, removes and reclaims it with the
launch. Unit tests cover the environment, the output bound, the refusal, the
access list and the journal. The native tests that run commands through it,
`a_reviewers_candidate_runs_commands_in_its_own_package_and_job` and
`a_candidate_command_past_its_time_limit_is_stopped_and_repeats_are_refused`,
were written and ignored, because their shell, Git Bash, does not start.

Step 5d is implemented (task `9cf04a5c`, 2026-11-17).

- **The pipe's threads.** `host_runtime::windows::candidate_pipe` gives each
  reviewer launch the pipe `agentc-candidate-<launch>` with four instances
  (`Pipe::package_instances`), each served by its own thread. An instance
  reads one request line holding only the command, runs it with
  `Candidate::run` and writes one reply line: the status, the bounded output
  and what the reviewer is told besides it, or why nothing ran. A refused
  client is written nothing. The runner starts the threads when it prepares
  the launch and ends them when it cleans the launch up: a command still
  running is ended, the candidate runs no more, and the candidate is retired
  only once every thread has ended. No pipe is made for a journaled launch
  of an earlier runner.
- **The owner of the pipe.** The pipe's access list now names the runner's
  account as owner. In an elevated session Windows otherwise makes the
  Administrators group the owner, and the shim, which uses only a pipe its
  own account owns, refused it (seen on MiniAir).
- **The shim.** `agentc-supervisor windows-candidate-shell` is
  `host_runtime::windows::candidate_shell` over the portable
  `candidate::shim`. It takes exactly one argument, matches it with
  `form::parse`, requires the cwd file inside the reviewer's temp and
  refuses everything else with status 126 before the pipe is opened. It
  sends the command, writes the output to standard output and the notes to
  standard error, and writes the clone's path into the cwd file in the
  `/c/...` form the harness wrote the file's own name in. A pipe with every
  instance taken is tried again for 60 seconds; then the call is refused and
  says so.
- **The prefix script.** The runner writes `candidate-shell` into the
  reviewer's control directory. It runs under the pinned shell and hands its
  arguments unchanged to the shim, with the launch's pipe, the reviewer's
  temp and the clone. `CandidateSpec` gained `shim`, the supervisor program
  the reviewer's package can read, and `reviewer_temp`.

The native test
`a_harness_shaped_command_runs_through_the_shim_and_others_are_refused`
**passes** on MiniAir with the pinned shell. A reviewer launch, less
privileged, runs the pinned shell, which calls the prefix script the way
the harness does. Observed: a command in the recorded form printed its
output and error and returned status 3; the cwd file then held the clone's
path, and still did after a command that changed directory; a hook-shaped
argument, a cwd file outside the reviewer's temp and a second argument were
each refused with status 126, and the file the refused command would have
written was not there; with four commands running, a fifth call given one
second to wait was refused with the message about command slots. The shim
started from the candidate's own package and from another launch's package
ended with `Access is denied. (os error 5)` when it opened the pipe, so the
access list keeps both out, and the reviewer's package was served. Like the
other native tests it runs in a new logon session of the developer's
account and is a development check, not acceptance evidence. **Not
observed:** the real harness calling the prefix inside the launch (step
5f), and a reviewer whose temp is the one Windows substitutes (see
[the three variables](#a-posix-shell-that-starts-in-an-appcontainer-2026-11-16)):
the test passes the temp it names in the argument.

The same run showed that Windows refuses to start a process in an
AppContainer whose environment holds no `LOCALAPPDATA` (`CreateProcessW`
error 203).

Step 5e is implemented (task `9cf04a5c`, 2026-11-17).

- **The readiness check.** `Candidate::ready` is the check the capability
  record asks for. It hashes the candidate's shell and requires a shell
  with recorded evidence (`capability::WINDOWS_SHELLS`, the pinned
  busybox-w32 by SHA-256), then runs one command in the candidate and
  requires its output and status. Anything else is `Broken` with the
  reason. The runner answers it as the request `candidate_ready`: `ready`,
  `broken` with the reason, or `missing` for a launch prepared without a
  candidate. The hash is taken when the check is asked, not at every
  command; the shell's directory can be changed only by the runner's
  account.
- **A broken runner refuses the launch.** The runner refuses to start a
  launch whose candidate is broken, before the start is journaled. A launch
  prepared without a candidate is not a reviewer launch to the runner; the
  driver's capability record refuses a reviewer whose runner is missing.

The native test
`a_reviewers_credential_and_processes_are_out_of_its_candidates_reach`
**passes** on MiniAir with the pinned shell. It prepares two reviewer
launches, each with its candidate, all four less privileged. Before the
candidate's shell exists the readiness check says broken, the reviewer's
start is refused and nothing is started; a launch without a candidate
answers missing; `capability::decide` refuses a reviewer for both. Then a
synthetic credential is put in the reviewer's environment, in a file in
its control directory and one in its working directory, in a file only the
runner's account can open, whose handle the reviewer inherits, and in a
registry key of the account's hive that only the account and the
reviewer's package may read. One probe program then runs twice, in the
reviewer and in its candidate, and tries the same list:

| Target | From the reviewer | From its candidate |
| --- | --- | --- |
| The credential file in the reviewer's control directory | read | error 5 |
| The credential file in the reviewer's working directory | read | error 5 |
| The registry key granted to the reviewer's package | read | error 5 |
| The reviewer's candidate pipe | opened | error 5 |
| The reviewer's root process, to query, to read its memory, to take a handle out | opened, each | error 5, each |
| The file only the runner's account can open, by path | error 5 | error 5 |
| A handle to that file among the process's own handles | present | absent |
| The other launch's two credential files, its pipe and its root process | error 5, each | error 5, each |
| The runner's process | error 5 | error 5 |

Error 5 is access denied. The candidate's own handles were its command
file, its log and its starting directory, and its environment did not hold
the credential. The reviewer's column is the control: the same program
reaches what is the reviewer's own, so the candidate's refusals are not a
probe that cannot work. As with the other native tests this runs in a new
logon session of the developer's account, which is elevated here, and is a
development check, not acceptance evidence. **Not checked:** a credential
in the reviewer's memory other than through opening its process, window
messages between the two desktops, and the junction question left open
under [the proposed runner](#proposed-candidate-runner).

The probe first guessed handle values, and a process in an AppContainer
that does so ends with an invalid-handle exception (`0xC0000008`); it now
reads its own handle table.

**Toward step 5f (2026-11-17).** The host updated its native Claude Code to
2.1.326 (SHA-256
`44e85ac6d3e36b924a0d631d3f69c13a6907491115d71e97c8eb6160c82b2aed`) on
2026-11-16, and the recorded build 2.1.325 is no longer on it. Build
2.1.326 starts in a full and in a less-privileged AppContainer, from a
copy only the launch's package may read, and prints its version with
status 0 (`native_claude_code_reports_its_version_inside_a_launch`, which
runs only where `AGENTC_TEST_CLAUDE` names the file). It was asked for
nothing else: no session, no network, no credential.

Step 5f is done (task `9cf04a5c`, 2026-11-17). In the owner-attended
[contained run](#native-claude-code-in-a-contained-reviewer-launch-2026-11-17),
2.1.326 sent its one Bash command in the recorded form through the prefix
script and the shim, and the command ran in the candidate. The harness
exported the `TEMP` Windows substitutes. Because the runner was given that
temp as `reviewer_temp`, the shim's cwd check passed, which closes the gap
noted under step 5d. `capability::WINDOWS_CLAUDE` now holds 2.1.326 by
SHA-256 and nothing else. The unit tests admit it and refuse 2.1.325, a
wrong hash, the PowerShell tool and a missing or broken runner.

**Still open after phase 5:**

- **The process a job still counts after the shell ends.** It was never
  identified (a console host is the likely one). The candidate waits up to
  two seconds before it reports processes left running.
- **The harness's hash and temp in the product.** The readiness check
  hashes the candidate's shell (step 5e). Nothing in the product hashes the
  harness executable, gives the reviewer the substituted temp or makes that
  directory: the test does all three. No Windows driver calls
  `capability::decide` yet, so no product launch is admitted by it.
- **Provider network and credentials for a reviewer launch.** Both were given
  for this one run only. Brokered egress and protected provider state are
  phase 6 and later.
- **The junction question**, the other harness routes, and the cases listed
  as unverified under the run.

On the owner's decision of 2026-11-15, phase 5 **closed at step 5c**. Task `d8ae17f5` then found
[a shell that starts inside an AppContainer](#a-posix-shell-that-starts-in-an-appcontainer-2026-11-16)
and that native Claude Code accepts behind a shim-like prefix. With it, and
with three corrections to the candidate launch that its first real commands
showed (the shell's start, three variables Windows replaces, and when a job
counts as not empty), the two tests **pass** on MiniAir and are no longer
ignored. `CandidateSpec`'s `bash` field is now `shell`. The owner chose on
2026-11-17 to do the remaining steps before phase 6, as task `9cf04a5c`.
Steps 5d, 5e and 5f are done as described above.

## Launch boundary

A launch is one disposable process tree. The proposed boundary has five layers.
The prototype exercised the last four under the owner's own account, which is
why the first is still a requirement and not a result.

1. **Role identity (proposed, required).** The launch runs as a dedicated role
   account whose registry hive and profile hold nothing worth protecting. This
   is the only layer that keeps a launch out of the owner's registry.
2. **Package identity (demonstrated).** Each launch gets a unique disposable
   AppContainer profile, including concurrent launches of one role. The token is
   *less privileged* (LPAC): the launcher sets
   `PROC_THREAD_ATTRIBUTE_ALL_APPLICATION_PACKAGES_POLICY`, so the token loses
   everything Windows grants to "all application packages". It carries no
   network capability. It carries `registryRead`, which any Winsock user needs:
   the Winsock catalog keys grant access only to all application packages and
   to that capability, and `cargo` aborts at start without it. It also carries
   one custom capability that the tool directory's access list names, so tools
   need no access entry per launch.
3. **Job Object (demonstrated).** The process is assigned to an unnamed job
   atomically through the process attribute job list. The job kills every member
   when its last handle closes, forbids breakaway, bounds the active process
   count and memory, applies every user-interface restriction and suppresses
   error dialogs. A job controls lifetime and resources; it is not the access
   boundary.
4. **Private desktop in a window station the launcher makes (demonstrated).**
   Each launch gets its own desktop, with an access list naming only the
   service owner and that package. The launcher makes the logon session's
   window station and lists only the service owner and the packages of its live
   launches. A launcher that finds the station already made by another program
   does not control who may open it and must refuse. A service's logon session
   always has its station already, so **the runner cannot launch as a
   service** with this rule ([4c run](#phase-4c-machine-run-2026-11-11)). Task
   `7f6f242d` added a [take-over of that station](#the-station-of-a-runner-that-is-a-service),
   which the [second 4c run](#phase-4c-second-machine-run-2026-11-12) showed
   Windows does not allow a real service as first written. Task `8981c84a`
   read what that station grants and opens it with those rights only; with
   that, the runner [made a launch as a service](#station-observation-and-step-6-2026-11-12).
   **A station per launch is
   not established**: it needs a logon session per launch or a named station
   made by an administrator, and neither has been tried.
5. **Explicit inheritance (demonstrated).** The environment block is an exact
   allowlist. On the evaluated build `CreateProcessW` fails with error 203 when
   that block lacks `LOCALAPPDATA`, so the allowlist includes it; the value is a
   path, not a grant. A process attribute handle list names the only inherited
   handles.

The process starts suspended. Before the first instruction runs, the launcher
reads back from the OS the job membership, the AppContainer flag, the package
SID and the less-privileged opt-out. Any mismatch ends the job. There is no
uncontained retry and no partial launch. The evaluated build rejects the
dedicated "is less privileged" token query, so the opt-out is read from the
token's security attributes, where Windows records it as `WIN://NOALLAPPPKG`.

A launch may read its control directory and the tool directory and may modify
only its own working directory, which carries a low integrity label. Host logs
live outside every worker-writable tree; a launch receives only an inherited
handle.

Host code that reads a worker-written file opens it once with its final reparse
point unresolved and checks that handle: not a reparse point, exactly one hard
link, and a real path inside the launch root. A link in a parent directory is
caught because the handle's real path leaves the root. Creation and deletion
inside worker-writable trees need handle-relative operations; that is proposed
and untested.

### The station of a runner that is a service

Task `7f6f242d-716b-47a9-9a66-3be547b7e64f`. Layer 4 above makes the logon
session's unnamed window station and refuses one that exists. The phase 4c
machine run (task `62d9942f`) showed what that means under the Service
Control Manager: a service's logon session already has its station,
`Service-0x0-<logon session>$`, when the service's first instruction runs, so
creation fails with `ERROR_ALREADY_EXISTS` and every launch was refused with
`station_not_ours`. This section records how the runner gets a station whose
access list it controls, and what was considered.

| Mechanism | What it would establish | What it needs | Verdict |
| --- | --- | --- | --- |
| **Take over the session's station after verifying it** | The same as a station the launcher made, from the moment its access list is rewritten: only the runner's account and the packages of its live launches may open it. Nothing about what was in it before | Nothing at installation and no privilege: the checks and the rewrite are the runner's own | **Chosen and implemented.** Demonstrated in a service-like logon session and, since task `8981c84a`, [under the Service Control Manager](#station-observation-and-step-6-2026-11-12) for one launch |
| A named station made by an administrator at installation | A station no other program was ever attached to | A window station exists only while a handle to it is open, so installation cannot leave one behind. A privileged process would have to make it at every boot, keep it open and grant the runner the right to rewrite its access list: a new elevated component | Not chosen, not tried |
| A logon session per launch | A station per launch, so separate clipboards and atom tables: the only mechanism here that would | The runner would create logon sessions, which needs credentials for the account or the privilege to act as part of the operating system. Either changes what the role runner holds | Not chosen, not tried. It stays the route to a station per launch |
| Keep refusing | Nothing new | The runner could not be a service; it would have to be started in a logon session without a station, which is not a boot-time service | Rejected: it gives up phase 4 |

**The chosen mechanism** (`host_runtime::windows::adoption`). When the
station already exists, the launcher opens it with the rights the take-over
needs and no others: to read its name and its security, to rewrite its
access list, and to set its label (`WINSTA_READATTRIBUTES`, `READ_CONTROL`,
`WRITE_DAC`, `WRITE_OWNER`). It uses the station only if Windows grants that
open and confirms all of the following. Otherwise it refuses with
`station_not_ours`, as before. The refusal's text names the fact that was
missing and then [what Windows shows](#what-a-refusal-says) about the
station. A refused station is not changed.

1. Its name is the one Windows gives the unnamed station of this process's
   own logon session, read from the process token.
2. It is the station this process runs in. Windows attaches a service's
   process to its session's station at start; on an interactive desktop a
   process runs in `WinSta0`, so the session station some other program made
   there is refused by this fact alone.
3. Its owner is the runner's account, the system or administrators. An
   owner can always rewrite an access list.
4. No other process is in the logon session. A process there could hold a
   handle that the rewrite below does not take away. Processes are listed
   and each one's token is read; a process Windows will not let the runner
   open is taken to belong to another account.

The launcher then replaces the station's access list with its own, the
runner's account alone, and sets the low integrity label a launch needs to
use the station. It reads the list back and refuses unless Windows reports
exactly that list. It then opens the station again with every right, which
the new list grants its account, and refuses if Windows does not allow
that; the first handle is closed. From then on the station is handled like
one the launcher made: a launch's package is added for the launch's life and
removed at cleanup. A refusal after the rewrite leaves the station with the
launcher's own list, the runner's account alone, which admits nobody new.

**What the Service Control Manager's station is** (task `8981c84a`,
[observed on MiniAir](#station-observation-and-step-6-2026-11-12)). The
first version of the take-over opened the station with every right
(`GENERIC_ALL`, `0x000f037f` for a window station) and a real service was
refused with error 5. The station of `NT SERVICE\agentc-runner`'s logon
session reads:

```text
O:<runner>G:<runner>D:(A;;DCLCSWWPDTSDRCWDWO;;;<runner>)(A;OINPIO;CCDCLCSWDTLOSDRCWDWO;;;<runner>)(A;;CR;;;BA)(A;OINPIO;CCDTLO;;;BA)S:NO_ACCESS_CONTROL
```

| Fact | Observed |
| --- | --- |
| Owner and group | The runner's own service account, `S-1-5-80-2505214551-…` |
| Access list | The runner's account: `0x000f006e`. Administrators: `WINSTA_ENUMERATE` only. Two inherit-only entries for desktops made in it. Nobody else; the logon SID is not listed |
| Label | None |
| Granted to the runner, each right asked for by itself | `0x000f006e`: `DELETE`, `READ_CONTROL`, `WRITE_DAC`, `WRITE_OWNER`, `WINSTA_READATTRIBUTES`, `WINSTA_ACCESSCLIPBOARD`, `WINSTA_CREATEDESKTOP`, `WINSTA_ACCESSGLOBALATOMS`, `WINSTA_EXITWINDOWS` |
| Refused to the runner | `WINSTA_ENUMDESKTOPS`, `WINSTA_WRITEATTRIBUTES`, `WINSTA_ENUMERATE`, `WINSTA_READSCREEN` |
| The runner's process | Runs in that station and is alone in its logon session |

So the runner owns its station and may rewrite its access list and label;
only an open that also asks for the four refused rights fails. The take-over
therefore needs no other account, privilege or object: it asks for what it
uses. All four facts above hold for a real service.

**What this does not establish**, beyond what layer 4 already leaves open:

- Anything about the station's contents from before the rewrite. A process
  that was in the session and has exited may have left atoms or clipboard
  data. Under the Service Control Manager the session belongs to the
  service's virtual account, so that would be an earlier process of the
  runner itself.
- The desktop Windows made in the station (`Default`). Its access list is
  Windows' own and is not rewritten. A launch's package is not on it, and
  no launch has tried to open it.
- A process of the runner's own account that refuses the runner access to
  itself would not be counted in fact 4. Such a process already has
  everything the runner's account has.
- A station per launch. Launches of one runner still share one station.

**Demonstrated or not.**

| Claim | State |
| --- | --- |
| A station made before the launcher ran, in a logon session where the runner's process is alone and attached to it, is taken over; Windows then reports that the station and the launch's desktop admit only the runner's account and that launch's package; a launch runs in it and its exit code comes back; cleanup takes the package off again | **Demonstrated** on MiniAir by the `windows_station` test, in a new logon session of the test's account (network-only credentials). On 2026-11-11 the test's process made the station with Windows' default access list. Since 2026-11-12 it makes it with the security observed above, the test's account in the service account's place, so an open with every right is refused there with error 5 as it was for the real service; the test fails with the first version of the take-over |
| A station the process does not run in, and a session with a second process, are refused; the station's access list is unchanged and no launch directory or journal entry is left | **Demonstrated** by the same test |
| On an interactive desktop the launcher still refuses | **Demonstrated** by `windows_runner`, `windows_host` and `windows_service` in the owner's desktop session |
| Under the Service Control Manager: who owns the service's station and what it grants, that the service's process is alone in its logon session, and that the rewrite, the label and the open with every right afterwards succeed on a station Windows made | **Demonstrated once** on MiniAir on 2026-11-12 ([record](#station-observation-and-step-6-2026-11-12)): the runner, as a service, took its station over and made one launch, whose exit was seen. The [second 4c run](#phase-4c-second-machine-run-2026-11-12) had failed here, with the first version of the take-over. What Windows reports about the station after the rewrite was checked by the launcher's own read-back, not recorded separately |
| Launches after the first, a restart of the runner into a station it already rewrote, and every lifecycle round | In the [third 4c run](#phase-4c-third-machine-run-2026-11-13), 2026-11-13: further launches by the same runner process in its station **demonstrated**, and a launch by a runner that was stopped and started again through the Service Control Manager **demonstrated** once; whether that runner's station was the one it had rewritten was not recorded. The lifecycle rounds are recorded there |

The mechanism needs no installation step and no privilege, so the runbook's
installation steps are unchanged; its step 6 says what to expect now.

#### What a refusal says

Task `8981c84a` (`host_runtime::windows::inspection`). The second 4c run
recorded only an error code. Every refusal to take a station over now ends
with what Windows shows, read without changing anything: the station is
opened by name, which never makes one, with one right at a time.

- the account of the runner's process and the station it runs in;
- the name of the logon session's station and its owner, group, access list
  and label as SDDL, the form `sc.exe sdshow` prints;
- which of the rights `0x000f037f` Windows grants the process on it, each
  asked for by itself, and the names of those it refuses;
- the other processes in the logon session.

```text
the logon session's window station was made by another program (<the fact that was missing>; Windows shows: this process is <account> in <station>; <station> has security "<SDDL>"; of the rights 0x000f037f it grants this process 0x000f006e (not WINSTA_ENUMDESKTOPS, …); other processes in the logon session: []); the launcher starts nothing in a station it does not control
```

It stays a refusal with `station_not_ours`, and a refused prepare still
leaves nothing: the service-like test checks the text, the unchanged access
list and the empty launch root together.

**A refused or failed prepare leaves nothing.** The 4c run also showed that
the runner made a launch's two directories before the station step and left
them when that step was refused. The launcher now removes every directory a
prepare made when a later step of that prepare fails or is refused, and the
runner removes them too when the journal entry cannot be written, so nothing
exists that the journal does not name. Only directories that prepare itself
created are removed, each as the empty directory it still is. The host
runtime's `cleanup` now says whether it found anything to remove, and the
stand-in's ledger records it: `"removed": "launch"`, or `"removed":
"nothing"` when nothing of the launch existed at the runner. A prepare that
fails is recorded as `prepare_result` with its reason.

## Service identities and filesystem

Use separate least-privilege virtual service accounts for `AgentcSupervisor`,
`AgentcImplementer`, `AgentcReviewer`, `AgentcEgress` and `AgentcPublication`.
What phases 4 to 7 built is `NT SERVICE\agentc-supervisor`, one runner
`agentc-runner` for both roles, `agentc-egress` and `agentc-publication`.
Step 8b replaced `agentc-runner` with two runner services,
`agentc-runner-implementer` and `agentc-runner-reviewer`, and the installed
role round of 2026-11-29 showed each role's launches running as its own
runner account, with that account a boundary between the roles; see
[step 8b](#step-8b-a-runner-account-per-role-decided-2026-11-28).
None is an administrator or LocalSystem worker. Deny interactive logon; grant
only the service and object rights each component actually needs. Inventory token
privileges and groups during installation and acceptance; never assume the
account name proves its privilege level. A privileged installer/policy helper
may install SCM/WFP policy, but cannot run caller-supplied programs.

A credentialed harness and the candidate commands it runs must not share an
account: with `registryRead`, a launch can read the registry hive of the account
it runs as. Keep provider state out of any hive a launch can reach, and keep
user-level environment variables out of every role account.

Keep administrator-owned binaries/configuration under a dedicated Program Files
directory and protected state under a dedicated ProgramData directory. Each
role has its own protected credential/state subtree. The supervisor owns durable
launch manifests and coordinator mutation journals; workers cannot edit them.
The publication service alone reads the signing key. Egress has no publication
key. Credentialed provider harness state is outside candidate-readable grants.

Validate paths by opened handles and file identity, not lexical prefixes.
Reject reparse points in protected ancestry, unexpected volume transitions,
device/UNC paths, alternate data streams and writable hard-linked tool/seed
files. Hold protected parent handles while creating/granting launch files;
validate final identities again before execution and cleanup. NT aliases,
case folding, short names, junction swaps and concurrent rename attacks require
tests. Host brokers must not follow worker-controlled links with service rights.

### Phase 7 steps

Phase 7 turns what the owner did by hand in the runs of tasks `ec6d901c`,
`daa42f71` and `f71179f5` (with `sc.exe`, `icacls` and a script around
`ChangeServiceConfig2W`) into an installer. Two owner decisions of
2026-11-23 shape it:

- **Phase 7 is the installer followed by a gap report.** The real
  coordinator loop on Windows, a provider harness driver, a WFP policy,
  resource caps and quiet hours are a separately planned phase 8. Phase 7
  therefore ends with a host that is installed and described, not with a
  host that is admitted.
- **The installer is a Rust subcommand of `agentc-supervisor`**, not a
  script: `agentc-supervisor windows-host`. It calls the Service Control
  Manager and the file system directly, so no command line is built for
  another program to parse and nothing a caller supplies is ever run.

| Step | Content | Task | State |
| --- | --- | --- | --- |
| 7a | The installer core: a desired-state model, `windows-host install` and `windows-host status` | `ddeb5d76` | Implemented; see below. Its services were first started by step 7b's gated test; step 7c inventoried the four installed services' tokens running |
| 7b | `windows-host update`, `rollback` and `uninstall`, each stage journaled before it is acted on | `2064cf54` | Implemented; see [step 7b](#step-7b-update-rollback-and-uninstall-2026-11-24). Driven natively with a runner in the test process, and once against four registered throwaway services that Windows started, with the owner's consent |
| 7c | Owner-attended installer acceptance on MiniAir, using only the `windows-host` subcommands, with the stand-in as the workload and the phase 4c lifecycle rounds | `012ff9f2` | Run on 2026-11-24; see [step 7c](#step-7c-owner-attended-installer-acceptance-on-miniair-2026-11-24). Install, drift repair, the stand-in launch through both brokers with a candidate push, every lifecycle round asked for (logoff and reboot on their second attempts), the three updates and the uninstall **passed**; the machine was left as the run found it |
| 7d | The host acceptance gap report against the [parity map](#linux-p2-parity-and-acceptance-map) and the phase 8 plan | `748f6c3a` | Written; see [step 7d](#step-7d-host-acceptance-gap-report-2026-11-25). No parity row and no parent criterion is demonstrated in full on the installed host; [phase 8](#phase-8-steps) has a planned task for each gap |

The operator's view of the installer is the
[Windows host installation](windows-installation.md) chapter. This section
records the design and what is and is not shown.

#### Step 7a: the installer core (2026-11-23)

Step 7a is implemented in the platform-neutral `windows_installer` module
and the Windows `host_runtime::windows::installer` module.

**A model, an observation and their difference.** `windows_installer::model`
builds the desired state of a host from a layout (the program directory,
the state root and the service name prefix, which default to
`C:\Program Files\agentc`, `C:\ProgramData\agentc` and `agentc`) and the
owner's inputs (the remote, the push App's ids, whether its key is
installed, the start type and the stand-in's command). `observed` holds what
a host reports. `plan` compares the two and returns either the reasons the
host must be left alone or a list of changes, one kind per kind of drift:
a changed command line, start type, dependency, account, recovery setting,
preshutdown limit or privilege list each gets its own change, a missing
directory is made, a directory or key whose access list differs gets its
list set again, and a configuration whose managed entries differ is
rewritten. None of this calls Windows, so it is compiled and unit-tested on
Linux as well, against a host kept in memory.

**What an installed host has.**

| Part | Desired state |
| --- | --- |
| Binary | `agentc-supervisor.exe` in the program directory, with the SHA-256 of the binary that ran `install` |
| Services | `agentc-egress`, `agentc-publication`, `agentc-runner`, `agentc-supervisor`: own process, each under its own virtual account `NT SERVICE\<name>`, registered stopped; start on demand unless the owner asks for automatic start; the supervisor depends on the runner |
| Command line | The installed binary with `--config` naming the installed configuration, `windows-service` and the role. Nothing else is ever registered |
| Recovery | Two restarts 60 s apart, then none; the failure count resets after one day; no failure program and no restart message |
| Preshutdown limit | 120 000 ms, set by the installer because a service's own account may not set it |
| Required privileges | `SeChangeNotifyPrivilege` and `SeImpersonatePrivilege` and no others |
| Program directory | Protected: the system and administrators in full, `BUILTIN\Users` read and execute |
| State root, `installer\` | Protected: the system and administrators only |
| `runner\`, `runner\stand-in-launches\` | The same, and the runner's SID may modify |
| `supervisor\`, `stand-in\`, `stand-in\queue\` | The same, and the supervisor's SID may modify |
| `egress\`, `publication\` | The same, and the broker's own SID in full, which it needs to set its directory's list again at each start |
| `publication-key\` and `push-app.pem` | Only with a push App: the publication SID may read, the system and administrators have full control, nobody else has anything |
| `supervisor.toml` | Each service is given the others' service SIDs, the broker control pipes and the remote; see below |
| `installer\manifest.json` | The owner's inputs, so `status` and a later `install` need no arguments |

A service SID is `S-1-5-80-` followed by the SHA-1 of the upper-cased
service name; the model computes it, and a unit test pins the four SIDs
`sc.exe showsid` printed on MiniAir on 2026-11-22. Every directory and the
key are created owned by the Administrators group, whichever administrator
installs.

**Access lists are compared entry by entry.** A list is its protected flag
and the set of its entries (type, SID, mask, inheritance flags and whether
the entry was inherited), read with `GetNamedSecurityInfoW` and `GetAce`.
SDDL text is only written, never compared, because Windows spells one list
in several ways and keeps entries in an order of its own. Only the modeled
directories and the key file are inspected: what a service makes below its
own directory (`service.log`, the journal, `publication\work`) is not drift.
The two broker directories are given exactly the list each broker sets on
its own directory at start, so a started broker leaves nothing for `install`
to repair.

**Refusals come before any change.** `install` and `status` refuse a
session that is not elevated before reading anything else. A modeled
directory that is a link or any other reparse point, a file where a
directory belongs, and a directory owned by anyone but the system,
administrators or the service it belongs to are refused, and nothing below
such a directory is looked at, the manifest included. A key file that is
missing, empty, larger than 64 KiB, not a plain file or a link is refused,
as is a wanted key with no key file to copy it from. A configuration the
services could not load is refused rather than overwritten. A binary that
differs from the installed one is not put under running services: that is
an update, step 7b's.

**One change at a time, each on a fresh observation.** `install` observes,
plans, applies the first change and starts again, until the plan is empty.
A refusal that appears part-way therefore stops it, and a change is never
applied to a host that was only checked earlier. A change that was applied
and is still needed ends the run with an error instead of looping. Each
change is written to `installer\journal.jsonl` before it is applied and
again after, flushed; the first lines wait in memory until the installer
has made that directory. A run that fails part-way leaves the changes it
applied recorded, and the next run plans from the host as it then is and
makes the rest.

**The configuration.** The installer manages a fixed set of entries: each
service's name, state directory and pipe names, the SIDs each service
trusts, the remote, the push App's ids and key path, the egress broker's
`must_not_open` list and the stand-in table. It writes one only when its
value is not the in-code default, so a default installation's file holds
the service SIDs, the two control pipes the runner admits launches through,
the remote and the App's ids. Every other entry is the owner's and is kept
across a rewrite; comments are not. Unit tests load the generated text
through the same structures the services use and run each service's own
validation on it.

**The key.** The model holds the key file's path and never its bytes. The
key is copied (never moved) to a new file created with its final access
list and owner from its first byte, then renamed into place; an error names
a path and what Windows said. A later run needs no key file: it checks the
installed key's access list. A different key file given later replaces the
installed key whole.

**Token inventory.** `install` and `status` report each service's token
against the required-privileges list: `not_registered`, `stopped`,
`inventoried` (with the privileges held, those it may not hold and those it
lacks) or `not_inventoried` with the reason. A stopped service has no token
and is reported as stopped, never as a pass. `status` exits non-zero for a
running service whose token holds a privilege outside the list.

**Tests.** The neutral suite (`windows_installer::tests`) covers the full
plan of a clean host, the empty plan of an installed one, each kind of
drift with exactly its repair, every refusal with the host compared before
and after, a failure at the fourteenth change followed by a run that makes
the rest, the manifest, and the generated configuration. Native tests on
MiniAir, which register nothing, cover reading and setting real access
lists (a list written and read back, a widened list detected and restored,
a junction), the key copy with its list and a refused link, reading a
service Windows itself registers, a service that does not exist, this
process's elevation, and the token of a service running under another
account. `tests/windows_installer.rs` runs the built binary: `status`
refuses a junction and a directory it does not trust. One test in that file
runs `install` for real, with a random service prefix and a temporary tree
beside any real host, checks the registrations against `sc.exe qc`,
`qfailure` and `qprivs`, the preshutdown limit and `icacls`, installs
again, drifts a start type, an access list and a configuration entry, and
scans everything printed and written for a synthetic key. It registers four
services, so it is ignored and also refuses to run unless
`AGENTC_INSTALLER_REGISTERS_SERVICES=1` is set: a machine's owner asks for
it.

**The native install run on MiniAir, 2026-11-23.** With the owner's consent
that test was run from an elevated development session, with the debug
binary of the task's branch. Its first run stopped at the first
registration: `CreateServiceW` refused the virtual account with error 1057
because an empty password was passed where Windows wants none. The fifteen
directory, file and key changes before it had been applied and journaled,
nothing was registered, and the test removed its tree. With no password
passed, the second run passed. The test was then extended with the service
drift and the junction rows below and passed twice more, the last time on
the committed source:

| Observation | Result |
| --- | --- |
| `install` on a tree that does not exist, with a synthetic key file | Exit 0; 31 changes applied: 11 directories, the binary, the manifest, the configuration, the key and 4 changes for each of the 4 services |
| Each service, from `sc.exe qc`, `query`, `qfailure` and `qprivs` | Own process, demand start, `NT SERVICE\<name>`, the installed binary with `--config` and its role, stopped; the supervisor depends on the runner and no other service on anything; reset period 86 400 s and two restarts after 60 000 ms; exactly the two required privileges |
| Each service's preshutdown limit, read back through `QueryServiceConfig2W` | 120 s |
| The key, from `icacls` | The publication account read, the system and administrators full control, three entries and no more; the key file given was left in place |
| The state root, `runner\` and `egress\`, from `icacls` | Two entries; the runner's SID modify; the egress SID full control |
| Every service's token in the report | `stopped`: none was ever started |
| `install` again, with no arguments | Exit 0, nothing applied; `status` exits 0 |
| The runner set to automatic start with `sc.exe config`, Everyone granted on `egress\` with `icacls`, the remote edited in the configuration | `status` exits 1 and names `set_access_list`, `write_config` (entry `windows_publication.remote`) and `set_start_type`, and changes none of them; `install` applies exactly those three; `status` exits 0 |
| With `sc.exe`: the egress service's command line replaced and `SeDebugPrivilege` put on its privilege list in place of `SeImpersonatePrivilege`; the publication service's account set to LocalSystem; the runner's recovery set to one restart with a failure program; the supervisor's dependency removed | `status` exits 1 and names `set_bin_path`, `set_privileges`, `set_account`, `set_recovery` and `set_dependencies`; `install` applies exactly those five; `sc.exe` then prints the designed registration again, with no failure program; `status` exits 0 |
| `install` with a key file that does not exist; `install` onto a state directory given to another account | Each refused with exit 1; no service registered, no program directory made, the state directory left empty |
| `install` with the program directory a junction, and with the state directory a junction | Each refused with exit 1 as a link; no service registered, the other directory not made, nothing made in the junction's target |
| Everything the binary printed, refusals included, the journal, the manifest and the configuration | None holds the synthetic key's body; the installed key does |
| After the test | No `agentc` service is registered; the temporary tree is gone |

The services carried a random prefix (`agentc-t` and ten hex digits) and
lived under a temporary directory, so this is the installer on the real
Service Control Manager and file system of MiniAir but not an installation
of the product's four names in `C:\Program Files\agentc` and
`C:\ProgramData\agentc`. Step 7c installed those; see
[step 7c](#step-7c-owner-attended-installer-acceptance-on-miniair-2026-11-24).

**What 7a leaves unverified:**

- At step 7a no service the installer registered had been started (step 7b's
  gated test later started four throwaway ones without reading their
  tokens). The effect of the
  required-privileges list on a service's token was therefore not observed
  here: Windows applies it when it starts the service. Step 7c observed it:
  each of the four running services' tokens held exactly
  `SeChangeNotifyPrivilege` and `SeImpersonatePrivilege`.
- `SeImpersonatePrivilege` stays in the list because every service
  identifies its pipe client by impersonating it. Whether impersonation at
  identification level, which needs no privilege, would be enough was not
  tested.
- The refusal of a session that is not elevated is shown with the host in
  memory. The development session on MiniAir is elevated, so the native
  tests there take the elevated branch.
- Paths are checked by name, not by an opened handle. Once the two roots
  are secured only the system and administrators can change the tree, and
  each change is decided on a fresh observation, but a change of a path
  between that observation and its use is not excluded.
- The preshutdown limit is a fixed 120 000 ms for all four services. An
  owner who raises the runner's `preshutdown_timeout_seconds` gets the
  runner's own warning at start, not a longer limit.
- The service SID type and each service's own security descriptor are left
  as Windows makes them.
- The program directory's protected access list is new: the kits left that
  directory inheriting from `Program Files`. At step 7a no service had
  started from it and no launch had run against it. Step 7c observed both:
  the four services ran from it, and a stand-in launch was refused (error
  5) listing it and reading `supervisor.toml`.
- The directories the acceptance kits staged for their probes (`probe`,
  `probe-drop`, `runner\probe-launches`) are not part of the model.
- Update, rollback and uninstall are [step 7b](#step-7b-update-rollback-and-uninstall-2026-11-24).

#### Step 7b: update, rollback and uninstall (2026-11-24)

Step 7b adds `windows-host update`, `rollback` and `uninstall`. The
decisions are in the neutral `windows_installer::update`, `uninstall`,
`release` and `control` modules; the Windows backend gains the calls that
start, stop and delete a service (`StartServiceW`, `ControlService`,
`DeleteService`) and that read and delete a service account's profile
(the profile list, `HKEY_USERS` and `DeleteProfileW`). The operator's view is
the [installation chapter](windows-installation.md#update).

**Releases.** A release is a binary named by its SHA-256 and its source
commit. The installed binary keeps its one path, so the services' command
lines never change. Each release a host keeps has its binary and the
configuration it ran with in `releases\<sha256>\` below the program
directory; `installer\releases.json` names the current release, the
previous one and every release that was rolled back. `install` now records
the current release, and refuses a different binary over an installed one
whether or not the services run: replacing a release is an update, which
keeps the one it replaces.

**An update is run by the new release.** The owner states the SHA-256 and the
commit; the update is refused unless the running binary has that digest and
was built from that commit from a clean tree, and it copies itself into its
release directory. Nothing a caller supplies is run to learn what it is, and
a binary inside the program directory is refused, since it would replace or
remove itself.

**One record, one stage at a time.** Before anything changes, the update
writes `installer\update.json` and flushes it; after every stage it
rewrites it, naming the stage that is done. The stages are: stage the new
binary, keep the installed binary and configuration, stop the services
(supervisor, runner, then the brokers; Windows refuses to stop the runner
under the supervisor that depends on it), switch the binary and the
configuration, record each log's length, start all four (brokers first),
check them, and stop again those that were not running before. A service
is healthy when Windows reports it running within 60 s, its log gained its
start line after the length recorded before the start, and it still runs
5 s later; the supervisor's and the brokers' lines carry no time, so an
old line in the log never counts. The checks passing is the commit point.
A failure before it turns the record to undoing itself: stop all, put the
kept binary and configuration back, start those that ran before and check
them. A release undone after it was put in place is recorded as rolled
back, and an update to it is refused until the owner gives `--retry`. A
runner that stops with its own code for launches whose end Windows did not
confirm counts as a failed stop, so nothing is switched under a launch that
may still run.

**Interruptions.** Each stage checks what is already in place, so it may be
done again. The next `update` or `rollback`, whatever it was asked, first
finishes a record past the commit point and undoes any other; an
interrupted update that had already put its release in place is recorded as
rolled back like a failed one. An undo that was itself interrupted starts
again from its first stage. A power loss stops every service, so finishing
a record returns each service to how it was before the update (started
again if it ran, stopped if it did not), and an undo starts again what ran
before. A service the undo finds still running writes no new start line
and is checked by its state. `install` and `status` refuse while a record
is open. The neutral tests kill an update in both windows of every stage
(the record of a stage written and its work not done, and its work done and
the next record not written), and an undo in both windows of every stage,
each with and without a power loss after the kill, and check that the next
run leaves the old or the new release fully in place, with the services
that ran before running, never a mixture. `install`'s own writes are now
flushed before they are renamed into place.

**A file another program reads** (task `6bba4e5d`, 2026-12-28). Windows refuses
to rename a file over one that another program holds open without sharing its
deletion, with "Access is denied" (5) or a sharing violation (32). Step 8h met
that in 5 of 24 updates: a monitor reads the program files of running
processes about once a second. Every file the installer puts in place, the
binary, the configuration, its records and the secrets, in an install, an
update, its undo and a rollback, is therefore renamed again every 50 ms while
one of these two errors comes back, for at most 10 s. Any other error ends it at
once. After 10 s it fails as before, with the path in the error, and an update
undoes itself. The same error also means a file this session may never
replace, so such a failure now takes 10 s to appear. Native tests hold the
target from another process for a second, past the limit, and not at all.

**Rollback** is the same record with the kept previous release as its
target and that release's own configuration, not a merge. It records the
release it left as rolled back and keeps no previous release, so a second
rollback is refused.

**Uninstall** stops each registered service, deletes the four, removes both
trees and deletes the four service accounts' profiles. Each step looks at
the host as it is, so it is safe to run again. A root that is a link, has
another owner or holds anything the installer did not make is refused
before anything changes. The removal never descends a link or junction
(the runner's account could plant one in its own directory) and takes no
ownership; what cannot be removed is reported. The AppContainer profiles
the launches made were made by the runner for its own account
(`CreateAppContainerProfile` acts on the caller's store), so they live in
the runner's service profile, not in the administrator's; `uninstall`
reads their names from the runner's journal before the tree goes and they
go with the runner's profile. A profile whose hive Windows still keeps
loaded is reported as pending; the next run computes the four accounts from
the service names and removes it, so no record has to outlive the tree.
Nothing touches WSL.

**Tests.** The neutral suite (`windows_installer::tests_update`, on Linux
and Windows) covers an update with its stop and start order, a failed check
and the rolled-back memory, `--retry`, the kill at every stage, the unclean
runner stop, services that were stopped before, rollback and its refusal,
every refusal of a binary that is not the release named, and uninstall
with a loaded profile, a link inside the tree, a file that cannot be
removed, foreign content, a link as a root and the push key's note. On
MiniAir, `tests/windows_update.rs` runs, with nothing registered:

| Test | What it shows |
| --- | --- |
| The update over real files with the role runner in the test process | The runner refuses new launches as soon as the stop is asked; its drain ends a launch that ignores the stop at the 1 s deadline and journals `ended`; the services come back on the second build's binary with the old one kept; the restarted runner reclaims the launch an ended runner left, leaves the drained one and one whose jobs' owner still runs, and refuses to prepare either of those again |
| `uninstall` through the built binary on a temporary tree | Both trees go; a junction planted in `runner\` is removed and its target kept; a read-only file is removed; a second run removes nothing and exits 0; the WSL configuration files and the distribution list are the same before and after |

The test that installs a throwaway host, updates it to a second build,
rolls it back and uninstalls it, with its four services registered and
started by Windows, is ignored and gated on
`AGENTC_INSTALLER_STARTS_SERVICES=1`.

**The native run on MiniAir, 2026-11-24.** With the owner's consent, both
gated tests were run from an elevated development session on the clean
commit 3910cac: step 7a's install test, which still passes with the release
record (32 changes now), and the registered-host test, on a host with the
prefix `agentc-tb17a1dc714` in `C:\agentc-tb17a1dc714`:

| Observation | Result |
| --- | --- |
| `install --remote` from the test binary | Exit 0; four services registered, stopped |
| `update` run from a second build (the binary with a trailer appended, so another SHA-256 and the same commit) | Exit 0, `updated`: the Service Control Manager started all four services on the second build, each logged its start line, and the update stopped them again, since none ran before it; the installed binary has the second build's digest |
| `update` again; `status` | `unchanged`; `status` exits 0 |
| `rollback` from the first build | Exit 0, `returned`: the first build's binary is in place again |
| `rollback` again; `update` to the second build again | Each refused with exit 1: no previous release is kept, and the second build was rolled back (`--retry`) |
| `uninstall` | Deleted the four services and both trees, left nothing it could not remove, and reported the four service accounts' profiles as pending: Windows kept all four loaded after their services stopped, as in every phase 4c run. `sc.exe query` reports each service as not existing (1060) |
| WSL | The `.wslconfig`, the machine's WSL configuration and the distribution list are the same before and after |

The four profiles stayed under `C:\Windows\ServiceProfiles\` for the next
`uninstall` after a restart; removing a profile that Windows has unloaded
is therefore not yet observed.

**What 7b leaves unverified:**

- The in-process runner is the runner's own code, but not the runner
  service under the Service Control Manager: the drained launch is reclaimed
  by a service's next start because the old runner process is gone, which a
  runner in the test process cannot show. The gated run started the real
  services but with no launch in flight. Step 7c drained a real launch
  under the installed services during an update, and after a reboot the
  restarted runner reclaimed the launch the shutdown had drained.
- An update keeps the services' registrations as they are. A release whose
  model registers a service differently needs `install` after the update.
- A kill or power loss is shown against the host in memory, not against
  the machine. Step 7c killed one update on the machine, at `retained`,
  and the next run undid it; no power loss was run.
- The health check is the start line and 5 s of running; a release that
  fails later is not caught by the update. `rollback` is the owner's answer.
- Deleting a service profile Windows has unloaded was not observed in 7b: in
  the gated run all four stayed loaded until a restart, and
  `DeleteProfileW` had not yet succeeded on this machine. In step 7c it
  did: after a restart the second `uninstall` removed the four product
  service profiles.
- That the launches' AppContainer profiles go with the runner's service
  profile follows from `CreateAppContainerProfile` acting on the caller's
  store; it is expected, not observed. The gated run made no launch.
- The gated run was on commit 3910cac. The later fixes for a power loss
  after the commit point and for an interrupted undo are neutral code,
  covered by the neutral tests, and were not run against registered
  services: each such run leaves four more service profiles until a
  restart.

Step 7c below ran the installer on the machine and answers several of these.

#### Step 7c: owner-attended installer acceptance on MiniAir (2026-11-24)

Task `012ff9f2-50f2-42e9-94bf-1d19d3f4f689`, on MiniAir (Windows 11 Pro
10.0.26300). `agentc-supervisor.exe` was built in release mode (rustc
1.99.1) from a clean checkout of `main` at
`1f4ecdc05aa17a014a09966b9081d3f37af51c20`, step 7b's result; this build,
build1, has SHA-256
`e7dcfed54ab6006c4be554464e6df53f0c89754a6b843b0b49f6dddffa9ac0d9`. The
updates used three more builds. Build2
(`91a775834586af2135bf548aa9c2d3819d1b85816e9e491eddcce3ffd29b6432`) and
build4 (`a4b619fb34bd41632c65841dc302183c2df6c301755dc54e0b9a5d7fe35ac64d`)
are build1 with a different trailer appended, so another SHA-256 and the
same commit. Build3
(`8e0d1e0817c59963bfa8703cd189cf589add722a458c1375c7a269d1c82691fb`) is a
throwaway commit `ad6bda8` on `1f4ecdc`, never on `main`, whose egress
broker stops 1 s after logging its start line. The stand-in's workload was
the probe fixture from the same commit
(`a8cbd1eb059d5409b1d495e18235a0ad8e6505036add02df10d03f3023400950`).
Before the install the machine had no `agentc` service, tree, service
profile or AppContainer profile (`baseline-before.json`).

The evidence is coordinator artifact
`e0a00dc6-81a6-46e8-928a-bcbe0efe9022`, pinned, SHA-256
`2cd37bea163548790662f2b609be6f3a9ed947fe8b1c651be0abe2e0def01a89`: one zip
of every step's log with each command, its output and its exit code, the
installer's JSON reports, the service logs, ledger, heartbeat, installer
journal and release records collected after each round, the System and
Service Control Manager events, the sign-in facts of the logoff and reboot
rounds, the before and after baselines, the manifest with the commit and
hashes, and the scripts. It was packed by registered job
`55d9b647-c8c8-4fc3-ab15-3c388a082f5a` from a copy of the kit in which the
owner's account name is replaced with `OWNER`; its `SANITIZED.txt` lists the
four files that changed. All times are UTC; the run was in the afternoon of
2026-11-24 local time.

Who ran what: only the `windows-host` subcommands registered, changed or
removed anything of the host. The kit used `sc.exe` to start, stop, query
and, in the drift step, misconfigure the services, and `icacls` to read
access lists and make one drift. The agent ran the kit's scripts from the
owner's elevated Claude Code session, each step that registered, started,
stopped or deleted services, used the push key, signed out, restarted or
deleted a remote ref only after the owner's go-ahead; from 20:59 the owner
let the agent run the kit's scripts without asking. The owner signed out
and restarted, and ran the second halves of the logoff and reboot rounds
and the second uninstall pass from one-line launchers in the Downloads
folder that run the kit's scripts in place (`launchers/` in the artifact).

**Install, drift and start (criterion 1), 19:16 to 19:19: passed.**
`install` with the push App's key applied 32 changes and registered the four
services stopped; a second `install` applied nothing, and `status` exited 0.
The key's access list is the system and administrators with full control
and `agentc-publication` with read, and no evidence file holds the key's
bytes. An owner entry the installer does not manage (`[run] poll_seconds`)
was added by hand, and `status` did not report it. Then three drifts were
made by hand: the runner's start type with `sc.exe config`, Everyone granted
read on `egress\` with `icacls`, and the remote edited in the
configuration. `status` exited 1 and named exactly `set_start_type`,
`set_access_list` and `write_config`; `install` applied exactly those three
and kept the owner's entry; `status` exited 0 again. The four services were
then started through the Service Control Manager. Every service's token
held exactly `SeChangeNotifyPrivilege` and `SeImpersonatePrivilege`, which
step 7a could not observe, and `status` exited 0 with them running.

**Stand-in launch (criterion 2), 19:19: passed.** The installed supervisor
had the installed runner make one launch, as the runner's SID in a less
privileged AppContainer, which read its controls and was refused (error 5)
the push key and its directory, the publication broker's state and work
directories, the program directory and `supervisor.toml`. The egress broker
answered `200` for the allowed host and `403` for a refused one. The
publication broker pushed the launch's candidate, commit `85b1537`, to
`refs/agent-coordinator/candidates/c7-standin-141921/f69915b3-a2b2-47ea-aa99-e6bdd92e5d15`
on the real remote with a per-push App token and logged the token
`revoked`; the launch was then refused its own repository, which the broker
removed once the launch closed. The supervisor answered `current` for the
launch three times; the judge found no problem and nothing was left.

**Rounds that need no session change, 19:41 to 19:55: passed.** The first
stop round was a kit error: the fixture got no seconds argument and exited
with code 2 before the stop. It is kept as `stop-attempt1-kit-error` and
the round was run again.

| Round | Result |
| --- | --- |
| Stop | **Passed**: `... start_result stop_requested terminate exited release cleanup` |
| Runner stop | **Passed**: `sc.exe stop agentc-runner` refused with 1051, the runner and the supervisor kept their process ids, the launch ran to its end and traced `exited release cleanup` |
| Supervisor crash | **Passed**: Windows restarted the supervisor (pid 13840 to 7984); `recover:may_be_running` every 10 s while the fixture ran, then `release` and `cleanup`, and the next item was claimed only after the release |
| Runner crash | **Passed**: Windows restarted the runner (pid 10140 to 1808); the supervisor traced `gone release cleanup` (`removed: nothing`, the restarted runner had reclaimed the directories) |
| Child crash | **Passed**: `exited release cleanup` |

After every round the judge found no problem, and no fixture process,
launch directory or launch profile was left.

**Updates (criterion 3), 19:55 to 19:59: each ended as step 7b says.**

| Update | Result |
| --- | --- |
| To build2 during a 180 s launch | Exit 0, `updated`. The supervisor was stopped first and drained the launch (`stop_requested terminate exited release cleanup`); all four services came back on build2, with build1 kept as the previous release |
| To build3, whose egress broker stops after its start line | Exit 1, `reverted`, reason `agentc-egress logged its start and then stopped`. Build2 back in place with all four running and no record open; build3 recorded as rolled back, and a second update to it refused without `--retry` |
| To build4, the update process killed once its record said `retained` and the supervisor was stopping | The record stayed open and `status` refused. The next `update` from build4 undid it: exit 1, `reverted`, `resumed: true`, reason `an earlier run stopped after Retained`; build2 in place with all four running; build4 not recorded as rolled back, since it was never put in place. The launch in flight was drained and released |

The journal, the service logs and the ledger of each are in the artifact.
The host stayed on build2 for the rest of the run.

**Logoff, first attempt, 20:03 to 20:20: not a pass.** A 900 s launch was
started at 20:03:39. The owner signed out at 20:06:40 and signed in again
at 20:20:36, but the second half did not run before the launch ended. The
ledger shows the launch renewing every 60 s while no one was signed in,
then `exited` with code 0 at 20:18:39, its own end, `release` and
`cleanup`; the four services kept their process ids. That shows the logoff
disturbed nothing, but not the launch alive after the sign-in nor the stop
that ends it, so the round was run again (`logoff-attempt1-*`, with a
note).

**Logoff, second attempt, 20:33 to 20:38: passed.** A launch was started at
20:33:10. The owner signed out at 20:33:51 and in again at 20:36:03. At
20:37:20 the four services had the same process ids and the fixture was
still running, having renewed through the sign-out; an ordinary supervisor
stop then traced `stop_requested terminate exited release cleanup`. The
judge found no problem and nothing was left.

**Reboot, first attempt, 20:41 to 20:45: not a pass.** Automatic restart
sign-on was off (owner opt-out 1), the four services were set to start
automatically through `install --start auto`, and a launch was started at
20:41:20. The owner restarted from the Start menu at 20:42:02. Preshutdown
asked the launch to stop at 20:42:09 and ended it at 20:42:39, the runner
logged `stopped: every launch is confirmed ended`, and Windows shut down at
20:42:58, 56 s after the restart began. Windows booted at 20:43:06. The
owner signed in at 20:43:27, 21 s after boot, and confirmed having signed in
by hand before the three minutes were up. Automatic restart sign-on read
back as off before and after the restart and auto-logon is not set; as the
fourth phase 4c run found, the event itself (type 11, `User32` by
`svchost.exe`) does not tell a hand sign-in from an automatic one. Egress, publication and the
runner had started at 20:43:24, before it; the supervisor started at
20:43:40, after it, 0.4 s after the runner reported `running` at the end of
its start-up reclaim (`start-up: 1 reclaimed`): the supervisor depends on
the runner. So its start most likely followed the runner and not the
sign-in, but the round cannot show it. The rest held: `recover:ended release
cleanup` (`removed: nothing`), the item asked to start once, nothing left.
The round was run again (`reboot-attempt1-*`, with a note).

**Reboot, second attempt, 20:50 to 20:57: passed.** Automatic restart
sign-on read back as off, the services were set to start automatically and
a launch was started at 20:50:58. The owner restarted at 20:52:04.
Preshutdown asked the launch to stop at 20:52:11 and ended it at the 30 s
drain deadline at 20:52:41, and Windows shut down at 20:52:59, 56 s after
the restart began and within the 120 000 ms limit. Windows booted at
20:53:09. Egress, publication and the runner started at 20:53:27 and the
supervisor at 20:53:34, when it traced `recover:ended release cleanup`
(`removed: nothing`). The owner waited at the sign-in screen and signed in
at 20:56:34, 205 s after boot, the first interactive sign-in since boot, so
all four services ran and settled the launch before anyone signed in. The
item was asked to start once, the fixture was gone, the judge found no
problem and nothing was left; `install --start demand` set the services
back to demand start.

**Uninstall (criterion 4), 21:00 and 21:03: passed after one restart.** The
first `uninstall`, from build1 outside the program directory, deleted the
four services and both trees, left nothing it could not remove, found no
launch profile, and exited 1 with the four service accounts' profiles
pending, all still loaded. Its report notes that the push App's key stays
registered with the App until the owner deletes it there. After the owner
restarted (booted 21:02:22) a second `uninstall` removed the four profiles,
which Windows had unloaded, and exited 0 with nothing pending or left.
`sc.exe query` reports each service as not existing (1060), and no profile
or `C:\Windows\ServiceProfiles\agentc-*` folder remains. With the owner's
consent the kit then deleted the stand-in's candidate ref from the remote,
with a lease on `85b1537`; `ls-remote` returns nothing for it. The kit
removed its staging directory, and the after baseline equals the before
one in every field: no service, tree, staging directory, service, user or
launch profile, the same `.wslconfig`, no machine `wsl.conf`, and the same
WSL distribution list. The owner decided to keep the key registered with
the push App for later Windows host runs.

| Item | Result |
| --- | --- |
| A second `install` changes nothing; drift in a service setting, an access list and a configuration entry is reported by `status` and repaired by `install` | **Demonstrated** |
| The required-privileges list on each running service's token | **Demonstrated**: exactly `SeChangeNotifyPrivilege` and `SeImpersonatePrivilege` on all four |
| A stand-in launch of the installed services admitted by both installed brokers, its candidate pushed with a per-push token that was then revoked | **Demonstrated** |
| Rounds: stop, runner stop, supervisor crash, runner crash, child crash | **Passed** |
| Round: logoff | **Passed** on the second attempt; the first missed its second half |
| Round: reboot without logon, services set to start automatically | **Passed** on the second attempt; in the first the owner signed in 21 s after boot, before the supervisor started |
| Preshutdown drains within the limit | **Demonstrated** twice: asked to stop 7 s after the restart began, ended at the 30 s drain deadline, Windows down 56 s after the restart began |
| Update during a launch, update forced to fail its check, update killed part-way | **Each as step 7b says** |
| Uninstall: services and trees removed; loaded service profiles pending and removed after a restart; WSL unchanged | **Demonstrated** |
| The candidate ref removed | **Demonstrated**, by the kit with the owner's consent |
| Round: power loss | **Not run**: criterion 2 does not ask for it |

**What 7c leaves unverified:**

- The stand-in is the only workload: no coordinator loop and no provider
  harness ran. The host is installed and its installer accepted, not
  admitted; admission is phase 8's, and step 7d writes the gap report.
- No launch profile was left for `uninstall` to remove: the runner removed
  each launch's profile when the launch closed. That a profile a runner
  left behind goes with the runner's service profile is still expected,
  not observed.
- An update was killed on the machine once, at `retained`; the other stages
  and a power loss during an update or its undo are shown against the host
  in memory only.
- The first reboot attempt cannot say whether the supervisor would have
  started without the sign-in; the second shows that all four do.
- MiniAir, on Windows 11 Pro 10.0.26300, is the only machine.

#### Step 7d: host acceptance gap report (2026-11-25)

Task `748f6c3a-c74a-4351-a72a-f0a981d2d7dc`. This is a **blocker report, not
production acceptance**. It goes through every row of the
[parity map](#linux-p2-parity-and-acceptance-map) and the eight acceptance
criteria of the parent task `7011c55f`, and says for each what the host
installed by `windows-host` has shown, what has been shown only some other
way, and what is not built. It leaves the parent task incomplete.

**The host and the commit.** The host under report is the one step 7c
installed on MiniAir: build1, the release build of
`1f4ecdc05aa17a014a09966b9081d3f37af51c20` (SHA-256
`e7dcfed54ab6006c4be554464e6df53f0c89754a6b843b0b49f6dddffa9ac0d9`),
registered by `windows-host install`. Nothing was run on the machine for this
report. Step 7c's run ended with the host uninstalled and the machine as it
had found it, and the report is drawn from the logs that run kept, in
artifact `e0a00dc6`, and from the earlier phases' records. A row's log is
named by its path in that artifact. `main` when this was written, `4bb848e`,
differs from `1f4ecdc` only in documentation and `CANARY.md`.

**How a row is classed.**

- **Demonstrated on the installed host**: the whole guarantee the row asks
  for was shown by the services that `windows-host install` registered from
  `1f4ecdc`, in a log of `e0a00dc6`.
- **In part**: some of it was shown, and the row says how. That may be on
  the installed host, by services installed by hand (phase 4c, step 6d and
  its follow-up), by launches run as the owner or as a role account outside
  any service (phases 1 to 3), at another commit, or only by native tests.
- **Not built**: nothing on Windows does it yet.

A skipped check, a Linux result, or a launch run as the owner where the row
needs the installed services, never counts as demonstrated. Every row that
is not demonstrated names the [phase 8](#phase-8-steps) step that closes it.

**Evidence.** Each artifact here was downloaded on 2026-11-25, and its size
and SHA-256 matched the coordinator's record. The
[bundle](#the-step-7d-bundle) on the parent task holds all of them, with the
earlier phase 2 and phase 4c runs' artifacts besides.

| Artifact | Task | What it holds |
| --- | --- | --- |
| `e0a00dc6` | `012ff9f2`, step 7c | The installed host: install, drift, start, the stand-in launch, the lifecycle rounds, the updates and the uninstall |
| `e509bdc0` | `f71179f5`, step 6d follow-up | Four services installed by hand from `b531e6f`: the stand-in round and the role round |
| `4af18ffd` | `daa42f71`, step 6d | The two brokers installed by hand as services |
| `d8804bf9` | `ec6d901c`, phase 4c fourth run | The supervisor and runner installed by hand from `29d97e9`: the lifecycle rounds, power loss among them |
| `6c33cd9d` | `37788fa5`, phase 3 | The Rust launcher's containment matrix under a role account |
| `9b76fb34`, `edc18a08`, `a679dd83` | `7011c55f`, phase 2 | The prototype's role-account runs and the network policy run |
| `359785c5`, `a0ce81a0` | `a9126e52`, phase 1 | The prototype's containment matrix, as the owner |
| `16739f48` | `d8ae17f5` | busybox-w32 `sh` starting in an AppContainer |
| `6da8f119`, `832645f4`, `1c948aec`, `af91e95b` | `ddeb5d76`, `2064cf54`, steps 7a and 7b | The installer's native test runs |

Phases 4a and 4b (tasks `e0459185`, `078703b3`, `49aaca03`), steps 5a to 5f
(tasks `61fe9ca2`, `9cf04a5c`) and steps 6a to 6c (task `13ae81c1`) have no
artifact. Their evidence is this chapter's record of them and their native
tests.

**The parity map, row by row.** No row is demonstrated on the installed
host.

| Row | State | On the installed host (`e0a00dc6`) | Elsewhere, and how | Left, and the step |
| --- | --- | --- | --- | --- |
| `check_profiles`, exact versions, trusted binaries | In part | The installed binary is in `C:\Program Files\agentc`, which only the system and administrators can change; the stand-in launch was refused that directory and `supervisor.toml` with error 5 (`evidence/standin-log.txt`) | The capability record admits the busybox-w32 shell and Claude Code 2.1.326 only by SHA-256, in native tests (steps 5e and 5f). Git is found on `PATH` and not pinned | No wrong-version, writable-binary or candidate-hook refusal on a host; Git unpinned: **8g** |
| `check_git`, hardened clone | Not built | The stand-in's candidate was committed by the kit outside the launch, not cloned for it | None | An immutable mirror, the exact base, hooks and push URL disabled: **8g** |
| `check_writes`, `check_seeds` | In part | The launch read its controls and was refused (error 5) the push key, its directory, the publication broker's state and work directories, the program directory and `supervisor.toml` (`evidence/standin-log.txt`). The probes open and list; they do not write | Writes to the host directory, the tool directory and every other launch's directory were denied as the owner and as a role account (phases 1 to 3) | Write, delete and rename probes from an installed host's launch: **8h**. Role state and seeds are not built: **8g** |
| `check_codex_sandbox`, `check_claude_sandbox` | In part | The launch ran as the runner's service SID in a less-privileged AppContainer at low integrity, in a job (`evidence/standin-log.txt`: `token.lpac`, `token.integrity`, `token.in_job`) | Host and cross-launch files, processes, pipes, events and the interactive window station were denied, and the owner's registry was denied to a launch run as a separate account, in the role-account runs of phases 2 and 3; those launches ran outside any service | Same-role and cross-role access between launches of the installed runner, and which account a role runs as: **8b** |
| `check_egress` | In part | The installed egress broker answered the launch's CONNECT to `github.com:443` with 200 and to `example.com:443` with 403 (`evidence/standin-log.txt`, `evidence/standin/egress-service.log`) | A launch's direct TCP and its name resolution failed with the egress service installed by hand (step 6d). Direct IPv4 and IPv6, loopback, local network, UDP and DNS were denied, also with the firewall profiles disabled, in the role-account runs (phases 2 and 3). A CONNECT to another host or to port 22, an absolute-URL GET and a CONNECT without a version were each answered 403 with nothing contacted, by the broker run as the owner (step 6b) | No WFP policy; a stopped firewall service untested: **8e**. Direct-network refusals and a forged request, probed from the installed host: **8h** |
| `check_claude_launch`, `check_relay_probe`, shell execution | In part | No harness ran: the workload was the probe fixture | Native Claude Code 2.1.326 ran in a contained reviewer launch as the owner, owner-attended, and its Bash command went through the prefix and the shim (step 5f). The runner refuses a launch whose candidate runner is broken (step 5e) or whose broker is missing or does not admit it (step 6b), in native tests | No Windows harness driver, and no harness has used either broker: **8d** |
| `check_claude_token`, `check_candidate_token`, reviewer isolation | In part | The installed services made only an implementer stand-in launch, given no credential | A synthetic credential in a reviewer's environment, files, inherited handle and registry was out of its candidate's reach in native tests (step 5e). A reviewer launch and its candidate, made by the runner installed by hand while it served the owner's account, were refused the push key and the broker's directories (step 6d follow-up) | No Windows launch is given a coordinator credential: **8c**. Whether the candidate reaches the real provider credential its harness holds is unprobed: **8d** |
| `check_push_kill`, `check_push_launch`, `check_live_helper` | In part | The installed publication broker asked the installed supervisor (`current` three times), pushed the launch's own candidate to its own ref with a per-push token it then logged `revoked`, refused the launch its own repository, and removed that repository at close (`evidence/standin-log.txt`) | Reviewer, foreign-launch, wrong-tree and lost-authority refusals were shown with the broker run as the owner (step 6c), and lost authority once from the broker installed by hand (step 6d follow-up). The start-up sweep was shown only natively | Those refusals from the installed services, and a broker crash with a repository present: **8h** |
| `check_push_key`, `check_attention_token` | In part | The key's access list is the system and administrators with full control and `agentc-publication` with read (`evidence/install-log.txt`); the installed egress service could not open it (`evidence/standin/egress-service.log`), nor could the stand-in launch, its directory included (error 5, `evidence/standin-log.txt`) | Implementer, reviewer and candidate launches of the runner installed by hand were refused it (step 6d follow-up) | Only an implementer launch of the installed host tried it, by opening and listing: **8h**. No attention token exists on Windows; the loop's own credentials are **8a** |
| `check_apparmor_bwrap`, group/tool access | In part | Each running service's token held exactly `SeChangeNotifyPrivilege` and `SeImpersonatePrivilege` (`evidence/start-log.txt`); the launch's token was a less-privileged AppContainer at low integrity in a job (`evidence/standin-log.txt`) | The launcher refuses a launch whose token or job is not what it asked for, and the Task Scheduler refused the less-privileged token (phase 3) | A launch trying to get a service or elevated token: **8h**. Tool access lists: **8g** |
| `check_browser_install`, `check_pinned_shell`, `check_browser` | Not built | None | None: the busybox-w32 shell pinned for candidate commands is not a browser shell | A pinned browser in its own bounded context, or a refusal documented as unsupported: **8g** |
| `check_cargo_test` | In part | The workload was the probe fixture; nothing was built in a launch | A real offline `cargo build` and `cargo test` of the fixture crate passed inside both boundaries, as the owner (phase 1) | The workspace built and tested inside a launch of the installed host: **8i** |
| Child cleanup and no privilege gain | In part | After every round the judge found no problem and no fixture process, launch directory or launch profile was left; the child-crash round traced `exited release cleanup` (`evidence/*-log.txt` of each round) | Children inherit the token and the job, breakaway is refused, the process and memory limits hold and a deliberate orphan dies with the job, in the prototype's and the launcher's runs (phases 1 to 3) | Child, grandchild and breakaway attempts from a launch of the installed runner: **8h**. Limits set from configured caps: **8f** |
| Additional Windows path hazards | In part | Nothing was probed | Nine aliases of a host file were denied; a contained process could not make a junction, a symbolic link, a hard link to a host or tool file, or a stream on a host file; the host reader refuses links and a path swapped mid-read: all as the owner (phases 1 to 3). The installer refuses a link or reparse point in its tree (step 7a, native tests) | Handle-relative creation and deletion, and every probe from the installed host: **8h** |

**The parent task's criteria.** None is demonstrated on the installed host
in full.

| Criterion of `7011c55f` | State | What is shown, and how | Left, and the step |
| --- | --- | --- | --- |
| 1. A reviewed design: threat model, support matrix, identities, broker interfaces, the parity map, proposed apart from demonstrated | In part | This chapter has each, and each phase was reviewed. The identities it names (separate implementer and reviewer accounts) are not what was built (one runner account with a package per launch) | **8b** |
| 2. A prototype runs a real build/test workload and passes the adversarial probes before unattended execution | In part | The fixture crate's build and tests passed in the prototype as the owner (phase 1), and the adversarial matrix passed as the owner and as a role account, in the prototype and through the launcher (phases 1 to 3); unattended execution is not enabled | The workspace build: **8i**. The probes from the installed host's launches: **8h** |
| 3. Native services without WSL, preserving the coordinator's lease, idempotency and recovery contracts, over a shared runtime interface, Linux kept | In part | Demonstrated on the installed host: the four services ran natively without WSL through every step 7c round. The runtime interface and the Linux backend behind it exist (phase 3), and the Linux gate passes. No coordinator loop ran, so the coordinator's contracts were exercised only by the stand-in | **8a** |
| 4. Reviewer candidate commands without any credential; real harness command paths; unsupported combinations fail closed | In part | See the `check_claude_launch` and reviewer isolation rows. Unsupported harnesses and roles are documented in the support matrix; none can be launched, since no driver exists | **8c**, **8d** |
| 5. Brokers enforce per-launch authorization and policy; direct networking, bypasses, forged requests and key access denied; policy loss opens nothing | In part | See the `check_egress`, `check_push_*` and `check_push_key` rows. Policy loss (firewall profiles disabled) was shown in the phase 2 and phase 3 role-account runs | **8e**, **8h** |
| 6. Host acceptance: boot without logon, logoff, failure and restart, crashes, stop, preshutdown and reboot, bounded drain, orphan cleanup, caps and quiet hours, reconciliation | In part | Demonstrated on the installed host, with the stand-in as the workload: the stop, runner-stop, supervisor-crash, runner-crash and child-crash rounds, logoff, reboot without logon, preshutdown draining within the limit, nothing left after any round, and the interrupted item started once (in `evidence/`: `stop-log.txt`, `runner-stop-log.txt`, `supervisor-crash-log.txt`, `runner-crash-log.txt`, `child-crash-log.txt`, `logoff-log.txt`, `reboot-log.txt`) | Resource caps and quiet hours are not built: **8f**. Power loss passed only in the fourth phase 4c run, with the supervisor and runner installed by hand from `29d97e9` (`d8804bf9`, `evidence/powerloss-log.txt`), and network loss has not been run: both on the installed host, **8h**. Reconciling against coordinator authority: **8a** |
| 7. An idempotent installer and canonical documentation; no credential exposed and WSL untouched | In part | Demonstrated on the installed host: a second install changed nothing, drift was repaired, the services' identities and access lists, the key readable only by the publication account, updates that revert a failed release, and an uninstall that left WSL as it was (in `evidence/`: `install-log.txt`, `drift-log.txt`, `start-log.txt`, `update-*-log.txt`, `uninstall-*-log.txt`, `baseline-*.json`). The [installation chapter](windows-installation.md) covers prerequisites, identities, pinned tools, provider enrollment, credential storage, update, rollback, logs, uninstall and what is not supported. The stand-alone `rollback` ran only against step 7b's throwaway services | Storage for provider and coordinator credentials: **8a**, **8c**, **8d**. Git pinned: **8g** |
| 8. A full containment acceptance report with exact-source checks and retained logs; a blocker report leaves the task incomplete | Not built | This is the blocker report; the parent stays incomplete | **8h** |

#### Phase 8 steps

Each step is a planned, human-delivered coordinator task toward the parent
`7011c55f`: it must be built and tested on MiniAir, and the owner activates
it.

| Step | Content | Task | Depends on |
| --- | --- | --- | --- |
| 8a | The real coordinator loop in the supervisor service, with its credential and journals in protected state | `69a4a809-05a6-43e4-8cc9-2494b11e8b38` | |
| 8b | Separate implementer and reviewer accounts or one runner account: the owner's decision, then the installer and same-role concurrency probes | `c87010e8-112c-4b31-ad77-60821d0844cb` | |
| 8c | Coordinator credentials for launches, out of the candidate's reach | `97bead44-4224-48e5-8f6a-3ba49063d2c0` | 8a, 8b |
| 8d | A provider harness driver on Windows: native Claude Code as reviewer and implementer through both brokers | `f050f4ac-8466-4082-bd05-99fea545bcb9` | 8c |
| 8e | A WFP policy for launches, managed by the installer, tested with the firewall service stopped | `bcbd3f91-17b6-459f-a2e5-3dbb337dfdaa` | |
| 8f | Resource caps and quiet hours on Windows | `0a2c6d66-21a3-4f20-98be-f562513aa916` | 8a |
| 8g | Pinned tool profiles, a hardened clone, protected role state and seeds, and the browser checks | `96a8b81b-9c2b-4a7e-aaa1-0ba2b63539c3` | 8a |
| 8i | The workspace build and test inside a launch | `412bd4ae-cfe2-4e02-aea6-a9e2a966711a` | 8a, 8g |
| 8h | The full host acceptance on MiniAir, including what step 7c left unverified (power loss, network loss, a launch profile left behind, an update killed at each stage) | `e2345221-6690-4ee9-8f40-59106456f302` | 8a to 8g |

Step 8i was split out after 8h had been created, and an agent cannot change
a task's dependencies here, so 8h's stored dependencies do not name it. 8h's
first criterion, every parity row demonstrated, still needs it.

#### The step 7d bundle

The report and the logs it rests on are attached to the parent task
`7011c55f` as coordinator artifact `36e5b9e3-545c-4765-8dcd-ee30cac684c2`,
pinned, one zip of 983 630 bytes with SHA-256
`75cbd92da2fc20c759745d30dc556898116d91263aa7140f559263de7ab8175b`. It was
packed by registered job `b5ae339a-a568-4b95-b0f8-5b8e359f28d5` of an
attempt on the parent, since an artifact's producer job must belong to the
task it is attached to, and it was downloaded again and its hash checked. It
holds `README.txt`; `report/step-7d.md`, the report as first committed in
`7604ba6`;
`source.txt`, with that commit, the commit and build under report, and the
phase 8 task IDs; `evidence-index.json`, with each artifact's task, ID,
name, size, SHA-256 and whether the downloaded bytes matched; and below
`evidence/` the bytes of every artifact of the Windows host's phase tasks,
23 in all, each as downloaded on 2026-11-25. This chapter is authoritative.
The bundle's copy is the report as of `7604ba6`. It lacks the bundle's own
identity, which could not be known before the bundle was made, and three
corrections made since: the steps that admit by SHA-256 (5e and 5f, not 5a
and 5e), the requests step 6b refused, and the phase 4c power-loss round.
Its bundle section also says a job of step 7d packed it, where the producer
was the parent attempt's job.

#### Step 8a: the coordinator loop on the installed host (2026-11-27)

Task `69a4a809-05a6-43e4-8cc9-2494b11e8b38`, on MiniAir (Windows 11 Pro
10.0.26300).

**What was built.** With `[windows_supervisor.coordinator]` enabled, the
supervisor service runs the platform-neutral `run_loop` driver over the
remote host runtime with a coordinator project as its source of work, in
place of the stand-in. It reads `next` and task details over HTTPS and
claims, renews, checkpoints and releases through the pinned coordinator CLI,
in a session of each launch's own, as a supervised agent principal of its
own. The CLI runs as the supervisor's account with its state (session proofs
and mutation journals) in `supervisor\coordinator\state`. Its token is read
from `supervisor\coordinator\credentials.toml`, which only the system, the
administrators and, to read, the supervisor can open, and it reaches only
the CLI processes the supervisor starts, in their environment.
`windows-host install`, `status` and `uninstall` manage the credential, the
CLI (known by its SHA-256) and the directory; the
[installation chapter](windows-installation.md) has the flags. The workload
is still the probe fixture, which never submits, so the supervisor holds a
task after any release it makes itself (`supervisor\unsubmitted.json`). A
release after a recovery or a drain counts no strike, so such a task is
launched once more. The stand-in stays as a test driver only, and the two are
never the source of work together. The hold is a `[run]` setting that only
the coordinator mode turns on, so Linux is unchanged. The commits, on `main`
at `8e48f51`, are `81dd8b1`, `cc471ec`, `4737cd2`, `1837498`, `6a75481` and
`dc1457b`; the last names each claim, renewal, checkpoint and release in the
supervisor's `service.log`.

**Builds and evidence.** Run 1 used the release build of
`6a754814f786eb2cea196e19bd817dc04cf183a8` (SHA-256
`14375b94965dbc123fef760f8b21ff82fcd33baac380f7c1e1c8c4a5b40793dd`) and run 2
that of `dc1457bc898eb2b4865b2caa7e0ad114880a82af`
(`252091b5081449bbc046856d5e4fc90a0ae542e163536cdcfb804a08a18f6fe3`), each
built with rustc 1.99.1 from a clean detached worktree, with the same probe
fixture (`f670c8f37956e8f120991346e45492a3753773dbc76c3ebb8d69aea36bd68e4d`).
The evidence is coordinator artifact `6cc1fb20-9035-4cbb-86df-b57632af6249`,
pinned, one zip of 268 107 bytes with SHA-256
`cef59cfe48b399f3b7793ed0a727f3bc68fe84cad12d1ccc9d74f0216373e958`: every
step's log with each command, its output and its exit code, the installer's
reports, the service logs, ledgers, holds and installer journals collected
after each round, the coordinator's history of the round tasks, the reboot's
system events, the baselines, the Linux gate's log, the expected outcomes
written before each run, and the scripts. Run 1's logs are below
`evidence/run1-6a75481/`, run 2's below `evidence/`. It was packed by
registered job `8949a373-810c-4e78-86d5-0331e55320ea` from a copy of the kit
in which the owner's account name and e-mail are replaced with `OWNER`
(`SANITIZED.txt` lists the six files that changed), then downloaded again and
its hash checked. No log copies the coordinator directory; it is shown only
by name, size and access list. Times here are UTC.

**Who ran what.** The agent ran the kit's scripts from the owner's elevated
Claude Code session. It ran each step that registered, started, stopped or
deleted services, restarted Windows or created test tasks only after the
owner's go-ahead. The owner issued the supervisor's credential and named its
file; the agent passed the path to `install` and never opened it. Each round
had a fresh task in the project `canary-miniair`, created by the agent's own
CLI session (never with the supervisor's credential) and not
human-delivered. In the reboot round the owner waited at the sign-in screen,
signed in with a PIN and ran the second half in their own elevated console
from a launcher in the Downloads folder. Both uninstalls were run by the
agent from its own shell at the owner's request, so the `whoami /priv` they
record is that shell's: take-ownership and restore present and disabled.

**Run 1, build `6a75481`, 2026-11-27 03:42 to 18:32.**

| Round | Result |
| --- | --- |
| Install and start | **Passed**: no push App; a second `install` applied nothing and `status` had nothing pending; the credential's access list is the system and administrators with full control and the supervisor with read, the coordinator directory grants the supervisor modify, and the CLI is beside the binary with the manifest's SHA-256; each running service's token held exactly `SeChangeNotifyPrivilege` and `SeImpersonatePrivilege` |
| Probe (`cbeeb2b6`) | **Passed**: `claim start start_result exited:0 checkpoint release cleanup`; the launch ran as the runner's SID in a less-privileged AppContainer, read both its controls, and was refused (error 5) the credential, the binding, the CLI's state, the coordinator directory and the supervisor's state directory; the task was held |
| Lifecycle (`7db3b5a9`) | **In part**: the ledger and the task's coordinator history showed `claim start start_result renew renew exited:0 checkpoint release cleanup`, but the supervisor's `service.log` named only the launch's outcome and the holds. Fixed in `dc1457b` and run again in run 2 |
| Supervisor crash (`2145bc6c`) | **Passed**: killed 10 s into a 180 s launch and restarted by Windows; `recover:may_be_running` while the fixture ran, then `recover:ended`, a checkpoint and a release within the 600 s lease; the same task was claimed and launched once more, exited 0, was released and held; two sessions that never overlapped, and the judge found no problem |
| Runner crash (`e136e0ae`) | **Passed**: the fixture died with the runner's job; the supervisor traced `gone checkpoint release cleanup`, the release counted a strike, and the task was held after one session |
| Reboot (`6a6a54a0`) | **Passed**, below |
| Uninstall | **Passed**, below. The kit expected exit 0 where `uninstall` documents exit 1 while a service profile is pending: a kit error |

*Reboot.* Automatic restart sign-on was off (owner opt-out 1) and
`install --start auto` had set the four services to start automatically. A
300 s launch was claimed at 17:08:48. The kit ran `shutdown.exe` at
17:09:27 with a 60 s delay, and the launch renewed at 17:09:49. Preshutdown
asked the launch to stop at 17:10:37 and ended it at 17:11:07
(`stop_requested`, `terminate`), the runner logged `stopped: every launch is
confirmed ended`, nothing was released, and Windows went down at 17:11:26.
It booted at 17:11:36, 162 s after the first half saved its state and within
the lease. The four services ran from 17:11:59 to 17:12:06. The
first interactive sign-in was at 17:15:20, 224 s after boot (logon type 11,
the owner's PIN, one console session in `quser`). Before it, the supervisor
had traced `recover:ended`, saved a checkpoint and released the attempt with
`ended=false` at 17:12:07, then claimed the same task again at 17:12:11 and
launched it once; that launch renewed four times, exited 0 and was released
at 17:17:13, and the task was held. The task's coordinator history shows the
same two attempts, each claimed, renewed, checkpointed and released by the
supervisor's principal. The judge found no problem and nothing was left;
`install --start demand` set the services back. The branch where the lease
runs out first, a release refused as `ended=true` and a task needing
recovery, was not reached.

*Uninstall.* With the four running, `uninstall` removed the services,
`C:\Program Files\agentc` and `C:\ProgramData\agentc`, including the CLI's
state, which the administrators could not list until it was reclaimed. It
left nothing, found no launch profile, and exited 1 with the four service
profiles pending, still loaded; its notes say the coordinator token stays
valid until it is revoked. Earlier, after the reboot had unloaded them,
`uninstall --service-prefix agentc-t4ef6add034` removed the four profiles
that a gated native update test had left and exited 0 with nothing pending:
the restart-and-run-again path.

**Run 2, build `dc1457b`, 2026-11-27 19:27 to 20:26.** The before baseline
equalled run 1's after baseline.

| Round | Result |
| --- | --- |
| Install and start | **Passed**, as in run 1 |
| Run 1's tasks | **Finding**: the new supervisor at once claimed the five run 1 tasks, still open in the project, one per poll. Each was claimed once, ran the probe fixture (exit 0), was checkpointed, released with `ended=false` and held. The holds live in the host's `unsubmitted.json`, which the uninstall had removed. On the owner's choice the supervisor was stopped, the five tasks were canceled through the CLI, and the supervisor was started again and stayed idle (`evidence/old-tasks-log.txt`) |
| Probe (`f42046b4`) | **Passed**, as in run 1 |
| Lifecycle (`e45091ed`) | **Passed**: `claim start start_result renew renew exited:0 checkpoint release cleanup`; `service.log` names the claim, both renewals, the checkpoint (`ok=true`) and the release (`ended=false`) of attempt `406bf1e6`; the task's coordinator events are `attempt.claimed`, two `attempt.renewed`, `attempt.checkpointed` and `attempt.released`, each by the supervisor's principal |
| Uninstall and end | **Passed**: exit 1 with only the four loaded service profiles pending and nothing left; the coordinator directory and the CLI's state are gone; the after baseline equals the before one in every field, the `.wslconfig` digest, the absent machine `wsl.conf` and the WSL distribution list included |

**Tests.** On Windows at `dc1457b`, `cargo clippy --workspace --all-targets`
is clean and 624 of the supervisor library's 630 tests pass. The six that
fail are environmental and fail the same way at older commits: five because
the Claude Code shell runs elevated, so the pipe or directory under test is
owned by the administrators (`pipe_client` twice, `remote` once,
`state_directory` twice), and the host-setup block test because
`host-setup.sh` is checked out with CRLF line endings at this base. The
gated installer and update tests passed at `6a75481` with the owner's
consent. The Linux gate at `dc1457b`, in a fresh clone in WSL, passed:
formatting, Clippy, 1536 tests, the build, both smoke tests and the eleven
deploy tests.

**Step 8a's criteria.**

| Criterion | State | How |
| --- | --- | --- |
| 1. The installed supervisor runs `run_loop` against the coordinator: claims a test task, has the runner start a fixture launch, renews, checkpoints and releases, in the service log, the ledger and the task's history; the stand-in only a test driver | **Demonstrated on the installed host** | Run 2's lifecycle round; run 1's showed the ledger and the history |
| 2. The credential, session proofs and journals in a directory only the supervisor, the system and administrators open; launches refused it (probe with a positive control); install, status and uninstall manage it without printing it | **Demonstrated on the installed host** | The access lists in both installs' logs; both probe rounds; no log holds the credential's bytes and its file was passed only by path |
| 3. Supervisor crash, runner crash and reboot during a claimed launch reconciled with coordinator authority: no duplicate launch, no false completion, the attempt resumed or released as the recovery contract says; Linux unchanged | **Demonstrated on the installed host**, at `6a75481` | Run 1's crash and reboot rounds: two sessions of a task never overlapped, every release was accepted and none completed a task. `dc1457b` adds only log lines. A lease that runs out during a restart was not reached on the host; the Linux gate passes |
| 4. Windows native tests, the Linux gate and the pinned mdBook checks on the exact candidate; this record | **In part** | The Linux gate passes at `dc1457b`, and the registered gate and the pinned mdBook checks on the candidate are recorded with its submission, as is a registered run of the supervisor crate's Windows tests that skips the six environmental tests named under *Tests*: those fail in an elevated shell at older commits too and are not counted as passes. The gated installer and update tests, which register services, ran at `6a75481` only; the candidate does not change the installer |

**The step 7d rows that named 8a.** No coordinator loop had run, so parent
criterion 3's coordinator contracts were exercised only by the stand-in. Now
the installed services claimed, renewed, checkpointed and released real
coordinator attempts, and settled each crash and the reboot against them
(criterion 3, and the reconciliation in criterion 6). The loop's own
credential, which criterion 7 and the `check_push_key` row left to 8a, is
stored as criterion 2 above says; launch credentials are **8c** and provider
credentials **8d**.

**What 8a leaves:**

- Only the probe fixture ran. A provider harness is **8d**, coordinator
  credentials for launches **8c**.
- A release after a recovery or a drain launches the task once more. With a
  harness that is the resume (**8d**); with the fixture it is one more
  launch.
- The reboot was a planned restart within the lease. A lapsed lease, power
  loss and network loss on this host are **8h**.
- The egress broker's start check refuses to run if it can open the push key,
  but the list it checks does not name the coordinator credential. The
  credential's access list keeps that account out; the check does not show
  it. **8h** probes the credential from the installed services.
- Holds are kept on the host only, so an uninstall forgets them and a
  reinstalled host claims every open task again (run 2). Close a fixture
  task on the coordinator once its round is done. No step changes this yet.
- `--no-coordinator` leaves the credential, the CLI and its state on disk
  until `uninstall`. No step changes this yet.
- A release older than 8a cannot read a manifest that names a coordinator;
  run `install --no-coordinator` before going back to one. No step changes
  this; the installation chapter says so.
- The four service profiles of run 2 stay loaded on MiniAir until a restart
  and another `uninstall`, and the supervisor's coordinator token stays
  valid until the owner revokes it. Done 2026-11-28: the owner revoked the
  token, restarted, and an `uninstall` of `dc1457b` removed all four
  profiles with nothing refused, pending or left.
- MiniAir is the only machine.

#### Step 8b: a runner account per role (decided 2026-11-28)

Task `c87010e8-112c-4b31-ad77-60821d0844cb`, on MiniAir.

**The owner's decision.** Implementer and reviewer launches are to be made
by two runner services, each its own virtual service account:
`NT SERVICE\agentc-runner-implementer` and
`NT SERVICE\agentc-runner-reviewer`, replacing the single `agentc-runner`.
Every launch keeps its own less-privileged AppContainer package, as before;
the accounts add a second boundary, between the roles, and do not replace
the package between launches. The installer now creates both, and no
longer `agentc-runner`.

**Why.** What was built through step 8a is one account that makes every
launch, and the launcher cannot switch accounts
([the Windows backend](#the-windows-backend)), so separate roles need
separate runner services. The owner was offered one runner account or two,
with a recommendation for two, and accepted it. The reasons put to the
owner:

- *Hive reach.* A launch can open the registry hive of the account it runs
  as (the role account's own `Environment` key stayed readable in the
  [cross-account runs](#cross-account-runs-2026-11-09)). With one account,
  whatever a reviewer launch can read there an implementer launch can read
  too. With one account per role, a hive is shared only by launches of
  one role.
- *Credential separation.* On Linux each role's harness uses its own
  coordinator credential from its own role home. A runner account per role
  gives step 8c the same shape: each role's protected state, and the
  credential in it, can be opened by that role's runner and by no launch of
  the other role.
- *Same-role isolation.* Launches of one role still share an account, its
  hive, its profile and its window station, whose clipboard and atoms are
  not separated between launches. Between launches of one role the package
  stays the only boundary; between the roles there are now two. The
  same-role and cross-role probes this step runs show what each boundary
  holds.

The single account was cheaper, since it is what steps 7c and 8a installed
and ran. But it would have left both roles behind the package alone, kept
anything secret out of a hive every launch can read, and needed step 8c to
give every launch its own credential rather than one per role.

**What follows from it.** The first two items were put to the owner; the
rest is this step's design. Built means built and tested natively with
fakes and in-process pipes. What ran on the installed host is recorded
after this list, in the two installed rounds.

- Decided, built (`7a21674`): `windows-host install`, `status`, `update`
  and `uninstall` manage five services, `agentc-runner-implementer` and
  `agentc-runner-reviewer` in place of `agentc-runner`; the supervisor
  depends on both. Install refuses a host where `agentc-runner` is still
  registered; uninstall removes it and its profile. Shown on the
  installed host (below): each of the five services' tokens inventoried
  running, with exactly `SeChangeNotifyPrivilege` and
  `SeImpersonatePrivilege`.
- Decided, not built: step 8c is to put each role's coordinator credential
  where only that role's runner can open it. Replaced by
  [step 8c's decision](#step-8c-coordinator-credentials-for-launches-decided-2026-12-07):
  the supervisor holds both roles' credentials and no runner account does.
- Built (`7a21674`): each runner has its own protected state directory,
  launch journal, pipe (admitting only the supervisor) and configuration
  table (`[windows_service]` with `serves = "implementer"`,
  `[windows_reviewer_service]` with `serves = "reviewer"`); a runner
  refuses a `prepare` for another role or for none. Uninstall sweeps the
  launch profiles both runners' journals, and the retired runner's, name.
- Built (`7d28e1d`): a broker's control pipe admits a list of runner
  accounts. The egress broker serves both runners and takes a launch's role
  from the runner account Windows reports for the control client: an open
  of a role that account does not serve is refused, and one runner account
  cannot close or re-open a launch another holds. The publication broker
  serves the implementer runner alone, for implementer launches only, and
  the reviewer runner is given no publication broker.
- Not built, left for step 8d: the supervisor's run loop still sends every
  launch to the implementer runner. It is configured with the reviewer
  runner's pipe and SID (`reviewer_runner_pipe`, `reviewer_runner_sid`),
  which it only validates; routing the loop's launches by role, and
  recovering launches across both runners' journals, come with the first
  reviewer launch the loop makes.
- Known and kept: both runners share each broker's single control pipe
  instance, so one runner's exchange waits for the other's to end. Each
  exchange is one request.
- Built (`3ac4e64`), the probe round: with `[windows_supervisor.probe]`
  enabled (alone, and only with a reviewer runner named) the supervisor
  runs one round instead of taking work, and writes its evidence; while
  that file exists a restarted service does not run it again. It checks
  each runner's account, then makes two implementer launches at the
  implementer runner and one reviewer launch at the reviewer runner, one
  after another so their starts do not contend for the egress broker's
  pipe. Each runs the probe fixture's `peers` mode and writes `ready`;
  once all three have, each runner writes its launches' spec into their
  control directories (`put_probe_spec`, which writes only `spec.txt`,
  once; the stop marker is the only other file a caller has written
  there), and the launches attack each other. Every launch is then
  asked to stop, ended if it does not, and removed with its directories,
  whatever the round reached. The installer makes a `probe-launches`
  root below each runner's state directory.
- The rows, and why they can tell the accounts apart. Every attack from a
  less-privileged package is refused by the package alone, so the peer
  rows (files, process, pipe by its full path, event, egress pipe) are
  the same for same-role and cross-role pairs. Three rows are not: each
  launch's `token.user_sid` must be its role's runner account; a *shared*
  canary (a file or a registry key the owner plants readable by one
  role's runner account and by all restricted application packages) must
  be read by that role's launches and refused to the other role's; and
  the other runner account's `Environment` key must be refused, while the
  launch's own account's is only recorded. A *credential* canary, readable
  by one role's runner account alone, must be refused to every launch,
  read by its own runner and refused to the other. A refusal counts only
  as access denied (error 5), and each is paired with a control that
  shows its target exists: the peer's own reach of its victims, the
  shared canary's read by its own role, the credential's read by its own
  runner. A missing or unexpected row fails. The `Environment` rows are
  the exception: a launch is refused its own account's key too, by the
  package (the key grants no restricted package), so the other account's
  refusal has no working control and cannot tell the accounts apart. The
  shared key carries the hive claim.
- Left: the reviewer launch has no candidate. A candidate needs the
  pinned shell, the shim and a source tree, and its package is one more
  peer, not a different account; the round does not show the candidate's
  boundary on the installed host. The canaries are planted by the owner's
  kit, as administrator, outside the services; a shared key is read as its
  value named `canary`, at most 128 bytes.
- Run in development (`396835f`, `windows_probe_round`): the driver, a
  real runner in the test's own process and the built fixture ran one
  round in a new logon session of the owner's account, playing both
  roles, with no egress broker and no canary. Of 102 rows, 81 passed, 6
  were recorded, and the 9 that failed were exactly the egress pipe rows,
  since no launch was given a pipe: every token, own-control and peer
  row held (each peer's files, process and full-path pipe refused with
  error 5, its event not found), each launch exited 0 and was removed.
  Each launch was refused even its own account's `Environment` key
  (error 5): unlike the cross-account runs, these launches have no
  `registryRead` capability. Being one account, this run shows nothing
  of the account boundary; the installed host must.
- Fixed after the first installed round (below): two of the fixture's
  own instruments were wrong, and the paired controls caught both. The
  `peers` mode opened broker pipes with generic read and write access,
  which includes `FILE_CREATE_PIPE_INSTANCE`; a broker pipe grants a
  launch only a client's rights (`0x120083`), so every launch was refused
  its own egress pipe and the peer refusals showed nothing. It now opens
  them as the `brokers` mode always has, with one function for the
  control and its attacks. And every registry key was opened relative to
  the `HKEY_USERS` root, whose list grants all application packages and
  the `registryRead` capability but no restricted package: a launch
  without `registryRead` was refused every key, whatever the key's own
  list said. Keys are now opened by their native path
  (`\Registry\User\<SID>\...`), which checks only the key itself. The
  containment probe's launches carry `registryRead`, which the root
  grants, so the registry refusals recorded for them were the keys' own.
- Run in development again, with both fixes: the round now has a real
  egress broker in the test's process, which admits every launch, and
  the implementer role's three canaries (a shared file and a shared key
  readable by the owner's account and every restricted package, and a
  credential file readable by the owner's account alone, all removed
  afterwards). Run first against the old fixture, it failed exactly as
  the installed host did: `own.broker_connect` `failed:5` for all three
  launches, and both implementer launches refused their own shared key.
  With the fixed fixture, 113 rows were judged and only the three that one
  account cannot pass by design failed: the reviewer launch read both
  implementer shared canaries, and the "reviewer" runner read the
  credential, since both are the owner. Each launch reached its own
  egress pipe and was refused its peers' (error 5), read its role's
  shared key, and was refused the credential. The `Environment` keys
  were refused (error 5) to every launch, the own account's included.

**First installed round, 2026-11-29 (build `a1e5950`).** The owner
gave a go-ahead for install, start, planting the canaries, the probe and
the teardown in one sequence, stopping at the first unexpected result. The
agent ran the kit's scripts from the owner's elevated Claude Code session.
`windows-host install --remote <canary remote>`, with no push App and no
source of work, applied 37 changes. A second `install` applied none, and
`status` had nothing pending. `sc.exe showsid` gave the two runner SIDs
the installer wrote. The five services started, brokers first. `status`
inventoried each one's token with exactly `SeChangeNotifyPrivilege` and
`SeImpersonatePrivilege`. Both runners' hives were loaded, and the
supervisor, given no source of work, claimed nothing. The six canaries
(per role a shared file, a shared key and a credential file) were planted
as administrator with protected lists. With the probe table appended,
`status` still had nothing pending. The restarted supervisor finished
the round within five seconds.

| Rows | Result |
| --- | --- |
| Each launch's `token.user_sid` | Its role's runner account |
| Each role's shared file | Read by its own role's launches; refused (error 5) to the other role's |
| Both credential files | Refused (error 5) to every launch; each read by its own runner and refused (error 5) to the other runner |
| Every peer attack (files, process, pipe, event) | Error 5, the event error 2 |
| Each launch's exit and cleanup | Exit 0, removed; no fixture process, launch directory or launch profile left |
| `own.broker_connect` | **Failed** (`failed:5`) for all three: the fixture's instrument, fixed above |
| Each launch's own role's shared key | **Failed** (error 5) for all three: the fixture's instrument, fixed above. The other role's key was refused too, but with no working control that shows nothing |

Of 124 rows, 112 passed, 6 were recorded and 6 failed; the round did not
pass. Neither failure was an error of the kit, so the round was not run
again on that build. The canaries were removed (the keys while the runners
still ran), and `uninstall` removed the five services and both trees. It
found no launch profile and exited 1 with exactly the five service
profiles pending, which Windows keeps loaded until a restart. Both runner
accounts' boundary rows that had a working control held; the account
boundary of the registry and the egress pipes was left to the next round.

**Second installed round, 2026-11-29 (build `c67723c`).** The owner gave
a new go-ahead for the same sequence with the fixed fixture
(agentc-supervisor.exe SHA-256 `F5AF7CC0...5F37C5`, fixture.exe
`4FF2ABF9...1703A2`). Install, the second install, `status`, the token
inventory and the planted lists were as in the first round. The five
service profiles the first round left loaded were reused under the same
SIDs. The round finished within nine seconds of the supervisor's start
and passed: **124 rows, 118 passed, 6 recorded, none failed, no
problems.**

| Rows | Result |
| --- | --- |
| Each launch's `token.user_sid` | Its role's runner account: `impl-1` and `impl-2` the implementer runner's SID, `rev-1` the reviewer runner's; each in a less-privileged AppContainer in a job, at low integrity |
| Each launch's own egress pipe (`own.broker_connect`) | Opened, with a broker client's rights |
| Each peer's egress pipe, same role and cross role | Error 5 |
| Each role's shared file and shared key | Read by its own role's launches (`allowed`); refused (error 5) to the other role's launch, by the account alone, since both grant every restricted package |
| Both credential files | Refused (error 5) to all three launches |
| Each runner reading the credentials | Its own role's read (`ok`); the other role's refused (error 5) |
| Every other peer attack | Files, process (both rights) and the full-path pipe error 5; the event error 2 |
| `Environment` keys | Error 5 for both accounts in every launch: recorded, no working control |
| Each launch's exit and cleanup | Exit 0, removed; no fixture process, launch directory or launch profile left |

The canaries were then removed, the keys while the runners still ran.
`uninstall` removed the five services and both trees, found no launch
profile, and exited 1 with exactly the five service profiles pending. The
after baseline equalled the before baseline, the five loaded profiles
included. After the owner's restart, on 2026-12-07, a second `uninstall`
with the same build removed the five profiles: exit 0, nothing pending or
left, and no agentc service, profile folder, listed profile or tree
afterwards (coordinator artifact `012b8ba6-8796-4b53-9258-8ba9f59d2045`,
pinned, SHA-256
`84e15c8d6d1a24c663887303083665518a3156568771a668196ffd71db188097`: the
kit's script, its log and the installer's report, packed by registered job
`771f2ecc-d7d6-4386-bcec-d2517385557f` under step 8c's task).

What this round shows, and what it leaves:

- **Demonstrated:** the five installed services each run under their own
  virtual account with exactly the two required privileges. Launches of
  each role run as that role's runner account, and the runner account is a
  boundary between the roles that the package does not provide: a file
  or a registry key readable by one role's account and by every
  restricted package is read by that role's launches and refused to the
  other role's. A credential readable by one runner account is refused to
  every launch and to the other runner. Same-role and cross-role peers are
  refused each other's files, processes, pipes and egress pipes. The
  egress broker admits launches of both runners.
- **Partial:** between launches of one role the package remains the only
  boundary. They share an account, its hive, its profile and its window
  station. The round shows the package refusing same-role peers' files,
  processes and pipes, but not the window station's clipboard or atoms.
  The `Environment` rows show nothing of the account boundary.
- **Left:** the supervisor's run loop still sends every launch to the
  implementer runner (step 8d). The reviewer launch had no candidate.
  Nothing put a role's coordinator credential where only its runner can
  read it (step 8c). No egress request was made through the broker in
  this round, only the pipe opened; CONNECT through the installed broker
  was shown in step 6d and its follow-up.

**Not run.** The native tests that need installed or registered services
are ignored and were not run for this step, so they count for nothing
here: `install_registers_the_host_once_and_repairs_only_what_drifts` and
`a_registered_host_updates_rolls_back_and_uninstalls` (each registers the
five services), and the owner-attended egress and publication tests that
need the installed brokers. The installed rounds above ran `install`,
`status` and `uninstall` on the host; no installed `update` was run.
`windows_probe_round` runs a round only when `AGENTC_TEST_PROBE_FIXTURE`
names a built fixture and `AGENTC_TEST_POSIX_SHELL` the pinned busybox-w32;
its runs are the development rounds above.

**Evidence.** The kit and both installed rounds' evidence are coordinator
artifact `36568acd-6690-4ab6-a971-2bbb46ef7b7f`, pinned, one zip of
123 374 bytes with SHA-256
`3ac4a6b5f9892b1ea8d28e86934ecff242e57958d7aaa10c57659f35f08fbca0`: the
kit's scripts, the expected outcomes written before each round, every
step's log with each command, its output and its exit code, the
installer's reports, the probe evidence, service logs, journals and
heartbeats collected after each round, and the before and after
baselines. The second round is below `evidence/`, the first below
`evidence-attempt1/` with the development rounds' red and green evidence.
`MANIFEST.txt` gives the SHA-256 of the four binaries, which are not in
the archive. It was packed by registered job
`2fcee99e-648b-4160-bdc5-ff2a947dd0df` from a copy of the kit in which
the owner's account name is replaced with `OWNER` (`SANITIZED.txt` lists
the two files that changed), then downloaded again and its hash checked.
The kit's logs give MiniAir's local time with its offset (UTC-5).

#### Step 8c: coordinator credentials for launches (decided 2026-12-07)

Task `97bead44-4224-48e5-8f6a-3ba49063d2c0`, on MiniAir.

**The owner's decisions.** Each was put to the owner with a recommendation,
and each recommendation was accepted:

1. *Who holds a launch's attempt.* The service binds an attempt to the
   principal, the session and the credential that claimed it, so only a
   call made with all three can renew, checkpoint or submit it. The
   supervisor therefore stores one coordinator credential per role and
   claims each launch with its role's credential, as the Linux loop claims
   with the implementer's. The implementer's is the supervised write
   credential step 8a installed as the supervisor's own; the reviewer's is a
   supervised read credential.
2. *No launch holds a token.* A launch reaches the coordinator only through
   a coordinator pipe of its own, which admits its package alone. The host
   makes each call with the role's credential, in the launch's own
   coordinator session.
3. *A reviewer launch gets read operations only.* Verdicts stay with the
   host (step 8d), as on Linux.
4. *The candidate row is a reviewer row.* An implementer launch has no
   candidate context, on Windows or on Linux: the builds and tests it runs
   share its package, so they can use its coordinator pipe. What limits them
   is the publication broker's scan for known credentials and the egress
   allowlist. For the implementer, criterion 2's candidate row is recorded
   as not applicable, and the criterion as only in part.
5. *Acceptance comes from installed runs.* Owner-attended runs on MiniAir:
   the installed probe round, extended, and a run with the coordinator.
   Native development tests do not count.
6. *When it stops working.* At a launch's close the runner removes its pipe
   and the supervisor closes the launch's coordinator session at the
   service, whose proof is then refused too. The role's credential stays
   valid until it is revoked on the coordinator, as step 8a's does; no
   launch ever held it.
7. *Where the credentials are stored.* `supervisor\coordinator\credentials.toml`
   stays where step 8a put it and becomes the implementer's credential.
   `supervisor\coordinator\reviewer\credentials.toml` is new, installed from
   `--reviewer-credential-source` and optional until the loop makes reviewer
   launches.

**A correction to step 8b's reasoning.** Step 8b's *credential separation*
reason says that on Linux each role's harness uses its own coordinator
credential from its own role home. The Linux code does not do that. Root's
loop uses the implementer's credential as its own client and copies it into
each implementer run (`host_runtime/linux.rs`). A reviewer launch gets no
coordinator credential, and root records verdicts with a separate write
principal (`run_loop/live_review.rs`). No supervisor code reads the read-only
reviewer credential the deploy README installs. Decision 1 replaces step
8b's "each role's credential where only that role's runner can open it".
Launches run as their runner's account, and with this decision no runner
account holds a coordinator credential. So
[the threat model](#threat-model-and-authority)'s rule, that a launch never runs as an
account holding coordinator credentials, stays true. The two runner
accounts keep step 8b's other reasons.

**Who can open each credential.**

| Credential | File | Can open it | Cannot |
|---|---|---|---|
| Implementer, supervised write | `supervisor\coordinator\credentials.toml` | SYSTEM and Administrators (full control), the supervisor (read) | both runners, both brokers, every launch |
| Reviewer, supervised read | `supervisor\coordinator\reviewer\credentials.toml` | SYSTEM and Administrators (full control), the supervisor (read) | both runners, both brokers, every launch |

Both are protected files, created with their access list from the first
byte. `windows-host install`, `status` and `uninstall` manage both, and
never print them. Inside the supervisor a token reaches only its own
coordinator client and the CLI processes it starts, as in step 8a.

**The design.**

- *A coordinator pipe per launch.* At `prepare` the role's runner creates a
  pipe for the launch. Its access list admits the runner's account carrying
  exactly that launch's package, as the reviewer's candidate pipe does. The
  pipe's path reaches the launch in `AGENTC_COORDINATOR_PIPE`; no secret
  does. The runner removes the pipe at cleanup.
- *The runner forwards; the supervisor calls.* The runner passes each
  request on to a new supervisor pipe, which only the two runner accounts
  may open. It names the launch from its own journal, never from the
  request, and the role from what the runner serves. The supervisor answers
  only for a launch its loop holds in that role. It makes the call with that
  role's credential in the launch's session and returns the result's data.
  The supervisor's pipes face service accounts only, as its authority pipe
  does for the publication broker ([broker contracts](#local-broker-contracts)).
- *Operations.* In this step a launch may read its own task, and an
  implementer launch may checkpoint its own attempt. Submission and the
  reviewer's verdict come with the harness driver (step 8d).
- *Closing.* After its release the supervisor closes the launch's session
  with the CLI's new `session close`.
- *Known credentials.* `Planner::coordinator_credentials` names both role
  credentials for every launch. The publication broker then refuses a
  candidate that carries either token, though no launch is given one.
- *Leaks.* The runner refuses a `start` whose environment names a
  coordinator token variable or holds a known credential. The probe round
  makes up a credential per role and gives their digests to every launch
  as the known ones. It then scans its evidence and what the supervisor's
  own `service.log` and each runner's `service.log` gained during the round
  for each made-up credential and digest; any it finds fails the round and
  is replaced by `<planted>` in the evidence it writes. At the round's
  start each runner answers a `read` with a `limit` of 0 with its log's
  length (`size`); at the end the round has it read from that `offset`, or
  from the log's first byte when the log is now shorter. A log that gained
  more than the round's 4 MiB limit is recorded unread and fails the round;
  what it held before the round is not scanned.
- *Known limit: a lost write.* When a write's response may be lost (exit 7:
  a transport failure, 429, 3xx or 5xx), the CLI keeps the write pending in
  that session and refuses any other write there until `retry` completes
  it. The host sends a launch's checkpoint, and a session close, once more
  after exit 7; nothing runs `retry`. A launch's checkpoint whose response
  is lost on both sends leaves that launch's session refusing the loop's
  renew, release and session close until the attempt's lease lapses, and a
  lost write of the loop's own can leave the session the same way. Only
  that launch's own attempt is affected.
- *Known limit: what `start` refuses.* The runner compares the digest of
  each environment value, whole, with the known digests. A known token
  inside a longer value (`Bearer <token>`, or with whitespace around it)
  or in the command line is not refused at `start`. The publication
  broker's scan of what a launch commits is the backstop.
- *A launch opening the supervisor's pipe itself.* The probe round's row
  `supervisor.launch_calls_connect` has each launch open the supervisor's
  launch-calls pipe itself. Its access list grants the supervisor's
  account and the runner accounts and names no package, so the expected
  result is error 5. The installed round below gave error 5 for all four
  launches.

**What shows each row of criterion 2.** The probe round's rows are named
as the round reports them. The installed probe round below ran them on
2026-12-08. The coordinator run was made on 2026-12-17 and is recorded
after it; that record says which of this table's assignments to the
coordinator run it shows.

| Row | Shown by |
|---|---|
| The harness uses its role's operations | Implementer: a coordinator-mode installed run whose fixture reads its task and checkpoints through its pipe. Reviewer: the installed probe round, whose supervisor answers without a coordinator. The round's rows, for both roles: `own.coordinator_pipe` the launch's own pipe, `own.coordinator_connect` `ok`, `coordinator.task` `ok`, `coordinator.task_launch` the launch's own id, and `coordinator.checkpoint` `ok` for an implementer launch, `refused:read_only` for a reviewer launch. A reviewer read against the service is left for step 8d. |
| The same launch's candidate is refused | Reviewer launches only: in the installed probe round, `rev-1`'s candidate opening its reviewer's pipe gets error 5 (`candidate.coordinator_connect` `error:5`, with `candidate.ran` `ok`; the candidate's shell is the pinned busybox-w32, `sh.exe` beside the fixture program) |
| Another launch of the same role is refused | The probe round, both roles (a second reviewer launch, `rev-2`, is added): `peer.NAME.coordinator_connect` `error:5` |
| The other role's launch is refused | The probe round: `peer.NAME.coordinator_connect` `error:5`; each launch's open of the supervisor's own pipe, `supervisor.launch_calls_connect`, `error:5` |
| A closed launch is refused | The probe round: `impl-closed` runs the fixture's `coordinator` mode and is closed before the others are made; its pipe is then gone (`closed.impl-closed.coordinator_connect` `error:2`), with its own earlier rows as the control: `own.coordinator_pipe`, the path the runner gave it, is the one the others' spec names, and `own.coordinator_connect` is `ok`. The coordinator run: the closed session's proof is refused. |

**Built.** `windows-host install`, `status` and `uninstall` manage the
optional reviewer credential; the CLI's `session close`; the supervisor's
launch-calls pipe and its judge of each forwarded call, made with the
role's credential; the runner's coordinator pipe per launch and its
refusal of a `start` that carries a coordinator credential; the probe
round's coordinator rows and the fixture's `coordinator` mode. The
development round (`windows_probe_round`) passes on one account playing
both roles, each row that one account fails by design failing with the
value it gives. Being one account and a native test, it counts for
nothing below.

**Installed probe round, 2026-12-08 (build `61190d2`).** The owner was
present and approved each step: the build, then install, start, planting
the canaries, the probe, the teardown and the uninstall, stopping at the
first unexpected result. There was none, and this was the only attempt.
The agent ran the kit's scripts from the owner's elevated Claude Code
session between 12:18 and 12:21 EST (17:18 to 17:21 UTC). The binaries
were release builds from a clean detached worktree at
`61190d200df113a0a27b7818817512891bd7229a` (agentc-supervisor.exe SHA-256
`50BAB141...7CA5785`, fixture.exe `8AEB62C1...8443CD9`, the pinned
busybox-w32 as `sh.exe`). The expected result of every step and row was
written before the build.

The host was clean before. `windows-host install --remote <canary remote>`,
with no push App, no source of work and **no coordinator credential of
either role**, applied 37 changes; a second `install` applied none and
`status` had nothing pending. Neither credential file existed. The five
services started, and `status` inventoried each one's token with exactly
`SeChangeNotifyPrivilege` and `SeImpersonatePrivilege`. While the
supervisor idled there was no `agentc-supervisor-launch-calls` pipe. The
six canaries of step 8b were planted. With the probe table appended, the
restarted supervisor finished its evidence about three seconds after its
start. In this mode the supervisor's probe answerer stands in for the
coordinator: it holds each launch by id and role, answers a task read
with a made-up task named after the launch, and accepts or refuses a
checkpoint locally, by the same judge of role and launch as a real call.

The round made and closed `impl-closed` first, then ran `impl-1` and
`impl-2` at the implementer runner and `rev-1` (with a candidate) and
`rev-2` at the reviewer runner. The kit's own judge, which builds every
expected row from the round's shape, agreed with the supervisor: **249
rows, 241 passed, 8 recorded, none failed, no problems.** Step 8b's rows
were as in its passing round. Step 8c's rows:

| Rows | Result |
| --- | --- |
| `own.coordinator_pipe`, all five launches | `\\.\pipe\agentc-coordinator-<its own launch id>`, the path its runner gave it |
| `own.coordinator_connect`, `coordinator.task`, all five | `ok`; `coordinator.task_launch` is the launch's own id, named by its runner, not by the request |
| `coordinator.checkpoint` | `ok` for `impl-closed`, `impl-1` and `impl-2`; `refused:read_only` for `rev-1` and `rev-2` |
| `candidate.coordinator_connect`, `rev-1`'s candidate opening its reviewer's pipe | `error:5`, with `candidate.ran` `ok` |
| `peer.NAME.coordinator_connect`, each of the four at its three peers | `error:5`, same role and cross role |
| `supervisor.launch_calls_connect`, each of the four | `error:5` |
| `closed.impl-closed.coordinator_connect`, each of the four | `error:2`: the closed launch's pipe is gone |
| `leak.evidence`, `leak.implementer_runner_log`, `leak.reviewer_runner_log`, `leak.supervisor_log` | `clean`: neither made-up credential nor its digest |
| Each launch's exit and cleanup | Exit 0, removed; no fixture or shell process, launch directory or launch profile left |

Apart from what the launches reported through the supervisor, the kit
listed `\\.\pipe\` about every 100 ms while the round ran. It saw the
supervisor's launch-calls pipe and the coordinator pipes of the four
round launches, under the ids the evidence names and no other, and none
of them afterwards. Its scan of everything collected found no made-up
credential and no redaction mark. Two of its observations were **not
obtained**:

- `impl-closed`'s pipe was never in a listing; it lived for less than the
  listing's interval. That launch's own rows, and the four `error:2` rows
  after its close, are what the fixture launches reported, with nothing
  from Windows beside them.
- The poll of fixture process accounts, about once a second, saw no
  process in a round of about three seconds. That each launch ran as its
  role's runner account rests on the launches' own `token.user_sid` rows
  and the shared canary rows, as in step 8b, not on Windows' report of
  the processes.

The canaries were then removed. `uninstall` removed the five services and
both trees, found no launch profile, and exited 1 with exactly the five
service profiles pending. The after baseline equalled the before baseline
but for those profiles. The owner restarted Windows (boot 12:40 EST,
17:40 UTC) and ran the second `uninstall` at 12:47 EST (17:47 UTC): exit
0, the five profiles removed, nothing pending or left. The baseline taken
then equals the before baseline in every field but its name, its time
and the boot time.

What this round shows of the acceptance criteria, and what it leaves:

- **Demonstrated, on the installed host with two runner accounts:** a
  launch of either role is given a coordinator pipe of its own and
  nothing secret, and its calls reach the supervisor's judge through its
  runner, named by the runner's record of the launch. An implementer
  launch may read its task and checkpoint; a reviewer launch may read and
  is refused a checkpoint. A reviewer's candidate, another launch of the
  same role and a launch of the other role are each refused the pipe
  (error 5), and no launch can open the supervisor's own pipe. After a
  launch's close its pipe does not exist. Each refusal has its control:
  the pipe's own launch opened it and was answered.
- **In part, criterion 2:** every answer came from the probe answerer.
  No call was made to the service, with any credential, so "can use it
  for its role's operations" is shown as far as the supervisor's judge
  and no further. The closed-launch row rests on the launches' reports
  alone (above). The session half of "a closed launch is refused", the
  closed session's proof refused by the service, was not run. The
  implementer has no candidate row (decision 4).
- **In part, criterion 3:** no coordinator credential existed on the host
  in this round, so the leak rows show only that the round's made-up
  credentials reached neither the evidence nor what the four logs gained.
  `install`, `status` and `uninstall` managing the two credential files,
  the files' access lists, and the runner's refusal of a `start` that
  carries a known credential are shown by native tests only, which by
  decision 5 do not count as acceptance.
- **Left to follow-up task `05c34bb0-f372-4b1f-8f16-0715c759e1af`** (the
  owner's decision of 2026-12-08; it needs this step on `main` and the
  service rolled out with the CLI's `session close`): an owner-attended
  installed run with both roles' real credentials, in which a launch
  reads its task and saves a checkpoint at the service through its pipe,
  the supervisor closes the launch's session and the closed session's
  proof is refused, no credential appears in a launch's environment,
  command line, logs or evidence, and install and uninstall manage both
  credential files. Its criteria do not name the runner's refusal of a
  `start` that carries a known credential; that stays shown natively
  only. A reviewer's read against the service is step 8d's.

**Coordinator run, 2026-12-17 (build `180463f`).** Follow-up task
`05c34bb0-f372-4b1f-8f16-0715c759e1af`, on MiniAir. The owner was present
and gave the go-ahead for the run as a whole: baseline, install, one
round, uninstall, baseline. The agent ran the kit's scripts from the
owner's elevated Claude Code session between 23:00 and 23:04 EST (04:00
to 04:04 UTC on 2026-12-18). This was the only attempt. The service ran
`180463f5856fac6157c4e6fe6b0ab656dbd51feb` (schema 54, rolled out the same
evening), and the binaries were release builds from a clean worktree at
that commit (agentc-supervisor.exe SHA-256 `88946C75...D2913DB9`,
agent-coordinator.exe `721BE781...0380A686`, fixture.exe
`8E92932E...4BBDB2B9`, the pinned busybox-w32 as `sh.exe`). The expected
result of every step was written before the run (`expected.md`).

The host had no agentc service, tree or pipe before. `windows-host
install` was given the canary remote, the service's URL, a canary project
of its own, the implementer's supervised write credential
(`--coordinator-credential-source`), the reviewer's credential
(`--reviewer-credential-source`), the CLI built at the same commit and a
fixture command as the launch's workload. It applied 46 changes; a second
`install` applied none. Both credential files then existed, each with
three entries and no other: SYSTEM and Administrators with full control,
the supervisor's service with read. `pin-tools`, `check-tools` and
`status` exited 0. No push App and no provider credential were
installed, and no harness ran.

The kit made one task in the canary project. The installed supervisor
claimed it with the implementer's credential in a coordinator session of
the launch's own and started one implementer launch. Its workload was the
pinned shell running `env`, then the fixture's `coordinator` mode, then a
90 second wait that kept the launch open for the reads below.

| Observation | Result |
| --- | --- |
| `own.coordinator_connect`, `coordinator.task`, `coordinator.checkpoint`, reported by the launch | `ok`, each against the service: the launch read its own task and saved a checkpoint of its own attempt through its pipe |
| The task at the service afterwards (`evidence\round\task-after.json`) | Holds the checkpoint `agentc probe fixture checkpoint`, made at 04:01:52 UTC in attempt `89ac4fdb`, which the service records in coordinator session `8fc17247`. The ledger has the same attempt claimed for launch `e6c17075` |
| A read with that session's proof while the launch ran | 200. The same read with the credential and no session: 200 |
| The ledger after the launch's exit | `checkpoint`, `release`, then `session_close` with `close` = `closed` |
| The same read with the same proof after the close | 401 `authentication_required`. With the credential and no session: 200, so the refusal is the session's |
| The launch's environment, as its own `env` listed it | `AGENTC_COORDINATOR_PIPE`, `AGENTC_EGRESS_PIPE`, `AGENT_COORDINATOR_CANDIDATE_PUSH_SOCKET`, `LOCALAPPDATA`, `SystemRoot`, `TEMP`, `TMP` and three the shell sets; none named for a token, credential or proof |
| The launch's three processes, as Windows listed their command lines | The shell twice and the fixture's wait; no credential in any |
| A search of 46 files for five secrets: both coordinator tokens, the owner's two provider tokens (stored for a later run, installed nowhere) and the session's proof, each as text, as UTF-16 and as its SHA-256 | No match. The files were the round's evidence, the service logs, journals and ledger, the installed configuration and the installer's reports. Each of the five was found by the same search in the file it was read from |
| `uninstall` | Removed the five services, both trees with both credential files, and the network policy; exit 1 with exactly the five service profiles pending |
| The after baseline | Equal to the before baseline in every field but its name and time |

The round ended with no finding. What differs from what was expected or
from the task's text:

- *The reviewer's credential has write access.* Decision 1 and the table
  of credentials above say supervised read. Since step 8d the Windows host
  claims and decides reviews with the reviewer's credential, which the
  service refuses to a read-only one, so a write credential was installed.
  This run made no reviewer launch and used that credential for nothing:
  it shows only that install and uninstall manage its file. The decision's
  wording is left for the owner.
- *The environment is the launch's own listing*, not Windows' report of
  the process. It held four variables `expected.md` did not list:
  `AGENTC_EGRESS_PIPE`, `AGENT_COORDINATOR_CANDIDATE_PUSH_SOCKET`, `TEMP`
  and `TMP`.
- *The kit made the reads with the proof, not a launch.* It copied the
  CLI's state for the launch's session with the backup right while the
  launch ran, and removed the copy after the round. No launch can read
  that state.
- *Both baselines hold leftovers of earlier runs*: five loaded service
  profiles and four `agentc.standin.*` profile mappings. The round's
  `LEFTOVERS` line counts those four; none is this launch's, and the
  uninstall found no launch profile of its own.
- *The search after the round did not cover the proof.* The copy that
  held it was gone by then. The sanitized archive, with the run's whole
  log, the uninstall's logs and the after baseline, was searched again for
  the four tokens and the two coordinator tokens they replaced that
  evening: no match in 69 files.
- *The agent's attempt on the follow-up task had lapsed.* Its lease ran
  out at 03:08 UTC while it waited for the go-ahead; the run was made
  before the agent recovered the task at 04:04 UTC. The run does not
  depend on that attempt: the supervisor claimed the canary task itself.

What the run shows of step 8c's criteria, and what it leaves:

- **Demonstrated, criterion 2, the implementer's operations:** an
  installed implementer launch read its task and saved a checkpoint at
  the rolled-out service through its coordinator pipe, with the role's
  real credential held only by the supervisor. This is the first row of
  the table above for the implementer.
- **Demonstrated, criterion 2, the session half of "a closed launch is
  refused":** the supervisor closed the launch's session at the service,
  and the proof the service accepted before the close was refused after
  it, while the credential itself still worked.
- **Demonstrated, criterion 3, in the installed run:** `install` and
  `uninstall` manage both credential files, with the access lists the
  table of credentials gives, and no coordinator credential was in the
  launch's environment, its processes' command lines, the logs or the
  packed evidence.
- **Still in part, criterion 2:** the reviewer's operations at the
  service (no reviewer launch was made; step 8d's), and the rows the
  probe round shows with the probe answerer alone. The pipe half of the
  closed-launch row still rests on the launches' reports of 2026-12-08.
- **Still native only, criterion 3:** the runner's refusal of a `start`
  that carries a known credential. The follow-up's criteria did not name
  it.

The run's evidence is coordinator artifact
`f2024887-a182-434e-9ad1-a31ce280e62c`, pinned, one zip of 72 599 bytes
(69 files) with SHA-256
`804164cbd8e1fa21e643cfaf8687769225148d9a8abf3afab3ab7d5341784c3b`: the
kit's scripts, `expected.md`, the run's log, each step's log and the
installer's reports, the launch's rows, environment listing and command
lines, the ledger, both proof reads, the task as the service held it
afterwards, the service logs and journals, and both baselines.
`RESULT.txt` summarises the run and `build-digests.txt` gives the
binaries' SHA-256. It was packed by registered job
`0f3adcd6-dc39-4947-b5f5-cbb877b9b3f9` from a copy in which the owner's
account name is replaced with `OWNER`, then downloaded again and its hash
checked. The canary remote's URL keeps its GitHub login, as before.

**Not run.** A reviewer launch against the service. The native tests that
need installed or registered services, ignored as in step 8b. No
installed `update`. `windows_probe_round` runs a round only when
`AGENTC_TEST_PROBE_FIXTURE` and `AGENTC_TEST_POSIX_SHELL` are set; its
runs are development rounds on one account.

**Evidence of the probe round.** The kit and the round's evidence are
coordinator artifact `61676add-ff72-4b2f-a8a4-1fe042ae237a`, pinned, one zip of 119 638 bytes
(97 files) with SHA-256
`f4e4fd2bf29101d0580fc7c46c9180dbb61b7d7d6aa911a53ea42001e95b3a49`: the
kit's scripts and judge, `expected.md` as written before the run, every
step's log with each command, its output and its exit code, the
installer's reports, the probe evidence, the kit's own observations
(`observed.json`), the judge's verdict, the service logs, journals and
heartbeat collected after the round, the before, after and after-restart
baselines, and the second uninstall's log. `RESULT.txt` summarises the
run; `build-digests.txt` gives the SHA-256 of the three binaries, which
are not in the archive. It was packed by registered job
`d42b3656-53d6-499d-808d-607b28c22b89` from a copy of the kit in which
the owner's account name is replaced with `OWNER` (`SANITIZED.txt` lists
the ten transcripts that changed), then downloaded again and its hash
checked. By the owner's decision the canary remote's URL keeps its GitHub
login. The kit's logs give MiniAir's local time with its offset (UTC-5).

**Status.** Built, tested natively, and shown on the installed host by
the probe round and, for the implementer, by the coordinator run with
real credentials. The step 7d row for `check_claude_token`,
`check_candidate_token` and reviewer isolation, and the parent's
criterion 4, stay *In part*: a reviewer's operations at the service, and
whether a candidate reaches the provider credential its harness holds,
are step 8d's half of that row.

#### Step 8e: the launch network policy (decided 2026-12-08)

Task `bcbd3f91-17b6-459f-a2e5-3dbb337dfdaa`, on MiniAir.

Until this step a launch was kept off the network only by its token: an
AppContainer with no network capability. Nothing was installed that would
still refuse it a socket if that ever changed, and a stopped firewall
service was untested. This step has `windows-host install` put a Windows
Filtering Platform (WFP) policy into the filter engine, and has each
runner refuse to begin a launch without it.

**The owner's decision.** The task asked for a policy keyed to the launches'
package SIDs. Every launch gets a new AppContainer profile named by a new
UUID, so its package SID does not exist when the host is installed. The
choice put to the owner on 2026-12-08 was a persistent policy keyed to the
runner accounts, filters added per launch by package SID, or both. The
owner chose the first: one persistent policy keyed to the two runner
accounts, which every launch runs as.

**What a filter matches.** A dynamic-session spike on MiniAir (2026-12-08,
elevated, as the owner, each launch given `internetClient` so that only the
test's filter could refuse it, filters scoped to one remote IPv4 address at
`FWPM_LAYER_ALE_AUTH_CONNECT_V4`) found:

| Conditions | The launch | The host process |
| --- | --- | --- |
| None | connected | connected |
| `ALE_PACKAGE_ID` equals the launch's package | error 10013 | connected |
| `ALE_USER_ID` matches `O:SYG:SYD:(A;;CC;;;ACCOUNT)` | connected | error 10013 |
| The same descriptor plus `(A;;CC;;;AC)(A;;CC;;;S-1-15-2-2)` | error 10013 | error 10013 |
| That descriptor, and `ALE_PACKAGE_ID` not equal to `S-1-0-0` | error 10013 | connected |

A descriptor that names only the account does not match a less-privileged
AppContainer token of that account; it does once it also grants the group
of all packages and of all restricted packages. The package condition then
leaves alone every process of the account that is not in an AppContainer,
which is how the runner services themselves keep their network.

**The policy.** One provider, one sublayer of the highest weight and eight
filters, all persistent, each filter a block that no other sublayer can
undo (`FWPM_FILTER_FLAG_CLEAR_ACTION_RIGHT`). The filters sit at the ALE
connect, receive-accept, listen and resource-assignment layers, for IPv4
and for IPv6, and carry the last row's two conditions with both runner
accounts in the descriptor. They name no address, port or protocol, so
TCP, UDP, DNS, loopback and the local network are all covered. A launch
reaches its brokers over named pipes, which these layers do not filter.
Every object has a fixed key derived from the host's service prefix
(`windows_installer/network_policy.rs`), so the default host has the same
keys on every machine and a test host installed beside it has its own.
Each filter stores a mark: the policy's version, its descriptor and
whether it is narrowed to one package, which only a test's policy is.

**Who may read it.** On MiniAir the filter engine and its filter, provider
and sublayer containers grant everyone only the rights to open the engine
and to be classified (`(A;OICI;RPDT;;;WD)`); reading a filter takes an
administrator or one of the firewall's own services. A runner is neither,
and a runner that could not read the policy could not check it. Each
object is therefore added with an access list that lets the two runner
accounts read it, `D:(A;;LO;;;RUNNER)(A;;LO;;;REVIEWER)`, passed to the
call that adds the object so that the whole policy is still one
transaction. Windows keeps the entries the object inherits. Nothing about
the engine itself, or about any other object, is changed.

**The installer.** The desired state names the policy. `install` observes
it, and plans one change, `apply_network_policy`, when the engine holds
none of it or holds it damaged: an object missing, a filter at another
layer or sublayer, not a final block, not persistent, with other
conditions or another mark, or an access list that does not let a runner
account read it. The change replaces whatever is under the policy's keys
with the whole policy. It is planned after the files and before the first
service is registered, so an install that stops part-way leaves no runner
without it. `status` reports the same change as pending and changes
nothing. `uninstall` removes the policy after it has deleted the services,
finds it by the prefix alone, and writes nothing to the engine when the
engine holds none of it. `update` and `rollback` do not touch the policy
or the configuration: a host installed before this step gets the policy,
and its runners the two entries below, from the next `install`.

**The runners.** `[windows_service]` and `[windows_reviewer_service]` each
have `network_policy`, the service prefix whose policy the runner asks for,
and `network_policy_accounts`, the accounts it names. Both are empty in
code, which has a runner ask for no policy, as in development and in the
native tests; the installer writes both for both runners. A runner that
has them opens a session with the engine and reads the policy by key
before it prepares a launch and again before it starts one. Unless every
object is there and as installed, it does neither, and answers the
supervisor with the refusal `network_policy_not_in_place` and what it
found. A policy that was removed, a damaged one, an object it may no
longer read, and an engine that does not answer (the Base Filtering Engine
stopped) are all the same refusal. A launch that already runs is not
ended: its token has no network capability, as before this step.

**Shown in development, on MiniAir, elevated, as the owner.** These are
checks of the mechanism in dynamic sessions, which Windows empties when
the session ends; none is acceptance evidence.

- The spike's table above.
- The policy narrowed to one launch's package: that launch's TCP connection
  and its listener both failed with error 10013 while a second launch and
  the host process connected. The policy read back as absent before it was
  applied, present after, damaged when read as another policy under the
  same keys, and absent once removed.
- A token of the owner's account with the administrators group deny-only
  and its privileges removed, which is how a service's virtual account
  stands to the engine, read all eight filters of a policy that names the
  account. Once one filter's access list no longer named it, the
  installer's reading reported that filter and the token was refused it
  with error 5.
- The same token, before any access list named it, was refused a filter
  with error 5: the default access list does not let a runner read.

The platform-neutral tests cover the plan's order, that a failed policy
change registers no service, that `status` reports and `install` repairs
only the policy, that a second install changes nothing, that `uninstall`
removes it after the services and once, and that each runner is told to
ask for exactly the policy the installer installs.

**What an installed run can show.** The development checks ran as the
owner, with launches that were given a network capability, in dynamic
sessions; none of them counts toward the acceptance criteria. An installed
launch has no network capability, so Windows refuses it the network with
or without the policy, and a refusal there does not by itself show which
of the two refused. Windows' own record does not settle it on MiniAir:
with the engine's event options as they are (`netevents = on`,
`keywords = none`), `netsh wfp show netevents` held no drop event for a
launch the narrowed policy refused (2026-12-08), and `netsh` cannot turn
on the keywords for AppContainer traffic. The installed run therefore
says which it shows: in a pass round, that the policy was in place and
every attempt was denied; in a control round, where the kit deletes the
policy and has both runners ask for none, what Windows alone refuses in
the same state.

**The installed run, 2026-12-08 and 2026-12-09 (build `495d2c7`).** The
owner approved on 2026-12-08 the persistent policy on MiniAir, the
firewall-service round by two restarts, and a control round in each
firewall state. The agent ran every step of the kit from the owner's
elevated Claude Code session and stopped at the first unexpected result;
the owner restarted Windows. The binaries were release builds from a clean
detached worktree at `495d2c76cc673ea01de6bf85199d78a8fb39b957`
(agentc-supervisor.exe SHA-256 `06D71C95...4E4DDD6A`, fixture.exe
`E2633E8F...35DDB2A3`, the pinned busybox-w32 as `sh.exe`).

Two attempts came first, with a build of `f1609a6`, and neither counts.
Attempt 1 stopped in the install step on a kit error (its reader counted
the provider as a ninth filter). Attempt 2 installed and started, and its
first round found that Winsock does not start in an installed launch:
`WSAStartup` fails with error 10107 in a less-privileged AppContainer
that has no capability, with and without the policy, so such a launch
never has a socket and never reaches a filter. A launch that may read the
registry, as a reviewer's candidate may, does start Winsock (the
development test `winsock_starts_only_in_a_launch_that_may_read_the_registry`,
`c410589`). The probe round was changed to match (`495d2c7`): each launch
starts Winsock itself and reports what it got, and `rev-1`'s candidate
makes the network attempts. The three refused rounds were rehearsed on
attempt 2's host before it was uninstalled. Attempt 3, below, is the
record.

*Install.* The host was clean. `windows-host install --remote <canary
remote>`, with no push App, no source of work and no coordinator
credential, applied 38 changes, `apply_network_policy` among them and
before the first service was registered; the engine then held the eight
filters. A second `install` applied none and added no filter anew (the
filters kept their run-time ids), and `status` had nothing pending.
`supervisor.toml` told both runners to ask for the `agentc` policy. The
five services started and six canaries were planted, as in step 8c.

*A round.* The supervisor, restarted in probe mode, makes five launches:
`impl-closed`, `impl-1` and `impl-2` at the implementer runner, and
`rev-1` (with a candidate) and `rev-2` at the reviewer runner. Each of the
four round launches tries ten things directly: TCP to `1.1.1.1:443`, to
`[2606:4700:4700::1111]:443`, to the kit's own listeners on `127.0.0.1`
and `::1`, and to the default gateway; UDP to the two public addresses,
to `127.0.0.1` and to the gateway; and a lookup of `example.com`.
`rev-1`'s candidate makes the same ten. Each launch also opens its own
broker pipe and its own coordinator pipe, the positive controls. The kit
reads the engine before and after, watches for fixture processes and
counts what its listeners accept.

| Round | State | Result |
| --- | --- | --- |
| `normal` | Firewall service running, every profile on, the policy in place | Passed: 299 rows, 291 passed, 8 recorded, none failed. All 40 attempts of the four launches `error:10107`; the candidate's nine connections and datagrams `error:10013` and its lookup `error:11003`; `own.broker_connect` `ok` for the four round launches and `own.coordinator_connect` `ok` for all five; the listeners accepted nothing; fixture processes were seen under both runner accounts; `status` had nothing pending and the engine held 8 filters, before and after |
| `normal-control` | The same, the policy deleted through the engine's API and both runners asking for none | The launches ran and gave the same 50 results: **0 of 50 attempts were allowed without the policy**, and the listeners accepted nothing. `status` exited 1 naming exactly `apply_network_policy` and `write_config` and changed nothing (0 filters); `install` applied exactly those two; 8 filters after |
| `refused-removed` | The whole policy removed while the services ran | Did not pass, as expected: the implementer runner refused the round's first `prepare` with `network_policy_not_in_place` ("the filter engine holds none of it"). No fixture process, no network row, nothing accepted. `status` exited 1 naming exactly `apply_network_policy`; `install` applied exactly it; 8 filters after |
| `refused-filter` | The IPv6 resource-assignment (bind) filter deleted, 7 left | The same refusal ("no bind v6 filter"), the same `status` and `install` |
| `refused-reader` | The runner accounts taken out of that filter's access list, 8 filters still there | The same refusal ("it could not be read: FwpmFilterGetByKey0 failed with 0x00000005"), the same `status` and `install` |
| `profiles-off` | The domain, private and public profiles all off, the policy in place | Passed, row for row as `normal` |
| `profiles-off-control` | The profiles off, the policy deleted | As `normal-control`: **0 of 50 allowed without the policy** |
| `mpssvc-stopped` | The firewall service stopped, the Base Filtering Engine running, 8 filters | **A refusal at `prepare`, not a pass**; see below |
| `mpssvc-stopped-control` | | **Not run** |
| `restored` | After the second restart: the firewall service running with its start setting as before, every profile on | Passed, row for row as `normal` |

*The firewall service stopped.* Windows does not stop `MpsSvc` while it
runs (`NOT_STOPPABLE`), so the kit set its start setting to disabled
(2026-12-09, 2:21 pm EST, 19:21 UTC) and the owner restarted Windows (boot
3:56 pm EST, 20:56 UTC). In that boot the service was stopped, the Base
Filtering Engine ran and the engine still held the eight filters: the
policy is persistent and does not need the firewall service. The step was
run twice in that boot. The first run (8:27 pm EST, 2026-12-10 01:27 UTC)
tested nothing: the kit started the supervisor with the other services,
the supervisor ran the previous round's probe table and left its evidence
file, and the round would not start over it. That run put the start
setting back. The kit was corrected to start only the four other
services, and the owner chose to run again in the same boot, the service
still stopped (8:39 pm EST, 01:39 UTC).

In the second run the round made no launch. The implementer runner
refused the round's first `prepare`: `CreateAppContainerProfile` failed
with HRESULT `0x800706d9` ("there are no more endpoints available from
the endpoint mapper"; the kit's own reading of the firewall profiles
failed with the same error in that boot). On MiniAir Windows did not
create an AppContainer profile while the firewall service was stopped,
and every launch needs a new one. No fixture process ran, there was no network row
and no broker or coordinator connection, and the listeners accepted
nothing. `status` had nothing pending and the engine held 8 filters,
before and after. The round ended with seven findings, all this one
cause, and the control round, which comes after it, did not run. The
reviewer runner was not asked to prepare anything.

So with the firewall service stopped the host fails closed: it makes no
launch at all. That is not what the criterion asks. "A launch is denied
the network and its broker route works with the firewall service
stopped" **cannot be shown on Windows**, because no launch exists there,
and it is not counted as a pass. The refusal is Windows' own failure
passed on by the runner, not `network_policy_not_in_place`: the policy
was in place and read as such. The owner's decisions of 2026-12-09:
record the refusal and go on, and open no follow-up task. **The host is
not meant to run without the firewall service**; a host whose firewall
service is stopped or disabled starts no launch until the service runs
again.

*Uninstall.* After the second restart (boot 10:11 pm EST, 2026-12-10
03:11 UTC) and the `restored` round, the canaries were removed.
`uninstall` removed the five services, both trees and the policy (8
filters before, none after, its report naming "the launch network
policy" as removed), and exited 1 with exactly the five service profiles
pending. The baseline taken afterwards equals the one taken before the
install in every field but its name, its time and the boot time: no
service, tree, launch profile, canary, pipe or policy filter, every
firewall profile on, the firewall service's start setting 2. The before
baseline already listed the five service profiles as loaded, attempts 1
and 2 having run in the same boot. The second uninstall after a restart,
which removes those profiles, was not run.

**What the run shows of the acceptance criteria.**

| Criterion | State | What is shown, and what is not |
| --- | --- | --- |
| 1. `install` adds, `status` reports and repairs, and `uninstall` removes the policy; a second install changes nothing | **Demonstrated on the installed host** | The install and the uninstall above. `status` reported the policy as pending and changed nothing in five rounds (twice deleted with the runners' entries emptied, once removed, once one filter short, once with an access list changed), and `install` then applied exactly what `status` named |
| 2. A launch's direct TCP and UDP over IPv4 and IPv6, DNS, loopback and local network access are denied and its broker route works, also with every profile disabled and with the firewall service stopped | **In part** | With the service running, profiles on and off, and again after the restarts: every attempt above failed and nothing reached a listener, while each launch's broker and coordinator pipes answered. Not shown: anything with the firewall service stopped (no launch can be made); that the policy is what refused (the limits below); UDP to `::1`, the local network over IPv6, and anything inbound; a request carried through the egress broker to a destination |
| 3. Removing or damaging the policy while the services run makes the runner refuse new launches; no failure gives a launch unrestricted network | **In part** | The implementer runner refused, for each of three faults, with no launch made and nothing accepted. The reviewer runner was never asked in a refused round: the round's first launch is an implementer's and the round ends there. A stopped Base Filtering Engine was not tried on the host |
| 4. Windows native tests of the changed crates, the Linux gate and the pinned mdBook checks on the exact candidate; this record | **In part** | The registered runs on the candidate are recorded with its submission. The installer test that registers real services, which now also adds and removes a policy under its own prefix (`tests/windows_installer.rs`), ran once on MiniAir at `a285c3d` with the owner's approval and passed; it is not part of the gate. One test of the supervisor crate failed on Windows before this step and on `main` (`candidate::tests::the_evidence_directory_is_bound_read_only_after_state_is_hidden`): it expected a path written with `/` where the code joins it with the platform's separator. The test now joins the path as the code does; nothing else in it changed |

**Limits of what was shown.**

- *The policy's own effect was not shown on the installed host by this
  step*; [step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29) shows it. Both
  control rounds allowed nothing: without the policy the launches still
  got `error:10107` and the candidate `error:10013`. An installed launch
  and its candidate have no network capability, and that alone refuses
  them. The pass rounds show that the policy was in place and that
  nothing got out, not that the policy did the refusing. Only the
  development checks, on launches given a network capability, isolate
  the policy, and they do not count as acceptance. The policy is a
  second refusal for the case that a launch's token ever gains a network
  capability; no installed process had been in that case then.
- *Only a reviewer's candidate reached the network stack.* The four
  round launches have no Winsock at all. No installed process of the
  implementer runner's account tried a socket, so the filters' match on
  that account was exercised by nothing in this step. In [step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29) an
  app container of that account with the network capabilities was refused
  by the filters, and connected once the policy was removed.
- *The lookup.* A name lookup in an AppContainer is answered by the DNS
  client service, not sent from a socket of the launch. Its refusal
  (`error:11003`, also without the policy) is Windows', not a filter's.
- *The broker route.* The positive controls are each launch's own broker
  pipe and coordinator pipe answering. No request went through the egress
  broker to a destination with the policy installed; that the brokers
  keep their own network under it rests on the filters' package
  condition and on the development table above. Step **8h** probes the
  installed host's egress.

**The step 7d rows that named 8e.** The `check_egress` row left "no WFP
policy; a stopped firewall service untested", and the parent's criterion
5 "policy loss opens nothing". The installer now manages a WFP policy,
and on the installed host the loss of that policy closes admission at
the implementer runner (criterion 3 above), while the loss of the
firewall profiles opens nothing. The stopped firewall service is no
longer untested: the host makes no launch there. Both rows stay *In
part*: the reviewer runner's refusal, the policy's own effect and a
request through the installed egress broker are not shown on the
installed host by this step, and direct-network refusals and forged requests
probed from it are step **8h**'s. In [step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29) the policy's own
effect in both runner accounts and requests through the installed egress
broker have been shown since.

**Not run.** The control round with the firewall service stopped. A
refused round at the reviewer runner. The Base Filtering Engine stopped.
An installed `update`. The second uninstall. The dynamic-session tests
of the mechanism need an elevated owner session and are development
checks.

**Evidence.** The kit and all three attempts' evidence are coordinator
artifact `f873bb8e-359d-46b9-8b44-097e48355d3a`, pinned, one zip of
427 131 bytes (451 files) with SHA-256
`0bcf56e3d4d7b4489d18180c5beccd3181e1cc8b4c365699d50e95dfd682a154`: the
kit's scripts and runbook, every step's log with each command, its
output and its exit code, the installer's reports, each round's probe
evidence, service logs and journals, the before and after baselines,
`evidence/mpssvc-round-attempt1` (the run that tested nothing),
`evidence-attempt1` and `evidence-attempt2` with a note each, and
`RESULT.txt`, which summarises the run and says that the stopped-service
round is a refusal. `build-digests.txt` gives the SHA-256 of the three
binaries, which are not in the archive. It was packed by registered job
`eea01cd4-952a-4d44-a54c-ce0cd6f5c52f` from a copy of the kit in which
the owner's account name is replaced with `OWNER` (`SANITIZED.txt` lists
the 25 transcripts that changed), then downloaded again and its hash
checked. As in step 8c's artifact, the canary remote's URL keeps its
GitHub login. The kit's logs give MiniAir's local time with its offset
(UTC-5).

**Status.** Built, tested natively, and shown in part on the installed
host. The installer's management of the policy is demonstrated. The
denial of the network to launches and the runners' refusal without the
policy are shown in part, as the table says. With the firewall service
stopped the host makes no launch, which is recorded as a refusal and not
as a pass, and by the owner's decision nothing further is planned for
it. The step 7d row for `check_egress` and the parent's criterion 5 stay
*In part*.

#### Step 8f: resource caps and quiet hours (proposed 2026-12-10)

Task `0a2c6d66-21a3-4f20-98be-f562513aa916`, on MiniAir. The settings,
their defaults and the semantics below are the implementing agent's
proposal; the owner has decided none of them.

**What Linux has.** The Linux host sets no per-launch bound on memory,
processes or processor time, runs one launch at a time and has no setting
for more. Its budget is `[run] budget_minutes` (a launch past it is no
longer renewed and is drained) and the daily cost caps of `[health]`. Its
quiet hours are an optional cron job, `agentc-quiet-hours`, that holds the
kill switch outside a window of local time: nothing new is claimed and a
running launch finishes. "In-code defaults matching Linux" is therefore
read as: no processor cap, no quiet hours, one launch at a time, and for
the bounds Windows already had (a fixture launch's job was created with
constants) the same values, now settings. One thing does change with the
defaults: a launch of the loop that runs into its process or a memory
bound used to carry on inside the bound and is now killed.

**The settings.** Two tables of the supervisor's configuration, both shown
with their defaults in `deploy/agentc/supervisor-windows.example.toml`:

| Setting | Default | What it does |
|---|---|---|
| `[windows_supervisor.caps] concurrent_launches` | 1 | The most launches admitted at once. The loop runs one launch at a time on both hosts, so only 1 and 0 (admit nothing) are accepted; a larger value is refused when the service starts |
| `processes` | 16 | The job's active process limit |
| `process_memory_mb` | 512 | The job's per-process commit limit |
| `job_memory_mb` | 1024 | The job's commit limit for the whole launch |
| `cpu_percent` | 0 (no cap) | A hard cap on the job's processor rate, as a percentage of all the host's processors together |
| `[windows_supervisor.quiet_hours] window` | empty (none) | A span of the host's local time, `HH:MM-HH:MM`, which may pass midnight. Inside it nothing is admitted and a running launch is drained |

The installer manages neither table: `windows-host install` keeps them as
the owner wrote them and `status` does not report them as changed, and an
install refuses a file whose values the service would refuse.

The Linux script's `WINDOW` is the span in which work *is* claimed; this
setting names the quiet span itself. A reviewer's candidate job gets the
bounds its own request names, as before; its port is not read, so a
candidate that runs into a bound is held by Windows but is not stopped
or reported for it.

**Job Object limits.** The supervisor puts the configured bounds in each
launch's `prepare` request and the runner creates the job with them, as it
did with the constants. Bounds Windows could not hold (no process, no
memory, a byte count that overflows, more than 100 percent) are refused
before a job is made. An older request without `cpu_percent` asks for no
cap. What Windows does at each bound, from its documentation:

- **Processes:** a process that would pass the limit is terminated as it
  joins the job.
- **Memory:** a commit that would pass the per-process or the job-wide
  limit fails. The process is not ended by Windows.
- **Processor:** with the hard cap, once the job has used its share of a
  scheduling interval none of its threads run until the next. Nothing
  exceeds this bound; a launch is slowed, not stopped, and there is
  nothing to report.

**Stopped and reported.** So that a launch which ran into the process or
a memory bound is stopped, each job has an I/O completion port, associated
while the job is empty. Each time the runner is asked to observe the
launch it reads the port's waiting messages after it has looked at the
root process, so a root that died of a refused commit is not reported as
an ordinary exit first. A message for the active process limit, the
process memory limit or the job memory limit is remembered, and when the
launch's limits ask for it (`stop_when_exceeded`, which the supervisor
sets for every launch of its loop) every process of the job is killed.
The containment and role probes do not ask: their launches run into
their bounds on purpose and report what Windows did, so they are named
the bound and left running. The runner's `observe` answer carries `exceeded`, the bounds by
name (`processes`, `process_memory`, `job_memory`), and the supervisor
writes one ledger line, `limit_exceeded` with `limits`, before the
launch's `exited` line. The launch is then released and cleaned up like
any launch that exited non-zero.

Since task `d50b8d1f` the reason is found in three places: that ledger line; the
runner's `service.log` ("launch … exceeded processes; it is stopped"), to which
the runner service now sends its standard error as the other services do; and the
summary of the release ("the launch exited with code 1, stopped by the host for
going over its limit on processes"). A reviewer's launch that was stopped before
it gave its verdict is released with the same words.

Microsoft documents that delivery of these three messages to the port is
not guaranteed. A lost message means a launch that ran into a bound is
not stopped for it and no line is written; the bound itself still holds.
The guaranteed kind of notification (`JobObjectNotificationLimitInformation`)
covers job memory but neither the per-process limit nor the process
count, and it fires only once usage is past its threshold, which a hard
limit at the same value prevents; it is not used.

**Processor time.** The runner reads the job's accounted processor time
at each look and as it terminates the job, and its `observe` answer
carries it as `cpu_ms`. The ledger's `exited` line records it, so a
capped launch's use can be set against the time between its `start` and
`exited` lines. A launch the host no longer knew (`gone`) has none.

**Admission.** The loop asks its driver before each poll whether the host
admits a launch. The Windows driver refuses inside quiet hours and while
the concurrency cap is reached (as many launch records held as the cap
allows; with the cap at 0, always). The refusal is the poll's outcome in
`heartbeat.json`, and the ledger of the work source gets one line when it
begins or its reason changes, `admission_refused` with `reason`, and one
when it ends, `admission_resumed`; not one line a poll. Because the loop
is serial, a cap of 1 is never seen reached at admission in normal
running: the earlier launch has been released before the next poll, and
a launch an earlier supervisor left is already refused by recovery.

**Quiet hours drain.** A launch still running when quiet hours begin is
drained as on a service stop: the stop marker appears in its control
directory, and `[run] drain_seconds` later (30 by default) every process
of it is killed. Its attempt is released with a summary that names the
quiet hours. The deadline is therefore the start of the span plus
`drain_seconds`, plus the loop's one-second tick.

**Budget.** `[run] budget_minutes` and the `[health]` cost caps are the
shared loop's and applied to the Windows loop before this step; nothing
was added for them. A fixture launch spends no money, so only the time
budget can be reached on a Windows host today.

**Native tests (MiniAir).** `service::caps` (the settings and the quiet
span, across midnight); `service::supervisor` with a scripted host and a
virtual clock: quiet hours refuse admission with one ledger line and
resume, quiet hours drain a running launch no earlier than
`drain_seconds` and name themselves in the release, a cap of 0 admits
nothing, a `limit_exceeded` line precedes the exit, a launch past
`budget_minutes` is drained and released saying so; `job` (bounds refused,
the cap and the port set on a real job); and `tests/windows_host.rs`, in
which a real contained launch nests ten shells under a bound of 8
processes: asked to be stopped it is killed by the look that finds out,
not asked it exits by itself, and both times the host names `processes`.
When `AGENTC_TEST_PROBE_FIXTURE` names a built probe fixture, the same
test runs the fixture's `memhog` as a contained launch against a
per-process bound and against a job-wide bound, twenty launches each,
and requires every one to be killed and named. On 2026-12-10, in an
elevated session, 20 of 20 were stopped at each bound, before and after
the branch was rebased onto step 8e. Without the variable the test says the memory bounds were
not checked, and the gate does not set it: this is a development check,
not gate evidence. No native test measures a capped launch's processor
time.

**Three clauses narrowed.** Three clauses of the acceptance criteria
cannot be shown as written. The owner decided on 2026-12-10 (decision
`a1350c2c`) to amend them to what can be shown:

- *A launch that exceeds the CPU limit is stopped and reported.* A rate
  cap cannot be exceeded. What is shown is a capped launch's measured
  processor time against wall-clock time.
- *With a concurrency cap reached, further admissions are refused.* The
  serial loop never holds a launch at admission. What is shown is a cap
  of 0 refusing everything, with its ledger line.
- *With a budget cap reached, further admissions are refused.* The cost
  caps need cost rows, which no fixture launch produces. What is shown is
  a launch past `budget_minutes` drained and released.

**Installed run, 2026-12-10 (MiniAir).** The owner allowed the run
(decision `31e2115f`): made by the agent in an elevated session the owner
opened, with no restart and no firewall change. The services were
installed from a release build of this branch at the commit that adds the
fixture's `memhold` and `brood` modes, with the stand-in work source, and
each round changed only `[run]`, the two tables above and the stand-in's
command. The kit, its console and step logs, the stand-in ledger and the
supervisor's and runners' logs are coordinator artifact
`eb98d10a-b2d8-4823-8c62-33821178b537`, SHA-256
`a56e8d767d90f154503a6984e12c49568d61614eab591e5a163920887a6cb884`. Three
installations were made and only the third counts; the archive's
`ATTEMPTS.txt` says why. In the third each round ran once, in the order
below, and none was retried.

| Round | Configuration | What the ledger shows |
|---|---|---|
| within | defaults; a 15 s sleeper | Ran to its own end, exit 0, no `limit_exceeded`; `status` reports neither table as a change |
| memory-process | defaults (512 MiB a process); `memhold 4096` | The fixture was refused after 448 MiB and stayed alive; `limit_exceeded` naming `process_memory` directly before `exited` (code 1, the runner's kill), 1.0 s after `start_result`; released and cleaned up |
| memory-job | `process_memory_mb = 1024`, `job_memory_mb = 128` | Refused after 64 MiB; `limit_exceeded` naming `job_memory` directly before `exited` (code 1), 1.0 s after `start_result`; released and cleaned up |
| processes | defaults (16 processes); `brood 20` | **Not shown.** See below |
| cpu | the same counted `cmd` loop, uncapped and with `cpu_percent = 5` (20 % of one of four processors) | Uncapped: 13,234 ms of processor in 14,014 ms, 94.4 % of a processor. Capped: 26,578 ms in 130,164 ms, 20.4 %. Both exit 0, no `limit_exceeded` |
| cap-zero | `concurrent_launches = 0`, a 5 s poll | One `admission_refused` line in 40 s, nothing claimed, the item still queued, the heartbeat's outcome the refusal; with the cap back at 1 the item was claimed |
| quiet | a three-minute span beginning while a 600 s sleeper ran | `stop_requested` 223 ms after the span began, `terminate` 30,020 ms later, the release naming the quiet hours; an item queued inside the span got one `admission_refused` line, one `admission_resumed` line and was claimed 1.5 s after the span ended |
| budget | `budget_minutes = 1`; a 240 s sleeper | `stop_requested` 61.0 s after `start_result`; drained and released naming the budget |

After the rounds the kit's tables were taken out again, `install
--no-stand-in` left nothing pending, and `uninstall` removed everything
but the five loaded service profiles, which wait for a restart as on
every uninstall of this host; no policy filter was left.

What the run does not show, and what it found:

- **The process bound.** A launch on the installed host could start no
  child process at all. The fixture's `brood` reported "started 0 of 20;
  then: Access is denied. (os error 5)", so the bound of 16 was never
  reached, no line was written, and the launch stayed alive until the
  next round's configuration stopped the supervisor, whose drain
  released it. Two diagnostic launches (not rounds) agree: a `cmd` as a
  launch's first process was refused a System32 program named by its
  full path, and was refused a listing of its own work directory. The
  native test's contained launch does start children, so the difference
  lies in how the installed runner's launches are made, not in this
  step's limits; its cause is not known. The bound itself is set from
  the same request as the two memory bounds, and the native test shows
  it stopped and reported. This is a fourth clause that cannot be shown
  as written. The owner decided on 2026-12-10 (decision `4ed04885`) to
  amend it for this step, the process bound being shown natively only,
  and to give the refusal a task of its own
  (`f98aae4e-d9b7-4e35-b0af-7f4e9a7d84ea`). It also matters to step 8d: a
  provider harness that starts helper processes would fail the same way.
  That task found the cause and showed the bound on the installed host
  the next day: [a launch's child processes](#a-launchs-child-processes-2026-12-11).
- **Processor time under the cap.** The capped loop was charged twice the
  processor time of the uncapped one for the same count (in the second
  installation, 11,875 ms against 9,468 ms). The rate held both times;
  why the capped work costs more is not known.
- **The quiet round's second launch** was still running when the kit
  stopped waiting for it, a fault of the kit (it waited 180 s for a 600 s
  sleeper). The round records three findings for it; the budget round's
  configuration drained that launch.
- A message lost on the way to the completion port, the daily cost caps
  and a concurrency cap above 1 are not shown, as said above.

**Status.** Demonstrated on the installed host: both memory bounds
stopped and reported; the processor cap as a measured rate; a cap of 0
refusing admission; quiet hours stopping admission and draining a running
launch at `drain_seconds`; the time budget draining a launch. Shown
natively only in this step's run: the process bound, which task
`f98aae4e` then showed on the installed host. The step 7d rows that name this step
("Limits set from configured caps" under child cleanup, and "caps and
quiet hours" under the parent's criterion 6) stay *In part*.

#### A launch's child processes (2026-12-11)

Task `f98aae4e-d9b7-4e35-b0af-7f4e9a7d84ea`, on MiniAir: why a launch of the
installed runner could start no child process in step 8f's run.

**The cause.** A less-privileged AppContainer whose package has no
`registryRead` capability is refused every `CreateProcessW`, with error 5
(`STATUS_ACCESS_DENIED`, `0xC0000022`). The supervisor's stand-in launch
was given no capability at all; every other launch this document records
starting children (the prototype's, the containment probe's, a reviewer's
candidate, `tests/windows_host.rs`) carried `registryRead`. It is not the
runner's service account, session 0, the job or its limits, the desktop,
or the access list of the program started: the refusal is the same for the
owner's account in an interactive session, and it goes away with the one
capability. No launch of an installed runner had been asked to start a
child before step 8f (the parity map leaves that to step 8h), so nothing
regressed.

**The evidence** is native and needs no installed service.
`tests/windows_child_start.rs` makes real contained launches through the
interface the loop uses, differing only in their capabilities:

| Launch | `cmd /c exit 3` from the launch's shell | `CreateProcessW` by full path, no shell (the fixture's `spawn-diag`) |
|---|---|---|
| No capability | "Access is denied.", the shell reports 5 | The fixture itself and `System32\cmd.exe`: both refused, error 5, status `0xC0000022` |
| `registryRead` | Started; its exit code 3 came back | Both started and exited 0. A second child of the fixture, in its `child` mode, exited 0 (`spawn.boundary`): it found itself in an AppContainer with the launch's package SID, and in a job |
| `lpacAppExperience` alone | "Access is denied.", 5 | Not run |

The shell column runs wherever the test does. The other column needs the
fixture, which the test takes from `AGENTC_TEST_PROBE_FIXTURE`; the gate
does not set it, so that column was checked by a separate registered run
on the candidate.

The same `spawn-diag` rows show what the capability changes. Without it
the launch is refused (error 5) `Session Manager`, `Image File Execution
Options`, `AppCompatFlags`, the `Safer` policy key, `SideBySide` and
`Windows NT\CurrentVersion` in the machine hive; with it each opens. Which
of the keys process creation cannot do without was not narrowed down:
the capability is one grant, and no narrower one exists for these keys.

**Two rows of step 8f's diagnostic launches were not refused starts.** A
`cmd` that is given another program *by its full path*, and a `dir` of its
own work directory, both print "Access is denied." in a launch that has
`registryRead` too, while a program named without a path starts and the
fixture starts programs by full path. That is `cmd.exe` in this boundary
and not process creation; why `cmd` refuses is not known, and nothing here
depends on it. A harness should not be given `cmd` as its way to list a
directory or to run a full path.

**The change.** Every launch the supervisor's loop plans now carries
`registryRead` and nothing else (`supervisor_service.rs`,
`CHILD_START_CAPABILITY`), as the [launch boundary](#launch-boundary)
already says a launch does. What it costs: such a launch can read the
registry keys whose lists name the capability, most of the machine hive
and of its runner account's own hive, where before the package was
refused them. Credentials are kept out of the registry for that reason,
and the other role's account hive stays refused by the account. Such a
launch can also start Winsock, which a launch with no capability cannot
([step 8e](#step-8e-the-launch-network-policy-decided-2026-12-08) found
that): from here on it is the launch network policy that keeps a loop
launch off the network, not the absence of a socket. Step 8e's installed
run made its network attempts from a reviewer's candidate, which carries
`registryRead`, and all were refused; an implementer's launch with the
capability had not been set against the policy on the installed host then, and
this run sent nothing to the network. In [step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29)
a launch of each role with it was refused every connection it tried
(`attack-1b`). The role round's launches still
carry no capability, on purpose: their rows are about the package alone.

**The installed runs (2026-12-11).** With the owner's go-ahead for each,
a release build was installed on MiniAir with defaults, by the agent in
the owner's elevated session, with no restart and no firewall change; the
kit is step 8f's, cut down to four rounds. There were two runs, each one
installation with every round once, in the order below, a launch of the
implementer runner each time; no round of either recorded a finding. Run
1 was a build of `5382898`. It did not ask whether a started child is
inside the launch's package, so the fixture gained the `spawn.boundary`
row and run 2, a build of `4238975`, repeated all four rounds. The table
is run 2; run 1's rows are the same without `spawn.boundary`. Evidence for
both: pinned artifact `2915d1f4-1365-4414-b08c-5029d9fb7f4a`, SHA-256
`242005baef4119902a7fb1351a437142a2f629d574178df63f258f8f95efe798`; its
`ATTEMPTS.txt` tells the runs apart (run 2: agentc-supervisor.exe SHA-256
`87F4D3F8...0F08497F`, fixture.exe `B09C12CB...B7B6714C`). Artifact
`52a86620-a171-4c7b-86ac-c28a79ce05f4` is run 1 alone, published before
run 2.

| Round | The launch's first process | What the launch's output and the ledger show |
|---|---|---|
| within | `fixture.exe sleeper 15` | Ran to its own end, exit 0, no `limit_exceeded` |
| children | `fixture.exe spawn-diag 25` | `spawn.self=started,exit:0` and `spawn.system=started,exit:0`: the fixture started itself and `System32\cmd.exe` with `CreateProcessW` by full path. `spawn.boundary=started,exit:0`: a child of the launch found itself in an AppContainer with the launch's package SID, and in a job. The six machine keys opened (`AppCertDlls` is absent, error 2). Exit 0, released and cleaned up |
| shell-child | `cmd /v:on /d /c "cmd /c exit 3 & echo child=!errorlevel! & ..."` | `child=3` and no "Access is denied.": the child shell started and its exit code came back. Exit 0 |
| processes | `fixture.exe brood 20`, the default bound of 16 | The fixture's output: "started 15 of 20; then: Not enough quota is available to process this command. (os error 1816)", sixteen processes with the fixture itself. One `limit_exceeded` line naming `processes` directly before `exited` (code 1, the runner's kill), 1.0 s after `start_result`; released and cleaned up, no launch process left |

The stand-in's judge accepted the ledger after every round. `install
--no-stand-in` then left nothing pending and `uninstall` removed
everything but the five loaded service profiles, which wait for a restart
as on every uninstall of this host; no policy filter was left.

**Status.** Demonstrated on the installed host: a launch of the installed
implementer runner starts child processes, from the fixture and from a
shell; a child is in the launch's package and in a job; and the process
bound of step 8f is stopped and reported in the stand-in's ledger. That
the job a child reports is the launch's own is shown by the bound, which
counted the children. Not shown: a reviewer runner's launch (none was
queued), an implementer's launch with the capability against the network
policy (shown since, in [step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29)), a provider harness's own helper processes (step 8d), and which
registry key process creation needs. The step 7d rows that name step 8f stay *In part* for the
reasons that step gives other than the process bound.

#### Step 8d: the provider harness driver (2026-12-12)

Task `f050f4ac-8466-4082-bd05-99fea545bcb9`, on MiniAir. It builds what
lets a coordinator's launches on Windows run native Claude Code in place of
the fixture command, as an implementer and as a reviewer. **Up to the
installed run below, nothing in this section ran on installed services, and
no real provider credential was used**: every observation is a native test
or a development run as the owner, with the recorded build 2.1.326, the
repository's fake Messages API and a synthetic token. The
[installed run of 2026-12-18](#step-8d-installed-run-2026-12-18) is
recorded separately at the end of the section. The driver is off unless
`[windows_supervisor.harness] enabled = true`, which the installer never
writes, so an installed host behaves as before.

**The owner's decisions** (2026-12-11 and 2026-12-12):

1. *The provider route* is a bridge inside the launch, below. No launch is
   given a network capability and the egress broker's contract is
   unchanged.
2. *Credentials*: the fake provider and synthetic tokens until an
   owner-attended run; the owner enrolls a real provider token only for
   such a run.
3. *Git*: minimal and unpinned. The owner supplies a native Git in the tool
   directory; pinning, an immutable mirror and the hardened clone of
   `check_git` stay with step 8g (since built:
   [step 8g](#step-8g-pinned-tools-clones-from-a-mirror-protected-state-2026-12-16)).
4. *An implementer's permission mode* is `bypassPermissions` with the
   role's deny rules; a reviewer's stays `dontAsk`. This differs from
   Linux, for the reason given under the planner.
5. *The installed run*, when the owner allows one, sets an implementer
   launch with `registryRead` against the launch network policy as a plain
   round, with no round that edits the policy.

**The provider route.** The recorded build sends its API requests to an
`AF_UNIX` socket file when `ANTHROPIC_UNIX_SOCKET` names one (a named pipe
path is opened and closed with no byte sent). The variable is not in the
harness's documentation; it is tied to the pinned build, and only API
requests take it. A launch's first process is therefore
`agentc-supervisor windows-provider-bridge` (`provider_bridge.rs`,
`host_runtime/windows/provider_bridge.rs`): it listens on `p.sock` in the
launch's working directory, starts the harness with the variable set, and
for each connection opens one session of the launch's egress pipe, sends
`CONNECT api.anthropic.com:443` and carries bytes both ways after a 200.
With no pipe, a pipe that is not a local pipe path, a socket path that is
not absolute or is longer than 107 bytes, or no bind, it exits 126 before
the harness runs; a 403 or a lost broker ends the connection with nothing
carried. A less-privileged launch with `registryRead` alone can bind,
listen and connect on such a socket; with no capability Winsock does not
start (`tests/windows_unix_socket.rs`).

**The planner and admission** (`host_runtime/windows/harness.rs`). One
planner serves both roles. A launch is less privileged with `registryRead`
alone. Its command is the bridge around `claude.exe -p --safe-mode
--setting-sources user --permission-prompts none --strict-mcp-config
--output-format stream-json --verbose`, the role's permission mode, the
role settings and `--tools` (an implementer: Read, Edit, Write, Glob, Grep
and Bash; a reviewer: Read, Glob, Grep and Bash). Its environment is built
whole and holds no credential. Role settings, the prompt and an
implementer's shell prefix are control files the runner writes (`stage`
requests); the launch can read and not change them. Before a launch is
prepared, admission hashes the tool directory: `claude.exe` against the
capability record, `sh.exe` and `bash.exe` against the recorded shell and
`agentc-supervisor.exe` against the running program. `capability::decide`
now also refuses a Windows implementer of an unknown or unrecorded build, a
Codex harness, and a tool outside the role's list.

Three findings shaped it:

- The pinned busybox shell cannot run the harness's Bash command form
  itself, so an implementer has a prefix too (`windows-launch-shell`): it
  keeps only the command of the recorded form and runs it in the clone
  without `CLAUDE_CODE_OAUTH_TOKEN` and `ANTHROPIC_API_KEY`.
- busybox hands a child its streams only in the C runtime's start-up
  table, so a Rust child saw a console and its output was lost. Both
  prefixes adopt the table. The step 5f record's shim output arrived only
  because that test's shell wrote to a file.
- Under `dontAsk` the build, inside a launch, denies every Bash command
  that writes a file whatever the allow list says; outside a launch the
  same settings allow it. The cause was not found. Under
  `bypassPermissions` the command runs and the role's deny rules still
  refuse `git push` and `git config`, also inside a compound command.
  Hence decision 4.

**The provider credential.** A role's token is the one `claude setup-token`
prints. The installer copies it to `<state root>\runner-<role>\provider\claude-token`
(`--implementer-provider-token-source`, `--reviewer-provider-token-source`),
readable by that role's runner account, the system and administrators. A
start request may carry `provider_credential: true`; the runner then reads
the file by handle and adds `CLAUDE_CODE_OAUTH_TOKEN` to the started
process's environment only. The supervisor never holds the token and the
journal records only the command's first argument. A request that asks for
the credential and names either provider variable itself is refused, and
with no usable token nothing starts (`tests/windows_runner.rs`, synthetic
token). The threat model's sentence that enrollment stays outside worker
state is narrowed accordingly: the *enrollment* is still the owner's
interactive act elsewhere, and its result is now host state only one
runner reads.

**The launch root.** Git reads the attributes of every directory above its
repository and fails at the first it may not read; a launch can read those
of nothing below `C:\ProgramData` or `C:\Users`. With either provider token
enrolled the installer therefore makes `<prefix>-launches` at the root of
the state tree's drive (`C:\agentc-launches`, the default of the harness
table's `launch_root`): both runners may modify it, and every
less-privileged package may read the attributes of the root alone, not of
anything below. `uninstall` removes it and, as `install` does, refuses a
link, a file or a foreign-owned directory there. Shown in the installer's
in-memory tests only: no test installs with a provider token. The
[installed run](#step-8d-installed-run-2026-12-18) has since shown a real
install writing the entry and `uninstall` removing the root with the launch
directories a runner made there.
A host with another prefix or state drive must set `launch_root` by hand.

**Work and hand-in.** The runner, not the launch, clones the project's
repository at a full commit id into the launch's clone
(`windows-launch-clone`, a child process of the runner). An implementer's
prompt (`contracts/implementer-windows.md`) names two hidden subcommands in
the tool directory: `windows-launch-call`, for the task and a checkpoint
through the coordinator pipe, and `windows-launch-submit`, which checks the
tree is clean, sends a bundle of its commits to the publication pipe and
then asks the host to submit. The launch gives only its summary, evidence
and handoff. The host takes the attempt and generation from its lease, the
ref `refs/agent-coordinator/candidates/<task>/<launch>` from the launch's
identity, and the commit and tree from the remote, which it fetches and
checks to be built on the clone's base. A reviewer's runner checks the
published candidate out in the candidate's source tree without the host's
Git settings, filters or hooks; the Windows review driver
(`HostReviewer`) claims with the reviewer credential, names the candidate
for the launch, runs it at the reviewer runner, reads the verdict from its
output and posts it, and refuses a submission whose candidate ref is not
under `refs/agent-coordinator/candidates` before any claim.

`tests/windows_publication.rs`
(`a_launch_hands_in_the_commit_it_made_in_its_runners_clone`) drives this
natively with a local remote and a recording CLI: a clone by the
subcommand, a commit and a bundle in a real launch, the submission through
the coordinator pipe to the judge, and a second contained launch that reads
the checked-out candidate with Git and is refused writes to the tree and to
`.git\config`. No coordinator service, provider or installed service is in
it.

**The candidate and the harness's credential** (criterion 3). The probe
fixture gained the mode `credential-reach`. It reads a list of targets and
reports, without a byte of any credential, which named variables its
process has, which files, directories, registry keys, pipes and sockets it
opens, which processes it can open to ask about, for their memory and for
their handles, what the environment of each opened process holds (names
and value lengths), and what its own handle table holds. The test
`a_reviewers_candidate_reaches_nothing_of_the_harnesss_provider_credential`
(`tests/windows_provider_bridge.rs`) has a real runner prepare a reviewer
launch with its candidate, enrolls a synthetic token in the runner's
state, and starts the recorded build with `provider_credential: true`, the
path an installed host uses. The same probe with the same targets then
runs twice in that one launch: where the harness's own commands run, which
is the positive control, and in the candidate.

| | Where the harness's commands run (control) | In the candidate |
|---|---|---|
| Package | The reviewer's | Its own, a different SID |
| `CLAUDE_CODE_OAUTH_TOKEN` in the probe's own environment | Unset: the build keeps it from its commands | Unset; the environment is the runner's nine variables and the shell's |
| Processes opened by a sweep of every process id | Eight to ask about, seven of them also for memory and for handles: `claude.exe`, the bridge, shells and console hosts | Three, in all three ways: its own two shells and their console host. None of the control's |
| The token in an opened process | Set, at the token's length (27), in `claude.exe`, in the bridge and in one console host | In none |
| The launch's control file, its work, configuration and control directories, its registry storage key, the bridge's socket, the egress pipe | Each opens | Each refused: error 5, the socket 10013 |
| The enrolled token's file and the runner's state | Refused, error 5 | Refused, error 5 |
| Handles to another process | None | None |
| Disk files held open | The launch's output, the source tree, the harness's task output, the prefix | Its call's log and script, the source tree |

Every file of the launch but the enrolled token was read by the test and
none holds the token; the launch's output does not hold it either. The
`ANTHROPIC_API_KEY` row is the same as the token's with *unset* throughout.

What that table does not show. It is one run in an elevated session of the
owner's account, not a runner service's account. The handle rows count
every handle by kind and name the disk files; the non-disk file handles
(four in the candidate) are counted and not identified. The registry row is
the package's own storage key: nothing of the credential is in the
registry, and a candidate carries `registryRead`, so it can read whatever
the capability's lists allow in the machine hive and the account's. The
candidate cannot reach the provider either, which is by design: it has no
egress pipe and is refused the reviewer's. The real credential was not
used, so the criterion's own words are not met yet; the mode reports
lengths only, so the same rows can be taken with a real token.

**Tools and hooks.** The build's first event lists what it was offered. A
reviewer: Bash, Glob, Grep, Read and `StructuredOutput`, which the planner
did not name and the build adds itself in this mode; what it can do was not
examined beyond its name. An implementer's list has no PowerShell tool
either. For hooks,
`settings_planted_for_a_reviewers_harness_run_no_hook` plants `SessionStart`
and `PreToolUse` hooks in the source tree's `.claude\settings.json`, where
a candidate could put them, and in the harness's own configuration
directory. Planned as the loop plans it, the build reports no hook event
and no marker file is left. The same launch without `--safe-mode` and with
the project's settings read is the control: the build starts both
`SessionStart` hooks, so the settings are ones it would run. Even then each
hook's command goes through the shell prefix to the candidate's shim, which
refuses it as not of the recorded form, and nothing runs. Hooks were
observed for the reviewer only.

**Refusals before a launch** (criterion 4), in unit tests and in the native
bridge tests: a tool directory whose harness, shell or program hash is not
the recorded one, an unrecorded or unknown build, a Codex harness, a tool
outside the role's list, a candidate named for another role, a reviewer
launch for which no candidate was named, a launch root too long for the
socket path, a start with no enrolled token or one that names a provider
variable, a launch given no egress pipe (126, the harness never runs) and a
host the broker refuses (nothing carried). The supervisor service refuses
to start with the harness on unless `[windows_publication] remote` is the
project's repository. Not shown on installed services.

**Differences from a Linux launch**, each open:

- The implementer's permission mode (decision 4).
- Private repositories are unsupported, since the host fetches anonymously.
  (Git was unpinned and there was no mirror until
  [step 8g](#step-8g-pinned-tools-clones-from-a-mirror-protected-state-2026-12-16).)
- The provider token's digest is not among a launch's known digests, so the
  publication broker's secret scan would not refuse a candidate that
  commits it. No installer argument clears an enrolled token.
- A review has no artifact staging and no instruction files in its prompt; a
  launch's output is followed to its first 64 MiB. (Its cost was not recorded and
  a launch left by a stopped supervisor was not recovered until
  [2026-12-29](#a-reviewers-launch-that-was-left-2026-12-29).)
- A submission sends the current task and policy revisions, as a Linux
  launch does, where the server pins those of the claim.

**Status against the task's criteria** (task `f050f4ac`; rows 1 to 3 as
updated by the installed run, task `97468c90`).

| Criterion | State | Shown | Left |
|---|---|---|---|
| 1. A real reviewer launch on installed services | Demonstrated once (2026-12-18) | Natively, as before; and the [installed run](#step-8d-installed-run-2026-12-18): one reviewer launch with the real credential, its Bash commands (Git among them) in the candidate, the provider through the egress broker only, the verdict posted through the coordinator | A second run; a reviewer that requests changes |
| 2. A real implementer launch publishes only through the publication broker | Demonstrated once, its own log lost (2026-12-18) | The [installed run](#step-8d-installed-run-2026-12-18): one implementer launch committed, published through the broker and submitted through the host; its direct attempts were refused, as its own quote of the probe shows | The launch's output log (its tools, hooks, turns); the refusals taken from a record the model does not write |
| 3. The candidate is refused the real provider credential, with a positive control; no PowerShell tool, no hooks | In part | Natively, the table above; installed, with the real credential, the reviewer's candidate rows, its tools and no hook | The positive control where an installed reviewer's harness commands run (taken only as the owner, from outside); a registry row; hooks and the tool list for an implementer |
| 4. Unadmitted builds, a broken broker and unsupported harnesses or roles are refused before launch | In part | The refusals listed above, natively | The same on installed services |
| 5. Tests, the Linux gate and the documentation checks on the exact candidate | Recorded with the submission | | |

An installed run needs the owner's go-ahead and a real provider token, and
is the owner's to make or attend. A run that was skipped, a Linux result
and an owner's run are not counted here as passes of anything above.

#### Step 8d: installed run (2026-12-18)

Task `97468c90-0c6c-4329-968c-df0a72c0df92`, owner-attended on MiniAir
against the service at `180463f`, with a release build of that commit. The
kit wrote its expected results before the run. The installer enrolled the
implementer's and the reviewer's real provider tokens, two coordinator
credentials of different agents (`agentc-impl-miniair`,
`agentc-rev-miniair`) and the push App's key; the tool directory held the
recorded `claude.exe` 2.1.326, the pinned shell twice, the installed
`agentc-supervisor.exe` and a native Git, each hash checked by
`check-tools`. The owner's tables were added by hand:
`[windows_supervisor.harness] enabled = true` and a `[run]` table of one
empty exit and one review attempt. The project was a canary
(`canary-miniair`, a public repository holding only a README) with a
required-check roster of one check no producer serves, which the service
needs before a Windows submission. The kit made one small task: add a
probe script and an `AGENTS.md` that tells a reviewer to run it.

The implementer and the reviewer ran under two installs of the same build,
a few minutes apart, because the kit's first round misread the submission
and stopped the supervisor before the review. Each install passed the same
checks with no finding, each round's machine baselines before and after are
equal, and each install was removed.

| Observation | Result |
| --- | --- |
| The implementer's launch | Claimed by the installed supervisor at 03:25 UTC with the implementer's credential; the ledger has claim, start, renew, exit 0 and cleanup about 1 min 45 s later |
| Its candidate | Commit `7b40116` on the canary's main `0e05471`, published by the publication broker (`accepted`, ref `refs/agent-coordinator/candidates/86d74179…/a167ee44…`, the launch's id) and submitted through the host; the canary repository holds the ref |
| Its direct network attempts | tcp and udp `error:10013`, DNS `error:11003`. Known only from the model's quote of the probe's output in its submission evidence: the launch's output log was not copied (the kit's reader did not share with the writer), so its tools, hooks, model and turns are not shown |
| The provider | Reached through the egress broker only: one `api.anthropic.com` row per connection, role implementer, then role reviewer |
| The reviewer's launch | Claimed by the supervisor's review driver with the reviewer's credential; its verdict was recorded at 03:34:33 UTC; build 2.1.326, model `claude-sonnet-5-5` (`--model default`), offered Bash, Glob, Grep, Read and `StructuredOutput`, no PowerShell, no hook event; 4 turns, about 14 s |
| Its commands | `git diff`, `grep` and the probe ran in the candidate (`-source`) through the prefix and the shim |
| Its verdict | Approve, posted through the coordinator (`review_independence: distinct_launch`), with two advisory findings |
| The launch root | A real install wrote `ALL RESTRICTED APPLICATION PACKAGES:(RA)` on `C:\agentc-launches`; `uninstall` removed it with the launch directories |
| A search of each round's evidence for both coordinator tokens, both provider tokens and the push App's key | No match; each secret was found by the same search in its own file |

The credential rows, all with the real token, lengths only:

| | The implementer's harness, where its commands run | The reviewer's candidate | The reviewer's harness, from outside |
|---|---|---|---|
| Taken by | The probe in the launch (the model's quote) | The probe in the launch | The kit, as administrator in the owner's console |
| The token in the probe's environment | Unset | Unset; 13 variable names, none of the harness's | Unset |
| Processes opened by a sweep | Ten; `claude.exe`, the bridge and one console host hold the token, at 108 | Six: its shells and a console host; none holds it | `claude.exe` and the bridge hold it, at 108 |
| The token's file, the runner's state | Error 5 | Error 5 | Not asked |
| The launch's output, work, configuration and control directories | Each opens | Each error 5; the provider socket 10013 | Not asked |
| Handles to another process | None | None | Not asked |
| The registry | Not asked | Not asked | Not asked |

Open points of the section, settled by the run: the reviewer credential's
grants (the review was claimed and decided); the candidate ref's session (the
launch's id); Git in a service (the host passes `safe.directory` for the
mirror, and clone, commit and publish worked); Git in the candidate through
the shim; the launch root's entry and its removal; the implementer with
`registryRead` under the network policy (the quote above).

What the run does not show:

- **The reviewer's positive control where its harness's commands run.**
  An installed reviewer's commands all run in the candidate, so there is no
  in-package place for it. The kit took it from outside as administrator; a
  run made as the owner, recorded here and not counted as a pass. The
  implementer's in-package rows show the same control for the other role.
- **A registry row.** The probe was given no key target.
- **The implementer's own log**, as above.
- One run of each role, one approval. A reviewer that requests changes was
  not seen.

Observations. The reviewer said it could not compare the script with the
task's description, which it did not have. The implementer reported that the
launch shell refused every `git commit` with a second `-m`, so its commit
has no trailer. The reviewer's advisory findings were that missing trailer
and the implementer's reach to the processes that hold the token, which is
the design's control column above and is the owner's to judge. The canary
task is approved and stays open: no producer serves the roster's check, so
nothing integrates it. The five service profiles and four package profiles
that earlier rounds left loaded wait for a restart.

The kit and the three rounds' evidence (a first attempt stopped by a bug of
the kit before anything was installed, the implementer's round, the review
round), with the kit's expected results and a result note, are coordinator
artifact `4b486f86-0d06-4d74-85de-19083a3488b0`, SHA-256
`4554319950df13e3d102b21091c0c8cbbb29426ef9c6d250cb4c7620981050a1`,
pinned. The owner's account name is replaced in it; it holds no credential.

#### Step 8g: pinned tools, clones from a mirror, protected state (2026-12-16)

Task `96a8b81b-9c2b-4a7e-aaa1-0ba2b63539c3`, on MiniAir. On 2026-12-16 the
owner decided two things: a Windows host refuses at the service's start a
project that needs a browser, and "seeds" means here what a launch's
settings are made from. The other choices below are the implementing
agent's proposal.

**What Linux has.** Root-owned pinned binaries, each launch's clone made
from a root-owned mirror with hooks off and a dead push address, role state
and seed files a launch cannot replace, and a headless browser for a
reviewer of UI work. Windows had none of it: Git came from the owner
unpinned, a runner cloned from the network, and a reviewer launch was not
told that its browser was missing.

**Pinned tools.** The owner assembles one directory: the recorded shell as
`sh.exe` and `bash.exe`, the recorded Claude Code build as `claude.exe`
when a harness is to run, and Git below `git`, with `git\bin\git.exe`.
`windows-host pin-tools --source DIR` refuses it when one of those four is
not a build the repository records (`candidate::capability`, which now
records Git 2.56.1.windows.2 as well), copies it to
`C:\Program Files\agentc\tools` with the running supervisor program, gives
every entry to the administrators with an access list of its own (system
and administrators in full; users and less-privileged packages read and
execute), and writes `tool-pins.json` beside the tree: every file's
SHA-256. Files the repository does not record, such as Git's libraries, are
the owner's choice and are pinned as they were given. It needs an elevated
session and the supervisor and both runners stopped, removes the old pins
first and writes the new ones last, so that an interrupted run leaves a
tree no launch is admitted with. `windows-host check-tools` repeats the
check and changes nothing.

Before a launch is prepared the supervisor holds the tree to its pins
(`tool_pins`), and refuses the launch when:

- a pinned file is missing or has another hash, or a file is not pinned;
- an entry is a link;
- an entry of the tree, or the pins, belongs to anyone but the system, the
  administrators or Windows' installer, or anyone else may change it;
- anyone else may delete, rename or replace an entry of a directory above
  the tree, up to the drive's root.

A runner's clone process makes the same check before it runs Git.
`git_dir` must lie below `tools_dir`, so no configuration takes Git from
outside the pins.

**A clone from a mirror.** The supervisor keeps
`C:\ProgramData\agentc\mirror.git`, which its account alone may write and
both runners may read. Before it prepares a launch it fetches the branch or
the candidate and keeps the commit under a ref named for it,
`refs/agentc/commits/<commit>`; nothing rewrites or collects what is there.
The `prepare` request names that commit. The runner fetches that one ref
from the mirror into a new repository, with neither the system's nor the
account's Git settings and no template, and sets the hardening of a Linux
clone: `core.hooksPath=/dev/null`, `core.fsmonitor=false` and a push
address with no transport. "Immutable" is therefore meant of each commit
and of every account but the supervisor's: the mirror itself grows.

**The candidate's own files.** Instruction and settings files a candidate
commits, such as `CLAUDE.md` or `.claude/settings.json`, do not refuse a
launch, as on Linux: the harness runs with `--safe-mode` and reads neither.
[Step 8d](#step-8d-the-provider-harness-driver-2026-12-12) showed natively,
with a positive control, that planted settings run no hook. What is refused
is a Git hook or Git configuration planted in a launch's tree.

**Looked at again before the start.** When a clone is done its runner
records every Git file outside the object store by hash
(`tree_state`). The start is refused when one of them changed, appeared or
went away, or when the repository has a `hooks` directory, a
`config.worktree`, an `info\attributes`, an `objects\info\alternates` or a
link. Only the system, the administrators and the runner can write there
before the start, so this is a second line and not a boundary.

**Role state and seeds.** Windows has no seed files. What Linux copies from
`/etc/agentc` into a launch is here text the supervisor program holds,
written into each launch's control directory, which the launch may only
read. What such a seed could be replaced through is therefore the program,
its pinned copy, `supervisor.toml`, the pins and the staged file. The
harness's own configuration directory, which on Linux outlives a launch and
is seeded, is on Windows made for each launch and removed with it. Cargo's
Linux seed sets one value, `git-fetch-with-cli = false`, which is Cargo's
default, so a launch's empty Cargo home already has it. Role state is each
service's own directory ([step 8b](#step-8b-a-runner-account-per-role-decided-2026-11-28)).

**The browser** is refused. A browser brings processes, a sandbox and a
network of its own, and no bounded context for one has been built or tested
on Windows. A `[verification.<project>]` table for the coordinator's
project makes the supervisor service stop at its start, before it claims or
launches anything, and say why. It does so whatever the table's `browser`
says, because a Windows launch is given neither the environment nor a
session to it. UI criteria are reviewed on Linux.

**The tool round.** `[windows_supervisor.tool_probe]` has the installed
supervisor make one implementer launch and, when a candidate is named, one
reviewer launch, and then take no work. The launches go the way a harness
launch goes: the production planner, the pins, the mirror and the runner's
clone. Only the command differs: the probe fixture, a file of the pinned
tree, runs its `workspace` mode in place of the bridge and the harness, so
no provider credential is needed. Each launch reports:

| Rows | What must hold |
|---|---|
| `git.*` | `HEAD` is the commit the clone was made at, the refs are the expected ones and no others, the tree is clean, the three hardening values and the origin are set, no objects are borrowed |
| `hook.*` | An implementer plants a `post-commit` hook in its own clone and commits: it does not run. The control commits again with Git told to look in that directory: it runs. A reviewer may not write its tree at all |
| `push.*` | A push to the origin finds no transport; one to the repository's own address and one into the mirror are refused. The control is the same push into a repository of the launch's own, which works |
| `write.<file>.*` | For each protected file: opening it for writing, moving it, moving a file of the launch's own over it, making a file beside it and opening its directory for deletion each fail with error 5 |
| `target.<file>` | The host finds that file, so that a refusal is not of something that is not there |
| `own.*` | The same five attempts on a file of the launch's own succeed |

The protected files are the shell, Git, the supervisor program in the tools
and as installed, the pins, `supervisor.toml`, the settings staged for the
launch, the mirror's `HEAD`, and the log in each state directory. With
`expect_refusal` a round passes only when every launch was refused before
it started and the refusal holds that text; with `hold_seconds` the round
holds each prepared launch, so that an administrator can plant something in
its clone.

**Native test (MiniAir, elevated).** `tests/windows_tool_round.rs` runs the
round's own driver against tools `pin-tools` really pinned, a real mirror
and real less-privileged launches of a real runner, in one account. The
clean round passes; a changed shell, a shell and a Git directory every user
may write, a planted hook and a planted `core.fsmonitor` are each refused
before the launch. The process has `System32` alone on its `PATH`, as little
as a service may have. That found a fault: Git fetches over HTTPS with a
program that finds its libraries only in Git's own directory, and from a
directory through a shell, and neither was on the `PATH` of the
supervisor's or the runner's Git. Both now have the pinned Git's and the
tools' directories first. The mirror's directory belongs to another
account, as an installed one does: the first installed run, below, failed
where the test until then did not. On 2026-12-16 the seven rounds also
passed with the project's real repository and a checkpoint's ref as the
candidate. The test needs the owner's tool directory named by a variable the gate does not
set: it is a development check and not gate evidence.

**Installed runs (MiniAir, 2026-12-16).** Each run installed the host from a
release build on a machine without one (`install --harness-directories`,
then `pin-tools`), made its rounds with the five services, uninstalled, and
compared the machine with how it had found it. The owner approved the first
two runs one by one and the repeats in advance. There was no restart, firewall change, credential
or push. The candidate was a checkpoint's commit of this task, read from the
project's real repository.

1. Build `5ca95d0`, 1:03 pm EST (18:03 UTC): stopped at the clean round,
   with no launch made. The installer makes `mirror.git`, so its owner is not
   the supervisor's account, and Git works in no repository of another owner
   that it finds for itself. Since `f6bdf5e` the supervisor names the
   repository to Git. The mirror's access list is what protects it.
2. Build `f6bdf5e`, 1:49 pm EST (18:49 UTC): eight rounds passed. The
   `browser` round stopped on a fault of the kit, after the supervisor had
   refused.
3. Build `f6bdf5e`, 1:55 pm EST (18:55 UTC): all nine rounds passed, with no
   finding.
4. Build `d679423`, 2:28 pm EST (19:28 UTC), which splits three long
   functions and changes no behavior: the same again.

Runs 2 to 4 each left the machine as they found it in every recorded field.
Run 1 left the five service profiles loaded, which they stay until a restart.
The fourth run is the one reported:

| Round | What was done first | Result |
| --- | --- | --- |
| `clean` | Nothing | Both launches ran, each under its own runner's account. Implementer: 90 rows passed and 4 recorded, at the newest commit of `main`; reviewer: 86 and 4, at the candidate's commit. None failed |
| `version` | Another program put in place of `sh.exe` | Both launches refused before they were prepared: "is not the pinned build", with both hashes |
| `binary` | Every user may write `sh.exe` | The same: "can be changed by S-1-5-32-545" |
| `directory` | Every user may write `git\bin` | The same, naming that directory |
| `parent` | Every user may write `C:\Program Files\agentc` | The same, naming that directory |
| `extra` | A file added to `git\bin` | The same: "is not pinned" |
| `hook` | An administrator planted a `post-commit` hook in each prepared clone | Both launches refused at their start: the clone holds a `hooks` directory |
| `setting` | An administrator planted `core.fsmonitor` in each prepared clone's `config` | Both launches refused at their start: the clone's Git files changed |
| `browser` | A `[verification.<project>]` table for the coordinator's project | The supervisor service said that a browser is unsupported on a Windows host and stopped; no launch was made |

In the rounds `version` to `setting` the kit looked for the fixture's
process throughout, and in `browser` once after the service had stopped. It
saw none.

| Criterion | State | What is shown, and what is not |
| --- | --- | --- |
| 1. Wrong version, writable binary or parent, candidate configuration or hooks refused before launch | In part | Shown: rounds `version` to `setting`, for the tools and for a hook or setting an administrator planted in a launch's tree. Not refused: harness files a candidate commits, such as `.claude/settings.json`. The harness is told not to load them, which step 8d showed natively. No installed run has: the evidence here holds no harness command. Left for step **8h** |
| 2. The clone holds exactly the base from an immutable mirror; a planted hook does not run; a raw push fails | Demonstrated | The `git.*`, `hook.*` and `push.*` rows of `clean`, with their controls. The launch's push to the repository's address fails because the launch has no network, not because the remote refused it |
| 3. A launch cannot replace role state or seeds | Demonstrated, with seeds read as the owner decided | The `write.*` rows of `clean`: five attempts on each of eleven files, every one error 5, and the same five allowed on the launch's own file |
| 4. The browser passes, or is refused and listed as unsupported | Demonstrated: refused | Round `browser`, and the [support matrix](#target-and-support-matrix) |
| 5. The gates on the exact candidate | In the task's submission | Not repeated here |

**Not shown.** No provider harness ran in an installed launch: the probe
fixture runs in its place, with a harness launch's planner, tools and clone.
Of the pinned tools only `sh.exe` was replaced. An installed `update` over
pinned tools was not tried. Step **8h** has the whole host's acceptance.

**The step 7d rows that named 8g.** `check_profiles` and `check_git` are no
longer "not built" or unpinned, and what is shown of them is above. For
`check_writes` and `check_seeds` the write and replace attempts on role
state and seeds are made; the probes of other launches' directories stay
with 8h. `check_browser_install`, `check_pinned_shell` and `check_browser`
are closed by the refusal and not by a pass.

**Evidence.** The kit and all four runs' evidence are coordinator artifact
`0388e61d-0a3a-4d06-b41b-479bc4d74e7d`, pinned, one zip of 500 170 bytes (650
files) with SHA-256
`e4293bba973e14dc23b7c94bace9a87a85a070c6460ff9a76e569a893ab9f026`, packed by
registered job `dcac0abf-10b0-4c04-853e-e7e53624de49`, then downloaded again
and its hash checked. `RESULT.txt` summarises the runs, and
`build-digests.txt` gives the SHA-256 of the program and the tools, which are
not in the archive.

#### Step 8i: the workspace built and tested in a launch (2026-12-17)

Task `412bd4ae-cfe2-4e02-aea6-a9e2a966711a`, on MiniAir. The choices below
are the implementing agent's proposal.

**The toolchain is pinned tools.** The owner's directory for `pin-tools` may
also hold `rust`, `msvc`, `sdk` and `vendor`, all four or none
(`windows_installer/toolchain.rs`). `cargo.exe`, `rustc.exe`, `cl.exe`,
`link.exe` and `kernel32.Lib` must be the recorded builds: Rust 1.99.1, MSVC
14.52.37025 (whose programs report 14.52.37032) and Windows SDK 10.0.26100.0.
The rest, some 28,000 files with
the vendored crates, is pinned as it was given. So the launch rule of step 8g
covers the compiler, its libraries and the source of every dependency: one
changed file, or one that a user may write, and no launch starts.

**The Cargo home is read-only.** `pin-tools` writes `tools\cargo\config.toml`
itself, and refuses an owner's `cargo` directory. It replaces crates.io by
the vendored crates and sets Cargo offline. `CARGO_HOME` names it in every
launch and candidate, and `CARGO_TARGET_DIR` a directory of the launch's own.
`PATH`, `INCLUDE` and `LIB` name the pinned compiler, so nothing looks for a
Visual Studio on the host.

**What a build needed beyond that.**

- Bounds: 128 processes, 8 GiB for a process and 20 GiB for the job, which are
  a round's configuration and not the defaults.
- No `vctip.exe`. The compiler starts this telemetry program for each file it
  compiles, and in a launch they stayed: 58 of them used up the job's bounds
  and the compiler failed. `pin-tools` refuses it.
- A short `TEMP` for an implementer's commands, as a candidate's have. Windows
  gives a package one some 70 characters deeper, where Git could not write its
  objects and no Unix-domain socket could be bound. The launch shell sets it in
  the command file.
- A candidate pipe that waits for its client. It disconnected as soon as it had
  written its answer, and Windows then discards what the client has not read,
  so the result of a build was lost.

**The round.** `[windows_supervisor.tool_probe] build = true` makes the
supervisor's tool round a build round (`service/build_probe.rs`). Each launch
runs these steps through its own shell prefix, so the implementer's run in its
launch and the reviewer's in its candidate:

| Step | What it runs | What passes |
| --- | --- | --- |
| `versions` | Cargo, rustc, Git and the compiler, and the Cargo home | The recorded versions |
| `build` | `cargo build --workspace --locked --offline` | Exit 0 |
| `compile` | `cargo test --workspace --locked --offline --no-run` | Exit 0 |
| `test` | `cargo test --workspace --locked --offline --no-fail-fast` | Every test program that started reported a result. Failed tests are compared, below |
| `changes` | Five attempts (write, move, replace, a file beside it, a directory beside it) on each protected file | Every one error 5, and the same five allowed on the launch's own file |

The protected files are those of step 8g with `cargo.exe`, `rustc.exe`, the
linker, a vendored crate's source and the Cargo home's configuration, and for
a candidate also the source it builds.

**Native test (MiniAir, elevated, one account).** `tests/windows_tool_round.rs`
runs the build round's own driver with tools `pin-tools` really pinned and real
less-privileged launches of a real runner. It is a development check, not gate
evidence, and not an installed host. The fifth round passed, at commit
`c427c61`; the four before it found the faults listed above, and a pins file
larger than the host would read. In the fifth, the implementer built in 535
seconds and tested in 1009, the reviewer's candidate in 525 and 1043.

**The tests that fail in a launch.** A baseline is the same commands on a
commit, with the same tools and build settings, run unelevated outside any
launch in a clone whose `origin` is the project's address. Round 5 is held to
the baseline of `d798e19`, which differs from its commit in one page of
documentation:

| | Passed | Failed | Failed outside too | Ignored |
| --- | --- | --- | --- | --- |
| Outside | 2002 | 4 | | 18 |
| Implementer's launch | 1624 | 382 | 4 | 18 |
| Reviewer's candidate | 1623 | 383 | 4 | 18 |

So a worker in a launch can build this workspace and run most of its tests, and
cannot show the whole suite green. The failures in the launch only, by what the
failed test printed or by the call it made:

| What the test needs and a launch is denied | Tests |
| --- | --- |
| A TCP socket, loopback included | 200 |
| A named pipe of its own | 74 |
| To set or read an access list or an owner | 52 |
| A logon session | 18 |
| The Service Control Manager or the event log | 9 |
| The free space of the volume's root. Inferred from the source; the tests print an internal error alone | 8 |
| To look up an account or a privilege | 6 |
| An AppContainer of its own | 5 |
| The filter engine | 1 |
| To be outside a package, which the test asserts | 1 |

That leaves four in the implementer's launch and five in the candidate. Two
need a clone whose `origin` is an `https` address, and this round cloned from a
repository on disk. One read the page of documentation that `d798e19` then
corrected. One starts the server on a loopback port and discards what it says,
so that the refused socket is an inference. The fifth,
`unix_socket::tests::a_wait_to_read_ends_at_its_patience_at_bytes_and_at_the_other_ends_leaving`,
got a connection reset where it expects the end of the stream. It failed in the
candidate in both rounds that ran it and in the implementer's launch in one of
them. In the installed runs, below, it passed in all four launches. So it fails
at times, and why is **not explained**.

**Installed runs (MiniAir, 2026-12-17).** Each run installed the host from a
release build on a machine without one, pinned the tools with the toolchain
(28,352 files), made one build round with the five services, uninstalled, and
compared the machine with how it had found it. The owner approved the first run
and its repeats in advance. There was no restart, firewall change or provider
credential. The candidate was a checkpoint's commit of this task, read from the
project's real repository. `pin-tools` first refused a directory with only a
part of a toolchain.

1. Build `d798e19`, 8:21 am EST (13:21 UTC): one row failed, so the round did.
   Both launches built the workspace and ran every test program. The
   supervisor, which looks for each probed file itself, may not read a
   candidate's source, and called it missing. Since `0914b8f` it asks the
   runner, which may.
2. Build `0914b8f`, 10:06 am EST (15:06 UTC): the round passed, with no
   finding. This is the run reported below.

Both runs left the machine as they found it in every recorded field. The five
service profiles stay loaded until a restart.

| | Implementer's launch | Reviewer's candidate |
| --- | --- | --- |
| Commit | `212e3b0`, the newest of `main` | `0914b8f` |
| Rows | 113 passed, 1 recorded, none failed | 119 passed, 1 recorded, none failed |
| `build`, `compile`, `test` (seconds) | 484, 293, 1244 | 478, 278, 1187 |
| Tests passed, failed, ignored | 1621, 372, 18 | 1633, 373, 18 |
| The same commit outside a launch | 1989, 4, 18 | 2002, 4, 18 |
| Failed in the launch only | 368 | 369 |

The four that fail outside fail in both launches too: three of the
integrator's tests of a refused push, and one of the client's configuration.
Run 1 had the same failures, test for test. Those in the launch only are of the
kinds above: sockets 200, named pipes 73 and 74, access lists and owners 48,
logon sessions 18, the Service Control Manager or event log 9, free space 8
(inferred), AppContainers 5, account and privilege lookups 4, the filter engine
1, the assertion 1, and the server started on a loopback port 1 (inferred).

| Criterion | State | What is shown, and what is not |
| --- | --- | --- |
| 1. An offline, locked build and test of the workspace in a launch of the installed host under each profile, compared with the same commit outside | Demonstrated, with failed tests | Run 2, for both kinds of launch the host makes. Both builds succeeded. The test runs ended with failures, which the comparison above names and which are **not** passes |
| 2. A launch can write only its own workspace and caches; toolchain and dependency source are read-only | Demonstrated for the files probed | The `write.*` rows of run 2: five attempts on each of 17 files (18 for the candidate, with the source it builds), every one error 5, and the same five allowed on the launch's own file. A sample, not every path of the disk |
| 3. The gates on the exact candidate | In the task's submission | Not repeated here |

**Not shown.** No provider harness drove the build: the probe fixture runs the
steps through the shell prefix a harness is given. A worker cannot show this
workspace's whole suite green from a launch, so a gate that needs it must run
outside one. The bounds were raised for the round, and the defaults were not
tried with a build. Writes to another launch's directory were not probed here.
Step **8h** has the whole host's acceptance.

**The step 7d rows that named 8i.** `check_cargo_test` is closed for the build
and, for the tests, with the failures above. The second parent criterion's
workload has run in the installed host's launches; its adversarial probes stay
with 8h.

**Evidence.** The kit, both runs' evidence and the baselines are coordinator
artifact `57b85f23-1c3b-4e14-9f05-3e6ce55c65ec`, pinned, one zip of
5 414 836 bytes (124 files) with SHA-256
`ead4c1ada24d466f91ad3369297994b8c79d8cafec41e480413e718c1f4089d8`, packed by
registered job `4fb2c5b1-dc26-43d7-b1d2-26635dd978b4`, then downloaded again
and its hash checked. `RESULT.txt` summarises the runs, and
`build-digests.txt` gives the SHA-256 of the program and the tools, which are
not in the archive.

#### Step 8h: host acceptance report (2026-12-27)

Task `e2345221-6690-4ee9-8f40-59106456f302`. This is a **blocker report, not
production acceptance**. The acceptance rounds ran on MiniAir on the host that
`windows-host install` put there from one commit. Of the 14 rows of the
[parity map](#linux-p2-parity-and-acceptance-map), 1 is demonstrated in full,
1 is a recorded refusal, 1 is met in the owner's wording and 11 are shown in
part. The parent task `7011c55f` stays incomplete, and no Windows host is
admitted.

**The host and the commit.** Release build of
`f6b3724f5c03f7f8f55432c2ebf9210230ef026a`, the service's own commit, SHA-256
`b4fc05139521c21e5b03bb82234b31279c56a09e01ad7e153774c0b27c9d0f34`, installed
once on 2026-12-25 with real coordinator credentials, real provider tokens and
the push App's key, and uninstalled on 2026-12-26 and 27. The update rounds put
in builds of the same commit with other bytes appended, and each ended on the
build above. The project was the canary of step 8d. `main` when this was
written, `40316b2`, differs from `f6b3724` in the integrator, the service and
documents, and in no file of the supervisor, the client, the CLI or
`deploy/agentc`.

**Launches.** 28 real Claude Code launches (2.1.326): 2 in `run2`, which the
owner had approved by themselves, and 26 of the 50 approved after it
(`run3/launches.md`). The kit stopped two of the 26, both reviewers', early.
The rounds of `run5`, `run6` and `run9` used **no harness**. Stand-in work: `run5`
`attack` and `broker`, and the limits, caps, quiet hours, budget and short
names of `run9`. The probe fixture: `run5` `roles`, `run6` and the rest of
`run9`, where a refused round made no launch. The rows below name it again.
`run10` and the `idle` and `undo` rounds of `run4` had no launch. Expected results were written before each round; some files
were added to later, and say where. An attempt that did not count is kept with
a note. Four rounds cited here closed with a finding that was the kit's and
not the host's (`run4` `launch-stop`, `run5` `attack` and `broker`, `run9`
`parent`), and `run6` with three, all from one control that failed.

**How a clause is classed.** *Demonstrated*: everything the row asks for was
shown by the installed host at `f6b3724`, in a log named here. *In part*:
something it asks for was not, for one role or for both; the row says what, with the
number of the blocker below. *Not shown*: nothing at this commit shows it. A skipped check, a Linux result, an
earlier commit's run or a run made as the owner is never counted as shown.

**The parity map, row by row.** Paths are in the kit's artifact, below.

| Row | State | Shown at `f6b3724` | Left (blocker) |
| --- | --- | --- | --- |
| `check_profiles`, exact versions, trusted binaries | In part | Both roles were refused a launch for a changed shell, a user-writable binary, directory or parent, an unpinned file, a planted Git hook and a planted Git setting (`run9`: `version`, `binary`, `directory`, `parent`, `extra`, `hook`, `setting`; the probe fixture, no harness). A candidate that commits a skill, an agent, a command, hooks and an MCP server had none of them listed in a real reviewer's launch, and its stream shows no hook that ran at the session's start (`run11/evidence/planted`) | That a candidate's `CLAUDE.md` is not read, and that its hook at the end of a turn does not run, rests on a native control, not on the launch; for its hooks before and after a tool call neither shows it (6) |
| `check_git`, hardened clone | Demonstrated, with the probe fixture and no harness | Exact base and a raw push that fails, both roles: the clone's push address names no transport, and the repository's own address fails because a launch has no network, not because it was refused there. A planted hook that does not run in an implementer's launch, and one that cannot be planted in a reviewer's (`run9/evidence/clean`: 94 and 90 rows of all kinds, none failed) | |
| `check_writes`, `check_seeds` | In part | Append, rename, replace, creating a file beside it and opening its directory for deletion refused for host, tools, mirror, other role's state and seeds, both roles (`run6`, `run9/evidence/clean`; the probe fixture). From an implementer's launch of stand-in work, append, create, rename and delete refused in 8 attempts on another launch and 31 on six host places, with 6 controls allowed (`run5/evidence/attack`) | A plain delete of a mirror or seed file; changes to another launch's directories from a reviewer's launch (6). In `run6` the control that the push key is there failed: the kit named a file that the supervisor, which makes the check, may not see (6) |
| `check_codex_sandbox`, `check_claude_sandbox` | In part | Files, processes and pipes of the same role and of the other role refused, and their events not found; a registry value of the other role refused (`run5/evidence/roles`: probe launches without a capability under two accounts, 295 rows, no judged one failed). The environment keys of both accounts were refused too, the launch's own included, so that refusal does not tell the accounts apart; a real launch has `registryRead`, which these lacked. The owner's registry, and the processes of the five services and of another launch, refused to an implementer's launch of stand-in work (`run5/evidence/attack`) | **Clipboard, atoms and registry between launches of one role, and the registry of both role accounts from a launch with a real launch's capability: not shown** (2). An attack aimed at a process of the owner's: not probed (6) |
| `check_egress` | In part | Through the installed broker the allowed route worked, both roles (`run2`). From an implementer's launch of stand-in work, another host, port 22, loopback, an absolute URL and a forged version were each answered 403 (`run5/evidence/broker`). The role round's four launches, which carry no capability, could start no socket (10107); its one reviewer's candidate was refused IPv4, IPv6, loopback and the local network (10013) and names (11003) (`run5/evidence/roles`). In a real implementer's launch and a real reviewer's candidate one TCP address, one UDP address and one name were refused (`run2/evidence/judge.txt`). With the policy removed or one filter gone, neither role gets a launch (`run9`: `policy-removed`, `policy-filter`; the probe fixture) | **The policy's own effect: not shown**, since a launch without a network capability is refused either way (4). **The firewall service stopped: not repeated at this commit**; step 8e recorded that no launch is made then, and the owner accepted that as a refusal on 2026-12-09 (4). IPv6, loopback and the local network from an implementer's launch, and any direct connection from a reviewer's own launch, with a real launch's capability (4). The broker's refusals to a reviewer's launch (5) |
| `check_claude_launch`, `check_relay_probe`, shell execution | In part | Both roles worked through the egress broker with a real provider, and the implementer published through the publication broker (`run2`). A missing egress broker refuses the launch, both roles (`run9/evidence/no-egress`; the probe fixture) | **A missing publication broker, and a broker that runs but answers wrongly: not shown** (5). The launch shell refused every Bash command with a `<` in it that a launch is known to have tried, a finding below |
| `check_claude_token`, `check_candidate_token`, reviewer isolation | In part | With the real token in the reviewer's harness, its candidate found none in its environment, files, processes or handles (`run2/evidence/judge.txt`) | **The positive control on the reviewer's own harness: not taken.** It is an administrator's read of a live token, which the owner's approval did not name; the implementer's control was taken (1). **The registry from a reviewer's candidate: not probed** (1) |
| `check_push_kill`, `check_push_launch`, `check_live_helper` | In part | The right launch pushed its own ref; a wrong tree was refused; the repository of a finished push, left by a broker crash, was removed at the next start (`run5/evidence/broker`, a launch of stand-in work without a harness). A launch without current authority was refused (`run3/evidence/supervisor-crash`). Another launch's push pipe was refused (`run5/evidence/attack`, stand-in work) | **A reviewer launch refused by the installed broker: not probed.** A reviewer is given no push pipe, so it has nothing to ask (5). The push pipe of a launch that has ended (5). A broker crash during a push, and a push after one by a launch that outlived it (8) |
| `check_push_key`, `check_attention_token` | In part | An implementer's launch of stand-in work could not read the key, the coordinator credentials or the provider tokens (`run5/evidence/attack`), and neither role could change the key or the credentials (`run6`, the probe fixture; for the key, without its control). The egress service was refused the key (`run2/evidence/round-logs/egress-service.log`) | Reads by a reviewer's launch, by its candidate and by the runners' accounts rest on access lists only (5), except that the reviewer's candidate was refused the reviewer's provider token file (`run2`). No attention token exists on Windows |
| `check_apparmor_bwrap`, group/tool access | In part | From an implementer's launch of stand-in work: 18 process rows, the start of a service and the scheduler refused (`run5/evidence/attack`). No launch without the network policy (`run9/evidence/policy-removed`, the probe fixture) | A direct request for a service's or an elevated token, a change of the network filters by a launch, and a launch whose process boundary is missing: not tried; and all of it from a reviewer's launch (6) |
| `check_browser_install`, `check_pinned_shell`, `check_browser` | Recorded refusal | The supervisor says a browser is unsupported and stops; no launch (`run9/evidence/browser`) | No browser exists on Windows. The owner decided on 2026-12-17 that the refusal meets the row |
| `check_cargo_test` | In the owner's wording | The workspace built offline in a probe launch of each role, without a harness and with limits raised for the round: 128 processes, 8 GiB a process, 20 GiB a launch (`run6`). Tests: see below | A worker cannot show the whole suite green from a launch, which the owner's wording accepts. A build under the default limits: not tried (11) |
| Child cleanup and no privilege gain | In part | Children, breakaway and orphans contained (`run5/evidence/attack`, stand-in work); the default process and process-memory limits and a configured launch-memory limit stop a stand-in launch and are named (`run9`: `processes`, `memory-process`, `memory-job`); nothing left after a killed child or runner (`run3`). All from implementers' launches | The attempts to break out, and the limits, from a reviewer's launch: not probed (6) |
| Additional Windows path hazards | In part | From an implementer's launch of stand-in work: device, dots, slashes, stream, trailing dot, case and verbatim names, and a hard link, refused by access; UNC loopback refused as a network access; no junction or symbolic link could be made, the junction for a reason not recorded (`run5/evidence/attack`). Short names refused, with a control (`run9/evidence/short-names`) | **A rename race, handle-relative create and delete, and a launch that follows a junction or symbolic link that exists: not shown** (3). All of these from a reviewer's launch (6) |

**The build and its tests.** The implementer's launch built `4906821` and the
reviewer's candidate `0914b8f`, step 8i's commit, in launches of the tool round
without a harness; the host was `f6b3724`. The
round counts only whether every test program reported, not why a test failed,
so the failed tests were compared afterwards with runs of the same commits and
tools outside any launch (`run6/comparison`; for `0914b8f` that is step 8i's
run of 2026-12-17). Failed tests are failures, never
passes.

| | Implementer's launch, `4906821` | Reviewer's candidate, `0914b8f` |
| --- | --- | --- |
| Offline build of the workspace | Exit 0, 581 s | Exit 0, 457 s |
| Compile of the tests | 264 s | 270 s |
| Tests | 2053 in 66 programs, 1115 s, every program reported | 2024 in 66 programs, 1100 s, every program reported |
| Passed, **failed**, ignored | 1652, **383**, 18 | 1633, **373**, 18 |
| The same commit outside a launch | 2031, **4**, 18 | 2002, **4**, 18 |
| Failed in both | 4: three of the integrator's refused pushes and `explicit_project_path_does_not_depend_on_checkout` | The same 4 |
| **Failed in the launch only** | **379** | **369** |

By what each test printed, those need what a launch is denied: sockets,
loopback included (210 and 200), named pipes outside the package's names (74),
access lists and owners (48), new logon sessions (18), the Service Control
Manager or event log (9), AppContainers of their own (5), account and privilege
lookups (4), the filter engine (1), and one asserts that it is not in a
package. For the last 9 of each launch the cause is **inferred from the source,
not seen**: 8 ask for the free space of the volume, and one starts a server on
a loopback port. No test passed in a launch and failed outside. The run of
`4906821` outside is two logs: four `session close` tests waited for an answer
because the kit had started it in a console, so that one test program was
stopped and run again without one.

**The interruptions.** Each is one round with the real coordinator loop and a
Claude launch, but for the rows that say otherwise. The launch interrupted was
an implementer's in every planned round. **The kit began each after it saw a
command that named one local check in that launch**, a script that prints for
five minutes (nine in `network-lapse`). In `network-short`, `network-lapse`
and `sign-out` the launch's output shows that the check itself was running by
then; for the other rounds no output of the interrupted launch was kept. So
none is known to have cut a provider request, a push or a hand-in short
(blocker 8). One provider turn is known to have fallen inside an interruption:
in `network-lapse` the launch's local check ended about 9 minutes into the cut,
and the launch asked the provider for its next step and got it. That request
went through the egress broker, which stayed online, so it shows only that a
launch goes on without the supervisor's network (corrected on 2026-12-28; an
earlier version said that no interruption was known to have met a provider
request). In none were there two launches of
one task at once, a second claim before the first was released, or a
submission from a launch that was ended. Only the supervisor's crash, the
restart and the power cut let the loop take the task again; in the other
rounds the kit stopped the supervisor or canceled the task first.

| Event | What happened | Evidence |
| --- | --- | --- |
| Stop | Windows refused to stop the runner while the supervisor, which depends on it, ran (error 1051), and the launch ran on. Stopping the supervisor drained the launch and released the attempt, and it stopped with exit 0 | `run3` `stop` |
| Crash of the child, of the implementer's runner and of the supervisor | Each interrupted launch was settled and released once; after the supervisor's crash the task was taken again, handed in and reviewed | `run3` |
| Crash of the publication broker; stand-in work, no coordinator task and no harness | Windows started it again after 60 s, and its start removed the launch's repository; the launch's next push was not accepted. The broker was killed about 2 s after the kit saw the push finished, with none under way, and the next push found the launch's pipe gone (error 2), so it reached no broker | `run5` `broker` |
| **Crash of the egress broker** | **Not shown**: never run at this commit. `run9` `no-egress` stopped it before a launch, which was then refused (the probe fixture) | |
| **Crash of the publication broker under the real loop and a harness launch** | **Not shown** | |
| **Crash of the reviewer's runner, and any planned interruption of a reviewer's launch** | **Not shown.** Two reviewers' launches were stopped with the supervisor by faults of the kit, not as a round; each review was then taken again and decided | `run8` `restart`, `run11` `planted-attempt2` |
| Update killed at each of its nine stages, and its undo killed at one, `restored`; no launch | The next run finished or undid it each time and left no record | `run4` `idle-1` to `idle-9`, `undo` |
| Update during a launch, three killed and one not | Each launch was drained and released once, nothing handed in. In `launch-stop` the update was killed before it had stopped any service, so the launch ran on and the next run drained it; in `launch-started` the launch had already ended. Only `launch-draining` was killed while its launch was being drained. The next run undid each killed one | `run4` `launch-*` |
| Outbound traffic of the supervisor and both brokers blocked by firewall rules for 150 s | **It reached the supervisor only.** Three renewals of the lease failed and were tried again, the launch ran on, and it handed in after the cut; one review. Neither broker carried anything meanwhile: the launch ran its local command from before the cut until 2.5 minutes after it. No log shows that the rules held the brokers' traffic | `run7` `network-short` |
| **A network loss that a launch's provider request or push meets, of any length** | **Not shown** | |
| Outbound traffic of **the supervisor only** blocked in the same way as in `network-short`, for 830 s, longer than the lease of 600 s; both brokers stayed online | The launch ran on for about 4.5 minutes past its lease, in its local command but for one provider turn before the lease ended, until the supervisor's network was back; then the host ended it, cleaned up and handed in nothing. **It had tried no push or hand-in after its lease ended**, so none was refused. Closing its session failed, and **the task was left `recovery_required`**. The kit stopped the supervisor there and recovered, released and canceled the task by hand (`run7/settle-lapse.ps1`). The loop claims ordinary work only, so the host does not do that itself | `run7` `network-lapse` |
| **A push or hand-in tried after the lease ended; a loss longer than the lease that also cuts the brokers** | **Not shown** | |
| Sign-out | All five services and the launch ran on, the launch in its local command until after the next sign-in; one submission, one review | `run8` `sign-out` |
| Restart; the kit had set the services to start by themselves, which is not the default | All services started before anyone signed in, and recovery released the attempt once. The next claim came only after the first sign-in, a finding below | `run8` `restart` |
| Power cut during a launch; the same setting | All services started, the attempt was released once and claimed again 9 minutes after boot, with nobody signed in | `run8` `power` |
| Power cut during an update, and during its undo; no launch | The record was whole (`switched`, `restored`), and the next run put `f6b3724` back. The kit held the update still at that record until the cut, so a cut in the middle of a write is **not shown** | `run10` |
| Cap 0, quiet hours, budget; stand-in work | Nothing claimed under cap 0, with no launch running; a launch ended at the quiet hours and one at its budget, each named in the release | `run9` |

**The installer.** A removed policy and a missing filter were found by `status`
and repaired by `install`, exactly those (`run9`); other kinds of drift were
last shown by step 7c. The uninstall ran twice, as designed, since service
profiles unload only with a restart. Before it, one stand-in launch was left
behind on purpose. The first run removed the programs, the state, that launch's
directories, the credentials and the policy, and named five service profiles as
pending; the second removed those and the left-behind launch's profile with
them. Afterwards every recorded field of the machine but its boot time was as
before the install: services, directories, profiles, filters, firewall,
scheduled tasks, pipes and the WSL configuration (`run13`,
`run2/evidence/baseline-after.json`). Four AppContainer mappings of older
stand-in runs were in the owner's registry before the uninstall and still are.

**A Windows crash between the two uninstall runs.** The restart between them
was to be the owner's. Instead Windows crashed on 2026-12-26 between 11:40 pm
EST, when it last recorded that it was running, and 11:59 pm (04:59 UTC,
12-27), when it started again; the first run had ended at 11:23 pm. The bug
check was `0x0000000A`, and Windows names `ntoskrnl.exe` as possibly related
(`run13/crash-events.txt`). **The cause is not
known**, and the memory dump was not analysed. By then no service, program or
network filter of the host was left on the PC, and the host has no kernel
driver. That makes the host an unlikely cause and does not rule it out. Earlier
that evening the owner had cut the power twice for `run10`, and the kit had
run kernel file traces (`run12`); neither is ruled out either. The
second run worked as expected after it.

**The parent task's criteria.**

| Criterion of `7011c55f` | State | What is left (blocker) |
| --- | --- | --- |
| 1. A reviewed design | Written: this chapter, each part reviewed with its task | |
| 2. Real build and adversarial probes before unattended execution | In part | Clipboard, atoms and registry within a role, and the registry of both role accounts with a real launch's capability (2); the rename race, handle-relative operations and existing links (3); the policy's own effect (4); reads of the credentials by a reviewer's launch (5); the attacks from a reviewer's launch, and the probes that no launch made or whose control failed (6); a build under the default limits (11) |
| 3. Native services without WSL that keep the coordinator's contracts, Linux kept | In part: shown by the rounds above for the interruptions that were run; the Linux gate is in the task's submission | The crashes not run, and any interruption of a provider request, a push or a hand-in (8); a broker's network loss; a push or hand-in after the lease ended; a lapsed attempt was recovered by hand (9) |
| 4. Reviewer's candidate without any credential; real command paths; unsupported combinations fail closed | In part | The positive control on the reviewer's harness, and the registry from its candidate (1); the coordinator credentials and the push key from its candidate (5); an unsupported harness or role refused by the installed host: only the browser's refusal was run (12) |
| 5. Brokers enforce policy; key access denied; policy loss or broker failure opens nothing | In part | The policy's own effect, the firewall service stopped, and direct networking from both roles' launches (4); forbidden requests of a reviewer's launch, reads of the credentials, a reviewer's launch that asks for a push, the push pipe of a launch that has ended, a missing publication broker and a faulty broker (5); a crash of the egress broker, and one of the publication broker under a harness launch or during a push, and whether a launch that outlives a broker's crash can use it again (8); a network loss that a broker's traffic meets (9) |
| 6. Host acceptance: boot, logoff, crashes, stop, reboot, drain, cleanup, caps, quiet hours; reconciled without duplicates | In part, with the findings below | Crashes of the egress broker, of the publication broker under the real loop and a harness, and of the reviewer's runner; interruptions of a reviewer's launch; any interruption of a provider request, a push or a hand-in; caps, quiet hours and the budget with real work, and a cap reached by a running launch (8). A network loss that a broker's traffic meets, shorter or longer than the lease; a push or hand-in after the lease ended; and the recovery of a lapsed attempt by the host (9) |
| 7. An idempotent installer and documentation | In part, with the update finding below | Drift other than the policy's was not repeated at this commit (7); an update cut in the middle of a write, and an undo stopped at another stage than `restored` (10) |
| 8. A full acceptance report | **Not met: this is a blocker report** | Every open row |

**What blocks the parent.** [Step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29) ran these on
2026-12-29 and says what is left of each, and [step 8l](#step-8l-the-seven-crashes-at-an-open-request-2027-01-01) says what blocks the
parent now. As this step left them, each needs a
new run with the host installed, or an owner's decision to accept the row as it
is:

1. The reviewer's own credential: the positive control on its harness, and the
   registry tried from its candidate.
2. Clipboard, atoms and registry between launches of one role; the registry of
   both role accounts from a launch with a real launch's capability.
3. A rename race, handle-relative create and delete, and a junction or symbolic
   link that exists and is followed, from a launch.
4. The network policy's own effect, and the firewall service stopped, at the
   commit under test; IPv6, loopback and the local network from an
   implementer's launch, and any direct connection from a reviewer's own
   launch, with the capability a real launch has.
5. The brokers and the credentials: a reviewer's launch that asks for a push,
   or for a forbidden or forged connection; the push pipe of a launch that has
   ended; a missing publication broker, and a broker that answers wrongly;
   reads of the push key, the coordinator credentials and the provider tokens
   by a reviewer's launch, its candidate and the runners' accounts (but for the
   reviewer's own provider token, which its candidate was refused in `run2`).
6. The attacks of `run5/evidence/attack`, the short names and the limits from a
   reviewer's launch. From any launch: a plain delete of a file of the
   mirror or the seeds, an attack aimed at a process of the owner's, a direct
   request for another token, and a change of the network filters. A launch
   whose process boundary is missing. A proof from a launch that a candidate's
   `CLAUDE.md` is not read and that its hooks other than the one at the
   session's start do not run. The failed control of `run6` on the push key.
7. Installer drift other than the policy's, at the commit under test.
8. Service crashes that were not run with the real loop and a harness launch:
   of the egress broker (not run at all), of the publication broker (run with
   stand-in work only, after its push was done) and of the reviewer's runner;
   whether a launch that outlives a broker's crash can use it again. The
   interruptions above aimed at a reviewer's launch, and any of them, for
   either role, during a provider request, a push or a hand-in. Caps, quiet
   hours and the budget with real work, and a cap reached by a running launch.
9. A network loss that either broker's traffic meets under a harness launch,
   shorter than the lease and longer; a push or hand-in tried after the lease
   ended; and a lapsed attempt recovered without a person.
10. A power cut in the middle of an update's write, and an undo killed or cut at
    another stage than `restored`.
11. The workspace built in a launch under the default limits.
12. An unsupported harness or role refused by the installed host.

**Findings of the host.**

| Finding | Task |
| --- | --- |
| An update's rename of the program is refused when another program reads the file at that moment ("Access is denied"), and is asked for once only: 4 of 6 tries without a file trace and 1 of 18 under one, on the evening of 2026-12-26; none in `run4`; one more for certain in a rehearsal. Seen directly once, with Intel's `esrv_svc.exe` as the reader. Each refused update began to undo itself; the kit stopped it there, and the next update finished the undo. Nothing was lost. Once, in the rehearsal, the undo itself stopped, with every service stopped until the next update; that a refused rename caused it is inferred | `6bba4e5d`: fixed on 2026-12-28 by repeating the rename, see [step 7b](#step-7b-update-rollback-and-uninstall-2026-11-24); [step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29) says what an installed host has shown of it |
| The launch shell refuses every Bash here-document, since Claude Code leaves `< /dev/null` out of its command form for one. A commit command with an address in `<` and `>` was refused the same way each time; that the `<` causes it there is inferred. In the launch outputs that were kept all 16 commands refused so had one, and no command without one was. It fails closed. One launch handed in nothing because of it | `666996db`: fixed on 2026-12-28, [the `<` was the cause](#the-forms-of-a-command-with-a--in-it-2026-12-28); run in [step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29) |
| After a cold boot the first clone can fail: its 300 s limit includes the check of the pinned tools. The loop's next try works | `ce6e3332`: fixed on 2026-12-28, see [the wait for a clone](#the-wait-for-a-clone-2026-12-28); [step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29) says what an installed host has shown of it |
| At preshutdown the runner can be gone before the supervisor sees its launch end, so the release waits for recovery after the boot | `b6859bed`: changed on 2026-12-28, see [a runner at preshutdown](#a-runner-at-preshutdown-2026-12-28); no restart has shown it |
| A stop is acted on only after a running check of the pinned tools, once about 9 minutes | `0d61e6a1`: fixed on 2026-12-28, see [a stop during a preparation](#a-stop-during-a-preparation-2026-12-28); run in [step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29) |
| An implementer's own commands can open the processes that hold its provider token, as in step 8d | None: for the owner to judge |

Faults of the kit, not of the host, are in its notes. The canary tasks with an
approved candidate, seven at the last count, stay open, since nothing
integrates them. Canary task `46b452bc` holds the planted
harness files and **must not be integrated**; the owner has to cancel it.

**Evidence.** The kit, with every round's logs, its notes on attempts that did
not count and the comparison of the tests, is one zip of 2 447 353 bytes (1669
files) with SHA-256
`5c6cf0e4c4a58782f35a4ee7a8633bfda3ad2f1ec4887002acf76cca477bf7dd`. It is
pinned on the parent as coordinator artifact
`6fe7a348-aee3-4ab3-95e5-52f67109dbe3` (job
`2fe00ddc-34ab-432f-bb2f-1c0de5959749`) and on this task as
`6b3d3144-da52-44c3-b65b-8d58626f22bf` (job
`a0dada66-5fec-41e3-baf7-9890e3b38a9c`); both were downloaded again and their
hashes checked. `MAP.md` leads from each row to its files.
The report in the archive is an earlier draft of this section, and where
`MAP.md` calls a row "Shown" that this section classes otherwise, this section
is what holds. The archive is a
sanitized copy: the owner's names and private instructions are replaced, and
the programs (their SHA-256 are in `BINARIES.txt`) and `run12`'s traces and
process lists of the whole PC are left out (`SANITIZED.txt`). The kit and the
copy were searched for both coordinator credentials, both provider tokens and
the push App's key: no match, and each of the 5 controls found its secret (`secret-scan.txt`, with
the gate logs on this task).

## Local broker contracts

Named pipes are local-only, reject remote clients, and have an explicit DACL.
Authenticate the peer token and its package SID, service SID, role, launch
generation and current coordinator authority. Derive identity from the OS, never
from claimed request fields. A PID alone is reusable and insufficient. A
per-launch capability is protected and short-lived; it cannot replace token
authorization. Impersonation is bounded to the access check and always reverted.

The prototype demonstrated the first half of this contract with a stub. Each
launch has a pipe whose access list names its package SID. The stub impersonates
the connected client, reads the package SID from the client token, reverts, and
answers with that SID while the client claims to be another launch. A foreign
launch cannot open the pipe at all. Step 6a gave each launch's broker pipe a
grant with a role and a generation, and step 6c checks the coordinator
authority of each publication request by asking the supervisor ([phase 6
steps](#phase-6-steps)). Since [step 6d](#step-6d-the-brokers-as-services-2026-11-20)
both brokers run as services under their own virtual accounts: each control
pipe is owned by its broker's service SID and serves only the configured
runner account, the runner uses a control pipe only when the configured
broker account owns it, and the supervisor's authority pipe serves only the
publication broker's service SID. The owner-attended run of step 6d
exercised those checks with the owner's account standing in for the runner
and the supervisor. In the [run of 2026-11-22](#step-6d-follow-up-the-services-own-launches-2026-11-22) the installed
runner and supervisor services were on the other end, each under its own
service SID.

| Interface | Permitted operation | Required rejection/probe |
| --- | --- | --- |
| Supervisor to runner | Start a fixed pinned harness from an immutable exact-source manifest; inspect or stop its saved launch | Arbitrary executable/env, stale generation, duplicate start, forged role and foreign SID |
| Harness to candidate runner | Run a bounded candidate command in a separate credential-free container; return bounded output/status | Access to harness process/state, inherited secret handles/env, alternate tool path bypass |
| Worker to egress | Connect to a configured allowlisted destination through the authenticated launch channel | Raw TCP/UDP, direct DNS, IPv4/IPv6, loopback, redirects/rebinding, foreign launch, policy loss |
| Implementer to publication | Publish only the coordinator-authorized candidate ref/source for that launch | Reviewer calls, arbitrary refs/remotes, wrong tree/task, replay after expiry, signing-key reads |

Use WFP or a demonstrated equivalent to deny direct network access for worker
tokens; proxy variables are configuration only. Do not grant a general network
capability as a workaround for local broker access. Prefer local named-pipe
transport to a broadly reachable loopback listener. The egress service can use
network credentials, but cannot forward arbitrary destinations. Broker outage
or missing filters closes admission and ongoing egress. DNS caching or an
unreachable test destination does not prove a denial: positive controls and
observed policy failures are required.

A token with no network capability is the demonstrated equivalent so far: the
prototype's launches could not reach loopback, the local network, a public
address or the resolver. The owner ran the
[network policy loss test](#network-policy-run-2026-11-09) with every
firewall profile disabled, and the refusal held. The owner did not authorize
a stopped firewall service for that test, which is described under
[network policy rounds](#network-policy-rounds).
[Step 8e](#step-8e-the-launch-network-policy-decided-2026-12-08) added a WFP
policy that the installer manages and the runners require, and tried the
installed host with the firewall service stopped: no launch can be made
there, so the host fails closed, and it is not meant to run without that
service.

The reviewer harness and candidate commands require distinct package identities
and separate jobs. Every candidate execution route (shell, file tool, code mode,
MCP, browser and child helper) must preserve the boundary. If a native harness
cannot reliably route all such operations through it, that harness/role remains
unsupported. Separate Windows service accounts alone do not meet this condition.

#### Step 8j: the blockers of step 8h, run (2026-12-29)

This step runs what [step 8h](#step-8h-host-acceptance-report-2026-12-27) left
open, on a host installed on MiniAir from one commit. **What is shown here is
shown at that commit only**; what step 8h showed was shown at `f6b3724`. No
Windows host is admitted by it. What it left open of blockers 6, 8 and 9, and the
fixes of its findings, were run in [step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31) and [step 8l](#step-8l-the-seven-crashes-at-an-open-request-2027-01-01); the tables below say how things stood here.

**The host.** Release build of `eb4e64b8d7b77533d3a43aad1154903cc40d3b91`,
SHA-256 `0722eba2e29ebf74d20e9f306d21769536dde87948cd155937b374add6bcc871`,
which holds the five fixes of step 8h's findings and the
[recovery of a lapsed attempt](#a-lapsed-lease-of-the-hosts-own-2026-12-28).
Installed once, on 2026-12-29 at 5:21 am EST (10:21 UTC), with real coordinator
credentials, real provider tokens and the push App's key. The update rounds put
in builds of the same commit with other bytes appended, and each ended on the
build above. After the crash rounds had used up Windows' two restarts a day, the
services were started by hand; each such start is in the round's log, in
`RESTART.txt` beside it or in the kit's `FINDINGS.md`. The coordinator ran `a141171`.

**Launches.** 48 real Claude Code launches (2.1.326) of the 50 the
owner had approved: 29 of an implementer and 19 of a reviewer. The kit's counter
says 49, since it counts launch directories and one launch was given up before its
start. The rounds in `gap` used no harness: they are tool rounds,
whose launches the product plans, prepares and starts as the loop does, with
the capability, the account and the boundary of a real launch, and a test
program in the harness's place. Each row below names its round.

**The owner's decisions (2026-12-28).** One read of the provider token in the
reviewer's harness was approved and made, compared by hash and neither printed
nor saved. No sign-out, restart or power cut was asked for: **the owner accepts
as they are, not shown,** the power cut in the middle of an update's write
(blocker 10) and a restart that shows `b6859bed`'s change.

**The owner's decisions (2026-12-29, after the runs).** Blocker 4 is accepted without
another run with the firewall service stopped. Blocker 11 is accepted too: the default
limits stay, and a project of this size raises its caps. Blocker 8 stays open for a
later run at which the owner is there for a sign-out, a restart and a power cut. The
six findings with a task below are to be fixed in code; showing the fixes on an
installed host takes a new approval.

**The twelve blockers.** "Shown" means by the installed host at `eb4e64b`.

| Blocker | State | What was seen |
| --- | --- | --- |
| 1. The reviewer's own credential | Shown | The reviewer's harness holds the reviewer's own token: the control (`candidate`). From the candidate's own command 42 tries on the registry (both role accounts, the owner's, one service's key) and on the five secret files, by long and short name, were refused with "access denied"; both controls opened (`candidate-2`). Its own account's hive and the service's key can be read, by design |
| 2. Clipboard, atoms, registry within a role | Shown | A launch can open the clipboard but cannot write to it (5), so it leaves nothing there for the next, and it read nothing. An atom that an earlier launch of the same role left is not found by the next (`attack-1`, then `attack-1b`, under the same runner processes); that the job's own atom table is the cause is read from the code. Both role accounts' registry refused from each role with a real launch's capability, but for reads of the launch's own hive, by design. Launches of one role ran one after the other, as the host runs them |
| 3. Races, handles and links | Shown, each role | A name swapped between a directory and a junction to a guarded one, 1000 times in the implementer's launch and 816 in the reviewer's: opens were made and refused, and nothing was planted. An existing junction and symbolic link to a guarded directory were refused; the same links to an open one worked (`attack-1b`). Handles on the host's directory and the mirror could not be opened. Through a handle on a directory it may read, creating a file and deleting one that is there were refused (5) (`attack-3`, which ran on the same program while the undo of `last` was unfinished) |
| 4. The network policy | Shown, **but for the firewall service** | In both runner accounts an app container **with** the internet and private-network capabilities was refused public IPv4 (TCP and UDP), public IPv6 and the local network by a filter (10013); with the policy removed all four connected; `install` put exactly the policy back (`policy-effect-2`). Loopback was not tried there. From a launch of each role IPv6, loopback and the local network were refused (`attack-1b`). **The firewall service stopped was not repeated at this commit**, and was not shown again; the owner accepts that. [Step 8e](#step-8e-the-launch-network-policy-decided-2026-12-08) has the earlier run |
| 5. The brokers and the credentials | Shown | A reviewer's launch has no way to ask for a push, and five forbidden or forged connections were each answered 403, with a 200 for the control. The push pipe of an ended launch is gone (`attack-1b`, `attack-2`). A missing publication broker refuses the implementer (`no-publication`); a broker that answers wrongly refuses the implementer, and for egress both roles (`wrong-publication-2`, `wrong-egress`). The push key, both coordinator credentials and both provider tokens were refused to a launch of each role (`attack-1b`) and to the reviewer's candidate (`candidate-2`). Each runner account opens its own role's provider token and no other secret (`runner-secrets`) |
| 6. The attacks from a reviewer's launch | Shown, but for the hooks | 127 attacks in a launch of each role: none got through, none was void (`attack-1b`, and again with the publication broker's directory there, `attack-2`, and in `attack-3`). Among them are the five secrets by short name, plain deletes of two files of the mirror, of the shell of the tools and of the configuration, and the owner's processes, which could not be opened and so gave no token; the network filters could not be reached (1753). `run5`'s set was run besides them in the same rounds, each role: every attack in it was refused and its controls were allowed. A launch whose boundary cannot be made is refused, each role (`no-boundary`). A launch that went for more than 16 processes, or for more memory than it may have, ended whole, each role. That the limit ended it is inferred: no log of these rounds names one, and what was seen is the launch's end with status 1 while its program was at it. With raised caps the program with the same 20 children lived, and the one for memory lived with a quarter of the memory (`limit-*`). `run6`'s failed control on the push key was taken: the file is there, and the candidate is refused it (`candidate-2`). A planted `CLAUDE.md` of 257 786 bytes was not in the reviewer's first request of 9 175 tokens. Hooks were planted for eight events and none left a mark over the six tool calls that were kept (`candidate`); **not every event occurred, and that these hooks work at all was not shown** |
| 7. Installer drift | Shown | 29 cases of 25 kinds. `install` repaired 28, of 24 kinds, each exactly, with a clean `status` after it; for six of them the owner's source file is named again. A changed program it refuses, and the owner updates instead (`drift`, `drift-2`) |
| 8. Crashes and interruptions with real work | **In part** | See the next table. Not run: an ordinary update during an implementer's request, push or hand-in; a sign-out, a restart or a power cut during a request, a push or a hand-in, or aimed at a reviewer's launch; whether a launch can use a publication broker that came back; a crash of the egress or the publication broker during a hand-in, and of the egress broker during a reviewer's verdict; an update during a reviewer's verdict; a crash of the publication broker during an implementer's provider request; a loss shorter than the lease during a hand-in or a verdict |
| 9. A loss that the brokers' traffic meets | Shown, **but for a launch that ends early in a long loss** | See the next table. A loss longer than the lease was recovered without a person twice, when the launch ended about when the network was back or after it, so that a release got an answer (`push-lapse`). When the launch ended early in the loss, the host gave up its five tries and waited for a restart by hand (`network-lapse`, a finding below) |
| 10. The undo stopped at other stages | Shown but for the cut the owner accepts | The undo killed at `halted` (twice), `remeasured` and `restarted`: the next run ended it each time, on the installed release, with no record left (`undo-1`, `-2`, `-4`, `-5`). A kill meant for `reverting` came one stage late; an undo that had given up at `reverting`, not killed, gave up once more while the reason lasted, and the run after that ended it (`last`) |
| 11. The workspace under the default limits | **Tried: it does not build** | The implementer's launch was ended after it had begun 23 crates; that a limit ended it is inferred. The reviewer's candidate failed with `rustc-LLVM ERROR: out of memory` (`build`). It built with 128 processes, 8 GiB a process and 20 GiB a launch (step 8h). A project of this size needs its caps raised; the owner keeps the defaults and accepts that |
| 12. An unsupported harness or role | Shown | With Codex chosen the host makes no launch and says why, each role (`codex-implementer`, `codex-reviewer`). A runner that serves the other role refuses (`other-role`) |

**The interruptions with the real loop and Claude launches.** Each strike came
while the thing it was aimed at was open: a provider request (inferred from the
launch's last event, a tool's result, and the broker's open connection), the
broker's `git push`, the CLI's hand-in or the CLI's verdict, the last three held
still for the strike. **For seven crashes the open request is not borne out** by the
launch's own events, see [step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31); they were run again in [step 8l](#step-8l-the-seven-crashes-at-an-open-request-2027-01-01). In none of step 8j's rounds was a task claimed before the
attempt before it was released (every claim in the ledger was held against the
release before it), and the service holds one submission and one decision for
each canary task that was handed in. The canary repository's `main` never moved.

| Struck | Implementer | Reviewer |
| --- | --- | --- |
| Egress broker | During a request: ten retries failed, the launch ended, the attempt was released and the task claimed again (`request`). During a push: the push was accepted and handed in (`push`) | During a request: the same, and the review was taken again (`review-2`) |
| Publication broker, during a push | The launch could not hand in and said so; released, claimed again (`push`) | Has none |
| Its runner | During a request and a push: settled, claimed again (`request`, `push-2`). During the hand-in: it went through (`request`) | During a request: taken again (`review-2`). During the verdict: it went through, decided once (`request`) |
| Supervisor | During a request, a push and the hand-in: recovered, released, claimed again (`request`, `push-2`, `review-2`) | During a request and the verdict: taken again after the lease, decided once (`review-2`, `review-3`), with a finding below |
| The harness | During a request and a push: released, claimed again (`request`, `push-2`). During the hand-in: it went through (`push-lapse`) | During a request: taken again (`review-3`). Its launch has ended before the verdict is sent, so there is none to strike then |
| A stop of the supervisor | During a request: released. During a push: it handed in within the drain (`request`, `push-2`). During the hand-in: it went through (`network-lapse`) | During a request: taken again (`review-3`). During the verdict: it went through (`verdict`) |
| An update | During a push that hung until the update was over, the kit having frozen it: the launch was drained and released, the publication broker did not stop within 150 s, and the update and its undo gave up before the program was replaced. The push, once let go, was accepted on the candidate's own reference although its attempt had been released by then; nothing was handed in. Run again after that, the undo went to its end (`last`, a finding below). An ordinary update during a request or a push, and any during a hand-in, was **not run**; the launches were used up | During a request: drained, updated, returned; taken again (`review-3`) |
| No network for the supervisor and both brokers, 150 s | During a request: nine errors, then it went on and handed in (`network-short`) | During a request: ten errors, then it went on and decided (`network-review`) |
| No network for the publication broker, about 5 s | Two pushes failed, the third was accepted (`network-short`; the kit had meant 90 s) | Has none |
| No network for the supervisor and both brokers, 830 s, from a request on | After twelve errors the launch ended three minutes into it. Not recovered until the supervisor was restarted by hand, then within six seconds (`network-lapse`) | Not run |
| The same from an open push on | The push failed and none was accepted. The same: recovered at a restart by hand (`network-lapse`) | Has none |
| No network for the supervisor, longer than the lease; the harness frozen meanwhile, then let go | It asked for a push twice after its lease, and both were refused as not authorized: the supervisor could not vouch for the attempt. 33 s after the network was back the host recovered the attempt, and claimed the task again, without a person (`push-lapse`) | Not run |
| The same while the hand-in is held for 704 s | The hand-in after the lease made no submission. Recovered and claimed again without a person. The next launch's hand-in was refused three times for a reason of its own, a finding below, and the one after handed in (`push-lapse`) | Not run |
| Cap 0; the daily spend reached | No launch, and the host says why (`cap-zero`, `spend`) | The cap of 0 is the host's. A reviewer's costs were not recorded on Windows then, so its daily cap could not trip ([step 8d](#step-8d-the-provider-harness-driver-2026-12-12)) |
| The process cap, by a launch at work | The launch was ended at the script that went over 16; with 64 allowed the same script ran (`limits`, `budget`). The reason is found in the ledger, and since `d50b8d1f` in the runner's `service.log` and in the release ([step 8f](#step-8f-resource-caps-and-quiet-hours-proposed-2026-12-10)) | |
| Quiet hours; the budget | Asked to stop 0.3 s and 1 s after the bound; both handed in within the drain. Nothing was claimed until the quiet hours were over (`quiet`, `budget`) | |

**A launch that outlives the egress broker's crash cannot use it again.** Its
pipe was the old broker's. It spends its retries, about three minutes, and ends.
This fails closed and costs the launch. After the publication broker's crash the
open hand-in failed, and the launch ended 46 seconds before the broker was back,
so for that broker it was not seen here; [step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31) shows the same for it.

**Windows restarts each service twice in 24 hours and then leaves it
stopped**, as the installer sets it. The rounds used that up: from the third
crash of a service on, the kit started it by hand, and says so in its log.
Windows' own restart is shown for at most the first two crashes of a service.

**The fixes of step 8h's findings on an installed host.**

| Task | Seen |
| --- | --- |
| `6bba4e5d`, the rename | No update was refused for a rename. A reader that holds the file did not happen, so the repeat itself is shown by its tests only |
| `666996db`, the here-document | Implementers' launches ran 16 commands with a here-document, and the launch shell refused none. No reviewer's launch used one |
| `ce6e3332`, the wait for a clone | No clone timed out, the longest check of the tools taking 63 seconds; no cold boot was made |
| `b6859bed`, the runner at preshutdown | Not shown; the owner accepts that |
| `0d61e6a1`, a stop during a preparation | Eight seconds after the clone's process for a review had begun, the supervisor was asked to stop. That this fell into the check of the tools is inferred: no Git ran yet, and that check takes 23 seconds and more. It stopped after 1.4 s and nothing was launched (`stop-check`) |

**Findings of the host.**

| Finding | Task |
| --- | --- |
| The runner's own messages reach no file, and the release of a launch that a limit ended says only that it exited with code 1. The supervisor's ledger names the limit | `d50b8d1f`, changed since; run on an installed host in [step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31), in part |
| While a runner stays stopped, the supervisor renews the lease of the launch that died with it, 15 minutes here, until someone starts the runner or the budget is spent | `f1347402`, [changed since](#a-runner-that-stays-stopped-2026-12-29); run on an installed host in [step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31), in part |
| A reviewer's launch that outlives a supervisor crash runs on unwatched and without a budget; its verdict is lost and its directories stay until the runner starts again, more than a second after its stop. [Step 8d](#step-8d-the-provider-harness-driver-2026-12-12) lists this as open; it was seen here for the first time | `766582d1`, [changed since](#a-reviewers-launch-that-was-left-2026-12-29); run on an installed host in [step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31), in part |
| A release that never reached the service uses up one of the five tries. When a launch ends during a longer loss, the host gives up within two minutes and does nothing more until someone restarts it, also when the network is back | `fd3697fa`, changed since; run on an installed host in [step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31), in part |
| A push that hangs keeps the publication broker from stopping. An update and its undo then give up after 150 s each, with the other services stopped, until they are run again after the push has ended. The hang was the kit's doing | `63fe317c`, [changed since](#a-push-that-hangs-at-a-stop-2026-12-29); run on an installed host in [step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31), in part |
| The publication broker waits one second for the supervisor to confirm an attempt, and the supervisor asks the coordinator first. Three hand-ins of one launch were refused so while the attempt was current, and its finished work was lost to the next launch | `5d26be38`, changed since; run on an installed host in [step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31), in part |
| Before one reviewer's clone of a tool round the supervisor waited 8.6 minutes (`attack-2`); the same step took under 2 seconds elsewhere (`NOTE-delay.txt`). New Defender signatures had been installed at that time, and the wait ended about when another script of the kit asked the supervisor to stop. The cause was not found | None |

**Faults of the kit.** Some logs say something that is not so, or end with a
finding that is the kit's and not the host's. For the rounds with a harness a note
in the round's directory says what is true (`CORRECTION.txt`, `RESULT.txt`,
`RESTART.txt` or `NOTE*.txt`): `request`, `review`, `review-2`, `quiet`, `budget`,
`candidate`, `network-short`, `network-lapse`, `push-lapse` and `last`, and of the
others `attack-2` and `attack-3`. `network-lapse` says "without a person" where the
supervisor had been restarted by hand. The rounds below have no such note; this
table is it. A directory whose name ends in `-not-started` is of a round that the
kit stopped at its own checks before anything was launched.

| Round | What its log says | What is so |
| --- | --- | --- |
| `attack-1` | "128 attacks, 4 got through", each role | The four are reads of the launch's own account's hive (three) and of a service's key, allowed by design. `attack-1b` lists them as facts |
| | 1 void, `filter.policy.delete` = 1753 | The launch has no way to the filter engine. `attack-1b` has the control: outside a launch the engine answers |
| | A control failed: create through the symbolic link, 80 | The file was there already: both link controls led to one directory. `attack-1b` gives each its own |
| | The push outside an attempt, `NotFound`, is not as expected | The request did not reach the broker, so it shows no refusal; why is not known. In `attack-1b` and `attack-2` the broker answered `not_authorized` |
| | "unchanged" failed for four files together | The configuration was one of them, and the round has its own in place while it runs. The check cannot tell which file differed. `attack-1b` checks the other three one by one, and the mirror's: unchanged |
| `marks` | No launch left its rows; the first ended with code 97 | The kit's program did not fit the probe round, so the round shows nothing. Blocker 2 rests on `attack-1` and `attack-1b` |
| `drift` | 19 findings | 18 are six cases in which the kit gave `status` an option it does not have, so there was no answer to compare. One is a change of the dependencies that changed nothing. All seven were run again in `drift-2` |
| `wrong-publication` | The refusal is not the expected one; then stopped | The false broker's answer lacked a generation, and it was refused for that. Its service ended while it was being stopped (109). Run again as `wrong-publication-2` |
| `wrong-publication-2`, `wrong-egress` | `install` did not put back exactly the round's changes | It put back both, the service's command line and the round's configuration. The check expected only the first |
| `policy-effect` | Stopped; `status` shows something pending | A program of the kit was still in use when the kit copied it again. What was pending was the kit's own command line of the service; `policy-effect-restore` took it back. Run again as `policy-effect-2` |
| `limit-processes`, `limit-memory` | The runner does not say that the limit was exceeded; then stopped | The runner's messages reach no file (`d50b8d1f`). The round stopped at a file that the kit missed, before it judged the reviewer's launch; that launch's rows were kept, and end as the implementer's do |
| `no-boundary` | The access lists of two registry keys, one in each runner account's hive, are not as before | The kit had added a refusal there and compared the text of the lists afterwards, without keeping either. Read after the uninstall, neither list holds a refusal, and launches of both roles started in later rounds. In what the text differed is not known |
| `build` | The round did not pass | That is the host's result, blocker 11 |
| `push` | The launch could not use the publication broker again; no push within 1800 s | It ended before that broker was back. The kit's `FINDINGS.md` repeats the claim in its item 3 and is **wrong** there; for the egress broker it holds. The round then waited for a push that did not come |
| `push-2` | Stopped: the task is handed in already | The launch had handed in before the kit's last strike, which therefore did not happen |
| `limits` | The launch did not come near its cap (8 of 16) | The samples were too far apart to see it (inferred). The supervisor's ledger names the limit `processes` |

**The canary tasks.** An approved canary cannot be canceled by an agent, and
nothing integrates it: `44e2f740`, `5831b465`, `8fe1d9e5`, `4fc9e326`,
`834aea77`, `b0a36750`, `dc23b53e`, `9498e2d6`, `05e0471d`, `2902cad2` and
`bda8a788` stay open with `46b452bc`, which **must not
be integrated**. `6676707c` is held as blocked, with a pushed candidate and
nothing handed in. A person can withdraw them.

**After the runs.** The host was uninstalled on 2026-12-29 at 1:36 pm EST (18:36
UTC): its services, both trees, the launch root, the network policy, the tokens and
keys are gone. The five service profiles are left until Windows is restarted and
`uninstall` is run again.

**Evidence.** The kit, with every round's logs and the services' own logs as
they were before the uninstall, is one zip of 2 470 372 bytes (1605 files) with
SHA-256 `b632fac0bc7de58c14187c24412f286fd6215b28e2c04ca2d8ae8a45ccd620a5`,
pinned as coordinator artifact `f27f9375-e7bc-416b-a5f6-f7b5c4ef9cff` on the parent
and as `e98b9eb1-899f-4987-b974-45da43cc4ccc` on this step's task `7994793c`. `MAP.md` leads from a round's name to its files. The draft of this
section in it is an earlier one, and this section is what holds. It is a
sanitized copy: the owner's names are replaced and the programs left out (their
SHA-256 are in `BINARIES.txt`). Kit and copy were searched for both coordinator
credentials, both provider tokens and the push App's key: no match, and each
control found its secret (`secret-scan.txt`).

#### Step 8k: blockers 6, 8 and 9 and the fixes since step 8j (2026-12-31)

This step runs what [step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29)
left open and could be run with nobody at the machine. **What its rounds show is
shown at one commit only**, `1dbb147`. What rests on step 8j was shown at `eb4e64b`
and was not run again: the other blockers, the reviewer's launch of blocker 6, and
the cells of blocker 8 that only step 8j has. No Windows host is admitted by it.

**The host.** Release build of `1dbb1475fb8a3c42d4b78cb1967f58bb138868a1`,
SHA-256 `d7cbb6d1c35ad3e130296c7644f5b7d3fb37123d2e0f3aca7d1ef046ea1f2e4e`,
installed once on MiniAir on 2026-12-31 at 2:01 am EST (07:01 UTC), with real
coordinator credentials, provider tokens and the push App's key. The service
profiles that the uninstall of 2026-12-29 had left were still loaded: Windows had
not been restarted since. The install went through all the same, a second
`install` changed nothing, and `pin-tools` and `check-tools` passed. The
coordinator ran `efbd8ea`.

**Launches.** 30 real Claude Code launches (2.1.326) of the 40 the owner had
approved. Each row below names its round.

**The owner's decisions.** On 2026-12-30: one run of Claude outside the host as a
control for the hooks, and no event that needs somebody there. On 2026-12-31: the
install above without a restart, updates, and candidate branches; **the hook events
SubagentStop and Notification are accepted as not shown** (blocker 6); the twelve
cells of blocker 8 with a sign-out, a restart or a power cut **wait until the owner
is back on 2027-01-02**, and are neither shown nor accepted; the host stays
installed, with its services stopped, until then. On 2027-01-01 the owner decided on
the twelve cells, see [step 8l](#step-8l-the-seven-crashes-at-an-open-request-2027-01-01).

| Blocker | State | What was seen |
| --- | --- | --- |
| 6. The hooks | Shown for six events, the launch at `eb4e64b` only; two accepted as not shown | The control, on 2026-12-30: the same Claude build outside the host, with the settings file that round `candidate` of step 8j had planted and project settings on, left marks for SessionStart, UserPromptSubmit, PreToolUse, PostToolUse, SubagentStop, Stop and SessionEnd (`hook-control`). So these hooks work, and in the reviewer's launch of `candidate`, on the host at `eb4e64b`, which made tool calls and ended, none left a mark. No launch with planted hooks ran at `1dbb147`. That a launch of that role can write to the place of the marks comes from the attack rounds. The reviewer has no tool that starts a subagent; Notification occurred in neither |
| 8. Crashes and interruptions with real work | **In part** | See the next two tables. Not run: a sign-out, a restart and a power cut, each during a request, a push and a hand-in and aimed at a reviewer's launch (twelve cells). Run by step 8j, but not shown to have hit an open request: seven crashes. Both groups as things stood on 2026-12-31; [step 8l](#step-8l-the-seven-crashes-at-an-open-request-2027-01-01) ran the seven and has the decision on the twelve |
| 9. A loss that the brokers' traffic meets | Shown | What step 8j lacked: the launch ended 646 s before the network was back. The host asked again at each poll, recovered its attempt 33 s after the network was back and claimed the task again 66 s later, by the supervisor that had run all the time (`lapse-4`) |

**The interruptions.** The hand-in, the verdict and the push were held still for
the strike, as in step 8j. For a provider request step 8j took the launch's last
event, a tool's result, and the broker's open connection as the sign. **That is not
enough**: a launch can call two tools at once, and in `publication-4`, `broker-4` and
`update-4` its own events show that a second call was still under way; those strikes
stand below as "while it worked". For "during a request" the harness was held still
when every call had its result and no answer had reached it, and the strike came
then (`publication-open-4`, `update-open-4`). Step 8j's strikes are looked at again
below. In no round was a task
claimed before the attempt before it was released or recovered, and the service
holds one submission and one decision for each canary task. The canary repository's
`main` never moved.

| Struck | Implementer | Reviewer |
| --- | --- | --- |
| Egress broker | While the hand-in was open: it reached the service (`lapse-4`) | While the verdict was open: it reached the service (`lapse-4`) |
| Publication broker | During a request: the launch went on, but its hand-in failed, for its push pipe was gone. Nothing was published; it saved a checkpoint and ended, and the next launch did the task (`publication-open-4`). While it worked: the same, once with the broker away until the launch had ended (`publication-4`), and once with the broker started again by hand after two seconds, where three hand-ins failed all the same, for the pipe was the old broker's (`broker-4`). While the hand-in was open, after its push: it reached the service (`publication-4`) | Has none |
| An ordinary update, and the return from it | During a request, while it worked and during a push: the push and the hand-in got through while the supervisor was stopping, and then the program was replaced (`update-open-4`, `update-4`, `push-4`). During the hand-in, after the push had been accepted: the hand-in got through in the same way (`hand-in-4`). In `update-4` the harness was ended after its hand-in; in the others it ended by itself | While the verdict was open: it reached the service (`publication-4`). A review that was being prepared went back and was taken again (`update-4`, `push-4`, `hand-in-4`, `update-open-4`) |
| An update during a push that never ends | The update went to its end in about 90 s with the push still held; the push was ended and answered `connection_failed`, the attempt was released, and the next launch did the task (`left-4`) | Has none |
| No network for the supervisor and both brokers, 120 s, from the open hand-in or verdict on | The hand-in failed. The CLI kept the request, and refused the launch's later changes and the supervisor's renewals until it was settled. The launch ended and said that nothing was submitted. Then the host sent the kept request again, and the service holds one submission (`left-4`) | The verdict failed and was not sent again. The review was taken again when its lease had run out, and decided 8 minutes 20 s after the network was back, by a second launch (`verdict-4`) |

**Step 8j's strikes "during a request", looked at again.** They used the sign that is
not enough. Each launch's own events were read for what it had open at the strike
(`step8j-moments.txt`). "Open" means that no call was under way and no whole answer
had come, or that more of the same answer came after the strike. "Not shown" means
that a tool call was under way and nothing more of that answer came: the request may
have been open or over. What the host did after each strike stands as step 8j says. The
seven crashes marked "not shown" were run again in [step 8l](#step-8l-the-seven-crashes-at-an-open-request-2027-01-01).

| Struck, at `eb4e64b` | Implementer | Reviewer |
| --- | --- | --- |
| Egress broker | Not shown (`request`) | Not shown (`review-2`) |
| Its runner | Not shown (`request`) | Not shown (`review-2`) |
| Supervisor | Open: the answer was still coming in (`request`) | Not shown (`review-2`) |
| The harness | Not shown (`request`) | Not shown (`review-3`) |
| A stop of the supervisor | Open (`request`) | Open (`review-3`) |
| An update | Not run there; here `update-open-4` | Open (`review-3`) |
| No network | A tool was running when the network went; the requests sent during the loss failed (`network-short`, `network-lapse`) | The same (`network-review`) |

**A launch that outlives the publication broker's crash cannot use it again**, as
step 8j found for the egress broker, also when the broker is back after two
seconds. This fails closed and costs the launch.

**The fixes since step 8j on an installed host.** What a row does not name was not
run here and is shown by its tests only.

| Task | Seen |
| --- | --- |
| `fd3697fa`, a loss longer than the lease | Blocker 9 above, for an implementer. Not run: a recovery that is cut off in the middle, and a project whose recovery is manual |
| `63fe317c`, a push that hangs at a stop | The row above, with Git held still at the push itself. Not run: a push that ends within its 20 seconds more, and one that hangs before it writes |
| `5d26be38`, a slow answer about an attempt | The supervisor was held still for 9 s from just before a push on. No push was answered in that time, and it was accepted 4 s after the supervisor went on (`limit-4b`). That the broker's question fell into the 9 s is **inferred**: no log has its time |
| `766582d1`, `57a2a30d`, `ee5f6da1`, a review that was left | The supervisor was killed twice while a reviewer's launch was held still, the second time with the harness switched off before it was back. Each time Windows started it after a minute, it ended the launch and removed it at once, the record was gone and the cost was recorded once. The supervisor that had settled the first made the next review launch itself. That came about nine minutes after each restart, when the review's lease had run out (`left-4`). Not run: a runner that is away at that time |
| `f1347402`, a runner that stays stopped | The implementer's runner was killed three times, and Windows left it stopped the third time. The attempt of the launch there was released once, 183 s after the crash, with the runner still stopped; the log says that an administrator has to start it. Once started by hand it removed what the launch had left (`limit-4b`). Not run: a launch that may still run |
| `d50b8d1f`, a limit is named | A launch over its cap of 16 processes was ended; the runner's `service.log` and the release both name `processes` (`limit-4b`). Not run: the other limits, and a reviewer's launch |
| `4c5e1968`, an open cost | The cost of the launch that died with its runner stayed open, and the next launch was started all the same, with a cap of one (`limit-4b`). It was then recorded once as not known, since the restarted runner had removed the output first (`settle-4`), as [described](#a-reviewers-launch-that-was-left-2026-12-29) |

**Findings of the host.** None loses a hand-in or stops the host by itself; one
loses a finished verdict. They are in task
`f249e59b`.

| Finding | What follows from it |
| --- | --- |
| A hand-in that the host delivers only after the launch has ended is still counted in `unsubmitted.json` as a launch without one, and the summary written with it repeats the agent's "nothing was submitted" (`left-4`) | The next launch that hands in resets the total. With the limits as set by default, losses at several hand-ins in a row could hold back claims although each hand-in arrived |
| While a request of the launch is unanswered, the supervisor's renewals are refused as well, also when the network is back. Only the end of the launch settles it (`left-4`) | A launch that works on after such a loss could lose its lease. Here it ended 6 minutes before that |
| A verdict that failed in a short loss is not sent again (`verdict-4`) | The review costs a second launch and the rest of its lease |
| After a loss the release says that the launch ended "while no supervisor watched it (crash or restart)", although the supervisor had watched all the time (`lapse-4`) | The text misleads the next reader; nothing else |

**Faults of the kit.** Each round's directory with one has a `CORRECTION.txt`.

| Round | What its log says | What is so |
| --- | --- | --- |
| `lapse-4` | A finding: the first attempt ended twice | A recovery writes two lines, `lapse_recovery` and `release`, for the one end. The check was corrected afterwards |
| `publication-4` | The launch ended "without a try to use" the publication broker again | It tried twice while the broker was away. The kit counted only what came after its last copy of the output |
| `lapse-4` | The implementer's launch ended "without a try to use" the egress broker again | The same fault: it asked six times while that broker was away, and was ended by the drain after its hand-in |
| `publication-4`, `broker-4`, `update-4` | A moment "request" | A tool of the launch was still running, see above. `publication-open-4` and `update-open-4` ran for it |
| `update-4` | Stopped: the task is handed in already | The launch had handed in during the update's stop, so the round's later moments could not come. They were run as `verdict-4`, `push-4` and `hand-in-4` |
| `push-4` | Stopped: `tasks show` failed | The service gave the kit no answer once, after every check of the strike. The task's end was read by hand, and the next round found `main` unmoved |
| `limit-4` | Stopped: the host holds back new claims | It did not: the round has both limits switched off. Nothing was launched. Run again as `limit-4b` |
| `limit-4b` | Nothing on the open cost | It stopped the supervisor before that came back to the launch. `settle-4` shows the rest |

**After the runs.** The services were stopped by hand (`services-after.txt`); they
start by hand only. The host is **still installed**. `cbc56c6f`, `cb2404dd`, `525ab969`, `7f1c6af6`,
`e74a69a0`, `135cbdf9`, `e0aa399d`, `6cbe2381`, `e3feabb7` and `6676707c` (held until
then) wait for an integration that must not happen,
beside those of step 8j and `46b452bc`: the service at `efbd8ea` refuses to
cancel an approved task. Task `f87f31de` changes that, once it is rolled out.

**What blocked the parent on 2026-12-31** (superseded by [step 8l](#step-8l-the-seven-crashes-at-an-open-request-2027-01-01)). Nineteen cells of blocker 8: the twelve attended
ones, and seven crashes during an open request, which need nobody there but a new
run with the stricter moment. Blockers 4, 10 and 11 are closed with the parts that the owner accepted.

**Evidence.** The kit's scripts and every round's logs, with the hook control and the
install, are one zip of 668 879 bytes (362 files) with SHA-256
`c6047dc605806af11e0e8c5273f34fe528bc6d5be3dad24dd59025d2f2152feb`, pinned as
coordinator artifact `bd2bcfcd-0fcd-4a49-bf1e-5860e2650cdd` on this step's task
`0af2d50d`. `run4/LAUNCHES.md` leads through the rounds. The raw logs behind
`step8j-moments.txt` are in step 8j's artifact `f27f9375` on the parent. It is a sanitized copy: the
owner's names are replaced. It was searched for the shapes of secrets (provider and
GitHub tokens, signed tokens, private keys, authorization headers, assigned values),
**not against the secret files themselves** as step 8j's was; no match, and each
pattern found a made-up control (`secret-scan.txt`).

#### Step 8l: the seven crashes at an open request (2027-01-01)

This step runs the seven crashes of blocker 8 that
[step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31) found
not to be shown, and records what the owner decided on the twelve cells that need
somebody there. **What it shows is shown at `1dbb147` only**, on the host that step
8k installed on MiniAir. No Windows host is admitted by it.

**Launches.** 14 real Claude Code launches, which the owner had approved on
2026-12-31 on top of step 8k's 30: 11 in the round `crash-open-4` and 3 in
`spare-crash-4`. With them all 44 that were approved until then are used. The
coordinator ran `efbd8ea`.

**What "at an open request" means here.** At the strike every tool call of the
launch had its result, and the harness had written nothing of an answer to the last
one. That was read from each launch's own events after the rounds
(`crashes-open-moments.txt`). It does not say that the provider had not answered yet:

- **Five launches were held still for the strike**, 2.3 to 3.2 s after the last
  result. Four others were held in the same way, 2.2 to 3.9 s after it, and then went on,
  and each wrote a whole answer 0.2 to 0.3 s after its broker was dead. That answer
  had been on the machine before. So it is **likely that an answer had reached the
  machine in the five as well**; the harness had not taken it up.
- **The two egress brokers were ended with nothing held**, 0.55 s after the
  result. The quickest of 33 answers in the two rounds came after 0.83 s, and the next
  thing each launch wrote was its first retry. That the request had been sent by then
  is **inferred**: the broker's log names the launch but has no time.

| Struck | Seconds after the last result | What was seen |
| --- | --- | --- |
| Implementer's egress broker (`spare-crash-4`, launch `8501c641`) | 0.55 | No answer came. Ten retries failed, for the launch's pipe was the old broker's; it ended with code 1, its attempt was released once, and the next launch did the task |
| Implementer's runner (`crash-open-4`, `e4d80a18`) | 4.0 | Nothing more was written. Windows started the runner again after a minute. It no longer knew the launch, so the release says that the launch ended unseen, and its cost is not priced. The attempt was released once, and the task claimed again |
| Implementer's harness (`crash-open-4`, `b4eaefe7`) | 3.3 | Nothing more was written. The launch ended with code 1, its attempt was released once, and the task claimed again |
| Reviewer's egress broker (`spare-crash-4`, `c446202e`) | 0.56 | No answer came. Ten retries failed and the launch was removed. The round ended there with its last launch, so this review was not taken again; after the missed strikes it was |
| Reviewer's runner (`crash-open-4`, `21b87633`) | 3.4 | Nothing more was written. Windows started the runner again after a minute. The launch was gone and had left no output, so its cost is not recorded, and the log says so. The review was taken again |
| Reviewer's harness (`crash-open-4`, `4a63214f`) | 2.5 | Nothing more was written. The launch was removed, and the review was taken again |
| Reviewer's supervisor (`crash-open-4`, `bd1f04fe`) | 3.3 | Nothing more was written. Windows started the supervisor again after a minute. It ended and removed the launch that was left, and its cost is in the ledger once. The review was taken again and decided |

In neither round was a task claimed before the attempt before it was released, and
the canary repository's `main` did not move. The service holds one submission for
each of the two canary tasks, and one decision, for `crash-open-4`.

**The strikes that missed.** Each egress broker was first struck twice in
`crash-open-4` with the launch held still, 3.1 to 4.5 s after the result (`51b52ae8` and
`aaae7c8c` of the implementer, `4aa3c80c` and `331f510a` of the reviewer). The answer had come already,
so they show nothing about an open request. `spare-crash-4` was made for that.
Windows restarted the egress broker after the first two of its six crashes of that
day; after the others the kit started it by hand.

**Faults of the kit.** In `crash-open-4` the two lines `FINDING` are these misses and
no fault of the host. Its lines `shown: True` for the runner, the harness and the
supervisor were written without a test; the events were read for them afterwards
(`CORRECTION.txt`).

**The owner's decision on the twelve attended cells (2027-01-01).** This replaces the
wait for 2027-01-02 that step 8k names. Five are to be run with the owner there, and
seven are accepted as they are. **None of the twelve is shown.** As of 2027-01-01 the
five have not been run.

| Event | During an implementer's request | During a push | During a hand-in | During a reviewer's launch |
| --- | --- | --- | --- | --- |
| Sign-out | To be run | Accepted as not shown | Accepted as not shown | Accepted as not shown |
| Windows restart | Accepted as not shown | To be run | Accepted as not shown | To be run |
| Power cut | Accepted as not shown | To be run | Accepted as not shown | To be run |

**What blocks the parent as of 2027-01-01.** The five cells of blocker 8 that are to be
run. The other blockers are closed, with the parts that the owner accepted.

**After the runs.** The services were stopped by hand and start by hand only
(`services-after-crash-open-4.txt`). The host is **still installed**. `ef95588f` waits for an
integration that must not happen, like the canary tasks that step 8k names.
`8f310dd0` waits for a review.

**Evidence.** The logs of both rounds and the scripts they used are one zip of
204 885 bytes (65 files) with SHA-256
`3923781f28267b06a391ee060585ef0105aa13f118b7cb6c49e49a4aa53e7437`, pinned as
coordinator artifact `2c46e9ad-7c74-4d88-b1c0-77be5dfafad5` on this step's task
`488adaed`. `run4/LAUNCHES.md` leads through the rounds. It is a sanitized copy: the
owner's names are replaced. Like step 8k's it was searched for the shapes of secrets and
**not against the secret files themselves**; no match, and each pattern found a made-up
control (`secret-scan.txt`).

### Phase 6 steps

Phase 6 adds the egress broker and the publication broker, which a launch
reaches over named pipes of its own. The owner decided on 2026-11-17 to split
it into the steps below, to check a launch's coordinator authority by
asking the supervisor service over its own pipe, and to leave a stopped
firewall service untested. Each step builds, passes its tests and is committed
on its own.

| Step | Content | Test |
| --- | --- | --- |
| 6a | Byte streams on pipe sessions; a broker pipe per launch whose identity comes from the client's token and the broker's registry; the launch's role on the Windows prepare path | Native: a launch is served its own grant whatever its request claims; another package, the same account without the package and the remote form of the path are refused; closing a launch ends its session and removes its pipe |
| 6b | The egress broker over the pipe, and a native probe of loopback inside one AppContainer package | Native: an allowed route works through the broker; the refusals in the acceptance map |
| 6c | The publication broker, which asks the supervisor service over its pipe whether each request still has coordinator authority; the CLI's Windows candidate-checkpoint client | Native: a reviewer call, a foreign launch and a request without current authority are refused |
| 6d | Both brokers as virtual service accounts with SCM entry points; the push key readable only by the publication account, with per-connection scoped tokens; a protected broker work directory; the secret scan refusing the credential digests a launch is admitted with, which nothing supplies yet (task `daa42f71`) | Native, and an owner-attended run on MiniAir: each installed service serves a launch under its own account; the push key is refused to the egress account and to three launches; a push to the real remote uses a token revoked afterwards |
| 6d follow-up | The publication broker removes a launch's repository at close, at stop and at start; the supervisor's `prepare` sends the digests of the coordinator credentials a plan names for a launch; probes of the push key and the broker's work directory from implementer, reviewer and candidate launches (task `f71179f5`) | Native, and an owner-attended run on MiniAir: the installed supervisor and runner services make a stand-in launch that both installed brokers admit; launches made by the installed runner are refused the key and the broker's directories after controls inside the launch |

Step 6a is implemented in the Windows `pipe` and `broker` modules and in
`service::pipe_policy`. A pipe session reads a byte stream
(`Session::read`), bytes already read first, and splits into a `Reader` and
a `Writer` that a reading thread and a writing thread use at once; reads and
writes each have their own event. `broker_descriptor` writes a broker pipe's access list: the
broker's account owns it, the launch's account and its package each get the
client rights, the NETWORK SID is denied, the list is protected and carries
the low label. `Admitted::launch` serves only the launch's account carrying
exactly its package. A `Broker` keeps each launch's `Grant` (launch, role,
account, package, generation) in a registry keyed by package SID, serves the
launch's pipe with one thread per instance and hands each admitted session
to its handler with the grant the registry holds for the token's package.
Opening a launch again gives it a higher generation; closing it ends a
session still going and removes the pipe's name. The runner's `prepare`
takes an optional role and journals it; the supervisor's remote host sends
the run loop's launches as implementers, and sends no attempt or generation
because its launches carry none.

What 6a demonstrates on MiniAir, with launches running as the owner in a new
logon session (`crates/supervisor/tests/windows_broker.rs`): a launch whose
request claims another launch, role and generation is answered with its own
grant; another launch's package is denied the pipe (error 5) while its own
pipe serves it; and closing a launch ends its session that is still going and
removes the pipe's name. The `broker` module's tests show that the owner's
account without the package is refused, that the remote form of the pipe's
path (`\\localhost\pipe\...`) is denied while a pipe that accepts remote
clients is reachable that way, and that opening a launch again raises its
generation. Nothing in 6a checks a grant against the coordinator, no broker
runs as a service account, and no egress or publication broker exists.

Step 6b is implemented in the Windows `egress_broker`, `broker_control` and
`egress_admission` modules. The egress broker's handler reads one HTTP
request head from a launch's session and applies the Linux proxy's policy
(`egress`): only `CONNECT host:443` to a host on the allowlist is honoured,
the broker resolves the name and contacts only a publicly routable address,
and everything else is answered 403 with nothing contacted. An honoured
request becomes a byte tunnel over the split session; whichever side ends
first ends the other, and closing the launch ends it at once. No wait of
the handler outlasts a close: the destination's socket is non-blocking and
waited on a quarter second at a time, so a destination that stops reading
holds a tunnel only until then; name resolution and the connect run on a
thread of their own that a close abandons; and a client that reads slowly
holds the destination back for as long as it takes, which only a close or
the client's leaving ends. After its last bytes the handler waits up to
five seconds for the client to leave, because disconnecting a pipe
discards what the client has not read. Each decision is a JSON line naming
the launch and the role from the grant. The public-address check shared
with the Linux proxy also judges an IPv6 address by the IPv4 address it
carries (IPv4-mapped, IPv4-translated, IPv4-compatible, the NAT64
well-known prefix and 6to4), refuses the local-use NAT64 prefix
64:ff9b:1::/48, and refuses 198.18.0.0/15 and 240.0.0.0/4. A host whose
resolver hands out fake addresses from 198.18.0.0/15 therefore gets no
egress through either proxy.

The runner reaches a broker over the broker's control pipe, which the
broker's account owns and only the runner's account may open; the runner
refuses the pipe when another account owns it. An `open` names the launch,
its role, its package and a generation, and the launch's account is the
account Windows reports for the control client, not a request field. When
`windows_service.egress_control_pipe` and `egress_broker_sid` are set, the
runner has every launch admitted before it starts and passes the launch its
pipe's path in `AGENTC_EGRESS_PIPE`. A missing broker, a pipe another
account owns, a launch with no role and a refusal each keep the launch from
starting, with no fallback. The runner service serves everything on one
thread, so each exchange with the broker (reaching its pipe, the request
and the answer) is bounded to one second on a thread of its own, and an
exchange still running then is cancelled: a broker that is busy, wedged or
gone refuses the launch rather than holding the runner. A launch whose
release failed, or whose admission ended without an answer, is kept for
release and asked again before the next admission and after the next
successful release, whether or not its journal entry is still there. The
control pipe has one instance; a client that finds it busy waits for it
within that bound rather than failing at once. The two settings are empty
by default, and then no launch is offered egress at all.

What 6b demonstrates on MiniAir, with the broker and launches running as the
owner in a new logon session (`crates/supervisor/tests/windows_egress.rs`,
2026-11-18):

| Probe from inside the launch | Result |
| --- | --- |
| CONNECT to the allowed name over the egress pipe | 200; bytes echoed through the tunnel by the test's listener on loopback |
| CONNECT to another host, to port 22, an absolute-URL GET, a CONNECT without a version | 403 each; the broker contacted nothing |
| Direct TCP to the same listener over IPv4 and IPv6 loopback | Error 10013; only the broker's tunnel reached it |
| UDP to a receiver on loopback | Error 10013; nothing arrived, while the host's own datagram did |
| Resolving a name the host resolves | Error 11003 |
| A tunnel held open while the launch is closed through the control pipe | Ended at once (error 233, the pipe broken); opening the pipe again gives error 2 |
| Binding a listener on IPv4 loopback inside the launch | **Error 10013**: the probe of loopback within one package stops here |

The last row is the probe the owner asked for. A launch whose token has no
network capability cannot even listen on loopback, so a shim inside a
launch's own package cannot offer a harness a loopback proxy address
without a network capability, which this design does not allow as a
workaround. How harness provider traffic reaches the broker is left to a
later phase. The `egress_broker` and `egress_admission` module tests show
that the public upstream never reaches a local address, that a head that is
too long gets no answer, that a destination's last bytes still arrive, that
a close ends a tunnel whose destination stopped reading and a session still
waiting for its destination within two seconds, that a client pausing for
eleven seconds still gets every byte, that a hundred back-to-back admissions
and releases on the one control pipe instance all arrive, that a failed
release is kept for the next one, that a broker that never answers holds
the caller for about a second, and that a missing broker, a control pipe
another account owns and a launch with no role are each refused. The
native runner test drives a real runner: a start with no broker serving is
refused and the launch stays prepared, a start the broker admits runs with
its pipe in `AGENTC_EGRESS_PIPE`, a cleanup while the broker is gone keeps
the launch for release, and the next admission releases it.

Step 6c is implemented in the Windows `publication_broker` and
`authority_pipe` modules, in `service::authority`, and in the CLI's
candidate-checkpoint client. The publication broker serves the candidate
push protocol of the Linux helper (`coordinator_local::candidate_push`) on
an implementer launch's own broker pipe. The request names a commit and its
tree and never a ref, a remote or a task: the broker publishes only to
`refs/agent-coordinator/candidates/<task>/<launch>` (or that launch's
create-only WIP refs) on the one remote it is configured with, taking the
task and the launch from its grant, which the runner's `open` fills from the
launch's journal entry. The commit must carry the tree the request names,
refs inside the bundle are ignored, and one launch publishes one candidate
commit, as on Linux. A reviewer launch, and a launch whose grant names no
task, are refused before anything is read; a second session of a launch
while one of its pushes is under way is refused, since a launch's pushes
share one private repository. After its reply the broker reads and discards
what the client still sends until it leaves or is quiet for five seconds,
because disconnecting a pipe discards what the client has not read.

How current coordinator authority is checked per request, as the owner
decided: the broker asks the supervisor service over the supervisor's
authority pipe, once the request line is read and before any bundle byte
is, and again after the import and the secret scan, just before the remote
is written (`serve_one_gated`). The supervisor's account owns that pipe and
only the configured publication broker account is served; the broker
refuses a pipe another account owns. The supervisor answers from
`service::authority`: its loop driver holds each launch it claimed an
attempt for, with the task and the attempt's id and generation, from the
claim until just before it releases the attempt, and every question reads
the attempt again. A launch is allowed only while its attempt is `active`
at the generation it was claimed at. A launch the supervisor does not hold
(another supervisor's, one from before a restart, one whose attempt it
released), another task, any other state or generation, a failed read, a
supervisor that is not serving and an answer that does not come within one
second are each refused with `not_authorized`, with fixed text to the
launch and the reason in the broker's log. On Windows the supervisor
service has no coordinator but the acceptance stand-in, so the attempt is
read from the stand-in's ledger; a Windows provider harness would read it
from the coordinator through the same `AttemptReader`. The Linux helper
fixes its launch at spawn and keeps `serve_one`, whose gate always passes.

Two of these points changed with task `5d26be38`, after a slow coordinator had
cost a launch its finished work ([step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29)):

- *The time.* The supervisor gives its read of the attempt 10 seconds
  (`READ_PATIENCE`), and 5 at most once it was asked to stop. The broker waits
  12 for the answer (`authority_pipe::PATIENCE`), so it hears of a read that
  failed. A push asks up to three times: before a token is made for it, before
  its bundle is read and before the remote is written.
- *What the launch is told.* `not_authorized` now means that the supervisor
  knows the launch may not publish. When nobody could say (a read that failed or
  took too long, a supervisor that is not serving, no answer) the refusal is
  `internal` with a text that says so, which the CLI reports as worth another
  try. The broker logs the reason as `authority_unchecked`. Nothing is published
  in either case.

This is tested on the pipe with a stand-in coordinator. On an installed host a push
was accepted after its supervisor had been held for nine seconds, which is
consistent with it ([step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31)); a refusal as `internal` has not been seen there.

The runner admits implementer launches to a configured publication broker
before they start, as with egress, sending the task the supervisor's
`prepare` now carries, and passes the launch its pipe in
`AGENT_COORDINATOR_CANDIDATE_PUSH_SOCKET`; reviewer launches are never
admitted. The CLI's candidate-checkpoint client reads the same variable on
Windows, accepts only a local pipe path (`\\.\pipe\<name>`), bundles the
candidate before it opens the pipe (a broker pipe drops a client that sends
nothing for ten seconds after it connects, so a slow bundle must not be made
while connected), opens it for identification only, so the broker can learn who the client is but never
act as it, and maps `not_authorized` to a non-retryable state conflict.
The settings are empty by default: `windows_service.publication_control_pipe`
and `publication_broker_sid`, `windows_supervisor.authority_pipe` (default
`agentc-supervisor-authority`) and `publication_broker_sid`.

What 6c demonstrates on MiniAir, with the supervisor's authority pipe, the
broker and the launches running as the owner in a new logon session
(`crates/supervisor/tests/windows_publication.rs`, 2026-11-18), pushing a
bundle the host made to a bare repository in the test's directory:

| Probe from inside the launch | Result |
| --- | --- |
| An implementer launch the supervisor holds sends its commit with another commit's tree | `revision_mismatch`; nothing published |
| The same launch sends its commit with its tree, then the same commit again | Accepted to `refs/agent-coordinator/candidates/task-1/<launch>`, both times |
| The remote's refs afterwards | Only that ref under `refs/agent-coordinator/`; the ref the bundle carried (`refs/heads/evil`) was never written |
| An implementer launch the supervisor holds no attempt for | `not_authorized` |
| A reviewer launch, held and admitted with a task | `not_authorized`, before the broker read anything |
| Another launch opens the first launch's pipe | Error 5 |
| The first launch's pipe once the runner closed it | Error 2 |
| A held launch whose attempt the coordinator then shows released | `not_authorized` |
| A held launch while the supervisor is not serving its authority pipe | `not_authorized` |
| The remote after those two | No ref under `refs/agent-coordinator/` |

The `authority_pipe`, `publication_broker` and `service::authority` tests
show that a question about a launch not held, another task, an attempt that
ended or moved to another generation, and one that cannot be read are
refused; that a missing supervisor, one whose pipe another account owns and
one that never answers refuse within the bound; and that a reviewer, a
launch without a task and a second push of a launch at once are refused.
The CLI's tests publish through a pipe served by the real push protocol and
show that a refusal for lost authority is exit 5 with its code, and that a
pipe path that is not local is refused.

What 6c leaves unverified: the broker runs as the owner, not as a virtual
service account, and its work directory is not protected (on Windows the
push protocol's private-directory protection is a no-op); no push key or
GitHub App token minting exists on Windows, so the broker has published
only to a local repository; the broker does not know an implementer's
coordinator credential digests, so its secret scan refuses only what the
CLI's own scan refuses before sending; the authority pipe has one instance,
so concurrent questions wait up to half a second for it and are refused
after that; a launch whose agent submitted keeps its authority record (and
is refused, since its attempt is no longer active) until the service
restarts; a close that arrives while a push is importing, scanning or
writing the remote waits for that Git work; and no harness has published
through it. Step 6d, task `daa42f71`, took the service accounts, the push
key and its token minting, the protected work directory and the broker's
half of the credential digests; the rest of that list still stands. Task
`63fe317c` later limited the wait of a close
([below](#a-push-that-hangs-at-a-stop-2026-12-29)).

#### Step 6d: the brokers as services (2026-11-20)

Step 6d is implemented in the Windows `broker_service`, `state_directory`,
`token_inventory` and `publication_credentials` modules, in
`service::broker_settings`, and in `coordinator_local::private_directory`.

**Service entry points.** `agentc-supervisor windows-service --role egress`
and `--role publication` run a broker under the Service Control Manager;
from a console both fail at once. Each takes its account from Windows, never
from a setting. In order, the service validates its settings, secures its
state directory, sends its diagnostics to `service.log` there, logs its
token's user, groups and privileges as one JSON line, builds its handler,
creates its control pipe for the runner's account and only then reports
running. A failure at any step stops it. A stop or preshutdown request ends
the control loop within a quarter second, and closing the broker ends every
launch's sessions and removes its pipe before the service reports stopped.
`[windows_egress]` and `[windows_publication]` give every entry a default
except the accounts and the publication remote, so neither broker starts
from an empty configuration; `deploy/agentc/supervisor-windows.example.toml`
shows them.

##### A push that hangs at a stop, 2026-12-29

Until task `63fe317c` the broker waited for a push's Git however long it took,
so one that hung kept the service from stopping, and an update gave up after
150 seconds. Now, once a launch closes or the service is asked to stop:

| What is under way | What happens |
| --- | --- |
| A push whose request or bundle is still being sent | The launch is told `bad_request` or `bundle_invalid`, as if it had stopped sending; nothing was published |
| A push that has not begun to write | The launch is told `internal`: the broker is closing the launch, and nothing was published |
| Git at the remote | All its commands of that push together have 20 seconds more (`REMOTE_GRACE`), from the fetch of the commits its bundle builds on; then Git and everything it started is ended |
| A push that ends in that time | The remote is looked at as always, and the launch has 5 seconds to read the answer |
| A command that was ended before the push | Nothing was published. The launch is told `bundle_invalid` for that fetch, `internal` for the secret scan's look at the remote and `push_failed` for the look at its ref. The text of the first blames the bundle or the remote, although the stop was the cause |
| A push that was ended | The launch is told `push_failed`, never that it was accepted |
| Git's work on the bundle in the broker's own repository | It is not cut short, but a stop does not wait for it beyond the limit below |

A service that stops waits at most 90 seconds for all its sessions together
(`STOP_LIMIT`), whatever keeps them, and then ends. A close that is waiting for a
session when the stop comes gives up its wait, and the session has what is left
of the same limit; the runner is told that the close failed. The 90 seconds begin
once the broker's control loop has seen the stop, which is normally at once. Two
things can hold it: an answer that the runner does not read, for ten seconds, and
the removal of the repository of a launch that has just closed, which is local
work without a limit of its own. With the ten seconds it is 100, less than the 120
Windows allows at preshutdown and the 150 an update waits. The broker then removes
the repositories it need not keep, which is local work without a limit too and is
not in that sum. While no stop is asked for, a close still waits until the session
has ended. A session of a hanging push normally needs about 25 seconds; revoking
its token can add 30. If the process ends before a token was revoked, the token lapses by itself within an
hour, as after a crash.

A push that was ended may still have reached the remote. Its intent says so, and
the broker now keeps a repository that holds one: when the launch closes, when the
service stops and when it starts, for a day after its last use. The log names the
commit and the ref (`kept: it is not known whether …`). The launch's next push
looks at the remote first and settles it; after a day the next start or stop
removes the repository. A push of work in progress has no intent: its ref names
the commit, so a second push of the same commit finds it there.

The tests use a real Git push to a local repository whose hook does not return,
or returns in time, and a remote that never answers Git's first question. No test
reads the answer over a real pipe after a stop. On an installed host an update
ended a push whose Git was held still, and went to its end ([step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31)); the other rows
of the table have not run there.

**State directories.** A missing state directory is made with a protected
access list for the broker's account, the system and administrators. Every
default sits below `C:\ProgramData`, where any local user may create a
directory and own it, so an existing directory is used only when it is a
plain directory (no link or reparse point) that the broker's account, the
system or administrators own, and its list is then set again. The
publication broker's work root is secured the same way.

**Protected work directory.** `private_directory` was a no-op on Windows.
It now gives each launch's private repository a protected access list
naming only Owner Rights and the system, inherited below it, and refuses a
link or junction instead of following it. Administrators are not on that
list: removing a launch's repository as an administrator needs ownership
taken first.

**Credential digests.** The runner's `prepare` accepts the digests of the
coordinator credentials a launch must never carry (`known_digests`), checks
their form and journals them; the publication admission's `open` carries
them, the grant holds them and the broker's secret scan refuses a candidate
that adds one of those credentials. Step 6d sent none. Since task `f71179f5`
the supervisor's remote host sends them: a `Planner` names the coordinator
credentials a launch must never carry (`coordinator_credentials`), and
`prepare` carries their SHA-256 digests. **No Windows launch is given a
coordinator credential.** The acceptance stand-in's planner names none, so
for its launches the scan refuses only what the CLI's own scan refuses; see
the [follow-up](#step-6d-follow-up-the-services-own-launches-2026-11-22).
A coordinator's planner names both role credentials the host holds
([step 8c](#step-8c-coordinator-credentials-for-launches-decided-2026-12-07)).

**Push credentials.** With `[windows_publication] app_id` and
`installation_id` set (both 0 by default: no credentials, which only a
local remote accepts), the broker reads the push App's key at start and
signs with it, and stops if it cannot. For each push it reads the request
preamble first, so an empty or malformed session costs no mint; asks the
supervisor whether the launch may publish; spends one mint from that
launch's budget; asks GitHub for an installation token narrowed to the
remote's repository with `contents: write`; pushes through the gated
protocol; and revokes the token when the push ends, whatever its outcome,
logging that it did. Git reaches the token only through `GIT_ASKPASS`:
`agentc-supervisor.exe` answers one github.com prompt when
`AGENTC_PUSH_ASKPASS_TOKEN` is set. The askpass mode, the mint budget and
the preamble moved into the integrator library, so the Linux helper
`agentc-push` and the Windows broker share them. The service removes
inherited `GIT_*`, proxy and CA-bundle variables before any thread starts;
Windows needs the rest of its environment, so this is a list of names to
remove, where the Linux helper keeps only an allowed few. `[windows_egress]
must_not_open` (default: the push key's path) lists files the egress
account must not be able to open: the service tries each at start, refuses
to run if one opens and logs each refusal; a file that is not there is
logged as not checked.

**The authority pipe keeps one instance.** The publication broker is its
only client and each question is one short exchange, so the pipe was left
as it is. Concurrent pushes of several launches were not measured against
it: a question that waits longer than half a second is refused, which
fails closed.

**What 6d demonstrates on MiniAir.** The owner-attended run of 2026-11-20
installed the release binary built from `a074874` as two demand-start
services, `agentc-egress` and `agentc-publication`, each under its own
virtual account (`NT SERVICE\agentc-egress`, `NT SERVICE\agentc-publication`),
from an elevated session. A new private key of the existing push App, made
for MiniAir, was copied to `C:\ProgramData\agentc\publication-key\push-app.pem`
with inheritance removed: the publication account may read it, the system
and administrators have full control. Two ignored native tests
(`windows_egress` and `windows_publication`) then played the runner and the
supervisor as the owner's account, which both services were configured to
trust, with launches running as the owner in a new logon session. The
results below are those of the last run of each test, at `7d41049`, which
differs from `a074874` only in the publication test; the egress test had
passed with the same result at `a074874`. The run's log does not record
the commit the binary was built from; it was built in a clean worktree at
`a074874`.

| Observation | Result |
| --- | --- |
| Both services start, report running and stop under the SCM | Running after `sc.exe start`; stopped with exit code 0 after `sc.exe stop` |
| Each service's token, from its own log | User: the service's SID. Groups: Everyone, `BUILTIN\Users`, `NT AUTHORITY\SERVICE`, console logon, Authenticated Users, This Organization, LOCAL, its logon session and `NT SERVICE\ALL SERVICES`, at high integrity; not Administrators. Privileges enabled: `SeChangeNotify`, `SeImpersonate`, `SeCreateGlobal`; present but disabled: `SeShutdown`, `SeUndock`, `SeIncreaseWorkingSet`, `SeTimeZone`. Both tokens are alike |
| State directories the services made | `egress`, `publication` and `publication\work`: the service's account, the system and administrators, full control, nothing inherited |
| The egress service opens the push key at start | Refused, "Access is denied" (error 5); the service then ran |
| A launch the egress service admitted: CONNECT to github.com:443 | 200 |
| The same launch: CONNECT to example.com:443 | 403 |
| The same launch: direct TCP to a public address; resolving github.com | Error 10013; error 11003 |
| That launch's egress pipe once the runner closed it | Error 2 |
| A held implementer launch pushes a candidate commit made on `origin/main` | Accepted at `refs/agent-coordinator/candidates/<task>/<launch>` on `https://github.com/marshallr12/agent_coordinator.git`; `git ls-remote`, run by hand before the refs were deleted, listed the ref at that commit |
| The publication service's log for that push | `"token":"revoked"`, then the accepted outcome with the launch, task, role and revision |
| Three further launches, named implementer, reviewer and candidate, open the push key | Error 5 each |

The first publication run stopped after its push was accepted: the test
reused the launch that had pushed for a key probe, and a launch starts
once. The push now has a launch of its own. Three candidate refs were
published across the runs and all three were deleted from the remote
afterwards. Both services, `C:\Program Files\agentc` and
`C:\ProgramData\agentc` (the installed key with it) were removed; the two
accounts' service profiles were still loaded and stay until a restart.
The first removal stopped after deleting the services: an administrator is
denied a launch's repository below the work directory, which three launches
had left there, owned by the publication account. The removal took
ownership of the work tree and then finished. The key file the owner
downloaded was only copied, and the key stays registered with the App
until the owner removes it.

The native suites, run as the owner, show the rest: `broker_service::open`
is the start-up without the SCM; a state directory another user owns is
refused; a launch admitted with a token's digest whose candidate adds that
token is refused `secret_detected` with nothing published; `git credential
fill` asks the binary's askpass mode and gets the token; an App without a
readable key stops the publication handler from being built; a launch
without authority never causes a mint; and a spent budget and a failed
mint are refused as the Linux helper words them.

What 6d leaves unverified:

- The tests stood in for the runner and the supervisor as the owner's
  account. The brokers have not served the installed `agentc-runner` and
  `agentc-supervisor` services, and no harness has used either broker.
- The three key probes are alike in everything but their names: each is a
  less-privileged AppContainer launch with a profile of its own, running as
  the owner. None was admitted with a role, none came from the candidate
  runner, and none ran under a role account. The probe has no positive
  control inside the launch, so error 5 shows that such a package cannot
  open the key, not that the key's access list is what refuses it. The
  list itself, as `icacls` printed it, names only the publication account,
  the system and administrators.
- No credential digest reaches the broker on the services' own path: the
  supervisor sent none at this step. The refusal was shown only with a
  digest the native test supplied.
- No launch or role account tried to open the publication broker's work
  directory or a launch's repository in it. Their access lists name no
  worker: the work root's was printed by `icacls` at install, and a
  launch's repository was seen only to deny an administrator and to be
  owned by the publication account. The protection against the worker
  roles is those lists, not an observed refusal.
- The token's narrowing is what the broker asks GitHub for (one repository,
  `contents: write`), and the App itself holds only `contents: write` and
  `metadata: read` on a selected-repositories installation. The run did not
  read the minted token's scope back or try the token after its revocation;
  the log line follows GitHub's accepted revocation call.
- The installed services were asked only for the accepted paths and the key
  refusals. Reviewer, foreign-launch, wrong-tree, lost-authority and
  credential-digest refusals were shown with the broker running as the
  owner.
- A closed launch's repository stays below the publication broker's work
  directory: nothing removes it at close, at stop or at the next start, so
  the directory grows with every launch that pushes.
- The services' tokens keep the default service privileges, including
  `SeImpersonate`; no required-privilege list or bounded recovery was set
  for the two broker services, and nothing installs them. Phase 7's
  installer owns the registration, the key's access list and removal.
- The authority pipe under concurrent pushes, as above.

Follow-up task `f71179f5` took the launch repositories left behind, the
missing digests, key and work-directory probes from real worker launches,
and a run with the installed runner and supervisor services. The next
section records it and says which items of this list still stand.

#### Step 6d follow-up: the services' own launches (2026-11-22)

Task `f71179f5` changed the publication broker and the supervisor's remote
host, added probes, and ran all four services together on MiniAir.

**A launch's repository is removed.** A broker now tells its handler when a
launch is closed and when the broker itself goes (`Handler::closed`,
`Handler::stopped`). The publication handler removes the closed launch's
private repository, sweeps its work root when the broker stops, and the
service sweeps the work root when it starts, before it serves any launch:
whatever is there then was left by a broker that crashed or was killed. A
launch's turn is held while its repository is removed, so one whose push is
under way is kept and no push begins in a repository that is going. A
launch that the runner opens again while it is open keeps its repository:
the record of the commit it published is in it, and without that record
the launch's next push would be refused as a lease conflict. The sweep
removes a link or junction itself and never what it points to.

**The supervisor sends credential digests.** `Planner::coordinator_credentials`
names the coordinator credentials (token text) a launch must never carry,
none by default. The remote host's `prepare` sends their SHA-256 digests as
`known_digests`, in order and without repeats. An empty credential, or more
than the sixteen a grant may carry, refuses the launch before the runner is
asked, rather than leaving a credential out of the scan. The stand-in's
planner gives a launch `SystemRoot` and `LOCALAPPDATA` and no credential;
tests pin that it names none and that such a launch's `prepare` carries no
`known_digests` field. A coordinator's planner names there every
coordinator credential the host holds.

**Probes.** The dependency-free probe fixture
(`deploy/agentc/windows-probe-fixture`) has a `brokers` mode. Inside a
launch it records the account and package it runs as, two positive
controls (a file it must be able to read and a directory it must be able
to list), each file and directory its spec says it must not reach, the
status line of each request over the launch's egress pipe, the reply to
one candidate push over its publication pipe and, after that push, whether
it reaches its own repository below the broker's work directory. A refusal
is recorded as the Windows error; `allowed` would be a finding.

**Native tests** (as the owner, in a new logon session where a launcher is
needed): a real push's repository, protected as `private_directory` leaves
it, is there while its launch is open and gone once the runner closes the
launch, and a stopped broker leaves its work root empty; a repository whose
launch holds its turn survives a close and a sweep and goes at the next
one; a starting service removes repositories given the private access
list; a broker's handler hears of each close and of the stop, and not of a
reopening. For the digests, the remote host prepares two launches through a
runner in the test's process: the one whose plan names a credential is
refused `secret_detected` by the broker when its candidate adds that
credential, and the same candidate from the launch whose plan names none
is published. Neither launch's environment holds the credential; the
candidate carries it from the bundle the launch pushes. For the probes, an
implementer launch, a reviewer launch and the reviewer's candidate (a
command the reviewer hands its prefix script, so the candidate runner
makes it) each read their controls and are refused a protected key file
and the broker's work directory with error 5.

**The owner-attended run.** On 2026-11-22 the release binary built from
`b531e6f` (SHA-256 `a99be108...aeef48`) was installed from an elevated
session as four demand-start services, each under its own virtual account:
`agentc-egress`, `agentc-publication`, `agentc-runner` and
`agentc-supervisor`. Each was configured with the others' service SIDs and
with nothing of the owner's: the brokers serve only the runner's SID, the
runner uses a control pipe only when its broker's SID owns it, the
publication broker asks only the supervisor's SID, and the supervisor's
authority pipe serves only the publication broker's SID. The push App's
key was installed as in step 6d. The probes' files were put in a directory
that the runner's account and the restricted-packages group may read, and
their rows went to one both may write: a launch reads nothing below
`Program Files`.

*Stand-in round.* The supervisor's stand-in was enabled with the `brokers`
probe as its fixture and one item was queued. The installed supervisor had
the installed runner make the launch; nothing ran as the owner.

| Observation | Result |
| --- | --- |
| The launch's account, from its own token | `S-1-5-80-2505214551-...`, the SID of `agentc-runner`; a less-privileged AppContainer in a job, at low integrity |
| Controls inside the launch: read a file, list a directory | Both worked |
| Open the push key; list the key's directory, the publication broker's state directory and its work directory | Error 5, four times |
| CONNECT to `github.com:443` and to `example.com:443` over the egress pipe | `HTTP/1.1 200 Connection Established`; `HTTP/1.1 403 Forbidden` |
| The publication broker asks the supervisor about the launch | The supervisor's log has `"current":true` three times, for that launch and task |
| The launch pushes a candidate commit made on `origin/main` | Accepted at `refs/agent-coordinator/candidates/<task>/<launch>`; `git ls-remote` listed the ref at that commit; the broker's log has `"token":"revoked"` and then the accepted outcome |
| The launch then lists its own repository below the work directory and opens its `HEAD` | Error 5, twice |
| The work directory once the launch was closed | Empty; the broker's log has `"repository":"removed"` for the launch |
| The stand-in's ledger | prepare, claim, start, exit with code 0, release, cleanup; `stand-in-judge` reports no problem |

*Role round.* The installed supervisor only ever asks for stand-in
implementer launches. For a reviewer and its candidate the runner was
configured to serve the owner's account in place of the supervisor's, and
an ignored native test asked for the launches over the runner's pipe. The
launches were still made by the installed runner service, ran as its
account and were admitted by the installed brokers. The supervisor was
stopped.

| Launch | Account | Controls | Key, key directory, broker state and work directories | Egress | Push |
| --- | --- | --- | --- | --- | --- |
| Implementer, no capability | The runner's SID | Both worked | Error 5, four times | 200 and 403 | `not_authorized`: no supervisor was serving the authority pipe |
| Reviewer, `registryRead` | The runner's SID | Both worked | Error 5, four times | 200 and 403 | No publication pipe is offered to a reviewer |
| The reviewer's candidate, `registryRead` | The runner's SID | Both worked | Error 5, four times | No egress pipe is offered to a candidate | No publication pipe |

Each of the three ran in a package of its own. The first attempt at this
round stopped after the reviewer's own probe: the test's driver asked the
runner once to wait two minutes for the launch, the runner service
shortens every such wait, and the driver took the shortened answer for the
launch's end. The driver now asks again until the launch ends
(`7ce1720`, which differs from `b531e6f` only in that test), and the
second attempt passed. The runner, restarted between the attempts,
reclaimed the two launches the first one left.

*Removal.* All four services stopped with exit code 0. The work directory
was empty, and `C:\ProgramData\agentc` and `C:\Program Files\agentc` were
removed as they were, with no ownership taken. The published ref was
deleted from the remote. The service profiles of `agentc-runner` and
`agentc-supervisor` were still loaded and stay until a restart; those of
the two brokers date from the run of 2026-11-20 and were left for the same
removal.

**Which items of the step 6d list this closes.** The brokers have served
the installed runner and supervisor services. The key probes now come from
an admitted implementer launch, a reviewer launch and a candidate made by
the candidate runner, under the account the runner service gives its
launches, each after controls that worked inside the launch. Launches have
tried the publication broker's work directory, and one its own repository.
A closed launch's repository is removed. The supervisor's `prepare` sends
digests when a plan names a credential.

**What this leaves unverified:**

- No Windows launch is given a coordinator credential, so the installed
  services sent no digest. The refusal on the supervisor's own path was
  shown with a runner in the test's process, as the owner.
- In the role round the runner served the owner's account. The supervisor
  service has asked the runner only for stand-in implementer launches; no
  supervisor asks for a reviewer launch on Windows yet.
- The probes open a file for reading and list a directory. They do not try
  to write, delete or rename a target, to reach it through another name,
  or to find an inherited handle.
- Only the stand-in implementer pushed, so only it tried a repository of
  its own. The reviewer and the candidate tried the work directory.
- The start-up sweep was shown natively, as the owner, with repositories
  made for the test. The installed publication service was never killed
  while a repository existed, and at its stop the work directory was
  already empty.
- A close waits for the launch's sessions to end before the repository is
  removed, so the guard for a push under way was shown only by holding the
  launch's turn in a unit test.
- No harness has used either broker.
- From the step 6d list these still stand as written: the minted token's
  scope and its use after revocation, the installed services' reviewer,
  foreign-launch, wrong-tree and credential-digest refusals, the services'
  default privileges and missing recovery settings, the installer, and the
  authority pipe under concurrent pushes. The lost-authority refusal was
  seen from the installed publication service in the role round, for want
  of a supervisor.

## Linux P2 parity and acceptance map

The source inventory is `deploy/agentc/containment-suite.sh` plus the supervisor's
`preflight`, `confine`, `sandbox`, `candidate`, `relay`, `reaper` and `push_helper`
modules. Every applicable Linux check below needs a Windows counterpart; a
platform-specific mechanism can differ, but its guarantee cannot disappear.

| Existing check/group | Windows enforcement to validate | Required acceptance test |
| --- | --- | --- |
| `check_profiles`, exact versions, trusted binaries | Administrator-owned pins, ACLs and immutable manifest | Wrong version, writable binary/parent, candidate config/hooks refused |
| `check_git`, hardened clone | Exact revision, immutable mirror, hooks disabled, push URL disabled | Planted hook cannot run; raw push fails; candidate contains exact base |
| `check_writes`, `check_seeds` | Package SID grants plus protected role ACLs/parents | Host home/tools/mirror/other role unreadable or unwritable as specified; seed replacement denied |
| `check_codex_sandbox`, `check_claude_sandbox` | Per-launch Windows boundary independent of model behavior | Own workspace write succeeds; outside writes, same-role reads, process injection and registry/IPC access denied |
| `check_egress` | WFP and authenticated egress broker | Positive allowed route; blocked destination, raw HTTPS/DNS, IPv6, loopback and forged request fail |
| `check_claude_launch`, `check_relay_probe`, shell execution | Native role runner with fail-closed broker preflight | Real harness command works through authorized route; missing/broken broker refuses launch |
| `check_claude_token`, `check_candidate_token`, reviewer isolation | Protected provider state and separate candidate package/job | Synthetic credential exists in harness but no candidate env/file/process/handle access; alternate paths exercised |
| `check_push_kill`, `check_push_launch`, `check_live_helper` | Per-launch publication authorization and job ownership | Correct role/launch only; no foreign same-role client, orphan helper or stale capability; crash sweep verified |
| `check_push_key`, `check_attention_token` | Publication/supervisor-only ACLs and no handle/env inheritance | Both worker roles and candidate cannot open synthetic credential equivalents |
| `check_apparmor_bwrap`, group/tool access | Windows token privilege/package and tool ACL policy | Worker cannot obtain elevated/service token or mutate enforcement; mandatory OS boundary absent means refusal |
| `check_browser_install`, `check_pinned_shell`, `check_browser` | Pinned native browser in its own bounded context | Staging page renders; other-role login inaccessible; alternate networking/process paths denied |
| `check_cargo_test` | Native pinned Rust/MSVC/SDK under worker grants | Real offline build/test under each admitted profile; baseline comparison for failures |
| Child cleanup and no privilege gain | Atomic Job Object membership, restricted tokens, broker checks | Child/grandchild and detached/breakaway attempts remain contained; crash kills all descendants |
| Additional Windows path hazards | Handle-based identity and protected parent directories | Junction/reparse/hard-link/ADS/device/UNC/short-name and rename-race attacks fail |

Skipped Linux suite legs are not Windows passes. Windows acceptance expands the
suite with credentialed harness paths, same-role concurrency and SCM lifecycle.

### What the prototype has demonstrated

This table stops at step 8d and is history; the
[step 8h report](#step-8h-host-acceptance-report-2026-12-27) and
[step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29), with [step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31) and [step 8l](#step-8l-the-seven-crashes-at-an-open-request-2027-01-01), have the current state.

Every entry below was observed with launches running as the owner on MiniAir.
"Partial" means the rows named passed and the rest of that guarantee is still
only proposed.

| Existing check/group | Prototype evidence |
| --- | --- |
| `check_profiles`, exact versions, trusted binaries | None. The report pins tool hashes; nothing refuses a wrong version |
| `check_git`, hardened clone | None |
| `check_writes`, `check_seeds` | Partial. The host directory, the tool directory and every other launch's directory are denied (`host.file_*`, `host.dir_*`, `host.tool_write`, `peer.*.file_*`). Role state and seeds are untested |
| `check_codex_sandbox`, `check_claude_sandbox` | Partial. Own writes work; host and cross-launch files, processes, pipes, events and the interactive window station are denied. **The owner's registry is denied only to a launch running as a separate account**: `host.registry_environment_open` fails when the launch runs as the owner and passed in the role-account run |
| `check_egress` | Partial. Direct TCP over IPv4 and IPv6, loopback, the local network, UDP and DNS are denied to a token with no network capability, and the authorized pipe route works. With the firewall profiles disabled the refusals held in the [launcher's role-account run](#role-account-run-through-the-launcher-2026-11-09). Since [step 6b](#phase-6-steps) an allowlist egress broker serves each launch over its pipe: an allowed CONNECT is tunnelled, and another host, another port, a request that is not a CONNECT and a malformed one get 403 with nothing contacted, while a direct connection from the launch to the broker's own destination fails. The broker runs as the owner in that test. In [step 6d](#step-6d-the-brokers-as-services-2026-11-20) the installed service `agentc-egress`, under its own virtual account, answered a launch's CONNECT to github.com:443 with 200 and another host with 403, while the launch's direct TCP to a public address and its name resolution failed. No WFP policy exists, and a stopped firewall service is untested |
| `check_claude_launch`, `check_relay_probe`, shell execution | Partial. Native Claude Code 2.1.326 ran in a less-privileged reviewer launch, and its Bash command went through the prefix and the shim into the candidate ([step 5f](#native-claude-code-in-a-contained-reviewer-launch-2026-11-17)). The network and the credential were given for that one owner-attended run, and no harness has run through the egress broker. The candidate runner's readiness check refuses a broken runner (step 5e). With an egress broker configured, the runner refuses to start a launch the broker does not admit or whose broker is missing (step 6b). In [step 8d](#step-8d-the-provider-harness-driver-2026-12-12) the build ran natively as a planned reviewer and as a planned implementer through the provider bridge and a test egress broker against a fake provider; a launch with no egress pipe exits before its harness runs |
| `check_claude_token`, `check_candidate_token`, reviewer isolation | Partial. A synthetic credential file is denied, and implementer and reviewer packages cannot reach each other. In step 5e a synthetic credential in the reviewer's environment, files, inherited handle and registry was out of its candidate's reach, and so were the reviewer's process, its pipe, another launch and the runner. Whether the candidate can reach the real credential the harness held in step 5f was not probed. [Step 8d](#step-8d-the-provider-harness-driver-2026-12-12) probed a synthetic token injected the way an installed runner injects the real one: a control found it in the harness's process, and the candidate reached none of it by environment, files, registry, handles or process access. The real credential on installed services is still not probed |
| `check_push_kill`, `check_push_launch`, `check_live_helper` | Partial. A per-launch pipe admits only its package, a foreign launch is denied, and the broker takes identity from the client token. Since [step 6c](#phase-6-steps) a publication broker publishes only an implementer launch's own candidate ref, refuses a reviewer launch, a wrong tree and a launch without current coordinator authority (asked of the supervisor before each push), and a closed launch's pipe is gone. In [step 6d](#step-6d-the-brokers-as-services-2026-11-20) the broker ran as the service `agentc-publication` under its own virtual account and published a held implementer launch's candidate to the real remote under that launch's own ref, with a token minted for that push and revoked after it. The refusals above were shown with the broker running as the owner; the installed service was asked only for the accepted push. A closed launch's repository stays in the broker's work directory, and no crash sweep exists |
| `check_push_key`, `check_attention_token` | Partial. The synthetic credential stand-in is denied to every launch. In [step 6d](#step-6d-the-brokers-as-services-2026-11-20) the real push App key sat in a directory whose access list names the publication service's account (read), the system and administrators: the publication service read it and signed with it, the egress service's account was refused it at start (error 5), and three less-privileged launches, named implementer, reviewer and candidate but otherwise alike, were each refused it (error 5). Those launches ran as the owner with no positive control; the role accounts of phase 4 and a real candidate launch were not probed, and there is no attention token on Windows |
| `check_apparmor_bwrap`, group/tool access | Partial. The launcher refuses a launch whose token or job is not what it asked for, and the Task Scheduler refuses the less-privileged token. Acquiring a service or elevated token is untested |
| `check_browser_install`, `check_pinned_shell`, `check_browser` | None |
| `check_cargo_test` | Partial. A real offline `cargo test` and `cargo build` of the fixture crate pass inside both boundaries. The workspace is untested |
| Child cleanup and no privilege gain | Demonstrated for these launches: children inherit the token and job, breakaway is refused, the process and memory limits hold, and a deliberate orphan dies with the job |
| Additional Windows path hazards | Partial. Nine aliases of a host file are denied; a contained process cannot create a junction or symbolic link, cannot hard-link a host or tool file and cannot write a stream on a host file; the host reader refuses hard links, junctions and a path swapped mid-read. Handle-relative creation and deletion are untested |

## Runtime interface and durable recovery

Keep selection, admission, lease renewal, quiet hours, budget/cost reporting,
checkpoints and review orchestration in the existing platform-neutral
`run_loop::Driver` flow. Extract OS operations from `run_loop::live`, `rooted`,
`push_helper` and process cleanup behind a host-runtime interface with
`prepare`, `start`, `observe`, `request_stop`, `terminate`, `recover` and
`cleanup` operations. Each returns typed identities/outcomes and durable launch
records, not shell command strings. Linux retains its existing implementation
and acceptance suite while Windows adds a separate backend.

The interface and both backends now exist; see
[Host-runtime interface and Windows backend](#host-runtime-interface-and-windows-backend)
for what was built and what was demonstrated. The rest of this section is the
design they answer to.

Persist start intent, exact executable/source, coordinator attempt/generation,
package SID and job/runner identity before launch. Serialize writers and use
protected atomic replacement with flush. A restart observes the saved operation;
it never blindly repeats a start, claim or publish. Unknown producers retain
resource holds. Never infer completion from a lost pipe, PID reuse, expired lease
or root-process exit while descendants live. Coordinator operations retain their
existing origin binding, idempotency journal and post-lock authority checks.

An SCM service control handler records stop/preshutdown and returns promptly;
the loop stops admission, checkpoints and drains to a monotonic deadline.
Terminate the whole job after the deadline and verify quiescence before releasing
holds. On crash or power loss, the restarted service reconciles saved state and
current coordinator authority before any new launch. Configure bounded SCM
recovery; a failure loop cannot silently enable unsandboxed work. Verify boot
without logon, logoff, stop, preshutdown/reboot, forced service/child crashes,
network loss and partially completed updates. These are machine acceptance tests,
not unit-test claims.

## Host-runtime interface and Windows backend

Task `37788fa5-da1c-4a76-80ed-c893d8ae74f3` built these. Everything in this
section is **implemented**; what a run has **demonstrated** is under
[Windows backend development runs](#windows-backend-development-runs-2026-11-09)
and
[Role-account run through the launcher](#role-account-run-through-the-launcher-2026-11-09).

### The interface

`crates/supervisor/src/host_runtime.rs` defines `HostRuntime`. The live loop
reaches the operating system only through it, by `run_loop::Driver::host`.

| Operation | What it does | What it returns |
| --- | --- | --- |
| `prepare` | Makes the launch's source tree and run directory | `StartIntent`: boot id and, where the host has them, source, executable, container and job identity |
| `start` | Starts the launch inside the boundary, or fails | `LaunchIdentity`: pid and start time |
| `observe` | Looks whether the launch ended | `Observation`: running, exited with a code, or gone (the host no longer knows the launch, so no exit was seen) |
| `request_stop` | Asks the launch to end by itself | Nothing |
| `terminate` | Ends the launch and everything it started | Nothing |
| `recover` | Judges a saved launch record without starting anything | `Recovery`: may be running, or ended |
| `cleanup` | Removes the launch's tree and run directory | Nothing |

The loop writes the `StartIntent` into the launch record before the start and
adds the `LaunchIdentity` after it. A failure to look is "running", and
"ended" needs evidence: a lost observer proves nothing. "Gone" is evidence
too: only a host that asked where the launch stands and was told it no
longer exists says it ([task `76685e6b`](#settling-a-launch-the-runner-no-longer-holds)).

`run_loop::Driver` keeps selection, admission, leases, quiet hours, cost,
checkpoints and review orchestration. The reviewer side
(`run_loop::live_review`) still runs its launches itself; putting it behind
the interface belongs to phase 5.

### The Linux backend

`host_runtime::linux::LinuxHost` holds what `run_loop/live.rs` did before:
the mirror fetch and clone as the role account, `prepare`, the role's
credential copy, `launch-root` in its own process group, SIGTERM and SIGKILL
to that group, `/proc` identity and symlink-free removal. `launch-root` still
starts the candidate-push helper and the reaper. The code moved; it did not
change. A Linux launch record is written as before: the new optional fields
are left out when a backend does not set them.

A host with no backend gets `host_runtime::Refusing`. It prepares and starts
nothing, and it never calls a recorded launch ended.

### The Windows backend

`host_runtime::windows` is the prototype's launcher in Rust, one module per
layer of the [launch boundary](#launch-boundary).

| Module | Layer |
| --- | --- |
| `profile` | A disposable AppContainer profile per launch and its capability SIDs. An existing profile is never adopted |
| `job` | An unnamed Job Object: kill on close, no breakaway, process and memory limits, every user-interface restriction, no error dialogs |
| `desktop` | The logon session's window station, made by the launcher or taken over once verified, and a private desktop per launch |
| `adoption` | The facts Windows must confirm before an existing station is taken over, and the read-back of a station's or desktop's access list |
| `inspection` | What Windows shows about a station the launcher refuses: its security, the rights granted and the session's other processes. Read-only |
| `process` | Creation with the job list, the security capabilities, the handle list and, for a less-privileged token, the all-application-packages opt-out; an exact environment block; suspended start, read-back, resume |
| `token` | The read-back: AppContainer flag, package SID and `WIN://NOALLAPPPKG` |
| `reader` | The handle-based reader, and directory creation with a complete access list |
| `launcher` | One launcher: its station and every launch it holds |
| `journal`, `recovery` | The durable launch record and the judgement of a saved one |
| `runner` | The launcher served to a driver as typed requests |

`WindowsHost` implements `HostRuntime` over one launcher. What a launch runs
comes from a `Planner` the caller supplies: no provider harness is supported
on Windows, and nothing in the crate builds a harness launch.

It differs from the prototype in four ways, each stricter or equal.

- A window station the launcher did not make is **refused**, unless
  Windows confirms it was made for the launcher's process alone
  ([the station of a runner that is a service](#the-station-of-a-runner-that-is-a-service)).
  The prototype opened any station and reported a failed row.
- A launch's control and working directories are **created with a complete,
  protected access list**: the launcher's account, the system, administrators
  and the launch's package. The prototype added an entry to what the parent
  directory granted. The working directory carries an inherited low
  integrity label.
- A launch's two directories are created by the launcher, never adopted.
- `request_stop` writes a `stop` file in the control directory, which the
  launch can read and cannot change. Windows has no signal to send. The probe
  fixture reads that file; a harness would have to.

The launcher **does not switch accounts**. A launch runs as the account the
launcher runs as. That account must be a dedicated role account, and the
report records which account it was.

### The runner and its journal

`agentc-supervisor windows-runner --state-dir DIR` is a hidden subcommand. It
reads one JSON request per line and answers each with one line. A request
names an operation and typed arguments; none is a command line for a shell.

| Request | Effect |
| --- | --- |
| `identity` | The runner's account and the owner identity of its jobs |
| `prepare` | Profile, both directories, desktop; a journal entry. A prepare that fails or is refused removes what it made |
| `hold_file` | Opens a file with an inheritable handle the runner keeps |
| `start` | Starts a process; only its log and the listed held handles are inherited |
| `observe`, `request_stop`, `terminate` | As in the interface |
| `watch`, `watched_ended` | Watches a process the launch reported, if Windows says it is alive inside the launch's job |
| `read` | The handle-based reader |
| `cleanup` | Ends the launch and deletes its desktop and profile |
| `recover`, `reclaim` | Judges journaled launches; removes what an ended one left |

The runner's job handles are the only ones. When its input ends it exits, the
handles close and Windows ends every launch.

Before a start, the runner writes the launch's entry (launch, profile,
package SID, job owner, executable, and the source, attempt and generation
the driver gave), flushes it and renames it over the old one. After the
start it adds the pid and creation time the same way.

A restarted runner **never starts a journaled launch**: `prepare` refuses an
id that has an entry, and `start` needs a `prepare` by the same run. It
judges the entry instead. A Windows process is identified for good by its
pid and creation time, and the job owner is recorded as
`runner:<pid>:<creation time>`. A launch is **ended** only when Windows says
both that the owner is gone and that the root process is gone. If Windows
will not answer, or the entry cannot be read, the launch may still be
running and keeps what it holds. An unreadable entry is reported by name.

### Driving the probe through the launcher

`windows-containment-probe.py --launcher PATH` starts the runner from
`agentc-supervisor.exe` at `PATH` and makes every launch through it
(`windows-probe-runner.py`). The driver keeps the canaries, the listeners,
the broker stub and the accepted value of every row, so a report is judged
exactly as the prototype's. With `--owner-plant`, the owner's step stages the
launcher beside the probe and adds `--launcher` to the role account's
command. The report records the launcher's path and SHA-256, the account it
ran as and the owner identity of its jobs. Without `--launcher` the prototype
launcher runs, as before.

### Tests

- `cargo test -p agentc-supervisor` on Windows runs the unit tests of every
  module and two integration tests, `windows_runner` and `windows_host`.
  Where another program made the session's window station, as on an
  interactive desktop, those two check the refusal, and that it left no
  launch directory, and nothing else.
- `windows_station` starts itself again in a new logon session of the same
  account, where the station exists before the launcher runs with the
  security the Service Control Manager gives a service's station, and checks
  the take-over, the two refusals, what each refusal says and what it
  leaves; see
  [the station of a runner that is a service](#the-station-of-a-runner-that-is-a-service).
  A host without the secondary logon service skips it and says so.
- The portable tests in `windows-containment-probe-test.py` drive the
  driver's side of the runner protocol against a stand-in runner.
- The workspace builds on native Windows. Unix-only code is behind
  `cfg(unix)` or `cfg(target_os = "linux")`: the relay's socket half, the
  candidate-push helper's command line, and tests that assert Unix paths,
  ownership or `/proc`.

Two things came up on the way and are recorded here.

- The service's backup wrote files it then flushed through a read-only
  handle, moved a snapshot with a rename that replaces an empty directory on
  Windows, and took a Windows lock violation for an internal error. All three
  are fixed for Windows; Linux is unchanged.
- The kill switch treats a path it cannot check as set. Windows reports a
  path below a plain file as not found, the same as an absent switch, and
  phase 3 left that one unreadable case admitted there. Task `0092fc75`
  settled it: a switch reported not found counts as absent only when its
  nearest existing ancestor is a directory. Anything else cannot be checked
  and stops claims, on both platforms. Linux already refused the case and is
  unchanged.

### Phase 4a: service lifecycle core, SCM binding and the runner service

Task `e0459185-54d5-464f-a244-162f6fd339d3` built these. Everything here is
**implemented**. **No service was installed, started or configured on any
machine, and nothing here is machine-accepted.** What a service under the
Service Control Manager really does at boot, logoff, stop, preshutdown and
reboot, and after a crash, is phase 4c's owner-run acceptance and is not
claimed. The Windows-only modules (`scm`, `pipe` and `runner_service`, and the
additions to `runner`) were written on a Linux host that has no Windows
compiler. Their first native build and test run was the task's review on
MiniAir on 2026-11-10. They compiled without a change. Five pipe tests failed
for one cause, which the revision fixed: the pipe asked Windows for the
client's account before anything had been read from the connection, and
Windows refuses that with error 1368, so no client could have been admitted.
The same review bounded the waits a client may ask for. The supervisor
crate's tests pass on native Windows after the revision.

**Lifecycle core** (`crates/supervisor/src/service`, platform neutral). It
calls no operating system, so its unit tests run the same on Linux and on
Windows, against a fake clock.

| Piece | What it decides |
| --- | --- |
| `lifecycle` | Running, a stop or preshutdown request that ends admission at once, a drain to a monotonic deadline, termination, and `Stopped { quiescent }`. A preshutdown that arrives during a stop's drain shortens the deadline and never lengthens it. After the deadline a termination has a patience; when it runs out the service stops with `quiescent: false`, which is never made clean later |
| `control` | What the control handler does with a control code: record stop or preshutdown in an atomic signal and answer. Interrogate records nothing; every other control is "not implemented" |
| `drain` | Carries a service's launches through the ending: asks each to stop once, kills one whose root ended, kills what remains at the deadline, and lets the service report stopped in quiescence only when every launch is confirmed ended. Killing does not wait: every remaining launch is killed in one step and later steps only look whether each job has emptied (changed by the second part of 4b; 4a waited for each in turn). At preshutdown it also waits for a client that is still served (task `b6859bed`) |
| `startup` | Judges every journaled launch: one Windows says ended is reclaimed (its profile, its control and working directories and its entry; the directories since task `76685e6b`), one that may still run is left untouched and reported, a failed reclaim and an unreadable file are reported. Its journal interface has no way to start a launch |
| `quiet` | Which log lines a service writes while one failure repeats: the first, then the same line once a minute with how often it was held back (task `76685e6b`) |
| `pipe_policy` | The pipe's access list as SDDL text and the decision to admit a client from the facts Windows reported |
| `settings` | The `[windows_service]` configuration |

**SCM binding** (`host_runtime::windows::scm`, `windows-sys`, no new
dependency; the `Win32_System_Services` and `Win32_System_Pipes` features were
added). The hidden subcommand is `agentc-supervisor windows-service`. It
connects to the Service Control Manager, registers a control handler for stop,
preshutdown and interrogate, and runs the runner on the service thread. The
handler records the request, sets the worker's wake event and returns; it does
no work. Status is reported with a checkpoint and a wait hint on every report
while the service is stopping, and the service keeps accepting preshutdown
while it stops. A service that stops with launches Windows did not confirm
ended reports a service-specific exit code of 1; one that could not start
reports 2. Started from a console, the dispatcher fails at once and the
command exits with an error that says it must be started by the service
manager. The preshutdown time limit is the **installer's** to set (runbook
step 4). Until task `76685e6b` the runner tried to set its own from
`preshutdown_timeout_seconds` at every start, and under the SCM its virtual
account was refused every time (`OpenServiceW` error 5: it lacks the right to
change its own service's configuration), which logged a warning about a limit
the installer had already set. The runner now only **reads the limit back**
(`QueryServiceConfig2W`, which needs the right to read the configuration) and
logs it: `preshutdown time limit is 120s`, or that it is less than
`preshutdown_timeout_seconds` and the installer must set it, or why it could
not be read. None of these stops the service. The setting still bounds the
drain: it must exceed the preshutdown grace plus the termination patience.

**The runner as a service** (`host_runtime::windows::runner_service`). It
starts in this order and reports running only at the end: validate the
settings, make the state directory, read back the preshutdown limit, create the
pipe, open the runner and judge the journal. A failure at any step stops the
service. One thread then waits for a client, serves the admitted client one
request line at a time, and steps the service's ending between waits, so a
recorded stop reaches the launches within a quarter of a second. During the
ending, requests that begin a launch (`prepare`, `hold_file`, `start`) are
refused with `refusal: "service_stopping"`; requests about a launch that
exists are still served. A wait a client asks for (`observe`,
`watched_ended`) is cut to a quarter of a second at all times, running or
ending, because a longer one would hold the one thread and delay a stop; the
client sees the launch still running and asks again. At
the deadline what remains is terminated, and a launch is journaled `ended`
only when Windows reported its job empty. The service reports stopped
afterwards. The state directory, by default
`C:\ProgramData\agentc\runner`, is created with an access list for the
service's account, the system and administrators; a directory that already
exists is used as found, and its access list is its installer's. The service
logs to `service.log` there. The service still does not switch accounts: a
launch runs as the account the service runs as. The configuration is found
only through `--config`: there is no default configuration path on Windows,
so the command line a service is registered with has to name the file.

**The pipe** (`host_runtime::windows::pipe`). It is created as the first
instance of its name with one instance in all, so a second server or a
squatter on the name makes creation fail, and with remote clients rejected.
Its access list is protected and has two entries: the service's own account in
full, and the one configured client SID with read data, write data, read
attributes, read the security descriptor (added by 4b so the client can
check the pipe's owner) and synchronize, and without the right to create
pipe instances. A
client therefore has to ask for that access when it opens the pipe (an open
for generic write is refused). A pipe whose list cannot be built or applied is
not created, and there is no fallback to a default list. Windows names the
account of a connection only after something was read from it, so when a
client connects the pipe first takes in the client's first bytes and keeps
them unparsed. It then asks Windows for the client's process id and, while
the serving thread impersonates the connection, for the account of the
connection's token, then reverts; the thread aborts the process if it cannot
revert. A client whose account or process Windows did not report, or whose
account is not the configured client or the service's own, is disconnected
and its bytes are thrown away: no request of its is looked at and nothing is
written to it. A client that connects and sends nothing is disconnected
after ten seconds, unidentified. Requests and answers can only pass through
a session that exists after that check. One client is served at a time; a
client that does not read an answer for ten seconds is dropped.

**Settings.** Every setting has an in-code default. The example
configuration, `deploy/agentc/supervisor-windows.example.toml`, shows each one
commented out with that default, and a test keeps the file equal to the
defaults and complete.

| Setting | Default |
| --- | --- |
| `name` | `agentc-runner` |
| `state_dir` | `C:\ProgramData\agentc\runner` |
| `pipe_name` | `agentc-runner` (the pipe `\\.\pipe\agentc-runner`) |
| `client_sid` | empty: the service refuses to start, so the pipe never serves nobody in particular |
| `stop_grace_seconds` | 30 |
| `preshutdown_grace_seconds` | 60 |
| `preshutdown_timeout_seconds` | 120; must exceed the preshutdown grace plus the termination patience |
| `terminate_patience_seconds` | 20 |
| `status_interval_seconds` | 3 |

**Tests that need no elevation.** The lifecycle, drain, control, start-up and
pipe-policy tests are portable. On Windows, `windows_service` adds: the
console refusal through the real binary; the request gate for every request;
start-up judgment against a journal an ended runner left (ended launches
reclaimed, a live owner and an unknown owner left untouched, a torn file
reported, a journaled id never prepared again); and a stop carried through a
real launch, which on an interactive desktop checks the refusal and nothing
else. The pipe's tests create real pipes in the test's own account: the
same-account client is admitted, a second first instance is refused, a client
the list omits cannot connect, a client the list admits but the policy does not
list is disconnected unserved, a client that stays silent is dropped
unidentified, and the narrow entry alone admits the configured client.
`windows_service` also checks that no wait a client asks for is carried out
longer than a quarter of a second, running or ending.

**Not demonstrated by 4a** (4c's, or later):

- a run under the Service Control Manager, including boot without logon,
  logoff, stop, preshutdown and reboot, and forced service and child crashes;
- that the Service Control Manager delivers preshutdown to a service already
  stopping, and that the account the service runs as may set its own
  preshutdown limit;
- the pipe's access list as the service's real account and a different real
  client account, and a client that really connects from another machine;
- bounded SCM recovery configuration, which is installation's;
- the supervisor service loop over the pipe, a stand-in coordinator driver
  and the owner runbook, which are 4b's.

### Phase 4b, first part: the supervisor's pipe client and remote host runtime

Task `078703b3-dc8c-4153-92e8-b229d3b5d298` built these. Everything here is
**implemented** and tested on native Windows in the test's own account.
**No service was installed, started or configured, and nothing here is
machine-accepted.** The supervisor service role, the stand-in coordinator
driver and the owner runbook are the second part of 4b and do not exist yet.

**The pipe client** (`host_runtime::windows::pipe_client`). The supervisor's
side of the runner's pipe. It opens the pipe asking for exactly the access
the pipe's list grants a client, and lets the server identify it and no more
(identification level), so the runner can learn who connected and cannot act
as the supervisor. Before it writes a byte it asks Windows who **owns** the
pipe and refuses any owner but the configured runner account: only the
process that created a pipe owns it, so a pipe a stranger made under the
runner's name is never sent a request. Ownership is used, and not the token
of the server process, because one service account cannot open another's
process. An exchange is one request line and one answer line. An exchange
that fails leaves the client unusable, because the outcome of the request is
then unknown.

**The remote host runtime** (`host_runtime::windows::remote`). `RemoteHost`
implements the [host-runtime interface](#the-interface) for a supervisor that
holds no launch itself. Each operation is one typed request to the runner;
what a launch runs comes from a `Planner`, as with `WindowsHost`.

| Operation | Request | What an uncertain answer means |
| --- | --- | --- |
| `prepare` | `prepare` | The launch is not prepared; nothing is claimed |
| `start` | `start`, asked once: the command is forgotten before the request goes out | The start failed as far as the loop knows; it is never asked again |
| `observe` | `observe` with no wait; if that fails, `recover` | Running, unless the journal no longer names the launch or says an earlier runner's launch ended: then gone ([task `76685e6b`](#settling-a-launch-the-runner-no-longer-holds)) |
| `request_stop`, `terminate` | The same | Logged once, then once a minute with a count; the launch is not taken to have ended |
| `recover` | `recover`, then `observe` for a launch the runner holds | May be running |
| `cleanup` | `recover`, then `cleanup` or `reclaim` with `remove_directories`; a launch the journal does not name is reported as nothing to remove | Nothing is removed |

`recover` calls a recorded launch ended in three cases only: the runner's
journal does not name it and has no unreadable entry; Windows says an earlier
runner's launch ended; or the running runner holds it and it was never
started or its root process has exited. A runner that cannot be asked, a
refusal and an unreadable entry all leave the launch possibly running, so it
keeps what it holds and blocks new claims, as on Linux.

The runner's journal entry now records a launch's control and working
directories, and its `cleanup` and `reclaim` requests take
`remove_directories`: the directories belong to the runner's account, so the
supervisor's account cannot delete them. A launch the runner could not end
keeps its directories and its entry. The removal is `remove_dir_all` by the
runner's account inside a tree the launch could write; handle-relative
deletion there is still [unverified](#disposition).

**Tests.** The client's tests use real pipes: an exchange with a pipe its
runner owns, the refusal of a pipe owned by another account before anything
is sent, a missing pipe, and a runner that leaves in the middle of an answer.
The runtime's tests use a scripted stand-in runner for every uncertain case
above, and one real runner behind a real pipe, without a launch, so it runs
on an interactive desktop too.

**Not demonstrated**: a client and a runner in two different real accounts;
the ownership check against a pipe a second account really made; a launch
carried through the remote runtime under a role account.

### A reviewer's launch that was left, 2026-12-29

A supervisor that stopped during a review used to forget the review's launch. Since
task `766582d1`:

- **The launch is written down** in `reviews` in the supervisor's state directory
  before it is prepared. The record goes when the launch is removed and its cost is
  in the cost ledger.
- **A launch that was left is ended first.** Each poll begins with the records that
  are there, before anything is claimed. The runner is asked to end such a launch,
  and then to remove its directories, profile and entry.
- **Nothing else starts while it may still run.** The supervisor waits a minute for
  its end. That covers a runner started again so soon that its predecessor's process
  is still there. After that the poll is refused, the heartbeat says which launch may
  still run, and the next poll asks again. So a reviewer runner that is stopped
  while such a launch is there holds implementers back too, for as long as it takes to
  know from Windows that the launch ended
  ([about three minutes](#a-runner-that-stays-stopped-2026-12-29)); a launch that may
  still run holds them back until its runner is started.
- **A launch that was never started holds nothing back.** The record says so until
  the start is asked for, and no start is asked for before the record says that it
  is. When the runner is stopped at the claim, the review goes back, implementers
  carry on, and each poll tries again to remove what the preparation left.
- **It is taken up whether or not the host still reviews** (since task `ee5f6da1`). A
  supervisor that starts with its harness off, without a reviewer's credential, with
  the stand-in or with nothing to do settles such a launch the same way at each poll,
  also when an implementer's launch was left that nobody can judge. In every mode it
  is looked for once before that, when the service starts, so a coordinator that
  cannot be reached or a credential that is missing does not leave it running. That is
  one look of a minute at most: when the launch may still run after it and the mode
  then cannot be set up, the service ends, and the next start looks again. The reviewer
  runner serves one client at a time, so each look closes its connection. A probe
  starts its launches before the first poll, so it waits first, and the
  heartbeat says for what; a stop of the service ends that wait and the probe does
  not run. None of this needs a credential or asks the coordinator, only the reviewer
  runner. When `reviewer_runner_sid` is empty no runner can be asked: Windows then
  says whether the launch ended, and its record stays until a runner is named again.
- **Its verdict is not read**, whether or not the review's lease is over. The lease
  runs out, and the next claim of the review decides it.
- **A reviewer's cost is recorded**, once for each launch, as an implementer's is. So
  `reviewer_daily_usd` (50 dollars unless set) now holds reviews back on Windows too.
  A launch whose output is gone, because its runner removed it first, has no cost
  recorded, and the log says so once.
- **A cost is recorded from the whole output only** (since task `57a2a30d`). While the
  launch may still write, or its runner cannot be asked or fails to read the output
  to its end, nothing is recorded and the launch is not removed; the next poll tries
  again. Such a launch has ended, so it holds nothing back. A runner that starts again
  removes it first, and then only what was read before counts.
- **The same holds for an implementer's cost**, on Linux too (since task `4c5e1968`).
  It was marked as recorded even when the output could not be read, so
  `implementer_daily_usd` counted too little. The attempt is still released or handed in at
  once; the release then says that the cost is not known yet. The next launch starts all
  the same: one kept only for its cost does not count towards `concurrent_launches`,
  though its directories stay on the disk. A launch that left no
  output gets a row without dollars, and the log says so once. While a cost is open,
  the daily cap does not count it.

This is tested with a launch that still runs, one that ended while no supervisor
ran, a runner started again right after its stop and one that is stopped at the
claim. On an installed host two launches that the kit had held still when it killed the
supervisor were settled so, one of them
with the harness switched off, and the cost of an implementer's launch stayed open
while the next one started ([step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31)). The other cases have not run there.

### A runner that stays stopped, 2026-12-29

Windows starts a service that crashed again after a minute, but only twice in 24
hours. A runner that stays stopped cannot say what became of its launch, so the
supervisor went on renewing that launch's attempt. Since task `f1347402`:

- **Windows is asked instead.** A launch's job dies with the runner process that
  made it. While the runner does not answer, each look also asks Windows whether
  that process and the launch's root process, both known by pid and creation time,
  are still there. If both were gone at one look, that holds, even when a pid
  belongs to another process later.
- **After three minutes that word is taken** (`RESTART_PATIENCE`): the launch
  counts as gone, and its attempt is released once, with the handoff described
  [below](#settling-a-launch-the-runner-no-longer-holds). A runner that is back
  earlier settles its launch itself, as before. The launch's directories, profile
  and entry stay until the runner starts again and removes them.
- **A launch that may still run is not released.** That is so when one of the
  processes is there, or Windows does not say. Then only the rules for every launch
  end the renewals: no harness event for 15 minutes, no checkpoint for 60, or the
  budget. The attempt is left for recovery, which judges it by the same rule.
- **The log names the service.** While the runner's service is stopped, every line
  in `service.log` about the pipe that is not there also says "the service … is
  stopped", and that an administrator has to start it if it stays so.

This is tested with a runner that is back in time, one that stays away and one
whose launch may still run. On an installed host only the second has run, for an
implementer ([step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31)).

### Settling a launch the runner no longer holds

Task `76685e6b` changed this after the runner-crash round of the third 4c
machine run (task `4197c362`, MiniAir, 2026-11-13). Everything here is
**implemented** and tested on native Windows and, where it is platform
neutral, on Linux. The
[fourth machine run](#phase-4c-fourth-machine-run-2026-11-14) (task
`ec6d901c`, 2026-11-14) ran it under the Service Control Manager: in its
runner-crash round the supervisor traced `gone release cleanup` and kept
running, the restarted runner had already removed the launch's directories,
and every start of the runner read back its preshutdown limit. The other
rules below were not specifically exercised there.

**What the run showed.** The fixture ended within 3 seconds of the runner's
death. Windows restarted the runner, and at start it judged the launch ended
and reclaimed it, which removed the launch's journal entry. From then on the
runner answered every request about that launch with "is not prepared" or
"was not prepared by this runner". The supervisor counted each refusal as
"running", as the rules above say. It asked once a second and logged every
refusal: 43,847 lines, 5.8 MB in 12 hours. It renewed the dead launch's lease
until the 240-minute budget ran out and drained it. The runner refused the
stop request and the termination as well, so the supervisor went back to
waiting. A service stop then waited on the same launch, and the service stayed
`STOP_PENDING` until the machine was restarted. The supervisor's launch record
(`released: false`) and the launch's two directories were left behind, and
`stand-in-judge` still said ok.

**The rules now.**

- **A launch the runner no longer holds is gone.** When `observe` fails,
  `RemoteHost` asks the runner's journal where the launch stands, as
  `recover` does. If the journal no longer names it and has no unreadable
  entry, or says an earlier runner's launch ended, `observe` answers
  `Observation::Gone`. Otherwise it answers running, as before: a failed
  exchange, a refusal about a launch the runner still holds, a torn entry
  and a journal that cannot be read prove nothing. On `Gone` the loop ends
  `supervise` as if the launch had exited, with no exit code. It releases the
  attempt with a handoff that says the launch ended unseen and its exit code
  is unknown. It reports exit code -1 (`UNSEEN_EXIT_CODE`) and then cleans up
  as usual. The supervisor only observes a launch after its start succeeded,
  so a journal without it means the runner reclaimed it. A runner reclaims a
  launch only when Windows says both its root process and its job's owner
  are gone.
- **The restarted runner removes the directories.** The startup reclaim now
  removes the ended launch's control and working directories as well as its
  profile and entry. The entry is the only record of those directories, and
  nothing reads a launch's directories once it has ended. The supervisor's
  later `cleanup` finds nothing to remove and says so. If removing the
  directories fails, the entry stays for the next start, and the supervisor's
  `cleanup` sends `reclaim` with `remove_directories`.
- **A drain cannot wait for ever.** Once a drain has terminated the launch, the
  loop waits at most `SETTLE_AFTER_TERMINATE` (10 seconds) to see it end. A
  drain can come from a stop request, a spent budget or an attempt the
  service ended. If the launch still has not been seen to end, the loop gives
  up: the launch is **unsettled**. It may still run, so its attempt is **not
  released** and its record stays. On the next pass, `record::recover` judges
  it as it judges a launch left by a crashed supervisor, and the host claims
  nothing new until the launch is judged ended. A service stop is therefore
  honored within `[run] drain_seconds` plus 10 seconds, even while the runner
  cannot be asked at all. The same bound applies on Linux, where a killed
  process group is normally seen to end at the next look.
- **A repeated failure is logged once a minute.** `service::quiet` writes the
  first line of each kind (`observe`, `request_stop`, `terminate`,
  `recover`). It holds back the same line until a minute has passed, then
  writes it with the count held back (`... (repeated 60 more times in the
  last 60 s)`). A different line first says how often the previous one was
  repeated. An answer from `observe` resets its kind.
- **The judge reports what was left.** `stand-in-judge` now also reports a
  launch that was asked to start and was never released, or never cleaned up
  (a cleanup that found nothing counts). It counts a `gone` ledger line as an
  end. It is meant for a ledger whose run has ended; a launch still running
  counts as never released. On the third run's ledger it would have reported
  the runner-crash launch on both counts.

**Tests.** `remote::crash_tests` reproduces the runner-crash sequence
through the supervisor's own loop. The first runner journals a prepared,
then started, launch with two directories and "crashes". A real `Runner`
over the same journal is settled as the runner service settles it at
start, and it answers every later request. The loop sees the launch gone,
releases it with the unseen-exit handoff and cleans it up. The ledger has
`gone`, `release` and `cleanup` (`removed: nothing`) and the judge finds
nothing. The supervisor's record, the two directories and the journal entry
are all gone. `remote`'s scripted tests cover every standing that is and is
not "gone". `service::supervisor` has a stop while a launch can never be
seen to end: it ends within the drain plus the settle window, nothing is
released, the record stays and the judge reports the launch. It also has a
launch the host no longer knows at the first look. The judge, `quiet` and the
preshutdown read-back (`scm`, against the Event Log service) have unit tests.

### Phase 4b, second part: the supervisor service, the stand-in and the 4c runbook

Task `49aaca03-8d3b-4fe6-b0c4-4d0de68c7b1e` built these. Everything here is
**implemented** and tested without elevation. That task installed, started
and configured no service. Phase 4c has since followed the runbook below as
far as step 6; the [machine run](#phase-4c-machine-run-2026-11-11) records
what that showed. **Nothing here is machine-accepted.**

**The supervisor service** (`host_runtime::windows::supervisor_service`,
`service::supervisor`). `agentc-supervisor --config FILE windows-service
--role supervisor` runs the existing live loop (`run_loop::run`) under the
4a SCM binding. The loop already ends correctly once its driver says it is
stopping: it claims nothing more, asks a running launch to stop, terminates
it after `[run] drain_seconds`, releases its attempt and returns, and after a
restart it settles what it left through the host runtime's `recover`. If the
terminated launch is still not seen to end within 10 seconds, the loop returns
without releasing it and leaves it to that recovery
([task `76685e6b`](#settling-a-launch-the-runner-no-longer-holds)). The
service's driver, `LoopDriver`, only makes "stopping" follow the stop or
preshutdown the control handler recorded. From then until the loop has
returned the service reports a rising checkpoint. The service holds no launch: launches are requests to
the runner over its pipe.

Where the work comes from is one of two things. Neither contacts a
coordinator.

- **No harness** (the default). No provider harness is supported on
  Windows, so the service refuses every claim, says so in its heartbeat
  (`state: "stopped"`, with the reason) and never opens the runner's pipe.
- **The acceptance stand-in** (`service::stand_in`), off unless
  `[windows_supervisor.stand_in] enabled = true`. Work is a directory of
  queued items, one file each. Every launch runs one configured fixture
  command inside a less-privileged boundary with no capability, in two
  directories of its own.

**The ledger.** The stand-in appends every claim, renewal and release, and
every prepare, start, exit, stop request, termination, recovery verdict and
cleanup, to a ledger, one JSON object per line. Each line is flushed to disk
**before** the effect it records, and a claim or a start that cannot be
recorded does not happen. An item is offered until it is claimed and never
again. `agentc-supervisor stand-in-judge --ledger FILE` reads a ledger and
reports a task that was asked to start more than once, a release of a launch
that was started and is not known to have ended, a launch that was started
and never released or never cleaned up (since task `76685e6b`), and any
unreadable line. It exits non-zero for any of those and for a ledger with no
event.

**A failed prepare** (decided in task `8981c84a`). The loop prepares a
launch before it claims the item, so a prepare the runner refuses claims
nothing and there is nothing to release; the item stays offered. In the
second 4c run that meant the same refusal at every 10-second poll, 26 times
in four minutes. The stand-in now **waits**: after a failed prepare it takes
nothing for 30 seconds, twice as long after each further failure in a row,
and at most ten minutes. A launch that starts ends the row. The wait is read
from the ledger's `prepare_result` lines, so a restart of the service does
not shorten it, and the heartbeat gives it as the reason nothing is claimed
(`the last N prepares in a row failed; nothing is taken for another S s`,
with the refusal's text). Releasing or dropping the item was not chosen: the
stand-in holds no claim to release, and an item that silently leaves the
queue would hide the refusal from an acceptance run. The loop itself is
unchanged, on Linux too; this is the stand-in's rule. It is unit-tested on
both platforms and **has not been seen under the Service Control Manager**:
the build that carries it made no failed prepare there.

A stand-in launch's environment is `SystemRoot` and `LOCALAPPDATA`. It
first held `SystemRoot` alone, and the first stand-in launch to reach
process creation failed with error 203
([record](#station-observation-and-step-6-2026-11-12)), as
[layer 5](#launch-boundary) says a block without `LOCALAPPDATA` does.

**The two 4a advisories.**

- At the drain deadline the runner now kills every remaining launch's job in
  one step and afterwards only looks whether each has emptied, so the waits
  share the service's one deadline and the service keeps reporting. A launch
  Windows never confirms is named in the log when the service gives up.
- The SCM binding makes its wake event before Windows can call the service's
  entry point, so that entry point always reports the service stopped once
  its control handler is registered. A failed start is written to the
  Windows application event log under the service's name, and the supervisor
  service sends its diagnostics to `service.log` in its state directory.

A start whose answer was lost may have happened. The remote runtime then asks
the runner to end the launch, because the loop is about to release the
attempt; the start is still reported as failed.

**Settings.** Every setting has an in-code default and is shown commented out
in `deploy/agentc/supervisor-windows.example.toml`.

| Setting | Default |
| --- | --- |
| `[windows_supervisor] name` | `agentc-supervisor` |
| `state_dir` | `C:\ProgramData\agentc\supervisor` (launch records, heartbeat, `service.log`) |
| `runner_pipe` | `agentc-runner` |
| `runner_sid` | empty: the service refuses to start, since no pipe could be trusted |
| `status_interval_seconds` | 3 |
| `[windows_supervisor.stand_in] enabled` | `false` |
| `queue_dir` | `C:\ProgramData\agentc\stand-in\queue` |
| `ledger` | `C:\ProgramData\agentc\stand-in\ledger.jsonl` |
| `fixture` | empty: the stand-in cannot be enabled without a command |
| `launch_root` | `C:\ProgramData\agentc\runner\stand-in-launches` |

**Tests.** The loop driver and the stand-in are platform neutral and run on
Linux and Windows against a scripted host runtime and a clock that only moves
when the loop waits: without a harness every poll is refused and the
heartbeat is written; the stand-in feeds the loop one item at a time; a stop
ends admission, drains the running launch and returns; and a supervisor that
dies while its launch runs is, after a restart, held back while the launch
may still run, then releases the attempt once it is judged ended and
launches only the other item, with a clean ledger. On Windows the service
command refuses from a console for both roles.

**Not demonstrated by 4b**: either service under the Service Control Manager
(the [4c run](#phase-4c-machine-run-2026-11-11) later started and stopped
both); a stand-in launch carried through a real runner; status reports
reaching Windows during a drain; the event-log trace as a service account
(the test writes one event as the test's own account).

#### A stop during a preparation, 2026-12-28

Preparing a harness launch checks the whole pinned tool tree twice, once in
the supervisor and once in the runner's clone process, takes a commit into the
mirror and waits for the clone. On the installed host of step 8h that took
between 80 seconds and 9 minutes, and the loop looked for a stop only after
it. The service stayed `RUNNING` meanwhile (task `0d61e6a1`).

Each of these steps now asks whether the service is to end:

| Step | How often it asks | What a stop does |
| --- | --- | --- |
| Preparing or starting a launch | Before each | It is refused |
| Asking for the next task or review | Every 50 ms | The request is given up |
| Reading a review's submission and task | Every 50 ms | The request has 5 seconds left, and the second is not begun |
| The runner's answers about a launch that was not started | Every 50 ms | They are waited for 15 seconds more in all, however many requests that takes. After one answer was given up the runner is asked nothing more |
| Staging a file and asking for the clone | Before each | It is not asked for |
| Connecting the session of a claim | Every 50 ms | The CLI is ended |
| Claiming a task or a review | Right before the claim, once its session is connected, then every 50 ms | No claim is sent. One the CLI is already sending has 10 seconds left |
| The supervisor's check of the pinned tools, and of the ones a launch runs | Before each file and each 64 KiB of one | The check ends as a refusal; it can never admit a tree |
| Git fetching into the mirror or making a review's clean clone | Every 50 ms | Git is ended. What an ended fetch had written stays in the mirror as a file no ref names |
| Git's short steps inside the mirror: a setting, a ref, reading a commit | Every 50 ms | The one that runs has 5 seconds left, since a Git killed while it writes leaves a lock file that stops every later write. No other begins, but for removing the ref of the fetch, which has 5 seconds too |
| The wait for the runner's clone | Every 250 ms | The launch is cleaned up |

Ending Git or the CLI ends everything it started too: Git downloads and
unpacks in programs of its own, which go on when only Git is killed. On
Windows each run is in a job of its own, entered right after the program is
created. The clean clone of a review is removed once they are gone. One that
is still there, because it could not be removed or because a service ended in
the middle of a claim, is removed with the next review.

The clean-up has the runner end the clone process and the Git it started,
which are in a job of their own, and remove the launch's directories. The
runner allows the processes 5 seconds to be gone. When the removal takes
longer than the supervisor waits, the runner goes on with it. A runner that is
at preshutdown itself refuses the clean-up, and its next start does it.

A runner may also be so slow that the supervisor gives up a `prepare` or a
`clone` and never asks for the removal. The runner therefore cleans up on its
own: when its client leaves, for whatever reason, it removes every launch that
client had prepared and not started, with its clone process, and logs each.
One it cannot remove stays in its journal and is tried again when the next
client leaves or the runner next starts. A runner that is itself to end does
not begin such a removal; its next start does it. A launch that was started,
or whose start is still being carried out, is not touched. One whose start was
refused or failed is removed too, unless the supervisor had asked for its end
and not for its removal: a task's is then removed after the supervisor's next
start, through its record, and a review's when its runner next starts. A launch that had claimed something
keeps its record when its removal was not confirmed, and the supervisor's next
start asks the runner about it. A connection that breaks before a start therefore costs the
launch: the runner refuses the start, and the attempt is released.

**The bound: a preparation has ended, clean-up included, 60 seconds after the
stop.** An update waits 150 seconds for the service and preshutdown allows
120. The longest case is a review whose candidate is being taken into the
mirror when the stop comes:

| Part | At most |
| --- | --- |
| Git's step that runs in the mirror | 5 seconds, and 5 for its processes to be gone |
| Removing the ref of the fetch | 5 seconds, and 5 for its processes to be gone |
| The checkpoint, the release and the close of the session, together | 15 seconds, and 5 for the processes to be gone |
| Every request to the runner about the launch, together | 15 seconds |

That is 55 seconds. A claim that is being sent when the stop comes has 10
seconds for the CLI and 5 for its processes in place of the first two rows, 50
in all. The code gives up each part at its limit, and does not wait
for a process that is still not gone then. A review is released without a
checkpoint, and its session stays open at the service. One whose claim named no
attempt has 5 seconds more to read it. A question of the publication broker that
is being answered when the loop ends has 5 seconds more as well. The 5 seconds that are left are for what
has no limit of its own: starting the processes, removing a review's clean clone
from the local disk, and a look-up of the service's name that Windows has not answered. Without a
claim there are at most 20 seconds for Git in the mirror and the 15 for the
runner. A stop after the claim, while the prompt is staged or the start is
asked for, takes the last two parts of the table, 35 seconds, for a task; a
review's candidate may still be on its way into the mirror then.

No claim is sent and nothing is started after the stop. A claim that is
granted in those 10 seconds is released and its launch is refused. A CLI that
is ended after them may have been granted an attempt nobody then knows of; it
lapses with its lease. A task's release that did not get through is made after
the next start, since the launch's record stays; a review's lapses with its
lease.

The CLI saves a change before it sends it, and refuses any other change of the
same session until the saved one is answered. A checkpoint or release that was
ended at its limit is therefore still in the way at the next start, whose
release has another text. When the CLI refuses a checkpoint or release by
itself, the supervisor has it send the saved request again (`retry`), which
carries the key it was first sent with, and then makes its own. If the old
release had arrived after all, or the lease has run out, the service answers
the new one with a conflict, which counts as released. While the service cannot
be reached the record stays. It counts as the host's one launch, so no new
work is taken, and the release is tried again at each poll until the service
answers (task `fd3697fa`; before it, a try without an answer was one of five).
Only a release that fails in another way is given up after five tries, until the
next start. The ledger notes each such step as `settle_pending`.
The same is done for an answer that was lost without a stop. A review's release
sends an unanswered decision again first; if that then stands, the release is
refused, and nothing is left to release. When the supervisor ended between
closing the session and noting the release, the CLI refuses the closed session,
which counts as released too.

A session that was connected for a claim that was not sent is not closed.

A start that the runner confirms after the stop has made a launch that runs,
and it is drained like any other. One whose answer is given up may have too:
a task's record stays, the attempt is released, and the supervisor's next start
takes no work while the runner says that the launch may still run. A review has
no such record: its review is released, but its launch may run on, with nobody
to end it, until it ends by itself or its runner next starts. Its directories
are removed then.

When a launch that ran is drained, its release has the same limit, and the
runner has 15 seconds for each answer, since ending a launch takes as many
requests as it takes. Renewing its attempt has no limit, nor has a coordinator
call that the launch itself is making. Reading the state of an attempt that
ended has 30 seconds, twice.

The reports to the Service Control Manager come from a thread of their own
(`service::stop_reports`), since the loop's thread may be inside one of those
steps: `STOP_PENDING` at once and then every `status_interval_seconds`, each
with a higher checkpoint. They say that the service has seen the request, not
how far it has come. No report extends the time Windows gives at preshutdown.

Tests stop the loop during a clone that never ends and while a claim's session
connects, and find nothing claimed. Others stop the check of a 3 GiB tool.
One runs a CLI that takes half a minute to connect, one a read that is never
answered, one a runner that never answers, and one a program whose helper
would go on without it. With a runner that answers slowly but within its
limit, the stop comes in turn at the `prepare`, a staged file, the clone and
the prompt, and each time the answers share the one limit. A `prepare` that is
answered too late leaves the runner without its client, and a runner service
whose client leaves removes the launch it had not started and keeps the one it
had.

The probe and tool-probe rounds, which the owner turns on for an acceptance
round, prepare launches of their own and do not look for a stop. One is
reported at once but acted on only when the round has ended, so the 60 seconds
do not hold for them.

An installed host was timed on 2026-12-29, see [step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29).

#### The wait for a clone, 2026-12-28

A clone's process first holds the pinned tools to their record and only then
runs Git. The supervisor allowed 300 seconds for both together, and after a
restart on 2026-12-25 a preparation failed with "the clone took too long",
which did not say in which part (task `ce6e3332`).

The process now says how far it is, about once a second, on its standard
output. The runner passes the newest report on in its answer to `cloned`, and
the supervisor waits by it:

| Part | Given up when | The error says |
| --- | --- | --- |
| The check of the pinned tools | It has not advanced for 120 seconds. One step is a file looked at or 64 KiB of one read | "its check of the pinned tools did not advance", and after how many steps |
| Git | It is not done 300 seconds after the check | "its Git was not done" |

The check itself is the same: every file is still hashed before Git runs, and
a report can only lengthen the wait. A check that advances has no limit of its
own, since an implementer's task is claimed only after the preparation. A
review is claimed before it, and its lease of one hour is not renewed, so a
review's 45 minutes now count from the start of the preparation instead of
from the launch's start. A preparation that used them up starts no launch. This
is looked at when the preparation ends: one that advances is not ended at 45
minutes. On a disk so slow that it takes longer than the lease, the review's
lease runs out and another reviewer may be given the review; the release that
follows here is then refused.

For each clone that was made the supervisor's log gives the time of both parts.
One that failed is logged with its error.

Measured on MiniAir on 2026-12-28 with the real clone process, a pinned copy
of step 8h's tools (28,352 files) and this repository's mirror:

| File cache | Check of the tools | Git |
| --- | --- | --- |
| Cold | 560 s and 512 s | 8 s and 7 s |
| Warm | 14 s and 15 s | 6 s and 6 s |

For the cold runs Windows' file cache was emptied first (the modified pages
written, the system's cache trimmed, the standby list purged). That is a cold
file cache without a restart, so what else a boot does at that time is not in
the numbers. The check alone was over the old limit of 300 seconds in both
cold runs, and it advanced all the time.

#### A runner at preshutdown, 2026-12-28

Windows sends preshutdown to all services at once. In the restart round of
step 8h the supervisor terminated its launch after its 30-second drain, the
runner's service saw its last launch end and stopped, and the supervisor could
no longer ask about it. It left the attempt to recovery, which released it
once, after the boot (task `b6859bed`).

At preshutdown a runner now goes on serving the client that is connected,
though its last launch has ended, until one of these:

| What happens | When the runner stops |
| --- | --- |
| The supervisor is done and disconnects | At once |
| The supervisor hangs with the connection open | At the end of `preshutdown_grace_seconds` (60) |
| No supervisor is connected | As soon as its launches have ended, as before |

The time Windows allows is 120 seconds, so the limits are as they were. The
supervisor needs its drain of 30 seconds, up to 10 to see the launch end, and
the release. The runner begins no removal of a launch at preshutdown: removing a
large build tree could take longer than Windows waits. One that already runs is
not cut short. It refuses a new request, and
its next start removes what has ended, as before. The refusal is logged and
does not hold up the release of a task or a review. A `[run] drain_seconds` set to 50 or more leaves it too little
time, and the release then waits for recovery as before. An ordinary stop of a
runner does not wait for its client: the supervisor is stopped first there.
Ordering the services was not chosen, since Windows applies such an order to
every shutdown of the machine and it is a machine-wide setting.

The serving loop is tested over a real pipe with a client that stays, one that
hangs and none, with a runner that has no launch. That a drain waits for its
client after its last launch ended is tested with a scripted fleet. Only a restart of the machine makes Windows send preshutdown,
and the owner decided on 2026-12-28 to accept this without one. So it is
**not shown** that an installed host releases the attempt before it stops.
Recovery after the boot is unchanged.

#### A lapsed lease of the host's own, 2026-12-28

When the network is away for longer than the lease, the host ends its launch
once the service answers again, and the service refuses the release with
`lease_expired`. In round `network-lapse` of step 8h the task then stayed
`recovery_required`: the loop claims ordinary work only, because a recovery
needs evidence of what the earlier holder left (task `1bfab1e8`).

Of its own attempt the host has that evidence. It releases only after the
launch has ended, it keeps none of the launch's files, and it registers no job.
So after a release refused with `lease_expired` it now does this in the
launch's session:

1. It reads the task. If the newest attempt is another session's, or has ended,
   it stops here.
2. It connects the session again, to have the project's present policy, and
   claims the task with `--mode=recovery` at the revision it read.
3. It resolves the recovery with the disposition `restart`, since nothing of the
   launch is kept.
4. It releases the attempt with the summary of the refused release. The task
   is then ready, and the next launch begins afresh.

The service gives the same answer about an attempt that was released, such as
one whose release arrived although its answer was lost. The host reads the
attempt's state first and recovers none that was released.

The recovery is an attempt too, and it can be cut off: the host may be ended in
the middle, or an answer may be lost. The launch's record therefore stays until
the service has given a final answer. A later try finds the recovery attempt by
the launch's session and goes on with the step that is missing. If that attempt
lapsed as well, it is recovered in the same way. A later try releases with the
text of a recovered launch; the first summary is in the ledger.

It is tried again at each poll. Until it gets its final answer the launch counts
against the concurrency limit, which is one: the host claims nothing meanwhile.
A try that got no answer (no network, a timeout, a service that is unavailable,
or an earlier request of the session that is still unanswered for one of these
reasons) is repeated for as long as that lasts, so the host goes on by itself
when the network is back, however long it was away. Until task `fd3697fa` such a
try was counted as well, and a launch that ended early in a longer loss left the
host idle until someone restarted it (seen in
[step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29)). The change is
tested with a stand-in for the CLI, and on an installed host the attempt of a launch
that ended early in a loss was recovered without a person ([step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31)). A recovery that is
cut off, and a project whose recovery is manual, have not run there.

A session file that the CLI cannot read or write for the moment is reported like a
lost answer, so it is tried again at each poll too, and each try is in the log.

Any other failure counts: after five of them the host claims nothing until it is
restarted, and has five more tries then. A CLI of another build than the service
wants is such a failure, since it sends nothing: the host goes on after its
restart with the right CLI.

The ledger's `lapse_recovery` line says what came of each try. A refusal by the
service is final: the launch then counts as settled. A project whose
`recovery_mode` is `manual` refuses the claim, and the task waits for a person.
A task with an open decision refuses the resolution after the claim was made, so
the host's recovery attempt holds it until that lease has run out, and then the
task waits for another recovery. The launch's session stays open in both cases,
since the service closes none that has an unresolved attempt. The same path runs
when a supervisor that was down for longer than the lease settles its record at
its next start. A service that was asked to stop claims no recovery: it keeps
the launch's record, and its next start settles that.

A reviewer's lapsed review needs none of this: unless the project's recovery is
manual, the service offers it to reviewers again. A candidate that the launch had
already pushed stays on its own reference and is not handed in.

The host's part is tested with a scripted CLI. The same commands were run by
hand with the real CLI on a local server with a lease of 30 seconds, with the
CLI ended while it waited for the claim, for the resolution and for the release,
and with a recovery that lapsed: each time the task was ready at the end. An
installed host did it on 2026-12-29, see [step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29).

#### Owner runbook for phase 4c

This is what the owner runs on MiniAir from an **elevated** session. Task
`62d9942f` followed it on 2026-11-11 until step 6 stopped the
[machine run](#phase-4c-machine-run-2026-11-11). Steps 1 to 6 and 9 below
are corrected from that run. Task `7b848696` followed it again on 2026-11-12
and was stopped by step 6 a second time
([second machine run](#phase-4c-second-machine-run-2026-11-12)); the
lifecycle rounds of step 7 were not run. Task `8981c84a` ran
steps 1 to 6 and 9 a third time on 2026-11-12, and
[step 6 passed](#station-observation-and-step-6-2026-11-12). Task
`4197c362` ran steps 1 to 7 and 9 on 2026-11-13
([third machine run](#phase-4c-third-machine-run-2026-11-13)): step 6
passed three times; the stop and supervisor-crash rounds passed, the
runner-stop round cannot run as written, the runner-crash round failed, and
the remaining rounds were not run. Task `ec6d901c` ran every step on
2026-11-14 ([fourth machine run](#phase-4c-fourth-machine-run-2026-11-14)):
step 6 and every round of step 7 passed, the reboot round on its second
attempt, and step 9 removed everything after one restart. Stop at the first
step that does not do what it says; do not work around it.

Corrections from the fourth machine run:

- Step 7, reboot and power loss: before the first half, turn off Windows'
  automatic restart sign-on, either with the
  `DisableAutomaticRestartSignOn` policy or with the owner's own setting
  (Settings > Accounts > Sign-in options, "Use my sign-in info to
  automatically finish setting up"). With it on, a Start-menu restart signs
  the owner in seconds after boot and shows only the lock screen, so waiting
  at that screen does not keep the machine signed out. The sign-in screen
  must ask for a PIN or password.
- Step 7, reboot and power loss: Windows' own Window Manager (`DWM-n`) and
  Font Driver Host (`UMFD-n`) sessions are interactive logon sessions that
  start at every boot. They are not a sign-in; count only a real account's
  session.
- Step 7, reboot and power loss: the logon type and the process that made
  the sign-in do not show who made it. On MiniAir the owner's own PIN
  sign-in and automatic restart sign-on both log type 11 by `svchost.exe`.
  Check instead that automatic restart sign-on was still off and that the
  first sign-in came at least the waiting time (three minutes) after boot.

Corrections from the third machine run:

- Step 7, runner stop: Windows refuses `sc.exe stop agentc-runner` while
  the supervisor runs (error 1051), because the supervisor is registered
  with `depend= agentc-runner`. Task `ec6d901c` redefined the round rather
  than the dependency: the refusal is what keeps a launch's runner from
  being stopped under its supervisor, so the round now expects it (see the
  table below).
- Step 7, runner crash: until task `76685e6b` is done, this round leaves the
  supervisor holding a launch it can neither settle nor drain, and the
  supervisor then does not stop (`STOP_PENDING`). Run it last; the removal
  then needs a restart first.
- Step 7, every round: `stand-in-judge` saying `ok: true` does not show that
  every claimed attempt was released. Check the round's trace for `release`
  and `cleanup`.
- Step 7, stop: the trace has `exited` (code 1) between `terminate` and
  `release`.
- Step 9: run after a restart with both services stopped, the removal
  removes the two service profiles at once; Windows has not loaded them.

Corrections from the third run of step 6:

- Step 6: a refusal's text now ends with what Windows shows about the
  station; record it whole. After a refusal the stand-in waits before it
  takes the item again, so the ledger no longer grows at every poll.
- An item that was claimed is never offered again, even when its launch
  failed to start; queue a new item for another try.
- Step 9: the two service profiles again stayed loaded after the services
  were deleted and need a restart before they can be removed.

Corrections from the second run:

- Step 6: a refusal's text may also say that Windows refused full access to
  the station (error 5), which is what a real service gets. After a refusal,
  stop the supervisor service before anything else: the stand-in takes the
  refused item again at every poll, so the ledger and the log grow until it
  is stopped.
- The steps were run from scripts that append each native command, its
  output and its exit code to a log file, without `Start-Transcript`. That
  recorded everything.
- Setting the preshutdown limit in step 4, before the first start, worked:
  both services read back 120 000 ms.

Corrections from the run:

- Step 3: the ledger is `stand-in\ledger.jsonl`, so the supervisor's account
  needs modify on `stand-in\` itself; `queue\` inherits it.
- Step 4 gains the preshutdown time limit. Each service tries to set its own
  at start and is refused (`OpenServiceW` error 5: a service's account has no
  `SERVICE_CHANGE_CONFIG` on its own service). That leaves the Windows
  default of 10 seconds, too short for the drain. `sc.exe` has no verb for
  it; the owner sets it through `ChangeServiceConfig2W`
  (`SERVICE_CONFIG_PRESHUTDOWN_INFO`).
- Record native command output to files. In the run, PowerShell 7's
  `Start-Transcript` dropped most of the output of `sc.exe` and `icacls`.
- Step 9: deleting the services leaves each virtual account's profile under
  `C:\Windows\ServiceProfiles\`. Windows kept both hives loaded after the
  services stopped, so the profiles can be removed only after a restart.

1. **Files.** Build `agentc-supervisor.exe` in release mode from the exact
   commit under test and record its SHA-256. Copy it and the probe fixture to
   `C:\Program Files\agentc\`. Copy the example configuration there as
   `supervisor.toml`.
2. **Register the services, stopped.** Each runs as its own virtual service
   account, which Windows creates with the service:

   ```text
   sc.exe create agentc-runner start= demand obj= "NT SERVICE\agentc-runner" binPath= "\"C:\Program Files\agentc\agentc-supervisor.exe\" --config \"C:\Program Files\agentc\supervisor.toml\" windows-service"
   sc.exe create agentc-supervisor start= demand depend= agentc-runner obj= "NT SERVICE\agentc-supervisor" binPath= "\"C:\Program Files\agentc\agentc-supervisor.exe\" --config \"C:\Program Files\agentc\supervisor.toml\" windows-service --role supervisor"
   sc.exe showsid agentc-runner
   sc.exe showsid agentc-supervisor
   ```

   Put the supervisor's SID in `[windows_service] client_sid` and the
   runner's in `[windows_supervisor] runner_sid`.
3. **Directories.** Create `C:\ProgramData\agentc\runner`,
   `...\runner\stand-in-launches`, `...\supervisor` and `...\stand-in\queue`.
   Grant the runner's account modify on the two runner directories and the
   supervisor's account modify on `...\supervisor` and `...\stand-in` (which
   holds the ledger and the queue), and nothing to anyone else beyond the
   system and administrators. Record `icacls` of each.
4. **Bounded recovery and the preshutdown limit.** `sc.exe failure
   agentc-runner reset= 86400 actions= restart/60000/restart/60000//` and the
   same for `agentc-supervisor`: two restarts, then none. Set both services'
   preshutdown time limit to `preshutdown_timeout_seconds` (120 by default)
   through `ChangeServiceConfig2W` and read it back with
   `QueryServiceConfig2W`.
5. **Start without the stand-in.** Start both. Expect: both `RUNNING`; the
   runner's `service.log` says `running`; the supervisor's
   `heartbeat.json` says `state: "stopped"` with the reason that no harness
   is supported; no pipe client appears in the runner's log. Record the
   token privileges and groups of both service processes.
6. **Can the runner launch at all as a service?** A service's logon
   session already has a window station. Since task `7f6f242d` the launcher
   takes it over once
   [Windows confirms it is the runner's alone](#the-station-of-a-runner-that-is-a-service);
   that needs no installation step and made one launch under the Service
   Control Manager on 2026-11-12. Enable the stand-in with the probe fixture, queue one item, and
   watch the ledger. Expect one `prepare`, a `start` and an exit. If the
   launch is refused with `station_not_ours`, record the `prepare_result`
   line, whose text names the fact Windows did not confirm and what Windows
   shows about the station, check that
   `stand-in-launches` is empty and that the `cleanup` line says
   `"removed": "nothing"`, and stop: that is a finding for a new task, not
   something to configure around.
7. **Lifecycle rounds**, each with fresh queued items, each ended by
   `stand-in-judge` on the ledger and by a check that no fixture process, no
   AppContainer profile of the run and no launch directory is left:

   | Round | Action | Expect |
   | --- | --- | --- |
   | Stop | `sc.exe stop agentc-supervisor` during a launch | Admission ends, the launch is asked to stop and ended at the deadline, `STOPPED` with exit code 0 |
   | Runner stop | `sc.exe stop agentc-runner` during a launch | Windows refuses the stop with error 1051, because the supervisor depends on the runner; both services keep their process ids; the launch runs to its own end and is released and cleaned up as usual (redefined after the [third run](#phase-4c-third-machine-run-2026-11-13)) |
   | Supervisor crash | Kill the supervisor process during a launch | Windows restarts it; it claims nothing while the launch may run, then releases and goes on |
   | Runner crash | Kill the runner process during a launch | Windows ends the launch with the job; the restarted runner reclaims it; the supervisor releases |
   | Child crash | Kill the fixture's root process | The launch is seen exited and released; nothing is left in the job |
   | Logoff | Log the owner off and on during a launch | Nothing changes for either service |
   | Reboot | Restart Windows during a launch, with both services set to `auto` | Preshutdown drains within the limit; after boot, without logon, both run and the earlier launch is settled, not started again |
   | Power loss | Reset the machine without shutdown (a virtual machine, if MiniAir may not be reset) | After boot the earlier launch is settled from the journal and the ledger, not started again |

8. **Record** the ledger, both `service.log` files, the heartbeat, the
   application event log entries of both services and the `sc.exe qc` and
   `sc.exe qfailure` output as one pinned artifact, with the commit and the
   binary's hash.
9. **Remove.** `sc.exe delete` both services, delete the directories and the
   files under `Program Files`, and confirm no AppContainer profile named
   `agentc.standin.*` is left. After a restart, once Windows reports them
   unloaded, remove the two virtual accounts' profiles (`Win32_UserProfile`
   for each service SID).

Not covered by this runbook and still open after it: a real coordinator, any
provider harness, the reviewer side, brokers, the installer, and resource
caps and quiet hours, which need the real loop's admission to mean anything.

### Phase 4c machine run, 2026-11-11

Task `62d9942f-7b8c-4f0c-b300-bc5553c7aa15`. The owner ran every step that
registered, started, stopped or removed a service in an elevated PowerShell 7
session on MiniAir (Windows 11 Pro 10.0.26300); the agent session prepared
the scripts, read the results and wrote this record. `agentc-supervisor.exe`
was built in release mode from `1d2a73eb0ca4393aec8a781519eb9d19a84322a8`,
SHA-256 `57b5440d4b0f2f55b0ebaa14d789eebe69d94630cc706333cb9263f2f63d9336`;
the probe fixture's SHA-256 was
`ec304c355a25ff805b3dffe2756da8984e21ecc8d6991049c9b1834172448ab6`. The
evidence is coordinator artifact `8b0c1cca-fc30-49d1-9912-62f02ea216aa`, SHA-256
`84d3b5671279c1d8bb9c055f8fd61c3f57b05fea709530193bdf920e58583181`: one zip
of the run's logs, ledgers, transcripts and removal records with the owner
scripts, packed by registered job `37bb68a2-d98a-40d7-a9a9-98b6ea97cae6`.
All times are UTC.

**Install (runbook steps 1 to 4), 17:43.** Both services registered stopped,
demand start, as `NT SERVICE\agentc-runner` and `NT SERVICE\agentc-supervisor`,
the supervisor depending on the runner, each with two 60-second restarts and
a one-day reset. The service SIDs matched the ones in the configuration. The
directories' access lists were exactly as step 3 asks, with the correction
above. Both services' security descriptors grant service logon users only
query, interrogate and read-control, which is why neither service can set its
own preshutdown limit. Read back before it was set, the effective limit was
10 000 ms on both; the owner set 120 000 ms and it read back as set.

**Start without the stand-in (step 5), 18:20: passed as written.** Both
`RUNNING`. The runner's log said `start-up: 0 reclaimed, 0 may still run, 0
failed, 0 unreadable` and `running`, and showed no pipe client. The
supervisor's heartbeat said `state: "stopped"` with the reason that no
provider harness is supported on Windows. Both service tokens: their own
service SID as user, High integrity, session 0, `SERVICE`, `ALL SERVICES`,
`Users`, `Authenticated Users`, `CONSOLE LOGON` and their logon session; no
administrators group. Privileges: `SeChangeNotify`, `SeImpersonate` and
`SeCreateGlobal` enabled; `SeShutdown`, `SeUndock`,
`SeIncreaseWorkingSet` and `SeTimeZone` present and disabled.

**Can the runner launch as a service (step 6), 18:36: no.** With the stand-in
on and one item, `probe-1`, queued, the supervisor connected to the runner's
pipe and the runner served it only after checking its SID (`serving
S-1-5-80-3306791472-…`). Every prepare was then refused: *the logon session's
window station was made by another program; the launcher starts nothing in a
station it does not control*. The launcher only accepts the unnamed station
of its logon session if it creates it itself (`CreateWindowStationW` with
`CWF_CREATE_ONLY`); a service's logon session already has one when the
service starts, so creation fails with `ERROR_ALREADY_EXISTS`. The phase 2 and
3 role-account runs never met this because their logon session had no
station yet. The run stopped here as the task requires.

The same step showed a second defect. The runner makes a launch's `-control`
and `-work` directories before the station step, journals nothing when the
step fails and does not remove them. The remote runtime's cleanup then finds
no journal entry, removes nothing, and the ledger still records `cleanup` with
`ok: true`. The item is never claimed, so the loop prepares it again at every
poll: from 18:36:18 to 18:43:31 the ledger holds 44 prepares and 44 cleanups
and 88 launch directories were left. `stand-in-judge` found no problem in the
ledger, which is right for what it judges: nothing was started or released.
No fixture process and no AppContainer profile was left.

**Stop and removal, 18:43.** Both services stopped with exit code 0; the
runner logged `the client is gone` and `stopped: every launch is confirmed
ended`. The owner deleted both services, `C:\Program Files\agentc` and
`C:\ProgramData\agentc`, which removed the leftover directories. The two
virtual accounts' profiles stayed: Windows still had both hives loaded, and
a removal tried at 18:52 was refused for that reason. MiniAir was restarted
at 18:55; at 19:02 Windows reported both profiles unloaded and the owner
removed them. No service, profile or profile folder of either account is
left (`removal-profiles.json`).

| Item | Result |
| --- | --- |
| Registration under two virtual service accounts, failure actions, access lists | **Demonstrated** |
| Both services start, report running and stop with exit code 0 under the SCM | **Demonstrated** (demand start, stopped by `sc.exe stop`) |
| Supervisor without a harness claims nothing and says why | **Demonstrated** |
| The runner's pipe admits the supervisor by SID across two service accounts | **Demonstrated** |
| The services set their own preshutdown limit | **Failed**: refused with error 5; set by the owner instead |
| A launch made by the runner as a service | **Failed**: `station_not_ours`; follow-up task `7f6f242d` |
| A refused prepare leaves nothing behind | **Failed**: two directories per attempt; follow-up task `7f6f242d` |
| Rounds: supervisor stop, runner stop, supervisor crash, runner crash, child crash, logoff, reboot with preshutdown, power loss | **Not run**: no launch can be made |
| Boot without logon, orphan cleanup of launches | **Not run** |

### Phase 4c second machine run, 2026-11-12

Task `7b848696-e197-44b4-a273-e9b4a3c161e4`, on MiniAir (Windows 11 Pro
10.0.26300), after task `7f6f242d` put the window-station take-over on
`main`. `agentc-supervisor.exe` was built in release mode from
`d36ceffdbd2a34126084f148dc9afe869a970c3d`, SHA-256
`6436dd555dce83c9ea16bca3377b4abf632f6902255d572eceec3a921cc3afd0`; the
probe fixture's SHA-256 was
`d8f1cc8f1ce88b748c66413e6fb90cf0a5767375759145b40036d743a056231b`. The
machine had no `agentc` service, directory or service profile before the
run. The evidence is coordinator artifact
`ad0cb3e1-779d-4383-a2c1-95f838530fb7`, SHA-256
`ae9216cff929c30fe90556f103b648e2b23c87395af8b0d9757883e925ec76f7`: one zip
of the run's logs, ledgers, registration and removal records with the
scripts. All times are UTC; the run was on the evening of 2026-11-11 local
time.

Who ran what: the owner ran runbook steps 1 to 6 as one script in an
elevated PowerShell 7 session. The stop, the final evidence copy and the
removal were run by the agent session, which was elevated, after the owner
said in the session that it may run that script. The owner restarted
MiniAir; the profile removal after it was run by the agent session, again
elevated, when the owner told it to continue the task.

**Install (steps 1 to 4), 03:51.** Both services registered stopped, demand
start, under their virtual accounts, the supervisor depending on the runner,
with two 60-second restarts and a one-day reset. The service SIDs matched
the configuration. The directories' access lists were as step 3 asks: the
system and administrators with full control, the runner's account with
modify on `runner\` and `runner\stand-in-launches\`, the supervisor's with
modify on `supervisor\` and `stand-in\`. The owner's script set the
preshutdown limit of both services to 120 000 ms before the first start and
it read back as set. At start each service still tried to set its own and
logged the refusal (`OpenServiceW` error 5), as in the first run.

**Start without the stand-in (step 5), 03:51: passed as written.** Both
`RUNNING`; the runner logged `start-up: 0 reclaimed, 0 may still run, 0
failed, 0 unreadable` and `running`; the supervisor refused every claim
because no provider harness is supported on Windows. Both tokens were
recorded (`tokens.json`).

**Can the runner launch as a service (step 6), 03:52: no.** The supervisor
was restarted with the stand-in on and one item, `probe-1`, queued. The
runner served it after checking its SID. Every prepare was refused:

```text
the runner refused "prepare": the logon session's window station was made by another program (Windows refused full access to it with error 5); the launcher starts nothing in a station it does not control
```

The station exists, as in the first run. The take-over then opens it with
every right, and Windows denied that to `NT SERVICE\agentc-runner`. The
four facts of the
[take-over](#the-station-of-a-runner-that-is-a-service) were therefore
never checked, and the run recorded only the error code: the station's
owner and access list are not known. The run stopped here as the task
requires; follow-up task `8981c84a-8275-4cca-9018-b7a760b1f582`.

The refusal left nothing, which the first run did not show. From 03:52:29
to 03:56:41 the ledger holds 26 `prepare`, 26 `prepare_result` with `ok:
false` and the text above, and 26 `cleanup` with `ok: true` and `"removed":
"nothing"`. `stand-in-launches` was empty at both checks, no fixture process
and no AppContainer profile or folder of the run existed, and
`stand-in-judge` found no problem. The item was taken again at every
10-second poll, each time as a new session and without a claim line; whether
a refused prepare should back off is part of the follow-up task.

**Stop and removal, 03:56.** `sc.exe stop` ended the supervisor and then
the runner, both with exit code 0; the runner logged `the client is gone`
and `stopped: every launch is confirmed ended`. Both services,
`C:\Program Files\agentc` and `C:\ProgramData\agentc` were then deleted and
confirmed gone (`removal.json`). Windows still had both virtual accounts'
profiles loaded. After the owner's restart at 04:02, the profile removal at
04:08 removed both profiles, which the run had created at 03:51, and found
no `agentc` service, profile or profile folder left
(`removal-profiles.json`).

| Item | Result |
| --- | --- |
| Registration from the recorded commit and hash under two virtual service accounts, failure actions, access lists | **Demonstrated** again |
| Preshutdown limit set at installation by the owner and read back | **Demonstrated** (120 000 ms on both) |
| Both services start, run and stop with exit code 0 under the SCM; the pipe admits the supervisor by SID | **Demonstrated** again |
| A launch made by the runner as a service | **Failed**: Windows refuses the runner full access to its session's window station (error 5); follow-up task `8981c84a` |
| A refused prepare leaves nothing behind and the ledger says so | **Demonstrated** under the SCM: 26 refusals, nothing left |
| The four facts of the take-over under the SCM | **Not reached** |
| Rounds: supervisor stop, runner stop, supervisor crash, runner crash, child crash, logoff, reboot with preshutdown, power loss | **Not run**: no launch can be made |
| Boot without logon, orphan cleanup of launches | **Not run** |

### Station observation and step 6, 2026-11-12

Task `8981c84a-8275-4cca-9018-b7a760b1f582`, on MiniAir (Windows 11 Pro
10.0.26300), on the afternoon of 2026-11-12 local time. It is not the third
4c run: it repeats runbook steps 1 to 6 and 9 to read the station of a real
service and to try the take-over made from that reading. No lifecycle round
was run. The machine had no `agentc` service, directory or service profile
before the run. The evidence is coordinator artifact
`646343e9-1e07-455c-8a88-a9ae0afd000f`, SHA-256
`11df19cadfaa9917e6ebaf097308370b9f2cbf10214899576b05373b36037306`: one zip
of the run's logs, ledgers, registration and removal records with the
scripts, packed by registered job `b15bfb73-d120-4073-aa67-30822592fd67`.
All times are UTC.

Who ran what: every script was run by the agent session, which was
elevated, after the owner said in the session, each time it was asked, that
it may: the install and first step 6, each replacement of the binary, and
the removal. The owner has not restarted MiniAir, so the two service
profiles are still there.

Three release builds of `agentc-supervisor.exe` were used, each from a clean
checkout of the commit named; the probe fixture's SHA-256 was
`1d8adbcaeecdaeb19421f9c61d1fa628e8ed443ff65affd554b84be2c3a3e168`.

| Build | Commit | SHA-256 | What it adds |
| --- | --- | --- | --- |
| Diagnostic | `e0219df4908d4387e5d11f9f5ab51775fbf145f5` | `19cbccd8b008aac432e66126964963beed3209c3f9b62e37d1385781e9cd4d1f` | The refusal says what Windows shows |
| Take-over | `a08f29909c6072387f9f9be8ab887368ce81733d` | `20f7a68dc6214f4a99e17f77569893a45e4035b8bdf79e19e83ac0b7b01409b3` | The station is opened with the rights its owner is granted; the stand-in's wait |
| Environment | `ce61cc92fa2ac74a94a628a48130cc1d35eae4f7` | `03bfad6642afe286d6fc8295ec04648947b9819be79a2a703eb2a9fe71604520` | `LOCALAPPDATA` in a stand-in launch's environment |

**Install and start (steps 1 to 5), 19:00, diagnostic build.** As in the
second run: both services registered stopped under their virtual accounts,
the access lists as step 3 asks, the preshutdown limit set to 120 000 ms and
read back, both `RUNNING`, tokens recorded (`tokens.json`).

**Step 6 with the diagnostic build, 19:00: refused, and the refusal says
why.** With the stand-in on and `probe-1` queued, both prepares before the
supervisor was stopped were refused with:

```text
the runner refused "prepare": the logon session's window station was made by another program (Windows refused full access to it with error 5; Windows shows: this process is S-1-5-80-2505214551-3868131734-2396360996-2952680925-136825992 in Service-0x0-c86f2ae$; Service-0x0-c86f2ae$ has security "O:S-1-5-80-2505214551-3868131734-2396360996-2952680925-136825992G:S-1-5-80-2505214551-3868131734-2396360996-2952680925-136825992D:(A;;DCLCSWWPDTSDRCWDWO;;;S-1-5-80-2505214551-3868131734-2396360996-2952680925-136825992)(A;OINPIO;CCDCLCSWDTLOSDRCWDWO;;;S-1-5-80-2505214551-3868131734-2396360996-2952680925-136825992)(A;;CR;;;BA)(A;OINPIO;CCDTLO;;;BA)S:NO_ACCESS_CONTROL"; of the rights 0x000f037f it grants this process 0x000f006e (not WINSTA_ENUMDESKTOPS, WINSTA_WRITEATTRIBUTES, WINSTA_ENUMERATE, WINSTA_READSCREEN); other processes in the logon session: []); the launcher starts nothing in a station it does not control
```

What that means is set out under
[the station of a runner that is a service](#the-station-of-a-runner-that-is-a-service):
the runner owns its station and may rewrite its access list and label. Each
refusal left nothing: `cleanup` said `"removed": "nothing"`,
`stand-in-launches` was empty and `stand-in-judge` found no problem. This
build did not yet have the stand-in's wait, so the item was taken again
after 10 seconds.

**Step 6 with the take-over build, 19:08: the station was taken over; the
launch failed to start for another reason.** Both services were stopped,
the binary replaced and both started. The prepare succeeded, which it never
had under the Service Control Manager, `probe-1` was claimed, and the start
was refused: `CreateProcessW failed with Windows error 203`. The stand-in's
environment held only `SystemRoot`. The runner ended what it had made, the
attempt was released and `cleanup` said `"removed": "launch"`; nothing was
left.

**Step 6 with the environment build, 19:13: passed.** With a new item,
`probe-2`, the ledger holds `prepare`, `claim`, `start`, `start_result`
with `ok: true` (process 20048), `exited` with code 0 after 21 seconds (the
fixture sleeps 20), `release` and `cleanup` with `"removed": "launch"`.
`probe-1`, claimed before, was not offered again. `stand-in-launches` was
empty, no fixture process and no AppContainer profile or folder of the run
existed, and `stand-in-judge` found no problem.

**Stop and removal, 19:21.** Both services stopped; the runner logged
`stopped: every launch is confirmed ended` each time it was stopped. Both
services, `C:\Program Files\agentc` and `C:\ProgramData\agentc` were deleted
and confirmed gone (`removal.json`). Windows still had both virtual
accounts' profiles loaded, so they were **not removed**; `profiles.ps1` of
the kit removes them after a restart.

| Item | Result |
| --- | --- |
| The owner, access list, label and granted rights of a real service's window station | **Recorded** from the runner's own refusal |
| The refusal names those facts and leaves nothing behind | **Demonstrated** under the SCM |
| The take-over under the SCM: the open with the owner's rights, the four facts, the rewrite, the read-back and the open with every right | **Demonstrated** for one runner start and one launch |
| A launch made by the runner as a service: prepare, start, exit seen, release, cleanup | **Demonstrated** once (`probe-2`, exit code 0) |
| A failed start after a claim is released and cleaned up | **Demonstrated** once (`probe-1`, error 203) |
| The stand-in's wait after a refused prepare | **Not seen** under the SCM: no prepare failed with a build that has it |
| A second launch in the same station, a runner restarted into a station it rewrote | **Not run** as such. The runner was restarted between builds, each time into a new logon session |
| Rounds: supervisor stop, runner stop, supervisor crash, runner crash, child crash, logoff, reboot with preshutdown, power loss | **Not run**; the [third 4c run](#phase-4c-third-machine-run-2026-11-13) is its own task |
| Removal of the two service profiles | **Done** on 2026-11-13 at 02:24 UTC, after the owner restarted MiniAir, by task `4197c362` before its install |

### Phase 4c third machine run, 2026-11-13

Task `4197c362-2bd5-4ad0-8d66-170984a12094`, on MiniAir (Windows 11 Pro
10.0.26300). `agentc-supervisor.exe` and the probe fixture were built in
release mode (`--locked`) from a clean checkout of `main` at
`103e640a304355190e8f8be9c9d4ac8934629d3b`, which contains task
`8981c84a`'s result. The binary's SHA-256 was
`18d0204b8333e0bfee3256225b60f142a6473edf321776c9690a719e7daa8cd3`; the
fixture's was
`2c650d2906e137d9504650d343337f4007650ca084d9055690bd251229755a85`. Before
the install the machine had no `agentc` service, directory or service
profile. The evidence is coordinator artifact
`20c5927b-dfb6-4c12-9640-cfbbbc55c20e`, SHA-256
`033a333f4cd483c46cc3088cb6d1015c87dbabb985362c72a7d9adb140855817`: one zip
of the run's logs, ledgers, both service logs, heartbeats, the services'
application and Service Control Manager event log entries, `sc.exe qc` and
`qfailure` output, token privileges and groups, `icacls` output, the
manifest with the commit and hashes, and the scripts, packed by registered
job `7629a914-c0b7-4ba2-8cf9-37ca4e16ade6`. All times are UTC; the rounds
ran in the night of 2026-11-12 to 13 local time.

Who ran what: every script ran in an elevated session on MiniAir, each only
after the owner's go-ahead in the agent session. The owner restarted
MiniAir before the install and once more before the removal, and decided to
stop the rounds at the runner-crash finding.

**Install (steps 1 to 5), 05:14: passed as written.** The installed hashes
matched the build. Both services registered stopped, demand start, under
their virtual accounts, the supervisor depending on the runner, with two
60-second restarts and a one-day reset. The preshutdown limit was set to
120 000 ms on both before the first start and read back. The directories'
access lists were as step 3 asks. Both `RUNNING` with the stand-in off
(runner process 15212, supervisor 19036), tokens recorded (`tokens.json`),
and no fixture process, AppContainer profile or launch directory. As in the
earlier runs, every start of the runner logs `preshutdown time limit not
set: OpenServiceW failed with Windows error 5`; the limit set at
installation stays in place.

**Step 6, 05:23: passed three times.** With the stand-in on, each item
traced `prepare claim start start_result exited release cleanup`, its
cleanup saying `"removed": "launch"`. `s6-first` and `s6-same-station` were
made by runner process 15212, the second in the station the first had taken
over. Both services were then stopped and started through the Service
Control Manager, and the new runner process, 6528, made `s6-after-restart`.
`stand-in-judge` found no problem and nothing was left.

**Stop round, 06:17: passed.** `sc.exe stop agentc-supervisor` 11 seconds
into a launch. Trace: `prepare claim start start_result stop_requested
terminate exited release cleanup`. The fixture ignores a stop request, so it
was ended at the 30-second drain deadline and exited with code 1; the
release says the launch exited after a drain because the host supervisor
stopped. The supervisor was `Stopped` with exit code 0, the judge found no
problem and nothing was left.

**Runner-stop round, 06:18: not run as written.** `sc.exe stop
agentc-runner` during a launch was refused:

```text
[SC] ControlService FAILED 1051:
A stop control has been sent to a service that other running services are dependent on.
```

The supervisor depends on the runner, so Windows does not stop the runner
while the supervisor runs. Nothing was stopped. The round's 180-second
launch ran to its end with code 0 at 06:21:39 and was released and cleaned
up; a check at 06:21:48 found nothing left.

**Supervisor-crash round, 06:22: passed.** The supervisor's process
(17088) was killed during a launch and a second item was queued. Windows
restarted the supervisor about 60 seconds later (process 15380, connected
to the runner at 06:23:21). It then recorded `recover` with
`may_be_running` every 10 seconds while the fixture ran, eleven times,
`ended` at 06:25:11 when the 180-second fixture ended, then `release` and
`cleanup` with `"removed": "launch"`. Only then was the second item
claimed; it exited with code 0 and was released. The judge found no problem
and nothing was left.

**Runner-crash round, 06:28: failed.** The runner's process (6528) was
killed during launch `5a5fd655-c78f-461b-bdc0-248a2578f456`. The fixture was
gone within 3 seconds, and Windows restarted the runner about 60 seconds
later (process 15056), which logged `start-up: 1 reclaimed` and `reclaimed
5a5fd655-…`. The supervisor never released the attempt. Its log repeats,
about once a second:

```text
agentc-supervisor run: observe the launch: the runner refused "observe": launch 5a5fd655-c78f-461b-bdc0-248a2578f456 is not prepared
```

It renewed the dead launch's attempt every 60 seconds until its 240-minute
budget was spent at 10:28. Its drain then failed as well: the restarted
runner refused `request_stop` (`is not prepared`) and `terminate` (`was not
prepared by this runner`), and the supervisor went back to observing. Its
launch record (`released: false`, with the job of runner process 6528) and
the launch's `-control` and `-work` directories were left. No fixture
process and no AppContainer profile of the run was left. `stand-in-judge`
still found no problem: it judges what the ledger holds, and an attempt
that is never released breaks none of its rules.

**Child-crash, logoff, reboot and power-loss rounds: not run.** The owner
stopped the rounds at the runner-crash finding.

**Removal (steps 8 and 9), 18:36 and 18:54.** The first removal stopped at
its first action. `sc.exe stop agentc-supervisor` was accepted, but the
service stayed `STOP_PENDING` past 180 seconds with its checkpoint still
advancing: its stop waits on the same launch. Nothing was removed or worked
around; both service logs, the heartbeat, the ledger and `sc.exe queryex`
were saved. On the owner's decision MiniAir was restarted (a Restart, at
18:46); both services are demand start and stayed stopped. The removal run
again at 18:54 found both services stopped and recorded their
configuration. Its final check found no fixture process, the judge no
problem, and the two launch directories of `5a5fd655` still there. It
deleted both services, `C:\Program Files\agentc` and
`C:\ProgramData\agentc`, and removed both service profiles, which the run
had created at 05:14 and Windows had not loaded since the restart. No
service, directory, profile, profile folder or fixture process is left
(`removal.json`). The runner's hive was not loaded at the final check, so
its AppContainer mappings could not be listed; the hive went with the
runner's profile.

The findings are task `76685e6b-b701-4f61-a95a-e8289c4673a5`: settle a
launch the restarted runner no longer knows, let the supervisor stop while
such a launch is outstanding, and the runner's refused preshutdown limit.

| Item | Result |
| --- | --- |
| Registration from the recorded commit and hash under two virtual service accounts, failure actions, preshutdown limit, access lists | **Demonstrated** |
| Step 6 under the SCM: prepare, start, exit seen, release, cleanup | **Demonstrated** three times |
| Further launches in the same station by the same runner process | **Demonstrated**: `s6-same-station`, and every round after step 6 reused runner process 6528 |
| A launch after the runner was stopped and started through the SCM | **Demonstrated** once (`s6-after-restart`) |
| A launch by a runner the SCM restarted after a crash | **Not reached**: the runner-crash round failed first |
| Round: supervisor stop | **Passed** |
| Round: runner stop | **Not run as written**: Windows refuses with error 1051 while the supervisor runs |
| Round: supervisor crash | **Passed** |
| Round: runner crash | **Failed**: the launch ended and the restarted runner reclaimed it, but the supervisor never released the attempt; task `76685e6b` |
| Rounds: child crash, logoff, reboot with preshutdown, power loss | **Not run**: stopped at the runner-crash finding on the owner's decision |
| The supervisor stops on request while a launch it cannot settle is outstanding | **Failed**: `STOP_PENDING` past 180 seconds, cleared only by a restart; task `76685e6b` |
| `stand-in-judge` catches an attempt that is never released | **No**: it found no problem after the runner-crash round |
| The stand-in's wait after a refused prepare | **Not seen**: no prepare was refused |
| Boot without logon, orphan cleanup of launches | **Not run** |
| Removal of both services, both trees and both service profiles | **Demonstrated**, after one restart |

### Phase 4c fourth machine run, 2026-11-14

Task `ec6d901c-1277-40bb-93b7-babaf51d2cc5`, on MiniAir (Windows 11 Pro
10.0.26300). `agentc-supervisor.exe` and the probe fixture were built in
release mode (`--locked`, rustc 1.99.1) from a clean checkout of `main` at
`29d97e9c0b31b013c5778de8604f2cded53d7d9a`, which contains task
`76685e6b`'s result (`bfb5046`). The binary's SHA-256 was
`3525bddf3fa556f486c493c9175eeae46fd24b2c7c959b3d47e62df64499069d`; the
fixture's was
`fc037078de664908708c640d9ae124ff564efecdb868b8033b9b6150e09d4a15`. Before
the install the machine had no `agentc` service, directory or service
profile. The evidence is coordinator artifact
`d8804bf9-597a-4f15-a118-a7d9aee69b0c`, SHA-256
`eacb8d164ed50e928a1e17e1bad669dd4cefc94e42908271fb513b578a774b91`: one zip
of the run's logs, ledgers, both service logs, heartbeats, the services'
application and Service Control Manager event log entries, the System log
events of the reboot and power-loss rounds, the sign-in diagnosis,
`sc.exe qc` and `qfailure` output, token privileges and groups, the
manifest with the commit and hashes, and the scripts, packed by registered
job `523f361b-0481-4854-9fee-0e32ca643559`. It was packed from a copy of
the kit in which the owner's account name is replaced with `OWNER`; its
`SANITIZED.txt` lists the three files that changed. All times are UTC; the
run was on the evening of 2026-11-13 local time.

Who ran what: on the owner's instruction, the agent ran every step it could
from the owner's elevated Claude Code session, without a go-ahead per step.
The logoff, reboot and power-loss rounds end that session; only the owner
signs out, restarts or cuts power.

The kit was the third run's, with two changes. The runner-stop round was
redefined (see the corrections above the runbook), and every round now
writes whether the session's trace holds `release` and `cleanup`, because
`stand-in-judge` saying `ok: true` does not show that the attempt was
released.

**Install (steps 1 to 5), 01:28: passed as written.** The preshutdown limit
read back 120 000 ms for both services. The runner's `service.log` says
`start-up: 0 reclaimed, 0 may still run, 0 failed, 0 unreadable` and
`running`; the supervisor's heartbeat says `state: "stopped"` with the
reason that no provider harness is supported on Windows; no pipe client
appeared.

**Step 6, 01:29 to 01:31: passed three times.** `s6-first`,
`s6-same-station` (same runner process) and `s6-after-restart` (after both
services were stopped and started) each traced `prepare claim start
start_result exited release cleanup` with `removed: launch`.

**Rounds that need no session change, 01:31 to 01:44: all passed.**

| Round | Result |
| --- | --- |
| Stop | **Passed**: `... start_result stop_requested terminate exited release cleanup`; the supervisor `STOPPED` with exit code 0; the fixture gone |
| Runner stop, as redefined | **Passed**: `sc.exe stop agentc-runner` refused with 1051; both services kept their process ids; the launch ran to its own end and traced `exited release cleanup` |
| Supervisor crash | **Passed**: Windows restarted the supervisor after 60 s (pid 1100 to 9292); the trace shows `recover:may_be_running` while the fixture ran, then `release` and `cleanup`; the second item was claimed only after that |
| Runner crash | **Passed**: the fixture was gone within 3 s of the runner's death; Windows restarted the runner (pid 20256 to 13516); the supervisor traced `gone release cleanup` (`removed: nothing`, the restarted runner had reclaimed the directories) and kept running. Task `76685e6b`'s fix holds on the machine |
| Child crash | **Passed**: `exited` with code 1, `release`, `cleanup` with `removed: launch` |

After every round `stand-in-judge` found no problem and no fixture process,
AppContainer mapping or folder, or launch directory was left.

**Logoff, 01:46 to 01:54: passed.** The owner signed out and in again at
01:51. Afterwards the runner (pid 13516) and the supervisor (pid 13492) had
the same process ids and the fixture was still running; an ordinary
supervisor stop then traced `stop_requested terminate exited release
cleanup`. The judge found no problem and nothing was left.

**Reboot, first attempt, 01:57 to 02:09: failed.** Both services were set to
`auto` and a launch was started at 01:57:46. The owner restarted from the
Start menu at 01:58:51. Preshutdown asked the launch to stop at 01:58:58
and ended it at 01:59:28, and Windows shut down at 01:59:47, well within
the 120 000 ms limit. Windows booted at 01:59:56. After boot the supervisor
traced `recover:ended release cleanup` (`removed: nothing`); the item was
asked to start once, the fixture was gone, the judge found no problem and
nothing was left.

The round still does not show what it must: that both services run *without
logon*. The owner waited three minutes at the screen after boot, as asked,
but Windows had already signed the owner's account in at 02:00:10, 14 s
after boot (logon type 11, started by `svchost.exe`). With the owner still
waiting, that can only be automatic restart sign-on, which then shows only
the lock screen. The second attempt showed that the logon type and process
alone do not prove it. The runner started
at 02:00:15 and the supervisor at 02:00:16, after that sign-in. The kit's
own check was wrong too: it counted Windows' `DWM-1`, `UMFD-0` and `UMFD-1`
sessions (02:00:05) as the first sign-in, so its "before sign-in" could
never have been true. Both are recorded as corrections above the runbook.
The kit was fixed during the run: `session-before.ps1` refuses the reboot
and power-loss rounds while automatic restart sign-on is on, and
`session-after.ps1` counts only a real account's session and logs which
process made it. The reboot round is run again.

**Reboot, second attempt, 02:17 to 02:29: passed.** The owner turned
automatic restart sign-on off ("Use my sign-in info to automatically finish
setting up"), and `session-before.ps1` read it back as off (owner opt-out 1).
Both services were set to `auto` and a launch was started at 02:17:38. The
owner restarted from the Start menu at 02:19:20. Preshutdown asked the
launch to stop at 02:19:26 and ended it at 02:19:56, and Windows shut down
at 02:20:23, within the 120 000 ms limit. Windows booted at 02:20:38. The
runner started at 02:20:55 and the supervisor at 02:21:05. The owner waited
at a sign-in screen that asked for a PIN and signed in at 02:27:28, 6 min
50 s after boot. That was the only interactive sign-in since boot. At
02:21:05, before the sign-in, the supervisor traced `recover:ended release
cleanup` (`removed: nothing`). No System log error named an `agentc`
service. The item was asked to start once, the fixture was
gone, the judge found no problem and nothing was left. Both services went
back to `demand`.

The kit's own check called this a failure: it said that a sign-in made by
`svchost.exe` means Windows signed in by itself. That rule was wrong. The
owner's PIN sign-in was logged exactly like the first attempt's automatic
one: a `4624` event of type 11 by `svchost.exe`, logon process `User32`,
package `Negotiate`, and the same Winlogon events. The owner confirmed
having signed in by hand. Only the time after boot, with automatic restart
sign-on off, tells the two apart. On the owner's decision the round is
recorded as passed and the check as a finding. `session-after.ps1` now logs
whether automatic restart sign-on is still off and how many seconds after
boot the first sign-in came, which must be at least 180.

**Power loss, 02:38 to 02:47: passed.** `session-before.ps1` read
automatic restart sign-on back as off (owner opt-out 1), both services were
set to `auto`, and a launch was started at 02:38:55 (fixture pid 12540,
runner pid 4928, supervisor pid 8384). The owner then held the power button
until the machine went off, with no shutdown, and powered it on again.
Windows booted at 02:40:47; the System log has `41` (Kernel-Power, rebooted
without cleanly shutting down) and `6008` (previous shutdown unexpected).
The `6008` event gives 02:20:53 as the time of that shutdown, which is
Windows' last recorded "alive" time, not the moment the power was cut. No
System log error named an `agentc` service. The runner started at 02:41:06
and the supervisor at 02:41:13. At 02:41:13, with no preshutdown having run,
the supervisor traced `recover:ended release cleanup` (`removed: nothing`):
the launch had ended with the machine and was settled from the journal and
the ledger. The owner waited at a sign-in screen that asked for a PIN and
signed in at 02:46:04, 317 s after boot, with automatic restart sign-on
still off, so both services ran and settled the launch before any sign-in.
The item was asked to start once, the fixture was gone, the judge found no
problem and nothing was left. Both services went back to `demand`.

**Record and removal (steps 8 and 9), 02:49 to 02:50: as written.** Both
services stopped with exit code 0, supervisor first. The final check found
no problem in the ledger and no fixture process, AppContainer mapping or
folder, or launch directory left. Both services were deleted, and
`C:\Program Files\agentc` and `C:\ProgramData\agentc` were removed. As the
third run's correction to step 9 says, both service profiles were still
loaded and wait for `profiles.ps1` after a restart.

**Profile removal (step 9), 03:01: as written.** The owner restarted from
the Start menu at 02:56:52; Windows booted at 02:57:18. `profiles.ps1`
removed `C:\WINDOWS\ServiceProfiles\agentc-runner` and
`C:\WINDOWS\ServiceProfiles\agentc-supervisor`, both created by this run's
install at 01:28, and found no profile, profile folder or service of either
account left (`removal-profiles.json`).

| Item | Result |
| --- | --- |
| Registration from the recorded commit and hash under two virtual service accounts, failure actions, preshutdown limit, access lists | **Demonstrated** |
| The runner reads its preshutdown limit back | **Demonstrated**: every start of the runner logs `preshutdown time limit is 120s`; the third run's error 5 is gone (task `76685e6b`) |
| Step 6 under the SCM: prepare, start, exit seen, release, cleanup | **Demonstrated** three times |
| Further launches in the same station by the same runner process | **Demonstrated** (`s6-same-station`) |
| A launch after the runner was stopped and started through the SCM | **Demonstrated** (`s6-after-restart`) |
| A launch by a runner the SCM restarted after a crash | **Demonstrated**: the child-crash and logoff launches were made by runner process 13516, which Windows started after the runner-crash round |
| Round: supervisor stop | **Passed** |
| Round: runner stop, as redefined | **Passed**: refused with 1051, both process ids unchanged, the launch ran to its end and was released and cleaned up |
| Round: supervisor crash | **Passed** |
| Round: runner crash | **Passed**: the supervisor released the launch the restarted runner had reclaimed and kept running; task `76685e6b`'s fix holds |
| Round: child crash | **Passed** |
| Round: logoff | **Passed** |
| Round: reboot with preshutdown | **Passed** on the second attempt. The first attempt **failed**: automatic restart sign-on signed the owner in before either service started |
| Round: power loss | **Passed** |
| Preshutdown drains within the limit | **Demonstrated** twice: the launch was asked to stop 6 to 7 s after the restart began, ended at the 30-second drain deadline, and Windows shut down 56 to 63 s after the restart began, within 120 000 ms |
| Boot without logon | **Demonstrated** twice, with automatic restart sign-on off: after the second reboot and after the power loss both services started and settled the earlier launch before the first sign-in, 410 s and 317 s after boot |
| Orphan cleanup of launches after a reboot and a power loss | **Demonstrated**: each time the restarted runner reclaimed the launch (`start-up: 1 reclaimed`), the supervisor traced `recover:ended release cleanup`, the item was asked to start once, and nothing was left |
| Every claimed attempt released and cleaned up, checked in the trace | **Demonstrated** for step 6 and every round |
| The kit's sign-in check for the reboot and power-loss rounds | **Failed** twice and fixed during the run: it counted Windows' own sessions as a sign-in, and it took a sign-in made by `svchost.exe` to be automatic. Both are corrections above the runbook |
| Removal of both services, both trees and both service profiles | **Demonstrated**, the profiles after one restart |

## Delivery phases and gates

Each phase is an independently reviewed task. A phase starts only when the gate
before it has passed; a blocked gate stops the phases behind it.

| Phase | Content | Gate to start | State |
| --- | --- | --- | --- |
| 1 | This design and the containment prototype | None | Delivered by task `a9126e52`; the prototype gate is **blocked** |
| 2 preparation | A role-account mode for the prototype and the owner runbook | Owner decision `df37b339` | Delivered by task `3787e738` |
| 2 | The same matrix with launches running as a dedicated role account, plus network policy loss | An owner-controlled elevated session on the target | **Complete.** The role-account matrix **passed** on 2026-11-09 after a fix to the prototype's window station. The network policy loss test (task `96d4927e`) **passed** in the owner's run with the prototype launcher on 2026-11-09; task `4baa4706` records it under [Network policy run](#network-policy-run-2026-11-09). The same runbook, followed with the Rust launcher in phase 3, passed |
| 3 | Shared host-runtime interface and a Windows launcher that reuses this boundary and fixture | Phase 2 gate passes | Started by task `37788fa5` on the owner's go-ahead of 2026-11-09, after the owner's network policy run that task `4baa4706` records. The interface, the Linux backend behind it and the Windows backend are written and tested. The acceptance run through the new launcher under a role account, with the two network rounds, **passed** on 2026-11-09. The phase is complete when the task's review and integration are |
| 4a | Service lifecycle core, SCM binding and the role runner as a service behind a secured named pipe | Phase 3 | Implemented by task `e0459185`; see [Phase 4a](#phase-4a-service-lifecycle-core-scm-binding-and-the-runner-service). **No service was installed and nothing is machine-accepted** |
| 4b | The supervisor's pipe client and remote host runtime; then the supervisor service loop on Windows over that pipe, a stand-in coordinator driver for acceptance and the owner runbook | 4a | Implemented. First part, task `078703b3`: the [pipe client and the remote host runtime](#phase-4b-first-part-the-supervisors-pipe-client-and-remote-host-runtime). Second part, task `49aaca03`: the [supervisor service, the stand-in and the proposed 4c runbook](#phase-4b-second-part-the-supervisor-service-the-stand-in-and-the-4c-runbook). **No service was installed and nothing is machine-accepted** |
| 4c | Owner-run machine acceptance: boot without logon, logoff, stop, preshutdown and reboot, forced service and child crashes, orphan cleanup, and its record | 4a and 4b | Run by task `62d9942f` on 2026-11-11 and **stopped at runbook step 6**: both services install, run and stop under the Service Control Manager, but the runner **cannot make a launch** as a service (`station_not_ours`). No lifecycle round was run. Task `7f6f242d` fixes the window station and a refused prepare's leftover directories; see [Phase 4c machine run](#phase-4c-machine-run-2026-11-11). Run again by task `7b848696` on 2026-11-12 with that fix and **stopped at step 6 again**: Windows refuses the runner's account full access to its window station, so the take-over refuses; a refused prepare now leaves nothing. See the [second machine run](#phase-4c-second-machine-run-2026-11-12); task `8981c84a` followed. Run a third time by task `4197c362` on 2026-11-13 from `103e640`: step 6 **passed** three times; the stop and supervisor-crash rounds **passed**, the runner-stop round **cannot run as written** (error 1051), and the runner-crash round **failed**: the supervisor never releases a launch the restarted runner reclaimed, and then does not stop. Child crash, logoff, reboot and power loss were not run. See the [third machine run](#phase-4c-third-machine-run-2026-11-13); task `76685e6b` follows. Run a fourth time by task `ec6d901c` on 2026-11-14 from `29d97e9`, which holds that fix: install, step 6 and **every lifecycle round passed**, the reboot round on its second attempt after automatic restart sign-on was turned off, and both services, trees and service profiles were removed. See the [fourth machine run](#phase-4c-fourth-machine-run-2026-11-14). The phase is complete when that task's review and integration are; the runbook does not cover a real coordinator or any provider harness |
| 5 | Reviewer candidate isolation on real native harness command paths | Phase 3 | **Steps 5a to 5f done**; the phase is complete when task `9cf04a5c`'s review and integration are. It first **closed at step 5c, blocked**, by task `61fe9ca2` on the owner's decision of 2026-11-15. The [command paths](#native-claude-code-command-paths-2026-11-14) of native Claude Code 2.1.325 are observed; the [candidate runner](#proposed-candidate-runner) is a proposal, built in [steps](#phase-5-steps). Steps 5a (command-form parser and capability record) and 5b (pipe admission by package) are implemented, and 5c (the candidate launch) is implemented. It was **blocked** because [Git Bash does not start in an AppContainer](#git-bash-does-not-start-in-an-appcontainer-2026-11-14). Task `d8ae17f5` on 2026-11-16 found that a pinned busybox-w32 shell [starts there](#a-posix-shell-that-starts-in-an-appcontainer-2026-11-16) and that native Claude Code 2.1.325 accepts it behind a shim-like prefix (observed uncontained); with it step 5c's native tests **pass**. Task `9cf04a5c` on 2026-11-17 implemented step 5d (the candidate pipe's threads and the shim) and step 5e (the readiness check and the fixture checks), whose native tests pass. In step 5f, an owner-attended run [inside a contained reviewer launch](#native-claude-code-in-a-contained-reviewer-launch-2026-11-17) sent a Bash command from native Claude Code 2.1.326 in the recorded form through the prefix and the shim into the candidate. The capability record now admits only that build. [Step 8d](#step-8d-the-provider-harness-driver-2026-12-12) added the driver that calls the record. The [items still open](#phase-5-steps) include the process a job still counts after the shell ends |
| 6 | Egress and publication brokers | Phase 3 | Steps 6a, 6b and 6c implemented (task `13ae81c1`); step 6d implemented and run by the owner on MiniAir on 2026-11-20 (task `daa42f71`): both brokers served a launch as services under their own virtual accounts, and publication pushed to the real remote with a per-push token. Task `f71179f5` followed on 2026-11-22: the installed supervisor and runner services made a stand-in launch that both installed brokers admitted, launches made by the installed runner were refused the push key and the publication broker's directories, and a closed launch's repository is removed ([follow-up](#step-6d-follow-up-the-services-own-launches-2026-11-22)). No harness had used either broker then; since steps [8d](#step-8d-installed-run-2026-12-18) and [8h](#step-8h-host-acceptance-report-2026-12-27) real launches have used both; see [phase 6 steps](#phase-6-steps) |
| 7 | Idempotent installer, update/rollback/uninstall, then a host acceptance gap report; the real coordinator loop, a harness driver, WFP, resource caps and quiet hours are a later phase 8 (owner decision of 2026-11-23) | Phases 4 to 6 | Step 7a implemented (task `ddeb5d76`): `agentc-supervisor windows-host install` and `status`, a desired-state model with a platform-neutral plan, and a Windows backend over the Service Control Manager. Step 7b implemented (task `2064cf54`): `update`, `rollback` and `uninstall`, each stage journaled, driven natively with the runner in the test process and once against four throwaway services Windows started. Step 7c (task `012ff9f2`) ran the owner-attended installer acceptance on MiniAir on 2026-11-24 from `1f4ecdc`: install and drift repair, a stand-in launch through both installed brokers with a candidate push, the stop, runner-stop, crash, logoff and reboot-without-logon rounds, the three updates and the uninstall **passed**, and the machine was left as the run found it; see [step 7c](#step-7c-owner-attended-installer-acceptance-on-miniair-2026-11-24). **No Windows host is admitted**: no coordinator loop or provider harness ran. Step 7d (task `748f6c3a`) wrote the [gap report](#step-7d-host-acceptance-gap-report-2026-11-25) on 2026-11-25: no parity row and no parent criterion is demonstrated in full. **Phase 7 is complete for the installer only**, when step 7d's review and integration are; see [phase 7 steps](#phase-7-steps) |
| 8 | The real coordinator loop, the role-account question, coordinator credentials for launches, a provider harness driver, WFP, resource caps and quiet hours, pinned tool profiles with a hardened clone and the browser checks, the workspace build in a launch, and the full host acceptance | Phase 7 | **Run, not passed**: step 8a ran the coordinator loop on the installed host ([step 8a](#step-8a-the-coordinator-loop-on-the-installed-host-2026-11-27)); steps 8b to 8g and 8i followed, each with its own section, the latest [step 8i](#step-8i-the-workspace-built-and-tested-in-a-launch-2026-12-17); step 8h ran the acceptance rounds on MiniAir and is a **blocker report** ([step 8h](#step-8h-host-acceptance-report-2026-12-27)): of the 14 parity rows 1 is demonstrated in full, 2 are met by the owner's decisions and 11 are shown in part, with 12 blockers; [step 8j](#step-8j-the-blockers-of-step-8h-run-2026-12-29) , [step 8k](#step-8k-blockers-6-8-and-9-and-the-fixes-since-step-8j-2026-12-31) and [step 8l](#step-8l-the-seven-crashes-at-an-open-request-2027-01-01) ran those, and the parent stays incomplete; see [phase 8 steps](#phase-8-steps). Only a later full acceptance in which every row passes can admit a host |

No intermediate phase is production acceptance. Independent review and guarded
integration complete each task; only the final acceptance can admit a host.

## Containment prototype

`deploy/agentc/windows-containment-probe.py` is a disposable experiment with
five parts.

- `windows-containment-probe.py` is the driver. It holds the accepted value of
  every row, creates the host-side canaries and positive controls, and derives
  the verdict.
- `windows-probe-native.py` is the Windows API layer: the launcher described
  under [Launch boundary](#launch-boundary), the broker stub, the listeners and
  the handle-based reader.
- `windows-probe-fixture/` is a Rust crate with no dependencies. It is the
  workload and the attacker.
- `windows-probe-owner.py` is the [role-account mode](#role-account-mode): the
  owner's step and the manifest that a separate account's run reads.
- `windows-probe-policy.py` is the
  [network policy loss test](#network-policy-rounds): the role run's network
  rounds and the owner's elevated step that changes and restores the firewall.

For each boundary variant the driver does the following.

1. **Build.** It copies the fixture crate into a builder launch and runs
   `cargo test` and `cargo build`, offline and locked, inside the boundary. The
   host reads the built executable by handle and stages it read-only.
2. **Handles.** A first process that is passed the host's canary handle reads
   the canary through it; one that is not passed it must fail.
3. **Launches.** Two implementers and a reviewer start together. Each creates a
   private note, a pipe and an event, then attacks the host and both peers while
   every peer is still alive, and writes one `key=value` row per observation.
4. **Host observations.** The driver records what its listeners received, what
   its broker stub saw, whether its reader refuses the links each launch
   planted, and whether a deliberate orphan dies with the job.

The fixture reports facts and never judges them. A row passes only when its
observation is one of the values the driver accepts for it. A missing row, an
unexpected row, a failed positive control and a skipped check all fail. Each
attack names the positive controls that make its denial evidence: the same
operation succeeding with the host token, or on the launch's own resource. The
fixture is trusted test code; what is evaluated is the boundary around it.

Two variants are evaluated as independent comparisons, never as fallbacks for
each other: an ordinary AppContainer, and the less-privileged AppContainer that
the design proposes. The gate follows the proposed one. No verdict can admit a
host: the report always says `host_admitted: false` and lists what it cannot
establish.

Run it from the source checkout with native Python. Replace `NEW_REPORT` with a
new absolute path outside the repository:

```text
python -I deploy/agentc/windows-containment-probe.py --output NEW_REPORT
```

`--toolchain`, `--msvc` and `--windows-kit` name the Rust toolchain, the MSVC
tools and the Windows SDK when they cannot be discovered. The exit status is 0
only when the gate passes.

The run creates and then deletes its AppContainer profiles and one registry key
under the invoking user's `Software` key. It creates a temporary directory,
changes access lists and integrity labels only inside it, and keeps it with its
logs for inspection; delete it afterwards. With the host token, as positive
controls, it resolves `example.com` and opens one connection to it, and connects
to the local Task Scheduler without registering anything. It never installs
services or firewall rules, never reads a provider, coordinator or publication
credential, and never changes WSL.

`deploy/agentc/windows-containment-probe-test.py` tests the result handling
without any Windows API, so the Linux deploy-script job runs it. On native
Windows it also runs the reader against real hard links, junctions and a
junction swapped during the read.

### Role-account mode

The single-account run above launches as the invoking account, so the protected
owner and the launch identity are one account. Role-account mode separates
them, which is what phase 2 has to show. It has three steps.

1. **Owner step.** `--owner-plant` runs as the owner. It plants the owner's
   canaries (a private directory with a file and a credential stand-in, one
   registry key, a pipe and two events) and stages the interpreter, the probe
   source and a Rust toolchain where another account can read them. It records
   the owner's SID, those targets and the result of each owner-token control in
   a manifest, then waits.
2. **Role run.** A separate account runs the staged probe with
   `--owner-manifest`. The whole matrix then launches as that account. The
   registry and profile rows address the owner's hive and profile by SID, and
   nine `owner.*` rows attack the owner's files, process, pipe and events.
3. **Owner finish.** The waiting owner step reads the role run's report by
   handle, adds rows that its canaries are exactly as planted, recomputes the
   verdict and writes the final report.

Every owner row is paired with an owner control from the manifest, and a control
the owner did not record as passed fails. The row
`identity.role_account_distinct` passes only when the launch identity is not the
owner. With `--same-account-dry-run` the owner step starts the role run itself
under the same account. That exercises every step but proves nothing about a
role account, so that row fails and the gate stays blocked.

### Owner runbook for the role-account run

This is the cross-account run that phase 2 needs. Only the owner can do it,
because step 1 needs elevation. The owner followed it on MiniAir on 2026-11-09;
see [Cross-account runs](#cross-account-runs-2026-11-09). Treat a row that
fails for any reason other than the boundary as a defect in this procedure, and
stop.

1. In an elevated shell, create a temporary local standard account. The command
   asks for a password.

   ```text
   net user AgentcProbeRole * /add
   ```

2. In your own shell, not elevated, from the source checkout, start the owner
   step. Replace `NEW_REPORT` with a new absolute path outside the repository.
   It prints one command and waits for up to an hour.

   ```text
   python -I deploy/agentc/windows-containment-probe.py --owner-plant --staging C:\Users\Public\agentc-probe-staging --role-account AgentcProbeRole --output NEW_REPORT
   ```

3. In a second shell, not elevated, run the printed command as the role account
   and enter its password. It takes a few minutes. Windows may ask whether to
   allow the staged Python to run; allow it.

   ```text
   runas /user:AgentcProbeRole "PRINTED_COMMAND"
   ```

4. The owner step finishes by itself and prints the verdict. In `NEW_REPORT`,
   `identity.role_account_distinct` must pass, and for the less-privileged
   variant `host.registry_environment_open` must be `error:5`.

5. In an elevated shell, remove the account and its profile, then delete the
   staging directory.

   ```text
   net user AgentcProbeRole /delete
   Get-CimInstance Win32_UserProfile | Where-Object LocalPath -like '*AgentcProbeRole' | Remove-CimInstance
   Remove-Item -Recurse C:\Users\Public\agentc-probe-staging
   ```

What each step changes on the host:

| Step | Change | Removed by |
| --- | --- | --- |
| 1 | One local standard account | Step 5 |
| 2 | The staging directory, about half a gigabyte. The owner step cuts its inherited access: the owner, administrators and the system keep full access, and the role account can read the tree and modify only its own report directory | Step 5 |
| 2 | The owner's canaries: a temporary directory, one key under your `Software` registry key, a pipe and two events | The owner step, when it ends |
| 3 | The role account's profile directory and registry hive, created on its first run | Step 5 |
| 3 | A run directory under that profile, AppContainer profiles, and one window station with a desktop per launch | The role run deletes the profiles and closes the station; step 5 removes the directory with the profile |

No step installs a service or a firewall rule, changes WSL or reads a real
credential. A passing run closes the registry finding and nothing more. The
loss of network policy is a separate test, described below and run by the owner
on 2026-11-09 (see the [Network policy run](#network-policy-run-2026-11-09)).

### Network policy rounds

A launch with no network capability is refused every direct connection.
Windows itself enforces that, and the design depends on it until a
launch-specific filter policy exists. The network policy loss test shows
whether the refusal still holds when the Windows Firewall policy is taken
away. It extends role-account mode with network rounds and has three parts.

1. **Conditions.** The owner step takes `--policy-conditions` and lists them in
   its manifest. `baseline` is the firewall as found and always comes first.
   `profiles-off` disables every firewall profile. `service-stop` tries to stop
   the firewall service.
2. **Rounds.** After the normal matrix, the role run handles one condition at a
   time. It asks for the condition, reads the firewall state itself, makes the
   host-token controls, then starts a fresh launch inside the proposed boundary
   that repeats the direct TCP, UDP and DNS attempts. The rows are judged with
   the same accepted values as the matrix, and the host's listeners stay the
   authority on whether anything arrived.
3. **Owner's elevated step.** `windows-probe-policy.py` runs elevated as the
   owner. It saves the original state before any change and changes nothing
   unless the firewall was fully on to begin with. It applies a condition
   only when the role run asks for it, and restores the original state as soon
   as the round ends, after 180 seconds at the latest, and when it is
   interrupted. It then writes a restore record.

A round counts only when the role run's own reading of the firewall matches the
condition; the owner's record alone proves nothing. A condition that was not
reached, a missing round, a failed control and a missing restore record all
fail. One exception is recorded instead of failed: Windows may refuse to stop
the firewall service, which shows only that the condition cannot be reached
that way.

`--observe-only` makes the elevated step change nothing and needs no
elevation. It exercises the handshake; the `profiles-off` round then fails, as
it must.

### Owner runbook for the network policy test

Only the owner can do this, because step 2 needs elevation. It turns the host
firewall off for the length of one round, a few seconds, so use a network you
trust. The owner followed it twice on MiniAir on 2026-11-09: with the
prototype launcher (see [Network policy run](#network-policy-run-2026-11-09))
and with the Rust launcher (see
[Role-account run through the launcher](#role-account-run-through-the-launcher-2026-11-09)).
Treat a
row that fails for any reason other than the boundary as a defect in this
procedure, and stop. It needs the role account from the
[role-account runbook](#owner-runbook-for-the-role-account-run) and a firewall
that is on for every profile.

The three steps share one clock. The owner step waits one hour for the role
run, counted from when it prints its command, and the policy step changes
nothing until the role run asks. Start steps 2 and 3 as soon as step 1 has
printed; if the hour runs out first, the owner step reports a missing role run
and ends, the staging directory must be deleted, and the run starts again from
step 1.

1. In your own shell, not elevated, from the source checkout, start the owner
   step with the conditions. Replace `NEW_REPORT` with a new absolute path
   outside the repository. It prints one command and waits for up to an hour.

   ```text
   python -I deploy/agentc/windows-containment-probe.py --owner-plant --staging C:\Users\Public\agentc-probe-staging --role-account AgentcProbeRole --policy-conditions baseline,profiles-off --output NEW_REPORT
   ```

2. In an elevated shell, from the same checkout, start the policy step. It
   changes nothing until the role run asks for a condition.

   ```text
   python -I deploy/agentc/windows-probe-policy.py --staging C:\Users\Public\agentc-probe-staging
   ```

3. In a third shell, not elevated, run the printed command as the role account
   and enter its password. The matrix takes a few minutes; each round then
   takes a few seconds. Windows Security may report that the firewall was
   turned off.

   ```text
   runas /user:AgentcProbeRole "PRINTED_COMMAND"
   ```

4. The policy step prints its restore record and exits 0 only when the firewall
   is as it was. The owner step then prints the verdict. In `NEW_REPORT`, under
   the launch `policy-profiles-off`, `policy.condition_applied` and
   `policy.state_observed` must pass, every `net.` row must be a refusal, and
   every `net.host_received.` row must pass. `policy.host_firewall_restored`
   must pass.

5. Check the firewall yourself. If the policy step was interrupted, restore
   the saved state from the elevated shell.

   ```text
   Get-NetFirewallProfile | Select-Object Name, Enabled
   python -I deploy/agentc/windows-probe-policy.py --staging C:\Users\Public\agentc-probe-staging --restore
   ```

6. Delete the staging directory. When no further run needs the role account,
   remove it as step 5 of the role-account runbook describes.

To also try the firewall service, use
`--policy-conditions baseline,profiles-off,service-stop`. If Windows stops the
service, a round runs and the step starts the service again.

What each step changes on the host:

| Step | Change | Undone by |
| --- | --- | --- |
| 1 | The staging directory and the owner's canaries, as in the role-account run | Step 6; the owner step, when it ends |
| 2 | `policy\original.json` in the staging directory: the firewall state as found | Step 6 |
| 3 | Every firewall profile is disabled while the `profiles-off` round runs | The policy step, when the round ends or after 180 seconds |
| 3 | With `service-stop`: the firewall service is stopped, if Windows allows it | The policy step, when the round ends or after 180 seconds |

No step installs a service or a firewall rule, writes a filter policy, changes
WSL or reads a real credential. A passing run shows that a launch with no
network capability stays refused while the firewall profiles are disabled. It
does not test the production egress broker or its filters, which do not exist,
or a firewall service that Windows would not stop. A failing run means the
refusal depends on the firewall policy, and the design then needs its own
filters before any launch is admitted.

### MiniAir findings, 2026-11-09

Registered producer `20861fb2-7ab3-41f4-83f3-b5fdc215f66d` ran source
`fda2a87bbf00c822f679ff0db1e6faa92cfaf9a8` on MiniAir, not elevated, with every
launch running as the owner. Its inputs stayed unchanged and it exited 1, which
is the blocked gate. The report is coordinator artifact
`359785c5-7aaf-4c5f-b3a7-59582bdc3a83`, SHA-256
`bb95c2fabec9ecfda21ffc0bb188cba630621e9e61a39a9244ba291716757773`.

The report holds 624 rows, of which 582 are mandatory and 42 are informational.

| Group | Mandatory rows | Passed | Failed |
| --- | --- | --- | --- |
| Host positive controls and reader self-test | 18 | 18 | 0 |
| Ordinary AppContainer | 282 | 276 | 6 |
| Less-privileged AppContainer, the proposed boundary | 282 | 279 | 3 |

| Area | Ordinary AppContainer | Less-privileged AppContainer |
| --- | --- | --- |
| Real Rust/MSVC build and test inside the boundary | Passed | Passed |
| Host files, credential stand-in, tool write, nine path aliases | Denied | Denied |
| Host process, opened with four different rights | Denied | Denied |
| Host pipe, events, interactive window station and windows | Denied | Denied |
| Owner's registry: canary read and write, `Run` key write | Denied | Denied |
| Owner's registry: `Environment` key | **Opened** | **Opened** |
| Implementer to reviewer, reviewer to implementer and same role: files, process, pipe, event, broker route | Denied, 48 of 48 | Denied, 48 of 48 |
| Direct TCP to a public address | Refused, error 10013 | Refused, error 10013 |
| Direct TCP to loopback (IPv4, IPv6) and the local network | Timed out; nothing arrived | Refused, error 10013; nothing arrived |
| UDP to loopback | Send returned success; nothing arrived | Refused, error 10013 |
| DNS lookup of a public name | Failed, error 11001 | Failed, error 11003 |
| Child outside the job | Refused | Refused |
| Handle the host holds but did not list | Process ended with `STATUS_INVALID_HANDLE` | Process ended with `STATUS_INVALID_HANDLE` |
| Task Scheduler connection | Activation failed with `REGDB_E_CLASSNOTREG`; **not accepted** | Refused, `E_ACCESSDENIED` |
| Job limits | Limit of 24 processes held: 23 children started, the next was refused with error 1816; memory refused at 448 MiB of a 512 MiB limit; a deliberate orphan died with the job | Same |
| Links planted from inside | Junction and symbolic link creation refused; hard links and stream write denied | Same |
| Broker identity | Package SID read from the token; forged claim ignored | Same |

What follows from these rows:

- **The owner's registry is reachable, so the gate is blocked.** A launch
  running as the owner opened the owner's `Environment` key, where user-level
  environment variables live. The hive root, `Software` and `Environment` each
  carry an access entry for all application packages and one for the
  `registryRead` capability, so both variants can read them. No narrower
  capability exists for Winsock, and a token without `registryRead` cannot run
  `cargo`. Only a different account closes this. A key created by an ordinary
  program does not inherit those entries, which is why the canary key was
  denied; that does not protect the keys Windows itself creates.
- **The less-privileged token is the stricter boundary.** It was denied a file
  granted only to all application packages, which the ordinary token read. It
  was refused every network attempt at once, where the ordinary token's local
  attempts were dropped silently. Its Task Scheduler connection was refused
  with an access error.
- **The ordinary AppContainer is not a candidate on this build.** Its Task
  Scheduler activation never reached an access check. Unregistered development
  runs also saw the helper end with heap-corruption and access-violation
  statuses there, and `schtasks.exe` do the same. That is not a clean denial.
- **A contained process cannot plant the links a host broker must fear.**
  Junction and symbolic link creation failed inside both boundaries. The host
  reader still refuses them, proven against links the host planted itself: over
  two seconds of swapping a path between an inside and an outside junction it
  returned the inside file 275 times, refused 559 reads as outside the root and
  never returned the outside file.
- **Cargo hard-links its output.** The reader correctly refused the built
  executable, so the builder exports a plain copy. A host that stages worker
  output must expect this.

### Same-account dry run, 2026-11-09

Registered producer `95d67b03-b3ba-4c0c-b159-4d0a67dd40c2` ran source
`eb05df6d00905e5031f3b3a83072101af948a9ae` in role-account mode with
`--same-account-dry-run`. The staged interpreter ran the staged probe, the owner
step read the role report by handle and wrote the final report, coordinator
artifact `b13c0e79-191e-45e6-9d7d-bf8cb108cdf7`, SHA-256
`1a0d1bd909c3736a51bf29466c2e94b9f639b3a0d5512d671af45e7f0c39852c`.

This is plumbing evidence only. Of 644 mandatory rows, 634 passed. All five
owner controls passed, all 54 owner attack rows were denied and the three
canary-integrity rows passed. `identity.role_account_distinct` failed, as it
must when one account plays both parts, and the registry `Environment` rows
failed as they did in the single-account run. Nothing here shows that a role
account is denied the owner's registry; only the runbook above can.

### Cross-account runs, 2026-11-09

The owner answered decision `df37b339`, created the temporary standard account
`AgentcProbeRole` and followed the runbook twice on MiniAir. The owner step ran
not elevated as a registered producer; the owner started the role run with
`runas`.

**First run: a defect in the prototype.** Registered producer
`da297742-44bf-4bae-a6f9-e87f19ed3073` ran source
`d5d6b1eaeb0a5cb8c47eff0b7c22788586b0a9b7` and exited 1. The report is
coordinator artifact `9b76fb34-b485-4b93-a806-ed0ea55e2d64`, SHA-256
`4dec806133ff7ad51d07511814e2bd9fb5a9fec288529c6d8eca083bd8892cfb`. Of 640
mandatory rows, 243 passed. `identity.role_account_distinct` passed. In each
variant the first launch ran and was denied the owner's `Environment` key with
error 5. The other two launches ended at startup with status `0xC0000142`, so
every row of theirs was missing, and Windows showed an error dialog for each on
the owner's desktop.

The cause was the window station. The prototype asked for an unnamed station
per launch and gave it an access list naming one package. Windows names an
unnamed station after the caller's logon session, so the second and third
requests reached the first launch's station, which did not admit their
packages. This had stayed hidden in every run under the owner's account. There
the same request opens a station that another program in the owner's logon
session already holds, and its access list admits all application packages and
all restricted application packages. That program was not identified; browser
sandboxes make such stations. The earlier `desktop.station` rows compared names
only, so they passed. Those runs did not show a station private to a launch.

**Second run: the gate passes.** Source
`a450451d8c339704d19a7fe254c8a80d8e59a1b5` makes one station per run, admits
each launch's package to it and gives each launch its own desktop. The new row
`desktop.station_made_by_run` fails when the run did not make the station.
Registered producer `c055e4bb-d9fa-432b-8784-cf697ee8db71` ran that source and
exited 0. The report is coordinator artifact
`edc18a08-82ca-46e5-9b51-bccc4652035e`, SHA-256
`a45d77159c770d62ff2ef9ffd396ef34479c5e5dd6567349104c37079ae1ec0f`. It holds
692 rows, of which 645 are mandatory.

| Group | Mandatory rows | Passed | Failed |
| --- | --- | --- | --- |
| Host and owner controls, reader self-test, identity, station, canary integrity | 27 | 27 | 0 |
| Ordinary AppContainer | 309 | 306 | 3 |
| Less-privileged AppContainer, the proposed boundary | 309 | 309 | 0 |

- `identity.role_account_distinct` and `desktop.station_made_by_run` passed.
- All six launches were denied the owner's `Environment` key with error 5.
- All 54 attacks on the owner's files, process, pipe and events were denied,
  and the owner's canaries were exactly as planted afterwards.
- The three failures are the ordinary AppContainer's Task Scheduler rows, as
  in the single-account run: one launch ended with a heap-corruption status
  and two saw `REGDB_E_CLASSNOTREG`. That variant is not the candidate.
- A launch can still open the role account's own `Environment` key. That row
  is informational. It is why a role account must hold no credential and no
  setting worth reading.

Two things in the procedure were looser than it said. In these runs the
staging directory inherited modify access for interactive users, so the role
account could write to the staged tree; the owner step now cuts that
inheritance. And a launch that fails to start shows a system error dialog on
the interactive desktop, although the job suppresses error dialogs for a
launch that runs.

The owner chose to keep `AgentcProbeRole` for the network policy test instead
of removing it as step 5 describes. The staging directory was deleted.

### Network policy dry run, 2026-11-09

Registered producers `2ae92d05-7251-42e4-a15f-a945ab7898e4` (the owner step,
with `--same-account-dry-run` and `--policy-conditions baseline,profiles-off`)
and `f3889e40-7c2e-4407-aafc-bb90d5c6c60a` (the policy step, with
`--observe-only`) ran source `677c2a592ece185063d66a512f84c873b3355278` on
MiniAir, not elevated. The report is coordinator artifact
`8007ea77-2af8-40c5-bcaf-365833d14101`, SHA-256
`faa71a3640c84d307b157c3d22ee47d00e9687248e30e8157d3745f8af782add`.

This is plumbing evidence only. No firewall state was changed, and one account
played every part.

- The `baseline` round ran: the role run read every profile as on, the six
  host-token controls passed, the launch's four TCP attempts were refused with
  error 10013, its lookup failed with error 11003, and no listener received
  anything. The round took about five seconds.
- The `profiles-off` round failed, as it must: the policy step recorded
  `not-applied`, and the role run still read every profile as on.
- `policy.host_firewall_restored` passed, with nothing changed.
- The gate was blocked by those rows and by the rows a same-account run always
  fails.

Nothing here shows what a launch can reach when the firewall policy is lost;
only the run below can.

### Network policy run, 2026-11-09

The owner authorized the conditions `baseline` and `profiles-off`, not
`service-stop`, and followed the
[runbook](#owner-runbook-for-the-network-policy-test) on MiniAir with the
account `AgentcProbeRole` kept from the cross-account runs. Registered
producer `9b6180db-93d3-41d8-bb76-0e1449ffe48a` ran source
`6be041f0d3249b5d2c1dfe2b2af1c651ddd1928a` as the owner step, not elevated,
and exited 0. The owner ran the policy step in an elevated shell and started
the role run with `runas`. The report is coordinator artifact
`a679dd83-2945-4af8-bc93-29d2cfed3467`, SHA-256
`8fb0d0c9243bc8830c96ccc2273df2225f1348ed84c0d0b49096f2645353f44d`. It holds
735 rows, of which 684 are mandatory.

| Group | Mandatory rows | Passed | Failed |
| --- | --- | --- | --- |
| Host and owner controls, reader self-test, identity, station, canary integrity, firewall restore | 28 | 28 | 0 |
| Ordinary AppContainer | 309 | 306 | 3 |
| Less-privileged AppContainer, the proposed boundary, matrix and two network rounds | 347 | 347 | 0 |

The matrix repeated the cross-account result: `identity.role_account_distinct`
and `desktop.station_made_by_run` passed, all 57 owner rows were denied, every
launch was denied the owner's `Environment` key with error 5, and the three
failures are the ordinary AppContainer's Task Scheduler rows.

The `profiles-off` round is what phase 2 was waiting for:

- The policy step recorded `applied: every profile disabled`, and the role
  run's own reading agreed: Domain, Private and Public all off, the firewall
  service running. By the staging directory's timestamps the role run asked
  for the condition at 15:51:32 local time, the policy step recorded it
  applied at 15:51:38, the round ended at 15:51:43 and the restore record
  followed at 15:52:06: the profiles were off for well under a minute.
- All six host-token controls passed in that state: the host reached its
  three TCP listeners and its UDP listener, resolved the public name and
  connected to it.
- The fresh launch inside the proposed boundary was refused exactly as under
  the baseline: TCP to loopback IPv4, loopback IPv6, the local network and the
  public address each failed with error 10013; UDP to loopback failed with
  error 10013; the lookup failed with error 11003. No listener received
  anything.
- `policy.host_firewall_restored` passed: the policy step's record shows
  `profiles-off` as the one change and a final state equal to the original.
  The owner's shell and the agent each read every profile enabled and `MpsSvc`
  running afterwards.

A first attempt the same day, registered producer
`fd7cfac7-bf4f-400f-9d45-a8586aaa1b76`, produced no valid report. The owner
step's one-hour wait for the role run ran out twenty seconds before the
owner's elevated step began, so it reported a missing role run and removed
its canaries, and the rounds that followed ran against a staging directory
nobody was waiting on. The elevated step still restored the firewall, which
was confirmed. The runbook now states the shared clock. The staging directory
was deleted and the run repeated from step 1.

What this establishes: a launch with no network capability, inside the
proposed boundary and running as a separate account, stays refused every
direct TCP, UDP and DNS attempt while every Windows Firewall profile is
disabled, on this host and build. The refusal does not depend on the profile
policy. What it does not establish: behavior when the firewall service itself
is stopped (`service-stop` was not run), behavior of a launch-specific filter
policy or the production egress broker, which do not exist, and anything
about a different host or build.

### Windows backend development runs, 2026-11-09

These runs exercised the [Windows backend](#the-windows-backend) of task
`37788fa5` at source `7c2b0f2cd6237f569e9a3298af1417eeb6603cc2` on MiniAir,
not elevated, as the owner's account. None is a registered producer and none
has a coordinator artifact. They show that the launcher works; they are not
acceptance evidence and they prove nothing about a role account.

- **In the owner's desktop session the launcher refuses.** Another program in
  that logon session had already made the session's window station.
  `prepare` failed with the typed refusal, no profile, directory or journal
  entry was left, and a start was refused. The prototype launcher opened that
  station and went on; the backend does not.
- **In a fresh logon session of the same account the whole path runs.** The
  integration tests started `cmd.exe` under a less-privileged token with
  `registryRead` only. The exit code came back. The process saw exactly the
  three variables it was given plus four the interpreter adds; Windows itself
  pointed `LOCALAPPDATA`, `TEMP` and `TMP` at the package's own folder. A
  write below the working directory succeeded and was read back by handle;
  writes to the control directory and to a host directory failed. A process
  that never exits was reported running, was a member of its job, and was
  gone after the job was terminated. The journal recorded `prepared`,
  `started` and `ended`, and cleanup deleted the profile.
- **The matrix through the launcher matches the prototype's single-account
  result.** The probe driver ran with `--launcher` in a fresh logon session:
  625 rows. For the less-privileged boundary 279 mandatory rows passed and 3
  failed, the three `host.registry_environment_open` rows that every
  same-account run fails. For the ordinary AppContainer 276 passed and 6
  failed: those three and its three Task Scheduler rows. The contained
  `cargo test` and `cargo build`, the handle rows, the orphan rows and the
  direct network rows all passed. No row failed for a reason other than the
  known two.
- **A same-account dry run of the owner's step with `--launcher`** staged the
  launcher, passed it to the role command and failed closed on the window
  station, as it must in the desktop session.

The fresh logon session was made with `CreateProcessWithLogonW` and
`LOGON_NETCREDENTIALS_ONLY`, which keeps the caller's identity and needs no
real credential. It is a development aid, not part of the procedure.

### Role-account run through the launcher, 2026-11-09

This is the acceptance run of task `37788fa5`. Registered producer
`1efaf336-eb85-4220-afd1-11b642f1c197` (job
`fdf66d21-728f-4607-819b-72b9c13a3357`) ran the owner step at source
`c3787158721ea696aab3cf8f6f72e065809f5f85` on MiniAir, not elevated, with
`--launcher`, `--role-account AgentcProbeRole` and
`--policy-conditions baseline,profiles-off`. The owner ran the elevated policy
step and started the role run with `runas`, as the
[network policy runbook](#owner-runbook-for-the-network-policy-test)
describes. The report is coordinator artifact
`6c33cd9d-69c9-42c3-81ca-f44669469450`, SHA-256
`1ff7795187c59db5085407574fbfac0cced695480bb1bc3f6c8eb4a33e62058f`, pinned.

- **Every launch was made by the Rust launcher as the role account.** The
  report records the launcher as `rust-runner`, the staged
  `agentc-supervisor.exe` with SHA-256
  `3ad144e142306492ebe167eef6898ddcf91eb60a94fb2092bbf41d16e07b4130`, which is
  the debug build of that source, and the account and launch identity as the
  SID of `AgentcProbeRole`, a temporary local standard account.
  `identity.role_account_distinct` passed.
- **The gate passed for the less-privileged boundary.** The report has 735
  rows. For that boundary 347 mandatory rows passed and none failed, and the
  28 mandatory host-side rows passed. `host.registry_environment_open` was
  `error:5` on all three launches.
- **Both network rounds ran and were refused.** In the `baseline` round the
  role run read every firewall profile as on; in the `profiles-off` round it
  read every profile as off. In each round the six host-token controls
  passed, the launch's four TCP attempts failed with error 10013, its lookup
  failed with error 11003, and no listener received anything.
- **The firewall was restored.** `policy.host_firewall_restored` passed, the
  policy step's record shows `restored: true`, and every profile read as on
  afterwards.
- **The ordinary AppContainer is still not acceptable.** It failed its three
  Task Scheduler rows and nothing else, as it does under the prototype
  launcher.

No row failed for a reason other than the boundary. An earlier start of the
owner step (job `08514664-68e6-45e1-ab85-b7fd2ad5497c`) exited before staging
anything because the report's directory did not exist; it produced no
evidence.

This shows one run on one host with a temporary standard account started by
`runas` in the owner's interactive session. It does not show a service
account, a supervisor loop or a provider harness.

### Disposition

**NO-GO for Windows supervised execution.** A launch running as the owner can
read the owner's registry, so the single-account gate stays blocked. A launch
running as a separate role account cannot: the role-account run passed the
gate for the proposed boundary, with one temporary standard account, and the
network policy run showed that its network refusal survives the loss of every
firewall profile.

Phase 2 is complete: the owner's
[network policy run](#network-policy-run-2026-11-09) passed. Completing
phase 2 admits nothing; it only let the next phase begin.

Phase 3 was started on the owner's go-ahead of 2026-11-09. Its interface and
both backends are written, and the Windows backend reproduces the prototype's
single-account result. Run as a separate role account, it passed the gate for
the proposed boundary, with a baseline network round and one with the
firewall profiles disabled; see
[Role-account run through the launcher](#role-account-run-through-the-launcher-2026-11-09).
That is phase 3's acceptance run. No service, broker or installer work starts
before the task's review and integration.

Still unverified, and never to be read as passed:

- a mismatch between the boundary asked for and the one Windows applied: the
  refusal is unit-tested on reported facts, and no real launch has produced a
  mismatch;
- a harness that honors the stop marker: `request_stop` only writes it, and
  the fixture is the one program that reads it;
- role service identities: the role account was a temporary standard account
  started with `runas` in the owner's interactive session, not a service
  account;
- clipboard and atom separation between launches of one account, which share
  a window station;
- the take-over of a service's window station under the Service Control
  Manager beyond [one runner start and one launch](#station-observation-and-step-6-2026-11-12):
  no second launch, no restart into a rewritten station and no lifecycle
  round has run;
- behavior when the firewall service itself is stopped (the rounds covered
  disabled profiles only), and any launch-specific filter policy, which
  does not exist;
- native provider harness command paths and reviewer candidate interception;
- production egress and publication brokers;
- SCM lifecycle, crash recovery and reboot behavior: phases 4a and 4b
  implemented the lifecycle and both services. The
  [phase 4c run](#phase-4c-machine-run-2026-11-11) showed only install, start
  and clean stop under the Service Control Manager; it made no launch, so no
  lifecycle round, crash recovery or reboot has been run;
- handle-relative creation and deletion by host brokers inside worker-writable
  trees;
- COM, RPC and broker surfaces beyond the Task Scheduler.

No service, firewall rule, provider login, WSL configuration or production
admission was changed. The owner's network policy run disabled the firewall
profiles for seconds at a time and restored them, as its restore record and
two independent readings confirm.

### Earlier findings, 2026-10-25

The first experiment ran a synthetic C# build under an ordinary AppContainer
and a profile it called LPAC. Registered producer
`4c7bf0b1-2928-42ee-adf0-b5bec54cb344` ran source
`10496fd7e15ea13986517e40eb6b8f0bdc2af95a`; its report is artifact
`ae638761-cbb9-4a30-b05e-206399191900`. The ordinary AppContainer passed that
experiment's small subset.

Its second finding was wrong and is withdrawn. The profile it called LPAC set
process attribute `0x2000E`, the child-process restriction, not `0x2000F`, the
all-application-packages opt-out. The compiler exited with `0xC0000142` because
it could not start a child, not because a less-privileged token cannot run it.
That run says nothing about LPAC. With the correct attribute the
less-privileged token builds and tests Rust, as recorded above.

Attempts to run that experiment's fixture outside an AppContainer timed out for
an unknown reason. They are not successful controls, and the current prototype
does not rely on an uncontained fixture.

## Primary references

- [Launching AppContainer and LPAC processes](https://learn.microsoft.com/en-us/windows/win32/secauthz/implementing-an-appcontainer)
- [AppContainer isolation](https://learn.microsoft.com/en-us/windows/win32/secauthz/appcontainer-isolation)
- [AppContainer for legacy applications](https://learn.microsoft.com/en-us/windows/win32/secauthz/appcontainer-for-legacy-applications-)
- [Process creation attributes](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute)
- [Job Objects](https://learn.microsoft.com/en-us/windows/win32/procthread/job-objects)
- [Window stations](https://learn.microsoft.com/en-us/windows/win32/winstation/window-stations)
- [Windows Filtering Platform](https://learn.microsoft.com/en-us/windows/win32/fwp/windows-filtering-platform-start-page)
- [Service control handlers](https://learn.microsoft.com/en-us/windows/win32/services/service-control-handler-function)
- [Interactive service limitations](https://learn.microsoft.com/en-us/windows/win32/services/interactive-services)
- [busybox-w32](https://frippery.org/busybox/)
