//! The Windows Filtering Platform: a session with the filter engine, and
//! the providers, sublayers and block filters it adds, reads and deletes.
//!
//! Every object has a key its caller chooses, as a `u128`, so that it can be
//! found again by key alone. [`conditions`] says what a filter applies to;
//! [`policy`] is the one policy the host installs for its launches.
pub mod conditions;
pub mod guard;
pub mod policy;
pub mod security;

use super::sys::Descriptor;
use super::text::wide;
use anyhow::{Result, bail, ensure};
use conditions::{Condition, Held};
use std::ffi::c_void;
use windows_sys::Win32::Foundation::{
    FWP_E_FILTER_NOT_FOUND, FWP_E_PROVIDER_NOT_FOUND, FWP_E_SUBLAYER_NOT_FOUND, HANDLE,
};
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::{
    FWP_ACTION_BLOCK, FWP_BYTE_BLOB, FWP_EMPTY, FWPM_FILTER_CONDITION0,
    FWPM_FILTER_FLAG_CLEAR_ACTION_RIGHT, FWPM_FILTER_FLAG_PERSISTENT, FWPM_FILTER0,
    FWPM_PROVIDER_FLAG_PERSISTENT, FWPM_PROVIDER0, FWPM_SESSION_FLAG_DYNAMIC, FWPM_SESSION0,
    FWPM_SUBLAYER_FLAG_PERSISTENT, FWPM_SUBLAYER0, FwpmEngineClose0, FwpmEngineOpen0,
    FwpmFilterAdd0, FwpmFilterDeleteByKey0, FwpmFilterGetByKey0, FwpmFreeMemory0, FwpmProviderAdd0,
    FwpmProviderDeleteByKey0, FwpmProviderGetByKey0, FwpmSubLayerAdd0, FwpmSubLayerDeleteByKey0,
    FwpmSubLayerGetByKey0, FwpmTransactionAbort0, FwpmTransactionBegin0, FwpmTransactionCommit0,
};
use windows_sys::Win32::System::Rpc::RPC_C_AUTHN_WINNT;
use windows_sys::core::GUID;

/// A block filter to add.
#[derive(Clone, Copy)]
pub struct Block<'a> {
    /// The filter's own key.
    pub key: u128,
    pub name: &'a str,
    /// The layer it filters at.
    pub layer: GUID,
    /// Its sublayer's key and its provider's; `None` is the default
    /// sublayer and no provider.
    pub owner: Option<(u128, u128)>,
    pub conditions: &'a [Condition],
    /// Bytes stored with the filter and read back with it.
    pub mark: &'a [u8],
    /// The access list the filter gets besides what it inherits, as
    /// SDDL; `None` leaves it what it inherits.
    pub access: Option<&'a str>,
}

/// What the engine holds for one filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub layer: u128,
    pub sublayer: u128,
    /// Whether its action is a block no other sublayer can undo.
    pub blocks: bool,
    /// Whether it outlives the session that added it and a restart.
    pub persistent: bool,
    pub conditions: u32,
    pub mark: Vec<u8>,
}

/// A session with the filter engine.
#[derive(Debug)]
pub struct Engine {
    handle: HANDLE,
    dynamic: bool,
}

impl Engine {
    /// Opens a session. In a `dynamic` one nothing added is persistent:
    /// Windows removes it as soon as the session ends, however it ends.
    pub fn open(dynamic: bool) -> Result<Self> {
        // SAFETY: an all-zero session is the documented default.
        let mut session: FWPM_SESSION0 = unsafe { std::mem::zeroed() };
        session.flags = if dynamic {
            FWPM_SESSION_FLAG_DYNAMIC
        } else {
            0
        };
        let mut handle: HANDLE = std::ptr::null_mut();
        // SAFETY: the session outlives the call and `handle` receives a
        // handle that [`Drop`] closes once.
        let status = unsafe {
            let (local, own) = (std::ptr::null(), std::ptr::null());
            FwpmEngineOpen0(local, RPC_C_AUTHN_WINNT, own, &session, &mut handle)
        };
        succeeded(status, "FwpmEngineOpen0")?;
        Ok(Self { handle, dynamic })
    }

