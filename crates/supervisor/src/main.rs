//! `agentc-supervisor` command line; the containment logic lives in the
//! library (see `lib.rs`) so integration tests can drive real launches.
use agentc_supervisor::{
    clone, config, egress, launch, preflight, profile, reaper, relay, role_settings, sandbox,
    shadow,
};
use anyhow::Result;
use clap::{Args, Parser, Subcommand};
use profile::{Harness, LaunchSpec, Role};
use std::path::PathBuf;
use std::process::ExitCode;

#[derive(Parser)]
#[command(
    name = "agentc-supervisor",
    version,
    about = "Containment for supervised agent launches"
)]
struct Cli {
    /// Configuration file (default: /etc/agentc/supervisor.toml if present).
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Print the generated Claude settings for a role.
    Settings {
        #[arg(long, value_enum)]
        role: Role,
    },
    /// Print the generated persistent CLAUDE.md for a role.
    Instructions {
        #[arg(long, value_enum)]
        role: Role,
    },
    /// Create a hardened per-launch clone at an exact revision.
    Clone {
        #[arg(long)]
        url: String,
        #[arg(long)]
        revision: String,
        #[arg(long)]
        dest: PathBuf,
        /// Read-only local mirror to borrow objects from.
        #[arg(long)]
        mirror: Option<PathBuf>,
        /// Canonical fetch URL for `origin` when `--url` is a local mirror.
        #[arg(long)]
        origin_url: Option<String>,
        /// Repository-local commit author and committer name.
        #[arg(long, requires = "user_email")]
        user_name: Option<String>,
        /// Repository-local commit author and committer email.
        #[arg(long, requires = "user_name")]
        user_email: Option<String>,
    },
    /// Run the egress allowlist proxy on the configured loopback address.
    EgressProxy,
    /// Write a run directory's generated files (settings, schema, dirs) only.
    Prepare(SpecArgs),
    /// Report every containment problem that would block a launch.
    Preflight(SpecArgs),
    /// Preflight and run one launch (or print it with --dry-run).
    Launch {
        #[command(flatten)]
        spec: SpecArgs,
        #[arg(long)]
        dry_run: bool,
    },
    /// As root: run one launch as its role account and, for an implementer,
    /// the candidate-push helper beside it as the helper account.
    LaunchRoot(SpecArgs),
    /// Poll `next` read-only and log what would be launched (P3a shadow mode).
    Shadow {
        /// Poll once and exit instead of looping.
        #[arg(long)]
        once: bool,
    },
    /// As root: poll `next`, claim, launch and clean up in a loop (P3b live mode).
    Run {
        /// Poll once and exit instead of looping.
        #[arg(long)]
        once: bool,
    },
    /// As root: send the cost ledger's unsent rows to the coordinator once
    /// and print how many it stored. A host that has run without reporting
    /// imports its whole ledger this way; rows already stored are not
    /// duplicated.
    ReportCosts,
    /// Summarise a would-launch log (default: the configured shadow log).
    ShadowReport {
        #[arg(long)]
        log: Option<PathBuf>,
    },
    /// Judge the ledger of an acceptance stand-in run: print what it shows
    /// went wrong as JSON, and exit non-zero when anything did or when the
    /// ledger holds no event. With --coordinator, the ledger is of a
    /// supervisor that took its work from a coordinator, which may offer a
    /// released task again.
    #[command(hide = true)]
    StandInJudge {
        #[arg(long)]
        ledger: PathBuf,
        #[arg(long)]
        coordinator: bool,
    },
    /// Inside a launch's network namespace: relay each loopback `ip:port`
    /// to its host socket, run the command and return its exit code.
    #[command(hide = true)]
    NetnsRelay {
        #[arg(long = "relay")]
        relays: Vec<String>,
        #[arg(last = true, required = true)]
        command: Vec<std::ffi::OsString>,
    },
    /// On Windows: serve contained launches to a driver, one JSON request
    /// per line on standard input, journaling each launch in `--state-dir`.
    /// Every launch ends when this process does.
    #[cfg(windows)]
    #[command(hide = true)]
    WindowsRunner {
        #[arg(long)]
        state_dir: PathBuf,
    },
    /// On Windows: a reviewer launch's shell prefix. It keeps only the
    /// command in the harness's one argument, runs it in the launch's
    /// candidate through the pipe and returns its output and status;
    /// anything else is refused with status 126 before anything runs.
    #[cfg(windows)]
    #[command(hide = true)]
    WindowsCandidateShell {
        /// The launch's candidate pipe.
        #[arg(long)]
        pipe: String,
        /// The reviewer's temp, where the harness keeps its cwd file.
        #[arg(long)]
        temp: String,
        /// The reviewer's clone, which every command starts in.
        #[arg(long)]
        clone: String,
        /// How long to wait for a free command slot (default: 60).
        #[arg(long)]
        wait_seconds: Option<u64>,
        /// What the harness passed its prefix.
        #[arg(last = true)]
        arguments: Vec<String>,
    },
    /// On Windows: the shell prefix of a launch that has no candidate, an
    /// implementer's. It keeps only the command in the harness's one
    /// argument and runs it under the pinned shell in the launch's clone;
    /// anything else is refused with status 126 before anything runs.
    #[cfg(windows)]
    #[command(hide = true)]
    WindowsLaunchShell {
        /// The pinned POSIX shell.
        #[arg(long)]
        shell: PathBuf,
        /// The launch's temp, where the harness keeps its cwd file.
        #[arg(long)]
        temp: String,
        /// The launch's clone, which every command starts in.
        #[arg(long)]
        clone: String,
        /// What the harness passed its prefix.
        #[arg(last = true)]
        arguments: Vec<String>,
    },
    /// On Windows, run by a runner service outside every launch: clones
    /// the repository at a branch's newest commit for a harness launch and
    /// prints that commit.
    #[cfg(windows)]
    #[command(hide = true)]
    WindowsLaunchClone {
        /// The repository the clone names as its origin.
        #[arg(long)]
        url: String,
        /// The host's mirror of the repository, the only place the clone
        /// is made from.
        #[arg(long)]
        mirror: PathBuf,
        /// The tool directory and its pins, checked before Git runs.
        #[arg(long, requires = "tool_pins")]
        tools: Option<PathBuf>,
        #[arg(long, requires = "tools")]
        tool_pins: Option<PathBuf>,
        /// The branch an implementer's clone is made for. Without it a
        /// reviewer's source tree is made.
        #[arg(long)]
        branch: Option<String>,
        /// The commit of the mirror to clone.
        #[arg(long)]
        revision: String,
        /// The name and email the clone's commits carry.
        #[arg(long)]
        name: String,
        #[arg(long)]
        email: String,
        /// The directory to make: an implementer's must not exist, a
        /// reviewer's is empty.
        #[arg(long)]
        dest: PathBuf,
    },
    /// On Windows, inside a launch: has the host read the launch's task
    /// (`task`) or record a checkpoint of its attempt (`checkpoint`).
    #[cfg(windows)]
    #[command(hide = true)]
    WindowsLaunchCall {
        /// `task` or `checkpoint`.
        op: String,
        /// What a checkpoint says.
        #[arg(long)]
        summary: Option<String>,
    },
    /// On Windows, inside an implementer launch: publishes the commit at
    /// the clone's `HEAD` through the launch's publication pipe and has
    /// the host record the submission with the evidence file.
    #[cfg(windows)]
    #[command(hide = true)]
    WindowsLaunchSubmit {
        /// The launch's clone, with the work committed.
        #[arg(long)]
        checkout: PathBuf,
        /// A JSON file: the summary, the acceptance evidence and the
        /// handoff.
        #[arg(long)]
        input: PathBuf,
    },
    /// On Windows: a provider harness's bridge to the egress broker, the
    /// first process of a launch. It listens on the socket file, runs the
    /// command with that file's path in `ANTHROPIC_UNIX_SOCKET`, carries
    /// each connection to the one host through the launch's egress pipe
    /// (`AGENTC_EGRESS_PIPE`) and returns the command's status. It refuses
    /// with status 126, before the command runs, when it cannot be set up.
    #[cfg(windows)]
    #[command(hide = true)]
    WindowsProviderBridge {
        /// The socket file to listen on: absolute, at most 107 bytes.
        #[arg(long)]
        socket: String,
        /// The provider host every connection is carried to.
        #[arg(long, default_value = agentc_supervisor::provider_bridge::PROVIDER_HOST)]
        host: String,
        /// How long a connection waits for a free tunnel (default: 60).
        #[arg(long)]
        wait_seconds: Option<u64>,
        /// The file the command reads as its standard input.
        #[arg(long)]
        stdin: Option<PathBuf>,
        /// The directory the command runs in, made if it is not there.
        #[arg(long)]
        directory: Option<PathBuf>,
        /// The harness's command line.
        #[arg(last = true, required = true)]
        command: Vec<std::ffi::OsString>,
    },
    /// On Windows: run one role as a service. `runner` serves launches over
    /// a named pipe to the one configured client (`[windows_service]` in
    /// the configuration), and `runner-reviewer` likewise from
    /// `[windows_reviewer_service]`; `supervisor` runs the live loop and reaches
    /// launches through that pipe (`[windows_supervisor]`); `egress` and
    /// `publication` are the brokers the runner admits launches to
    /// (`[windows_egress]`, `[windows_publication]`). It must be started by
    /// the service manager; from a console it refuses.
    #[cfg(windows)]
    #[command(hide = true)]
    WindowsService {
        #[arg(long, value_enum, default_value = "runner")]
        role: ServiceRole,
    },
    /// On Windows: install this binary as a host, or report how the
    /// machine differs from one. Both need an elevated session.
    #[cfg(windows)]
    WindowsHost {
        #[command(subcommand)]
        command: HostCommand,
    },
}

