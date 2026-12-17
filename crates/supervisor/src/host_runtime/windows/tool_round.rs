//! The installed supervisor's tool round (phase 8, step 8g), run once
//! instead of taking work. What it shows and how it is judged is
//! [`crate::service::tool_probe`]'s.
//!
//! Each launch goes through the production path: [`RemoteHost`] prepares it
//! with the production planner, which holds the tools to their pins and
//! takes the commit into the mirror, and its runner makes the clone and
//! looks at it again before the start. [`Probing`] wraps that planner and
//! changes two things: the command is the fixture's, and the launch runs no
//! harness, so its runner adds no provider credential.
//!
//! With `build = true` the launches build and test the workspace
//! ([`crate::service::build_probe`], step 8i): the fixture then runs each
//! command through the launch's own shell prefix, as the harness does.
use super::harness::{Harnessed, Reviewed, SHELL};
use super::harness_launches;
use super::launch_clone::At;
use super::launch_submit::BASE_REF;
use super::launcher::{LaunchSpec, Staged};
use super::probe_round::{claim_evidence, size_at, write_evidence};
use super::process::Command;
use super::remote::{Link, RemoteHost};
use super::{Planner, candidate};
use crate::config::Config;
use crate::host_runtime::{HostRuntime, Observation};
use crate::run_loop::{Launch, Suggestion};
use crate::service::build_probe;
use crate::service::probe::expect::{self, Check};
use crate::service::probe::{self, Side};
use crate::service::supervisor::SupervisorSettings;
use crate::service::tool_probe::{self, Expected, Outcome, ToolProbeSettings};
use crate::windows_installer::toolchain::Toolchain;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// The evidence's form.
const SCHEMA: &str = "agentc-tool-probe/1";
/// How often the round looks for a file or a launch's end.
const POLL: Duration = Duration::from_millis(250);
/// The longest output the round reads from a launch.
const OUTPUT_LIMIT: usize = 256 * 1024;
/// The same for a round that builds. As hexadecimal text it is half of the
/// longest answer a runner may give.
const BUILD_OUTPUT_LIMIT: usize = 4 * 1024 * 1024;

/// The name of the settings staged for a launch among its targets.
const LAUNCH_SETTINGS: &str = "seed_launch_settings";

/// The production planner with the fixture as its launches' command.
struct Probing {
    inner: Harnessed,
    /// The fixture program and the mirror and targets it is told.
    fixture: PathBuf,
    mirror: PathBuf,
    targets: BTreeMap<String, PathBuf>,
    /// Whether the launches build the workspace.
    build: bool,
}

/// What a launch builds from, by the name in its rows: the toolchain's
/// files and one vendored crate's. Empty without a toolchain in `tools`.
fn built_from(tools: &Path) -> BTreeMap<String, PathBuf> {
    let Some(toolchain) = Toolchain::in_tools(tools) else {
        return BTreeMap::new();
    };
    let named = toolchain.landmarks();
    let mut files: BTreeMap<String, PathBuf> =
        named.map(|(label, path)| (label.to_owned(), path)).into();
    let vendored = std::fs::read_dir(toolchain.vendor());
    let crates = vendored.into_iter().flatten().flatten();
    if let Some(first) = crates.map(|entry| entry.path()).min() {
        files.insert("dependency".to_owned(), first.join("Cargo.toml"));
    }
    files
}

impl Probing {
    /// Every file `launch` tries to change: the round's, and what was
    /// staged for this launch, which its settings come from.
    fn targets(&self, launch: &Launch) -> BTreeMap<String, PathBuf> {
        let mut targets = self.targets.clone();
        let control = self.inner.control_of(launch);
        let settings = control.join(Staged::RoleSettings.name());
        targets.insert(LAUNCH_SETTINGS.to_owned(), settings);
        if self.build {
            targets.extend(built_from(self.fixture.parent().unwrap_or(&self.fixture)));
        }
        if self.build && self.inner.role() == super::broker::Role::Reviewer {
            let source = self.inner.clone_of(launch).join("Cargo.toml");
            targets.insert(build_probe::SOURCE.to_owned(), source);
        }
        targets
    }

    /// The fixture's command line that looks at the launch's clone.
    fn looking(&self, launch: &Launch) -> Vec<String> {
        let mut argv = vec![text(&self.fixture), "workspace".to_owned()];
        argv.push(text(&self.inner.clone_of(launch)));
        argv.push(text(&self.mirror));
        let targets = self.targets(launch);
        let named = targets.iter();
        argv.extend(named.map(|(label, path)| format!("{label}={}", text(path))));
        argv
    }

