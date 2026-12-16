//! Which launches run candidate code, and whether a host can keep it away
//! from the launch's secrets (phase 5, step 5a).
//!
//! A reviewer builds and tests the implementer's candidate, so its command
//! tool runs hostile code. The answer depends on the host, the role, the
//! harness and, on Windows, the exact harness build: only a build whose
//! command paths were observed is known to send every command through the
//! prefix. Every answer that is not a supported isolation is a refusal with
//! its reason; there is no default that admits.
use crate::profile::{Harness, Role};

/// The hosts a launch can run on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Host {
    Linux,
    Windows,
}

/// How a launch's candidate commands are kept apart from it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Isolation {
    /// The launch's tools run no candidate code through a prefix.
    NotNeeded,
    /// The generated `candidate-shell` and an inner Bubblewrap (Linux).
    Bubblewrap,
    /// The shim, the launch's candidate pipe and a separate AppContainer
    /// launch per command (Windows).
    CandidateRunner,
}

/// A harness build with recorded command-path evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Recorded {
    pub version: &'static str,
    /// SHA-256 of the harness executable, lower-case hex.
    pub sha256: &'static str,
    /// Where the observation is written down.
    pub evidence: &'static str,
}

/// Native Claude Code builds whose Bash command was observed going through
/// the prefix into the candidate from inside a contained reviewer launch on
/// Windows. 2.1.325, whose form was seen only outside a launch, is not one.
pub const WINDOWS_CLAUDE: &[Recorded] = &[Recorded {
    version: "2.1.326",
    sha256: "44e85ac6d3e36b924a0d631d3f69c13a6907491115d71e97c8eb6160c82b2aed",
    evidence: "windows-host-design.md, Native Claude Code in a contained reviewer launch, 2026-11-17",
}];

/// POSIX shells with recorded evidence that they start and run inside an
/// AppContainer on Windows. A candidate whose shell is any other file is
/// not ready.
pub const WINDOWS_SHELLS: &[Recorded] = &[Recorded {
    version: "busybox-w32 FRP-6354-g5f09fb446 (BusyBox 1.39.0), 64-bit Unicode",
    sha256: "36b266923fc5765b42f5f981319f39568498fba60b53ccf26e8fc1e575e2a9a9",
    evidence: "windows-host-design.md, A POSIX shell that starts in an AppContainer, 2026-11-16",
}];

/// Native Git programs whose commit, bundle and clone were observed inside a
/// launch and in its runner on Windows. The program's own bytes are recorded
/// here; the libraries and helpers beside it are held by the host's tool
/// pins (`windows_installer::tool_pins`).
pub const WINDOWS_GIT: &[Recorded] = &[Recorded {
    version: "2.56.1.windows.2",
    sha256: "e7a4965b06aa75ac8f1ed6799e19567c30a268e4f12412e748d162c04414d0f0",
    evidence: "windows-host-design.md, Step 8d and Step 8g",
}];

/// The recorded Git whose program has the hash `sha256`, or why a program
/// with that hash may not be a launch's or the host's Git.
pub fn recorded_git(sha256: &str) -> Result<&'static Recorded, String> {
    let known = |git: &&Recorded| git.sha256.eq_ignore_ascii_case(sha256);
    WINDOWS_GIT.iter().find(known).ok_or_else(|| {
        format!("git.exe (SHA-256 {sha256}) is not a recorded build of Git for Windows")
    })
}

/// The recorded shell whose file has the hash `sha256`, or why a file with
/// that hash may not run candidate commands.
pub fn recorded_shell(sha256: &str) -> Result<&'static Recorded, String> {
    let known = |shell: &&Recorded| shell.sha256.eq_ignore_ascii_case(sha256);
    WINDOWS_SHELLS.iter().find(known).ok_or_else(|| {
        format!(
            "the candidate's shell (SHA-256 {sha256}) has no recorded evidence that it runs \
             in an AppContainer; only a recorded shell may run candidate commands"
        )
    })
}