/// What `windows-host` does.
#[cfg(windows)]
#[derive(Subcommand)]
enum HostCommand {
    /// Register the four services, stopped, each under its own virtual
    /// account; make the state tree; write the configuration; and copy the
    /// push App's key, if one is given, a coordinator's CLI and
    /// credentials, if a coordinator is given, and each role's provider
    /// token, if its file is given. Only what differs from an
    /// installed host is changed, so a second run changes nothing. What it
    /// is told is recorded, so a later run needs no arguments.
    Install(Box<InstallArgs>),
    /// Report what `install` would change, and what each running service's
    /// token holds. It changes nothing and exits non-zero unless the
    /// machine is an installed host.
    Status(LayoutArgs),
    /// Install this binary as a new release of an installed host: keep the
    /// installed release, stop the services, switch, start them and check
    /// each. If a check fails the kept release is put back and started
    /// again. Run it from the new build, not from the program directory.
    /// An update an earlier run left unfinished is finished or undone first.
    Update(UpdateArgs),
    /// Return to the kept previous release and the configuration it ran
    /// with. It refuses when no previous release is kept.
    Rollback(LayoutArgs),
    /// Copy the tools launches and services run (Claude Code, the shell and
    /// Git) into the program directory, give them to the administrators and
    /// record every file's SHA-256. A build the repository does not record
    /// is refused before anything is copied. Run it with the services
    /// stopped.
    PinTools(PinToolsArgs),
    /// Hold the installed tools to their record: a changed, missing or
    /// extra file, a link, or anything another account could change exits
    /// non-zero. It changes nothing.
    CheckTools(LayoutArgs),
    /// Stop and delete the four services, remove the program directory and
    /// the state tree, and remove the services' account profiles. A profile
    /// Windows keeps loaded is reported as pending: run it again after a
    /// restart. WSL is never touched.
    Uninstall(LayoutArgs),
}

/// What `windows-host update` is told: which release this binary is.
#[cfg(windows)]
#[derive(Args)]
struct UpdateArgs {
    #[command(flatten)]
    layout: LayoutArgs,
    /// The SHA-256 of this binary, as recorded when it was built.
    #[arg(long)]
    sha256: String,
    /// The full source commit this binary was built from.
    #[arg(long)]
    source_commit: String,
    /// Install it even though it was rolled back before.
    #[arg(long)]
    retry: bool,
}

