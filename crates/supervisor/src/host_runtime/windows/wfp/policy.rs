//! The network policy for launches: block filters that leave an
//! AppContainer process of a runner account no socket at all.
//!
//! A launch's package SID does not exist before the launch does, so the
//! policy is keyed to what is fixed: the runner accounts every launch runs
//! as (the owner's decision of 2026-12-08). A filter applies where the
//! token passes an access check against a descriptor that names those
//! accounts, and where the token is in an AppContainer at all. The
//! descriptor also grants the two groups of all packages, without which no
//! AppContainer token passes; the runner services themselves are not in an
//! AppContainer and are left alone. A launch reaches its brokers over named
//! pipes, which these layers do not filter.
//!
//! Every object has a fixed key, and each filter stores the policy's
//! [`Policy::mark`], so [`Policy::state`] can tell a complete policy from a
//! missing or damaged one by key alone.
use super::conditions::{Condition, NO_PACKAGE};
use super::{Block, Engine, Stored, number};
use anyhow::{Result, ensure};
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::{
    FWPM_LAYER_ALE_AUTH_CONNECT_V4, FWPM_LAYER_ALE_AUTH_CONNECT_V6, FWPM_LAYER_ALE_AUTH_LISTEN_V4,
    FWPM_LAYER_ALE_AUTH_LISTEN_V6, FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4,
    FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V6, FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V4,
    FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V6,
};
use windows_sys::core::GUID;

/// What the policy's objects are called in the engine's listings.
const NAME: &str = "Agentc launch network policy";
/// The version of the policy's shape; part of every filter's mark.
const VERSION: &str = "agentc-launch-policy-1";

/// The layers the policy blocks at: outbound connections, inbound ones,
/// listening, and binding a port, each for IPv4 and IPv6.
fn layers() -> [(GUID, &'static str); 8] {
    [
        (FWPM_LAYER_ALE_AUTH_CONNECT_V4, "connect v4"),
        (FWPM_LAYER_ALE_AUTH_CONNECT_V6, "connect v6"),
        (FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4, "accept v4"),
        (FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V6, "accept v6"),
        (FWPM_LAYER_ALE_AUTH_LISTEN_V4, "listen v4"),
        (FWPM_LAYER_ALE_AUTH_LISTEN_V6, "listen v6"),
        (FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V4, "bind v4"),
        (FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V6, "bind v6"),
    ]
}

/// The keys of a policy's objects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keys {
    pub provider: u128,
    pub sublayer: u128,
    /// The first filter's key; the others follow it.
    pub filters: u128,
}

impl Keys {
    /// The keys of the installed host's policy, the same on every host.
    pub const fn installed() -> Self {
        Self {
            provider: 0xacbc_d977_f366_452b_99c0_a922_e00e_8967,
            sublayer: 0xc90a_d159_2846_46d4_a708_85dc_3a6d_2362,
            filters: 0x0fbb_0427_83a5_40da_800d_b04f_5190_7f00,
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
    fn filter(&self, index: usize) -> u128 {
        self.filters + index as u128
    }
}

/// What the engine holds of a policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// None of its objects.
    Absent,
    /// Some of it, or something else under its keys; each entry names one
    /// thing that is wrong.
    Damaged(Vec<String>),
    /// All of it, as [`Policy::apply`] adds it.
    Present,
}

/// The policy for the launches of some accounts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    keys: Keys,
    accounts: Vec<String>,
    package: Option<String>,
}

