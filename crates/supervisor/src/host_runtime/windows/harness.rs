//! The planner of a provider harness launch (step 8d).
//!
//! A launch of the loop runs Claude Code, not a fixture. This planner names
//! everything about it that the host decides: the boundary, the command
//! line, the exact environment and the files in the launch's control
//! directory. It is paired with the runner of its role, as every planner
//! is ([`super::Planner::role`]).
//!
//! **The command.** The harness does not start by itself. The launch runs
//! the provider bridge ([`super::provider_bridge`]) from the tool
//! directory, and the bridge runs the harness in the launch's clone with
//! the prompt file as its standard input. The launch has `registryRead`
//! and no network capability: the harness reaches its provider only
//! through the bridge's socket file and the launch's egress pipe.
//!
//! **The tool directory.** One directory holds the programs a launch
//! runs: the harness as [`HARNESS`], the pinned shell as [`SHELL`] and as
//! [`BASH`], and this program as [`PROGRAM`]. Launches may read it and
//! nothing in it is secret. Before a launch is prepared the planner hashes
//! what is there ([`admitted`]): a harness build that is not in the
//! capability record, a shell that is not the recorded one, or a copy of
//! this program that is not this program refuses the launch. The build is
//! named from its hash alone and is never run to ask. On an installed host
//! the whole directory, Git included, is first held to its pins
//! ([`super::pinned`], step 8g): every file's bytes, and that only an
//! administrator can change it.
//!
//! **The permission mode.** A reviewer runs as on Linux: `dontAsk` with
//! the role's allow list. An implementer runs with `bypassPermissions`,
//! because the recorded build, inside a launch, refuses under `dontAsk`
//! every Bash command that writes a file, whatever the allow list says
//! (seen 2026-12-11; outside a launch the same settings allow it). The
//! tools it is offered are still only the role's, and the role's deny
//! rules were seen to hold in that mode. The launch's boundary, not the
//! harness's own rules, is what keeps an implementer in its directories.
//!
//! **What is not here.** The provider credential is added at the start,
//! not planned ([`super::Planner::plan`] is repeatable and its result is
//! kept). The prompt is staged when the attempt is known.
use super::candidate::CandidateSpec;
use super::job::Limits;
use super::launch_clone::At;
use super::launch_shell;
use super::launcher::{LaunchSpec, Staged};
use super::pinned::Pinned;
use super::process::Command;
use crate::candidate::capability::{self, Facts, Host, Recorded, Runner};
use crate::profile::{Harness, Role, review_schema};
use crate::provider_bridge::check_socket_path;
use crate::role_settings;
use crate::run_loop::Launch;
use crate::service::coordinator::mirror::Mirror;
use crate::service::interrupt::Interrupt;
use crate::windows_installer::toolchain::Toolchain;
use anyhow::{Context, Result, anyhow, bail, ensure};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use uuid::Uuid;

/// The harness in the tool directory.
pub const HARNESS: &str = "claude.exe";
/// The pinned POSIX shell in the tool directory, as commands run it.
pub const SHELL: &str = "sh.exe";
/// The same shell under the name the harness is given as its shell.
pub const BASH: &str = "bash.exe";
/// This program in the tool directory: the bridge, the shell prefix and a
/// reviewer's shim.
pub const PROGRAM: &str = "agentc-supervisor.exe";
/// The bridge's socket file in the launch's working directory. Short,
/// since a socket path has a small limit.
const SOCKET: &str = "p.sock";
/// The one capability of a launch ([`super::supervisor_service`]).
const CHILD_START_CAPABILITY: &str = "registryRead";
/// Every launch's profile prefix, which the installer's sweep knows.
const PROFILE_PREFIX: &str = "agentc.standin.";