/// What `windows-host pin-tools` is told: where the owner's tools are.
#[cfg(windows)]
#[derive(Args)]
struct PinToolsArgs {
    #[command(flatten)]
    layout: LayoutArgs,
    /// The directory holding claude.exe (optional), sh.exe, bash.exe and
    /// git\\bin\\git.exe with what Git needs beside it. It is copied, never
    /// changed.
    #[arg(long)]
    source: String,
}

/// Where an installation lives.
#[cfg(windows)]
#[derive(Args)]
struct LayoutArgs {
    /// The directory of the binary and the configuration.
    #[arg(long, default_value = agentc_supervisor::windows_installer::model::PROGRAM_DIR)]
    program_dir: String,
    /// The root of the services' state tree.
    #[arg(long, default_value = agentc_supervisor::windows_installer::model::STATE_ROOT)]
    state_dir: String,
    /// What every service and pipe name starts with. Another prefix makes
    /// an installation beside the real one, for tests.
    #[arg(long, hide = true, default_value = agentc_supervisor::windows_installer::model::PREFIX)]
    service_prefix: String,
}

#[cfg(windows)]
impl LayoutArgs {
    /// The layout these arguments name.
    fn layout(&self) -> agentc_supervisor::windows_installer::Layout {
        agentc_supervisor::windows_installer::Layout {
            program_dir: self.program_dir.clone(),
            state_root: self.state_dir.clone(),
            prefix: self.service_prefix.clone(),
        }
    }
}

/// When Windows starts the services.
#[cfg(windows)]
#[derive(Clone, Copy, clap::ValueEnum)]
enum StartArg {
    /// Only when asked (the default on a first install).
    Demand,
    /// At boot, without a logon.
    Auto,
}

/// What `windows-host install` can be told. Everything is remembered: on
/// a later run an argument is needed only to change it.
#[cfg(windows)]
#[derive(Args)]
struct InstallArgs {
    #[command(flatten)]
    layout: LayoutArgs,
    /// The one remote candidates are published to. It has no default, so
    /// the first install needs it.
    #[arg(long)]
    remote: Option<String>,
    /// The push App's id.
    #[arg(long, requires = "installation_id")]
    app_id: Option<u64>,
    /// The push App's installation on the repository.
    #[arg(long, requires = "app_id")]
    installation_id: Option<u64>,
    /// The push App's PEM private key. It is copied, never moved or shown,
    /// to a directory only the publication account can read.
    #[arg(long)]
    key_source: Option<String>,
    /// When Windows starts the services.
    #[arg(long, value_enum)]
    start: Option<StartArg>,
    /// The acceptance stand-in's command, as its arguments; this enables
    /// the stand-in. The installer writes it down and never runs it. Give
    /// it last: everything after it, hyphens included, is the command.
    #[arg(long, num_args = 1.., allow_hyphen_values = true, conflicts_with = "no_stand_in")]
    stand_in_fixture: Option<Vec<String>>,
    /// Turn the acceptance stand-in off again.
    #[arg(long)]
    no_stand_in: bool,
    #[command(flatten)]
    coordinator: CoordinatorArgs,
    #[command(flatten)]
    provider: ProviderTokenArgs,
    /// Make the repository's mirror and the harness launch root although no
    /// provider token is installed, as an acceptance round of the pinned
    /// tools needs. A provider token asks for them by itself.
    #[arg(long)]
    harness_directories: bool,
}

/// What `windows-host install` can be told about the roles' provider
/// tokens. Each is on its own: a host may enroll one role only, with or
/// without a coordinator, on the first install or a later one.
#[cfg(windows)]
#[derive(Args)]
struct ProviderTokenArgs {
    /// The file holding the implementer's long-lived Claude token (`claude
    /// setup-token`). It is copied, never moved or shown, to a directory
    /// only the implementer runner's account can read.
    #[arg(long)]
    implementer_provider_token_source: Option<String>,
    /// The file holding the reviewer's long-lived Claude token (`claude
    /// setup-token`). It is copied, never moved or shown, to a directory
    /// only the reviewer runner's account can read.
    #[arg(long)]
    reviewer_provider_token_source: Option<String>,
}

#[cfg(windows)]
impl ProviderTokenArgs {
    /// What this run's provider token arguments change.
    fn overrides(&self) -> agentc_supervisor::windows_installer::provider_token::Overrides {
        agentc_supervisor::windows_installer::provider_token::Overrides {
            implementer_source: self.implementer_provider_token_source.clone(),
            reviewer_source: self.reviewer_provider_token_source.clone(),
        }
    }
}

/// What `windows-host install` can be told about a coordinator project as
/// the supervisor's source of work. The origin, project, credential, CLI
/// and command go together on the install that enables it; a later run
/// needs only what it changes.
#[cfg(windows)]
#[derive(Args)]
struct CoordinatorArgs {
    /// The coordinator's https:// origin.
    #[arg(long)]
    coordinator_url: Option<String>,
    /// The coordinator project the supervisor claims from.
    #[arg(long)]
    coordinator_project: Option<String>,
    /// The supervisor's coordinator credential file, as downloaded. It is
    /// copied, never moved or shown, to a directory only the supervisor's
    /// account can read.
    #[arg(long)]
    coordinator_credential_source: Option<String>,
    /// The reviewer's coordinator credential file, a supervised read
    /// credential as downloaded. It is copied, never moved or shown, to a
    /// directory only the supervisor's account can read. Optional; only on
    /// a host with a coordinator.
    #[arg(long)]
    reviewer_credential_source: Option<String>,
    /// The pinned coordinator CLI (`agent-coordinator.exe`). It is copied
    /// beside the binary and its SHA-256 recorded; the installer never
    /// runs it.
    #[arg(long)]
    coordinator_cli_source: Option<String>,
    /// The command every coordinator launch runs, as its arguments. The
    /// installer writes it down and never runs it. Give it last:
    /// everything after it, hyphens included, is the command.
    #[arg(long, num_args = 1.., allow_hyphen_values = true)]
    coordinator_fixture: Option<Vec<String>>,
    /// Turn the coordinator off again.
    #[arg(long, conflicts_with_all = [
        "coordinator_url",
        "coordinator_project",
        "coordinator_credential_source",
        "reviewer_credential_source",
        "coordinator_cli_source",
        "coordinator_fixture",
    ])]
    no_coordinator: bool,
}

