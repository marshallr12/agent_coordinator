//! `windows-host pin-tools` and `check-tools` (phase 8, step 8g): puts the
//! owner's tools in the program directory, gives them to the administrators
//! and records them ([`super::tool_pins`]).
//!
//! The owner assembles a directory holding `claude.exe`, the shell as
//! `sh.exe` and `bash.exe`, and Git below `git`, with `git\bin\git.exe`.
//! Each of these must be a build the repository records
//! ([`crate::candidate::capability`]): another version is refused before
//! anything is copied. This program's own copy is always the running one,
//! never the owner's. A directory that also holds the toolchain
//! ([`super::toolchain`]) is taken only with all of its parts, each a
//! recorded build, and gets Cargo's configuration from here.
//!
//! The old pins go first and the new ones come last, so a run that stops
//! half way leaves a tree no launch is admitted with.
use super::access::{ADMINISTRATORS, AccessList, FULL, READ_EXECUTE, SYSTEM, USERS};
use super::control::{RunState, Services};
use super::install::Machine;
use super::model::{Layout, Role};
use super::observed::PathState;
use super::provider_token::RESTRICTED_PACKAGES;
use super::tool_pins::{self, Pins, Trusted};
use super::toolchain;
use crate::candidate::capability::{self, Recorded};
use anyhow::{Context, Result, anyhow, ensure};
use serde::Serialize;

/// This program's name in the tool tree.
const PROGRAM: &str = "agentc-supervisor.exe";
/// The Git program's place in the tool tree.
pub const GIT: &str = r"git\bin\git.exe";
/// The programs that must be recorded builds, and whether a tree may do
/// without one: a host that runs no provider harness needs no harness.
const RECORDED: [(&str, bool); 4] = [
    ("claude.exe", true),
    ("sh.exe", false),
    ("bash.exe", false),
    (GIT, false),
];

/// What `pin-tools` did, or `check-tools` found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PinReport {
    /// The tool tree.
    pub tools: String,
    /// How many files its pins name.
    pub files: usize,
    /// Each recorded program with the version its bytes are.
    pub builds: Vec<String>,
}

impl Layout {
    /// The pinned tool tree.
    pub fn tools(&self) -> String {
        self.program(tool_pins::TOOLS)
    }

    /// The tool tree's pins.
    pub fn tool_pins(&self) -> String {
        self.program(tool_pins::PINS)
    }
}

/// The access list of everything in the tool tree: the system and the
/// administrators control it; accounts and launches read and run it.
pub fn tools_access() -> AccessList {
    AccessList::directory(&[
        (SYSTEM, FULL),
        (ADMINISTRATORS, FULL),
        (USERS, READ_EXECUTE),
        (RESTRICTED_PACKAGES, READ_EXECUTE),
    ])
}

/// The recorded build of the tool `name` with the hash `sha256`, or why
/// that file may not be one of the tools.
fn recorded(name: &str, sha256: &str) -> Result<&'static Recorded> {
    match name {
        "claude.exe" => capability::recorded_claude(sha256).with_context(|| {
            format!("claude.exe (SHA-256 {sha256}) is not a recorded build of Claude Code")
        }),
        GIT => capability::recorded_git(sha256).map_err(|why| anyhow!(why)),
        _ => capability::recorded_shell(sha256).map_err(|why| anyhow!("{name}: {why}")),
    }
}

/// The recorded builds in the tree at `tools`, as `name version`. A program
/// that is missing, unless the tree may do without it, or is another build
/// refuses the tree.
pub fn builds(host: &dyn Machine, tools: &str) -> Result<Vec<String>> {
    let mut found = Vec::new();
    for (name, optional) in RECORDED {
        match host.sha256(&format!(r"{tools}\{name}"))? {
            Some(sha256) => {
                let build = recorded(name, &sha256)?;
                found.push(format!("{name} {}", build.version));
            }
            None => ensure!(optional, "{tools} has no {name}"),
        }
    }
    found.extend(toolchain_builds(host, tools)?);
    Ok(found)
}

/// Whether the tree at `tools` has a toolchain: every one of its parts, or
/// none. Some of them alone refuse the tree.
fn has_toolchain(host: &dyn Machine, tools: &str) -> Result<bool> {
    let mut missing = Vec::new();
    for part in toolchain::PARTS {
        let found = host.path(&format!(r"{tools}\{part}"))?;
        if !matches!(found, PathState::Directory { .. }) {
            missing.push(part);
        }
    }
    let none = missing.len() == toolchain::PARTS.len();
    ensure!(
        none || missing.is_empty(),
        "{tools} has only a part of the toolchain: there is no {}",
        missing.join(", ")
    );
    Ok(!none)
}

