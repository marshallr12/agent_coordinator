//! The Windows Filtering Platform: a session with the filter engine and
//! block filters that name who they apply to.
//!
//! A filter's conditions are all that decides which connections it blocks,
//! so each one is a [`Condition`] with its own meaning and no caller builds
//! a raw condition. The engine copies a filter when it is added; everything
//! a condition points at lives only for that call ([`Held`]).
use super::sys::{Descriptor, Local};
use super::text::wide;
use anyhow::{Result, ensure};
use std::net::Ipv4Addr;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::{
    FWP_ACTION_BLOCK, FWP_BYTE_BLOB, FWP_EMPTY, FWP_MATCH_EQUAL, FWP_MATCH_NOT_EQUAL,
    FWP_SECURITY_DESCRIPTOR_TYPE, FWP_SID, FWP_UINT32, FWPM_CONDITION_ALE_PACKAGE_ID,
    FWPM_CONDITION_ALE_USER_ID, FWPM_CONDITION_IP_REMOTE_ADDRESS, FWPM_FILTER_CONDITION0,
    FWPM_FILTER0, FWPM_SESSION_FLAG_DYNAMIC, FWPM_SESSION0, FwpmEngineClose0, FwpmEngineOpen0,
    FwpmFilterAdd0,
};
use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows_sys::Win32::Security::{GetSecurityDescriptorLength, PSID};
use windows_sys::Win32::System::Rpc::RPC_C_AUTHN_WINNT;
use windows_sys::core::GUID;

/// The SID a token that is not an AppContainer has as its package.
pub const NO_PACKAGE: &str = "S-1-0-0";

/// One thing a connection must be for a filter to apply to it. A filter
/// applies only where every one of its conditions holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Condition {
    /// The process's AppContainer package is this SID.
    PackageIs(String),
    /// The process's AppContainer package is any SID but this one.
    PackageIsNot(String),
    /// The process's token passes an access check for "match" against this
    /// security descriptor, given as SDDL.
    UserMatches(String),
    /// The remote address is this IPv4 address.
    RemoteV4(Ipv4Addr),
}

/// A session with the filter engine.
#[derive(Debug)]
pub struct Engine(HANDLE);

impl Engine {
    /// Opens a session. In a `dynamic` one Windows removes everything the
    /// session added as soon as the session ends, however it ends.
    pub fn open(dynamic: bool) -> Result<Self> {
        // SAFETY: an all-zero session is the documented default.
        let mut session: FWPM_SESSION0 = unsafe { std::mem::zeroed() };
        session.flags = if dynamic {
            FWPM_SESSION_FLAG_DYNAMIC
        } else {
            0
        };
        let mut engine: HANDLE = std::ptr::null_mut();
        // SAFETY: the session outlives the call and `engine` receives a
        // handle that [`Drop`] closes once.
        let status = unsafe {
            let (local, own) = (std::ptr::null(), std::ptr::null());
            FwpmEngineOpen0(local, RPC_C_AUTHN_WINNT, own, &session, &mut engine)
        };
        ensure!(status == 0, "FwpmEngineOpen0 failed with {status:#010x}");
        Ok(Self(engine))
    }

    /// Adds a filter named `name` that blocks at `layer` wherever every one
    /// of `conditions` holds, in the default sublayer with a weight Windows
    /// chooses. Returns the filter's id.
    pub fn block(&self, name: &str, layer: GUID, conditions: &[Condition]) -> Result<u64> {
        let mut held = Held::default();
        let mut list = Vec::new();
        for condition in conditions {
            list.push(held.condition(condition)?);
        }
        let mut name = wide(name)?;
        let filter = block_filter(&mut name, layer, &mut list);
        let mut id = 0_u64;
        // SAFETY: the filter and all it points at (`name`, `list`, `held`)
        // outlive the call; the engine copies them.
        let status = unsafe { FwpmFilterAdd0(self.0, &filter, std::ptr::null_mut(), &mut id) };
        ensure!(status == 0, "FwpmFilterAdd0 failed with {status:#010x}");
        Ok(id)
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        // SAFETY: the handle came from FwpmEngineOpen0 and is closed once.
        unsafe { FwpmEngineClose0(self.0) };
    }
}