/// Plans every harness launch of one role.
///
/// It has no `Debug`: it holds the host's coordinator credentials, whose
/// text is never printed.
pub struct Harnessed {
    role: Role,
    tools: PathBuf,
    launch_root: PathBuf,
    limits: Limits,
    held_credentials: Vec<String>,
    /// The program the tool directory's copy must be: this one, unless a
    /// test says otherwise.
    program: Option<PathBuf>,
    /// The branch an implementer's clone is made at; `None` has the
    /// runner make no clone.
    branch: Option<String>,
    /// The directory holding Git, on every launch's `PATH`; `None` when
    /// the launches are given no Git.
    git: Option<PathBuf>,
    /// The candidate each reviewer launch judges.
    reviewed: Reviewed,
    /// The tool directory's pins; `None` checks only the programs
    /// [`admitted`] names, which only a test does.
    pinned: Option<Pinned>,
    /// The mirror a clone's commit is taken into. A planner that makes
    /// clones needs it.
    mirror: Option<Mirror>,
    /// Gives up a running check of the pins when the service is to end.
    interrupt: Interrupt,
}

/// The published candidate each reviewer launch judges, by the launch's
/// session: its review names it before the launch is prepared, and its
/// planner then has the runner make the source tree at it. A clone shares
/// the record.
#[derive(Debug, Clone, Default)]
pub struct Reviewed(Arc<Mutex<BTreeMap<Uuid, At>>>);

impl Reviewed {
    /// The record's map, also after a thread failed while holding it.
    fn held(&self) -> std::sync::MutexGuard<'_, BTreeMap<Uuid, At>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Records that the launch of `session` judges `candidate`.
    pub fn name(&self, session: Uuid, candidate: At) {
        self.held().insert(session, candidate);
    }

    /// Forgets the launch of `session`.
    pub fn forget(&self, session: Uuid) {
        self.held().remove(&session);
    }

    /// The candidate the launch of `session` judges.
    fn of(&self, session: Uuid) -> Option<At> {
        self.held().get(&session).cloned()
    }
}

/// Where one launch's parts are.
struct Paths {
    control: PathBuf,
    work: PathBuf,
    /// The harness's working directory.
    clone: PathBuf,
    /// The `TEMP` Windows gives a process of the launch: below its
    /// `LOCALAPPDATA`, which is its working directory.
    temp: PathBuf,
}

impl Harnessed {
    /// A planner for `role`'s launches, their programs in `tools` and
    /// their directories below `launch_root`, each job bounded by `limits`.
    pub fn new(role: Role, tools: &Path, launch_root: &Path, limits: Limits) -> Self {
        Self {
            role,
            tools: tools.to_owned(),
            launch_root: launch_root.to_owned(),
            limits,
            held_credentials: Vec::new(),
            program: None,
            branch: None,
            git: None,
            reviewed: Reviewed::default(),
            pinned: None,
            mirror: None,
            interrupt: Interrupt::default(),
        }
    }

    /// This planner, whose check of the pins and whose mirror's Git are
    /// given up once `interrupt` says to stop. The mirror must be set first.
    pub fn interrupted_by(mut self, interrupt: Interrupt) -> Self {
        let mirror = self.mirror.take();
        self.mirror = mirror.map(|mirror| mirror.interrupted_by(interrupt.clone()));
        self.interrupt = interrupt;
        self
    }

    /// This planner, admitting a launch only while the tool directory is
    /// the one the file `pins` records.
    pub fn pinned(mut self, pins: &Path) -> Self {
        self.pinned = Some(Pinned {
            tools: self.tools.clone(),
            pins: pins.to_owned(),
        });
        self
    }

    /// This planner, taking each clone's commit into `mirror`.
    pub fn mirroring(mut self, mirror: Mirror) -> Self {
        self.mirror = Some(mirror);
        self
    }

    /// The mirror a clone's commit is taken into.
    fn mirror(&self) -> Result<&Mirror> {
        self.mirror.as_ref().context("this host has no mirror")
    }

    /// This planner, making each reviewer launch's source tree at the
    /// candidate `reviewed` names for it.
    pub fn reviewing(mut self, reviewed: Reviewed) -> Self {
        self.reviewed = reviewed;
        self
    }

    /// This planner, with the Git in `directory` on every launch's and
    /// every candidate's `PATH`.
    pub fn with_git(mut self, directory: &Path) -> Self {
        self.git = Some(directory.to_owned());
        self
    }

