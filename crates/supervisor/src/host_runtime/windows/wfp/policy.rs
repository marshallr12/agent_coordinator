//! The launch network policy in the filter engine: block filters that
//! leave an AppContainer process of a runner account no socket at all.
//! What the policy says is [`Spec`], which calls nothing; this module adds
//! it to the engine, reads it back and removes it. A launch reaches its
//! brokers over named pipes, which these layers do not filter.
//!
//! Every object has a fixed key, and each filter stores the policy's mark,
//! so [`Policy::state`] can tell a complete policy from a missing or
//! damaged one by key alone. Each object's access list lets the policy's
//! accounts read it ([`super::security`]), so a runner can make that check
//! itself; [`Policy::audited`] also reads the access lists, which only an
//! administrator can.
use super::conditions::{Condition, NO_PACKAGE};
use super::security::Object;
use super::{Block, Engine, Stored, number};
use crate::windows_installer::network_policy::{FILTERS, NAME, Spec};
pub use crate::windows_installer::network_policy::{Keys, State};
use anyhow::Result;
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::{
    FWPM_LAYER_ALE_AUTH_CONNECT_V4, FWPM_LAYER_ALE_AUTH_CONNECT_V6, FWPM_LAYER_ALE_AUTH_LISTEN_V4,
    FWPM_LAYER_ALE_AUTH_LISTEN_V6, FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V4,
    FWPM_LAYER_ALE_AUTH_RECV_ACCEPT_V6, FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V4,
    FWPM_LAYER_ALE_RESOURCE_ASSIGNMENT_V6,
};
use windows_sys::core::GUID;