    /// Whether this is a dynamic session, in which nothing is persistent.
    pub fn dynamic(&self) -> bool {
        self.dynamic
    }

    /// Runs `work` in one transaction: all of it is committed, or, when it
    /// fails, none of it.
    pub fn transact<T>(&self, work: impl FnOnce() -> Result<T>) -> Result<T> {
        // SAFETY: the handle is this open session's.
        succeeded(
            unsafe { FwpmTransactionBegin0(self.handle, 0) },
            "FwpmTransactionBegin0",
        )?;
        let done = work().and_then(|value| {
            // SAFETY: as above; the transaction was begun here.
            let status = unsafe { FwpmTransactionCommit0(self.handle) };
            succeeded(status, "FwpmTransactionCommit0").map(|()| value)
        });
        if done.is_err() {
            // SAFETY: as above. Nothing more can be done if the abort fails.
            unsafe { FwpmTransactionAbort0(self.handle) };
        }
        done
    }

    /// Adds the provider `key`, which only labels what belongs together,
    /// with the access list `access` besides what it inherits.
    pub fn add_provider(&self, key: u128, name: &str, access: Option<&str>) -> Result<()> {
        let (mut name, access) = (wide(name)?, descriptor(access)?);
        // SAFETY: an all-zero provider is valid.
        let mut provider: FWPM_PROVIDER0 = unsafe { std::mem::zeroed() };
        provider.providerKey = GUID::from_u128(key);
        provider.displayData.name = name.as_mut_ptr();
        provider.flags = self.flag(FWPM_PROVIDER_FLAG_PERSISTENT);
        // SAFETY: the provider, its name and the descriptor outlive the call.
        let status = unsafe { FwpmProviderAdd0(self.handle, &provider, pointer(&access)) };
        succeeded(status, "FwpmProviderAdd0")
    }

    /// Adds the sublayer `key` of `provider` with the highest weight and
    /// the access list `access` besides what it inherits.
    pub fn add_sublayer(
        &self,
        key: u128,
        provider: u128,
        name: &str,
        access: Option<&str>,
    ) -> Result<()> {
        let (mut name, mut provider) = (wide(name)?, GUID::from_u128(provider));
        let access = descriptor(access)?;
        // SAFETY: an all-zero sublayer is valid.
        let mut sublayer: FWPM_SUBLAYER0 = unsafe { std::mem::zeroed() };
        sublayer.subLayerKey = GUID::from_u128(key);
        sublayer.displayData.name = name.as_mut_ptr();
        sublayer.flags = self.flag(FWPM_SUBLAYER_FLAG_PERSISTENT);
        sublayer.providerKey = &mut provider;
        sublayer.weight = u16::MAX;
        // SAFETY: the sublayer and all it points at outlive the call.
        let status = unsafe { FwpmSubLayerAdd0(self.handle, &sublayer, pointer(&access)) };
        succeeded(status, "FwpmSubLayerAdd0")
    }

    /// Adds `block`: a filter that blocks at its layer wherever every one
    /// of its conditions holds, and that no other sublayer can undo.
    pub fn add(&self, block: &Block<'_>) -> Result<()> {
        let mut held = Held::default();
        let mut list = held.all(block.conditions)?;
        let (mut name, mut mark) = (wide(block.name)?, block.mark.to_vec());
        let access = descriptor(block.access)?;
        let mut provider = GUID::from_u128(block.owner.map_or(0, |(_, provider)| provider));
        let mut filter = block_filter(block, &mut name, &mut list, &mut mark);
        filter.flags |= self.flag(FWPM_FILTER_FLAG_PERSISTENT);
        if block.owner.is_some() {
            filter.providerKey = &mut provider;
        }
        // SAFETY: the filter and all it points at (`name`, `list`, `held`,
        // `mark`, `provider`, `access`) outlive the call; the engine copies
        // them.
        let status =
            unsafe { FwpmFilterAdd0(self.handle, &filter, pointer(&access), std::ptr::null_mut()) };
        succeeded(status, "FwpmFilterAdd0")
    }

