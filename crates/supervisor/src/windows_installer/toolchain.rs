//! The pinned toolchain (phase 8, step 8i): what a launch needs to build
//! and test the repository's workspace offline, as one part of the pinned
//! tool tree ([`super::tool_pins`]).
//!
//! The owner brings four directories beside the other tools:
//!
//! - `rust`: the Rust toolchain, with `rust\bin\cargo.exe`;
//! - `msvc`: Microsoft's compiler and linker in `bin`, `include` and `lib`;
//! - `sdk`: the Windows SDK's `include` and `lib`, each by part;
//! - `vendor`: the workspace's dependencies, as `cargo vendor` writes them.
//!
//! A host may do without all four, and its launches then build nothing. One
//! of them alone is refused. The fifth directory, `cargo`, is never the
//! owner's: it is every launch's `CARGO_HOME` and holds only
//! [`CARGO_CONFIG`], which `pin-tools` writes. A launch may read it and
//! change nothing in it, so nothing a launch does turns Cargo to another
//! source.
//!
//! A launch finds none of this through the registry or Visual Studio's
//! installer, which is how build scripts look for a compiler otherwise: its
//! environment names every directory ([`Toolchain::environment`]).
//!
//! Nothing here calls Windows. Paths are put together as text, because the
//! Linux build runs the same tests.
use crate::candidate::capability::Recorded;
use std::path::{Path, PathBuf};

/// The directories the owner brings, all of them or none.
pub const PARTS: [&str; 4] = ["rust", "msvc", "sdk", "vendor"];
/// The directory `pin-tools` makes.
pub const CARGO_HOME: &str = "cargo";
/// Cargo, below the tool tree. A tree with it has a toolchain.
const CARGO: &str = r"rust\bin\cargo.exe";

/// The compiler's telemetry program, which a toolchain must not bring. The
/// compiler starts one for each file it compiles, when it is there. In a
/// launch each waits for a network it does not have, and together they used
/// up the launch's processes and memory.
pub const TELEMETRY: &str = r"msvc\bin\vctip.exe";

/// The only file of every launch's `CARGO_HOME`: crates come from the
/// vendored directory and nothing is fetched. Cargo takes a relative
/// directory from the one above the file's own.
pub const CARGO_CONFIG: &str = "\
# Written by windows-host pin-tools: crates come from the pinned vendor
# directory, and nothing is fetched.
[source.crates-io]
replace-with = \"vendored\"

[source.vendored]
directory = \"vendor\"

[net]
offline = true
";

/// Variables every Windows process has and a launch otherwise does not.
/// The workspace's tests read them; a launch that builds gets this
/// process's own.
const ORDINARY: [&str; 4] = ["ComSpec", "ProgramFiles", "ProgramData", "SystemDrive"];

/// Where a build was seen inside a launch.
const EVIDENCE: &str = "windows-host-design.md, Step 8i";

/// The programs, and one library of the SDK, that must be recorded builds.
/// Their own bytes are recorded here; everything beside them is held by the
/// host's pins.
pub const RECORDED: [(&str, Recorded); 5] = [
    (
        CARGO,
        Recorded {
            version: "1.99.1",
            sha256: "aa5b8980be3681899fde765ba47e2ed361463ae9dd8ee7cd1963c18d23743a0f",
            evidence: EVIDENCE,
        },
    ),
    (
        r"rust\bin\rustc.exe",
        Recorded {
            version: "1.99.1",
            sha256: "ba03e3ba03a73d9fef19ab3659140f94b43615ec1d587fe9befc9aed3bd5aa72",
            evidence: EVIDENCE,
        },
    ),
    (
        r"msvc\bin\cl.exe",
        Recorded {
            version: "14.52.37032.0",
            sha256: "d8c46a127d398eba987caecda686ec54f8563774535d364a784aaffac7daadee",
            evidence: EVIDENCE,
        },
    ),
    (
        r"msvc\bin\link.exe",
        Recorded {
            version: "14.52.37032.0",
            sha256: "5aaf9365fabd86eb2a7f3fccd85c835e1453c462a93d44270058ba583414c276",
            evidence: EVIDENCE,
        },
    ),
    (
        r"sdk\lib\um\kernel32.Lib",
        Recorded {
            version: "10.0.26100.0",
            sha256: "842f5ce7ad8cf5aab7491b791e7968d2be510ae93f4019d3311797289399d221",
            evidence: EVIDENCE,
        },
    ),
];

/// The toolchain in one tool tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toolchain {
    tools: String,
}

