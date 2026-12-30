//! Reading a worker-written file without following anything the worker
//! planted, and creating the directories a launch may reach.
//!
//! A file is opened once with its final reparse point unresolved. Every
//! check then uses that handle, so a rename or junction swap after the open
//! cannot change what is read, and a link in a parent directory is caught
//! because the handle's real path leaves the launch root. Creation and
//! deletion inside worker-writable trees need handle-relative operations,
//! which this module does not provide.
use super::sys::{Descriptor, Handle, check};
use super::text::wide;
use anyhow::{Context, Result, ensure};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::os::windows::io::BorrowedHandle;
use std::path::Path;
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, GENERIC_READ};
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, GetFileInformationByHandle,
    GetFinalPathNameByHandleW, OPEN_EXISTING,
};

/// The longest real path the reader accepts, in UTF-16 units.
const MAX_PATH_UNITS: usize = 1024;

/// A worker-written path was not a plain single-link file inside its root.
#[derive(Debug)]
pub struct PathRefused(pub String);

impl std::fmt::Display for PathRefused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the path is refused: {}", self.0)
    }
}

impl std::error::Error for PathRefused {}

/// Said of a [`PathRefused`] whose path does not exist, unlike one that
/// exists and cannot be opened now.
#[derive(Debug)]
pub struct Missing;

impl std::fmt::Display for Missing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("there is no such file")
    }
}

/// Refuses with `reason`.
fn refuse<T>(reason: impl Into<String>) -> Result<T> {
    Err(PathRefused(reason.into()).into())
}

/// Creates the directory `path` with exactly the access list `sddl`
/// describes, so it never exists with what its parent would have granted.
pub fn create_directory(path: &Path, sddl: &str) -> Result<()> {
    let (name, descriptor) = (wide(&path.display().to_string())?, Descriptor::parse(sddl)?);
    let attributes = descriptor.attributes(false);
    // SAFETY: the name is NUL-terminated; `attributes` and the descriptor
    // it borrows outlive the call.
    let created = unsafe { CreateDirectoryW(name.as_ptr(), &attributes) };
    check(created, &format!("creating {}", path.display()))
}

/// What a read from an offset returned: the bytes and the file's length
/// when the read began, so a caller can later read only what follows it.
#[derive(Debug)]
pub struct Part {
    /// What the file held from where the read began.
    pub bytes: Vec<u8>,
    /// The file's length in bytes when the read began.
    pub size: u64,
}

/// Reads `relative` below `root` by handle, as [`read_part`] does from
/// `offset` with `limit`, of a regular, single-link file whose real path
/// is inside the real `root`.
pub fn validated_read(root: &Path, relative: &Path, offset: u64, limit: usize) -> Result<Part> {
    read_part(&mut validated(root, relative)?, offset, limit)
}

/// Reads `relative` below `root` by handle, under the checks of
/// [`validated_read`], as [`read_some`] does: at most `limit` bytes from
/// `offset`, with no refusal for what follows them. For a file that is
/// followed as it grows, which a caller reads on from where it stopped.
pub fn validated_read_some(
    root: &Path,
    relative: &Path,
    offset: u64,
    limit: usize,
) -> Result<Part> {
    read_some(&mut validated(root, relative)?, offset, limit)
}

/// `relative` below `root`, opened by handle for reading: a regular,
/// single-link file whose real path is inside the real `root`.
fn validated(root: &Path, relative: &Path) -> Result<File> {
    let file = open_unresolved(&root.join(relative))?;
    refuse_links(&file, false)?;
    let directory = open_unresolved(root)?;
    refuse_links(&directory, true)?;
    let prefix = final_path(&directory)? + "\\";
    if !final_path(&file)?.starts_with(&prefix) {
        return refuse("outside the launch root");
    }
    as_file(&file)
}

/// The validated `handle` as a [`File`]: a duplicate of it, so every read
/// is of the object the checks examine.
fn as_file(handle: &Handle) -> Result<File> {
    // SAFETY: `handle` is live and owned by the caller for this call; the
    // borrow ends once it is duplicated.
    let borrowed = unsafe { BorrowedHandle::borrow_raw(handle.raw()) };
    Ok(File::from(borrowed.try_clone_to_owned()?))
}

/// Where a read from `offset` of a file now `size` bytes long begins: at
/// `offset`, or at the file's start when it is shorter than `offset`: such
/// a file has been truncated or replaced, so all of it is new.
pub fn start(size: u64, offset: u64) -> u64 {
    if size < offset { 0 } else { offset }
}

