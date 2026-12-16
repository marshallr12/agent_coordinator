//! `windows-host uninstall` (phase 7, step 7b): stops and deletes the five
//! services, and the single runner a host from before step 8b had, removes
//! both trees, and removes what Windows kept for the services' accounts.
//! The coordinator CLI goes with the program directory, and the
//! coordinator's directories and credentials, and each role's provider
//! token, with the state root. The provider harness's launch root, a
//! directory at the root of the state tree's drive that a host with a
//! provider token has, is removed after them; one that is a link, a file or
//! somebody else's is refused before anything changes.
//!
//! Every step looks at the host as it is, so a second run, or one after a
//! restart, does only what is left. Nothing is removed through a link and
//! no ownership is taken, but of the coordinator CLI's session state, the
//! implementer's and the reviewer's: the CLI locks each to the supervisor's
//! account, and each is given to the administrators first. What cannot be
//! removed is reported. A tree that
//! holds anything the installer did not make there is refused before
//! anything changes, so a mistaken `--program-dir` removes nothing.
//!
//! The AppContainer profiles the launches made belong to the account of the
//! runner that made them, and live in its service profile; they go with
//! that profile. Windows keeps a service account's profile loaded after the
//! service stopped, often until a restart: such a profile is reported as
//! pending, and the next run removes it. That run needs no record: the
//! accounts follow from the service names. WSL is never touched.
use super::control::{self, RunState, STOP_ORDER, Services};
use super::coordinator::CLI;
use super::install::Machine;
use super::model::{BINARY, CONFIG, Inputs, Layout, MIRROR, RETIRED_RUNNER, Role, Sids};
use super::network_policy::Keys;
use super::observed::{PathState, ProfileState};
use super::plan;
use super::service_sid::service_sid;
use super::tool_pins::{PINS, TOOLS};
use anyhow::{Context, Result};
use serde::Serialize;

/// What the program directory may hold: the binary, the configuration, the
/// coordinator CLI, the kept releases, the pinned tools with their pins, and
/// a file an interrupted write left beside its place.
const PROGRAM_ENTRIES: [&str; 6] = [BINARY, CONFIG, CLI, "releases", TOOLS, PINS];
/// What the state root may hold: the installer's and each service's
/// directories, the retired single runner's, the key's, and the mirror.
const STATE_ENTRIES: [&str; 10] = [
    "installer",
    "runner-implementer",
    "runner-reviewer",
    RETIRED_RUNNER,
    "supervisor",
    "stand-in",
    "egress",
    "publication",
    "publication-key",
    MIRROR,
];

/// What `uninstall` found and did.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
pub struct UninstallReport {
    /// Why nothing was changed.
    pub refusals: Vec<String>,
    /// What this run removed, in order.
    pub removed: Vec<String>,
    /// What is left for a later run, and why.
    pub pending: Vec<String>,
    /// Paths that could not be removed, with why.
    pub left: Vec<String>,
    /// The AppContainer profiles the runners' journals name, each of which
    /// goes with the service profile of the runner that made it.
    pub launch_profiles: Vec<String>,
    /// What the owner must do elsewhere.
    pub notes: Vec<String>,
}

impl UninstallReport {
    /// Whether nothing of the host is left.
    pub fn clean(&self) -> bool {
        self.refusals.is_empty() && self.pending.is_empty() && self.left.is_empty()
    }
}

/// Removes the host laid out as `layout`. `source` is the running binary,
/// which may not be inside the program directory it removes.
pub fn uninstall(
    host: &mut dyn Machine,
    services: &mut dyn Services,
    layout: &Layout,
    source: &str,
) -> Result<UninstallReport> {
    let refusals = refusals(&*host, layout, source)?;
    if !refusals.is_empty() {
        return Ok(UninstallReport {
            refusals,
            ..UninstallReport::default()
        });
    }
    let mut report = UninstallReport {
        launch_profiles: launch_profiles(&*host, layout)?,
        notes: notes(&*host, layout)?,
        ..UninstallReport::default()
    };
    remove_services(host, services, layout, &mut report)?;
    remove_network_policy(host, layout, &mut report)?;
    reclaim_cli_state(host, layout, &mut report)?;
    let launches = layout.harness_launches();
    for root in [&layout.program_dir, &layout.state_root, &launches] {
        remove_root(host, root, &mut report)?;
    }
    remove_profiles(host, layout, &mut report)?;
    Ok(report)
}

