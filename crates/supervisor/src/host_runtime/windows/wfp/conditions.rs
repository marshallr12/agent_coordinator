//! What a filter applies to. A filter's conditions are all that decides
//! which connections it blocks, so each one is a [`Condition`] with its own
//! meaning and no caller builds a raw condition.
use super::super::sys::{Descriptor, Local, check};
use super::super::text::wide;
use anyhow::Result;
use std::net::Ipv4Addr;
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::{
    FWP_BYTE_BLOB, FWP_MATCH_EQUAL, FWP_MATCH_NOT_EQUAL, FWP_SECURITY_DESCRIPTOR_TYPE, FWP_SID,
    FWP_UINT32, FWPM_CONDITION_ALE_PACKAGE_ID, FWPM_CONDITION_ALE_USER_ID,
    FWPM_CONDITION_IP_REMOTE_ADDRESS, FWPM_FILTER_CONDITION0,
};
use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;
use windows_sys::Win32::Security::{GetSecurityDescriptorLength, PSID};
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
    /// security descriptor, given as SDDL. An AppContainer token passes
    /// only where the descriptor also grants its package or the groups of
    /// all packages.
    UserMatches(String),
    /// The remote address is this IPv4 address.
    RemoteV4(Ipv4Addr),
}

/// What the conditions of one filter point at. The engine copies a filter
/// when it is added, so this lives only for that call.
#[derive(Default)]
pub(super) struct Held {
    sids: Vec<Local>,
    descriptors: Vec<Descriptor>,
    /// Boxed because a condition points at its blob: the blob must stay
    /// where it is when the list grows.
    #[allow(clippy::vec_box)]
    blobs: Vec<Box<FWP_BYTE_BLOB>>,
}

impl Held {
    /// The engine's form of every one of `conditions`, pointing into `self`.
    pub(super) fn all(&mut self, conditions: &[Condition]) -> Result<Vec<FWPM_FILTER_CONDITION0>> {
        conditions.iter().map(|one| self.condition(one)).collect()
    }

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
    let field = FWPM_CONDITION_IP_REMOTE_ADDRESS;
    let mut condition = empty(field, FWP_MATCH_EQUAL, FWP_UINT32);
    condition.conditionValue.Anonymous.uint32 = u32::from(address);
    condition
}

/// The SID `text` names, in an allocation the result frees.
fn parse_sid(text: &str) -> Result<Local> {
    let wide_text = wide(text)?;
    let mut sid: PSID = std::ptr::null_mut();
    // SAFETY: the text is NUL-terminated and `sid` receives a LocalAlloc block.
    let converted = unsafe { ConvertStringSidToSidW(wide_text.as_ptr(), &mut sid) };
    check(converted, "reading a SID")?;
    Ok(Local::owned(sid))
}
