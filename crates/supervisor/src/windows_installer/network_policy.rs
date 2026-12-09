//! The launch network policy as text and numbers (step 8e): which accounts
//! it names, the keys of its objects, the descriptor a token must match,
//! what every filter stores and who may read it. Nothing here calls the
//! operating system, so the installer's model, the runner's settings and
//! the Windows filter engine code all read the same policy from one place.
//!
//! A launch's package SID does not exist before the launch does, so the
//! policy is keyed to what is fixed: the runner accounts every launch runs
//! as (the owner's decision of 2026-12-08). A filter applies where the
//! token passes an access check against a descriptor that names those
//! accounts, and where the token is in an AppContainer at all. The
//! descriptor also grants the two groups of all packages, without which no
//! AppContainer token passes; the runner services themselves are not in an
//! AppContainer and are left alone.
use crate::service::pipe_policy::checked_sid;
use anyhow::{Result, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};

/// What the policy's objects are called in the engine's listings.
pub const NAME: &str = "Agentc launch network policy";
/// The version of the policy's shape; part of every filter's mark.
pub const VERSION: &str = "agentc-launch-policy-1";
/// How many filters the policy has: one for each layer it blocks at.
pub const FILTERS: usize = 8;

/// The keys of a policy's objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keys {
    pub provider: u128,
    pub sublayer: u128,
    /// The first filter's key; the others follow it.
    pub filters: u128,
}

impl Keys {
    /// The keys of the policy of the host whose services' names start with
    /// `prefix`: the same on every machine, and different for every prefix,
    /// so a test host installed beside a real one has a policy of its own.
    pub fn of(prefix: &str) -> Self {
        let key = |what: &str| {
            let text = format!("{NAME} {what} {}", prefix.to_uppercase());
            let digest = Sha256::digest(text.as_bytes());
            let (first, _) = digest.as_slice().split_at(16);
            u128::from_be_bytes(first.try_into().expect("sixteen bytes"))
        };
        Self {
            provider: key("provider"),
            sublayer: key("sublayer"),
            filters: key("filters") & !0xff,
        }
    }

    /// Keys nothing else has, for a test's own policy.
    pub fn fresh() -> Self {
        let new = || uuid::Uuid::new_v4().as_u128();
        Self {
            provider: new(),
            sublayer: new(),
            filters: new() & !0xff,
        }
    }

    /// The key of the filter at the layer `index`.
    pub fn filter(&self, index: usize) -> u128 {
        self.filters + index as u128
    }
}

/// What the engine holds of a policy.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// None of its objects.
    #[default]
    Absent,
    /// Some of it, or something else under its keys; each entry names one
    /// thing that is wrong.
    Damaged(Vec<String>),
    /// All of it, as it is applied.
    Present,
}

/// The policy for the launches of some accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    /// The keys of its objects.
    pub keys: Keys,
    /// The accounts whose AppContainer processes it blocks, as SID text.
    /// The same accounts may read its objects.
    pub accounts: Vec<String>,
    /// The one package it is narrowed to, for a test's own launch.
    pub package: Option<String>,
}

impl Spec {
    /// The policy with `keys` for AppContainer processes of `accounts`,
    /// each a SID as `S-1-...` text. A SID is spliced into SDDL, so
    /// anything else could add an entry of its own and is refused.
    pub fn new(keys: Keys, accounts: &[String]) -> Result<Self> {
        ensure!(!accounts.is_empty(), "a network policy names an account");
        for account in accounts {
            checked_sid(account)?;
        }
        let (accounts, package) = (accounts.to_vec(), None);
        Ok(Self {
            keys,
            accounts,
            package,
        })
    }

    /// The same policy for the one package `sid` alone, so that a test
    /// touches nothing but its own launch. The installed policy is never
    /// narrowed.
    pub fn narrowed_to(mut self, sid: &str) -> Self {
        self.package = Some(sid.to_owned());
        self
    }

