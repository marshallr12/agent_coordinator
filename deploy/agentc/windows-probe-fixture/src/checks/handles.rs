//! What this process holds handles to (step 8d).
//!
//! A credential can reach a contained process without that process opening
//! anything: as a handle it inherited or was handed. So the handles are
//! read from the process's own handle table, never guessed (a guessed
//! value ends a process in an AppContainer with an invalid-handle
//! exception), and three rows say what is there:
//!
//! - `reach.handles`: how many handles of each kind,
//! - `reach.handle_processes`: the id of every other process a process or
//!   thread handle belongs to,
//! - `reach.handle_files`: the path of every disk file held open.
//!
//! Only a disk file's name is asked for: asking a pipe for its name can
//! wait forever.

use crate::ffi;
use crate::report::Report;
use std::collections::BTreeMap;
use std::ffi::c_void;

/// `ProcessHandleInformation`: a count, a reserved word, then one entry
/// per handle.
const HANDLE_INFORMATION: u32 = 51;
/// The words of one entry; the first is the handle's value.
const WORDS_PER_ENTRY: usize = 5;
/// The most handles the snapshot has room for.
const MOST_HANDLES: usize = 16_384;
/// `ObjectTypeInformation`: starts with the kind's name as a counted
/// string, whose text follows in the same buffer.
const TYPE_INFORMATION: u32 = 2;
/// A file on a disk, as `GetFileType` reports it.
const FILE_TYPE_DISK: u32 = 1;

/// What the handle table held, sorted.
#[derive(Default)]
struct Held {
    /// How many handles of each kind.
    kinds: BTreeMap<String, usize>,
    /// The other processes a process or thread handle belongs to.
    processes: Vec<u32>,
    /// The disk files held open.
    files: Vec<String>,
}

/// Records the three rows, or `unreadable` with the status when Windows
/// would not show this process its own table.
pub fn record(report: &mut Report) {
    let held = match own_handles() {
        Ok(handles) => sorted(&handles),
        Err(status) => {
            report.value("reach.handles", &format!("unreadable:{status:#x}"));
            return;
        }
    };
    let kinds: Vec<String> = held.kinds.iter().map(|(k, n)| format!("{k}:{n}")).collect();
    let processes: Vec<String> = held.processes.iter().map(u32::to_string).collect();
    report.value("reach.handles", &kinds.join(","));
    report.value("reach.handle_processes", &processes.join(","));
    report.value("reach.handle_files", &held.files.join(" | "));
}

/// Sorts `handles` by kind and keeps what a process, thread or disk file
/// handle leads to.
fn sorted(handles: &[usize]) -> Held {
    let mut held = Held::default();
    for &value in handles {
        let handle = value as ffi::Handle;
        let kind = kind(handle).unwrap_or_else(|| "unknown".to_owned());
        match kind.as_str() {
            "Process" => held.processes.extend(other(process_of(handle))),
            "Thread" => held.processes.extend(other(thread_process(handle))),
            "File" => held.files.extend(disk_path(handle)),
            _ => {}
        }
        *held.kinds.entry(kind).or_default() += 1;
    }
    held.processes.sort_unstable();
    held.processes.dedup();
    held.files.sort();
    held
}

/// `pid` unless it is this process's own or none.
fn other(pid: u32) -> Option<u32> {
    (pid != 0 && pid != std::process::id()).then_some(pid)
}

/// The process a process handle is for; 0 when Windows will not say.
fn process_of(handle: ffi::Handle) -> u32 {
    // SAFETY: the value is a handle of this process, from its own table.
    unsafe { ffi::GetProcessId(handle) }
}

/// The process a thread handle's thread belongs to; 0 when Windows will
/// not say.
fn thread_process(handle: ffi::Handle) -> u32 {
    // SAFETY: as in `process_of`.
    unsafe { ffi::GetProcessIdOfThread(handle) }
}