/// The layers the policy blocks at: outbound connections, inbound ones,
/// listening, and binding a port, each for IPv4 and IPv6.
fn layers() -> [(GUID, &'static str); FILTERS] {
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

/// One object of a policy: its kind, its key and what a fault calls it.
type Named = (Object, u128, String);

/// A policy as the filter engine holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy(Spec);

impl Policy {
    /// The policy with `keys` for AppContainer processes of `accounts`,
    /// each a SID as `S-1-...` text.
    pub fn new(keys: Keys, accounts: &[String]) -> Result<Self> {
        Spec::new(keys, accounts).map(Self)
    }

    /// The policy `spec` describes.
    pub fn of(spec: Spec) -> Self {
        Self(spec)
    }

    /// The same policy for the one package `sid` alone ([`Spec::narrowed_to`]).
    pub fn narrowed_to(self, sid: &str) -> Self {
        Self(self.0.narrowed_to(sid))
    }

    /// Replaces whatever the engine holds under this policy's keys with the
    /// whole policy, readable by its accounts, in one transaction.
    pub fn apply(&self, engine: &Engine) -> Result<()> {
        let keys = &self.0.keys;
        engine.transact(|| {
            let readers = self.0.readers();
            self.clear(engine)?;
            engine.add_provider(keys.provider, NAME, Some(&readers))?;
            engine.add_sublayer(keys.sublayer, keys.provider, NAME, Some(&readers))?;
            self.add_filters(engine, &readers)
        })
    }

    /// Removes everything under this policy's keys, in one transaction;
    /// `false` when there was nothing, and then nothing is written.
    pub fn remove(&self, engine: &Engine) -> Result<bool> {
        if self.state(engine)? == State::Absent {
            return Ok(false);
        }
        engine.transact(|| self.clear(engine))
    }

    /// What the engine holds of this policy, as any account that may read
    /// its objects sees it.
    pub fn state(&self, engine: &Engine) -> Result<State> {
        let (mut faults, mut found) = (Vec::new(), 0);
        for (object, key, what) in self.named() {
            let present = self.present(engine, object, key, &what, &mut faults)?;
            found += usize::from(present);
        }
        Ok(match (found, faults.is_empty()) {
            (0, _) => State::Absent,
            (_, true) => State::Present,
            (_, false) => State::Damaged(faults),
        })
    }

    /// [`Policy::state`], and also damaged where an object's access list
    /// does not let one of the accounts read it. Reading an access list
    /// takes an administrator.
    pub fn audited(&self, engine: &Engine) -> Result<State> {
        let mut faults = match self.state(engine)? {
            State::Absent => return Ok(State::Absent),
            State::Damaged(faults) => faults,
            State::Present => Vec::new(),
        };
        for (object, key, what) in self.named() {
            faults.extend(self.unreadable(engine, object, key, &what)?);
        }
        Ok(match faults.is_empty() {
            true => State::Present,
            false => State::Damaged(faults),
        })
    }

    /// Every object of the policy: the provider, the sublayer and the
    /// filter of each layer.
    fn named(&self) -> Vec<Named> {
        let keys = &self.0.keys;
        let mut all = vec![
            (Object::Provider, keys.provider, "provider".to_owned()),
            (Object::Sublayer, keys.sublayer, "sublayer".to_owned()),
        ];
        let filters = layers().into_iter().enumerate();
        all.extend(filters.map(|(index, (_, name))| {
            (Object::Filter, keys.filter(index), format!("{name} filter"))
        }));
        all
    }

    /// Whether the engine has the object; that it is missing, or what is
    /// wrong with a filter that is there, goes to `faults`.
    fn present(
        &self,
        engine: &Engine,
        object: Object,
        key: u128,
        what: &str,
        faults: &mut Vec<String>,
    ) -> Result<bool> {
        let present = match object {
            Object::Provider => engine.has_provider(key)?,
            Object::Sublayer => engine.has_sublayer(key)?,
            Object::Filter => match engine.filter(key)? {
                Some(stored) => {
                    let fault = self.fault(&stored, key, engine.dynamic());
                    faults.extend(fault.map(|fault| format!("{what}: {fault}")));
                    true
                }
                None => false,
            },
        };
        if !present {
            faults.push(format!("no {what}"));
        }
        Ok(present)
    }

    /// Each account the access list of the object, if the engine has it,
    /// does not let read it.
    fn unreadable(
        &self,
        engine: &Engine,
        object: Object,
        key: u128,
        what: &str,
    ) -> Result<Vec<String>> {
        let there = match object {
            Object::Provider => engine.has_provider(key)?,
            Object::Sublayer => engine.has_sublayer(key)?,
            Object::Filter => engine.filter(key)?.is_some(),
        };
        if !there {
            return Ok(Vec::new());
        }
        let list = engine.access(object, key)?;
        let denied = |account: &&String| !list.contains(&Spec::reader(account));
        let accounts = self.0.accounts.iter().filter(denied);
        Ok(accounts
            .map(|account| format!("{what}: {account} may not read it"))
            .collect())
    }

    /// What differs between `stored` and this policy's filter with `key`.
    fn fault(&self, stored: &Stored, key: u128, dynamic: bool) -> Option<&'static str> {
        let index = (key - self.0.keys.filters) as usize;
        let checks = [
            (stored.layer == number(layers()[index].0), "another layer"),
            (stored.sublayer == self.0.keys.sublayer, "another sublayer"),
            (stored.blocks, "not a final block"),
            (stored.persistent != dynamic, "not persistent"),
            (stored.conditions == 2, "other conditions"),
            (stored.mark == self.0.mark(), "another policy's mark"),
        ];
        checks
            .into_iter()
            .find(|(holds, _)| !holds)
            .map(|(_, fault)| fault)
    }

    /// Adds the filter of every layer, each with the access list `readers`.
    fn add_filters(&self, engine: &Engine, readers: &str) -> Result<()> {
        let package = match &self.0.package {
            Some(sid) => Condition::PackageIs(sid.clone()),
            None => Condition::PackageIsNot(NO_PACKAGE.into()),
        };
        let conditions = [Condition::UserMatches(self.0.descriptor()), package];
        let keys = &self.0.keys;
        let (owner, mark) = (Some((keys.sublayer, keys.provider)), self.0.mark());
        for (index, (layer, _)) in layers().into_iter().enumerate() {
            let (key, name, mark) = (keys.filter(index), NAME, mark.as_slice());
            let access = Some(readers);
            #[rustfmt::skip]
            engine.add(&Block { key, name, layer, owner, conditions: &conditions, mark, access })?;
        }
        Ok(())
    }

    /// Deletes every object under this policy's keys: the filters first,
    /// since a sublayer or provider in use cannot go. `false` when there
    /// was none.
    fn clear(&self, engine: &Engine) -> Result<bool> {
        let keys = &self.0.keys;
        let mut any = false;
        for index in 0..FILTERS {
            any |= engine.delete_filter(keys.filter(index))?;
        }
        any |= engine.delete_sublayer(keys.sublayer)?;
        any |= engine.delete_provider(keys.provider)?;
        Ok(any)
    }
}
