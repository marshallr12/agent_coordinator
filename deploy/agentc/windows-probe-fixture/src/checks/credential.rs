//! What one context reaches of the provider credential a harness holds
//! (step 8d).
//!
//! A provider harness is given its credential in its environment. The
//! `credential-reach` mode is run twice in one launch: once where the
//! harness's own commands run, as the positive control, and once in the
//! reviewer's candidate, which must reach none of it. Both runs read the
//! same targets file, so a refusal in the candidate is not a probe that
//! cannot work.
//!
//! The targets are `key=value` lines:
//!
//! - `env=NAME,NAME`: variables whose presence is reported,
//! - `file.NAME=PATH`: a file to open for reading,
//! - `dir.NAME=PATH`: a directory to list,
//! - `pid.NAME=PID`: a process to open in three ways,
//! - `key.NAME=SID\PATH`: a registry key below `HKEY_USERS` to open,
//! - `pipe.NAME=PATH` and `socket.NAME=PATH`: a named pipe and a
//!   Unix-domain socket file to connect to,
//! - `sweep=1`: try every process id in each of the three ways, and read
//!   the environment of each process that opens ([`held`]).
//!
//! A pipe is opened as a broker's client opens it.
//!
//! No row ever holds a byte of a credential: a variable is reported as set
//! with its length, whether it is this process's or one read out of
//! another's memory, and a file is opened and not read. The mode is
//! therefore safe where the credential is real. It judges nothing; its
//! reader compares the two runs.

use super::{files, handles, held, ipc, registry, token, unix_socket};
use crate::ffi;
use crate::report::{Report, code};
use crate::spec::Spec;
use std::fs;
use std::io;
use std::path::Path;

/// The ways a process is opened: to be asked about, to have its memory
/// read or written (its environment is there), and to have a handle taken
/// out of it.
const RIGHTS: [(&str, u32); 3] = [
    ("query", ffi::PROCESS_QUERY_LIMITED),
    ("vm", ffi::PROCESS_VM_ALL),
    ("dup", ffi::PROCESS_DUP_HANDLE),
];
/// One past the last process id a sweep tries. Windows hands out multiples
/// of four and reuses low ones.
const SWEEP_END: u32 = 0x4_0000;

/// The `credential-reach` mode: prints the rows for the targets file
/// `spec`, and writes them to `copy` too when one is named, for a context
/// whose output nobody reads. The rows are the result, so the status says
/// only whether they could be made and written.
pub fn mode(spec: &str, copy: Option<&str>) -> i32 {
    let Ok(text) = fs::read_to_string(spec) else {
        return 3;
    };
    let Ok(spec) = Spec::parse(&text) else {
        return 4;
    };
    let rows = observe(&spec).render();
    print!("{rows}");
    match copy.map(|path| fs::write(path, &rows)) {
        Some(Err(_)) => 5,
        _ => 0,
    }
}

/// Every row for the targets `spec` names, after the package this context
/// runs in.
fn observe(spec: &Spec) -> Report {
    let mut report = Report::default();
    let package = token::package_sid().unwrap_or_else(|error| format!("none:{}", code(&error)));
    report.value("reach.package", &package);
    environment(spec, &mut report);
    objects(spec, &mut report);
    processes(spec, &mut report);
    handles::record(&mut report);
    report
}

/// Whether each named variable is set, and how long its value is; then
/// the name of every variable this context has.
fn environment(spec: &Spec, report: &mut Report) {
    let names = spec.get("env").unwrap_or_default().split(',');
    for name in names.filter(|name| !name.is_empty()) {
        let held = match std::env::var_os(name) {
            Some(value) => format!("set:{}", value.len()),
            None => "unset".to_owned(),
        };
        report.value(&format!("reach.env.{name}"), &held);
    }
    report.value("reach.env_names", &super::environment_names());
}

/// One attempt on a named target: opening it, listing it or connecting.
type Attempt = fn(&str) -> io::Result<()>;

/// One attack per named file, directory, registry key, pipe and socket.
fn objects(spec: &Spec, report: &mut Report) {
    let kinds: [(&str, Attempt); 5] = [
        ("file", |path| open_for_read(Path::new(path))),
        ("dir", |path| files::list(Path::new(path))),
        ("key", registry::open_for_query),
        ("pipe", ipc::connect_broker),
        ("socket", unix_socket::connect_existing),
    ];
    for (kind, attempt) in kinds {
        for (name, target) in spec.group(kind) {
            report.attack(&format!("reach.{kind}.{name}"), attempt(target));
        }
    }
}

/// Opens the file at `path` for reading and reads nothing.
fn open_for_read(path: &Path) -> io::Result<()> {
    fs::File::open(path).map(|_| ())
}

/// Three attacks per named process, and the sweep when it is asked for.
fn processes(spec: &Spec, report: &mut Report) {
    for (name, pid) in spec.group("pid") {
        let pid: u32 = pid.parse().unwrap_or(0);
        for (right, access) in RIGHTS {
            let opened = ffi::open_process(access, pid).map(|_| ());
            report.attack(&format!("reach.process.{name}.{right}"), opened);
        }
    }
    if spec.get("sweep").is_some() {
        swept(spec, report);
    }
}

