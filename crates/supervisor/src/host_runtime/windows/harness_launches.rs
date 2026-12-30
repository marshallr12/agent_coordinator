//! What the supervisor and runner services make from
//! `[windows_supervisor.harness]` (phase 8, step 8d): the implementer's
//! harness planner, the reader of published candidates, the reviewer side
//! and a runner's clone settings.
//!
//! All of them use one repository, `[windows_publication] remote`: the
//! supervisor takes its commits into the mirror the runners clone from,
//! the publication broker pushes candidates to it and
//! the supervisor reads them back from it. The supervisor checks at its
//! start that it is the coordinator project's repository
//! ([`target_branch`]), since the service accepts a submission for no
//! other.
use super::clones::CloneSettings;
use super::harness::{Harnessed, Reviewed};
use super::launch_clone::{At, Origin};
use super::pinned::Pinned;
use super::remote::{PipeLink, RemoteHost};
use super::supervisor_service::limits_of;
use crate::config::Config;
use crate::profile::Role;
use crate::run_loop::review::{LeftReviews, ReviewDriver};
use crate::service::coordinator::ProcessCli;
use crate::service::coordinator::candidates::{CleanClones, RemoteCandidates};
use crate::service::coordinator::launch_calls::Candidates;
use crate::service::coordinator::mirror::Mirror;
use crate::service::coordinator::reviews::recovery::LeftBehind;
use crate::service::coordinator::reviews::{HostReviewer, Naming, Parts, ReviewApi, Tick};
use crate::service::coordinator::{Api, CoordinatorSettings};
use crate::service::harness_settings::HarnessSettings;
use crate::service::interrupt::Interrupt;
use crate::service::lifecycle::Signal;
use crate::service::supervisor::SupervisorSettings;
use anyhow::{Context, Result, ensure};
use std::sync::Arc;

/// How the judge reads candidates, and the workstation the launches'
/// sessions are connected from.
pub type Submissions = (Arc<dyn Candidates>, String);

/// The name of the supervisor's candidate store in its state directory.
const STORE: &str = "candidates.git";

/// `url` as two spellings of one repository compare equal: without a
/// trailing slash or `.git`, in lower case.
fn canonical(url: &str) -> String {
    let trimmed = url.trim_end_matches('/');
    trimmed
        .strip_suffix(".git")
        .unwrap_or(trimmed)
        .to_lowercase()
}

/// The branch the project's work lands on, read from the coordinator.
/// Refused unless the project's repository is `remote`.
pub fn target_branch(
    api: &dyn Api,
    settings: &CoordinatorSettings,
    remote: &str,
) -> Result<String> {
    let project = api
        .project(&settings.project_id)
        .context("read the project")?;
    let repository = project["repository_url"].as_str().unwrap_or_default();
    ensure!(
        !remote.is_empty() && canonical(repository) == canonical(remote),
        "windows_publication.remote is not the project's repository ({repository})"
    );
    let branch = project["target_branch"]
        .as_str()
        .filter(|name| !name.is_empty());
    Ok(branch
        .context("the project names no target branch")?
        .to_owned())
}

/// The implementer's harness planner: the configured tool directory,
/// launch root and Git, each launch admitted only with the pinned tools,
/// bounded by the caps and working in a clone of `remote` made at `branch`.
pub fn planner(settings: &SupervisorSettings, remote: &str, branch: &str) -> Harnessed {
    let harness = &settings.harness;
    let limits = limits_of(&settings.caps);
    let planner = Harnessed::new(
        Role::Implementer,
        &harness.tools_dir,
        &harness.launch_root,
        limits,
    );
    guarded(planner, harness, remote).cloning(branch)
}

/// The reviewer's harness planner, as [`planner`] for a source tree at the
/// candidate of `remote` that `reviewed` names for each launch.
pub fn reviewer_planner(
    settings: &SupervisorSettings,
    remote: &str,
    reviewed: Reviewed,
) -> Harnessed {
    let harness = &settings.harness;
    let (tools, root) = (&harness.tools_dir, &harness.launch_root);
    let planner = Harnessed::new(Role::Reviewer, tools, root, limits_of(&settings.caps));
    guarded(planner, harness, remote).reviewing(reviewed)
}

