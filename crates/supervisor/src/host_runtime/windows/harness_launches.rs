//! What the supervisor and runner services make from
//! `[windows_supervisor.harness]` (phase 8, step 8d): the implementer's
//! harness planner, the reader of published candidates, and a runner's
//! clone settings.
//!
//! All three use one repository, `[windows_publication] remote`: the
//! runner clones it, the publication broker pushes candidates to it and
//! the supervisor reads them back from it. The supervisor checks at its
//! start that it is the coordinator project's repository
//! ([`target_branch`]), since the service accepts a submission for no
//! other.
use super::clones::CloneSettings;
use super::harness::Harnessed;
use super::launch_clone::Origin;
use super::supervisor_service::limits_of;
use crate::config::Config;
use crate::profile::Role;
use crate::service::coordinator::candidates::RemoteCandidates;
use crate::service::coordinator::launch_calls::Candidates;
use crate::service::coordinator::{Api, CoordinatorSettings};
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
/// launch root and Git, each launch bounded by the caps and working in a
/// clone made at `branch`.
pub fn planner(settings: &SupervisorSettings, branch: &str) -> Harnessed {
    let harness = &settings.harness;
    let limits = limits_of(&settings.caps);
    let planner = Harnessed::new(
        Role::Implementer,
        &harness.tools_dir,
        &harness.launch_root,
        limits,
    );
    planner.with_git(&harness.git_dir).cloning(branch)
}

/// The judge's reader of candidates published to `remote`, kept in the
/// supervisor's state directory, with the configured workstation.
pub fn candidates(settings: &SupervisorSettings, remote: &str) -> Submissions {
    let harness = &settings.harness;
    let store = settings.state_dir.join(STORE);
    let reader = RemoteCandidates::new(remote, &store).with_git(&harness.git());
    (Arc::new(reader), harness.workstation())
}

/// What a runner clones for its launches: nothing unless the harness is
/// enabled and a remote is configured.
pub fn clone_settings(config: &Config) -> Option<CloneSettings> {
    let harness = &config.windows_supervisor.harness;
    let remote = &config.windows_publication.remote;
    if !harness.enabled || remote.is_empty() {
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
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;
    use serde_json::{Value, json};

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
        config.windows_publication.remote.clear();
        assert_eq!(clone_settings(&config), None);
    }
}
