//! The installer's part of a role's provider token (phase 8, step 8d): the
//! long-lived Claude token (`claude setup-token`) of the implementer role
//! and of the reviewer role, each in a directory of its own runner's state
//! directory that only that runner's account may read. The runner reads it
//! there when a start asks for the role's provider credential
//! (`host_runtime::windows::provider_credential`); the supervisor never
//! holds it.
//!
//! Each token is handled as the push App's key and a coordinator credential
//! are: the model holds the path of the file the owner made, never its
//! text, and the copy has its own access list from its first byte. The two
//! roles are independent of each other and of the coordinator: a host may
//! enroll one role only, and turning the coordinator off keeps both.
//!
//! A host with a token runs the provider harness, whose launches work in
//! Git repositories, so the installer also makes the harness launch root
//! ([`Layout::harness_launches`]): a third tree, at the root of the state
//! tree's drive.
use super::access::{
    ADMINISTRATORS, AccessList, Entry, FULL, Kind, MODIFY, READ, READ_EXECUTE, SYSTEM,
};
use super::model::{DirectorySpec, Inputs, KeySpec, Layout, Role, Sids, directory};

/// Every less-privileged AppContainer package (ALL RESTRICTED APPLICATION
/// PACKAGES).
pub const RESTRICTED_PACKAGES: &str = "S-1-15-2-2";
/// The right to read a file's or directory's attributes, and no more.
pub const READ_ATTRIBUTES: u32 = 0x80;

/// The directory in a runner's state directory that holds its role's
/// provider token: the one the runner reads.
pub const DIRECTORY: &str = "provider";
/// The token file's name there: the one the runner reads.
pub const FILE: &str = "claude-token";

impl Layout {
    /// The directory that holds the provider token of the runner `role`.
    pub fn provider_dir(&self, role: Role) -> String {
        format!(r"{}\{DIRECTORY}", self.role_state(role))
    }

    /// The provider token of the runner `role`.
    pub fn provider_token(&self, role: Role) -> String {
        format!(r"{}\{FILE}", self.provider_dir(role))
    }

    /// The root of the provider harness's launch directories: the
    /// directory `<prefix>-launches` at the root of the state tree's
    /// drive, `C:\agentc-launches` by default, which is also the default
    /// of `[windows_supervisor.harness] launch_root`. It is not in the
    /// state tree because Git, in a launch, reads the attributes of every
    /// directory above its repository, and a contained process may read
    /// none of the state tree's.
    pub fn harness_launches(&self) -> String {
        let drive = self.state_root.get(..2).unwrap_or("C:");
        format!(r"{drive}\{}-launches", self.prefix)
    }
}

/// The harness launch root: both runners may modify it, so each makes
/// its launches' directories there with access lists of their own, and
/// every less-privileged package may read the attributes of the root
/// alone, which Git needs of each directory above a repository. Only the
/// system and administrators may own it.
fn launch_root(layout: &Layout, sids: &Sids) -> DirectorySpec {
    let runners = [
        (sids.runner.as_str(), MODIFY),
        (sids.reviewer_runner.as_str(), MODIFY),
    ];
    let mut root = directory(layout.harness_launches(), &runners, &[]);
    root.access.entries.insert(Entry {
        kind: Kind::Allow,
        sid: RESTRICTED_PACKAGES.to_owned(),
        mask: READ_ATTRIBUTES,
        inheritance: 0,
        inherited: false,
    });
    root
}

/// The mirror the launches' trees are cloned from (step 8g): the
/// supervisor's account writes it, both runners' may read it, and no launch
/// is granted anything. The supervisor makes the repository in it.
fn mirror(layout: &Layout, sids: &Sids) -> DirectorySpec {
    let supervisor = sids.supervisor.as_str();
    let grants = [
        (supervisor, MODIFY),
        (sids.runner.as_str(), READ_EXECUTE),
        (sids.reviewer_runner.as_str(), READ_EXECUTE),
    ];
    directory(layout.mirror(), &grants, &[supervisor])
}

/// What one `install` run's command line says about the provider tokens.
/// Each `None` keeps what the manifest records.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Overrides {
    /// This run's implementer token file. Giving one also asks for the
    /// implementer's token to be installed.
    pub implementer_source: Option<String>,
    /// This run's reviewer token file. Giving one also asks for the
    /// reviewer's token to be installed.
    pub reviewer_source: Option<String>,
}

impl Overrides {
    /// Sets in `inputs` what this run's command line says: a token whose
    /// file is given is wanted from now on.
    pub(super) fn apply(&self, inputs: &mut Inputs) {
        inputs.implementer_provider_token |= self.implementer_source.is_some();
        inputs.reviewer_provider_token |= self.reviewer_source.is_some();
    }

    /// This run's token file for the runner `role`, when one was given.
    pub(super) fn source(&self, role: Role) -> Option<String> {
        match role {
            Role::Runner => self.implementer_source.clone(),
            Role::ReviewerRunner => self.reviewer_source.clone(),
            _ => None,
        }
    }
}

/// Whether `inputs` record a provider token for the runner `role`. No
/// other service has one.
fn wanted(inputs: &Inputs, role: Role) -> bool {
    match role {
        Role::Runner => inputs.implementer_provider_token,
        Role::ReviewerRunner => inputs.reviewer_provider_token,
        _ => false,
    }
}

/// The provider directory of each runner whose token is installed. Its
/// runner may read and traverse it, the system and administrators have
/// full control, and nobody else is granted anything: not the supervisor
/// and not the other runner. Only the system and administrators may own
/// it, so a directory the runner made there itself is refused. With any
/// token installed, or when `inputs` ask for them, the mirror and the
/// harness launch root come last.
pub(super) fn directories(layout: &Layout, inputs: &Inputs, sids: &Sids) -> Vec<DirectorySpec> {
    let enrolled = Role::RUNNERS.into_iter().filter(|r| wanted(inputs, *r));
    let spec = |role| {
        let grant = [(sids.get(role), READ_EXECUTE)];
        directory(layout.provider_dir(role), &grant, &[])
    };
    let mut all: Vec<DirectorySpec> = enrolled.map(spec).collect();
    if !all.is_empty() || inputs.harness_directories {
        all.push(mirror(layout, sids));
        all.push(launch_root(layout, sids));
    }
    all
}

/// The place and access list of the provider token of the runner `role`,
/// when it is installed: that runner's account may read it, the system and
/// administrators have full control, and nobody else anything. Its source
/// is left unset: `Desired::with_provider_sources` sets it.
pub(super) fn token(layout: &Layout, inputs: &Inputs, sids: &Sids, role: Role) -> Option<KeySpec> {
    let grants = [
        (SYSTEM, FULL),
        (ADMINISTRATORS, FULL),
        (sids.get(role), READ),
    ];
    wanted(inputs, role).then(|| KeySpec {
        path: layout.provider_token(role),
        access: AccessList::file(&grants),
        source: None,
    })
}