    /// What the engine holds for the filter `key`, if it has one.
    pub fn filter(&self, key: u128) -> Result<Option<Stored>> {
        let (key, mut found) = (GUID::from_u128(key), std::ptr::null_mut::<FWPM_FILTER0>());
        // SAFETY: `found` receives an allocation freed below.
        let status = unsafe { FwpmFilterGetByKey0(self.handle, &key, &mut found) };
        if missing(status, FWP_E_FILTER_NOT_FOUND, "FwpmFilterGetByKey0")? {
            return Ok(None);
        }
        // SAFETY: the engine returned a valid filter, read before it is freed.
        let stored = unsafe { stored(&*found) };
        free(found);
        Ok(Some(stored))
    }

    /// Whether the engine has the provider `key`.
    pub fn has_provider(&self, key: u128) -> Result<bool> {
        let (key, mut found) = (GUID::from_u128(key), std::ptr::null_mut());
        // SAFETY: `found` receives an allocation freed below.
        let status = unsafe { FwpmProviderGetByKey0(self.handle, &key, &mut found) };
        let absent = missing(status, FWP_E_PROVIDER_NOT_FOUND, "FwpmProviderGetByKey0")?;
        free(found);
        Ok(!absent)
    }

    /// Whether the engine has the sublayer `key`.
    pub fn has_sublayer(&self, key: u128) -> Result<bool> {
        let (key, mut found) = (GUID::from_u128(key), std::ptr::null_mut());
        // SAFETY: `found` receives an allocation freed below.
        let status = unsafe { FwpmSubLayerGetByKey0(self.handle, &key, &mut found) };
        let absent = missing(status, FWP_E_SUBLAYER_NOT_FOUND, "FwpmSubLayerGetByKey0")?;
        free(found);
        Ok(!absent)
    }

    /// Deletes the filter `key`; `false` when there was none.
    pub fn delete_filter(&self, key: u128) -> Result<bool> {
        let key = GUID::from_u128(key);
        // SAFETY: the key outlives the call.
        let status = unsafe { FwpmFilterDeleteByKey0(self.handle, &key) };
        Ok(!missing(
            status,
            FWP_E_FILTER_NOT_FOUND,
            "FwpmFilterDeleteByKey0",
        )?)
    }

    /// Deletes the sublayer `key`, which must hold no filter; `false` when
    /// there was none.
    pub fn delete_sublayer(&self, key: u128) -> Result<bool> {
        let key = GUID::from_u128(key);
        // SAFETY: the key outlives the call.
        let status = unsafe { FwpmSubLayerDeleteByKey0(self.handle, &key) };
        Ok(!missing(
            status,
            FWP_E_SUBLAYER_NOT_FOUND,
            "FwpmSubLayerDeleteByKey0",
        )?)
    }

    /// Deletes the provider `key`, which nothing may still name; `false`
    /// when there was none.
    pub fn delete_provider(&self, key: u128) -> Result<bool> {
        let key = GUID::from_u128(key);
        // SAFETY: the key outlives the call.
        let status = unsafe { FwpmProviderDeleteByKey0(self.handle, &key) };
        Ok(!missing(
            status,
            FWP_E_PROVIDER_NOT_FOUND,
            "FwpmProviderDeleteByKey0",
        )?)
    }

    /// `persistent` outside a dynamic session, where nothing can be.
    fn flag(&self, persistent: u32) -> u32 {
        if self.dynamic { 0 } else { persistent }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: the handle came from FwpmEngineOpen0 and is closed once.
        unsafe { FwpmEngineClose0(self.handle) };
    }
}

