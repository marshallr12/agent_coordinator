//! The shell prefix of a launch that has no candidate: an implementer's
//! (step 8d).
//!
//! The recorded harness build runs each Bash command through its shell with
//! one argument in a fixed form, which the pinned shell cannot run as it
//! stands (it ends with status 2). A reviewer's prefix sends the command in
//! that argument to its candidate ([`super::candidate_shell`]). An
//! implementer has no candidate: its commands are its own work, in its own
//! boundary. This prefix makes the same decision before anything runs
//! ([`crate::candidate::shim::plan`]): an argument that is not the recorded
//! form, a hook among them, or a cwd file outside the launch's temp is
//! refused with status 126. An accepted command runs under the pinned shell
//! in the launch's clone, with the launch's own token and nothing added,
//! and its output goes straight to the harness. The harness's shell hands
//! this program its streams in the C runtime's table only, so the
//! subcommand adopts them first ([`super::crt_streams::adopt`]).
//!
//! The command does not get the provider credential the harness holds in
//! its environment ([`WITHHELD`]): it needs none, and a command's output is
//! kept in logs and transcripts. This is not a boundary: the command runs
//! with the harness's own token and package.
//!
//! A command's `TEMP` is a short directory of the launch's own, as a
//! candidate's is ([`command_text`]).
//!
//! As the reviewer's shim does, it writes the clone's path into the
//! harness's cwd file itself, so a `cd` in one command does not carry to
//! the next.
use crate::candidate::form::{candidate_script, single_quoted};
use crate::candidate::shim::{self, REFUSED_STATUS};
use crate::profile::CLAUDE_TOKEN_ENV;
use anyhow::{Context, Result, anyhow};
use std::path::{Path, PathBuf};
use std::process::Stdio;

/// The variables a command is started without: the provider credential in
/// either form the harness takes it.
pub const WITHHELD: [&str; 2] = [CLAUDE_TOKEN_ENV, "ANTHROPIC_API_KEY"];
/// The file in a launch's control directory that an implementer's harness
/// is given as its shell prefix.
pub const SCRIPT_NAME: &str = "launch-shell";

/// What the planner fixed for one launch's local shell.
#[derive(Debug, Clone)]
pub struct Local {
    /// The pinned POSIX shell: a program that runs the script file given
    /// as its one argument.
    pub shell: PathBuf,
    /// The launch's temp, where the harness keeps its cwd file and each
    /// command's script is written.
    pub temp: String,
    /// The launch's clone, which every command starts in.
    pub clone: String,
}

/// Runs the harness's `arguments` in the launch itself and returns the
/// status for the harness. A refusal is printed and is status 126.
pub fn run(local: &Local, arguments: &[String]) -> u32 {
    match call(local, arguments) {
        Ok(status) => status,
        Err(error) => {
            eprintln!("launch-shell: refused: {error:#}");
            REFUSED_STATUS
        }
    }
}

/// Plans, runs the command and resets the cwd file. Nothing runs unless
/// the plan is accepted.
fn call(local: &Local, arguments: &[String]) -> Result<u32> {
    let plan = shim::plan(arguments, &local.temp, &local.clone).map_err(|why| anyhow!(why))?;
    let script = script_file(&local.temp);
    let text = command_text(&local.clone, &plan.command)?;
    std::fs::write(&script, text).context("write the command file")?;
    let status = shell_status(local, &script);
    let _ = std::fs::remove_file(&script);
    std::fs::write(&plan.cwd_file, &plan.cwd_text).context("write the harness cwd file")?;
    status
}

/// A new command file's path in `temp`.
fn script_file(temp: &str) -> PathBuf {
    let name = format!("agentc-call-{}.sh", uuid::Uuid::new_v4().simple());
    Path::new(temp).join(name)
}

/// The text of a command file: `command` with its `TEMP` set to the
/// directory `tmp` beside `clone`, in the launch's working directory, which
/// this makes. The `TEMP` Windows gives a package's process is some 70
/// characters deeper, and with it Git cannot write its objects nor a socket
/// be bound below it. Windows sets the variable again in every process it
/// starts in a package, so only the command file can change it.
fn command_text(clone: &str, command: &str) -> Result<String> {
    let work = Path::new(clone)
        .parent()
        .context("the clone has no parent")?;
    let temp = work.join("tmp");
    std::fs::create_dir_all(&temp).context("make the command's temp")?;
    let temp = single_quoted(&temp.display().to_string());
    let command = candidate_script(command);
    Ok(format!("export TEMP={temp} TMP={temp}\n{command}\n"))
}

