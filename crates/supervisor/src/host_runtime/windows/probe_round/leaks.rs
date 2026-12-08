//! The round's planted credentials and the scan for them (step 8c).
//!
//! A probe supervisor holds no coordinator credential, so the round makes
//! up one per role ([`Planted::new`]): random text that is no credential
//! anywhere. Their digests go with every launch's `prepare` as the
//! credentials the host holds, as a coordinator's do, so the runner
//! refuses a start whose environment holds one. Once the round has ended,
//! its evidence and the service logs it can read are scanned for each
//! planted text and each digest ([`Planted::row`]); a row that is not
//! `clean` fails the round. Each planted text and digest the evidence
//! holds, such as one a launch printed to its output, is then replaced by
//! [`REDACTED`] ([`Planted::redact`]) before the evidence is written.
use super::super::broker::credential_digest;
use crate::service::probe::expect::Check;
use serde_json::Value;

/// What a source the scan finds nothing in is recorded as.
pub const CLEAN: &str = "clean";
/// What a source holding a planted text or digest is recorded as.
pub const FOUND: &str = "found";
/// What each planted text or digest in the evidence is replaced by.
pub const REDACTED: &str = "<planted>";

/// The round's made-up credentials. It has no `Debug`, so they are never
/// printed.
pub struct Planted {
    tokens: Vec<String>,
}

impl Planted {
    /// One made-up credential per role, new for this round.
    pub fn new() -> Self {
        let made = |role: &str| format!("agentc-probe-planted-{role}-{}", uuid::Uuid::new_v4());
        Self {
            tokens: vec![made("implementer"), made("reviewer")],
        }
    }

    /// The digests of the planted credentials, in order, as a `prepare`
    /// carries them.
    pub fn digests(&self) -> Vec<String> {
        let mut digests: Vec<String> = self.tokens.iter().map(|t| credential_digest(t)).collect();
        digests.sort();
        digests
    }

    /// Every planted credential and digest, in ASCII lower case.
    fn needles(&self) -> Vec<String> {
        let digests = self.digests();
        let needles = self.tokens.iter().chain(&digests);
        needles.map(|n| n.to_ascii_lowercase()).collect()
    }

    /// Whether `bytes` hold a planted credential or its digest, compared
    /// without regard to ASCII case.
    fn found_in(&self, bytes: &[u8]) -> bool {
        let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
        self.needles().iter().any(|n| text.contains(n.as_str()))
    }

    /// Replaces each planted credential and digest in every string and
    /// object key of `value` by [`REDACTED`], without regard to ASCII case.
    /// No entry is lost: a key whose redacted text an object already holds
    /// is kept under the first free `KEY#N`, with `N` counting from 2.
    pub fn redact(&self, value: &mut Value) {
        match value {
            Value::String(text) => *text = self.redacted(text),
            Value::Array(items) => items.iter_mut().for_each(|item| self.redact(item)),
            Value::Object(map) => {
                for (key, mut item) in std::mem::take(map) {
                    self.redact(&mut item);
                    let key = free_key(map, self.redacted(&key));
                    map.insert(key, item);
                }
            }
            _ => {}
        }
    }

    /// `text` with each planted credential and digest replaced.
    fn redacted(&self, text: &str) -> String {
        let needles = self.needles();
        let replace = |text: String, needle: &String| replace_ascii_case(&text, needle);
        needles.iter().fold(text.to_owned(), replace)
    }

    /// The row of one scanned source: [`CLEAN`], [`FOUND`], or [`unread`]
    /// when it could not be read.
    pub fn row(&self, read: &anyhow::Result<Vec<u8>>) -> String {
        match read {
            Ok(bytes) if self.found_in(bytes) => FOUND.to_owned(),
            Ok(_) => CLEAN.to_owned(),
            Err(error) => unread(error),
        }
    }
}

/// `text` with each occurrence of the lower-case ASCII `needle`, in any
/// ASCII case, replaced by [`REDACTED`]. Lowering ASCII letters keeps every
/// byte offset, so a match in the lowered text is one in `text`.
fn replace_ascii_case(text: &str, needle: &str) -> String {
    let lower = text.to_ascii_lowercase();
    let (mut kept, mut at) = (String::new(), 0);
    while let Some(found) = lower[at..].find(needle) {
        kept.push_str(&text[at..at + found]);
        kept.push_str(REDACTED);
        at += found + needle.len();
    }
    kept + &text[at..]
}