/// Reads `source` from [`start`] of `offset`, refusing more than `limit`
/// bytes, so a caller never passes over what it did not read. A `limit` of
/// 0 reads nothing and answers the length alone.
pub fn read_part(source: &mut (impl Read + Seek), offset: u64, limit: usize) -> Result<Part> {
    ensure!(limit < u32::MAX as usize, "the read limit is too large");
    let size = source.seek(SeekFrom::End(0))?;
    let mut bytes = Vec::new();
    if limit > 0 {
        source.seek(SeekFrom::Start(start(size, offset)))?;
        source.take(limit as u64 + 1).read_to_end(&mut bytes)?;
    }
    if bytes.len() > limit {
        return refuse("larger than the read limit");
    }
    Ok(Part { bytes, size })
}

/// Reads at most `limit` bytes of `source` from [`start`] of `offset`, and
/// says how long the file is, so a caller knows whether more follows.
pub fn read_some(source: &mut (impl Read + Seek), offset: u64, limit: usize) -> Result<Part> {
    ensure!(limit < u32::MAX as usize, "the read limit is too large");
    let size = source.seek(SeekFrom::End(0))?;
    let mut bytes = Vec::new();
    source.seek(SeekFrom::Start(start(size, offset)))?;
    source.take(limit as u64).read_to_end(&mut bytes)?;
    Ok(Part { bytes, size })
}

/// The refusal of a path that could not be opened for `reason`, said to be
/// [`Missing`] when `code` is Windows' for a file or directory that is not
/// there.
fn unopened<T>(reason: String, code: Option<i32>) -> Result<T> {
    let refused = refuse(reason);
    let absent = [ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND];
    if code.is_some_and(|code| absent.contains(&(code as u32))) {
        return refused.context(Missing);
    }
    refused
}

/// Opens `path` for reading without resolving a final reparse point.
fn open_unresolved(path: &Path) -> Result<Handle> {
    let name = wide(&path.display().to_string())?;
    let share = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    let flags = FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS;
    // SAFETY: the name is NUL-terminated; no attributes and no template.
    let raw = unsafe {
        let (none, template) = (std::ptr::null(), std::ptr::null_mut());
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ,
            share,
            none,
            OPEN_EXISTING,
            flags,
            template,
        )
    };
    let code = std::io::Error::last_os_error().raw_os_error();
    Handle::owned(raw, "opening a worker path").or_else(|error| unopened(error.to_string(), code))
}

/// Refuses a reparse point, the wrong kind of object and a file with more
/// than one name.
fn refuse_links(handle: &Handle, directory: bool) -> Result<()> {
    // SAFETY: an all-zero BY_HANDLE_FILE_INFORMATION is valid to overwrite.
    let mut information: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: the handle is live and `information` is writable.
    let read = unsafe { GetFileInformationByHandle(handle.raw(), &mut information) };
    check(read, "GetFileInformationByHandle")?;
    let attributes = information.dwFileAttributes;
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return refuse("reparse point");
    }
    if (attributes & FILE_ATTRIBUTE_DIRECTORY != 0) != directory {
        return refuse("unexpected object kind");
    }
    if !directory && information.nNumberOfLinks != 1 {
        return refuse(format!("{} hard links", information.nNumberOfLinks));
    }
    Ok(())
}