/// Runs the shell on `script` in the clone, with this process's
/// environment less [`WITHHELD`], no standard input, and this process's
/// output and error, to its end.
fn shell_status(local: &Local, script: &Path) -> Result<u32> {
    let mut shell = std::process::Command::new(&local.shell);
    shell.arg(script).current_dir(&local.clone);
    shell.stdin(Stdio::null());
    for name in WITHHELD {
        shell.env_remove(name);
    }
    let status = shell.status().context("start the shell")?;
    // Windows statuses are unsigned; a process always has one.
    Ok(status.code().map_or(1, |code| code as u32))
}

/// The text of an implementer launch's prefix script: it hands the
/// harness's arguments, unchanged, to `program`'s local shell subcommand.
/// The shell that runs it knows `C:/a/b` paths and not `/c/a/b`.
pub fn script(program: &str, shell: &str, temp: &str, clone: &str) -> String {
    let forward = |path: &str| single_quoted(&path.replace('\\', "/"));
    let (program, shell) = (forward(program), forward(shell));
    let (temp, clone) = (single_quoted(temp), single_quoted(clone));
    format!(
        "#!/bin/sh\nexec {program} windows-launch-shell --shell {shell} --temp {temp} \
         --clone {clone} -- \"$@\"\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::candidate::form;

    /// A local shell whose temp and clone are fresh directories; the shell
    /// is one that does not exist.
    fn local(dir: &tempfile::TempDir) -> Local {
        let (temp, clone) = (dir.path().join("tmp"), dir.path().join("clone"));
        std::fs::create_dir_all(&temp).unwrap();
        std::fs::create_dir_all(&clone).unwrap();
        Local {
            shell: dir.path().join("no-such-shell.exe"),
            temp: temp.display().to_string(),
            clone: clone.display().to_string(),
        }
    }

    /// The harness's argument for the quoted `command`, its cwd file in
    /// `local`'s temp.
    fn argument(local: &Local, command: &str) -> String {
        let cwd = format!(
            "{}/claude-1a2b-cwd",
            form::git_bash_path(&local.temp).unwrap()
        );
        form::recorded("/c/s.sh", &local.temp, command, &cwd)
    }

    #[test]
    fn an_argument_that_is_not_the_recorded_form_is_status_126_and_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let local = local(&dir);
        assert_eq!(run(&local, &["echo hook".into()]), REFUSED_STATUS);
        assert_eq!(run(&local, &[]), REFUSED_STATUS);
        let refused = call(&local, &["echo hook".into()]).unwrap_err();
        assert_eq!(refused.to_string(), form::NOT_THE_FORM);
        let left: Vec<_> = std::fs::read_dir(&local.temp).unwrap().collect();
        assert!(left.is_empty(), "{left:?}");
    }

    #[test]
    fn a_shell_that_does_not_start_is_refused_and_its_command_file_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let local = local(&dir);
        let refused = call(&local, &[argument(&local, "'true'")]).unwrap_err();
        assert!(
            format!("{refused:#}").contains("start the shell"),
            "{refused:#}"
        );
        let left: Vec<_> = std::fs::read_dir(&local.temp).unwrap().flatten().collect();
        let names: Vec<_> = left.iter().map(|entry| entry.file_name()).collect();
        // Only the cwd file, which is reset whatever the command did.
        assert_eq!(names, ["claude-1a2b-cwd"], "{names:?}");
    }

    #[test]
    fn a_commands_temp_is_made_beside_the_clone_and_set_before_it_runs() {
        let dir = tempfile::tempdir().unwrap();
        let clone = dir.path().join("clone").display().to_string();
        let text = command_text(&clone, "cargo test").unwrap();
        let temp = dir.path().join("tmp");
        assert!(temp.is_dir());
        let set = single_quoted(&temp.display().to_string());
        let (exports, command) = text.split_once('\n').unwrap();
        assert_eq!(exports, format!("export TEMP={set} TMP={set}"));
        assert_eq!(command, "eval 'cargo test' < /dev/null\n");
    }

    #[test]
    fn the_prefix_script_hands_every_argument_to_the_local_shell_subcommand() {
        let text = script(
            r"C:\t\agentc-supervisor.exe",
            r"C:\t\sh.exe",
            r"C:\w\tmp",
            r"C:\w\it's",
        );
        assert_eq!(
            text,
            "#!/bin/sh\nexec 'C:/t/agentc-supervisor.exe' windows-launch-shell --shell \
             'C:/t/sh.exe' --temp 'C:\\w\\tmp' --clone 'C:\\w\\it'\\''s' -- \"$@\"\n"
        );
    }
}