    /// The toolchain in the tool directory, when it holds one.
    fn toolchain(&self) -> Option<Toolchain> {
        Toolchain::in_tools(&self.tools)
    }

    /// The directories of a launch's `PATH`: Git's when there is one, the
    /// tool directory, the toolchain's and `System32` below `root`.
    fn path(&self, root: &str) -> Vec<PathBuf> {
        let mut path: Vec<PathBuf> = self.git.iter().cloned().collect();
        path.push(self.tools.clone());
        path.extend(self.toolchain().iter().flat_map(Toolchain::path));
        path.push(Path::new(root).join("System32"));
        path
    }

    /// This planner, having each implementer launch's runner clone its
    /// repository at `branch`'s newest commit.
    pub fn cloning(mut self, branch: &str) -> Self {
        self.branch = Some(branch.to_owned());
        self
    }

    /// This planner, holding the tool directory's copy of this program to
    /// `program` and not to the running one. A test's process is not the
    /// supervisor program; nothing else has a reason to call it.
    pub fn as_program(mut self, program: &Path) -> Self {
        self.program = Some(program.to_owned());
        self
    }

    /// The program the tool directory's copy must be.
    fn program(&self) -> Result<PathBuf> {
        match &self.program {
            Some(program) => Ok(program.clone()),
            None => std::env::current_exe().context("find this program"),
        }
    }

    /// This planner, naming `tokens` (the host's coordinator credentials)
    /// for every launch it plans.
    pub fn holding(mut self, tokens: Vec<String>) -> Self {
        self.held_credentials = tokens;
        self
    }

    /// The launch's directory called `kind`.
    fn directory(&self, launch: &Launch, kind: &str) -> PathBuf {
        let name = format!("{}-{kind}", launch.session_id);
        self.launch_root.join(name)
    }

    /// The launch's AppContainer profile.
    fn profile(launch: &Launch) -> String {
        format!("{PROFILE_PREFIX}{}", launch.session_id.simple())
    }

    /// Where `launch`'s parts are. An implementer's clone is inside its
    /// working directory; a reviewer's is its candidate's source, which
    /// both may read and neither may change.
    fn paths(&self, launch: &Launch) -> Paths {
        let work = self.directory(launch, "work");
        let packages = work.join("Packages").join(Self::profile(launch));
        let clone = match self.role {
            Role::Implementer => work.join(super::launch_clone::CLONE_DIR),
            Role::Reviewer => self.directory(launch, "source"),
        };
        Paths {
            control: self.directory(launch, "control"),
            temp: packages.join("AC").join("Temp"),
            work,
            clone,
        }
    }

    /// The directory `launch` works in: an implementer's clone, a
    /// reviewer's source tree.
    pub(super) fn clone_of(&self, launch: &Launch) -> PathBuf {
        self.paths(launch).clone
    }

    /// `launch`'s control directory.
    pub(super) fn control_of(&self, launch: &Launch) -> PathBuf {
        self.paths(launch).control
    }

    /// The shell prefix `launch`'s harness is given, and the temp its
    /// commands name.
    pub(super) fn prefix_of(&self, launch: &Launch) -> (PathBuf, PathBuf) {
        let paths = self.paths(launch);
        (paths.control.join(prefix_name(self.role)), paths.temp)
    }

    /// A program in the tool directory, as text.
    fn tool(&self, name: &str) -> String {
        text(&self.tools.join(name))
    }

    /// The boundary of `launch`, or of its candidate when `kind` names
    /// one: less privileged, `registryRead` alone, in two directories.
    fn boundary(&self, launch: &Launch, profile: String, kind: &str) -> LaunchSpec {
        LaunchSpec {
            profile,
            less_privileged: true,
            capabilities: vec![CHILD_START_CAPABILITY.to_owned()],
            limits: self.limits,
            control: self.directory(launch, &format!("{kind}control")),
            work: self.directory(launch, &format!("{kind}work")),
        }
    }

