use super::*;
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::os::unix::fs::MetadataExt;
use std::sync::Arc;

/// A canned reply: status, content type and body.
type Reply = (u16, &'static str, Vec<u8>);

/// A local HTTP service answering `GET <path>` from `routes`, 404 otherwise.
/// Its requests are counted so a test can see what was never asked for.
struct Service {
    origin: String,
    requests: Arc<std::sync::Mutex<Vec<String>>>,
}

impl Service {
    fn start(routes: HashMap<String, Reply>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = requests.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let mut request = [0_u8; 8192];
                let read = stream.read(&mut request).unwrap_or(0);
                let head = String::from_utf8_lossy(&request[..read]).into_owned();
                let path = head.split_whitespace().nth(1).unwrap_or("").to_owned();
                seen.lock().unwrap().push(path.clone());
                let (status, kind, body) = routes.get(&path).cloned().unwrap_or((
                    404,
                    "application/json",
                    b"{\"error\":{\"code\":\"x\"}}".to_vec(),
                ));
                let header = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        Self { origin, requests }
    }

    fn requested(&self, path: &str) -> bool {
        self.requests.lock().unwrap().iter().any(|p| p == path)
    }
}

/// `fields` with the envelope members the client requires of every reply.
fn envelope(mut fields: Value) -> Vec<u8> {
    fields["request_id"] = json!("r1");
    fields["server_time"] = json!("2026-11-30T00:00:00Z");
    fields.to_string().into_bytes()
}

/// An error reply's body.
fn failure(code: &str) -> Vec<u8> {
    envelope(json!({"error": {"code": code, "message": "no"}}))
}

fn sha(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

const PROJECT: &str = "p1";

fn detail_path(id: &str) -> String {
    format!("/api/v1/projects/{PROJECT}/artifacts/{id}")
}

fn content_path(id: &str) -> String {
    format!("{}/content", detail_path(id))
}

/// The metadata reply for an upload of `bytes`.
fn upload(id: &str, name: &str, bytes: &[u8], availability: &str) -> (String, Reply) {
    let artifact = json!({
        "id": id, "kind": "upload", "display_name": name, "media_type": "text/plain",
        "size_bytes": bytes.len(), "sha256": sha(bytes), "external_url": null,
        "state": "finalized", "availability": availability,
    });
    let body = envelope(json!({"data": {"artifact": artifact}}));
    (detail_path(id), (200, "application/json", body))
}

fn link(id: &str) -> (String, Reply) {
    let artifact = json!({
        "id": id, "kind": "external_link", "display_name": "Report", "media_type": "text/html",
        "size_bytes": 5, "sha256": sha(b"x"), "external_url": "https://example.test/report",
        "state": "finalized", "availability": "available",
    });
    let body = envelope(json!({"data": {"artifact": artifact}}));
    (detail_path(id), (200, "application/json", body))
}

fn content(id: &str, bytes: &[u8]) -> (String, Reply) {
    (content_path(id), (200, "text/plain", bytes.to_vec()))
}

fn me() -> (u32, u32) {
    // SAFETY: getuid and getgid take no arguments, cannot fail and touch no memory.
    unsafe { (libc::getuid(), libc::getgid()) }
}

/// A role directory with `runs/s1`, and the staging directory beside it.
struct Dirs {
    _dir: tempfile::TempDir,
    base: PathBuf,
    staging: PathBuf,
}

impl Dirs {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        let base = root.join("rev");
        std::fs::create_dir_all(base.join("runs/s1")).unwrap();
        let staging = root.join("verdict/evidence/s1");
        Self {
            _dir: dir,
            base,
            staging,
        }
    }

    fn evidence(&self) -> PathBuf {
        self.base.join("runs/s1/evidence")
    }

    fn run(&self, service: &Service, ids: &[&str], caps: Caps) -> Result<Value> {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let client = CoordinatorClient::new(&service.origin, "test-secret", true).unwrap();
        let (uid, gid) = me();
        let target = Target {
            base: &self.base,
            evidence: PathBuf::from("runs/s1/evidence"),
            uid,
            gid,
        };
        let submission = json!({"id": "sub-1", "artifact_ids": ids});
        stage(
            &runtime,
            &client,
            PROJECT,
            &submission,
            &self.staging,
            &target,
            caps,
        )?;
        let text = std::fs::read(self.evidence().join(MANIFEST)).unwrap();
        Ok(serde_json::from_slice(&text).unwrap())
    }

    /// The file names in the evidence directory: the manifest, then the rest sorted.
    fn files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.evidence())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort_by_key(|name| (name != MANIFEST, name.clone()));
        names
    }
}

