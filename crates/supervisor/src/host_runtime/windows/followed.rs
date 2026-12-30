//! What a supervisor has read so far of a harness launch's output, the
//! launch's event stream (phase 8, step 8d).
//!
//! The output file belongs to the launch's runner, so the supervisor reads
//! it through the runner's `read` request. It is read on from where the
//! last read stopped, [`CHUNK`] bytes at a time, and kept whole from its
//! first byte: a result is read from the stream's end, and a launch's cost
//! is summed over all of it. More than [`KEPT`] bytes are not kept; what
//! follows them is only measured, so the launch still counts as writing.
use serde_json::{Value, json};
use std::path::Path;

/// The most one `read` asks for: its answer carries the bytes as
/// hexadecimal text, twice as long, well below the longest answer line a
/// runner's client accepts.
pub const CHUNK: usize = 1024 * 1024;
/// The most of one launch's output that is kept.
pub const KEPT: usize = 64 * 1024 * 1024;

/// One launch's output as read so far.
#[derive(Debug, Default)]
pub struct Followed {
    /// The file's bytes from its first one.
    bytes: Vec<u8>,
    /// How long the file was at the last read that answered.
    size: u64,
}

impl Followed {
    /// What has been read.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// How long the file was when it was last read; 0 before any read.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Whether all of the file that is ever kept has been read, as long as
    /// it was at the last read.
    pub fn whole(&self) -> bool {
        self.bytes.len() as u64 >= self.size.min(KEPT as u64)
    }

    /// The `read` request for what follows in the file `output`: the next
    /// chunk, or the file's length alone once [`KEPT`] bytes are held.
    pub fn request(&self, output: &Path) -> Option<Value> {
        let (root, name) = (output.parent()?, output.file_name()?);
        let limit = if self.bytes.len() >= KEPT { 0 } else { CHUNK };
        Some(
            json!({"op": "read", "root": root, "relative": Path::new(name),
            "offset": self.bytes.len(), "limit": limit, "partial": true}),
        )
    }

    /// Takes a runner's answer to [`Followed::request`], and says whether
    /// another request would bring more now. A file shorter than what is
    /// held was replaced: the runner then answers from its first byte, and
    /// what was held is dropped.
    pub fn take(&mut self, answer: &Value) -> bool {
        let (Some(size), Some(hex)) = (answer["size"].as_u64(), answer["hex"].as_str()) else {
            return false;
        };
        let Ok(part) = hex::decode(hex) else {
            return false;
        };
        if size < self.bytes.len() as u64 {
            self.bytes.clear();
        }
        self.size = size;
        self.bytes.extend_from_slice(&part);
        !part.is_empty() && (self.bytes.len() as u64) < size && self.bytes.len() < KEPT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The answer a runner gives with `part` of a file `size` bytes long.
    fn answer(part: &[u8], size: u64) -> Value {
        json!({"ok": true, "size": size, "hex": hex::encode(part)})
    }

    #[test]
    fn a_file_is_read_on_from_where_the_last_read_stopped() {
        let mut followed = Followed::default();
        let first = followed.request(Path::new("c/output.log")).unwrap();
        assert_eq!(
            (&first["root"], &first["relative"]),
            (&json!("c"), &json!("output.log"))
        );
        assert_eq!(
            (&first["offset"], &first["limit"]),
            (&json!(0), &json!(CHUNK))
        );
        assert_eq!(first["partial"], true);
        assert!(followed.take(&answer(b"abc", 5)), "two bytes are left");
        let next = followed.request(Path::new("c/output.log")).unwrap();
        assert_eq!(next["offset"], 3);
        assert!(!followed.take(&answer(b"de", 5)), "all of it is read");
        assert_eq!((followed.bytes(), followed.size()), (&b"abcde"[..], 5));
    }

    #[test]
    fn a_replaced_file_is_read_from_its_start_and_a_bad_answer_changes_nothing() {
        let mut followed = Followed::default();
        followed.take(&answer(b"abcdef", 6));
        assert!(!followed.take(&json!({"ok": true, "size": 9})));
        assert!(!followed.take(&json!({"ok": true, "size": 9, "hex": "zz"})));
        assert_eq!((followed.bytes(), followed.size()), (&b"abcdef"[..], 6));
        assert!(!followed.take(&answer(b"xy", 2)), "the new file is read");
        assert_eq!((followed.bytes(), followed.size()), (&b"xy"[..], 2));
    }

    #[test]
    fn past_what_is_kept_only_the_length_is_asked_for() {
        let mut followed = Followed {
            bytes: vec![0; KEPT],
            size: KEPT as u64,
        };
        let request = followed.request(Path::new("c/output.log")).unwrap();
        assert_eq!(request["limit"], 0);
        assert!(!followed.take(&answer(b"", KEPT as u64 + 9)));
        assert_eq!(
            (followed.bytes().len(), followed.size()),
            (KEPT, KEPT as u64 + 9)
        );
    }
}