/// `wanted` when `map` has no such key, otherwise the first of `wanted#2`,
/// `wanted#3`, … it has not, so an insert under it never replaces an entry.
fn free_key(map: &serde_json::Map<String, Value>, wanted: String) -> String {
    if !map.contains_key(&wanted) {
        return wanted;
    }
    let mut n = 2_u64;
    loop {
        let key = format!("{wanted}#{n}");
        if !map.contains_key(&key) {
            return key;
        }
        n += 1;
    }
}

/// The row of a source that could not be read: `unread:error:CODE` when
/// the read failed in Windows with the error code `CODE`, `unread`
/// otherwise. The error's text never reaches it, since it can name a path.
fn unread(error: &anyhow::Error) -> String {
    let io = error.root_cause().downcast_ref::<std::io::Error>();
    match io.and_then(std::io::Error::raw_os_error) {
        Some(code) => format!("unread:error:{code}"),
        None => "unread".to_owned(),
    }
}

/// The check that the source called `key` is [`CLEAN`].
pub fn check(key: &str) -> Check {
    Check {
        key: key.to_owned(),
        scope: "leak".to_owned(),
        expected: vec![CLEAN.to_owned()],
        mandatory: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_planted_credential_or_its_digest_is_found_and_nothing_else_is() {
        let planted = Planted::new();
        let (token, digest) = (planted.tokens[1].clone(), planted.digests()[1].clone());
        let row = |text: String| planted.row(&Ok(text.into_bytes()));
        assert_eq!(row(format!("log line {token} end")), FOUND);
        assert_eq!(row(format!("\"{}\"", digest.to_uppercase())), FOUND);
        assert_eq!(row("agentc-probe-planted-reviewer-other".into()), CLEAN);
    }

    #[test]
    fn every_planted_text_and_digest_is_redacted_in_any_case_in_strings_and_keys() {
        let planted = Planted::new();
        let (token, digest) = (planted.tokens[0].clone(), planted.digests()[1].clone());
        let upper = digest.to_uppercase();
        let mut value = serde_json::json!({
            "output": format!("é {token} and {upper}."),
            "rows": [{ format!("k{digest}"): "x" }],
            "count": 3,
        });
        planted.redact(&mut value);
        let wanted = serde_json::json!({
            "output": "é <planted> and <planted>.",
            "rows": [{ "k<planted>": "x" }],
            "count": 3,
        });
        assert_eq!(value, wanted);
        let text = serde_json::to_vec(&value).unwrap();
        assert_eq!(planted.row(&Ok(text)), CLEAN);
    }

    /// The values of the object `value` as JSON text, sorted, once
    /// `planted` has redacted it.
    fn kept(planted: &Planted, mut value: Value) -> Vec<String> {
        planted.redact(&mut value);
        let values = value.as_object().unwrap().values();
        let mut kept: Vec<String> = values.map(Value::to_string).collect();
        kept.sort();
        kept
    }

    #[test]
    fn keys_that_redact_to_the_same_text_are_all_kept() {
        let planted = Planted::new();
        let (d0, d1) = (planted.digests()[0].clone(), planted.digests()[1].clone());
        let mut value = serde_json::json!({ d0.clone(): "fail", d1.clone(): "pass" });
        planted.redact(&mut value);
        assert_eq!(value.as_object().unwrap().len(), 2, "{value}");
        let both = serde_json::json!({ d0.clone(): "fail", d1.clone(): "pass" });
        assert_eq!(kept(&planted, both), [r#""fail""#, r#""pass""#]);
        let three = serde_json::json!({ d0: 1, d1: 2, "<planted>#2": 3 });
        assert_eq!(kept(&planted, three), ["1", "2", "3"]);
    }

    #[test]
    fn an_unread_source_is_recorded_by_its_error_code_never_its_text() {
        let planted = Planted::new();
        let missing = std::io::Error::from_raw_os_error(2);
        let read = Err(anyhow::Error::from(missing).context(r"read C:\private\service.log"));
        assert_eq!(planted.row(&read), "unread:error:2");
        let refused = Err(anyhow::anyhow!(
            r"the runner refused C:\private\service.log"
        ));
        assert_eq!(planted.row(&refused), "unread");
    }

    #[test]
    fn each_round_plants_new_credentials_one_per_role() {
        let (first, second) = (Planted::new(), Planted::new());
        assert_eq!(first.digests().len(), 2);
        assert_ne!(first.digests(), second.digests());
        assert!(first.digests().iter().all(|d| d.len() == 64));
    }
}