/// `planner` with what both roles' launches have on a real host: the
/// configured Git, the tool directory's pins and the mirror of `remote`.
fn guarded(planner: Harnessed, harness: &HarnessSettings, remote: &str) -> Harnessed {
    let mirror = Mirror::new(remote, &harness.mirror)
        .with_git(&harness.git())
        .with_tools(&harness.tools_dir);
    planner
        .with_git(&harness.git_dir)
        .pinned(&harness.pins())
        .mirroring(mirror)
}

/// The judge's reader of candidates published to `remote`, kept in the
/// supervisor's state directory, with the configured workstation.
pub fn candidates(settings: &SupervisorSettings, remote: &str) -> Submissions {
    let harness = &settings.harness;
    let store = settings.state_dir.join(STORE);
    let reader = RemoteCandidates::new(remote, &store)
        .with_git(&harness.git())
        .with_tools(&harness.tools_dir);
    (Arc::new(reader), harness.workstation())
}

/// The name of the directory, in the supervisor's state directory, where
/// the clean clones of review claims are made.
const CHECKOUTS: &str = "review-checkouts";

/// What the reviewer side is made from besides the settings.
pub struct ReviewerSide<'a> {
    /// The reviewer's reads and its CLI.
    pub api: Arc<dyn ReviewApi>,
    pub cli: ProcessCli,
    /// The repository and the branch its work lands on.
    pub remote: &'a str,
    pub branch: &'a str,
    /// The host's coordinator credentials, which no launch may carry.
    pub held: Vec<String>,
    pub signal: Arc<Signal>,
    pub config: &'a Config,
}

/// The host's reviewer side: reviews are claimed with the reviewer's
/// credential and their launches run at the reviewer runner, each in the
/// candidate its review names. `None` when no reviewer runner is named.
pub fn reviewer(
    settings: &SupervisorSettings,
    side: ReviewerSide<'_>,
) -> Option<Box<dyn ReviewDriver>> {
    let (pipe, sid) = settings.reviewer_runner()?;
    let harness = &settings.harness;
    let reviewed = Reviewed::default();
    let planner = reviewer_planner(settings, side.remote, reviewed.clone());
    let interrupt = Interrupt::by(side.signal.clone());
    let planner = planner.holding(side.held.clone());
    let planner = planner.interrupted_by(interrupt.clone());
    let link = PipeLink::new(pipe, sid).interrupted_by(interrupt.clone());
    let host = RemoteHost::new(planner, link).interrupted_by(interrupt);
    let cli = side.cli.clone().with_git(&harness.git_dir);
    let parts = parts(settings, side, reviewed);
    Some(Box::new(HostReviewer::new(host, cli, parts)))
}

/// What settles the review launches an earlier supervisor left while this
/// one takes no reviews. It needs no credential and asks only the reviewer
/// runner. When none is named any more nothing answers for it, and Windows
/// is asked whether such a launch ended, as for a runner that stays away.
pub fn left_reviews(
    settings: &SupervisorSettings,
    config: &Config,
    signal: Arc<Signal>,
) -> Box<dyn LeftReviews> {
    let unnamed = (settings.reviewer_runner_pipe.as_str(), "");
    let (pipe, sid) = settings.reviewer_runner().unwrap_or(unnamed);
    let remote = &config.windows_publication.remote;
    let planner = reviewer_planner(settings, remote, Reviewed::default());
    let interrupt = Interrupt::by(signal.clone());
    let link = PipeLink::new(pipe, sid).interrupted_by(interrupt.clone());
    let host = RemoteHost::new(planner, link).interrupted_by(interrupt);
    Box::new(LeftBehind::new(host, config.clone(), tick(signal)))
}

/// What the reviewer is made of besides its host and CLI: its clean
/// clones come from the candidate reader's repository, its launches are
/// told their candidate through `reviewed`, and a wait ends when the
/// service is asked to stop.
fn parts(settings: &SupervisorSettings, side: ReviewerSide<'_>, reviewed: Reviewed) -> Parts {
    let harness = &settings.harness;
    let store = settings.state_dir.join(STORE);
    let interrupt = Interrupt::by(side.signal.clone());
    let reader = RemoteCandidates::new(side.remote, &store)
        .with_git(&harness.git())
        .with_tools(&harness.tools_dir)
        .interrupted_by(interrupt.clone());
    let branch = side.branch.to_owned();
    Parts {
        project: settings.coordinator.project_id.clone(),
        api: side.api,
        checkouts: Box::new(CleanClones { reader, branch }),
        work: settings.state_dir.join(CHECKOUTS),
        workstation: harness.workstation(),
        name: naming(reviewed),
        tick: tick(side.signal),
        interrupt,
        config: side.config.clone(),
    }
}

