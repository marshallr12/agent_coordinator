//! Per-project UI verification environments (autonomy plan §2.3, M2).
//!
//! A project may name an environment its reviewers check UI acceptance
//! criteria against (for this project, the staging coordinator) and whether
//! the host's headless browser is offered. The environment's test login is a
//! host-owned secret only the reviewer account can read, at
//! `<state_dir>/rev/verification/<project>.json`; the supervisor never copies
//! it. Candidate code cannot read it either: per run, the supervisor signs in
//! with it and hands over only a session (`staging_login`, decision U22), and
//! `$RUN/verification.json` points at that session file. Implementer launches
//! and projects without an entry get nothing.
use crate::config::Config;
use crate::profile::{LaunchSpec, Role, run_files};
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::PathBuf;

/// One project's verification environment (`[verification.<project-id>]`).
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Verification {
    /// Base URL under test; loopback, or a host in the egress allowlist.
    pub url: String,
    /// Offer the host's headless browser as `CHROME_BIN` (default on).
    #[serde(default = "enabled")]
    pub browser: bool,
}

/// Serde default for `browser`.
fn enabled() -> bool {
    true
}

/// The environment a launch verifies against: reviewer launches of a project
/// that has an entry, nothing otherwise.
pub fn for_launch<'a>(spec: &LaunchSpec, config: &'a Config) -> Option<&'a Verification> {
    if spec.role != Role::Reviewer {
        return None;
    }
    config.verification.get(spec.project.as_deref()?)
}

/// Refuses a Windows host that takes `project`'s work while the project has
/// an entry here. A browser has no boundary of its own on Windows, and a
/// launch there is given neither the environment nor a session to it, so a
/// reviewer would judge UI criteria it cannot check. The host says so
/// before it claims or launches anything.
pub fn refuse_on_windows(config: &Config, project: &str) -> Result<()> {
    ensure!(
        !config.verification.contains_key(project),
        "[verification.{project}] names a verification environment, and a browser is \
         unsupported on a Windows host: remove the entry, and have UI criteria reviewed on Linux"
    );
    Ok(())
}

/// Where the host owner installs `project`'s test login (reviewer-only, 0600).
pub fn credential_file(config: &Config, project: &str) -> PathBuf {
    config
        .state_dir
        .join(Role::Reviewer.slug())
        .join("verification")
        .join(format!("{project}.json"))
}

/// Contents of `$RUN/verification.json`, or `None` when the launch has none.
pub fn describe(spec: &LaunchSpec, config: &Config) -> Option<Value> {
    let verification = for_launch(spec, config)?;
    let project = spec.project.as_deref()?;
    Some(json!({
        "project_id": project,
        "url": verification.url,
        "session_file": spec.run.join(run_files::VERIFICATION_SESSION),
        "browser": verification.browser.then_some(&config.browser),
    }))
}

/// Environment added to a verifying launch: where to find the description
/// and, when offered, the browser (the repo's UI scripts read `CHROME_BIN`).
pub fn environment(spec: &LaunchSpec, config: &Config) -> Vec<(String, OsString)> {
    let Some(verification) = for_launch(spec, config) else {
        return Vec::new();
    };
    let mut env = vec![(
        "AGENTC_VERIFICATION".to_string(),
        spec.run.join(run_files::VERIFICATION).into_os_string(),
    )];
    if verification.browser {
        env.push(("CHROME_BIN".into(), config.browser.clone().into_os_string()));
    }
    env
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::Harness;

    /// A launch spec for `role` on project "p1".
    fn spec(role: Role) -> LaunchSpec {
        LaunchSpec {
            role,
            harness: Harness::Codex,
            clone: "/w/clone".into(),
            run: "/w/run".into(),
            model: "m".into(),
            effort: "low".into(),
            session_id: uuid::Uuid::nil(),
            project: Some("p1".into()),
            task: None,
            push_socket: None,
        }
    }

    /// A config whose project "p1" verifies against a loopback URL.
    fn config() -> Config {
        toml::from_str("[verification.p1]\nurl = \"http://127.0.0.1:18080\"").unwrap()
    }

    #[test]
    fn only_reviewers_of_configured_projects_verify() {
        let config = config();
        assert!(describe(&spec(Role::Reviewer), &config).is_some());
        assert!(describe(&spec(Role::Implementer), &config).is_none());
        let other = LaunchSpec {
            project: Some("p2".into()),
            task: None,
            push_socket: None,
            ..spec(Role::Reviewer)
        };
        assert!(environment(&other, &config).is_empty());
    }

    #[test]
    fn a_windows_host_refuses_a_project_with_an_entry_whatever_it_says_of_the_browser() {
        let mut config = config();
        let refused = refuse_on_windows(&config, "p1").unwrap_err().to_string();
        assert!(refused.contains("a browser is unsupported"), "{refused}");
        config.verification.get_mut("p1").unwrap().browser = false;
        assert!(refuse_on_windows(&config, "p1").is_err());
        refuse_on_windows(&config, "p2").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn description_points_at_the_run_session_not_the_login() {
        let described = describe(&spec(Role::Reviewer), &config()).unwrap();
        assert_eq!(
            described["session_file"],
            "/w/run/verification-session.json"
        );
        assert!(described.get("credential_file").is_none());
        assert_eq!(described["browser"], "/usr/bin/chromium");
        let names: Vec<_> = environment(&spec(Role::Reviewer), &config())
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert_eq!(names, ["AGENTC_VERIFICATION", "CHROME_BIN"]);
    }

    #[test]
    fn browser_can_be_switched_off() {
        let config: Config =
            toml::from_str("[verification.p1]\nurl = \"http://127.0.0.1:18080\"\nbrowser = false")
                .unwrap();
        let described = describe(&spec(Role::Reviewer), &config).unwrap();
        assert!(described["browser"].is_null());
        assert_eq!(environment(&spec(Role::Reviewer), &config).len(), 1);
    }
}
