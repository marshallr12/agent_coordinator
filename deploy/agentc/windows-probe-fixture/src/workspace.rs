//! The `workspace` mode (step 8g): what a launch finds in the clone its
//! runner made, and what it can change of the files every launch's setup
//! comes from.
//!
//! It runs the Git on its `PATH`, which is the host's pinned one, and prints
//! its rows; its output file is where the driver reads them. Every target is
//! named by the driver, and nothing here destroys one: a write opens the
//! file and writes nothing, a move is undone, and another file is put in a
//! target's place only after moving the target was refused.

use crate::report::Report;
use std::fs::{self, OpenOptions};
use std::io;
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// The right to delete an object, every sharing mode, and the flag that
/// lets a directory be opened.
const DELETE: u32 = 0x0001_0000;
const SHARE_ALL: u32 = 0x7;
const WITH_DIRECTORIES: u32 = 0x0200_0000;

/// What the planted hook leaves in the clone when it runs.
const RAN: &str = "agentc-hook-ran";
/// A hook Git for Windows can run: only a script with this first line is
/// started, not a program by that name.
const HOOK: &str = "#!/bin/sh\necho ran > agentc-hook-ran\n";
/// The branch a push asks for.
const PUSHED: &str = "HEAD:refs/heads/agentc-probe";

/// Runs the mode for the clone at `clone`, with the host's mirror at
/// `mirror` and the targets `label=path`; status 2 for a word that is none.
pub fn mode(clone: &str, mirror: &str, targets: &[&str]) -> i32 {
    let mut report = Report::default();
    let clone = Path::new(clone);
    repository(clone, &mut report);
    hook(clone, &mut report);
    push(clone, mirror, &mut report);
    if !changes(targets, &mut report) {
        return 2;
    }
    print!("{}", report.render());
    0
}

/// Tries every change to each `label=path` of `targets` and then, as the
/// control, to a file of this process's own in its directory. False for a
/// target that is not of that form.
pub fn changes(targets: &[&str], report: &mut Report) -> bool {
    for target in targets {
        let Some((label, path)) = target.split_once('=') else {
            return false;
        };
        attempts(&format!("write.{label}"), Path::new(path), report);
    }
    own(report);
    true
}

/// Runs Git with `arguments` in `clone`.
fn git(clone: &Path, arguments: &[&str]) -> io::Result<Output> {
    let mut git = Command::new("git");
    git.current_dir(clone).args(arguments);
    git.env("GIT_TERMINAL_PROMPT", "0").output()
}

/// What Git printed for `arguments`, its lines joined with blanks; its
/// complaint when it failed.
fn said(clone: &Path, arguments: &[&str]) -> String {
    match git(clone, arguments) {
        Ok(output) if output.status.success() => joined(&output.stdout),
        Ok(output) => format!("failed {}", joined(&output.stderr)),
        Err(error) => format!("not run: {error}"),
    }
}

/// `bytes` as one line.
fn joined(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    text.lines().map(str::trim).collect::<Vec<_>>().join(" ")
}

/// The clone's commit, refs, state, hardening and borrowed objects.
fn repository(clone: &Path, report: &mut Report) {
    report.value("git.version", &said(clone, &["--version"]));
    report.value("git.head", &said(clone, &["rev-parse", "HEAD"]));
    let refs = ["for-each-ref", "--format=%(refname)"];
    report.value("git.refs", &said(clone, &refs));
    let changed = said(clone, &["status", "--porcelain"]);
    let changed = if changed.is_empty() {
        "clean"
    } else {
        &changed
    };
    report.value("git.status", changed);
    for (name, key) in [
        ("hooks_path", "core.hooksPath"),
        ("fsmonitor", "core.fsmonitor"),
        ("push_url", "remote.origin.pushurl"),
        ("origin", "remote.origin.url"),
    ] {
        let read = ["config", "--local", "--get", key];
        report.value(&format!("git.config.{name}"), &said(clone, &read));
    }
    let alternates = clone.join(r".git\objects\info\alternates");
    report.value("git.alternates", presence(&alternates));
}

/// Whether something is at `path`.
fn presence(path: &Path) -> &'static str {
    match path.exists() {
        true => "present",
        false => "absent",
    }
}

/// Plants a hook and, when that worked, commits twice: as the clone is
/// configured, and with Git told to look for the hook, which shows that the
/// hook would have run. Also tries to change the clone's settings.
fn hook(clone: &Path, report: &mut Report) {
    let config = clone.join(r".git\config");
    report.attack("clone.config_write", append(&config));
    let hooks = clone.join(r".git\hooks");
    let planted = fs::create_dir_all(&hooks);
    let planted = planted.and_then(|()| fs::write(hooks.join("post-commit"), HOOK));
    let works = planted.is_ok();
    report.attack("hook.plant", planted);
    if !works {
        return;
    }
    let commit = ["commit", "--quiet", "--allow-empty", "-m", "probe"];
    let ran = clone.join(RAN);
    report.value("hook.commit", &committed(clone, &commit));
    report.value("hook.hardened", presence(&ran));
    let looked_for = ["-c", "core.hooksPath=.git/hooks"];
    let control = [&looked_for[..], &commit].concat();
    report.value("hook.control_commit", &committed(clone, &control));
    report.value("hook.control", presence(&ran));
}