/// Names in `reviewed` the candidate a review's launch judges, or
/// forgets the launch.
fn naming(reviewed: Reviewed) -> Naming {
    Box::new(move |session, candidate| match candidate {
        Some((reference, revision)) => {
            let (reference, revision) = (reference.to_owned(), revision.to_owned());
            reviewed.name(
                session,
                At::Candidate {
                    reference,
                    revision,
                },
            );
        }
        None => reviewed.forget(session),
    })
}

/// Waits a second between looks at a reviewer launch, and says to go on
/// until `signal` holds a stop or preshutdown request.
fn tick(signal: Arc<Signal>) -> Tick {
    Box::new(move || {
        std::thread::sleep(std::time::Duration::from_secs(1));
        !signal.ending()
    })
}

/// What a runner clones for its launches: nothing unless the harness or the
/// tool round is enabled and a remote is configured.
pub fn clone_settings(config: &Config) -> Option<CloneSettings> {
    let supervisor = &config.windows_supervisor;
    let harness = &supervisor.harness;
    let remote = &config.windows_publication.remote;
    let wanted = harness.enabled || supervisor.tool_probe.enabled;
    if !wanted || remote.is_empty() {
        return None;
    }
    let origin = Origin {
        url: remote.clone(),
        name: harness.author_name.clone(),
        email: harness.author_email.clone(),
    };
    Some(CloneSettings {
        origin,
        git_dir: Some(harness.git_dir.clone()),
        mirror: harness.mirror.clone(),
        tools: Some(Pinned {
            tools: harness.tools_dir.clone(),
            pins: harness.pins(),
        }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;
    use serde_json::{Value, json};
    use std::path::Path;

    /// A coordinator that lists one project.
    struct Listed(Value);

    impl Api for Listed {
        fn next(&self, _project: &str, _exclude: &[String]) -> Result<Value> {
            bail!("no next in these tests")
        }

        fn task(&self, _project: &str, _task: &str) -> Result<Value> {
            bail!("no task in these tests")
        }

        fn project(&self, _project: &str) -> Result<Value> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn the_branch_is_the_projects_and_only_for_the_remote_that_is_its_repository() {
        let listed = Listed(json!({"repository_url": "https://github.com/Owner/Repo",
                                   "target_branch": "trunk"}));
        let settings = CoordinatorSettings::default();
        let branch = |remote: &str| target_branch(&listed, &settings, remote);
        assert_eq!(
            branch("https://github.com/owner/repo.git").unwrap(),
            "trunk"
        );
        for other in ["https://github.com/owner/other.git", ""] {
            let refused = branch(other).unwrap_err().to_string();
            assert!(
                refused.contains("not the project's repository"),
                "{refused}"
            );
        }
        let unnamed = Listed(json!({"repository_url": "https://github.com/owner/repo"}));
        assert!(target_branch(&unnamed, &settings, "https://github.com/owner/repo").is_err());
    }

    #[test]
    fn a_runner_clones_the_remote_as_the_configured_author_only_while_the_harness_is_on() {
        let mut config = Config::default();
        config.windows_publication.remote = "https://github.com/owner/repo.git".into();
        assert_eq!(clone_settings(&config), None);
        config.windows_supervisor.harness.enabled = true;
        let settings = clone_settings(&config).unwrap();
        assert_eq!(settings.origin.url, "https://github.com/owner/repo.git");
        assert_eq!(settings.origin.name, "agentc implementer");
        assert!(settings.git_dir.unwrap().ends_with(r"git\bin"));
        let mirror = Path::new(r"C:\ProgramData\agentc\mirror.git");
        assert_eq!(settings.mirror, mirror);
        let pins = settings.tools.unwrap().pins;
        assert_eq!(pins, Path::new(r"C:\Program Files\agentc\tool-pins.json"));
        config.windows_publication.remote.clear();
        assert_eq!(clone_settings(&config), None);
    }

    /// A runner that answers a read with one line of output.
    struct Reads(Vec<Value>);

    impl super::super::remote::Link for Reads {
        fn ask(&mut self, request: &Value) -> Result<Value> {
            self.0.push(request.clone());
            let from = request["offset"].as_u64().unwrap_or(0) as usize;
            let left = hex::encode(&b"{}\n"[from.min(3)..]);
            Ok(json!({"ok": true, "size": 3, "hex": left}))
        }
    }

    #[test]
    fn the_output_of_a_review_launch_of_an_earlier_supervisor_can_be_read() {
        use crate::host_runtime::HostRuntime;
        use crate::run_loop::{Launch, Suggestion};
        let settings = SupervisorSettings::default();
        // No candidate is named for it, and it was not prepared here.
        let planner = reviewer_planner(&settings, "https://github.com/o/r", Reviewed::default());
        let host = RemoteHost::new(planner, Reads(Vec::new()));
        let suggestion = Suggestion {
            task: "t".into(),
            revision: 0,
            title: String::new(),
        };
        let launch = Launch::plan(&Config::default(), "p", suggestion);
        assert_eq!(host.output(&launch).as_deref(), Some(&b"{}\n"[..]));
    }

    #[test]
    fn a_reviews_candidate_reaches_its_launchs_planner_until_it_is_forgotten() {
        use super::super::Planner;
        use crate::run_loop::{Launch, Suggestion};
        let (settings, reviewed) = (SupervisorSettings::default(), Reviewed::default());
        let (tools, root) = (&settings.harness.tools_dir, &settings.harness.launch_root);
        let planner = Harnessed::new(Role::Reviewer, tools, root, limits_of(&settings.caps));
        let (planner, name) = (planner.reviewing(reviewed.clone()), naming(reviewed));
        let suggestion = Suggestion {
            task: "t".into(),
            revision: 1,
            title: String::new(),
        };
        let launch = Launch::plan(&Config::default(), "p", suggestion);
        assert_eq!(planner.clone_at(&launch).unwrap(), None);
        name(launch.session_id, Some(("refs/x", "abc")));
        assert!(planner.staged(&launch).is_ok());
        let unmirrored = planner.clone_at(&launch).unwrap_err().to_string();
        assert!(unmirrored.contains("no mirror"), "{unmirrored}");
        name(launch.session_id, None);
        assert_eq!(planner.clone_at(&launch).unwrap(), None);
    }

    /// A review launch that `config`'s supervisor left, of a runner process
    /// and a root that are gone.
    fn leave(config: &Config, unstarted: bool) {
        use crate::run_loop::review_cost::ReviewLaunch;
        let record = ReviewLaunch {
            session: uuid::Uuid::new_v4(),
            project: "p".into(),
            task: "t".into(),
            activity: "a".into(),
            attempt: "at".into(),
            vendor: crate::run_loop::health::Vendor::primary(&config.run),
            choice: None,
            boot_id: String::new(),
            recorded_ms: 1,
            job: None,
            root: None,
            unstarted,
        };
        record.save(config).unwrap();
    }

    #[test]
    fn left_reviews_are_looked_for_with_and_without_a_named_reviewer_runner() {
        use crate::service::lifecycle::Request;
        let state = tempfile::tempdir().unwrap();
        let config = Config {
            state_dir: state.path().to_path_buf(),
            ..Config::default()
        };
        let mut settings = SupervisorSettings {
            reviewer_runner_pipe: format!("agentc-test-none-{}", uuid::Uuid::new_v4().simple()),
            ..SupervisorSettings::default()
        };
        // The wait for its end is over at once.
        let signal = Arc::new(Signal::default());
        signal.request(Request::Stop);
        for sid in ["", "S-1-5-18"] {
            settings.reviewer_runner_sid = sid.to_owned();
            let mut left = left_reviews(&settings, &config, signal.clone());
            assert_eq!(left.recover(), None, "nothing was left");
            leave(&config, true);
            assert_eq!(left.recover(), None, "it was never started");
            leave(&config, false);
            let reason = left.recover().expect("nobody said that it ended");
            assert!(reason.contains("may still run"), "{reason}");
            std::fs::remove_dir_all(state.path().join("reviews")).unwrap();
        }
    }
}