    /// The descriptor a token must match: each account, and the groups of
    /// all packages and of all restricted packages.
    pub fn descriptor(&self) -> String {
        let grant = |sid: &str| format!("(A;;CC;;;{sid})");
        let accounts: String = self.accounts.iter().map(|sid| grant(sid)).collect();
        format!("O:SYG:SYD:{accounts}{}{}", grant("AC"), grant("S-1-15-2-2"))
    }

    /// What every filter of this policy stores: its shape's version and
    /// exactly who it applies to.
    pub fn mark(&self) -> Vec<u8> {
        let package = self.package.as_deref().unwrap_or("any");
        format!("{VERSION} {} package {package}", self.descriptor()).into_bytes()
    }

    /// The entry of an object's access list that lets `account` read the
    /// object, as Windows prints it.
    pub fn reader(account: &str) -> String {
        format!("(A;;LO;;;{account})")
    }

    /// The access list each object is given: every account may read it.
    /// Windows keeps the entries an object inherits, which let
    /// administrators and its own firewall services manage it.
    pub fn readers(&self) -> String {
        let entries: String = self.accounts.iter().map(|sid| Self::reader(sid)).collect();
        format!("D:{entries}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A policy for `accounts` with the default host's keys.
    fn policy(accounts: &[&str]) -> Result<Spec> {
        let accounts: Vec<String> = accounts.iter().map(|sid| sid.to_string()).collect();
        Spec::new(Keys::of("agentc"), &accounts)
    }

    #[test]
    fn the_descriptor_names_each_account_and_both_package_groups() {
        let policy = policy(&["S-1-5-80-1", "S-1-5-80-2"]).unwrap();
        let expected = "O:SYG:SYD:(A;;CC;;;S-1-5-80-1)(A;;CC;;;S-1-5-80-2)\
                        (A;;CC;;;AC)(A;;CC;;;S-1-15-2-2)";
        assert_eq!(policy.descriptor(), expected);
    }

    #[test]
    fn each_account_and_nobody_else_is_given_read_access() {
        let policy = policy(&["S-1-5-80-1", "S-1-5-80-2"]).unwrap();
        assert_eq!(
            policy.readers(),
            "D:(A;;LO;;;S-1-5-80-1)(A;;LO;;;S-1-5-80-2)"
        );
    }

    #[test]
    fn no_account_and_text_that_is_not_a_sid_are_refused() {
        assert!(policy(&[]).is_err());
        assert!(policy(&["WD"]).is_err());
        assert!(policy(&["S-1-5-80-1)(A;;CC;;;WD"]).is_err());
    }

    #[test]
    fn the_mark_differs_with_the_accounts_and_with_a_narrowing() {
        let (one, other) = (
            policy(&["S-1-5-80-1"]).unwrap(),
            policy(&["S-1-5-80-2"]).unwrap(),
        );
        assert_ne!(one.mark(), other.mark());
        assert_ne!(one.mark(), one.clone().narrowed_to("S-1-15-2-9").mark());
    }

    #[test]
    fn keys_follow_from_the_prefix_whatever_its_case_and_differ_between_prefixes() {
        let keys = Keys::of("agentc");
        assert_eq!(keys, Keys::of("AgentC"));
        let other = Keys::of("agentc-t0123456789");
        assert_ne!(keys.provider, other.provider);
        assert_ne!(keys.sublayer, other.sublayer);
        assert_ne!(keys.filters, other.filters);
        assert_ne!(keys.provider, keys.sublayer);
    }

    #[test]
    fn the_filters_have_distinct_keys_beside_the_first() {
        let keys = Keys::fresh();
        assert_eq!(keys.filter(0), keys.filters);
        assert_eq!(keys.filter(FILTERS - 1), keys.filters + 7);
        assert_eq!(Keys::of("agentc").filters & 0xff, 0);
    }
}
