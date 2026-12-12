//! A role's provider credential on Windows (step 8d).
//!
//! A harness needs its role's long-lived Claude token (`claude
//! setup-token`). On Windows the token lives in the state directory of the
//! role's runner, as [`FILE`] in [`DIRECTORY`]: the implementer runner
//! holds the implementer's and the reviewer runner the reviewer's, and
//! neither account can read the other's. The supervisor never holds it.
//!
//! A start request may ask for it ([`super::runner`]'s
//! `provider_credential`). The runner then reads the file and adds the
//! token to the started process's environment and to nothing else: the
//! request carries no token, the journal records no environment, and every
//! refusal here names a file or a variable, never a value. A request that
//! asks for the credential and also names a provider credential variable
//! itself is refused, so a token never arrives over the runner's pipe on
//! this path.
//!
//! The file is read by handle as a launch's files are
//! ([`super::reader::validated_read`]): a regular, single-link file whose
//! real path is inside the real directory. Its text is checked as on Linux
//! ([`crate::launch::valid_token`]).
use super::launch_shell::WITHHELD;
use super::process::Command;
use super::reader::validated_read;
use crate::launch::{MAX_TOKEN_FILE_BYTES, valid_token};
use crate::profile::CLAUDE_TOKEN_ENV;
use anyhow::{Context, Result, ensure};
use std::path::{Path, PathBuf};

/// The directory in a runner's state directory that holds its role's
/// provider credential.
pub const DIRECTORY: &str = "provider";
/// The token file's name there, as on Linux. It must not end in `.json`:
/// the runner's journal reads every such file of its state directory.
pub const FILE: &str = "claude-token";

/// Where one runner's provider credential is.
#[derive(Debug, Clone)]
pub struct Store {
    directory: PathBuf,
}

impl Store {
    /// The store of the runner whose state directory is `state`.
    pub fn below(state: &Path) -> Self {
        Self {
            directory: state.join(DIRECTORY),
        }
    }

    /// The token file's path.
    pub fn file(&self) -> PathBuf {
        self.directory.join(FILE)
    }

    /// The role's token, read and checked. The error names the file and
    /// what is wrong with it, never its contents.
    fn token(&self) -> Result<String> {
        let file = self.file();
        ensure!(
            file.symlink_metadata().is_ok(),
            "no provider credential is enrolled for this role ({} is missing)",
            file.display()
        );
        let limit = usize::try_from(MAX_TOKEN_FILE_BYTES)?;
        let part = validated_read(&self.directory, Path::new(FILE), 0, limit);
        let part = part.with_context(|| format!("read {}", file.display()))?;
        valid_token(&part.bytes).with_context(|| format!("Claude token {}", file.display()))
    }

    /// `command` with the role's token as the harness reads it, for the
    /// launch `launch`. Refused when the command already names a provider
    /// credential variable, or when no usable token is enrolled.
    pub fn given(&self, launch: &str, command: &Command) -> Result<Command> {
        if let Some(name) = command.environment.keys().find(|name| names_provider(name)) {
            anyhow::bail!(
                "launch {launch} is not started: it asks for the role's provider credential \
                 and its environment names {name} itself"
            );
        }
        let token = self
            .token()
            .with_context(|| format!("launch {launch} is not started"))?;
        let mut command = command.clone();
        command
            .environment
            .insert(CLAUDE_TOKEN_ENV.to_owned(), token);
        Ok(command)
    }
}

/// Whether `name` is a variable the harness takes a provider credential
/// from, compared without regard to case as Windows compares names.
fn names_provider(name: &str) -> bool {
    WITHHELD.iter().any(|held| held.eq_ignore_ascii_case(name))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    /// A text that is no credential.
    const SYNTHETIC: &str = "synthetic-provider-token-8d";

    /// A command whose environment holds `pairs`.
    fn command(pairs: &[(&str, &str)]) -> Command {
        let pair = |(name, value): &(&str, &str)| (name.to_string(), value.to_string());
        Command {
            argv: vec!["harness.exe".into()],
            directory: "C:\\work".into(),
            environment: pairs.iter().map(pair).collect::<BTreeMap<_, _>>(),
            output: "C:\\control\\output.log".into(),
        }
    }

    /// A state directory whose store holds `text`, when given.
    fn store(text: Option<&str>) -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::below(dir.path());
        if let Some(text) = text {
            std::fs::create_dir(dir.path().join(DIRECTORY)).unwrap();
            std::fs::write(store.file(), text).unwrap();
        }
        (dir, store)
    }

    #[test]
    fn the_enrolled_token_is_added_to_the_started_command_alone() {
        let (_dir, store) = store(Some(&format!("{SYNTHETIC}\r\n")));
        let asked = command(&[("PATH", "C:\\tools")]);
        let given = store.given("l1", &asked).unwrap();
        assert_eq!(given.environment[CLAUDE_TOKEN_ENV], SYNTHETIC);
        assert_eq!(given.environment["PATH"], "C:\\tools");
        assert_eq!(given.environment.len(), 2);
        assert!(!asked.environment.contains_key(CLAUDE_TOKEN_ENV));
        assert_eq!((given.argv, given.output), (asked.argv, asked.output));
    }

    #[test]
    fn a_role_with_no_token_and_a_token_that_is_not_one_refuse_the_start() {
        let (_dir, none) = store(None);
        let refused = format!("{:#}", none.given("l1", &command(&[])).unwrap_err());
        assert!(
            refused.starts_with("launch l1 is not started: no provider credential"),
            "{refused}"
        );
        for bad in ["", "two words", "caf\u{e9}", &"x".repeat(5000)] {
            let (_dir, store) = store(Some(bad));
            let refused = format!("{:#}", store.given("l1", &command(&[])).unwrap_err());
            assert!(refused.contains("claude-token"), "{refused}");
            assert!(bad.is_empty() || !refused.contains(bad), "{refused}");
        }
    }

    #[test]
    fn a_request_that_names_a_provider_variable_itself_is_refused_whatever_its_case() {
        let (_dir, store) = store(Some(SYNTHETIC));
        for name in [
            "CLAUDE_CODE_OAUTH_TOKEN",
            "anthropic_api_key",
            "Claude_Code_OAuth_Token",
        ] {
            let refused = store
                .given("l1", &command(&[(name, "from-the-pipe")]))
                .unwrap_err();
            let refused = refused.to_string();
            assert!(
                refused.contains(name) && !refused.contains("from-the-pipe"),
                "{refused}"
            );
        }
    }

    #[test]
    fn a_token_file_that_is_a_link_is_not_read() {
        let (dir, store) = store(None);
        std::fs::create_dir(dir.path().join(DIRECTORY)).unwrap();
        let elsewhere = dir.path().join("elsewhere");
        std::fs::write(&elsewhere, SYNTHETIC).unwrap();
        std::fs::hard_link(&elsewhere, store.file()).unwrap();
        let refused = format!("{:#}", store.given("l1", &command(&[])).unwrap_err());
        assert!(
            refused.contains("read ") && !refused.contains(SYNTHETIC),
            "{refused}"
        );
    }
}