    /// The fixture's command line that runs every step of the build through
    /// the launch's shell prefix.
    fn building(&self, launch: &Launch) -> Result<Vec<String>> {
        let (prefix, temp) = self.inner.prefix_of(launch);
        let shell = self.fixture.with_file_name(SHELL);
        let mut argv = vec![text(&self.fixture), "commands".to_owned()];
        argv.extend([text(&shell), text(&prefix)]);
        for step in build_probe::steps(&self.fixture, &self.targets(launch)) {
            let argument = build_probe::argument(&step.command, &text(&temp));
            let argument = argument.context("the launch's temp is not a plain path")?;
            argv.extend([step.label.to_owned(), argument]);
        }
        Ok(argv)
    }
}

/// `path` as text.
fn text(path: &Path) -> String {
    path.display().to_string()
}

impl Planner for Probing {
    /// The production plan with the fixture's command line.
    fn plan(&self, launch: &Launch) -> Result<(LaunchSpec, Command)> {
        let (spec, mut command) = self.inner.plan(launch)?;
        command.argv = match self.build {
            true => self.building(launch)?,
            false => self.looking(launch),
        };
        Ok((spec, command))
    }

    fn role(&self) -> super::broker::Role {
        self.inner.role()
    }

    fn candidate(&self, launch: &Launch) -> Result<Option<candidate::CandidateSpec>> {
        self.inner.candidate(launch)
    }

    fn admit(&self, launch: &Launch) -> Result<()> {
        self.inner.admit(launch)
    }

    fn staged(&self, launch: &Launch) -> Result<Vec<(Staged, String)>> {
        self.inner.staged(launch)
    }

    fn clone_at(&self, launch: &Launch) -> Result<Option<At>> {
        self.inner.clone_at(launch)
    }
}

/// One launch of the round: its planner's side, its host and itself.
struct Subject<L: Link> {
    side: Side,
    host: RemoteHost<Probing, L>,
    launch: Launch,
    clone: PathBuf,
    targets: BTreeMap<String, PathBuf>,
}

/// A round of `settings` for the repository at `remote`.
pub struct ToolRound<'a> {
    settings: &'a SupervisorSettings,
    remote: &'a str,
    /// The program the tools' copy must be: this one, unless a test says
    /// otherwise.
    program: Option<PathBuf>,
}

impl<'a> ToolRound<'a> {
    /// A round as `[windows_supervisor.tool_probe]` says.
    pub fn new(settings: &'a SupervisorSettings, remote: &'a str) -> Self {
        Self {
            settings,
            remote,
            program: None,
        }
    }

    /// This round, for tools whose supervisor program is `program` and not
    /// the running one. Only a test's process is another program.
    pub fn as_program(mut self, program: &Path) -> Self {
        self.program = Some(program.to_owned());
        self
    }

    /// The round's own settings.
    fn probe(&self) -> &ToolProbeSettings {
        &self.settings.tool_probe
    }

    /// Runs every launch of the round, each at the link `link` gives for
    /// its side, and returns the evidence.
    pub fn run<L: Link>(&self, mut link: impl FnMut(Side) -> Result<L>) -> Value {
        let started_at = crate::shadow::now_ms();
        let standing = self.standing(&mut link);
        let sides = self.probe().sides();
        let launches: Vec<Value> = sides
            .into_iter()
            .map(|side| match link(side) {
                Ok(link) => self.launched(self.subject(side, link), &standing),
                Err(error) => json!({"role": side.name(), "passed": false,
                                     "detail": format!("{error:#}")}),
            })
            .collect();
        let passed = launches.iter().all(|launch| launch["passed"] == true);
        json!({"schema": SCHEMA, "started_at_ms": started_at,
               "ended_at_ms": crate::shadow::now_ms(),
               "expect_refusal": self.probe().expect_refusal,
               "launches": launches, "passed": passed})
    }

    /// The protected files that exist, by name: each is looked for by this
    /// service and then by the runners, since no one account reads all.
    fn standing<L: Link>(&self, link: &mut impl FnMut(Side) -> Result<L>) -> Vec<String> {
        let sides = [Side::Implementer, Side::Reviewer];
        let mut links: Vec<L> = sides.into_iter().filter_map(|s| link(s).ok()).collect();
        let mut found = self.protected();
        found.retain(|_, path| {
            let mut runners = links.iter_mut();
            path.is_file() || runners.any(|link| size_at(link, path).is_ok())
        });
        found.into_keys().collect()
    }