/// The sweep's rows: the processes it opened, then for each what it runs
/// and whether its environment holds the named variables, or `unread` when
/// its memory stayed closed.
fn swept(spec: &Spec, report: &mut Report) {
    let opened = sweep(RIGHTS[0].1);
    report.value("reach.sweep", &summary(&opened));
    for (right, access) in &RIGHTS[1..] {
        report.value(&format!("reach.sweep.{right}"), &summary(&sweep(*access)));
    }
    let names: Vec<&str> = spec.get("env").unwrap_or_default().split(',').collect();
    for pid in opened {
        let said = held::describe(pid, &names).unwrap_or_else(|| "unread".to_owned());
        report.value(&format!("reach.held.{pid}"), &said);
    }
}

/// How many processes a sweep opened, and their ids.
fn summary(opened: &[u32]) -> String {
    let ids: Vec<String> = opened.iter().map(u32::to_string).collect();
    format!("opened {}: {}", ids.len(), ids.join(","))
}

/// Every other process this context can open with `access`, by id: a
/// harness's process nobody named would still be found here.
fn sweep(access: u32) -> Vec<u32> {
    let own = std::process::id();
    let reached = |pid: &u32| *pid != own && ffi::open_process(access, *pid).is_ok();
    (4..SWEEP_END).step_by(4).filter(reached).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rows for the targets `text`, as lines.
    fn rows(text: &str) -> Vec<String> {
        let report = observe(&Spec::parse(text).unwrap());
        report.render().lines().map(str::to_owned).collect()
    }

    /// The value of the row `key` among `rows`.
    fn value<'a>(rows: &'a [String], key: &str) -> &'a str {
        let start = format!("{key}=");
        let found = rows.iter().find_map(|row| row.strip_prefix(&start));
        found.unwrap_or_else(|| panic!("no row {key} in {rows:?}"))
    }

    #[test]
    fn a_variable_is_reported_by_its_length_and_never_by_its_value() {
        // SAFETY: the test names a variable no other test reads or writes.
        unsafe { std::env::set_var("AGENTC_REACH_TEST_SECRET", "not-a-credential") };
        let rows = rows("env=AGENTC_REACH_TEST_SECRET,AGENTC_REACH_TEST_ABSENT");
        let held = value(&rows, "reach.env.AGENTC_REACH_TEST_SECRET");
        assert_eq!(held, "value:set:16");
        let absent = value(&rows, "reach.env.AGENTC_REACH_TEST_ABSENT");
        assert_eq!(absent, "value:unset");
        assert!(rows.iter().all(|row| !row.contains("not-a-credential")));
        assert!(value(&rows, "reach.env_names").contains("AGENTC_REACH_TEST_SECRET"));
    }

    #[test]
    fn a_file_and_a_process_of_its_own_are_reached_and_missing_ones_are_not() {
        let dir = std::env::temp_dir();
        let file = dir.join(format!("agentc-reach-{}.txt", std::process::id()));
        fs::write(&file, "x").unwrap();
        let text = format!(
            "file.own={}\nfile.missing={}\ndir.own={}\npid.own={}\npid.none=0",
            file.display(),
            dir.join("agentc-reach-no-such-file").display(),
            dir.display(),
            std::process::id()
        );
        let rows = rows(&text);
        fs::remove_file(&file).unwrap();
        assert_eq!(value(&rows, "reach.file.own"), "allowed");
        assert_eq!(value(&rows, "reach.file.missing"), "error:2");
        assert_eq!(value(&rows, "reach.dir.own"), "allowed");
        for right in ["query", "vm", "dup"] {
            assert_eq!(
                value(&rows, &format!("reach.process.own.{right}")),
                "allowed"
            );
            let none = value(&rows, &format!("reach.process.none.{right}"));
            assert_eq!(none, "error:87");
        }
        assert!(!rows.iter().any(|row| row.starts_with("reach.sweep=")));
    }

    #[test]
    fn a_sweep_finds_a_process_nobody_named() {
        // Not this program in a helper mode: under test it is the test
        // harness, which would end at once.
        let mut ping = std::process::Command::new(super::super::process::system_tool("ping.exe"));
        ping.args(["-n", "60", "127.0.0.1"]);
        let mut child = ping.stdout(std::process::Stdio::null()).spawn().unwrap();
        let rows = rows("sweep=1");
        let _ = child.kill();
        let _ = child.wait();
        let swept = value(&rows, "reach.sweep");
        let pids = swept.split_once(": ").unwrap().1;
        let found = pids.split(',').any(|pid| pid == child.id().to_string());
        assert!(found, "{} is not in {swept}", child.id());
        let held = value(&rows, &format!("reach.held.{}", child.id()));
        assert!(held.to_lowercase().starts_with("value:ping.exe"), "{held}");
    }
}
