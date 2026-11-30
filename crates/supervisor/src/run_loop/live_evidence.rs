//! The evidence a reviewer launch gets: the artifacts of the submission under
//! review, fetched by root with the reviewer principal's own client and
//! placed in `$RUN/evidence`, which the launch can read but never write. No
//! credential, token file or variable accompanies them.
//!
//! Each upload is downloaded (size and SHA-256 are checked by the client) into
//! a root-only staging directory outside every role's home, checked again,
//! and copied into `$RUN/evidence/<artifact id>` with the `rooted` helpers, so
//! no symlink the role planted is followed. The artifact's `display_name`
//! never names a file. `manifest.json` lists every artifact with its status:
//! `downloaded`, `external_link`, `unavailable` or `over_cap`. An artifact
//! that cannot be fetched is a manifest entry with a `reason`, never a failed
//! review (a failed review is requeued and counts a strike).
use super::rooted;
use anyhow::{Context, Result};
use coordinator_client::{CoordinatorClient, DownloadResponse};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

/// The most artifacts staged for one review.
pub const MAX_EVIDENCE_FILES: usize = 100;
/// The largest single artifact staged (the client's own download limit).
pub const MAX_EVIDENCE_FILE_BYTES: u64 = coordinator_client::MAX_RESPONSE_BYTES as u64;

/// The manifest's file name in `$RUN/evidence`.
pub const MANIFEST: &str = "manifest.json";

/// How much evidence one review may stage.
#[derive(Clone, Copy, Debug)]
pub struct Caps {
    pub files: usize,
    pub file_bytes: u64,
    pub total_bytes: u64,
}

impl Caps {
    /// The limits of a live review; `total_bytes` is the caller's cap.
    pub const fn live(total_bytes: u64) -> Self {
        Self {
            files: MAX_EVIDENCE_FILES,
            file_bytes: MAX_EVIDENCE_FILE_BYTES,
            total_bytes,
        }
    }
}

/// Where the evidence goes: `evidence` below the role directory `base`, its
/// files handed to `uid`:`gid`.
pub struct Target<'a> {
    pub base: &'a Path,
    /// The evidence directory relative to `base`.
    pub evidence: PathBuf,
    pub uid: u32,
    pub gid: u32,
}

/// One artifact's manifest entry, built up as it is staged.
struct Entry {
    id: String,
    kind: Option<String>,
    display_name: Option<String>,
    media_type: Option<String>,
    size_bytes: Option<u64>,
    sha256: Option<String>,
    external_url: Option<String>,
    file: Option<String>,
    status: &'static str,
    reason: Option<String>,
}

impl Entry {
    fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            kind: None,
            display_name: None,
            media_type: None,
            size_bytes: None,
            sha256: None,
            external_url: None,
            file: None,
            status: "unavailable",
            reason: None,
        }
    }

    /// This entry as `status` for `reason`.
    fn with(mut self, status: &'static str, reason: &str) -> Self {
        self.status = status;
        self.reason = Some(reason.to_owned());
        self
    }

    fn value(&self) -> Value {
        json!({
            "id": self.id,
            "kind": self.kind,
            "display_name": self.display_name,
            "media_type": self.media_type,
            "size_bytes": self.size_bytes,
            "sha256": self.sha256,
            "external_url": self.external_url,
            "file": self.file,
            "status": self.status,
            "reason": self.reason,
        })
    }
}

/// The text of `artifact[name]`, if it is a string.
fn text(artifact: &Value, name: &str) -> Option<String> {
    artifact[name].as_str().map(str::to_owned)
}

/// Whether `id` is safe as a single path component: ASCII letters, digits and
/// dashes only.
fn plain_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

/// A lowercase hexadecimal SHA-256 digest.
fn digest_like(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The state of one staging run.
struct Stager<'a> {
    runtime: &'a tokio::runtime::Runtime,
    client: &'a CoordinatorClient,
    project: &'a str,
    staging: &'a Path,
    target: &'a Target<'a>,
    caps: Caps,
    /// Bytes placed so far.
    placed: u64,
}