    /// The bridge's command line around the harness's.
    fn argv(&self, launch: &Launch, paths: &Paths) -> Vec<String> {
        let prompt = paths.control.join(Staged::Prompt.name());
        let mut line = vec![self.tool(PROGRAM), "windows-provider-bridge".to_owned()];
        line.extend(["--socket".to_owned(), text(&paths.work.join(SOCKET))]);
        line.extend(["--stdin".to_owned(), text(&prompt)]);
        line.extend(["--directory".to_owned(), text(&paths.clone)]);
        line.extend(["--".to_owned(), self.tool(HARNESS)]);
        line.extend(flags(self.role, launch, &paths.control));
        line
    }

    /// The harness's exact environment. Its home, its application data
    /// and its `LOCALAPPDATA` are the launch's working directory, the only
    /// tree it may change; a toolchain's variables have it build there
    /// ([`Toolchain::environment`]). No credential is among them.
    fn environment(&self, paths: &Paths) -> BTreeMap<String, String> {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
        let (work, prefix) = (
            text(&paths.work),
            paths.control.join(prefix_name(self.role)),
        );
        let mut pairs = vec![
            (
                "PATH",
                self.path(&root)
                    .iter()
                    .map(|p| text(p))
                    .collect::<Vec<_>>()
                    .join(";"),
            ),
            ("SystemRoot", root),
            ("CLAUDE_CONFIG_DIR", text(&paths.work.join("claude-config"))),
            ("CLAUDE_CODE_GIT_BASH_PATH", self.tool(BASH)),
            ("CLAUDE_CODE_SHELL_PREFIX", text(&prefix).replace('\\', "/")),
            ("DISABLE_AUTOUPDATER", "1".to_owned()),
            ("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1".to_owned()),
        ];
        for name in ["LOCALAPPDATA", "USERPROFILE", "HOME", "APPDATA"] {
            pairs.push((name, work.clone()));
        }
        if let Some(toolchain) = self.toolchain() {
            pairs.extend(toolchain.environment(&paths.work.join("target")));
        }
        pairs.into_iter().map(|(k, v)| (k.to_owned(), v)).collect()
    }

    /// An implementer's prefix script: this program's local shell in the
    /// tool directory, with the launch's temp and clone.
    fn prefix_script(&self, paths: &Paths) -> String {
        let (program, shell) = (self.tool(PROGRAM), self.tool(SHELL));
        launch_shell::script(&program, &shell, &text(&paths.temp), &text(&paths.clone))
    }
}

/// `path` as text. Launch paths are made from configured text and
/// identifiers, so nothing is lost.
fn text(path: &Path) -> String {
    path.display().to_string()
}

/// The file in a launch's control directory that `role`'s harness is given
/// as its shell prefix: the runner's script into the candidate for a
/// reviewer, the local shell for an implementer.
fn prefix_name(role: Role) -> &'static str {
    match role {
        Role::Implementer => launch_shell::SCRIPT_NAME,
        Role::Reviewer => crate::candidate::shim::SCRIPT_NAME,
    }
}

/// The harness's permission mode for `role` (see the module's text).
pub fn permission_mode(role: Role) -> &'static str {
    match role {
        Role::Implementer => "bypassPermissions",
        Role::Reviewer => "dontAsk",
    }
}

/// The role's settings on Windows: the generated rules, the role's
/// permission mode, and Claude's own sandbox off, since it has none here.
pub fn settings(role: Role) -> String {
    let mut document = role_settings::settings(role, Path::new(""));
    document["sandbox"] = json!({"enabled": false});
    document["permissions"]["defaultMode"] = json!(permission_mode(role));
    let mut text = serde_json::to_string_pretty(&document).expect("static JSON");
    text.push('\n');
    text
}