#[cfg(windows)]
impl CoordinatorArgs {
    /// What this run's coordinator arguments change.
    fn overrides(&self) -> agentc_supervisor::windows_installer::coordinator::Overrides {
        agentc_supervisor::windows_installer::coordinator::Overrides {
            url: self.coordinator_url.clone(),
            project: self.coordinator_project.clone(),
            credential_source: self.coordinator_credential_source.clone(),
            reviewer_credential_source: self.reviewer_credential_source.clone(),
            cli_source: self.coordinator_cli_source.clone(),
            fixture: self.coordinator_fixture.clone(),
            off: self.no_coordinator,
        }
    }
}

#[cfg(windows)]
impl InstallArgs {
    /// What this run's arguments change.
    fn overrides(&self) -> agentc_supervisor::windows_installer::Overrides {
        use agentc_supervisor::windows_installer::model::StartType;
        let start = |start| match start {
            StartArg::Demand => StartType::Demand,
            StartArg::Auto => StartType::Auto,
        };
        let off = self.no_stand_in.then(Vec::new);
        agentc_supervisor::windows_installer::Overrides {
            remote: self.remote.clone(),
            app: self.app_id.zip(self.installation_id),
            key_source: self.key_source.clone(),
            start: self.start.map(start),
            stand_in_fixture: self.stand_in_fixture.clone().or(off),
            coordinator: self.coordinator.overrides(),
            provider: self.provider.overrides(),
            harness_directories: self.harness_directories,
        }
    }
}

/// Which Windows service a process is.
#[cfg(windows)]
#[derive(Clone, Copy, clap::ValueEnum)]
enum ServiceRole {
    /// The role runner (`[windows_service]`): on an installed host, the
    /// implementer runner.
    Runner,
    /// The reviewer runner (`[windows_reviewer_service]`).
    RunnerReviewer,
    Supervisor,
    /// The egress broker (`[windows_egress]`).
    Egress,
    /// The publication broker (`[windows_publication]`).
    Publication,
}

/// Identifies one launch.
#[derive(Args)]
struct SpecArgs {
    #[arg(long, value_enum)]
    role: Role,
    #[arg(long, value_enum)]
    harness: Harness,
    #[arg(long)]
    clone: PathBuf,
    #[arg(long)]
    run: PathBuf,
    #[arg(long, default_value = "default")]
    model: String,
    #[arg(long, default_value = "high")]
    effort: String,
    /// Coordinator project id; selects the project's verification environment.
    #[arg(long)]
    project: Option<String>,
    /// Coordinator task id; an implementer's push helper names its candidate
    /// ref after it and the session id.
    #[arg(long)]
    task: Option<String>,
    /// Session id (default: a fresh one); `launch-root` passes the id it
    /// gives its push helper as the launch id.
    #[arg(long)]
    session_id: Option<uuid::Uuid>,
    /// The implementer's candidate-push helper socket (set by `launch-root`):
    /// an absolute path of at most 93 bytes, exported to the harness as
    /// AGENT_COORDINATOR_CANDIDATE_PUSH_SOCKET.
    #[arg(long)]
    push_socket: Option<PathBuf>,
}

impl SpecArgs {
    /// Converts arguments into a launch spec; the session id is the given
    /// one or a fresh one.
    fn spec(&self) -> LaunchSpec {
        LaunchSpec {
            role: self.role,
            harness: self.harness,
            clone: self.clone.clone(),
            run: self.run.clone(),
            model: self.model.clone(),
            effort: self.effort.clone(),
            session_id: self.session_id.unwrap_or_else(uuid::Uuid::new_v4),
            project: self.project.clone(),
            task: self.task.clone(),
            push_socket: self.push_socket.clone(),
        }
    }
}

fn main() -> ExitCode {
    coordinator_client::set_default_component(coordinator_client::COMPONENT_SUPERVISOR);
    #[cfg(windows)]
    if let Some(code) = publication_askpass() {
        return code;
    }
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("agentc-supervisor: {error:#}");
            ExitCode::from(1)
        }
    }
}

/// On Windows, Git runs this binary as the publication broker's askpass
/// helper: the push's token is in `AGENTC_PUSH_ASKPASS_TOKEN` and the one
/// argument is Git's prompt. It prints the App user name or the token, for
/// `github.com` prompts only, as `agentc-push` does on Linux. `None` when
/// this process is not that helper.
#[cfg(windows)]
fn publication_askpass() -> Option<ExitCode> {
    use agentc_integrator::push_askpass;
    let marker = std::env::var_os(push_askpass::TOKEN_VARIABLE);
    let (token, prompt) = push_askpass::invoked_prompt(marker, std::env::args().skip(1))?;
    Some(match push_askpass::answer(&prompt, &token) {
        Ok(answer) => {
            println!("{answer}");
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("agentc-supervisor: {error:#}");
            ExitCode::from(1)
        }
    })
}