/// A block filter over `conditions`; the result points into both arguments.
fn block_filter(
    name: &mut [u16],
    layer: GUID,
    conditions: &mut [FWPM_FILTER_CONDITION0],
) -> FWPM_FILTER0 {
    // SAFETY: an all-zero filter is valid: no key (Windows assigns one), the
    // default sublayer and no provider.
    let mut filter: FWPM_FILTER0 = unsafe { std::mem::zeroed() };
    filter.displayData.name = name.as_mut_ptr();
    filter.layerKey = layer;
    filter.action.r#type = FWP_ACTION_BLOCK;
    filter.weight.r#type = FWP_EMPTY;
    filter.numFilterConditions = conditions.len() as u32;
    filter.filterCondition = conditions.as_mut_ptr();
    filter
}

/// What the conditions of one filter point at, kept until it is added.
#[derive(Default)]
struct Held {
    sids: Vec<Local>,
    descriptors: Vec<Descriptor>,
    blobs: Vec<Box<FWP_BYTE_BLOB>>,
}

impl Held {
    /// The engine's form of `condition`, pointing into `self`.
    fn condition(&mut self, condition: &Condition) -> Result<FWPM_FILTER_CONDITION0> {
        match condition {
            Condition::PackageIs(sid) => self.package(sid, FWP_MATCH_EQUAL),
            Condition::PackageIsNot(sid) => self.package(sid, FWP_MATCH_NOT_EQUAL),
            Condition::UserMatches(sddl) => self.user(sddl),
            Condition::RemoteV4(address) => Ok(remote_v4(*address)),
        }
    }

    /// A condition on the package SID `text`.
    fn package(&mut self, text: &str, matching: i32) -> Result<FWPM_FILTER_CONDITION0> {
        let sid = parse_sid(text)?;
        let mut condition = empty(FWPM_CONDITION_ALE_PACKAGE_ID, matching, FWP_SID);
        condition.conditionValue.Anonymous.sid = sid.pointer().cast();
        self.sids.push(sid);
        Ok(condition)
    }

    /// A condition that the token matches the descriptor `sddl`.
    fn user(&mut self, sddl: &str) -> Result<FWPM_FILTER_CONDITION0> {
        let descriptor = Descriptor::parse(sddl)?;
        // SAFETY: the descriptor is valid and self-relative, as parsed.
        let size = unsafe { GetSecurityDescriptorLength(descriptor.pointer()) };
        let data = descriptor.pointer().cast();
        self.blobs.push(Box::new(FWP_BYTE_BLOB { size, data }));
        self.descriptors.push(descriptor);
        let kind = FWP_SECURITY_DESCRIPTOR_TYPE;
        let mut condition = empty(FWPM_CONDITION_ALE_USER_ID, FWP_MATCH_EQUAL, kind);
        let blob: &mut FWP_BYTE_BLOB = self.blobs.last_mut().expect("just pushed");
        condition.conditionValue.Anonymous.sd = blob;
        Ok(condition)
    }
}

/// A condition on `field` of the given match and value type, its value unset.
fn empty(field: GUID, matching: i32, kind: i32) -> FWPM_FILTER_CONDITION0 {
    // SAFETY: an all-zero condition is valid; the caller sets its value.
    let mut condition: FWPM_FILTER_CONDITION0 = unsafe { std::mem::zeroed() };
    condition.fieldKey = field;
    condition.matchType = matching;
    condition.conditionValue.r#type = kind;
    condition
}

/// A condition that the remote address is `address`.
fn remote_v4(address: Ipv4Addr) -> FWPM_FILTER_CONDITION0 {
    let mut condition = empty(
        FWPM_CONDITION_IP_REMOTE_ADDRESS,
        FWP_MATCH_EQUAL,
        FWP_UINT32,
    );
    condition.conditionValue.Anonymous.uint32 = u32::from(address);
    condition
}

/// The SID `text` names, in an allocation the result frees.
fn parse_sid(text: &str) -> Result<Local> {
    let wide_text = wide(text)?;
    let mut sid: PSID = std::ptr::null_mut();
    // SAFETY: the text is NUL-terminated and `sid` receives a LocalAlloc block.
    let converted = unsafe { ConvertStringSidToSidW(wide_text.as_ptr(), &mut sid) };
    super::sys::check(converted, "reading a SID")?;
    Ok(Local::owned(sid))
}