/// The harness's flags, as on Linux (`profile::command`): print mode,
/// safe mode, the generated settings only, nothing can prompt, events as
/// a stream, and only the role's tools.
fn flags(role: Role, launch: &Launch, control: &Path) -> Vec<String> {
    let fixed = "-p --safe-mode --setting-sources user --permission-prompts none \
                 --strict-mcp-config --output-format stream-json --verbose";
    let mut flags: Vec<String> = fixed.split_whitespace().map(str::to_owned).collect();
    let settings = text(&control.join(Staged::RoleSettings.name()));
    let session = launch.session_id.to_string();
    let named = [
        ("--permission-mode", permission_mode(role)),
        ("--settings", &settings),
        ("--session-id", &session),
        ("--model", &launch.vendor.model),
        ("--effort", &launch.vendor.effort),
    ];
    flags.extend(
        named
            .iter()
            .flat_map(|(flag, value)| [flag.to_string(), value.to_string()]),
    );
    if role == Role::Reviewer {
        flags.extend(["--json-schema".to_owned(), review_schema().to_string()]);
    }
    flags.push("--tools".to_owned());
    flags.extend(role_settings::tools(role).into_iter().map(str::to_owned));
    flags
}

/// What reading a tool asks before each piece; its error ends the reading.
type Step<'a> = &'a dyn Fn() -> Result<()>;

/// The SHA-256, in hex, of the tool `name` in `tools`.
fn tool_hash(tools: &Path, name: &str, step: Step) -> Result<String> {
    let path = tools.join(name);
    file_hash(&path, step)?.ok_or_else(|| anyhow!("the tool directory has no {name}"))
}

/// The SHA-256, in hex, of the file at `path`, when there is one.
fn file_hash(path: &Path, step: Step) -> Result<Option<String>> {
    let path = path.to_str().context("a tool's path is not text")?;
    super::installer::files::sha256_stepping(path, step)
}

/// The recorded harness build in `tools` when a launch of `role` with
/// `harness` may run from it, or why none may: the capability record's
/// answer for the build found there ([`capability::decide`]), a recorded
/// shell under both of its names, and a copy of `program` (this program)
/// that is that program. A reviewer's candidate runner is checked by its
/// runner at the launch's start, so it counts as ready here. `step` can
/// end the reading of the tools.
pub fn admitted(
    tools: &Path,
    role: Role,
    harness: Harness,
    program: &Path,
    step: Step,
) -> Result<Option<&'static Recorded>> {
    let found = match harness {
        Harness::Claude => Some(tool_hash(tools, HARNESS, step)?),
        Harness::Codex => None,
    };
    let build = found.as_deref().map(|sha256| (version_of(sha256), sha256));
    let role_tools = role_settings::tools(role);
    let facts = Facts {
        host: Host::Windows,
        role,
        harness,
        build,
        tools: &role_tools,
        runner: Runner::Ready,
    };
    capability::decide(&facts).map_err(|why| anyhow!(why))?;
    same_program(tools, program, step)?;
    for shell in [SHELL, BASH] {
        capability::recorded_shell(&tool_hash(tools, shell, step)?).map_err(|why| anyhow!(why))?;
    }
    Ok(found.as_deref().and_then(capability::recorded_claude))
}

/// The recorded version of the build with the hash `sha256`, or a word
/// that is no version.
fn version_of(sha256: &str) -> &'static str {
    capability::recorded_claude(sha256).map_or("of an unrecorded build", |build| build.version)
}

/// Ok when the tool directory's copy of this program is `program`, so
/// the bridge, the prefix and the shim a launch runs are the ones this
/// host was built with. An update that left the copy behind refuses every
/// launch until the copy is replaced.
fn same_program(tools: &Path, program: &Path, step: Step) -> Result<()> {
    let mine = file_hash(program, step)?.context("this program's file is gone")?;
    ensure!(
        tool_hash(tools, PROGRAM, step)?.eq_ignore_ascii_case(&mine),
        "the tool directory's {PROGRAM} is not this program (SHA-256 {mine}); copy this \
         program there"
    );
    Ok(())
}

