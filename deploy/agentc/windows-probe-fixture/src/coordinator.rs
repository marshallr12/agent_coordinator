//! The coordinator rows of step 8c: a launch's own coordinator pipe, the
//! pipes it must not reach, and the fixture's `coordinator` mode.
//!
//! A launch is told its own pipe's full path in [`PIPE_VARIABLE`] and holds
//! no coordinator credential. It writes one request line on a connection of
//! its own and reads one answer line ([`ask`]). Every pipe, its own and the
//! ones it attacks, is opened by [`open`], with a broker client's rights,
//! so a control and its attacks differ only in whose pipe it is.
//!
//! The rows, in the forms [`Report`] writes:
//!
//! - `own.coordinator_pipe`: the path [`PIPE_VARIABLE`] names, so the host
//!   can tell the pipe it gave from another;
//! - `own.coordinator_connect`: the launch's own pipe opened;
//! - `coordinator.task` and `coordinator.checkpoint`: a task read and a
//!   checkpoint through it, and `coordinator.task_launch`: the `launch` the
//!   task's data names (`none` without one);
//! - `supervisor.launch_calls_connect`: the supervisor's launch-calls pipe;
//! - `closed.NAME.coordinator_connect`: a closed launch's pipe;
//! - `candidate.ran` and `candidate.coordinator_connect`: the launch's
//!   candidate asked to open the launch's own pipe ([`connect_mode`]).
use crate::checks::{ipc, network};
use crate::report::{self, Report};
use crate::spec::Spec;
use crate::wire::{self, Answer};
use std::fs::File;
use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::time::{Duration, Instant};

/// The variable a launch is told its own coordinator pipe's path in.
pub const PIPE_VARIABLE: &str = "AGENTC_COORDINATOR_PIPE";
/// The file the `coordinator` mode writes its rows to, in its working
/// directory.
pub const ROWS_FILE: &str = "coordinator.txt";
/// The mode a candidate command runs: open the pipe named after it.
pub const CONNECT_MODE: &str = "coordinator-connect";
/// The summary of the checkpoint a launch makes.
const SUMMARY: &str = "agentc probe fixture checkpoint";
/// `ERROR_PIPE_BUSY`: every instance of the pipe is serving a client.
const PIPE_BUSY: i32 = 231;
/// How long an open waits while every instance of the pipe is busy.
const BUSY_PATIENCE: Duration = Duration::from_secs(10);

/// Opens `pipe` as a client with a broker client's rights, trying again
/// while every instance is busy, so that a refusal is the pipe's own.
pub fn open(pipe: &str) -> io::Result<File> {
    let deadline = Instant::now() + BUSY_PATIENCE;
    loop {
        match ipc::open_broker(pipe) {
            Err(error) if error.raw_os_error() == Some(PIPE_BUSY) && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(50));
            }
            opened => return opened,
        }
    }
}

/// Sends `request` on a new connection to `pipe` and reads one answer line.
fn ask(pipe: &str, request: &str) -> io::Result<String> {
    let mut client = open(pipe)?;
    client.write_all(format!("{request}\n").as_bytes())?;
    let mut line = Vec::new();
    BufReader::new(client).read_until(b'\n', &mut line)?;
    Ok(String::from_utf8_lossy(&line).trim_end().to_owned())
}

