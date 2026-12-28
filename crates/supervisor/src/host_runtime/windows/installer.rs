//! The Windows host the installer works on (phase 7): the [`Host`] and
//! [`Machine`] of [`crate::windows_installer`], answered by the Service
//! Control Manager, the file system and the profile list, and the
//! [`Services`] it starts and stops. Every decision is the neutral core's;
//! this module reads what Windows says and makes one change when told to.
//!
//! `install` and `status` (step 7a) only register services and make and
//! secure directories. `update`, `rollback` and `uninstall` (step 7b) also
//! start, stop and delete services, remove the two trees and delete the
//! services' account profiles. Nothing here runs a program.
pub mod access;
pub mod files;
pub mod profiles;
pub mod reclaim;
pub mod services;
pub mod tokens;

use crate::windows_installer::Machine;
use crate::windows_installer::control::{RunState, Services};
use crate::windows_installer::observed::ProfileState;

use super::reader;
use super::wfp::Engine;
use super::wfp::policy::Policy;
use crate::windows_installer::Host;
use crate::windows_installer::access::AccessList;
use crate::windows_installer::config_text;
use crate::windows_installer::model::{Desired, KeySpec, Role, ServiceSpec};
use crate::windows_installer::network_policy::{Keys, Spec, State};
use crate::windows_installer::observed::{KeySource, PathState, ServiceState};
use crate::windows_installer::plan::Action;
use crate::windows_installer::release::Releases;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

/// This machine. `binary` is the file `install` copies into the program
/// directory: the running executable.
#[derive(Debug)]
pub struct WindowsHost {
    binary: PathBuf,
    step: Step,
}

/// What a long reading of this machine calls before each object it looks at
/// and each piece of a file it hashes; an error ends the reading.
struct Step(Box<dyn Fn() -> Result<()>>);

impl std::fmt::Debug for Step {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Step")
    }
}

impl WindowsHost {
    /// This machine, installing the running executable.
    pub fn new() -> Result<Self> {
        let binary = std::env::current_exe().context("find the running executable")?;
        let step = Step(Box::new(|| Ok(())));
        Ok(Self { binary, step })
    }

    /// This machine, calling `step` all along a long reading.
    pub fn stepping(mut self, step: impl Fn() -> Result<()> + 'static) -> Self {
        self.step = Step(Box::new(step));
        self
    }

    /// The binary this process runs, which `install` copies and `update`
    /// stages.
    pub fn source(&self) -> String {
        self.binary.display().to_string()
    }

    /// The SHA-256, in hex, of the binary `install` copies.
    pub fn binary_sha256(&self) -> Result<String> {
        let path = self.binary.display().to_string();
        files::sha256(&path)?.with_context(|| format!("{path} does not exist"))
    }

    /// Makes the directory at `path` with its access list.
    fn create_directory(desired: &Desired, path: &str) -> Result<()> {
        let spec = desired
            .directory(path)
            .context("no such directory in the model")?;
        reader::create_directory(Path::new(path), &spec.access.creation_sddl()?)
    }

    /// Sets the access list of the modeled directory, key, credential or
    /// provider token at `path`.
    fn secure(desired: &Desired, path: &str) -> Result<()> {
        if let Some(directory) = desired.directory(path) {
            return access::set(path, &directory.access);
        }
        let secret = desired.secret(path).context("no such path in the model")?;
        access::set(path, &secret.access)
    }

    /// Writes the configuration: the owner's entries with the managed ones
    /// set as wanted.
    fn write_config(desired: &Desired) -> Result<()> {
        let path = desired.layout.config();
        let found = files::read_text(&path)?;
        let text = config_text::merged(found.as_deref(), &desired.settings)?;
        files::write_text(&path, &text)
    }

    /// Copies this run's key file into place under the key's access list.
    fn install_key(desired: &Desired) -> Result<()> {
        let key = desired.key.as_ref().context("no key in the model")?;
        let source = key.source.as_deref().context("no key file was given")?;
        files::install_key(source, &key.path, &key.access.creation_sddl()?)
    }

    /// Copies this run's file for the secret `spec`, a coordinator
    /// credential or a provider token, the implementer's or the reviewer's,
    /// into place under that secret's access list, as the key is copied.
    fn install_credential(spec: Option<&KeySpec>) -> Result<()> {
        let spec = spec.context("no such secret in the model")?;
        let source = spec.source.as_deref().context("no file was given for it")?;
        files::install_key(source, &spec.path, &spec.access.creation_sddl()?)
    }

    /// Copies this run's coordinator CLI file into the program directory,
    /// whose access list it inherits, as the binary does.
    fn install_cli(desired: &Desired) -> Result<()> {
        let cli = desired.cli.as_ref().context("no CLI in the model")?;
        let source = cli.source.as_deref().context("no CLI file was given")?;
        files::copy_file(source, &cli.path)
    }

    /// Puts the launch network policy into the filter engine, persistent,
    /// in place of whatever is under its keys.
    fn apply_network_policy(desired: &Desired) -> Result<()> {
        let policy = Policy::of(desired.network_policy.clone());
        policy.apply(&Engine::open(false)?)
    }

