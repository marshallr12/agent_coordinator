//! The standard streams a C runtime parent hands a child (step 8d).
//!
//! The pinned POSIX shell starts a program with no standard handles in its
//! start-up information: the streams are only in the C runtime's table
//! there (`lpReserved2`), which a C program's runtime reads and a Rust
//! program's does not. A Rust program started that way finds its console
//! as its standard output, and what it writes never reaches whoever
//! started the shell. Seen on 2026-12-11 with the recorded Claude Code
//! build: a prefix's own output was lost, a C program's was kept.
//!
//! [`adopt`] makes that table's first three streams this process's
//! standard handles. The table is a count, then one flag byte per stream,
//! then one handle per stream; the parser ([`streams`]) is plain data and
//! refuses anything shorter than it claims.
use std::ffi::c_void;
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType};
use windows_sys::Win32::System::Console::{
    STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows_sys::Win32::System::Threading::{GetStartupInfoW, STARTF_USESTDHANDLES, STARTUPINFOW};

/// The flag of a stream that is open (`FOPEN` in the C runtime).
const OPEN: u8 = 0x01;
/// The standard streams, in the table's order.
const STANDARD: [u32; 3] = [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];

/// The open streams among the first three of a C runtime table, by their
/// number; `None` for a stream that is closed or that the table lacks.
/// A table shorter than its count says is no table.
pub fn streams(table: &[u8]) -> [Option<usize>; 3] {
    let mut found = [None; 3];
    let Some(count) = table
        .first_chunk::<4>()
        .map(|c| u32::from_le_bytes(*c) as usize)
    else {
        return found;
    };
    let width = size_of::<usize>();
    let whole = count.checked_mul(1 + width).and_then(|n| n.checked_add(4));
    if whole.is_none_or(|whole| table.len() < whole) {
        return found;
    }
    for (number, slot) in found.iter_mut().enumerate().take(count) {
        let at = 4 + count + number * width;
        let handle = table[at..].first_chunk().map(|c| usize::from_le_bytes(*c));
        *slot = handle.filter(|_| table[4 + number] & OPEN != 0);
    }
    found
}

/// Makes the streams a C runtime parent handed this process its standard
/// handles, when the parent named none itself. Call it before anything
/// reads or writes a standard stream. A process started any other way is
/// left as it is.
pub fn adopt() {
    // SAFETY: an all-zero STARTUPINFOW is valid for the call to fill.
    let mut info: STARTUPINFOW = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is writable and of the size the call expects.
    unsafe { GetStartupInfoW(&mut info) };
    if info.dwFlags & STARTF_USESTDHANDLES != 0 || info.lpReserved2.is_null() {
        return;
    }
    // SAFETY: the system keeps `cbReserved2` readable bytes at `lpReserved2`
    // for the life of the process.
    let table = unsafe { std::slice::from_raw_parts(info.lpReserved2, info.cbReserved2.into()) };
    for (which, stream) in STANDARD.into_iter().zip(streams(table)) {
        if let Some(handle) = stream.map(|h| h as HANDLE).filter(|h| usable(*h)) {
            // SAFETY: `handle` was inherited open; a failure leaves the
            // standard handle as it was.
            unsafe { SetStdHandle(which, handle) };
        }
    }
}

/// Whether `handle` names an open file, pipe or console in this process.
fn usable(handle: HANDLE) -> bool {
    let null: *mut c_void = std::ptr::null_mut();
    // SAFETY: GetFileType only reads the handle value; a stale one is
    // reported as unknown.
    handle != null
        && handle != INVALID_HANDLE_VALUE
        && unsafe { GetFileType(handle) } != FILE_TYPE_UNKNOWN
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A table of `flags.len()` streams with these flags and handles.
    fn table(flags: &[u8], handles: &[usize]) -> Vec<u8> {
        let mut bytes = (flags.len() as u32).to_le_bytes().to_vec();
        bytes.extend_from_slice(flags);
        for handle in handles {
            bytes.extend_from_slice(&handle.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn the_open_streams_of_a_table_are_read_by_their_number() {
        // What the pinned shell passed on 2026-12-11, two closed ones after.
        let seen = table(
            &[0x09, 0x01, 0x01, 0, 0],
            &[0x384, 0x3a4, 0x38c, usize::MAX, usize::MAX],
        );
        assert_eq!(streams(&seen), [Some(0x384), Some(0x3a4), Some(0x38c)]);
        let closed = table(&[0x01, 0x00, 0x41], &[7, 8, 9]);
        assert_eq!(streams(&closed), [Some(7), None, Some(9)]);
        assert_eq!(streams(&table(&[0x01], &[5])), [Some(5), None, None]);
    }

    #[test]
    fn a_table_shorter_than_it_claims_is_no_table() {
        let whole = table(&[1, 1, 1], &[1, 2, 3]);
        for length in 0..whole.len() {
            assert_eq!(streams(&whole[..length]), [None; 3], "{length} bytes");
        }
        let huge = [0xff, 0xff, 0xff, 0xff, 1, 1, 1];
        assert_eq!(streams(&huge), [None; 3]);
        assert_eq!(streams(&[]), [None; 3]);
    }

    #[test]
    fn a_process_started_with_standard_handles_keeps_them() {
        // The test runner starts this process with handles of its own or
        // with none in either form; adopting changes nothing and is safe
        // to repeat.
        let before = std::io::Write::flush(&mut std::io::stdout()).is_ok();
        adopt();
        adopt();
        assert_eq!(
            std::io::Write::flush(&mut std::io::stdout()).is_ok(),
            before
        );
    }
}
