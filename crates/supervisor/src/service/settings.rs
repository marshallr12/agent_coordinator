//! The settings of the role runner when it runs as a service. Every one has
//! an in-code default, so the service starts from an empty configuration
//! file; only the client account has no usable default, because the pipe
//! serves nobody until the owner names it.
use super::coordinator::launch_calls;
use super::lifecycle::Limits;
use super::pipe_policy::{checked_sid, pipe_path};
use crate::windows_installer::network_policy::{Keys, Spec};
use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::time::Duration;

/// The `[windows_service]` table of the supervisor configuration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ServiceSettings {
    /// The service's name, as registered with the Service Control Manager.
    pub name: String,
    /// Where the runner journals its launches. It is created with an access
    /// list for the runner's account, the system and administrators only.
    pub state_dir: PathBuf,
    /// The pipe's name below `\\.\pipe\`.
    pub pipe_name: String,
    /// The one account whose process may use the pipe, as SID text (the
    /// supervisor's service identity). Empty: the pipe serves nobody and the
    /// service refuses to start.
    pub client_sid: String,
    /// Seconds a stop request gives launches to end by themselves.
    pub stop_grace_seconds: u64,
    /// Seconds a preshutdown request gives launches to end by themselves.
    pub preshutdown_grace_seconds: u64,
    /// The time, in seconds, the Service Control Manager gives the service
    /// to stop at preshutdown. The service sets it on itself at start when
    /// it is permitted to.
    pub preshutdown_timeout_seconds: u64,
    /// Seconds termination may take after the grace before the service gives
    /// up waiting for Windows to confirm it.
    pub terminate_patience_seconds: u64,
    /// Seconds between status reports while the service is stopping.
    pub status_interval_seconds: u64,
    /// The egress broker's control pipe below `\\.\pipe\`. Empty: no
    /// launch is offered brokered egress, and a launch's token still has
    /// no network at all. Set: every launch must be admitted by the broker
    /// before it starts, and a launch the broker does not admit, or whose
    /// broker is not there, is not started.
    pub egress_control_pipe: String,
    /// The egress broker's account, as SID text: its control pipe is used
    /// only when this account owns it. Required with `egress_control_pipe`.
    pub egress_broker_sid: String,
    /// The publication broker's control pipe below `\\.\pipe\`. Empty: no
    /// launch is offered brokered publication. Set: every implementer
    /// launch must be admitted by the broker before it starts, as with
    /// egress, and is told its pipe in the CLI's candidate push variable.
    pub publication_control_pipe: String,
    /// The publication broker's account, as SID text. Required with
    /// `publication_control_pipe`.
    pub publication_broker_sid: String,
    /// The supervisor's launch-calls pipe below `\\.\pipe\`, to which a
    /// launch's coordinator pipe forwards its calls. It is used only when
    /// the `client_sid` account owns it.
    pub launch_calls_pipe: String,
    /// Which launches the runner prepares: `any`, `implementer` or
    /// `reviewer`. An installed host runs one runner per role, each
    /// serving only its own (step 8b).
    pub serves: Serves,
    /// The service prefix of the host whose launch network policy must be
    /// in the filter engine before the runner prepares or starts a launch
    /// (step 8e). Empty: the runner asks for no policy, as in development
    /// and in tests; a launch's token still has no network capability.
    /// `windows-host install` sets it with the policy it installs.
    pub network_policy: String,
    /// The accounts that policy names, as SID text: the two runners'.
    /// Required with `network_policy`.
    pub network_policy_accounts: Vec<String>,
}

/// The launches a runner prepares, by role.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Serves {
    /// Every launch, with a role or without one: a single runner, as in
    /// development and in tests.
    #[default]
    Any,
    /// Implementer launches only.
    Implementer,
    /// Reviewer launches only.
    Reviewer,
}

impl Default for ServiceSettings {
    fn default() -> Self {
        Self::runner("agentc-runner", "runner", Serves::Any)
    }
}

impl ServiceSettings {
    /// The defaults of the reviewer runner, `[windows_reviewer_service]`:
    /// the runner's, under its own name, pipe and state directory.
    pub fn reviewer() -> Self {
        Self::runner(
            "agentc-runner-reviewer",
            "runner-reviewer",
            Serves::Reviewer,
        )
    }

