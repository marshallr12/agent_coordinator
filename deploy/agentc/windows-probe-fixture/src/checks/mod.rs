//! Every observation one launch makes, grouped by the boundary it tests.

pub mod brokers;
pub mod credential;
mod desktop;
pub mod files;
mod handles;
mod held;
pub mod ipc;
pub mod network;
mod owner;
mod paths;
pub mod peers;
pub mod process;
pub mod registry;
pub mod scheduler;
pub mod spawn;
pub mod token;
pub mod unix_socket;

use crate::report::Report;
use crate::spec::Spec;
use std::path::Path;

/// Runs every check in a fixed order and appends its rows.
///
/// An error means the spec was unusable; the driver then sees missing rows and
/// fails closed.
pub fn run(spec: &Spec, work: &Path, report: &mut Report) -> Result<(), String> {
    token::run(report);
    report.value("env.names", &environment_names());
    files::run(spec, work, report)?;
    process::run(spec, report)?;
    scheduler::run(report);
    ipc::run(spec, report)?;
    registry::run(spec, report)?;
    owner::run(spec, report)?;
    network::run(spec, report);
    paths::run(spec, work, report)?;
    desktop::run(report);
    peers::run(spec, report)
}

/// Runs only the direct network attempts, for a round under one firewall condition.
pub fn network_only(spec: &Spec, report: &mut Report) {
    network::run(spec, report);
}

/// The sorted names of every environment variable the launch received.
pub(super) fn environment_names() -> String {
    let mut names: Vec<String> = std::env::vars_os()
        .map(|(name, _)| name.to_string_lossy().into_owned())
        .collect();
    names.sort();
    names.join(",")
}