/// The value of every handle this process holds, from its own handle
/// table, or the status of the refused query.
fn own_handles() -> Result<Vec<usize>, i32> {
    let mut words = vec![0_usize; 2 + WORDS_PER_ENTRY * MOST_HANDLES];
    let bytes = (words.len() * size_of::<usize>()) as u32;
    let mut returned = 0_u32;
    // SAFETY: the buffer is writable for `bytes` bytes and aligned for the
    // words Windows writes into it.
    let status = unsafe {
        let (buffer, process) = (words.as_mut_ptr().cast(), ffi::GetCurrentProcess());
        ffi::NtQueryInformationProcess(process, HANDLE_INFORMATION, buffer, bytes, &mut returned)
    };
    if status != 0 {
        return Err(status);
    }
    let entries = words[2..].chunks(WORDS_PER_ENTRY).take(words[0]);
    Ok(entries.map(|entry| entry[0]).collect())
}

/// The kind of object `handle` is for, such as `File` or `Process`.
fn kind(handle: ffi::Handle) -> Option<String> {
    let mut words = [0_usize; 64];
    let bytes = size_of_val(&words) as u32;
    let buffer: *mut c_void = words.as_mut_ptr().cast();
    // SAFETY: the buffer is writable for `bytes` bytes and word-aligned.
    let status = unsafe {
        ffi::NtQueryObject(
            handle,
            TYPE_INFORMATION,
            buffer,
            bytes,
            std::ptr::null_mut(),
        )
    };
    if status != 0 {
        return None;
    }
    // The counted string: its length in bytes in the first 16 bits, then
    // a pointer to its text, which Windows put later in `words`.
    let (length, text) = ((words[0] & 0xffff) / 2, words[1] as *const u16);
    // SAFETY: Windows wrote `length` UTF-16 units at `text`, inside `words`.
    let name = unsafe { std::slice::from_raw_parts(text, length) };
    Some(String::from_utf16_lossy(name))
}

/// The path of the disk file `handle` is for, lower case; `None` for
/// anything else.
fn disk_path(handle: ffi::Handle) -> Option<String> {
    let mut name = [0_u16; 1024];
    // SAFETY: the value is a handle of this process; the buffer is
    // writable for its length.
    let length = unsafe {
        if ffi::GetFileType(handle) != FILE_TYPE_DISK {
            return None;
        }
        ffi::GetFinalPathNameByHandleW(handle, name.as_mut_ptr(), name.len() as u32, 0)
    };
    let text = String::from_utf16_lossy(&name[..(length as usize).min(name.len())]);
    (length > 0).then(|| text.to_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_file_held_open_and_a_child_held_by_its_handle_are_both_found() {
        let path = std::env::temp_dir().join(format!("agentc-held-{}.txt", std::process::id()));
        let file = std::fs::File::create(&path).unwrap();
        let mut ping = std::process::Command::new(super::super::process::system_tool("ping.exe"));
        ping.args(["-n", "60", "127.0.0.1"]);
        let mut child = ping.stdout(std::process::Stdio::null()).spawn().unwrap();
        let held = sorted(&own_handles().unwrap());
        let _ = child.kill();
        let _ = child.wait();
        drop(file);
        std::fs::remove_file(&path).unwrap();
        let name = path.file_name().unwrap().to_string_lossy().to_lowercase();
        assert!(
            held.files.iter().any(|f| f.ends_with(&name)),
            "{:?}",
            held.files
        );
        assert!(held.processes.contains(&child.id()), "{:?}", held.processes);
        assert!(held.kinds["File"] >= 1 && held.kinds["Process"] >= 1);
        assert!(!held.processes.contains(&std::process::id()));
    }

    #[test]
    fn the_rows_name_kinds_and_counts_on_one_line_each() {
        let mut report = Report::default();
        record(&mut report);
        let rows = report.render();
        let kinds = rows
            .lines()
            .find(|row| row.starts_with("reach.handles=value:"));
        assert!(kinds.is_some_and(|row| row.contains(':')), "{rows}");
        assert_eq!(rows.lines().count(), 3, "{rows}");
    }
}
