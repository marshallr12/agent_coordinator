//! Why a launch can or cannot start a child process (task f98aae4e).
//!
//! The `spawn-diag` mode starts children with `CreateProcessW`, by their
//! full paths and with nothing inherited: itself twice, the second time to
//! say whether a child is in the launch's package and in a job, and a
//! System32 program. It then opens the machine registry keys process
//! creation reads. Each row is `name=value` on standard
//! output. The mode judges nothing: its reader compares a launch with the
//! `registryRead` capability against one without.

use crate::ffi;
use std::io;

/// Read access to a registry key, as `KEY_READ`.
const KEY_READ: u32 = 0x0002_0019;
/// How long a started child may take to exit.
const CHILD_WAIT_MS: u32 = 20_000;

/// Machine keys the Win32 process-creation path consults, by native path.
const KEYS: [(&str, &str); 7] = [
    (
        "session_manager",
        r"\Registry\Machine\System\CurrentControlSet\Control\Session Manager",
    ),
    (
        "app_cert_dlls",
        r"\Registry\Machine\System\CurrentControlSet\Control\Session Manager\AppCertDlls",
    ),
    (
        "image_options",
        r"\Registry\Machine\Software\Microsoft\Windows NT\CurrentVersion\Image File Execution Options",
    ),
    (
        "app_compat",
        r"\Registry\Machine\Software\Microsoft\Windows NT\CurrentVersion\AppCompatFlags",
    ),
    (
        "safer",
        r"\Registry\Machine\Software\Policies\Microsoft\Windows\Safer\CodeIdentifiers",
    ),
    (
        "side_by_side",
        r"\Registry\Machine\Software\Microsoft\Windows\CurrentVersion\SideBySide",
    ),
    (
        "current_version",
        r"\Registry\Machine\Software\Microsoft\Windows NT\CurrentVersion",
    ),
];

/// Prints every row and returns 0: the rows are the result.
pub fn diagnose() -> i32 {
    match std::env::current_exe() {
        Ok(own) => own_rows(&own.display().to_string()),
        Err(error) => println!("spawn.self=no-own-path:{error}"),
    }
    let shell = super::process::system_tool("cmd.exe").display().to_string();
    println!("spawn.system={}", outcome(start(&shell, "/d /c exit 0")));
    for (name, path) in KEYS {
        println!(
            "key.{name}={}",
            opened(ffi::open_native_key(path, KEY_READ))
        );
    }
    0
}

/// The two rows about a child that is this program at `own`: whether it
/// starts, and whether it finds itself inside this launch's boundary. The
/// second child runs the `child` mode, whose exit status is 0 in this
/// process's package and in a job, 10 outside any AppContainer, 11 in
/// another package and 12 outside a job.
fn own_rows(own: &str) {
    println!("spawn.self={}", outcome(start(own, "exit")));
    let package = super::token::package_sid().unwrap_or_else(|_| "none".to_owned());
    let inside = start(own, &format!("child {package}"));
    println!("spawn.boundary={}", outcome(inside));
}

/// Why a start failed: the Win32 error and the native status behind it.
struct Refusal {
    error: u32,
    status: i32,
}

/// Starts `program` with `arguments` and waits for it; its exit code.
fn start(program: &str, arguments: &str) -> Result<u32, Refusal> {
    let name = ffi::wide(program);
    let mut line = ffi::wide(&format!("\"{program}\" {arguments}"));
    let created = ffi::create_process(&name, &mut line);
    let (process, thread) = created.map_err(|error| Refusal {
        error: error.raw_os_error().unwrap_or(0) as u32,
        // SAFETY: reads a per-thread value; no arguments.
        status: unsafe { ffi::RtlGetLastNtStatus() },
    })?;
    drop(thread);
    Ok(ffi::exit_code(&process, CHILD_WAIT_MS))
}

/// One start as a row value.
fn outcome(started: Result<u32, Refusal>) -> String {
    match started {
        Ok(code) => format!("started,exit:{code}"),
        Err(refusal) => format!(
            "refused,error:{},status:{:#010x}",
            refusal.error, refusal.status
        ),
    }
}

/// One key open as a row value; a refusal keeps its Win32 code.
fn opened(key: io::Result<ffi::Handle>) -> String {
    match key {
        Ok(handle) => {
            // SAFETY: the handle came from a successful open and is closed once.
            unsafe { ffi::NtClose(handle) };
            "opened".to_owned()
        }
        Err(error) => format!("refused,error:{}", crate::report::code(&error)),
    }
}