/// The recorded builds of the toolchain in the tree at `tools`, as
/// `name version`; none without a toolchain. Another build refuses the tree.
fn toolchain_builds(host: &dyn Machine, tools: &str) -> Result<Vec<String>> {
    let mut found = Vec::new();
    if !has_toolchain(host, tools)? {
        return Ok(found);
    }
    let telemetry = host.path(&format!(r"{tools}\{}", toolchain::TELEMETRY))?;
    ensure!(
        matches!(telemetry, PathState::Missing),
        "{tools} has {}, the compiler's telemetry program; leave it out",
        toolchain::TELEMETRY
    );
    for (name, build) in toolchain::RECORDED {
        let sha256 = host.sha256(&format!(r"{tools}\{name}"))?;
        let sha256 = sha256.with_context(|| format!("{tools} has no {name}"))?;
        ensure!(
            sha256.eq_ignore_ascii_case(build.sha256),
            "{name} (SHA-256 {sha256}) is not the recorded build {}",
            build.version
        );
        found.push(format!("{name} {}", build.version));
    }
    Ok(found)
}

/// Gives the tree at `tools`, when it has a toolchain, the Cargo home every
/// launch reads. The owner's directory must not bring one.
fn write_cargo_home(host: &mut dyn Machine, tools: &str) -> Result<()> {
    if !has_toolchain(host, tools)? {
        return Ok(());
    }
    let home = format!(r"{tools}\{}", toolchain::CARGO_HOME);
    host.make_directory(&home)?;
    host.write(&format!(r"{home}\config.toml"), toolchain::CARGO_CONFIG)
}

/// Puts the tools in the owner's directory `source` in the program
/// directory of the host laid out as `layout`, with a copy of `program`,
/// this one, and pins the result.
pub fn pin_tools(
    host: &mut dyn Machine,
    services: &mut dyn Services,
    layout: &Layout,
    (source, program): (&str, &str),
) -> Result<PinReport> {
    ready(host, services, layout)?;
    builds(&*host, source)?;
    let brought = host.path(&format!(r"{source}\{}", toolchain::CARGO_HOME))?;
    ensure!(
        matches!(brought, PathState::Missing),
        "{source} has a {} directory; pin-tools makes that one",
        toolchain::CARGO_HOME
    );
    let tools = layout.tools();
    host.remove(&layout.tool_pins())?;
    let left = host.remove_tree(&tools)?;
    nothing_left(&left, "the old tools are still there")?;
    copy_tree(host, source, &tools)?;
    host.copy(program, &format!(r"{tools}\{PROGRAM}"))?;
    write_cargo_home(host, &tools)?;
    let left = host.secure_tree(&tools, &tools_access())?;
    nothing_left(&left, "the tools could not be secured")?;
    let pins = tool_pins::record(&*host, &tools, &Trusted::administrators())?;
    host.write(&layout.tool_pins(), &pins.text()?)?;
    report(&*host, layout, &pins)
}

/// Fails with `what` and the entries in `left` unless there are none.
fn nothing_left(left: &[String], what: &str) -> Result<()> {
    ensure!(left.is_empty(), "{what}: {}", left.join("; "));
    Ok(())
}

/// Fails unless the tools of the host laid out as `layout` can be pinned
/// now: this session is elevated, the host is installed, and the services
/// that use the tools are stopped.
fn ready(host: &dyn Machine, services: &mut dyn Services, layout: &Layout) -> Result<()> {
    layout.validate()?;
    ensure!(
        host.elevated()?,
        "pinning the tools needs an elevated session"
    );
    let installed = host.path(&layout.program_dir)?;
    ensure!(
        matches!(installed, PathState::Directory { .. }),
        "{} is not an installed host's program directory; run windows-host install first",
        layout.program_dir
    );
    stopped(services, layout)
}

/// Holds the installed tools to their pins and to the recorded builds.
pub fn check_tools(host: &dyn Machine, layout: &Layout) -> Result<PinReport> {
    let path = layout.tool_pins();
    let text = host.text(&path)?;
    let text = text.with_context(|| format!("the tools are not pinned: there is no {path}"))?;
    let pins = Pins::parse(&text)?;
    tool_pins::check(host, &layout.tools(), &pins, &Trusted::administrators())?;
    report(host, layout, &pins)
}