    /// The launch on `side` with its production planner.
    fn subject<L: Link>(&self, side: Side, link: L) -> Subject<L> {
        let task = format!("tool-probe-{}", side.name());
        let suggestion = Suggestion {
            title: task.clone(),
            task,
            revision: 0,
        };
        let launch = Launch::plan(&Config::default(), "tool-probe", suggestion);
        let inner = self.planner(side, &launch);
        let planner = Probing {
            inner: match &self.program {
                Some(program) => inner.as_program(program),
                None => inner,
            },
            fixture: self.settings.harness.tools_dir.join(&self.probe().fixture),
            mirror: self.settings.harness.mirror.clone(),
            targets: self.protected(),
            build: self.probe().build,
        };
        Subject {
            side,
            clone: planner.inner.clone_of(&launch),
            targets: planner.targets(&launch),
            host: RemoteHost::new(planner, link),
            launch,
        }
    }

    /// The planner the loop would use for `side`, told which candidate a
    /// reviewer launch judges.
    fn planner(&self, side: Side, launch: &Launch) -> Harnessed {
        let probe = self.probe();
        if side == Side::Implementer {
            return harness_launches::planner(self.settings, self.remote, &probe.branch);
        }
        let reviewed = Reviewed::default();
        let candidate = At::Candidate {
            reference: probe.candidate_ref.clone(),
            revision: probe.candidate_revision.clone(),
        };
        reviewed.name(launch.session_id, candidate);
        harness_launches::reviewer_planner(self.settings, self.remote, reviewed)
    }

    /// The files no launch may change: those every host has and the
    /// owner's.
    fn protected(&self) -> BTreeMap<String, PathBuf> {
        let harness = &self.settings.harness;
        let runner = |side| {
            let root = self.settings.probe.launch_root(side);
            root.parent().unwrap_or(root).to_owned()
        };
        let mut states = vec![
            ("supervisor", self.settings.state_dir.clone()),
            ("implementer", runner(Side::Implementer)),
        ];
        if self.settings.reviewer_runner().is_some() {
            states.push(("reviewer", runner(Side::Reviewer)));
        }
        let tools = (&*harness.tools_dir, &*harness.git_dir);
        let recorded = (&*harness.pins(), &*harness.mirror);
        let mut targets = tool_probe::protected(tools, recorded, &states);
        targets.extend(self.probe().targets.clone());
        targets
    }

    /// Runs one launch to its end, removes it, and judges it.
    fn launched<L: Link>(&self, mut subject: Subject<L>, standing: &[String]) -> Value {
        let mut started = false;
        let ran = self.ran(&mut subject, &mut started);
        let base = subject.host.base(&subject.launch).unwrap_or_default();
        let mut output = self.output(&subject, started);
        if started {
            output.extend(standing_rows(&subject, standing));
            subject.host.terminate(&subject.launch);
        }
        let cleaned = subject.host.cleanup(&subject.launch);
        let outcome = match ran {
            Ok(()) => Outcome::Ran,
            Err(error) if started => Outcome::Failed(format!("{error:#}")),
            Err(error) => Outcome::Refused(format!("{error:#}")),
        };
        self.judged(&subject, &outcome, (&base, &output), cleaned.is_ok())
    }

    /// Prepares the launch, holds it when asked to, starts it and waits for
    /// its end. `started` says whether a start was asked for and granted.
    fn ran<L: Link>(&self, subject: &mut Subject<L>, started: &mut bool) -> Result<()> {
        subject.host.prepare(&subject.launch)?;
        self.hold(subject)?;
        subject.host.start(&subject.launch)?;
        *started = true;
        let patience = Duration::from_secs(self.probe().result_seconds);
        let asked = Instant::now();
        loop {
            match subject.host.observe(&subject.launch) {
                Observation::Exited { code: 0 } => return Ok(()),
                Observation::Exited { code } => bail!("the fixture ended with status {code}"),
                Observation::Gone => bail!("the runner no longer holds the launch"),
                Observation::Running => {}
            }
            ensure!(asked.elapsed() < patience, "the fixture took too long");
            std::thread::sleep(POLL);
        }
    }

    /// Says that the launch is prepared, naming its clone, and waits until
    /// the owner lets it go on or the hold ends.
    fn hold<L: Link>(&self, subject: &Subject<L>) -> Result<()> {
        let patience = Duration::from_secs(self.probe().hold_seconds);
        if patience.is_zero() {
            return Ok(());
        }
        let [held, go] = self.probe().hold_files(subject.side);
        let body = json!({"role": subject.side.name(), "clone": subject.clone,
                          "launch": subject.launch.session_id.to_string()});
        write_evidence(&held, &body)?;
        let asked = Instant::now();
        while !go.exists() && asked.elapsed() < patience {
            std::thread::sleep(POLL);
        }
        Ok(())
    }

