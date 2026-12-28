//! An implementer launch's shell prefix through the built program: a
//! command the harness hands over without closing its input gets an empty
//! one, whatever waits on the prefix's own (task `666996db`).
//!
//! The command runs under the pinned shell when `AGENTC_TEST_POSIX_SHELL`
//! names its file, and otherwise under Git for Windows' `sh.exe`, which
//! every machine that builds this has. No launch is made: the prefix is run
//! as this account, which does not matter to what it reads.
#![cfg(windows)]

use agentc_supervisor::candidate::form::{git_bash_path, recorded};
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

/// Names the pinned POSIX shell's file on this host.
const SHELL: &str = "AGENTC_TEST_POSIX_SHELL";

/// The shell the commands run under.
fn shell() -> PathBuf {
    if let Some(pinned) = std::env::var_os(SHELL) {
        return pinned.into();
    }
    let found = Command::new("git").arg("--exec-path").output().unwrap();
    let path = PathBuf::from(String::from_utf8(found.stdout).unwrap().trim());
    // <root>\mingw64\libexec\git-core
    path.ancestors().nth(3).unwrap().join(r"bin\sh.exe")
}

/// Runs the prefix on `argument` as made by `form` from the quoted
/// `command`, with a line of text waiting on its standard input.
fn prefixed(command: &str, form: impl Fn(String) -> String) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let (temp, clone) = (dir.path().join("tmp"), dir.path().join("clone"));
    std::fs::create_dir(&temp).unwrap();
    std::fs::create_dir(&clone).unwrap();
    let text = temp.display().to_string();
    let cwd = format!("{}/claude-1a2b-cwd", git_bash_path(&text).unwrap());
    let argument = form(recorded("/c/none/s.sh", &text, command, &cwd));
    let mut child = Command::new(env!("CARGO_BIN_EXE_agentc-supervisor"))
        .args(["windows-launch-shell", "--shell"])
        .arg(shell())
        .args(["--temp", &text, "--clone"])
        .arg(&clone)
        .args(["--", &argument])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The prefix never reads it, so it may be gone before the write.
    let _ = child.stdin.take().unwrap().write_all(b"leaked\n");
    child.wait_with_output().unwrap()
}

/// What `output` says, its line ends made plain.
fn said(output: &Output) -> String {
    let error = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{:?}: {error}", output.status);
    String::from_utf8_lossy(&output.stdout).replace('\r', "")
}

#[test]
fn a_command_with_its_input_left_open_reads_nothing_from_the_prefix() {
    let open = |argument: String| argument.replace(" < /dev/null && pwd", " && pwd");
    let both = "'echo \"[$(cat)]\"; cat <<E\nheld\nE'";
    assert_eq!(said(&prefixed(both, open)), "[]\nheld\n");
    let command = "'echo \"[$(cat)]\"'";
    assert_eq!(said(&prefixed(command, |argument| argument)), "[]\n");
}

#[test]
fn a_command_added_where_the_redirection_was_is_refused_and_does_not_run() {
    let added = |argument: String| argument.replace(" < /dev/null && pwd", "; echo ran && pwd");
    let refused = prefixed("'true'", added);
    assert_eq!(refused.status.code(), Some(126));
    assert!(refused.stdout.is_empty(), "{refused:?}");
}