/// Dispatches one subcommand.
fn run(cli: Cli) -> Result<ExitCode> {
    if let Commands::NetnsRelay { relays, command } = &cli.command {
        // Needs no configuration: everything arrives in its arguments.
        let code = relay::run_namespace(relays, command)?;
        return Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)));
    }
    #[cfg(windows)]
    if let Commands::WindowsRunner { state_dir } = &cli.command {
        // Needs no configuration: every launch arrives as a typed request.
        return windows_runner(state_dir);
    }
    #[cfg(windows)]
    if let Some(status) = windows_candidate_shell(&cli.command) {
        // Needs no configuration, and a Windows status does not fit an
        // `ExitCode`.
        std::process::exit(status as i32);
    }
    #[cfg(windows)]
    if let Some(status) = windows_launch_shell(&cli.command) {
        // Needs no configuration: the planner fixed it all.
        std::process::exit(status as i32);
    }
    #[cfg(windows)]
    if let Some(status) = windows_launch_clone(&cli.command) {
        // Needs no configuration: the runner named it all.
        std::process::exit(status);
    }
    #[cfg(windows)]
    if let Some(status) = windows_launch_call(&cli.command) {
        // Needs no configuration: the runner named the pipe.
        std::process::exit(status);
    }
    #[cfg(windows)]
    if let Some(status) = windows_launch_submit(&cli.command) {
        // Needs no configuration: the runner named both pipes.
        std::process::exit(status as i32);
    }
    #[cfg(windows)]
    if let Some(status) = windows_provider_bridge(&cli.command) {
        // Needs no configuration: the runner and the planner fixed it all.
        std::process::exit(status as i32);
    }
    #[cfg(windows)]
    if let Commands::WindowsHost { command } = &cli.command {
        // The installer writes the configuration; it does not read one first.
        return windows_host(command);
    }
    let config = config::Config::load(cli.config.as_deref())?;
    match cli.command {
        Commands::Settings { role } => print!("{}", role_settings::render(role, &config.state_dir)),
        Commands::Instructions { role } => print!("{}", role_settings::instructions(role)),
        Commands::Clone {
            url,
            revision,
            dest,
            mirror,
            origin_url,
            user_name,
            user_email,
        } => {
            clone::create(&url, mirror.as_deref(), &revision, &dest)?;
            if let Some(origin) = origin_url {
                clone::set_origin(&dest, &origin)?;
            }
            if let (Some(name), Some(email)) = (user_name, user_email) {
                clone::set_identity(&dest, &name, &email)?;
            }
        }
        Commands::EgressProxy => {
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(egress::serve(&config.egress_listen, config.egress_hosts()))?
        }
        Commands::Prepare(args) => launch::prepare_run(&args.spec(), &config)?,
        Commands::Preflight(args) => return Ok(report(&preflight::check(&args.spec(), &config))),
        Commands::Launch { spec, dry_run } => {
            return launch_command(&spec.spec(), &config, dry_run);
        }
        Commands::LaunchRoot(args) => {
            return launch_root(&args.spec(), cli.config.as_deref(), &config);
        }
        Commands::Shadow { once } => {
            let runtime = tokio::runtime::Runtime::new()?;
            runtime.block_on(shadow::run(&config.shadow, once))?
        }
        Commands::Run { once } => live_run(&config, cli.config.as_deref(), once)?,
        Commands::ReportCosts => report_costs(&config, cli.config.as_deref())?,
        Commands::NetnsRelay { .. } => unreachable!("dispatched before loading config"),
        #[cfg(windows)]
        Commands::WindowsRunner { .. } => unreachable!("dispatched before loading config"),
        #[cfg(windows)]
        Commands::WindowsCandidateShell { .. } => {
            unreachable!("dispatched before loading config")
        }
        #[cfg(windows)]
        Commands::WindowsProviderBridge { .. }
        | Commands::WindowsLaunchShell { .. }
        | Commands::WindowsLaunchClone { .. }
        | Commands::WindowsLaunchCall { .. }
        | Commands::WindowsLaunchSubmit { .. } => {
            unreachable!("dispatched before loading config")
        }
        #[cfg(windows)]
        Commands::WindowsService { role } => {
            use agentc_supervisor::host_runtime::windows::{
                broker_service, harness_launches, runner_service, supervisor_service,
            };
            match role {
                ServiceRole::Runner => {
                    let clones = harness_launches::clone_settings(&config);
                    runner_service::run(config.windows_service.clone(), clones)?
                }
                ServiceRole::RunnerReviewer => {
                    let clones = harness_launches::clone_settings(&config);
                    runner_service::run(config.windows_reviewer_service.clone(), clones)?
                }
                ServiceRole::Supervisor => supervisor_service::run(config)?,
                ServiceRole::Egress => broker_service::run_egress(config)?,
                ServiceRole::Publication => broker_service::run_publication(config)?,
            }
        }
        #[cfg(windows)]
        Commands::WindowsHost { .. } => unreachable!("dispatched before loading config"),
        Commands::StandInJudge {
            ledger,
            coordinator,
        } => return stand_in_judge(&ledger, coordinator),
        Commands::ShadowReport { log } => {
            let log = log.unwrap_or_else(|| config.shadow.log.clone());
            println!("{}", serde_json::to_string_pretty(&shadow::report(&log)?)?);
        }
    }
    Ok(ExitCode::SUCCESS)
}

/// Runs one `windows-host` subcommand, prints its report as JSON and exits
/// non-zero unless the machine is, or now is, what was asked for.
#[cfg(windows)]
fn windows_host(command: &HostCommand) -> Result<ExitCode> {
    use agentc_supervisor::host_runtime::windows::installer::WindowsHost;
    use agentc_supervisor::windows_installer::{install_from, journal::Journal, status_from};
    let mut host = WindowsHost::new()?;
    let digest = host.binary_sha256()?;
    let report = match command {
        HostCommand::Status(layout) => status_from(&host, layout.layout(), digest)?,
        HostCommand::Install(args) => {
            let layout = args.layout.layout();
            let mut journal = Journal::at(layout.journal());
            install_from(&mut host, layout, &args.overrides(), digest, &mut journal)?
        }
        HostCommand::Update(args) => return windows_update(host, args, digest),
        HostCommand::Rollback(layout) => return windows_rollback(host, layout, digest),
        HostCommand::PinTools(args) => return windows_pin_tools(host, args),
        HostCommand::CheckTools(layout) => return windows_check_tools(&host, layout),
        HostCommand::Uninstall(layout) => return windows_uninstall(host, layout),
    };
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(report_code(report.clean()))
}