impl Stager<'_> {
    /// The metadata of artifact `id`, as the service reports it.
    fn detail(&self, id: &str) -> Option<Value> {
        let path = format!("/api/v1/projects/{}/artifacts/{id}", self.project);
        let data = self
            .runtime
            .block_on(crate::shadow::get_data(self.client, &path, &[]))
            .ok()?;
        data.get("artifact").filter(|a| a.is_object()).cloned()
    }

    /// Stages artifact number `index`, `id`; whatever happens to it is its
    /// entry.
    fn stage(&mut self, index: usize, id: &str) -> Entry {
        let entry = Entry::new(id);
        if !plain_id(id) {
            return entry.with("unavailable", "invalid_id");
        }
        if index >= self.caps.files {
            return entry.with("over_cap", "file_count");
        }
        let Some(artifact) = self.detail(id) else {
            return entry.with("unavailable", "metadata_unavailable");
        };
        let mut entry = Entry {
            kind: text(&artifact, "kind"),
            display_name: text(&artifact, "display_name"),
            media_type: text(&artifact, "media_type"),
            size_bytes: artifact["size_bytes"].as_u64(),
            sha256: text(&artifact, "sha256"),
            external_url: text(&artifact, "external_url"),
            ..entry
        };
        match entry.kind.as_deref() {
            Some("external_link") => {
                entry.status = "external_link";
                entry
            }
            Some("upload") => self.upload(entry, &artifact),
            _ => entry.with("unavailable", "unknown_kind"),
        }
    }

    /// Downloads and places the upload `entry`.
    fn upload(&mut self, entry: Entry, artifact: &Value) -> Entry {
        match artifact["availability"].as_str() {
            Some("available") => {}
            Some(other) => return entry.with("unavailable", &format!("availability_{other}")),
            None => return entry.with("unavailable", "invalid_metadata"),
        }
        let (Some(size), Some(sha256)) = (entry.size_bytes, entry.sha256.clone()) else {
            return entry.with("unavailable", "invalid_metadata");
        };
        if !digest_like(&sha256) {
            return entry.with("unavailable", "invalid_metadata");
        }
        if size > self.caps.file_bytes {
            return entry.with("over_cap", "file_size");
        }
        if self.placed.saturating_add(size) > self.caps.total_bytes {
            return entry.with("over_cap", "total_size");
        }
        let bytes = match self.download(&entry.id, size, &sha256) {
            Ok(bytes) => bytes,
            Err(reason) => return entry.with("unavailable", &reason),
        };
        match self.place(&entry.id, &bytes) {
            Ok(()) => {
                self.placed += size;
                Entry {
                    file: Some(entry.id.clone()),
                    status: "downloaded",
                    ..entry
                }
            }
            Err(_) => entry.with("unavailable", "write_failed"),
        }
    }

    /// The content of upload `id` as the service holds it, checked against
    /// `size` and `sha256`; the reason it could not be had otherwise. The
    /// staged copy is removed whatever the outcome.
    fn download(&self, id: &str, size: u64, sha256: &str) -> Result<Vec<u8>, String> {
        let path = format!("/api/v1/projects/{}/artifacts/{id}/content", self.project);
        let destination = self.staging.join(id);
        let download = self
            .client
            .download_to_path(&path, &destination, size, sha256, None);
        let response = self.runtime.block_on(download);
        let outcome = match response {
            Ok(DownloadResponse::Downloaded(_)) => self.read_staged(id, size, sha256),
            Ok(DownloadResponse::Api(api)) if api.status == 410 => Err("gone".to_owned()),
            Ok(DownloadResponse::Api(api)) => Err(format!("http_{}", api.status)),
            Err(coordinator_client::ClientError::InvalidResponse(_)) => {
                Err("content_mismatch".to_owned())
            }
            Err(_) => Err("download_failed".to_owned()),
        };
        let _ = std::fs::remove_file(&destination);
        outcome
    }

    /// The staged file `id`, read without following symlinks and checked once
    /// more against `size` and `sha256`.
    fn read_staged(&self, id: &str, size: u64, sha256: &str) -> Result<Vec<u8>, String> {
        // SAFETY: geteuid takes no arguments, cannot fail and touches no memory.
        let owner = unsafe { libc::geteuid() };
        let bytes = rooted::read(self.staging, Path::new(id), owner, size)
            .map_err(|_| "download_failed".to_owned())?;
        let same = bytes.len() as u64 == size && format!("{:x}", Sha256::digest(&bytes)) == sha256;
        if same {
            Ok(bytes)
        } else {
            Err("content_mismatch".into())
        }
    }

    /// Writes `bytes` as `evidence/<id>`; a file that could not be written
    /// whole is removed, so none is ever left partial.
    fn place(&self, id: &str, bytes: &[u8]) -> Result<()> {
        let relative = self.target.evidence.join(id);
        let (uid, gid) = (self.target.uid, self.target.gid);
        let written = rooted::write(self.target.base, &relative, bytes, uid, gid);
        if let Err(error) = written {
            rooted::remove_file(self.target.base, &relative)
                .context("remove the partly written evidence file")?;
            return Err(error);
        }
        Ok(())
    }
}

/// Stages the artifacts `submission` names into `target`, below the root-only
/// `staging` directory, and writes the manifest. `Err` only when the evidence
/// directory or manifest cannot be made; a single artifact never fails it.
/// The staging directory is gone when this returns.
pub fn stage(
    runtime: &tokio::runtime::Runtime,
    client: &CoordinatorClient,
    project: &str,
    submission: &Value,
    staging: &Path,
    target: &Target<'_>,
    caps: Caps,
) -> Result<()> {
    let _ = std::fs::remove_dir_all(staging);
    create_private(staging)?;
    let result = stage_into(
        &mut Stager {
            runtime,
            client,
            project,
            staging,
            target,
            caps,
            placed: 0,
        },
        submission,
    );
    let _ = std::fs::remove_dir_all(staging);
    result
}

fn stage_into(stager: &mut Stager<'_>, submission: &Value) -> Result<()> {
    let target = stager.target;
    rooted::make_dir(target.base, &target.evidence, target.uid, target.gid)?;
    let ids: Vec<&str> = submission["artifact_ids"]
        .as_array()
        .map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let entries: Vec<Value> = ids
        .iter()
        .enumerate()
        .map(|(index, id)| stager.stage(index, id).value())
        .collect();
    let manifest = json!({
        "submission_id": submission["id"],
        "artifacts": entries,
    });
    let bytes = serde_json::to_vec_pretty(&manifest)?;
    let relative = target.evidence.join(MANIFEST);
    rooted::write(target.base, &relative, &bytes, target.uid, target.gid)
}

/// Creates `path` and its missing parents, mode 0700.
fn create_private(path: &Path) -> Result<()> {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .with_context(|| format!("create {}", path.display()))
}

#[cfg(test)]
mod tests;