/// The report of a pinned tree.
fn report(host: &dyn Machine, layout: &Layout, pins: &Pins) -> Result<PinReport> {
    let tools = layout.tools();
    Ok(PinReport {
        builds: builds(host, &tools)?,
        files: pins.files.len(),
        tools,
    })
}

/// Refuses while a service that uses the tools runs: a launch could hold a
/// tool open, or start one that is half copied.
fn stopped(services: &mut dyn Services, layout: &Layout) -> Result<()> {
    for role in Role::RUNNERS.into_iter().chain([Role::Supervisor]) {
        let name = layout.service(role);
        let state = services.state(&name)?;
        let idle = matches!(state, RunState::Stopped { .. } | RunState::Missing);
        ensure!(idle, "{name} is running; stop the services first");
    }
    Ok(())
}

/// Copies the tree at `from` to `to`, which does not exist. A link in it is
/// refused: what it points to was not looked at.
fn copy_tree(host: &mut dyn Machine, from: &str, to: &str) -> Result<()> {
    match host.path(from)? {
        PathState::Directory { .. } => {
            host.make_directory(to)?;
            for name in host.entries(from)? {
                copy_tree(host, &format!(r"{from}\{name}"), &format!(r"{to}\{name}"))?;
            }
            Ok(())
        }
        PathState::File { .. } => host.copy(from, to),
        PathState::Link => Err(anyhow!("{from} is a link")),
        PathState::Missing => Err(anyhow!("{from} does not exist")),
    }
}

#[cfg(test)]
mod tests {
    use super::super::fake::{FakeHost, FakeServices};
    use super::super::install::Host as _;
    use super::*;

    const SOURCE: &str = r"D:\owner-tools";
    const RUNNING: &str = r"D:\build\agentc-supervisor.exe";

    /// A plain directory or file of the administrators'.
    fn plain(directory: bool) -> PathState {
        let (owner, access) = (ADMINISTRATORS.to_owned(), tools_access());
        match directory {
            true => PathState::Directory { owner, access },
            false => PathState::File { owner, access },
        }
    }

    /// Adds the file `path` with `digest` to `host`.
    fn file(host: &mut FakeHost, path: &str, digest: &str) {
        host.paths.insert(path.to_owned(), plain(false));
        host.digests.insert(path.to_owned(), digest.to_owned());
    }

    /// An installed host's directories and the owner's tools, all recorded.
    fn host() -> FakeHost {
        let mut host = FakeHost::clean();
        let layout = Layout::default();
        let git = format!(r"{SOURCE}\git");
        let bin = format!(r"{git}\bin");
        for path in [
            r"C:\",
            r"C:\Program Files",
            &layout.program_dir,
            SOURCE,
            &git,
            &bin,
        ] {
            host.paths.insert(path.to_owned(), plain(true));
        }
        let shell = capability::WINDOWS_SHELLS[0].sha256;
        for name in ["sh.exe", "bash.exe"] {
            file(&mut host, &format!(r"{SOURCE}\{name}"), shell);
        }
        let git = capability::WINDOWS_GIT[0].sha256;
        file(&mut host, &format!(r"{SOURCE}\{GIT}"), git);
        file(&mut host, RUNNING, "0f");
        host
    }

    /// Pins `host`'s tools with its services stopped.
    fn pin(host: &mut FakeHost) -> Result<PinReport> {
        let layout = Layout::default();
        let mut services = FakeServices::of(host, &layout);
        pin_tools(host, &mut services, &layout, (SOURCE, RUNNING))
    }

    #[test]
    fn the_owners_recorded_tools_are_copied_pinned_and_checked() {
        let mut host = host();
        let report = pin(&mut host).unwrap();
        assert_eq!(report.files, 4, "three tools and this program: {report:?}");
        assert!(
            report.builds.iter().any(|b| b.starts_with(GIT)),
            "{report:?}"
        );
        let layout = Layout::default();
        assert_eq!(check_tools(&host, &layout).unwrap(), report);
        let copy = format!(r"{}\{PROGRAM}", layout.tools());
        assert_eq!(host.digests[&copy], "0f", "the running program's copy");
        assert_eq!(pin(&mut host).unwrap(), report, "a second run");
    }