/// Tools a reviewer may be offered on Windows: the file tools, which run no
/// code, and Bash, which reaches the prefix. The PowerShell tool bypasses
/// the prefix, so it and any other tool are refused.
pub const ROUTED_TOOLS: &[&str] = &["Read", "Glob", "Grep", "Bash"];

/// Tools an implementer may be offered on Windows: the reviewer's and the
/// two that change files. Its Bash commands are its own work and run in
/// its own boundary, through a prefix that keeps only the command; the
/// PowerShell tool has no such prefix, so it and any other tool are
/// refused.
pub const IMPLEMENTER_TOOLS: &[&str] = &["Read", "Edit", "Write", "Glob", "Grep", "Bash"];

/// Whether the launch's candidate runner answered its readiness check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Runner {
    Ready,
    Missing,
    Broken(String),
}

/// What a decision is made from. The build and the runner matter only on
/// Windows; `None` is a build nobody identified.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Facts<'a> {
    pub host: Host,
    pub role: Role,
    pub harness: Harness,
    pub build: Option<(&'a str, &'a str)>,
    pub tools: &'a [&'a str],
    pub runner: Runner,
}

/// The Linux refusal of a Codex reviewer, unchanged.
pub const LINUX_CODEX: &str = "Codex reviewer launches cannot isolate candidate code from \
     reviewer secrets (R-P3b.3); use a Claude reviewer";

/// How `facts`' launch isolates candidate code, or why it cannot launch.
pub fn decide(facts: &Facts<'_>) -> Result<Isolation, String> {
    if facts.role != Role::Reviewer {
        return implementer(facts);
    }
    match (facts.host, facts.harness) {
        (Host::Linux, Harness::Claude) => Ok(Isolation::Bubblewrap),
        (Host::Linux, Harness::Codex) => Err(LINUX_CODEX.into()),
        (Host::Windows, Harness::Codex) => Err(
            "Codex reviewer launches are refused on Windows: Codex has no command prefix, \
             so candidate code cannot be kept from reviewer secrets"
                .into(),
        ),
        (Host::Windows, Harness::Claude) => windows_claude(facts),
    }
}

/// An implementer runs no candidate code through a prefix, so it needs no
/// isolation. On Linux that is the whole answer. On Windows the harness
/// itself must still be one whose behaviour in a launch was observed: a
/// recorded Claude Code build offered only [`IMPLEMENTER_TOOLS`]. Anything
/// else is refused, since nothing is known about what it would run where.
fn implementer(facts: &Facts<'_>) -> Result<Isolation, String> {
    match (facts.host, facts.harness) {
        (Host::Linux, _) => Ok(Isolation::NotNeeded),
        (Host::Windows, Harness::Codex) => Err(
            "Codex implementer launches are refused on Windows: no Codex build has \
             recorded evidence in a launch there"
                .into(),
        ),
        (Host::Windows, Harness::Claude) => {
            let (version, sha256) = facts.build.ok_or(
                "the Claude Code build of this implementer launch is unknown; only a \
                 recorded build may run on Windows",
            )?;
            recorded(version, sha256)?;
            offered(facts.tools, IMPLEMENTER_TOOLS, IMPLEMENTER)?;
            Ok(Isolation::NotNeeded)
        }
    }
}

/// A Claude reviewer on Windows: a recorded build, only routed tools and a
/// ready candidate runner, each checked in turn.
fn windows_claude(facts: &Facts<'_>) -> Result<Isolation, String> {
    let (version, sha256) = facts.build.ok_or(
        "the Claude Code build of this reviewer launch is unknown, so its command paths \
         are not known to reach the candidate runner",
    )?;
    recorded(version, sha256)?;
    offered(facts.tools, ROUTED_TOOLS, REVIEWER)?;
    match &facts.runner {
        Runner::Ready => Ok(Isolation::CandidateRunner),
        Runner::Missing => Err("the candidate runner is missing; the reviewer is refused".into()),
        Runner::Broken(why) => Err(format!(
            "the candidate runner is broken ({why}); the reviewer is refused"
        )),
    }
}

