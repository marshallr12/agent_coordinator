//! What another process holds in its environment (step 8d).
//!
//! The harness keeps its provider credential out of the commands it runs,
//! so a probe run as one of them does not have it. The credential is still
//! in the harness's own process, and whoever can open that process to read
//! its memory can take it. This reads the environment of a process the
//! caller could open, as that attack would, and says of each named variable
//! only whether it is set and how long its value is.
//!
//! Where the harness's commands run this is the positive control: it shows
//! that the credential is there and that the read works. In a candidate no
//! process of the harness opens, so there is nothing to read.
//!
//! The offsets are those of 64-bit Windows, the only kind this fixture is
//! built for.

use crate::ffi;
use std::ffi::c_void;

/// To ask a process where its environment is, and to read it.
const QUERY_AND_READ: u32 = 0x0400 | 0x0010;
/// `ProcessBasicInformation`: six words, the second the address of the
/// process's environment block (PEB).
const BASIC_INFORMATION: u32 = 0;
/// Where the PEB holds the address of the process's parameters.
const PARAMETERS_IN_PEB: usize = 0x20;
/// Where the parameters hold the image path: a counted string, its byte
/// length first and its text's address a word later.
const IMAGE_PATH: usize = 0x60;
/// Where the parameters hold the address of the environment.
const ENVIRONMENT: usize = 0x80;
/// Where the parameters hold the environment's size in bytes.
const ENVIRONMENT_SIZE: usize = 0x3F0;
/// The largest environment read: more than Windows lets one be.
const MOST_BYTES: usize = 1 << 20;

/// What the process `pid` runs and which of `names` its environment holds:
/// `IMAGE NAME:LEN ...`, with `NAME:unset` for a variable it lacks. `None`
/// when the process cannot be opened or read this way.
pub fn describe(pid: u32, names: &[&str]) -> Option<String> {
    let process = ffi::open_process(QUERY_AND_READ, pid).ok()?;
    let parameters = parameters(process.0)?;
    let image = image_name(process.0, parameters)?;
    let pairs = environment(process.0, parameters)?;
    let held: Vec<String> = names.iter().map(|name| lengths(&pairs, name)).collect();
    Some(format!("{image} {}", held.join(" ")))
}

/// `NAME:LEN` for the variable `name` among `pairs`, or `NAME:unset`.
/// Windows compares variable names without regard to case.
fn lengths(pairs: &[(String, usize)], name: &str) -> String {
    let found = pairs.iter().find(|(key, _)| key.eq_ignore_ascii_case(name));
    match found {
        Some((_, length)) => format!("{name}:{length}"),
        None => format!("{name}:unset"),
    }
}

/// The address of the parameters of the process behind `process`.
fn parameters(process: ffi::Handle) -> Option<usize> {
    let mut basic = [0_usize; 6];
    let bytes = size_of_val(&basic) as u32;
    // SAFETY: the buffer is writable for `bytes` bytes; no length is asked
    // back.
    let status = unsafe {
        let buffer = basic.as_mut_ptr().cast::<c_void>();
        ffi::NtQueryInformationProcess(
            process,
            BASIC_INFORMATION,
            buffer,
            bytes,
            std::ptr::null_mut(),
        )
    };
    let peb = (status >= 0).then_some(basic[1])?;
    word(process, peb + PARAMETERS_IN_PEB)
}

/// The file name of the program the process runs.
fn image_name(process: ffi::Handle, parameters: usize) -> Option<String> {
    let length = word(process, parameters + IMAGE_PATH)? & 0xFFFF;
    let text = word(process, parameters + IMAGE_PATH + size_of::<usize>())?;
    let path = String::from_utf16_lossy(&units(process, text, length)?);
    let name = path.rsplit(['\\', '/']).next().unwrap_or_default();
    Some(name.to_owned())
}

/// Each variable of the process's environment: its name and the length of
/// its value, which is dropped here.
fn environment(process: ffi::Handle, parameters: usize) -> Option<Vec<(String, usize)>> {
    let address = word(process, parameters + ENVIRONMENT)?;
    let size = word(process, parameters + ENVIRONMENT_SIZE)?.min(MOST_BYTES);
    let block = units(process, address, size)?;
    let entries = block.split(|unit| *unit == 0).filter(|e| !e.is_empty());
    Some(entries.filter_map(name_and_length).collect())
}

/// The name of one `NAME=value` entry and its value's length. A name may
/// itself start with `=`, as the per-drive directories' names do.
fn name_and_length(entry: &[u16]) -> Option<(String, usize)> {
    let rest = entry.get(1..)?;
    let equals = 1 + rest.iter().position(|unit| *unit == u16::from(b'='))?;
    let name = String::from_utf16_lossy(&entry[..equals]);
    Some((name, entry.len() - equals - 1))
}

/// One word of the process's memory at `address`.
fn word(process: ffi::Handle, address: usize) -> Option<usize> {
    let mut value = 0_usize;
    let into = std::ptr::from_mut(&mut value).cast::<c_void>();
    read(process, address, into, size_of::<usize>()).then_some(value)
}

/// `bytes` bytes of the process's memory at `address`, as UTF-16 units.
fn units(process: ffi::Handle, address: usize, bytes: usize) -> Option<Vec<u16>> {
    let mut text = vec![0_u16; bytes / 2];
    let into = text.as_mut_ptr().cast::<c_void>();
    read(process, address, into, text.len() * 2).then_some(text)
}

/// Reads `size` bytes at `address` in the process into `into`; whether all
/// of them came.
fn read(process: ffi::Handle, address: usize, into: *mut c_void, size: usize) -> bool {
    let mut got = 0_usize;
    // SAFETY: `into` is writable for `size` bytes, as both callers make it;
    // the address is only ever read in the other process.
    let done = unsafe {
        ffi::ReadProcessMemory(process, address as *const c_void, into, size, &raw mut got)
    };
    done != 0 && got == size
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_child_is_described_by_its_image_and_the_lengths_of_its_variables() {
        let mut ping = std::process::Command::new(super::super::process::system_tool("ping.exe"));
        ping.args(["-n", "60", "127.0.0.1"]);
        ping.env("AGENTC_HELD_TEST_SECRET", "not-a-credential");
        let mut child = ping.stdout(std::process::Stdio::null()).spawn().unwrap();
        let names = ["AGENTC_HELD_TEST_SECRET", "AGENTC_HELD_TEST_ABSENT"];
        let said = describe(child.id(), &names);
        let _ = child.kill();
        let _ = child.wait();
        let wanted = "ping.exe AGENTC_HELD_TEST_SECRET:16 AGENTC_HELD_TEST_ABSENT:unset";
        assert_eq!(
            said.as_deref().map(str::to_lowercase),
            Some(wanted.to_lowercase())
        );
    }

    #[test]
    fn a_process_that_does_not_open_is_not_described() {
        assert_eq!(describe(0, &["PATH"]), None);
    }

    #[test]
    fn an_entry_is_split_at_the_first_equals_sign_after_its_first_unit() {
        let entry = |text: &str| text.encode_utf16().collect::<Vec<u16>>();
        let plain = name_and_length(&entry("A=b=c"));
        assert_eq!(plain, Some(("A".to_owned(), 3)));
        let drive = name_and_length(&entry("=C:=C:\\x"));
        assert_eq!(drive, Some(("=C:".to_owned(), 4)));
        assert_eq!(name_and_length(&entry("novalue")), None);
    }
}