    /// The defaults of a runner called `name`, keeping its state in `dir`
    /// below the default state root and serving `serves`.
    fn runner(name: &str, dir: &str, serves: Serves) -> Self {
        Self {
            name: name.into(),
            state_dir: PathBuf::from(format!(r"C:\ProgramData\agentc\{dir}")),
            pipe_name: name.into(),
            serves,
            client_sid: String::new(),
            stop_grace_seconds: 30,
            preshutdown_grace_seconds: 60,
            preshutdown_timeout_seconds: 120,
            terminate_patience_seconds: 20,
            status_interval_seconds: 3,
            egress_control_pipe: String::new(),
            egress_broker_sid: String::new(),
            publication_control_pipe: String::new(),
            publication_broker_sid: String::new(),
            launch_calls_pipe: launch_calls::DEFAULT_PIPE.into(),
            network_policy: String::new(),
            network_policy_accounts: Vec::new(),
        }
    }
}

impl ServiceSettings {
    /// The stages' time limits.
    pub fn limits(&self) -> Limits {
        let seconds = Duration::from_secs;
        Limits {
            stop_grace: seconds(self.stop_grace_seconds),
            preshutdown_grace: seconds(self.preshutdown_grace_seconds),
            terminate_patience: seconds(self.terminate_patience_seconds),
            status_interval: seconds(self.status_interval_seconds),
        }
    }

    /// The pipe's full path.
    pub fn pipe(&self) -> Result<String> {
        pipe_path(&self.pipe_name)
    }

    /// The egress broker's control pipe and account, when launches are
    /// to be admitted by one; an error when only one of them is set or
    /// either is malformed.
    pub fn egress(&self) -> Result<Option<(&str, &str)>> {
        let pair = (
            self.egress_control_pipe.as_str(),
            self.egress_broker_sid.as_str(),
        );
        broker_pair("egress", pair)
    }

    /// The publication broker's control pipe and account, as
    /// [`ServiceSettings::egress`].
    pub fn publication(&self) -> Result<Option<(&str, &str)>> {
        let pair = (
            self.publication_control_pipe.as_str(),
            self.publication_broker_sid.as_str(),
        );
        broker_pair("publication", pair)
    }

    /// The launch network policy the runner asks for, when it asks for
    /// one; an error when only one of its two entries is set or an account
    /// is not SID text.
    pub fn launch_policy(&self) -> Result<Option<Spec>> {
        let (prefix, accounts) = (&self.network_policy, &self.network_policy_accounts);
        match (prefix.is_empty(), accounts.is_empty()) {
            (true, true) => Ok(None),
            (false, false) => Spec::new(Keys::of(prefix), accounts).map(Some),
            _ => bail!(
                "windows_service.network_policy and network_policy_accounts go together: set \
                 both or neither"
            ),
        }
    }

    /// Refuses settings the service could not honor. The service calls it
    /// before it opens anything.
    pub fn validate(&self) -> Result<()> {
        ensure!(!self.name.is_empty(), "windows_service.name is empty");
        pipe_path(&self.pipe_name)?;
        ensure!(
            !self.client_sid.is_empty(),
            "windows_service.client_sid names no client account; the pipe would serve nobody"
        );
        checked_sid(&self.client_sid)?;
        pipe_path(&self.launch_calls_pipe)?;
        self.egress()?;
        self.publication()?;
        self.launch_policy()?;
        ensure!(
            self.status_interval_seconds >= 1,
            "windows_service.status_interval_seconds must be at least 1"
        );
        ensure!(
            self.stop_grace_seconds >= 1 && self.preshutdown_grace_seconds >= 1,
            "the grace periods must be at least 1 second"
        );
        ensure!(
            self.terminate_patience_seconds >= 1,
            "windows_service.terminate_patience_seconds must be at least 1"
        );
        let needed = self.preshutdown_grace_seconds + self.terminate_patience_seconds;
        ensure!(
            self.preshutdown_timeout_seconds > needed,
            "windows_service.preshutdown_timeout_seconds ({}) must exceed the preshutdown grace \
             plus the termination patience ({needed}), or the system ends the service first",
            self.preshutdown_timeout_seconds
        );
        Ok(())
    }
}

