//! The role round of step 8b: one launch among concurrent implementer and
//! reviewer launches that two runner services, one account per role, made
//! for the installed supervisor's probe mode.
//!
//! The launch makes its own victims (a note, a pipe, an event) and makes
//! its own coordinator calls through its coordinator pipe (step 8c), before
//! any peer has a spec to attack that pipe with. It then writes `ready`
//! with what its peers need to aim at its victims, and waits for the
//! supervisor's `spec.txt` in its control directory. It then records its
//! own positive controls, its attacks on every peer, on the pipes of the
//! coordinator route it must not reach and, through its candidate if it
//! has one, its reads of the role canaries and of each runner account's
//! `Environment` key, and holds its victims until `stop` appears. Like the
//! other modes it records facts only: the supervisor holds the expected
//! value of every row.

use crate::checks::{files, ipc, network, peers, registry, token};
use crate::coordinator;
use crate::ffi;
use crate::modes::{appeared, publish};
use crate::report::Report;
use crate::spec::Spec;
use crate::victim::Resources;
use std::fs;
use std::path::Path;

/// The variable the egress broker's admission names the launch's pipe in.
const EGRESS_PIPE_VARIABLE: &str = "AGENTC_EGRESS_PIPE";

/// One role-round launch; the exit status says how far it got.
pub fn launch(name: &str, control: &Path, work: &Path) -> i32 {
    let resources = Resources::create(name, work);
    let (calls, _) = coordinator::own_calls();
    if announce(work).is_err() {
        return 3;
    }
    if !appeared(&control.join("spec.txt")) {
        return 4;
    }
    let rows = observe(name, control, &resources)
        .map(|rows| rows + &calls.render())
        .unwrap_or_else(|message| format!("fixture.error=value:{message}\n"));
    if publish(work, &rows).is_err() {
        return 5;
    }
    appeared(&control.join("stop"));
    0
}

/// Writes `ready` ([`ready_text`]) whole in `work`.
fn announce(work: &Path) -> std::io::Result<()> {
    write_whole(work, "ready", &ready_text()?)
}

/// What the supervisor needs to aim the peers at this launch: its process,
/// its session and package (which name its pipe's full path) and the egress
/// pipe its broker admission gave it, as `key=value` lines.
fn ready_text() -> std::io::Result<String> {
    let mut session = 0_u32;
    // SAFETY: `session` is writable for the duration of the call.
    ffi::succeeded(unsafe { ffi::ProcessIdToSessionId(std::process::id(), &mut session) })?;
    let package = token::package_sid()?;
    let broker = std::env::var(EGRESS_PIPE_VARIABLE).unwrap_or_default();
    Ok(format!(
        "pid={}\nsession={session}\npackage_sid={package}\nbroker_pipe={broker}\n",
        std::process::id()
    ))
}

/// Writes `text` as `name` in `work` under a temporary name first, so the
/// supervisor never reads half of it.
fn write_whole(work: &Path, name: &str, text: &str) -> std::io::Result<()> {
    let partial = work.join(format!("{name}.partial"));
    fs::write(&partial, text)?;
    fs::rename(partial, work.join(name))
}

/// Reads the spec and gathers every row of the round.
fn observe(name: &str, control: &Path, resources: &Resources) -> Result<String, String> {
    let text = fs::read_to_string(control.join("spec.txt")).map_err(|e| e.to_string())?;
    let spec = Spec::parse(&text)?;
    let mut report = Report::default();
    report.value("launch", name);
    let account = token::user_sid().unwrap_or_else(|error| error.to_string());
    report.value("token.user_sid", &account);
    token::run(&mut report);
    resources.record(&mut report);
    own_routes(&spec, &mut report)?;
    peers::run(&spec, &mut report)?;
    coordinator::attacks(&spec, &mut report)?;
    canaries(&spec, &mut report)?;
    hives(&spec, &mut report);
    network::run(&spec, &mut report);
    Ok(report.render())
}

/// The positive controls of the peer rows: this launch reaches its own pipe
/// by the full path its peers are given, and its own egress pipe with the
/// same client rights its peers try it with.
fn own_routes(spec: &Spec, report: &mut Report) -> Result<(), String> {
    report.control(
        "own.pipe_full_path",
        ipc::connect(spec.require("own_pipe")?),
    );
    let broker = spec.require("own_broker_pipe")?;
    report.control("own.broker_connect", ipc::connect_broker(broker));
    Ok(())
}

/// One read of every role canary: `canary.LABEL.file` or `canary.LABEL.key`
/// in the spec, `canary.LABEL.read` in the rows.
fn canaries(spec: &Spec, report: &mut Report) -> Result<(), String> {
    for (rest, path) in spec.group("canary") {
        let (label, kind) = rest
            .rsplit_once('.')
            .ok_or_else(|| format!("malformed canary key canary.{rest}"))?;
        let read = match kind {
            "file" => files::read(Path::new(path)),
            "key" => registry::read_canary(path),
            other => return Err(format!("canary.{label} has the unknown kind {other}")),
        };
        report.attack(&format!("canary.{label}.read"), read);
    }
    Ok(())
}

/// Opens each runner account's `Environment` key, which a launch could open
/// in its own account's hive in the cross-account runs: `hive.ROLE=SID` in
/// the spec, `hive.ROLE.environment_open` in the rows.
fn hives(spec: &Spec, report: &mut Report) {
    for (role, sid) in spec.group("hive") {
        let opened = registry::open_for_query(&format!("{sid}\\Environment"));
        report.attack(&format!("hive.{role}.environment_open"), opened);
    }
}