impl Policy {
    /// The policy with `keys` for AppContainer processes of `accounts`,
    /// each a SID as `S-1-...` text.
    pub fn new(keys: Keys, accounts: &[String]) -> Result<Self> {
        ensure!(!accounts.is_empty(), "a network policy names an account");
        for account in accounts {
            let digits = |text: &str| text.chars().all(|c| c.is_ascii_digit() || c == '-');
            let sid = account.strip_prefix("S-1-").filter(|rest| digits(rest));
            ensure!(sid.is_some(), "{account} is not a SID");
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

    /// Replaces whatever the engine holds under this policy's keys with the
    /// whole policy, in one transaction.
    pub fn apply(&self, engine: &Engine) -> Result<()> {
        engine.transact(|| {
            self.clear(engine)?;
            engine.add_provider(self.keys.provider, NAME)?;
            engine.add_sublayer(self.keys.sublayer, self.keys.provider, NAME)?;
            self.add_filters(engine)
        })
    }

    /// Removes everything under this policy's keys, in one transaction;
    /// `false` when there was nothing.
    pub fn remove(&self, engine: &Engine) -> Result<bool> {
        engine.transact(|| self.clear(engine))
    }

    /// What the engine holds of this policy.
    pub fn state(&self, engine: &Engine) -> Result<State> {
        let mut faults = Vec::new();
        let mut found = 0;
        for (present, what) in self.objects(engine, &mut faults)? {
            found += usize::from(present);
            if !present {
                faults.push(format!("no {what}"));
            }
        }
        Ok(match (found, faults.is_empty()) {
            (0, _) => State::Absent,
            (_, true) => State::Present,
            (_, false) => State::Damaged(faults),
        })
    }

    /// Whether each object is there, with its name; what is wrong with a
    /// filter that is there goes to `faults`.
    fn objects(&self, engine: &Engine, faults: &mut Vec<String>) -> Result<Vec<(bool, String)>> {
        let mut objects = vec![
            (
                engine.has_provider(self.keys.provider)?,
                "provider".to_owned(),
            ),
            (
                engine.has_sublayer(self.keys.sublayer)?,
                "sublayer".to_owned(),
            ),
        ];
        for (index, (layer, name)) in layers().into_iter().enumerate() {
            let stored = engine.filter(self.keys.filter(index))?;
            if let Some(stored) = &stored {
                faults.extend(
                    self.fault(stored, layer, engine.dynamic())
                        .map(|fault| format!("{name} filter: {fault}")),
                );
            }
            objects.push((stored.is_some(), format!("{name} filter")));
        }
        Ok(objects)
    }

    /// What differs between `stored` and this policy's filter at `layer`.
    fn fault(&self, stored: &Stored, layer: GUID, dynamic: bool) -> Option<&'static str> {
        let checks = [
            (stored.layer == number(layer), "another layer"),
            (stored.sublayer == self.keys.sublayer, "another sublayer"),
            (stored.blocks, "not a final block"),
            (stored.persistent != dynamic, "not persistent"),
            (stored.conditions == 2, "other conditions"),
            (stored.mark == self.mark(), "another policy's mark"),
        ];
        checks
            .into_iter()
            .find(|(holds, _)| !holds)
            .map(|(_, fault)| fault)
    }

    /// Adds the filter of every layer.
    fn add_filters(&self, engine: &Engine) -> Result<()> {
        let package = match &self.package {
            Some(sid) => Condition::PackageIs(sid.clone()),
            None => Condition::PackageIsNot(NO_PACKAGE.into()),
        };
        let conditions = [Condition::UserMatches(self.descriptor()), package];
        let (owner, mark) = (Some((self.keys.sublayer, self.keys.provider)), self.mark());
        for (index, (layer, _)) in layers().into_iter().enumerate() {
            let (key, name, mark) = (self.keys.filter(index), NAME, mark.as_slice());
            #[rustfmt::skip]
            engine.add(&Block { key, name, layer, owner, conditions: &conditions, mark })?;
        }
        Ok(())
    }

    /// Deletes every object under this policy's keys: the filters first,
    /// since a sublayer or provider in use cannot go. `false` when there
    /// was none.
    fn clear(&self, engine: &Engine) -> Result<bool> {
        let mut any = false;
        for index in 0..layers().len() {
            any |= engine.delete_filter(self.keys.filter(index))?;
        }
        any |= engine.delete_sublayer(self.keys.sublayer)?;
        any |= engine.delete_provider(self.keys.provider)?;
        Ok(any)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A policy for `accounts` with the installed keys.
    fn policy(accounts: &[&str]) -> Result<Policy> {
        let accounts: Vec<String> = accounts.iter().map(|sid| sid.to_string()).collect();
        Policy::new(Keys::installed(), &accounts)
    }

    #[test]
    fn the_descriptor_names_each_account_and_both_package_groups() {
        let policy = policy(&["S-1-5-80-1", "S-1-5-80-2"]).unwrap();
        let expected = "O:SYG:SYD:(A;;CC;;;S-1-5-80-1)(A;;CC;;;S-1-5-80-2)\
                        (A;;CC;;;AC)(A;;CC;;;S-1-15-2-2)";
        assert_eq!(policy.descriptor(), expected);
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
    fn the_filters_have_distinct_keys_beside_the_first() {
        let keys = Keys::fresh();
        assert_eq!(keys.filter(0), keys.filters);
        assert_eq!(keys.filter(7), keys.filters + 7);
        assert_ne!(Keys::installed().filter(7), Keys::installed().sublayer);
    }
}