fn caps() -> Caps {
    Caps::live(64 * 1024 * 1024)
}

fn entry<'a>(manifest: &'a Value, id: &str) -> &'a Value {
    manifest["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == id)
        .unwrap_or_else(|| panic!("no manifest entry for {id}"))
}

#[test]
fn two_uploads_and_a_link_are_staged_and_listed() {
    let (one, two, external) = ("aaaaaaaa-0001", "bbbbbbbb-0002", "cccccccc-0003");
    let (bytes_one, bytes_two) = (
        b"first artifact".as_slice(),
        b"second\nartifact\n".as_slice(),
    );
    let routes: HashMap<_, _> = [
        upload(one, "../../etc/passwd", bytes_one, "available"),
        content(one, bytes_one),
        upload(two, "notes.txt", bytes_two, "available"),
        content(two, bytes_two),
        link(external),
    ]
    .into();
    let service = Service::start(routes);
    let dirs = Dirs::new();
    let manifest = dirs.run(&service, &[one, two, external], caps()).unwrap();

    assert_eq!(dirs.files(), [MANIFEST, one, two]);
    for (id, bytes) in [(one, bytes_one), (two, bytes_two)] {
        let path = dirs.evidence().join(id);
        assert_eq!(std::fs::read(&path).unwrap(), bytes);
        let found = entry(&manifest, id);
        assert_eq!(found["status"], "downloaded");
        assert_eq!(found["file"], id);
        assert_eq!(found["sha256"], sha(bytes));
        assert_eq!(
            sha(&std::fs::read(&path).unwrap()),
            found["sha256"].as_str().unwrap()
        );
        assert_eq!(found["size_bytes"], bytes.len());
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.uid(), me().0);
        assert_eq!(meta.mode() & 0o777, 0o600);
    }
    assert_eq!(entry(&manifest, one)["display_name"], "../../etc/passwd");
    let found = entry(&manifest, external);
    assert_eq!(found["status"], "external_link");
    assert_eq!(found["external_url"], "https://example.test/report");
    assert!(found["file"].is_null());
    assert!(!service.requested(&content_path(external)));
    assert_eq!(manifest["submission_id"], "sub-1");
    assert_eq!(manifest["artifacts"].as_array().unwrap().len(), 3);
    assert!(!dirs.staging.exists(), "staging directory kept");
}

#[test]
fn an_artifact_that_cannot_be_used_is_recorded_and_leaves_no_file() {
    let (gone, mismatch, big, fits, spent, expired, missing) = (
        "gone-0001",
        "mismatch-0002",
        "big-0003",
        "fits-0004",
        "spent-0005",
        "expired-0006",
        "missing-0007",
    );
    let routes: HashMap<_, _> = [
        upload(gone, "g", b"gone bytes", "available"),
        (
            content_path(gone),
            (410, "application/json", failure("artifact_unavailable")),
        ),
        upload(mismatch, "m", b"right bytes!", "available"),
        content(mismatch, b"other bytes!"),
        upload(big, "b", &[7_u8; 40], "available"),
        content(big, &[7_u8; 40]),
        upload(fits, "f", b"0123456789", "available"),
        content(fits, b"0123456789"),
        upload(spent, "s", b"abcdefghij", "available"),
        content(spent, b"abcdefghij"),
        upload(expired, "e", b"old", "expired"),
        content(expired, b"old"),
    ]
    .into();
    let service = Service::start(routes);
    let dirs = Dirs::new();
    let limits = Caps {
        files: 100,
        file_bytes: 20,
        total_bytes: 15,
    };
    let ids = [gone, mismatch, big, fits, spent, expired, missing];
    let manifest = dirs.run(&service, &ids, limits).unwrap();

    let status = |id: &str| {
        let found = entry(&manifest, id);
        (
            found["status"].as_str().unwrap(),
            found["reason"].as_str().unwrap_or(""),
        )
    };
    assert_eq!(status(gone), ("unavailable", "gone"));
    assert_eq!(status(mismatch), ("unavailable", "content_mismatch"));
    assert_eq!(status(big), ("over_cap", "file_size"));
    assert_eq!(status(fits), ("downloaded", ""));
    assert_eq!(status(spent), ("over_cap", "total_size"));
    assert_eq!(status(expired), ("unavailable", "availability_expired"));
    assert_eq!(status(missing), ("unavailable", "metadata_unavailable"));
    assert_eq!(dirs.files(), [MANIFEST, fits]);
    assert!(
        !service.requested(&content_path(big)),
        "an over-cap file was fetched"
    );
    assert!(!service.requested(&content_path(expired)));
    assert!(!dirs.staging.exists(), "staging directory kept");
}