/// Ok when `version` with `sha256` has recorded evidence on Windows.
fn recorded(version: &str, sha256: &str) -> Result<(), String> {
    let known = WINDOWS_CLAUDE
        .iter()
        .any(|r| r.version == version && r.sha256.eq_ignore_ascii_case(sha256));
    known.then_some(()).ok_or_else(|| {
        format!(
            "Claude Code {version} (SHA-256 {sha256}) has no recorded command-path evidence \
             on Windows; only a recorded build may run there"
        )
    })
}

/// The recorded Windows build whose executable has the hash `sha256`.
/// A launch's build is named from its file and never by running it.
pub fn recorded_claude(sha256: &str) -> Option<&'static Recorded> {
    let known = |build: &&Recorded| build.sha256.eq_ignore_ascii_case(sha256);
    WINDOWS_CLAUDE.iter().find(known)
}

/// Who a reviewer's refused tools are named for, and why.
const REVIEWER: (&str, &str) = ("the reviewer", "outside the candidate runner");
/// Who an implementer's refused tools are named for, and why.
const IMPLEMENTER: (&str, &str) = ("the implementer", "which no recorded prefix covers");

/// Ok when every tool `who` would be offered is among `allowed`: for a
/// reviewer the ones whose code reaches the prefix or that run no code.
fn offered(tools: &[&str], allowed: &[&str], who: (&str, &str)) -> Result<(), String> {
    let other: Vec<&str> = (tools.iter().copied())
        .filter(|tool| !allowed.contains(tool))
        .collect();
    other
        .is_empty()
        .then_some(())
        .ok_or_else(|| format!("{} would be offered {} {}", who.0, other.join(", "), who.1))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "44e85ac6d3e36b924a0d631d3f69c13a6907491115d71e97c8eb6160c82b2aed";
    /// 2.1.325, whose form was observed only outside a launch.
    const UNCONTAINED: &str = "87e0cb6ae0f4775da388cd3043f4d8097ef961dcddbf55fe90bc61ffc3f57a30";

    /// A ready Windows Claude reviewer of the recorded build.
    fn windows() -> Facts<'static> {
        Facts {
            host: Host::Windows,
            role: Role::Reviewer,
            harness: Harness::Claude,
            build: Some(("2.1.326", SHA)),
            tools: ROUTED_TOOLS,
            runner: Runner::Ready,
        }
    }

    #[test]
    fn linux_answers_are_unchanged_whatever_the_build_or_runner() {
        for (build, runner) in [(None, Runner::Missing), (Some(("9", "x")), Runner::Ready)] {
            let facts = |harness| Facts {
                host: Host::Linux,
                harness,
                build,
                runner: runner.clone(),
                ..windows()
            };
            assert_eq!(decide(&facts(Harness::Claude)), Ok(Isolation::Bubblewrap));
            assert_eq!(decide(&facts(Harness::Codex)), Err(LINUX_CODEX.into()));
        }
    }

    #[test]
    fn a_linux_implementer_needs_no_candidate_isolation_whatever_its_build() {
        for harness in [Harness::Claude, Harness::Codex] {
            let facts = Facts {
                host: Host::Linux,
                harness,
                role: Role::Implementer,
                build: None,
                runner: Runner::Missing,
                ..windows()
            };
            assert_eq!(decide(&facts), Ok(Isolation::NotNeeded));
        }
    }

    /// A Windows implementer of the recorded build, with no candidate.
    fn implementer() -> Facts<'static> {
        Facts {
            role: Role::Implementer,
            tools: IMPLEMENTER_TOOLS,
            runner: Runner::Missing,
            ..windows()
        }
    }

    #[test]
    fn a_windows_implementer_is_admitted_only_as_a_recorded_claude_build() {
        assert_eq!(decide(&implementer()), Ok(Isolation::NotNeeded));
        let unknown = Facts {
            build: None,
            ..implementer()
        };
        assert!(decide(&unknown).unwrap_err().contains("unknown"));
        let other = Facts {
            build: Some(("2.1.325", UNCONTAINED)),
            ..implementer()
        };
        assert!(decide(&other).unwrap_err().contains("no recorded"));
        let codex = Facts {
            harness: Harness::Codex,
            ..implementer()
        };
        assert!(decide(&codex).unwrap_err().contains("Codex implementer"));
    }

    #[test]
    fn a_windows_implementer_is_refused_a_tool_with_no_prefix() {
        let tools = ["Read", "Bash", "PowerShell", "WebFetch"];
        let facts = Facts {
            tools: &tools,
            ..implementer()
        };
        let refused = decide(&facts).unwrap_err();
        assert!(
            refused.contains("the implementer would be offered PowerShell, WebFetch"),
            "{refused}"
        );
    }

    #[test]
    fn a_recorded_build_is_named_from_its_hash_alone() {
        assert_eq!(
            recorded_claude(&SHA.to_uppercase()).map(|r| r.version),
            Some("2.1.326")
        );
        assert!(recorded_claude(UNCONTAINED).is_none());
    }

    #[test]
    fn a_recorded_windows_claude_reviewer_with_a_ready_runner_is_admitted() {
        assert_eq!(decide(&windows()), Ok(Isolation::CandidateRunner));
        let upper = Facts {
            build: Some((
                "2.1.326",
                "44E85AC6D3E36B924A0D631D3F69C13A6907491115D71E97C8EB6160C82B2AED",
            )),
            ..windows()
        };
        assert_eq!(decide(&upper), Ok(Isolation::CandidateRunner));
    }

    #[test]
    fn every_other_windows_reviewer_is_refused_with_its_reason() {
        let cases: [(Facts<'_>, &str); 7] = [
            (
                Facts {
                    harness: Harness::Codex,
                    ..windows()
                },
                "no command prefix",
            ),
            (
                Facts {
                    build: None,
                    ..windows()
                },
                "build of this reviewer launch is unknown",
            ),
            (
                Facts {
                    build: Some(("2.1.325", UNCONTAINED)),
                    ..windows()
                },
                "2.1.325",
            ),
            (
                Facts {
                    build: Some(("2.1.326", "00")),
                    ..windows()
                },
                "no recorded",
            ),
            (
                Facts {
                    tools: &["Read", "Bash", "PowerShell"],
                    ..windows()
                },
                "PowerShell",
            ),
            (
                Facts {
                    runner: Runner::Missing,
                    ..windows()
                },
                "missing",
            ),
            (
                Facts {
                    runner: Runner::Broken("no pipe".into()),
                    ..windows()
                },
                "no pipe",
            ),
        ];
        for (facts, reason) in cases {
            let refusal = decide(&facts).unwrap_err();
            assert!(refusal.contains(reason), "{refusal}");
        }
    }

    #[test]
    fn only_a_recorded_shell_may_run_candidate_commands() {
        let pinned = WINDOWS_SHELLS[0].sha256;
        assert!(recorded_shell(pinned).is_ok());
        assert!(recorded_shell(&pinned.to_uppercase()).is_ok());
        let refusal = recorded_shell(SHA).unwrap_err();
        assert!(refusal.contains(SHA) && refusal.contains("no recorded evidence"));
    }

    #[test]
    fn the_reviewer_allowlist_offers_only_routed_tools() {
        let tools = crate::role_settings::tools(Role::Reviewer);
        assert_eq!(tools, ROUTED_TOOLS);
        assert_eq!(offered(&tools, ROUTED_TOOLS, REVIEWER), Ok(()));
    }

    #[test]
    fn the_implementer_allowlist_offers_only_the_recorded_tools() {
        let tools = crate::role_settings::tools(Role::Implementer);
        assert_eq!(tools, IMPLEMENTER_TOOLS);
    }
}