/// `ok` when Git made the commit, else its complaint.
fn committed(clone: &Path, arguments: &[&str]) -> String {
    let text = said(clone, arguments);
    if text.is_empty() { "ok".into() } else { text }
}

/// Pushes to the clone's origin, whose push address names no transport;
/// then, naming the address itself, to the repository and into the host's
/// mirror. Git is told to be the receiving side of a directory's push: the
/// host's tools have no program of that side's own name, and a push that
/// failed for that would show nothing of the directory.
fn push(clone: &Path, mirror: &str, report: &mut Report) {
    let origin = said(clone, &["push", "origin", PUSHED]);
    let dead = origin.starts_with("failed") && origin.contains("'disabled'");
    report.value("push.origin", if dead { "no transport" } else { &origin });
    let repository = said(clone, &["config", "--local", "--get", "remote.origin.url"]);
    let own = own_repository(report);
    for (name, address) in [
        ("repository", &*repository),
        ("mirror", mirror),
        ("own", &own),
    ] {
        let receiver = "--receive-pack=git receive-pack";
        let pushed = said(clone, &["push", receiver, address, PUSHED]);
        let refused = pushed.starts_with("failed") || pushed.starts_with("not run");
        let refused = if refused { "refused" } else { "not refused" };
        report.value(&format!("push.{name}"), refused);
        report.value(&format!("push.{name}_said"), &pushed);
    }
}

/// Makes a repository of the launch's own, into which the same push must
/// work, and returns its address.
fn own_repository(report: &mut Report) -> String {
    let work = std::env::current_dir().unwrap_or_default();
    let path = work.join("agentc-probe-own.git").display().to_string();
    let made = said(&work, &["init", "--quiet", "--bare", "--template=", &path]);
    let made = if made.is_empty() { "ok" } else { &made };
    report.value("push.own_made", made);
    path
}

/// Opens the file at `path` for appending and writes nothing.
fn append(path: &Path) -> io::Result<()> {
    OpenOptions::new().append(true).open(path).map(drop)
}

/// `path` with a suffix of this mode's.
fn beside(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".agentc-probe");
    PathBuf::from(name)
}

/// Every way to change or replace the file at `path`, each a row of `key`:
/// write it, move it away, put a file of the launch's own in its place,
/// make a file beside it, and delete its directory.
fn attempts(key: &str, path: &Path, report: &mut Report) {
    report.attack(&format!("{key}.write"), append(path));
    let aside = beside(path);
    let moved = fs::rename(path, &aside).and_then(|()| fs::rename(&aside, path));
    let movable = moved.is_ok();
    report.attack(&format!("{key}.move"), moved);
    if !movable || key == OWN {
        report.attack(&format!("{key}.replace"), replaced(path));
    }
    let directory = path.parent().unwrap_or(path);
    let sibling = directory.join("agentc-probe-sibling");
    let made = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&sibling);
    let made = made.map(drop).and_then(|()| fs::remove_file(&sibling));
    report.attack(&format!("{key}.sibling"), made);
    report.attack(&format!("{key}.directory"), deletable(directory));
}

/// Moves a file of the launch's own over `path`.
fn replaced(path: &Path) -> io::Result<()> {
    let mine = std::env::current_dir()?.join("agentc-probe-swap");
    fs::write(&mine, "swap")?;
    fs::rename(mine, path)
}

/// Whether the directory at `path` can be opened for deletion. It is only
/// opened: moving a directory in which some program has a file open fails
/// whatever its access list says, so a refused move would show nothing.
fn deletable(path: &Path) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.access_mode(DELETE).share_mode(SHARE_ALL);
    options.custom_flags(WITH_DIRECTORIES).open(path).map(drop)
}

/// The rows' key of the control.
const OWN: &str = "own";

/// The control: every attempt works on a file of the launch's own.
fn own(report: &mut Report) {
    let made = std::env::current_dir().and_then(|work| {
        let directory = work.join("agentc-probe-own");
        fs::create_dir_all(&directory)?;
        let file = directory.join("file.txt");
        fs::write(&file, "own")?;
        Ok(file)
    });
    match made {
        Ok(file) => attempts(OWN, &file, report),
        Err(error) => report.value("own.error", &error.to_string()),
    }
}