/// Every reason to leave the host alone.
fn refusals(host: &dyn Machine, layout: &Layout, source: &str) -> Result<Vec<String>> {
    if !host.elevated()? {
        return Ok(vec![plan::Refusal::NotElevated.to_string()]);
    }
    let mut found: Vec<String> = super::update::source_refusal(layout, source)
        .into_iter()
        .collect();
    found.extend(tree_refusal(host, &layout.program_dir, &PROGRAM_ENTRIES)?);
    found.extend(tree_refusal(host, &layout.state_root, &STATE_ENTRIES)?);
    found.extend(launch_root_refusal(host, &layout.harness_launches())?);
    Ok(found)
}

/// Why the harness launch root at `root` may not be removed: a link, a
/// file, or a directory someone other than the system and administrators
/// owns. Any user may make a directory at a drive's root, so the name alone
/// does not show the installer made it. What it holds is not looked at: the
/// runners name their launches' directories there.
fn launch_root_refusal(host: &dyn Machine, root: &str) -> Result<Option<String>> {
    let state = host.path(root)?;
    Ok(plan::directory_refusal(root, &[], &state).map(|refusal| refusal.to_string()))
}

/// Why the tree at `root` may not be removed: a link, a file, a directory
/// someone else owns, or one that holds what the installer did not make.
fn tree_refusal(host: &dyn Machine, root: &str, allowed: &[&str]) -> Result<Vec<String>> {
    let state = host.path(root)?;
    if let Some(refusal) = plan::directory_refusal(root, &[], &state) {
        return Ok(vec![refusal.to_string()]);
    }
    if state == PathState::Missing {
        return Ok(Vec::new());
    }
    let ours = |name: &String| {
        let base = name.strip_suffix(".new").unwrap_or(name);
        allowed.iter().any(|a| a.eq_ignore_ascii_case(base))
    };
    let foreign: Vec<String> = host
        .entries(root)?
        .into_iter()
        .filter(|n| !ours(n))
        .collect();
    Ok(match foreign.is_empty() {
        true => Vec::new(),
        false => vec![format!(
            "{root} holds what the installer did not make there ({}); remove or move it first",
            foreign.join(", ")
        )],
    })
}

/// The AppContainer profiles the runners' journals name, the retired
/// single runner's included: one entry per launch, each naming its profile
/// and a reviewer's candidate profile.
fn launch_profiles(host: &dyn Machine, layout: &Layout) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let runners = Role::RUNNERS.map(|role| layout.role_state(role));
    for runner in runners.iter().chain([&layout.state(RETIRED_RUNNER)]) {
        journal_profiles(host, runner, &mut names)?;
    }
    names.sort();
    names.dedup();
    Ok(names)
}

/// Adds the profiles the journal in the runner state directory `runner`
/// names, when it is a directory.
fn journal_profiles(host: &dyn Machine, runner: &str, names: &mut Vec<String>) -> Result<()> {
    if !matches!(host.path(runner)?, PathState::Directory { .. }) {
        return Ok(());
    }
    for entry in host.entries(runner)? {
        let Some(text) = entry
            .ends_with(".json")
            .then(|| host.text(&format!(r"{runner}\{entry}")))
        else {
            continue;
        };
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text?.unwrap_or_default()) {
            collect_profiles(&value, names);
        }
    }
    Ok(())
}

/// Every string a `profile` field holds anywhere in `value`.
fn collect_profiles(value: &serde_json::Value, names: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, inner) in map {
                match (key.as_str(), inner) {
                    ("profile", serde_json::Value::String(name)) => names.push(name.clone()),
                    _ => collect_profiles(inner, names),
                }
            }
        }
        serde_json::Value::Array(items) => items.iter().for_each(|i| collect_profiles(i, names)),
        _ => {}
    }
}

