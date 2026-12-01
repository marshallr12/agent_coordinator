//! The build a client reports in `X-Coordinator-Client-Build`.
//!
//! Fixed grammar, one ASCII line of at most 512 bytes:
//! `<component>/<version> commit=<40-hex|unknown> repository=<url> dirty=<true|false> target=<os>-<arch>`
//! with single spaces between the five fields. A header is never a request
//! field, so older services ignore it and a malformed one stores nothing.
use serde_json::{Value, json};

/// The request header carrying the client's build.
pub const CLIENT_BUILD_HEADER: &str = "x-coordinator-client-build";
/// The longest accepted header value in bytes.
pub const MAX_CLIENT_BUILD_BYTES: usize = 512;

/// The components that report a build.
pub const COMPONENT_CLI: &str = "agent-coordinator";
pub const COMPONENT_SUPERVISOR: &str = "agentc-supervisor";
pub const COMPONENT_INTEGRATOR: &str = "agentc-integrator";

/// A parsed client build.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ClientBuild {
    pub component: String,
    pub version: String,
    pub commit: String,
    pub repository: String,
    pub dirty: bool,
    pub target: String,
}

fn token(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.bytes().all(|b| b.is_ascii_graphic())
}

fn name_token(value: &str, max: usize) -> bool {
    token(value, max)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'+'))
}

impl ClientBuild {
    /// This executable's build, reported as `component`.
    pub fn current(component: &str) -> Self {
        Self {
            component: component.to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
            commit: crate::BUILD_SOURCE_COMMIT.to_owned(),
            repository: crate::BUILD_SOURCE_REPOSITORY.to_owned(),
            dirty: crate::BUILD_DIRTY == "true",
            target: format!("{}-{}", crate::BUILD_TARGET_OS, crate::BUILD_TARGET_ARCH),
        }
    }

    /// The header value, or `None` when a field cannot be rendered in the grammar.
    pub fn header_value(&self) -> Option<String> {
        let value = format!(
            "{}/{} commit={} repository={} dirty={} target={}",
            self.component, self.version, self.commit, self.repository, self.dirty, self.target
        );
        Self::parse(&value).filter(|parsed| parsed == self)?;
        Some(value)
    }

    /// Strictly parses a header value; any deviation yields `None`.
    pub fn parse(value: &str) -> Option<Self> {
        if value.len() > MAX_CLIENT_BUILD_BYTES {
            return None;
        }
        let mut fields = value.split(' ');
        let (component, version) = fields.next()?.split_once('/')?;
        let commit = fields.next()?.strip_prefix("commit=")?;
        let repository = fields.next()?.strip_prefix("repository=")?;
        let dirty = match fields.next()?.strip_prefix("dirty=")? {
            "true" => true,
            "false" => false,
            _ => return None,
        };
        let target = fields.next()?.strip_prefix("target=")?;
        if fields.next().is_some() {
            return None;
        }
        let commit_ok = commit == "unknown"
            || (commit.len() == 40
                && commit
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        let target_ok = target
            .split_once('-')
            .is_some_and(|(os, arch)| name_token(os, 32) && name_token(arch, 32));
        if !(name_token(component, 64)
            && name_token(version, 64)
            && commit_ok
            && token(repository, 300)
            && target_ok)
        {
            return None;
        }
        Some(Self {
            component: component.to_owned(),
            version: version.to_owned(),
            commit: commit.to_owned(),
            repository: repository.to_owned(),
            dirty,
            target: target.to_owned(),
        })
    }

    /// The stored/served JSON form.
    pub fn to_json(&self) -> Value {
        json!({
            "component": self.component,
            "version": self.version,
            "commit": self.commit,
            "repository": self.repository,
            "dirty": self.dirty,
            "target": self.target,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

    #[test]
    fn current_build_round_trips_for_every_component() {
        for component in [COMPONENT_CLI, COMPONENT_SUPERVISOR, COMPONENT_INTEGRATOR] {
            let build = ClientBuild::current(component);
            let value = build.header_value().expect("renders");
            assert!(value.starts_with(&format!("{component}/")));
            assert_eq!(ClientBuild::parse(&value), Some(build));
        }
    }

    #[test]
    fn parsing_is_strict() {
        let good = format!(
            "agent-coordinator/0.1.0 commit={COMMIT} repository=https://example.test/r.git dirty=false target=linux-x86_64"
        );
        assert!(ClientBuild::parse(&good).is_some());
        let unknown = "agentc-supervisor/0.1.0 commit=unknown repository=unknown dirty=true target=unknown-unknown";
        assert!(ClientBuild::parse(unknown).unwrap().dirty);
        for bad in [
            "",
            "agent-coordinator/0.1.0",
            &good.replace("commit=0123", "commit=0X23"),
            &good.replace(COMMIT, &COMMIT[..39]),
            &good.replace(COMMIT, &COMMIT.to_uppercase()),
            &good.replace("dirty=false", "dirty=maybe"),
            &good.replace(" dirty", "  dirty"),
            &good.replace("linux-x86_64", "linux"),
            &good.replace("agent-coordinator/", "agent coordinator/"),
            &format!("{good} extra=1"),
            &format!("{good}\n"),
            &good.replace("https://example.test/r.git", "https://exämple.test"),
            &format!("{good}{}", "x".repeat(MAX_CLIENT_BUILD_BYTES)),
        ] {
            assert_eq!(ClientBuild::parse(bad), None, "{bad:?}");
        }
    }
}