    /// Makes one change to a registered service.
    fn set_service(spec: &ServiceSpec, action: &Action) -> Result<()> {
        match action {
            Action::CreateService { .. } => services::create(spec),
            Action::SetBinPath { .. } => services::set_bin_path(spec),
            Action::SetStartType { .. } => services::set_start_type(spec),
            Action::SetDependencies { .. } => services::set_dependencies(spec),
            Action::SetAccount { .. } => services::set_account(spec),
            Action::SetRecovery { .. } => services::set_recovery(spec),
            Action::SetPreshutdown { .. } => services::set_preshutdown(spec),
            Action::SetPrivileges { .. } => services::set_privileges(spec),
            other => bail!("{other:?} is not a service change"),
        }
    }
}

impl Host for WindowsHost {
    fn elevated(&self) -> Result<bool> {
        tokens::elevated()
    }

    fn path(&self, path: &str) -> Result<PathState> {
        (self.step.0)()?;
        access::observe(path)
    }

    fn text(&self, path: &str) -> Result<Option<String>> {
        files::read_text(path)
    }

    fn sha256(&self, path: &str) -> Result<Option<String>> {
        files::sha256_stepping(path, &self.step.0)
    }

    fn service(&self, name: &str) -> Result<Option<ServiceState>> {
        services::observe(name)
    }

    fn key_source(&self, source: &str, installed: Option<&str>) -> KeySource {
        files::key_source(source, installed)
    }

    fn network_policy(&self, spec: &Spec) -> Result<State> {
        Policy::of(spec.clone()).audited(&Engine::open(false)?)
    }

    fn privileges(&self, process: u32) -> Result<Vec<String>> {
        tokens::privileges(process)
    }

    fn apply(&mut self, desired: &Desired, action: &Action) -> Result<()> {
        let layout = &desired.layout;
        match action {
            Action::CreateDirectory { path } => Self::create_directory(desired, path),
            Action::SetAccessList { path } => Self::secure(desired, path),
            Action::InstallBinary => files::copy_binary(&self.binary, &layout.binary()),
            Action::WriteManifest => files::write_text(&layout.manifest(), &desired.manifest),
            Action::RecordRelease => {
                let existing = files::read_text(&layout.releases())?;
                let text = Releases::with_current(existing.as_deref(), desired.release())?;
                files::write_text(&layout.releases(), &text)
            }
            Action::WriteConfig { .. } => Self::write_config(desired),
            Action::InstallKey => Self::install_key(desired),
            Action::InstallCredential => Self::install_credential(desired.credential.as_ref()),
            Action::InstallReviewerCredential => {
                Self::install_credential(desired.reviewer_credential.as_ref())
            }
            Action::InstallImplementerProviderToken => {
                Self::install_credential(desired.provider_token(Role::Runner))
            }
            Action::InstallReviewerProviderToken => {
                Self::install_credential(desired.provider_token(Role::ReviewerRunner))
            }
            Action::InstallCli => Self::install_cli(desired),
            Action::ApplyNetworkPolicy => Self::apply_network_policy(desired),
            other => {
                let name = other.service().context("a change without a target")?;
                let spec = desired
                    .service(name)
                    .context("no such service in the model")?;
                Self::set_service(spec, other)
            }
        }
    }
}

impl Machine for WindowsHost {
    fn copy(&mut self, from: &str, to: &str) -> Result<()> {
        files::copy_file(from, to)
    }

    fn write(&mut self, path: &str, text: &str) -> Result<()> {
        files::write_text(path, text)
    }

    fn remove(&mut self, path: &str) -> Result<()> {
        match std::fs::remove_file(path) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                Err(error).with_context(|| format!("remove {path}"))
            }
            _ => Ok(()),
        }
    }

    fn make_directory(&mut self, path: &str) -> Result<()> {
        files::make_directory(path)
    }

    fn entries(&self, path: &str) -> Result<Vec<String>> {
        files::entries(path)
    }

    fn length(&self, path: &str) -> Result<u64> {
        files::length(path)
    }

    fn read_after(&self, path: &str, offset: u64) -> Result<Option<String>> {
        files::read_after(path, offset)
    }

    fn remove_tree(&mut self, path: &str) -> Result<Vec<String>> {
        files::remove_tree(path)
    }

    fn reclaim_tree(&mut self, path: &str) -> Result<Vec<String>> {
        reclaim::reclaim_tree(path)
    }

    fn secure_tree(&mut self, path: &str, access: &AccessList) -> Result<Vec<String>> {
        reclaim::secure_tree(path, access)
    }

    fn delete_service(&mut self, name: &str) -> Result<()> {
        services::delete(name)
    }

    /// The policy is found by its keys alone: the accounts it names do not
    /// matter to its removal, so the system's stands in for them.
    fn remove_network_policy(&mut self, keys: &Keys) -> Result<bool> {
        let policy = Policy::new(*keys, &["S-1-5-18".to_owned()])?;
        policy.remove(&Engine::open(false)?)
    }

    fn profile(&self, sid: &str) -> Result<ProfileState> {
        profiles::state(sid)
    }

    fn delete_profile(&mut self, sid: &str) -> Result<()> {
        profiles::delete(sid)
    }
}

/// The services as the Service Control Manager runs them.
#[derive(Debug, Default)]
pub struct WindowsServices;

impl Services for WindowsServices {
    fn state(&mut self, name: &str) -> Result<RunState> {
        services::state(name)
    }

    fn start(&mut self, name: &str) -> Result<()> {
        services::start(name)
    }

    fn stop(&mut self, name: &str) -> Result<()> {
        services::stop(name)
    }

    fn pause(&mut self, duration: std::time::Duration) {
        std::thread::sleep(duration);
    }
}