/// The notes about the secrets the host had: removing the push App's key
/// file does not remove the key from the App, and removing a coordinator
/// credential file, the implementer's or the reviewer's, does not revoke
/// its token, and removing a role's provider token file does not revoke
/// the token at the provider. A secret counts as had when the manifest
/// records it or its file is there.
fn notes(host: &dyn Machine, layout: &Layout) -> Result<Vec<String>> {
    let inputs = manifest_inputs(host, layout)?;
    let mut notes = Vec::new();
    let secrets = secret_notes(layout).into_iter();
    for (recorded, path, note) in secrets.chain(provider_token_notes(layout)) {
        let had = inputs.as_ref().is_some_and(recorded);
        if had || host.path(&path)? != PathState::Missing {
            notes.push(note);
        }
    }
    Ok(notes)
}

/// One secret uninstall notes: whether the manifest records it, where its
/// file is, and the note.
type SecretNote = (fn(&Inputs) -> bool, String, String);

/// Each secret uninstall notes: the push App's key, the implementer's
/// coordinator credential and the reviewer's.
fn secret_notes(layout: &Layout) -> [SecretNote; 3] {
    let root = &layout.state_root;
    let key = format!(
        "the push App's key file is removed with {root}, but the key stays registered with the \
         push App until you delete it in the App's settings on GitHub"
    );
    let implementer = token_note(root, "the coordinator credential file");
    let reviewer = token_note(root, "the reviewer's coordinator credential file");
    [
        (|i| i.push_key, layout.key(), key),
        (
            |i| i.coordinator_credential,
            layout.credential(),
            implementer,
        ),
        (
            |i| i.reviewer_credential,
            layout.reviewer_credential(),
            reviewer,
        ),
    ]
}

/// Each provider token uninstall notes: the implementer's and the
/// reviewer's. The file goes with the state root while the token stays
/// valid at the provider.
fn provider_token_notes(layout: &Layout) -> [SecretNote; 2] {
    let root = &layout.state_root;
    let note = |role: &str| {
        format!(
            "the {role}'s provider token file is removed with {root}, but the token stays \
             valid at the provider until it is revoked there"
        )
    };
    let implementer = layout.provider_token(Role::Runner);
    let reviewer = layout.provider_token(Role::ReviewerRunner);
    [
        (
            |i| i.implementer_provider_token,
            implementer,
            note("implementer"),
        ),
        (|i| i.reviewer_provider_token, reviewer, note("reviewer")),
    ]
}

/// The note that the coordinator credential file `what` goes with the
/// state root `root` while its token stays valid.
fn token_note(root: &str, what: &str) -> String {
    format!(
        "{what} is removed with {root}, but its token stays valid until it is revoked on the \
         coordinator"
    )
}

/// The inputs the manifest records, when the installer's directory is a
/// plain directory and the manifest one it can read.
fn manifest_inputs(host: &dyn Machine, layout: &Layout) -> Result<Option<Inputs>> {
    let manifest = match host.path(&layout.installer_dir())? {
        PathState::Directory { .. } => host.text(&layout.manifest())?,
        _ => None,
    };
    Ok(manifest
        .as_deref()
        .map(Inputs::from_manifest)
        .transpose()
        .ok()
        .flatten())
}

/// Every service name uninstall removes, in stop order: the five, with the
/// retired single runner after the supervisor that depended on it.
fn service_names(layout: &Layout) -> Vec<String> {
    let mut names: Vec<String> = layout
        .named(&STOP_ORDER)
        .into_iter()
        .map(|(_, n)| n)
        .collect();
    names.insert(1, layout.retired_runner());
    names
}

/// Stops each registered service, the supervisor first, and deletes it.
fn remove_services(
    host: &mut dyn Machine,
    services: &mut dyn Services,
    layout: &Layout,
    report: &mut UninstallReport,
) -> Result<()> {
    let mut registered = Vec::new();
    for name in service_names(layout) {
        if host.service(&name)?.is_some() {
            registered.push(name);
        }
    }
    for name in &registered {
        if services.state(name)? != RunState::Missing {
            control::stop(services, name)
                .with_context(|| format!("stop {name} before deleting it"))?;
        }
    }
    for name in registered {
        host.delete_service(&name)?;
        report.removed.push(format!("service {name}"));
    }
    Ok(())
}

