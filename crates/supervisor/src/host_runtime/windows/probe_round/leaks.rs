//! The round's planted credentials and the scan for them (step 8c).
//!
//! A probe supervisor holds no coordinator credential, so the round makes
//! up one per role ([`Planted::new`]): random text that is no credential
//! anywhere. Their digests go with every launch's `prepare` as the
//! credentials the host holds, as a coordinator's do, so the runner
//! refuses a start whose environment holds one. Once the round has ended,
//! its evidence and the service logs it can read are scanned for each
//! planted text and each digest ([`Planted::row`]); a row that is not
//! `clean` fails the round. Neither the texts nor the digests are ever
//! written to the evidence.
use super::super::broker::credential_digest;
use crate::service::probe::expect::Check;

/// What a source the scan finds nothing in is recorded as.
pub const CLEAN: &str = "clean";
/// What a source holding a planted text or digest is recorded as.
pub const FOUND: &str = "found";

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

    /// Whether `bytes` hold a planted credential or its digest, compared
    /// without regard to ASCII case.
    fn found_in(&self, bytes: &[u8]) -> bool {
        let text = String::from_utf8_lossy(bytes).to_ascii_lowercase();
        let digests = self.digests();
        let needles = self.tokens.iter().chain(&digests);
        needles
            .map(|n| n.to_ascii_lowercase())
            .any(|n| text.contains(&n))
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
