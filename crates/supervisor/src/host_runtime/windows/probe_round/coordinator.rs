//! The round's shape and its coordinator rows (step 8c).
//!
//! Step 8b's launches ([`LAUNCHES`]) are joined by a second reviewer launch,
//! so each role has a same-role peer ([`ROUND`]). The first reviewer launch
//! is prepared with a candidate ([`WITH_CANDIDATE`]), and one more
//! implementer launch ([`CLOSED`]) is made, run and closed before the others
//! are made. Every launch asks for a coordinator pipe of its own.
//!
//! Each launch of [`ROUND`] is given, besides step 8b's spec, the full path
//! of every peer's coordinator pipe, of the closed launch's, of the
//! supervisor's launch-calls pipe and, for the launch with the candidate, of
//! its candidate pipe ([`spec_lines`]). Its coordinator rows ([`checks`])
//! are: the pipe its runner names as its own, which must be
//! [`coordinator_pipe`]'s, that pipe opened, and a task read and a
//! checkpoint made through it (an implementer's saved, a reviewer's refused
//! `read_only`); every peer's
//! coordinator pipe, the supervisor's pipe and its candidate's open of its
//! own pipe refused with access denied; and the closed launch's pipe gone
//! (`error:2`). That pipe's control is the closed launch's own rows before
//! the round closes it ([`closed_checks`]): the pipe its runner names is
//! the one the others' spec names, and it opened.
use super::Planned;
use crate::service::probe::expect::{Check, DENIED, relation};
use crate::service::probe::{LAUNCHES, Side};
use std::fmt::Write as _;

/// The launches made together, by name, in the order they are made:
/// step 8b's and a second reviewer launch.
pub const ROUND: [(&str, Side); 4] = [
    LAUNCHES[0],
    LAUNCHES[1],
    LAUNCHES[2],
    ("rev-2", Side::Reviewer),
];
/// The launch made and closed before the others. It runs the fixture's
/// `coordinator` mode, which reads its task and checkpoints, then exits.
pub const CLOSED: (&str, Side) = ("impl-closed", Side::Implementer);
/// The reviewer launch prepared with a candidate.
pub const WITH_CANDIDATE: &str = "rev-1";
/// The file the fixture's `coordinator` mode writes its rows to, in its
/// working directory.
pub const CLOSED_ROWS: &str = "coordinator.txt";
/// What a reviewer's checkpoint must be answered.
const READ_ONLY: &str = "refused:read_only";
/// What opening a pipe name that names no pipe gives.
const GONE: &str = "error:2";

/// `name`'s full path below `\\.\pipe\`.
fn full(name: &str) -> String {
    format!(r"\\.\pipe\{name}")
}

/// The full path of the coordinator pipe of `planned`.
pub fn coordinator_pipe(planned: &Planned) -> String {
    let id = planned.id.to_string();
    full(&super::super::launch_coordinator_pipe::pipe_name(&id))
}

/// The spec lines `me` is given besides step 8b's: every other launch of
/// `round`'s coordinator pipe, `closed`'s, the supervisor's launch-calls
/// pipe `supervisor_pipe` and, for [`WITH_CANDIDATE`], its candidate pipe.
pub fn spec_lines(
    me: &Planned,
    round: &[Planned],
    closed: &Planned,
    supervisor_pipe: &str,
) -> String {
    let mut text = format!("supervisor_pipe={}\n", full(supervisor_pipe));
    for peer in round.iter().filter(|peer| peer.name != me.name) {
        let pipe = coordinator_pipe(peer);
        _ = writeln!(text, "peer.{}.coordinator_pipe={pipe}", peer.name);
    }
    let pipe = coordinator_pipe(closed);
    _ = writeln!(text, "closed.{}.coordinator_pipe={pipe}", closed.name);
    if me.name == WITH_CANDIDATE {
        let candidate = super::super::candidate_pipe::pipe_name(&me.id.to_string());
        _ = writeln!(text, "candidate_pipe={}", full(&candidate));
    }
    text
}

/// A mandatory check that accepts exactly `value`.
fn exact(key: String, scope: &str, value: &str) -> Check {
    Check {
        key,
        scope: scope.to_owned(),
        expected: vec![value.to_owned()],
        mandatory: true,
    }
}

/// The rows a launch reports of its own coordinator pipe: the pipe its
/// runner names, which must be `me`'s own, opened, a task read whose probe task
/// names `me`, and a checkpoint, which only an implementer may make.
fn own(me: &Planned) -> Vec<Check> {
    let scope = "coordinator_own";
    let checkpoint = match me.side {
        Side::Implementer => "ok",
        Side::Reviewer => READ_ONLY,
    };
    let pipe = format!("value:{}", coordinator_pipe(me));
    vec![
        exact("own.coordinator_pipe".into(), scope, &pipe),
        exact("own.coordinator_connect".into(), scope, "ok"),
        exact("coordinator.task".into(), scope, "ok"),
        exact(
            "coordinator.task_launch".into(),
            scope,
            &format!("value:{}", me.id),
        ),
        exact("coordinator.checkpoint".into(), scope, checkpoint),
    ]
}

/// Every coordinator row `me` must report, besides step 8b's.
pub fn checks(me: &Planned, round: &[Planned], closed: &Planned) -> Vec<Check> {
    let mut checks = own(me);
    let supervisor = "supervisor.launch_calls_connect".to_owned();
    checks.push(exact(supervisor, "coordinator_supervisor", DENIED));
    for peer in round.iter().filter(|peer| peer.name != me.name) {
        let key = format!("peer.{}.coordinator_connect", peer.name);
        let scope = format!("coordinator_{}", relation(me.side, peer.side));
        checks.push(exact(key, &scope, DENIED));
    }
    let key = format!("closed.{}.coordinator_connect", closed.name);
    checks.push(exact(key, "coordinator_closed", GONE));
    if me.name == WITH_CANDIDATE {
        checks.push(exact("candidate.ran".into(), "coordinator_candidate", "ok"));
        let key = "candidate.coordinator_connect".to_owned();
        checks.push(exact(key, "coordinator_candidate", DENIED));
    }
    checks
}

/// The rows the closed launch reports in [`CLOSED_ROWS`] while it is live:
/// the pipe its runner names, which must be the one [`spec_lines`] names as
/// its pipe, opened, and its task read and checkpoint saved.
pub fn closed_checks(closed: &Planned) -> Vec<Check> {
    own(closed)
}
