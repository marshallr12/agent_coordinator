//! The `commands` mode (step 8i): runs commands the way the harness runs
//! its Bash tool, and the `changes` mode, which is one of those commands.
//!
//! The harness's shell runs the launch's prefix script with one argument in
//! a recorded form. The driver writes that argument for each command; this
//! mode hands it to the same script with the same shell, so an
//! implementer's command runs in its launch and a reviewer's in its
//! candidate. What a command prints goes to the launch's output between two
//! marker lines, the second with its status and its time.

use crate::report::Report;
use crate::workspace;
use std::io::Write;
use std::process::Command;
use std::time::Instant;

/// Starts every marker line.
const MARKER: &str = "=== agentc-step";

/// Runs each `label argument` pair of `steps` with `shell` and the script
/// `prefix`, all of them whatever the earlier ones did. Status 2 for a
/// label without an argument.
pub fn mode(shell: &str, prefix: &str, steps: &[&str]) -> i32 {
    // Windows names the launch's temp in its environment and makes nothing
    // there. The prefix writes its files in it, as a harness's would.
    let _ = std::fs::create_dir_all(std::env::temp_dir());
    for step in steps.chunks(2) {
        let [label, argument] = step else { return 2 };
        say(&format!("{MARKER} {label} begin"));
        let asked = Instant::now();
        let status = run(shell, prefix, argument);
        let seconds = asked.elapsed().as_secs();
        say(&format!("\n{MARKER} {label} end {status} {seconds}"));
    }
    0
}

/// Prints `line` at once, before the next command's own output.
fn say(line: &str) {
    println!("{line}");
    let _ = std::io::stdout().flush();
}

/// Runs the prefix with the one `argument` and returns its status.
fn run(shell: &str, prefix: &str, argument: &str) -> String {
    let ran = Command::new(shell).arg(prefix).arg(argument).status();
    match ran {
        Ok(status) => status.code().map_or("none".into(), |code| code.to_string()),
        Err(error) => format!("not-started:{}", crate::report::code(&error)),
    }
}

/// Tries every change to the `targets`, each `label=path`, and to a file of
/// its own in `directory`, which it makes; prints the rows.
pub fn changes(directory: &str, targets: &[&str]) -> i32 {
    let entered = std::fs::create_dir_all(directory);
    if entered
        .and_then(|()| std::env::set_current_dir(directory))
        .is_err()
    {
        return 3;
    }
    let mut report = Report::default();
    if !workspace::changes(targets, &mut report) {
        return 2;
    }
    print!("{}", report.render());
    0
}