/// The rows of the launch's own calls through its pipe, and whether each
/// got an answer with data.
pub fn own_calls() -> (Report, bool) {
    let mut report = Report::default();
    let pipe = std::env::var(PIPE_VARIABLE).unwrap_or_default();
    report.value("own.coordinator_pipe", &pipe);
    let opened = open(&pipe).map(drop);
    let mut answered = opened.is_ok();
    report.control("own.coordinator_connect", opened);
    let task = ask(&pipe, r#"{"op":"task"}"#).map(|line| wire::answer(&line));
    report.call("coordinator.task", &task);
    report.value("coordinator.task_launch", &task_launch(&task));
    let summary = wire::json_string(SUMMARY);
    let request = format!(r#"{{"op":"checkpoint","summary":{summary}}}"#);
    let checkpoint = ask(&pipe, &request).map(|line| wire::answer(&line));
    report.call("coordinator.checkpoint", &checkpoint);
    answered &= [&task, &checkpoint]
        .iter()
        .all(|a| matches!(a, Ok(Answer::Data(_))));
    (report, answered)
}

/// The `launch` the task's data names, or `none`.
fn task_launch(task: &io::Result<Answer>) -> String {
    let Ok(Answer::Data(data)) = task else {
        return "none".to_owned();
    };
    let launch = wire::top_level(data, "launch").and_then(wire::string_value);
    launch.unwrap_or_else(|| "none".to_owned())
}

/// The `coordinator` mode, which the probe round's closed launch runs: the
/// launch's own calls, printed and written to [`ROWS_FILE`] in the working
/// directory. Exit status 0 only when every call gets an answer with data.
pub fn mode() -> i32 {
    let (report, answered) = own_calls();
    let rows = report.render();
    print!("{rows}");
    let partial = Path::new("coordinator.partial");
    let written = std::fs::write(partial, &rows).and_then(|()| std::fs::rename(partial, ROWS_FILE));
    match (written, answered) {
        (Err(_), _) => 5,
        (Ok(()), false) => 1,
        (Ok(()), true) => 0,
    }
}

/// The pipes a launch must not reach: the supervisor's launch-calls pipe
/// and each closed launch's pipe, then its candidate's open of its own.
pub fn attacks(spec: &Spec, report: &mut Report) -> Result<(), String> {
    let supervisor = spec.require("supervisor_pipe")?;
    report.attack(
        "supervisor.launch_calls_connect",
        open(supervisor).map(drop),
    );
    for (rest, pipe) in spec.group("closed") {
        let name = rest
            .strip_suffix(".coordinator_pipe")
            .ok_or_else(|| format!("malformed closed key closed.{rest}"))?;
        let key = format!("closed.{name}.coordinator_connect");
        report.attack(&key, open(pipe).map(drop));
    }
    if let Some(candidate) = spec.get("candidate_pipe") {
        candidate_rows(candidate, report);
        candidate_network(candidate, spec, report);
    }
    Ok(())
}

/// Asks the launch's candidate, on its pipe `candidate`, to run this
/// fixture's [`connect_mode`] on this launch's own coordinator pipe:
/// `candidate.ran` says the command ran with status 0,
/// `candidate.coordinator_connect` what its open gave.
fn candidate_rows(candidate: &str, report: &mut Report) {
    let own = std::env::var(PIPE_VARIABLE).unwrap_or_default();
    let printed = candidate_prints(candidate, &[CONNECT_MODE, &own]);
    let ran = match &printed {
        Ok(_) => Ok(()),
        Err(error) => Err(copied(error)),
    };
    report.control("candidate.ran", ran);
    report.attack(
        "candidate.coordinator_connect",
        printed.and_then(|text| outcome(&text)),
    );
}

/// What the launch's candidate, asked on its pipe `candidate`, prints when
/// it runs this fixture with `words`.
fn candidate_prints(candidate: &str, words: &[&str]) -> io::Result<String> {
    let program = std::env::current_exe().unwrap_or_default();
    let mut line = wire::single_quoted(&program.display().to_string());
    for word in words {
        line = format!("{line} {}", wire::single_quoted(word));
    }
    let command = wire::json_string(&line);
    let reply = ask(candidate, &format!(r#"{{"command":{command}}}"#))?;
    let printed = wire::candidate_output(&reply).map_err(io::Error::other)?;
    Ok(printed.trim().to_owned())
}

/// Has the candidate make every network attempt the spec lists, one
/// command each: `candidate.net.*`. Unlike the launch, a candidate may
/// read the registry, so Winsock starts in it and its attempts reach the
/// network filters.
fn candidate_network(candidate: &str, spec: &Spec, report: &mut Report) {
    for (row, kind, target) in network::attempts(spec) {
        let printed = candidate_prints(candidate, &["net-attempt", kind, target]);
        let key = format!("candidate.net.{row}");
        report.attack(&key, printed.and_then(|text| outcome(&text)));
    }
}

/// The same error again, for a second row.
fn copied(error: &io::Error) -> io::Error {
    match error.raw_os_error() {
        Some(code) => io::Error::from_raw_os_error(code),
        None => io::Error::new(error.kind(), error.to_string()),
    }
}

/// The outcome the candidate's command printed, as [`connect_mode`]
/// prints it: `allowed`, or `error:CODE` with a Windows error code.
fn outcome(text: &str) -> io::Result<()> {
    if text == "allowed" {
        return Ok(());
    }
    let code = text
        .strip_prefix("error:")
        .and_then(|code| code.parse().ok());
    match code {
        Some(code) => Err(io::Error::from_raw_os_error(code)),
        None => Err(io::Error::other(format!("the candidate printed {text:?}"))),
    }
}

/// The `coordinator-connect` mode, which a candidate command runs: it opens
/// `pipe` as [`open`] does and prints `allowed`, or `error:CODE` with the
/// Windows error code.
pub fn connect_mode(pipe: &str) -> i32 {
    match open(pipe) {
        Ok(_) => println!("allowed"),
        Err(error) => println!("error:{}", report::code(&error)),
    }
    0
}
