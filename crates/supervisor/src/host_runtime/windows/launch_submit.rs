//! An implementer launch's hand-in (phase 8, step 8d): the program its
//! harness runs once the work is committed in the launch's clone.
//!
//! A launch holds no coordinator token and has no network. It publishes
//! its commit through the publication broker's pipe, which fixes the ref,
//! and then asks the host over its coordinator pipe to record the
//! submission. The request carries only the launch's own account of its
//! work (summary, evidence, handoff): the host names the attempt and reads
//! the candidate from the remote.
//!
//! The commit is bundled before the broker's pipe is opened, since the
//! broker drops a client that stays silent, and the evidence is checked
//! before anything is published, so a file that cannot be sent publishes
//! nothing. A second run after the host refused the evidence sends the
//! same commit again, which the broker accepts.
use super::egress_admission::PUBLICATION_VARIABLE;
use super::launch_coordinator_pipe::VARIABLE as COORDINATOR_VARIABLE;
use crate::service::pipe_policy::CLIENT_ACCESS;
use anyhow::{Context, Result, bail, ensure};
use coordinator_local::candidate_push::{PreparedPush, PushKind, PushReceipt};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use windows_sys::Win32::Storage::FileSystem::SECURITY_IDENTIFICATION;

/// The ref in a launch's clone that names the commit the clone was made
/// at, which the remote holds: the bundle leaves its history out.
pub const BASE_REF: &str = "refs/agentc/base";
/// The longest evidence file that is sent: the host reads one line of at
/// most 64 KiB, and JSON escapes lengthen the text.
pub const MAX_INPUT: usize = 40 * 1024;
/// The longest answer line read from the host.
const MAX_ANSWER: u64 = 64 * 1024;

/// What the harness names: its clone, and the file holding its account of
/// the work.
pub struct Submit {
    pub checkout: PathBuf,
    pub input: PathBuf,
}

/// Publishes the clone's `HEAD`, says so, and has the host record the
/// submission. Returns what to tell the harness then.
pub fn run(submit: &Submit) -> Result<String> {
    let input = std::fs::read(&submit.input).context("read the evidence file")?;
    let request = request(&input)?;
    // Windows gives a process in a launch a temp directory of its package
    // that nothing has made yet; the bundle is written there.
    std::fs::create_dir_all(std::env::temp_dir()).context("make the temp directory")?;
    clean(&submit.checkout)?;
    let receipt = publish(&submit.checkout)?;
    // Said at once: the commit stays published if the host then refuses.
    println!("published {} as {}", receipt.revision, receipt.reference);
    outcome(&ask(&request).context("ask the host to record the submission")?)
}

/// The request to the host for the evidence file's bytes `input`: one
/// JSON object, passed on as the launch wrote it.
pub fn request(input: &[u8]) -> Result<Value> {
    ensure!(
        input.len() <= MAX_INPUT,
        "the evidence file is longer than {MAX_INPUT} bytes"
    );
    let submission: Value = serde_json::from_slice(input).context("the evidence is not JSON")?;
    ensure!(submission.is_object(), "the evidence is not a JSON object");
    Ok(json!({"op": "submit", "submission": submission}))
}

/// What the host's `answer` means for the harness: the line to print, or
/// the refusal as an error that names its code.
pub fn outcome(answer: &Value) -> Result<String> {
    if answer["ok"] == true {
        return Ok("submitted: end your session now".to_owned());
    }
    let code = answer["error"].as_str().unwrap_or("no_answer");
    let message = answer["message"]
        .as_str()
        .unwrap_or("the host gave no reason");
    bail!("the host did not record the submission ({code}): {message}")
}

/// Git's output for `arguments` in `checkout`, trimmed.
fn git(checkout: &Path, arguments: &[&str]) -> Result<String> {
    let mut command = std::process::Command::new("git");
    let output = command.current_dir(checkout).args(arguments).output();
    let output = output.context("start git")?;
    let said = String::from_utf8_lossy(&output.stderr);
    ensure!(
        output.status.success(),
        "git {arguments:?}: {}",
        said.trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Refuses a clone with changes that are not committed: only a commit is
/// handed in, and what is left out of it would be lost.
fn clean(checkout: &Path) -> Result<()> {
    let changed = git(checkout, &["status", "--porcelain"])?;
    ensure!(
        changed.is_empty(),
        "commit or remove these first; only the commit is handed in:\n{changed}"
    );
    Ok(())
}

/// Opens the pipe the host named in `variable`, at identification level
/// so its server cannot act as this launch.
fn open_pipe(variable: &str) -> Result<File> {
    let path = std::env::var(variable);
    let path =
        path.with_context(|| format!("{variable} is not set: this launch has no such pipe"))?;
    let mut options = std::fs::OpenOptions::new();
    options.access_mode(CLIENT_ACCESS);
    options.security_qos_flags(SECURITY_IDENTIFICATION);
    options
        .open(&path)
        .with_context(|| format!("open the pipe {variable} names"))
}

/// The full id of the commit `name` is in `checkout`.
fn commit(checkout: &Path, name: &str) -> Result<String> {
    git(
        checkout,
        &["rev-parse", "--verify", &format!("{name}^{{commit}}")],
    )
}

/// Bundles `HEAD` without the base's history and sends it to the
/// publication broker.
fn publish(checkout: &Path) -> Result<PushReceipt> {
    let base = commit(checkout, BASE_REF);
    let base = base.context("the clone does not name the commit it was made at")?;
    let head = commit(checkout, "HEAD")?;
    ensure!(
        head != base,
        "there is no commit to hand in: commit your work first"
    );
    let prepared = PreparedPush::new(checkout, &head, &[&base], PushKind::Candidate);
    let prepared = prepared.context("bundle the commit")?;
    let mut pipe = open_pipe(PUBLICATION_VARIABLE)?;
    let sent = prepared.send(&mut pipe);
    sent.context("the publication broker did not take the commit")
}

/// Sends `request` to the host on the launch's coordinator pipe and reads
/// its one answer line.
pub(super) fn ask(request: &Value) -> Result<Value> {
    let mut pipe = open_pipe(COORDINATOR_VARIABLE)?;
    pipe.write_all(format!("{request}\n").as_bytes())?;
    let mut line = String::new();
    BufReader::new(pipe.take(MAX_ANSWER)).read_line(&mut line)?;
    serde_json::from_str(&line).context("the host's answer is not JSON")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_request_carries_the_evidence_object_and_nothing_else() {
        let asked = request(br#"{"summary": "s", "handoff": "h"}"#).unwrap();
        let wanted = json!({"op": "submit", "submission": {"summary": "s", "handoff": "h"}});
        assert_eq!(asked, wanted);
        for bad in [&b"[1]"[..], b"not json", b"\"text\""] {
            assert!(request(bad).is_err(), "{bad:?} was taken");
        }
        let long = format!("{{\"summary\": \"{}\"}}", "x".repeat(MAX_INPUT));
        assert!(request(long.as_bytes()).is_err(), "a long file was taken");
    }

    #[test]
    fn an_answer_is_a_submission_or_a_refusal_that_names_its_code() {
        let done = outcome(&json!({"ok": true, "data": {}})).unwrap();
        assert!(done.starts_with("submitted"), "{done}");
        let refused = json!({"ok": false, "error": "read_only", "message": "may only read"});
        let said = outcome(&refused).unwrap_err().to_string();
        assert!(said.contains("(read_only): may only read"), "{said}");
        let empty = outcome(&json!({})).unwrap_err().to_string();
        assert!(empty.contains("no_answer"), "{empty}");
    }
}