/// The model of the host laid out as `layout` as this binary, whose digest
/// is `digest`, builds it from the recorded manifest: what `update` and
/// `rollback` need to name the services and their files. A host with no
/// manifest gets the default inputs; the updater refuses it anyway.
#[cfg(windows)]
fn host_model(
    host: &agentc_supervisor::host_runtime::windows::installer::WindowsHost,
    layout: &LayoutArgs,
    digest: String,
) -> Result<agentc_supervisor::windows_installer::Desired> {
    use agentc_supervisor::windows_installer::{Desired, Inputs, install::recorded_inputs};
    let layout = layout.layout();
    let inputs = recorded_inputs(host, &layout)?.unwrap_or_else(|| Inputs {
        remote: "unknown".into(),
        ..Inputs::default()
    });
    Desired::new(layout, inputs, digest, None)
}

/// Runs `windows-host update`, prints its report and exits non-zero unless
/// this binary is now the installed release.
#[cfg(windows)]
fn windows_update(
    mut host: agentc_supervisor::host_runtime::windows::installer::WindowsHost,
    args: &UpdateArgs,
    digest: String,
) -> Result<ExitCode> {
    use agentc_supervisor::host_runtime::windows::installer::WindowsServices;
    use agentc_supervisor::windows_installer::release::Release;
    use agentc_supervisor::windows_installer::update::{Request, Run, update};
    let desired = host_model(&host, &args.layout, digest)?;
    let request = Request {
        to: Release {
            sha256: args.sha256.to_ascii_lowercase(),
            commit: args.source_commit.to_ascii_lowercase(),
        },
        dirty: coordinator_core::BUILD_DIRTY != "false",
        built_from: coordinator_core::BUILD_SOURCE_COMMIT.to_owned(),
        retry: args.retry,
    };
    let source = host.source();
    let mut services = WindowsServices;
    let mut run = Run {
        host: &mut host,
        services: &mut services,
        desired: &desired,
        source,
    };
    let report = update(&mut run, &request)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(report_code(report.succeeded()))
}

/// Runs `windows-host rollback`, prints its report and exits non-zero
/// unless the previous release is now installed.
#[cfg(windows)]
fn windows_rollback(
    mut host: agentc_supervisor::host_runtime::windows::installer::WindowsHost,
    layout: &LayoutArgs,
    digest: String,
) -> Result<ExitCode> {
    use agentc_supervisor::host_runtime::windows::installer::WindowsServices;
    use agentc_supervisor::windows_installer::update::{Run, rollback};
    let desired = host_model(&host, layout, digest)?;
    let source = host.source();
    let mut services = WindowsServices;
    let mut run = Run {
        host: &mut host,
        services: &mut services,
        desired: &desired,
        source,
    };
    let report = rollback(&mut run)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(report_code(report.succeeded()))
}

/// Runs `windows-host pin-tools` and prints what it pinned.
#[cfg(windows)]
fn windows_pin_tools(
    mut host: agentc_supervisor::host_runtime::windows::installer::WindowsHost,
    args: &PinToolsArgs,
) -> Result<ExitCode> {
    use agentc_supervisor::host_runtime::windows::installer::WindowsServices;
    use agentc_supervisor::windows_installer::pin_tools::pin_tools;
    let (layout, program) = (args.layout.layout(), host.source());
    let from = (args.source.trim_end_matches('\\'), program.as_str());
    let report = pin_tools(&mut host, &mut WindowsServices, &layout, from)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(ExitCode::SUCCESS)
}

/// Runs `windows-host check-tools` and prints what the pins hold.
#[cfg(windows)]
fn windows_check_tools(
    host: &agentc_supervisor::host_runtime::windows::installer::WindowsHost,
    layout: &LayoutArgs,
) -> Result<ExitCode> {
    use agentc_supervisor::windows_installer::pin_tools::check_tools;
    let report = check_tools(host, &layout.layout())?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(ExitCode::SUCCESS)
}

/// Runs `windows-host uninstall`, prints its report and exits non-zero
/// unless nothing of the host is left.
#[cfg(windows)]
fn windows_uninstall(
    mut host: agentc_supervisor::host_runtime::windows::installer::WindowsHost,
    layout: &LayoutArgs,
) -> Result<ExitCode> {
    use agentc_supervisor::host_runtime::windows::installer::WindowsServices;
    use agentc_supervisor::windows_installer::uninstall::uninstall;
    let (layout, source) = (layout.layout(), host.source());
    layout.validate()?;
    let report = uninstall(&mut host, &mut WindowsServices, &layout, &source)?;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(report_code(report.clean()))
}