#[test]
fn artifacts_past_the_file_count_are_listed_without_being_fetched() {
    let (one, two) = ("one-0001", "two-0002");
    let routes: HashMap<_, _> = [
        upload(one, "1", b"1", "available"),
        content(one, b"1"),
        upload(two, "2", b"2", "available"),
        content(two, b"2"),
    ]
    .into();
    let service = Service::start(routes);
    let dirs = Dirs::new();
    let limits = Caps { files: 1, ..caps() };
    let manifest = dirs.run(&service, &[one, two], limits).unwrap();
    assert_eq!(entry(&manifest, one)["status"], "downloaded");
    assert_eq!(entry(&manifest, two)["status"], "over_cap");
    assert_eq!(entry(&manifest, two)["reason"], "file_count");
    assert!(!service.requested(&detail_path(two)));
    assert_eq!(dirs.files(), [MANIFEST, one]);
}

#[test]
fn an_id_that_is_not_a_plain_name_never_reaches_a_path() {
    let service = Service::start(HashMap::new());
    let dirs = Dirs::new();
    let manifest = dirs
        .run(&service, &["../escape", "a/b", ""], caps())
        .unwrap();
    for found in manifest["artifacts"].as_array().unwrap() {
        assert_eq!(found["reason"], "invalid_id");
    }
    assert_eq!(dirs.files(), [MANIFEST]);
    assert!(service.requests.lock().unwrap().is_empty());
}

#[test]
fn files_are_placed_without_following_planted_symlinks() {
    let id = "planted-0001";
    let routes: HashMap<_, _> = [
        upload(id, "p", b"payload", "available"),
        content(id, b"payload"),
    ]
    .into();
    let service = Service::start(routes);
    let dirs = Dirs::new();
    let outside = dirs.base.parent().unwrap().join("outside.txt");
    std::fs::write(&outside, "keep").unwrap();
    std::fs::create_dir(dirs.evidence()).unwrap();
    std::os::unix::fs::symlink(&outside, dirs.evidence().join(id)).unwrap();
    let manifest = dirs.run(&service, &[id], caps()).unwrap();
    assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep");
    assert_eq!(entry(&manifest, id)["status"], "unavailable");
    assert_eq!(entry(&manifest, id)["reason"], "write_failed");
    assert_eq!(dirs.files(), [MANIFEST]);

    let other = Dirs::new();
    let elsewhere = other.base.join("elsewhere");
    std::fs::create_dir(&elsewhere).unwrap();
    std::os::unix::fs::symlink(&elsewhere, other.evidence()).unwrap();
    assert!(other.run_error(&service, &[id]));
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
    assert!(
        !other.staging.exists(),
        "staging directory kept after a failure"
    );
}

impl Dirs {
    /// Whether staging `ids` fails.
    fn run_error(&self, service: &Service, ids: &[&str]) -> bool {
        let runtime = tokio::runtime::Runtime::new().unwrap();
        let client = CoordinatorClient::new(&service.origin, "test-secret", true).unwrap();
        let (uid, gid) = me();
        let target = Target {
            base: &self.base,
            evidence: "runs/s1/evidence".into(),
            uid,
            gid,
        };
        let submission = json!({"id": "sub-1", "artifact_ids": ids});
        let staged = stage(
            &runtime,
            &client,
            PROJECT,
            &submission,
            &self.staging,
            &target,
            caps(),
        );
        staged.is_err()
    }
}