impl Toolchain {
    /// The toolchain of the tree at `tools`, taken to be there.
    pub fn of(tools: &Path) -> Self {
        let tools = tools.display().to_string();
        Self {
            tools: tools.trim_end_matches('\\').to_owned(),
        }
    }

    /// The toolchain of the tree at `tools`, when it holds one.
    pub fn in_tools(tools: &Path) -> Option<Self> {
        let found = Self::of(tools);
        Path::new(&found.at(CARGO)).is_file().then_some(found)
    }

    /// `below` in the tool tree.
    fn at(&self, below: &str) -> String {
        format!(r"{}\{below}", self.tools)
    }

    /// The directories `below` in the tool tree, as a `;` list.
    fn list(&self, below: &[&str]) -> String {
        let paths: Vec<String> = below.iter().map(|part| self.at(part)).collect();
        paths.join(";")
    }

    /// Files that stand for its parts, by the name a round gives them:
    /// what a launch must not be able to change.
    pub fn landmarks(&self) -> [(&'static str, PathBuf); 5] {
        [
            ("tool_cargo", CARGO),
            ("tool_rustc", r"rust\bin\rustc.exe"),
            ("tool_linker", r"msvc\bin\link.exe"),
            ("tool_sdk", r"sdk\lib\um\kernel32.Lib"),
            ("seed_cargo", r"cargo\config.toml"),
        ]
        .map(|(label, below)| (label, self.at(below).into()))
    }

    /// The vendored dependencies.
    pub fn vendor(&self) -> PathBuf {
        self.at("vendor").into()
    }

    /// The directories it adds to a launch's `PATH`.
    pub fn path(&self) -> [PathBuf; 2] {
        [r"rust\bin", r"msvc\bin"].map(|part| self.at(part).into())
    }

    /// The variables it adds to a launch that builds into `target`. With
    /// `VCINSTALLDIR` set, rustc and build scripts take the compiler and
    /// the linker from `PATH` and look nowhere else.
    pub fn environment(&self, target: &Path) -> Vec<(&'static str, String)> {
        let include = [
            r"msvc\include",
            r"sdk\include\ucrt",
            r"sdk\include\um",
            r"sdk\include\shared",
        ];
        let libraries = [r"msvc\lib", r"sdk\lib\ucrt", r"sdk\lib\um"];
        let ordinary = ORDINARY.map(|name| Some((name, std::env::var(name).ok()?)));
        let named = [
            ("CARGO_HOME", self.at(CARGO_HOME)),
            ("CARGO_TARGET_DIR", target.display().to_string()),
            ("VCINSTALLDIR", self.at("msvc")),
            ("VSCMD_ARG_TGT_ARCH", "x64".to_owned()),
            ("INCLUDE", self.list(&include)),
            ("LIB", self.list(&libraries)),
        ];
        named
            .into_iter()
            .chain(ordinary.into_iter().flatten())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_variable_names_the_tool_tree_and_only_the_target_is_the_launchs() {
        let toolchain = Toolchain::of(Path::new(r"C:\p\tools\"));
        let set = toolchain.environment(Path::new(r"C:\l\1-work\target"));
        let value = |name: &str| {
            let found = set.iter().find(|(key, _)| *key == name);
            found.unwrap().1.clone()
        };
        assert_eq!(value("CARGO_HOME"), r"C:\p\tools\cargo");
        assert_eq!(value("CARGO_TARGET_DIR"), r"C:\l\1-work\target");
        for name in ["INCLUDE", "LIB"] {
            let listed = value(name);
            let below = |path: &str| path.starts_with(r"C:\p\tools\");
            assert!(listed.split(';').all(below), "{name}: {listed}");
        }
        let path = toolchain.path().map(|p| p.display().to_string());
        assert_eq!(path, [r"C:\p\tools\rust\bin", r"C:\p\tools\msvc\bin"]);
    }

    #[test]
    fn a_tool_tree_without_cargo_has_no_toolchain() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(Toolchain::in_tools(dir.path()), None);
    }

    #[test]
    fn the_cargo_configuration_replaces_the_registry_and_is_offline() {
        let parsed: toml::Value = toml::from_str(CARGO_CONFIG).unwrap();
        let replaced = parsed["source"]["crates-io"]["replace-with"].as_str();
        assert_eq!(replaced, Some("vendored"));
        let directory = parsed["source"]["vendored"]["directory"].as_str();
        assert!(PARTS.contains(&directory.unwrap()));
        assert_eq!(parsed["net"]["offline"].as_bool(), Some(true));
    }
}