/// Success, or 1.
#[cfg(windows)]
fn report_code(ok: bool) -> ExitCode {
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// Serves contained launches on standard input and output until the input
/// ends.
#[cfg(windows)]
fn windows_runner(state_dir: &std::path::Path) -> Result<ExitCode> {
    use agentc_supervisor::host_runtime::windows::runner;
    let (input, output) = (std::io::stdin().lock(), std::io::stdout().lock());
    runner::serve(input, output, state_dir)?;
    Ok(ExitCode::SUCCESS)
}

/// Runs the reviewer's shim when `command` is that subcommand and returns
/// the status for the harness; `None` for every other subcommand.
#[cfg(windows)]
fn windows_candidate_shell(command: &Commands) -> Option<u32> {
    use agentc_supervisor::host_runtime::windows::candidate_shell::{BUSY_WAIT, Shim, run};
    let Commands::WindowsCandidateShell {
        pipe,
        temp,
        clone,
        wait_seconds,
        arguments,
    } = command
    else {
        return None;
    };
    // A harness's shell hands this program its streams only in the C
    // runtime's start-up table; without them the command's output is lost.
    agentc_supervisor::host_runtime::windows::crt_streams::adopt();
    let wait = wait_seconds.map_or(BUSY_WAIT, std::time::Duration::from_secs);
    let shim = Shim {
        pipe: pipe.clone(),
        temp: temp.clone(),
        clone: clone.clone(),
        wait,
    };
    Some(run(&shim, arguments))
}

/// Runs an implementer launch's shell prefix when `command` is that
/// subcommand and returns the status for the harness; `None` for every
/// other subcommand.
#[cfg(windows)]
fn windows_launch_shell(command: &Commands) -> Option<u32> {
    use agentc_supervisor::host_runtime::windows::launch_shell::{Local, run};
    let Commands::WindowsLaunchShell {
        shell,
        temp,
        clone,
        arguments,
    } = command
    else {
        return None;
    };
    agentc_supervisor::host_runtime::windows::crt_streams::adopt();
    let local = Local {
        shell: shell.clone(),
        temp: temp.clone(),
        clone: clone.clone(),
    };
    Some(run(&local, arguments))
}

/// Makes a launch's clone when `command` is that subcommand, printing the
/// commit it was made at, and returns its status; `None` for every other
/// subcommand.
#[cfg(windows)]
fn windows_launch_clone(command: &Commands) -> Option<i32> {
    use agentc_supervisor::host_runtime::windows::launch_clone::{Origin, Wanted, run};
    use agentc_supervisor::host_runtime::windows::pinned::Pinned;
    let Commands::WindowsLaunchClone {
        url,
        mirror,
        tools,
        tool_pins,
        branch,
        revision,
        name,
        email,
        dest,
    } = command
    else {
        return None;
    };
    let origin = Origin {
        url: url.clone(),
        name: name.clone(),
        email: email.clone(),
    };
    let pair = tools.clone().zip(tool_pins.clone());
    let wanted = Wanted {
        origin,
        mirror: mirror.clone(),
        tools: pair.map(|(tools, pins)| Pinned { tools, pins }),
        branch: branch.clone(),
        revision: revision.clone(),
        dest: dest.clone(),
    };
    Some(match run(&wanted) {
        Ok(base) => {
            println!("{base}");
            0
        }
        Err(error) => {
            eprintln!("agentc-supervisor: no clone was made: {error:#}");
            1
        }
    })
}

/// Makes a launch's coordinator call when `command` is that subcommand,
/// printing the host's answer, and returns its status; `None` for every
/// other subcommand.
#[cfg(windows)]
fn windows_launch_call(command: &Commands) -> Option<i32> {
    use agentc_supervisor::host_runtime::windows::launch_call::{Call, run};
    let Commands::WindowsLaunchCall { op, summary } = command else {
        return None;
    };
    // As for the hand-in: the harness's shell hands over its streams in
    // the C runtime's start-up table only.
    agentc_supervisor::host_runtime::windows::crt_streams::adopt();
    let said = Call::named(op, summary.as_deref()).and_then(|call| run(&call));
    Some(match said {
        Ok(said) => {
            println!("{said}");
            0
        }
        Err(error) => {
            eprintln!("agentc-supervisor: {error:#}");
            1
        }
    })
}

/// Runs an implementer launch's hand-in when `command` is that subcommand
/// and returns its status, 0 once the host recorded the submission;
/// `None` for every other subcommand.
#[cfg(windows)]
fn windows_launch_submit(command: &Commands) -> Option<u32> {
    use agentc_supervisor::host_runtime::windows::launch_submit::{Submit, run};
    let Commands::WindowsLaunchSubmit { checkout, input } = command else {
        return None;
    };
    // The harness's shell hands this program its streams only in the C
    // runtime's start-up table; without them nothing it prints arrives.
    agentc_supervisor::host_runtime::windows::crt_streams::adopt();
    let submit = Submit {
        checkout: checkout.clone(),
        input: input.clone(),
    };
    Some(match run(&submit) {
        Ok(said) => {
            println!("{said}");
            0
        }
        Err(error) => {
            eprintln!("agentc-supervisor: nothing was submitted: {error:#}");
            1
        }
    })
}

/// Runs the provider bridge when `command` is that subcommand and returns
/// the status of the command behind it; `None` for every other subcommand.
/// The egress pipe comes from the variable the runner set, never from an
/// argument, and a launch that was given none is refused.
#[cfg(windows)]
fn windows_provider_bridge(command: &Commands) -> Option<u32> {
    use agentc_supervisor::host_runtime::windows::provider_bridge::{
        BUSY_WAIT, Bridge, PIPE_VARIABLE, run,
    };
    let Commands::WindowsProviderBridge {
        socket,
        host,
        wait_seconds,
        stdin,
        directory,
        command,
    } = command
    else {
        return None;
    };
    let bridge = Bridge {
        stdin: stdin.clone(),
        directory: directory.clone(),
        socket: socket.clone(),
        pipe: std::env::var(PIPE_VARIABLE).unwrap_or_default(),
        host: host.clone(),
        wait: wait_seconds.map_or(BUSY_WAIT, std::time::Duration::from_secs),
    };
    Some(run(&bridge, command))
}

/// Judges a stand-in ledger. An empty or missing ledger is an error, not
/// a clean run: it shows nothing either way.
fn stand_in_judge(ledger: &std::path::Path, coordinator: bool) -> Result<ExitCode> {
    use agentc_supervisor::service::stand_in::{Ledger, judge, judge_coordinator};
    let events = Ledger::at(ledger).events();
    anyhow::ensure!(!events.is_empty(), "{} holds no event", ledger.display());
    let problems = match coordinator {
        true => judge_coordinator(&events),
        false => judge(&events),
    };
    Ok(report(&problems))
}

/// Prints preflight problems as JSON; non-zero exit when any exist.
fn report(problems: &[String]) -> ExitCode {
    let ok = problems.is_empty();
    println!("{}", serde_json::json!({"ok": ok, "problems": problems}));
    if ok {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

/// Runs or describes a launch.
fn launch_command(spec: &LaunchSpec, config: &config::Config, dry_run: bool) -> Result<ExitCode> {
    if dry_run {
        let command = sandbox::wrap(profile::command(spec, config), spec, config)?;
        println!(
            "{}",
            serde_json::to_string_pretty(&launch::describe(&command))?
        );
        return Ok(ExitCode::SUCCESS);
    }
    let code = run_reaped(spec, config)?;
    let mut outcome = serde_json::json!({"exit_code": code, "session_id": spec.session_id});
    if let Some(task) = &spec.task {
        outcome["task"] = task.as_str().into();
    }
    println!("{outcome}");
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

/// Runs a launch as the subreaper of its harness and kills whatever the
/// harness left running (R-P3b.5(b)) before the run is marked terminal, or
/// whatever a refused launch had already started.
fn run_reaped(spec: &LaunchSpec, config: &config::Config) -> Result<i32> {
    reaper::reaped(|cleanup| launch::run(spec, config, cleanup))
}

/// Runs a launch through `launch-root`; its exit code is the launch's.
#[cfg(target_os = "linux")]
fn launch_root(
    spec: &LaunchSpec,
    config_path: Option<&std::path::Path>,
    config: &config::Config,
) -> Result<ExitCode> {
    let code = agentc_supervisor::push_helper::launch_root(spec, config_path, config)?;
    Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)))
}

/// `launch-root` needs Linux account switching.
#[cfg(not(target_os = "linux"))]
fn launch_root(
    _spec: &LaunchSpec,
    _config_path: Option<&std::path::Path>,
    _config: &config::Config,
) -> Result<ExitCode> {
    anyhow::bail!("launch-root requires Linux")
}

/// Runs the live supervisor loop.
#[cfg(target_os = "linux")]
fn live_run(config: &config::Config, path: Option<&std::path::Path>, once: bool) -> Result<()> {
    agentc_supervisor::run_loop::live::run(config, path, once)
}

/// The live loop needs Linux account switching.
#[cfg(not(target_os = "linux"))]
fn live_run(_config: &config::Config, _path: Option<&std::path::Path>, _once: bool) -> Result<()> {
    anyhow::bail!("run requires Linux")
}

/// Sends the unsent cost rows once and prints the summary as JSON.
#[cfg(target_os = "linux")]
fn report_costs(config: &config::Config, path: Option<&std::path::Path>) -> Result<()> {
    let summary = agentc_supervisor::run_loop::live::report_once(config, path)?;
    println!(
        "{}",
        serde_json::json!({"accepted": summary.accepted, "duplicates": summary.duplicates,
                           "rejected": summary.rejected, "quarantined": summary.quarantined,
                           "pending": summary.pending})
    );
    Ok(())
}

/// Reporting uses the live loop's credential handling, which needs Linux.
#[cfg(not(target_os = "linux"))]
fn report_costs(_config: &config::Config, _path: Option<&std::path::Path>) -> Result<()> {
    anyhow::bail!("report-costs requires Linux")
}

#[cfg(all(test, windows))]
mod tests {
    use super::{Cli, Commands, HostCommand, InstallArgs};
    use agentc_supervisor::windows_installer::coordinator::Overrides;
    use clap::Parser;

    /// What `windows-host install` parses from `args`.
    fn install(args: &[&str]) -> Result<Box<InstallArgs>, clap::Error> {
        let argv = ["agentc-supervisor", "windows-host", "install"];
        let cli = Cli::try_parse_from(argv.iter().chain(args))?;
        let Commands::WindowsHost {
            command: HostCommand::Install(install),
        } = cli.command
        else {
            panic!("not an install");
        };
        Ok(install)
    }

    /// The coordinator overrides `windows-host install` parses from `args`.
    fn coordinator(args: &[&str]) -> Result<Overrides, clap::Error> {
        Ok(install(args)?.coordinator.overrides())
    }

    #[test]
    fn install_parses_each_provider_token_flag_alone_and_beside_no_coordinator() {
        let none = install(&[]).unwrap().overrides().provider;
        assert_eq!(none, Default::default());
        let implementer = ["--implementer-provider-token-source", r"C:\imp-token"];
        let given = install(&implementer).unwrap().overrides().provider;
        assert_eq!(given.implementer_source.as_deref(), Some(r"C:\imp-token"));
        assert_eq!(given.reviewer_source, None);
        let reviewer = ["--reviewer-provider-token-source", r"C:\rev-token"];
        let given = install(&reviewer).unwrap().overrides().provider;
        assert_eq!(given.reviewer_source.as_deref(), Some(r"C:\rev-token"));
        assert_eq!(given.implementer_source, None);
        let off = [&implementer[..], &reviewer[..], &["--no-coordinator"]].concat();
        let given = install(&off).unwrap().overrides();
        assert!(given.coordinator.off);
        assert_eq!(
            given.provider.implementer_source.as_deref(),
            Some(r"C:\imp-token")
        );
        assert_eq!(
            given.provider.reviewer_source.as_deref(),
            Some(r"C:\rev-token")
        );
        assert!(install(&["--implementer-provider-token-source"]).is_err());
    }

    #[test]
    fn install_parses_the_coordinator_flags_and_no_coordinator_takes_none_of_them() {
        let given = coordinator(&[
            "--coordinator-url",
            "https://coordinator.example.test",
            "--coordinator-cli-source",
            r"C:\cli.exe",
            "--coordinator-fixture",
            r"C:\fixture.exe",
            "--exit",
        ])
        .unwrap();
        assert_eq!(
            given.url.as_deref(),
            Some("https://coordinator.example.test")
        );
        assert_eq!(given.cli_source.as_deref(), Some(r"C:\cli.exe"));
        assert_eq!(given.fixture.unwrap(), [r"C:\fixture.exe", "--exit"]);
        assert!(coordinator(&["--no-coordinator"]).unwrap().off);
        let both = ["--no-coordinator", "--coordinator-project", "p"];
        assert!(coordinator(&both).is_err());
        let reviewer = coordinator(&["--reviewer-credential-source", r"C:\reviewer.toml"]);
        let reviewer = reviewer.unwrap().reviewer_credential_source;
        assert_eq!(reviewer.as_deref(), Some(r"C:\reviewer.toml"));
        let both = [
            "--no-coordinator",
            "--reviewer-credential-source",
            r"C:\reviewer.toml",
        ];
        assert!(coordinator(&both).is_err());
        // A fixture takes everything after it, so a second fixture flag is
        // part of the first command; `Inputs::validate` refuses the stand-in
        // and a coordinator together.
        let fixtures = ["--stand-in-fixture", "a", "--coordinator-fixture", "b"];
        assert!(coordinator(&fixtures).unwrap().fixture.is_none());
    }
}