    #[test]
    fn another_version_or_a_missing_tool_is_refused_before_anything_is_copied() {
        for name in ["sh.exe", "claude.exe", GIT] {
            let mut host = host();
            file(&mut host, &format!(r"{SOURCE}\{name}"), "ab");
            let before = host.clone();
            assert!(pin(&mut host).is_err(), "{name} of another build was taken");
            assert_eq!(host, before);
        }
        let mut host = host();
        host.digests.remove(&format!(r"{SOURCE}\{GIT}"));
        let refused = pin(&mut host).unwrap_err().to_string();
        assert!(refused.contains("has no git"), "{refused}");
    }

    /// Adds the toolchain's parts to the owner's tools on `host`.
    fn bring_toolchain(host: &mut FakeHost) {
        for part in toolchain::PARTS {
            host.paths.insert(format!(r"{SOURCE}\{part}"), plain(true));
        }
        for (name, build) in toolchain::RECORDED {
            let path = format!(r"{SOURCE}\{name}");
            let mut above = path.rsplit_once('\\').unwrap().0;
            while above != SOURCE {
                host.paths.insert(above.to_owned(), plain(true));
                above = above.rsplit_once('\\').unwrap().0;
            }
            file(host, &path, build.sha256);
        }
    }

    #[test]
    fn a_whole_toolchain_is_pinned_with_the_cargo_home_made_here() {
        let mut host = host();
        bring_toolchain(&mut host);
        let report = pin(&mut host).unwrap();
        assert_eq!(report.files, 4 + 5 + 1, "{report:?}");
        assert!(report.builds.contains(&r"rust\bin\cargo.exe 1.99.1".into()));
        let config = format!(r"{}\cargo\config.toml", Layout::default().tools());
        assert_eq!(
            host.text(&config).unwrap().as_deref(),
            Some(toolchain::CARGO_CONFIG)
        );
    }

    #[test]
    fn a_part_of_a_toolchain_another_build_or_an_owners_cargo_home_is_refused() {
        let refused = |change: &dyn Fn(&mut FakeHost)| {
            let mut host = host();
            bring_toolchain(&mut host);
            change(&mut host);
            let before = host.clone();
            let why = pin(&mut host).unwrap_err().to_string();
            assert_eq!(host, before, "something was copied: {why}");
            why
        };
        let vendor = format!(r"{SOURCE}\vendor");
        let part = refused(&|host| drop(host.paths.remove(&vendor)));
        assert!(part.contains("there is no vendor"), "{part}");
        let other = refused(&|host| file(host, &format!(r"{SOURCE}\msvc\bin\cl.exe"), "ab"));
        assert!(other.contains("not the recorded build"), "{other}");
        let telemetry = format!(r"{SOURCE}\{}", toolchain::TELEMETRY);
        let sends = refused(&|host| file(host, &telemetry, "ab"));
        assert!(sends.contains("telemetry program"), "{sends}");
        let home = format!(r"{SOURCE}\cargo");
        let brought = refused(&|host| drop(host.paths.insert(home.clone(), plain(true))));
        assert!(brought.contains("pin-tools makes that one"), "{brought}");
    }

    #[test]
    fn a_tool_changed_after_it_was_pinned_is_refused() {
        let mut host = host();
        pin(&mut host).unwrap();
        let layout = Layout::default();
        let git = format!(r"{}\{GIT}", layout.tools());
        host.digests.insert(git, "ab".into());
        let refused = check_tools(&host, &layout).unwrap_err().to_string();
        assert!(refused.contains("is not the pinned build"), "{refused}");
    }

    #[test]
    fn a_run_that_stops_half_way_leaves_no_pins() {
        let mut host = host();
        pin(&mut host).unwrap();
        host.stuck = vec![format!(r"{}\sh.exe", Layout::default().tools())];
        assert!(pin(&mut host).is_err());
        let refused = check_tools(&host, &Layout::default()).unwrap_err();
        assert!(refused.to_string().contains("not pinned"), "{refused}");
    }

    #[test]
    fn a_host_that_is_not_installed_or_a_session_that_is_not_elevated_is_refused() {
        let mut bare = host();
        bare.paths.remove(&Layout::default().program_dir);
        assert!(
            pin(&mut bare)
                .unwrap_err()
                .to_string()
                .contains("install first")
        );
        let mut plain = host();
        plain.elevated = false;
        assert!(
            pin(&mut plain)
                .unwrap_err()
                .to_string()
                .contains("elevated")
        );
    }
}