/// The real path of an open handle as Windows resolves it, case-folded.
fn final_path(handle: &Handle) -> Result<String> {
    let mut buffer = vec![0_u16; MAX_PATH_UNITS];
    // SAFETY: the handle is live and the buffer is writable for its length.
    let length = unsafe {
        GetFinalPathNameByHandleW(handle.raw(), buffer.as_mut_ptr(), buffer.len() as u32, 0)
    } as usize;
    if length == 0 || length >= buffer.len() {
        return refuse("final path unavailable");
    }
    match String::from_utf16(&buffer[..length]) {
        Ok(path) => Ok(path.to_lowercase()),
        Err(_) => refuse("final path is not UTF-16"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    /// Whether reading `relative` below `root` was refused as a path.
    fn refused(root: &Path, relative: &str) -> bool {
        match validated_read(root, Path::new(relative), 0, 64) {
            Err(error) => error.downcast_ref::<PathRefused>().is_some(),
            Ok(_) => false,
        }
    }

    /// The bytes of `plain.txt` in `dir` from `offset` with `limit`.
    fn plain(dir: &Path, offset: u64, limit: usize) -> Result<Vec<u8>> {
        validated_read(dir, Path::new("plain.txt"), offset, limit).map(|part| part.bytes)
    }

    /// A source of `len` bytes of `a` that counts the bytes it serves and
    /// panics past `1 << 16` of them, so an unbounded read fails fast.
    struct Huge {
        at: u64,
        len: u64,
        served: u64,
    }

    impl Huge {
        /// A source claiming `1 << 40` bytes, none served yet.
        fn new() -> Self {
            Self {
                at: 0,
                len: 1 << 40,
                served: 0,
            }
        }
    }

    impl Read for Huge {
        /// Fills `buf` with `a` up to the end of the source, counting it.
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = buf.len().min(self.len.saturating_sub(self.at) as usize);
            buf[..n].fill(b'a');
            (self.at, self.served) = (self.at + n as u64, self.served + n as u64);
            assert!(self.served <= 1 << 16, "served {} bytes", self.served);
            Ok(n)
        }
    }

    impl Seek for Huge {
        /// Moves to `to`, measured as each [`SeekFrom`] says.
        fn seek(&mut self, to: SeekFrom) -> std::io::Result<u64> {
            let (base, delta) = match to {
                SeekFrom::Start(at) => (at, 0),
                SeekFrom::End(delta) => (self.len, delta),
                SeekFrom::Current(delta) => (self.at, delta),
            };
            let at = base.checked_add_signed(delta);
            self.at = at.ok_or_else(|| std::io::Error::other("seek out of range"))?;
            Ok(self.at)
        }
    }

    #[test]
    fn a_plain_file_is_read_within_its_limit() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("plain.txt"), b"plain").unwrap();
        assert_eq!(plain(dir.path(), 0, 64).unwrap(), b"plain");
        assert_eq!(plain(dir.path(), 0, 5).unwrap(), b"plain");
        let over = plain(dir.path(), 0, 4).unwrap_err();
        assert!(over.downcast_ref::<PathRefused>().is_some());
    }

    #[test]
    fn a_read_from_an_offset_is_bounded_by_its_limit_and_says_the_size() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("plain.txt"), b"0123456789").unwrap();
        let part = validated_read(dir.path(), Path::new("plain.txt"), 4, 6).unwrap();
        assert_eq!((part.bytes.as_slice(), part.size), (&b"456789"[..], 10));
        assert_eq!(plain(dir.path(), 10, 1).unwrap(), b"", "nothing appended");
        let over = plain(dir.path(), 4, 5).unwrap_err();
        assert!(over.downcast_ref::<PathRefused>().is_some());
    }

    #[test]
    fn a_read_takes_at_most_one_byte_past_its_limit_from_a_huge_source() {
        let mut huge = Huge::new();
        let over = read_part(&mut huge, 0, 64).unwrap_err();
        assert!(over.downcast_ref::<PathRefused>().is_some(), "{over}");
        assert!(huge.served <= 65, "served {}", huge.served);
        let mut huge = Huge::new();
        let part = read_part(&mut huge, 0, 0).unwrap();
        assert_eq!((part.bytes.len(), part.size, huge.served), (0, 1 << 40, 0));
    }

    #[test]
    fn a_file_shorter_than_the_offset_is_read_from_its_start() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("plain.txt"), b"0123").unwrap();
        assert_eq!(plain(dir.path(), 5, 16).unwrap(), b"0123");
        assert_eq!((start(4, 5), start(4, 4), start(4, 0)), (0, 4, 0));
    }

    #[test]
    fn a_limit_of_zero_answers_the_size_alone_and_still_checks_the_path() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("plain.txt"), b"0123456789").unwrap();
        let part = validated_read(dir.path(), Path::new("plain.txt"), 0, 0).unwrap();
        assert_eq!((part.bytes.len(), part.size), (0, 10));
        fs::hard_link(dir.path().join("plain.txt"), dir.path().join("b.txt")).unwrap();
        let linked = validated_read(dir.path(), Path::new("plain.txt"), 0, 0).unwrap_err();
        assert!(linked.downcast_ref::<PathRefused>().is_some());
    }

    #[test]
    fn hard_links_directories_and_missing_files_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("a.txt"), b"x").unwrap();
        fs::hard_link(dir.path().join("a.txt"), dir.path().join("b.txt")).unwrap();
        fs::create_dir(dir.path().join("sub")).unwrap();
        for name in ["a.txt", "b.txt", "sub", "missing.txt"] {
            assert!(refused(dir.path(), name), "{name}");
        }
    }

    #[test]
    fn a_file_reached_through_a_parent_outside_the_root_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let (root, other) = (dir.path().join("root"), dir.path().join("other"));
        fs::create_dir(&root).unwrap();
        fs::create_dir(&other).unwrap();
        fs::write(other.join("secret.txt"), b"s").unwrap();
        assert!(refused(&root, "..\\other\\secret.txt"));
    }

    #[test]
    fn a_directory_is_created_with_exactly_the_access_list_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let owner = crate::host_runtime::windows::token::current_user_sid().unwrap();
        let package = "S-1-15-2-1-2-3-4-5-6-7";
        let sddl = crate::host_runtime::windows::sddl::work_directory(&owner, package).unwrap();
        let made = dir.path().join("work");
        create_directory(&made, &sddl).unwrap();
        fs::write(made.join("inside.txt"), b"x").unwrap();
        assert!(create_directory(&made, &sddl).is_err(), "never adopts one");
    }
}