impl super::Planner for Harnessed {
    /// The same plan for the same launch. A socket path longer than a
    /// socket address holds refuses the launch here, before anything is
    /// made: the launch root must be shorter.
    fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)> {
        let paths = self.paths(launch);
        if let Err(why) = check_socket_path(&text(&paths.work.join(SOCKET))) {
            bail!(
                "the launch root {} is too long: {why}",
                self.launch_root.display()
            );
        }
        let command = Command {
            argv: self.argv(launch, &paths),
            directory: paths.work.clone(),
            environment: self.environment(&paths),
            output: paths.control.join("output.log"),
        };
        Ok((self.boundary(launch, Self::profile(launch), ""), command))
    }

    /// Every coordinator credential the host holds, whatever the launch.
    fn coordinator_credentials(&self, _launch: &Launch) -> Result<Vec<String>> {
        Ok(self.held_credentials.clone())
    }

    /// The role this planner was made for.
    fn role(&self) -> super::broker::Role {
        match self.role {
            Role::Implementer => super::broker::Role::Implementer,
            Role::Reviewer => super::broker::Role::Reviewer,
        }
    }

    /// A reviewer's candidate: a second boundary with `registryRead`
    /// alone, the same launch's directories with `candidate-` in their
    /// names, the pinned shell, this program as the shim, and the tool
    /// directory and `System32` on its `PATH`.
    fn candidate(&self, launch: &Launch) -> Result<Option<CandidateSpec>> {
        if self.role != Role::Reviewer {
            return Ok(None);
        }
        let (paths, profile) = (self.paths(launch), format!("{}c", Self::profile(launch)));
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_owned());
        Ok(Some(CandidateSpec {
            launch: self.boundary(launch, profile, "candidate-"),
            source: paths.clone,
            shell: self.tools.join(SHELL),
            shim: self.tools.join(PROGRAM),
            reviewer_temp: paths.temp,
            path: self.path(&root),
            toolchain: self.toolchain().map(|_| self.tools.clone()),
        }))
    }

    /// Refuses the launch unless the tool directory holds what a launch
    /// of this role and the launch's harness may run ([`admitted`]), and
    /// is the pinned one where there are pins.
    fn admit(&self, launch: &Launch) -> Result<()> {
        let harness = launch.vendor.harness;
        let interrupt = self.interrupt.clone();
        let pinned = self.pinned.as_ref().map_or(Ok(()), |pinned| {
            pinned.check_stepping(move || interrupt.check())
        });
        let program = self.program()?;
        pinned
            .and_then(|()| {
                let step = || self.interrupt.check();
                admitted(&self.tools, self.role, harness, &program, &step)
            })
            .map(|_| ())
            .context("the launch is refused before it is prepared")
    }

    /// Every launch of this planner runs the harness.
    fn harness(&self) -> bool {
        true
    }

    /// An implementer's clone is made at the configured branch's newest
    /// commit, a reviewer's source tree at the candidate its review named.
    /// Either is taken into the mirror first.
    fn clone_at(&self, launch: &Launch) -> Result<Option<At>> {
        if self.role == Role::Implementer {
            let Some(branch) = self.branch.clone() else {
                return Ok(None);
            };
            let revision = self.mirror()?.branch(&branch)?;
            return Ok(Some(At::Base { branch, revision }));
        }
        let at = self.reviewed.of(launch.session_id);
        if let Some(At::Candidate {
            reference,
            revision,
        }) = &at
        {
            self.mirror()?.candidate(reference, revision)?;
        }
        Ok(at)
    }

    /// The role's settings and, for an implementer, its prefix script. A
    /// reviewer's prefix is written by its runner with its candidate. A
    /// reviewer launch nothing named a candidate for is refused here,
    /// while it is being prepared: it would judge an empty tree.
    fn staged(&self, launch: &Launch) -> Result<Vec<(Staged, String)>> {
        let named = self.role != Role::Reviewer || self.reviewed.of(launch.session_id).is_some();
        ensure!(named, "no candidate was named for this reviewer launch");
        let mut files = vec![(Staged::RoleSettings, settings(self.role))];
        if self.role == Role::Implementer {
            let script = self.prefix_script(&self.paths(launch));
            files.push((Staged::LaunchShell, script));
        }
        Ok(files)
    }
}

#[cfg(test)]
mod tests;
