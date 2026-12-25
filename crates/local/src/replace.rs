//! Replaces a state file with a finished temporary file in one step.

use std::io;
use std::path::Path;

/// Puts `source` in the place of `destination`. Readers see the old file or
/// the new one, never a mixture.
#[cfg(not(windows))]
pub(crate) fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    std::fs::rename(source, destination)
}

/// Puts `source` in the place of `destination`. Readers see the old file or
/// the new one, never a mixture.
///
/// Unlike Unix, Windows refuses the replacement while anyone has `destination`
/// open, even for a short read such as `jobs inspect` or a virus scan. The
/// refusal says nothing about the file, so it is retried for a bounded time.
#[cfg(windows)]
pub(crate) fn replace_file(source: &Path, destination: &Path) -> io::Result<()> {
    retry_while_open(|| move_over(source, destination))
}

/// How long a replacement waits for other handles to close.
#[cfg(windows)]
const OPEN_ELSEWHERE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// Runs `attempt` until it succeeds, fails for another reason, or
/// `OPEN_ELSEWHERE_WAIT` is over; then returns its last result.
#[cfg(windows)]
fn retry_while_open(mut attempt: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let deadline = std::time::Instant::now() + OPEN_ELSEWHERE_WAIT;
    loop {
        match attempt() {
            Err(error) if may_be_open(&error) && std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            result => return result,
        }
    }
}

/// Whether Windows may have refused because the file is open elsewhere. An
/// access list that denies the replacement gives the same access-denied code,
/// so that case also waits before it fails.
#[cfg(windows)]
fn may_be_open(error: &io::Error) -> bool {
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
    let code = error.raw_os_error().map(|code| code as u32);
    matches!(code, Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION))
}

/// One attempt at the replacement, written through to the disk.
#[cfg(windows)]
fn move_over(source: &Path, destination: &Path) -> io::Result<()> {
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    let (source, destination) = (wide(source), wide(destination));
    let flags = MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH;
    // SAFETY: both paths are NUL-terminated and outlive the call.
    if unsafe { MoveFileExW(source.as_ptr(), destination.as_ptr(), flags) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// `path` as the NUL-terminated UTF-16 text that Windows calls take.
#[cfg(windows)]
fn wide(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;
    use std::fs::{self, File};
    use std::time::Duration;

    /// A directory holding `state` ("old") and its replacement `next` ("new").
    fn state_and_next() -> (tempfile::TempDir, std::path::PathBuf, std::path::PathBuf) {
        let directory = tempfile::tempdir().unwrap();
        let (state, next) = (
            directory.path().join("state"),
            directory.path().join("next"),
        );
        fs::write(&state, "old").unwrap();
        fs::write(&next, "new").unwrap();
        (directory, state, next)
    }

    #[test]
    fn a_reader_that_closes_the_file_only_delays_the_replacement() {
        let (_directory, state, next) = state_and_next();
        let reader = File::open(&state).unwrap();
        // Without this refusal the test would prove nothing.
        assert!(may_be_open(&move_over(&next, &state).unwrap_err()));
        let closer = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            drop(reader);
        });
        replace_file(&next, &state).unwrap();
        closer.join().unwrap();
        assert_eq!(fs::read_to_string(&state).unwrap(), "new");
    }

    #[test]
    fn a_file_that_stays_open_fails_after_the_wait_and_keeps_its_content() {
        let (_directory, state, next) = state_and_next();
        let reader = File::open(&state).unwrap();
        let started = std::time::Instant::now();
        let error = replace_file(&next, &state).unwrap_err();
        assert!(may_be_open(&error), "{error}");
        assert!(started.elapsed() >= OPEN_ELSEWHERE_WAIT);
        drop(reader);
        assert_eq!(fs::read_to_string(&state).unwrap(), "old");
    }

    #[test]
    fn another_error_is_returned_at_once() {
        let (_directory, state, next) = state_and_next();
        fs::remove_file(&next).unwrap();
        let started = std::time::Instant::now();
        let error = replace_file(&next, &state).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert!(started.elapsed() < OPEN_ELSEWHERE_WAIT);
    }
}