/// Removes the launch network policy from the filter engine, when the
/// engine holds any of it. Its keys follow from the layout's prefix, so no
/// record is needed. It goes after the services: no runner is left that
/// could start a launch without it.
fn remove_network_policy(
    host: &mut dyn Machine,
    layout: &Layout,
    report: &mut UninstallReport,
) -> Result<()> {
    if host.remove_network_policy(&Keys::of(&layout.prefix))? {
        report.removed.push("the launch network policy".into());
    }
    Ok(())
}

/// Takes back the coordinator CLI's session state, the implementer's and
/// the reviewer's, which the CLI locks to the supervisor's account, so the
/// state root can be removed. It runs after the services are gone, whatever
/// the manifest says of the coordinator.
fn reclaim_cli_state(
    host: &mut dyn Machine,
    layout: &Layout,
    report: &mut UninstallReport,
) -> Result<()> {
    for directory in [layout.coordinator_dir(), layout.reviewer_coordinator_dir()] {
        reclaim_state_in(host, &directory, report)?;
    }
    Ok(())
}

/// Takes back the CLI's `state` directory inside `directory`, when both are
/// there. The state is found by listing `directory`, since its own
/// descriptor cannot be read before it is taken.
fn reclaim_state_in(
    host: &mut dyn Machine,
    directory: &str,
    report: &mut UninstallReport,
) -> Result<()> {
    if !matches!(host.path(directory)?, PathState::Directory { .. }) {
        return Ok(());
    }
    if !host
        .entries(directory)?
        .iter()
        .any(|e| e.eq_ignore_ascii_case("state"))
    {
        return Ok(());
    }
    report
        .left
        .extend(host.reclaim_tree(&format!(r"{directory}\state"))?);
    Ok(())
}

/// Removes the tree at `root`, reporting what could not be removed.
fn remove_root(host: &mut dyn Machine, root: &str, report: &mut UninstallReport) -> Result<()> {
    if host.path(root)? == PathState::Missing {
        return Ok(());
    }
    let left = host.remove_tree(root)?;
    match left.is_empty() {
        true => report.removed.push(root.to_owned()),
        false => report.left.extend(left),
    }
    Ok(())
}

/// Removes each service account's profile, or reports it pending while
/// Windows keeps it loaded.
fn remove_profiles(
    host: &mut dyn Machine,
    layout: &Layout,
    report: &mut UninstallReport,
) -> Result<()> {
    let sids = Sids::of(layout);
    let mut accounts: Vec<(bool, String, String)> = layout
        .named(&Role::ALL)
        .into_iter()
        .map(|(role, name)| (role.is_runner(), name, sids.get(role).to_owned()))
        .collect();
    let retired = layout.retired_runner();
    accounts.push((true, retired.clone(), service_sid(&retired)));
    for (runner, name, sid) in accounts {
        remove_profile(host, runner, &name, &sid, report)?;
    }
    Ok(())
}

/// Removes the profile of the service `name`'s account `sid`, or reports
/// it pending while Windows keeps it loaded. A `runner`'s profile holds its
/// launches' AppContainer profiles.
fn remove_profile(
    host: &mut dyn Machine,
    runner: bool,
    name: &str,
    sid: &str,
    report: &mut UninstallReport,
) -> Result<()> {
    match host.profile(sid)? {
        ProfileState::Absent => {}
        ProfileState::Unloaded => {
            host.delete_profile(sid)?;
            report
                .removed
                .push(format!("the profile of NT SERVICE\\{name} ({sid})"));
        }
        ProfileState::Loaded => report.pending.push(format!(
            "Windows keeps the profile of NT SERVICE\\{name} ({sid}) loaded; restart Windows \
             and run uninstall again to remove it{}",
            if runner {
                ", with the launches' AppContainer profiles"
            } else {
                ""
            }
        )),
    }
    Ok(())
}