/// The descriptor that holds the access list `sddl`, when there is one.
fn descriptor(sddl: Option<&str>) -> Result<Option<Descriptor>> {
    sddl.map(Descriptor::parse).transpose()
}

/// `descriptor` as the engine takes it: null for none.
fn pointer(descriptor: &Option<Descriptor>) -> *mut c_void {
    descriptor
        .as_ref()
        .map_or(std::ptr::null_mut(), Descriptor::pointer)
}

/// The engine's form of `block`; the result points into the other arguments.
fn block_filter(
    block: &Block<'_>,
    name: &mut [u16],
    conditions: &mut [FWPM_FILTER_CONDITION0],
    mark: &mut [u8],
) -> FWPM_FILTER0 {
    // SAFETY: an all-zero filter is valid: the default sublayer, no provider.
    let mut filter: FWPM_FILTER0 = unsafe { std::mem::zeroed() };
    filter.filterKey = GUID::from_u128(block.key);
    filter.displayData.name = name.as_mut_ptr();
    filter.flags = FWPM_FILTER_FLAG_CLEAR_ACTION_RIGHT;
    filter.layerKey = block.layer;
    filter.subLayerKey = GUID::from_u128(block.owner.map_or(0, |(sublayer, _)| sublayer));
    filter.providerData = blob(mark);
    filter.action.r#type = FWP_ACTION_BLOCK;
    filter.weight.r#type = FWP_EMPTY;
    filter.numFilterConditions = conditions.len() as u32;
    filter.filterCondition = conditions.as_mut_ptr();
    filter
}

/// `bytes` as the engine takes them; the result points into them.
fn blob(bytes: &mut [u8]) -> FWP_BYTE_BLOB {
    FWP_BYTE_BLOB {
        size: bytes.len() as u32,
        data: bytes.as_mut_ptr(),
    }
}

/// What `filter`, as the engine returned it, says.
///
/// # Safety
/// `filter` must be a filter the engine returned and has not yet freed.
unsafe fn stored(filter: &FWPM_FILTER0) -> Stored {
    let data = filter.providerData;
    let mark = if data.data.is_null() {
        Vec::new()
    } else {
        // SAFETY: the engine says `data` holds `size` bytes.
        unsafe { std::slice::from_raw_parts(data.data, data.size as usize) }.to_vec()
    };
    let hard = FWPM_FILTER_FLAG_CLEAR_ACTION_RIGHT;
    Stored {
        layer: number(filter.layerKey),
        sublayer: number(filter.subLayerKey),
        blocks: filter.action.r#type == FWP_ACTION_BLOCK && filter.flags & hard != 0,
        persistent: filter.flags & FWPM_FILTER_FLAG_PERSISTENT != 0,
        conditions: filter.numFilterConditions,
        mark,
    }
}

/// `guid` as the number [`GUID::from_u128`] makes it from.
pub fn number(guid: GUID) -> u128 {
    let (high, low) = (
        u128::from(guid.data1) << 96,
        u128::from(u64::from_be_bytes(guid.data4)),
    );
    high | u128::from(guid.data2) << 80 | u128::from(guid.data3) << 64 | low
}

/// Frees what the engine allocated for a result.
fn free<T>(mut found: *mut T) {
    if !found.is_null() {
        // SAFETY: the engine allocated `found`, which is freed once.
        unsafe { FwpmFreeMemory0((&raw mut found).cast::<*mut c_void>()) };
    }
}

/// Fails unless the engine's `status` for `call` is success.
fn succeeded(status: u32, call: &str) -> Result<()> {
    ensure!(status == 0, "{call} failed with {status:#010x}");
    Ok(())
}

/// Whether `status` says the object is not there; any other failure of
/// `call` is an error.
fn missing(status: u32, not_found: i32, call: &str) -> Result<bool> {
    if status as i32 == not_found {
        return Ok(true);
    }
    if status != 0 {
        bail!("{call} failed with {status:#010x}");
    }
    Ok(false)
}