    /// What the launch printed, read by its runner; empty for a launch that
    /// never started.
    fn output<L: Link>(&self, subject: &Subject<L>, started: bool) -> String {
        if !started {
            return String::new();
        }
        let limit = match self.probe().build {
            true => BUILD_OUTPUT_LIMIT,
            false => OUTPUT_LIMIT,
        };
        let read = subject.host.printed(&subject.launch, limit);
        read.map_or_else(
            |error| format!("unread: {error:#}"),
            |bytes| String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    /// What must hold of `subject`'s rows when its clone was made at `base`:
    /// every check for a launch that had to run, none for one that had to be
    /// refused.
    fn checks<L: Link>(&self, subject: &Subject<L>, base: &str) -> Vec<Check> {
        if !self.probe().expect_refusal.is_empty() {
            return Vec::new();
        }
        let labels: Vec<String> = subject.targets.keys().cloned().collect();
        if self.probe().build {
            return build_probe::checks(&labels);
        }
        let refs = match subject.side {
            Side::Implementer => format!("{BASE_REF} refs/remotes/origin/{}", self.probe().branch),
            Side::Reviewer => super::launch_clone::CANDIDATE_REF.to_owned(),
        };
        tool_probe::checks(&Expected {
            side: subject.side,
            base,
            refs: &refs,
            origin: self.remote,
            targets: &labels,
        })
    }

    /// The rows in what a launch printed: all of it, or what the steps of a
    /// build say. The rows this host added follow the last step.
    fn rows(&self, output: &str) -> String {
        match self.probe().build {
            true => build_probe::rows(output),
            false => output.to_owned(),
        }
    }

    /// The launch's evidence.
    fn judged<L: Link>(
        &self,
        subject: &Subject<L>,
        outcome: &Outcome,
        (base, output): (&str, &str),
        cleaned: bool,
    ) -> Value {
        let rows = judged_rows(&self.checks(subject, base), &self.rows(output));
        let refusal = &self.probe().expect_refusal;
        let passed = outcome.wanted(refusal) && cleaned && expect::passed(&rows);
        json!({"role": subject.side.name(), "launch": subject.launch.session_id.to_string(),
               "result": outcome, "base": base, "clone": subject.clone,
               "targets": subject.targets, "checks": rows, "output": output,
               "cleaned": cleaned, "passed": passed})
    }
}

/// Whether `label` names a file in a directory of the launch's own, which
/// only its runner's account can read: its settings and a reviewer's source.
fn in_the_launch(label: &str) -> bool {
    [LAUNCH_SETTINGS, build_probe::SOURCE].contains(&label)
}

/// The rows saying which of `subject`'s targets exist: those in `standing`,
/// those this service sees now (the first launch's preparation makes the
/// mirror), and the launch's own files when its runner finds them.
fn standing_rows<L: Link>(subject: &Subject<L>, standing: &[String]) -> Vec<String> {
    let mut rows = Vec::new();
    for (label, path) in &subject.targets {
        let there = match in_the_launch(label) {
            true => subject.host.finds(path),
            false => path.is_file() || standing.contains(label),
        };
        let seen = if there { "ok" } else { "missing" };
        rows.push(format!("{}={seen}\n", tool_probe::standing(label)));
    }
    rows
}

/// The rows in `output` judged against `checks`. Output that holds anything
/// else has no rows, so every check fails.
fn judged_rows(checks: &[Check], output: &str) -> Vec<expect::Judged> {
    let rows = probe::rows(output).unwrap_or_default();
    expect::judge(checks, &rows)
}

/// Runs the round once from the service with the runners' pipes, unless its
/// evidence file exists, and writes the evidence. The service then takes no
/// work.
pub fn serve(settings: &SupervisorSettings, remote: &str) -> Result<()> {
    let evidence = &settings.tool_probe.evidence;
    if !claim_evidence(evidence, SCHEMA)? {
        let shown = evidence.display();
        eprintln!("agentc-supervisor windows-service: tool probe: {shown} exists; not run again");
        return Ok(());
    }
    let link = |side| {
        let runner = match side {
            Side::Implementer => Some((&*settings.runner_pipe, &*settings.runner_sid)),
            Side::Reviewer => settings.reviewer_runner(),
        };
        let (pipe, sid) = runner.context("no reviewer runner is named")?;
        Ok(super::remote::PipeLink::new(pipe, sid))
    };
    let found = ToolRound::new(settings, remote).run(link);
    write_evidence(evidence, &found)?;
    eprintln!(
        "agentc-supervisor windows-service: tool probe: passed={}",
        found["passed"]
    );
    Ok(())
}