/// Reads a `[windows_reviewer_service]` table, taking each entry it leaves
/// out from [`ServiceSettings::reviewer`] rather than from the runner's
/// defaults, so a partial table still names the reviewer runner.
pub fn reviewer_table<'de, D>(deserializer: D) -> Result<ServiceSettings, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::de::Error;
    let given = toml::Table::deserialize(deserializer)?;
    let mut table = toml::Table::try_from(ServiceSettings::reviewer()).map_err(D::Error::custom)?;
    table.extend(given);
    toml::Value::Table(table)
        .try_into()
        .map_err(D::Error::custom)
}

impl Serves {
    /// Whether a runner serving this prepares a launch whose role is
    /// `role`, by its name (`"implementer"`, `"reviewer"`), or a launch
    /// without one (`None`).
    pub fn admits(self, role: Option<&str>) -> bool {
        match self {
            Serves::Any => true,
            Serves::Implementer => role == Some("implementer"),
            Serves::Reviewer => role == Some("reviewer"),
        }
    }
}

/// A broker's control pipe and account from the settings named after
/// `broker`: both empty is none, and one without the other or either
/// malformed is an error.
fn broker_pair<'a>(
    broker: &str,
    (pipe, sid): (&'a str, &'a str),
) -> Result<Option<(&'a str, &'a str)>> {
    if pipe.is_empty() && sid.is_empty() {
        return Ok(None);
    }
    ensure!(
        !pipe.is_empty() && !sid.is_empty(),
        "windows_service.{broker}_control_pipe and {broker}_broker_sid are set together \
         or not at all"
    );
    pipe_path(pipe)?;
    Ok(Some((pipe, checked_sid(sid)?)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn valid() -> ServiceSettings {
        ServiceSettings {
            client_sid: "S-1-5-21-1-2-3-1002".into(),
            ..ServiceSettings::default()
        }
    }

    #[test]
    fn the_defaults_are_complete_except_for_the_client() {
        let settings = ServiceSettings::default();
        assert_eq!(settings.pipe().unwrap(), r"\\.\pipe\agentc-runner");
        assert!(
            settings
                .state_dir
                .to_string_lossy()
                .starts_with(r"C:\ProgramData\")
        );
        let refused = settings.validate().unwrap_err().to_string();
        assert!(refused.contains("client_sid"), "{refused}");
        valid().validate().unwrap();
        assert_eq!(valid().egress().unwrap(), None, "no egress by default");
    }

    #[test]
    fn an_egress_broker_is_named_by_its_control_pipe_and_its_account() {
        let settings = ServiceSettings {
            egress_control_pipe: "agentc-egress-control".into(),
            egress_broker_sid: "S-1-5-80-1-2".into(),
            ..valid()
        };
        settings.validate().unwrap();
        let named = settings.egress().unwrap();
        assert_eq!(named, Some(("agentc-egress-control", "S-1-5-80-1-2")));
    }

    #[test]
    fn a_publication_broker_is_named_as_the_egress_broker_is_and_none_by_default() {
        assert_eq!(valid().publication().unwrap(), None);
        let settings = ServiceSettings {
            publication_control_pipe: "agentc-publication-control".into(),
            publication_broker_sid: "S-1-5-80-3-4".into(),
            ..valid()
        };
        settings.validate().unwrap();
        let named = settings.publication().unwrap();
        assert_eq!(named, Some(("agentc-publication-control", "S-1-5-80-3-4")));
        for half in [
            ServiceSettings {
                publication_control_pipe: "agentc-publication-control".into(),
                ..valid()
            },
            ServiceSettings {
                publication_broker_sid: "S-1-5-80-3-4".into(),
                ..valid()
            },
        ] {
            let refused = half.validate().unwrap_err().to_string();
            assert!(refused.contains("publication_control_pipe"), "{refused}");
        }
    }

    #[test]
    fn a_runner_serves_its_own_role_and_the_default_runner_every_role() {
        assert!(Serves::Any.admits(None) && Serves::Any.admits(Some("reviewer")));
        assert!(Serves::Implementer.admits(Some("implementer")));
        assert!(!Serves::Implementer.admits(Some("reviewer")));
        assert!(!Serves::Implementer.admits(None), "a launch without a role");
        assert!(Serves::Reviewer.admits(Some("reviewer")));
        assert!(!Serves::Reviewer.admits(Some("implementer")));
        assert_eq!(ServiceSettings::default().serves, Serves::Any);
    }

    #[test]
    fn a_partial_reviewer_table_keeps_the_reviewer_defaults() {
        #[derive(Deserialize)]
        struct Holder {
            #[serde(deserialize_with = "reviewer_table")]
            table: ServiceSettings,
        }
        let read: Holder = toml::from_str("[table]\nclient_sid = 'S-1-5-80-1-2'").unwrap();
        let expected = ServiceSettings {
            client_sid: "S-1-5-80-1-2".into(),
            ..ServiceSettings::reviewer()
        };
        assert_eq!(read.table, expected);
        assert_eq!(
            read.table.pipe().unwrap(),
            r"\\.\pipe\agentc-runner-reviewer"
        );
        assert_eq!(read.table.serves, Serves::Reviewer);
        let unknown = toml::from_str::<Holder>("[table]\nnmae = 'x'");
        assert!(unknown.is_err(), "unknown entries are still refused");
    }

    #[test]
    fn a_runner_asks_for_no_network_policy_by_default_and_for_a_whole_one_or_none() {
        for mut settings in [ServiceSettings::default(), ServiceSettings::reviewer()] {
            assert_eq!(settings.launch_policy().unwrap(), None);
            settings.network_policy = "agentc".into();
            assert!(
                settings.launch_policy().is_err(),
                "a prefix without accounts"
            );
            settings.network_policy_accounts = vec!["S-1-5-80-1-2".into()];
            let policy = settings.launch_policy().unwrap().unwrap();
            assert_eq!(policy.keys, Keys::of("agentc"));
            settings.network_policy = String::new();
            assert!(
                settings.launch_policy().is_err(),
                "accounts without a prefix"
            );
            settings.network_policy = "agentc".into();
            settings.network_policy_accounts = vec!["WD".into()];
            assert!(
                settings.launch_policy().is_err(),
                "an account that is no SID"
            );
        }
    }

    #[test]
    fn each_runner_forwards_to_the_supervisor_s_launch_calls_pipe_by_default() {
        for settings in [ServiceSettings::default(), ServiceSettings::reviewer()] {
            assert_eq!(settings.launch_calls_pipe, "agentc-supervisor-launch-calls");
        }
        let mut settings = valid();
        settings.launch_calls_pipe = r"..\x".into();
        assert!(settings.validate().is_err(), "not a plain pipe name");
    }

    #[test]
    fn the_stage_limits_follow_the_settings() {
        let limits = valid().limits();
        assert_eq!(limits.stop_grace, Duration::from_secs(30));
        assert_eq!(limits.preshutdown_grace, Duration::from_secs(60));
        assert_eq!(limits.terminate_patience, Duration::from_secs(20));
        assert_eq!(limits.status_interval, Duration::from_secs(3));
    }

    #[test]
    fn settings_the_service_could_not_honor_are_refused() {
        let broken: [fn(&mut ServiceSettings); 11] = [
            |s| s.egress_control_pipe = "agentc-egress-control".into(),
            |s| s.egress_broker_sid = "S-1-5-80-1-2".into(),
            |s| {
                s.egress_control_pipe = r"..\x".into();
                s.egress_broker_sid = "S-1-5-80-1-2".into();
            },
            |s| s.client_sid = "everyone".into(),
            |s| s.client_sid = "S-1-5-1)(A;;GA;;;WD".into(),
            |s| s.pipe_name = r"..\x".into(),
            |s| s.name.clear(),
            |s| s.status_interval_seconds = 0,
            |s| s.stop_grace_seconds = 0,
            |s| s.terminate_patience_seconds = 0,
            // 60 + 20 does not fit in 80.
            |s| s.preshutdown_timeout_seconds = 80,
        ];
        for (index, change) in broken.iter().enumerate() {
            let mut settings = valid();
            change(&mut settings);
            assert!(settings.validate().is_err(), "case {index}");
        }
    }
}
