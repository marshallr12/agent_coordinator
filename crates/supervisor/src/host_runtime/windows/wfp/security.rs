//! Who may read the engine's objects. Windows lets every account open the
//! engine, but only administrators and its own firewall services read a
//! filter, a sublayer or a provider. A runner is neither, so each object of
//! the launch policy gets an access list of its own that also lets the
//! runner accounts read it.
use super::super::sys::{Descriptor, check, descriptor_text};
use super::{Engine, free, succeeded};
use anyhow::Result;
use windows_sys::Win32::NetworkManagement::WindowsFilteringPlatform::{
    FwpmFilterGetSecurityInfoByKey0, FwpmFilterSetSecurityInfoByKey0,
    FwpmProviderGetSecurityInfoByKey0, FwpmProviderSetSecurityInfoByKey0,
    FwpmSubLayerGetSecurityInfoByKey0, FwpmSubLayerSetSecurityInfoByKey0,
};
use windows_sys::Win32::Security::{
    ACL, DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, PSECURITY_DESCRIPTOR,
};
use windows_sys::core::GUID;

/// A kind of object the engine keeps an access list for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Object {
    Provider,
    Sublayer,
    Filter,
}

impl Engine {
    /// Replaces the access list of the `object` with `key` by the one the
    /// descriptor `sddl` holds.
    pub fn set_access(&self, object: Object, key: u128, sddl: &str) -> Result<()> {
        let descriptor = Descriptor::parse(sddl)?;
        let (key, list) = (GUID::from_u128(key), access_list(&descriptor)?);
        let (info, none, no_list) = (
            DACL_SECURITY_INFORMATION,
            std::ptr::null(),
            std::ptr::null(),
        );
        let engine = self.handle;
        // SAFETY: the key and the list, which points into `descriptor`,
        // outlive the call; the engine copies the list.
        #[rustfmt::skip]
        let status = unsafe {
            match object {
                Object::Provider => FwpmProviderSetSecurityInfoByKey0(engine, &key, info, none, none, list, no_list),
                Object::Sublayer => FwpmSubLayerSetSecurityInfoByKey0(engine, &key, info, none, none, list, no_list),
                Object::Filter => FwpmFilterSetSecurityInfoByKey0(engine, &key, info, none, none, list, no_list),
            }
        };
        succeeded(status, "setting an object's access list")
    }

    /// The access list of the `object` with `key`, as SDDL text.
    pub fn access(&self, object: Object, key: u128) -> Result<String> {
        let (key, info) = (GUID::from_u128(key), DACL_SECURITY_INFORMATION);
        let mut found: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let (engine, none, no_list) = (self.handle, std::ptr::null_mut(), std::ptr::null_mut());
        // SAFETY: the key outlives the call and `found` receives an
        // allocation freed below; the other outputs are not asked for.
        #[rustfmt::skip]
        let status = unsafe {
            match object {
                Object::Provider => FwpmProviderGetSecurityInfoByKey0(engine, &key, info, none, none, no_list, no_list, &mut found),
                Object::Sublayer => FwpmSubLayerGetSecurityInfoByKey0(engine, &key, info, none, none, no_list, no_list, &mut found),
                Object::Filter => FwpmFilterGetSecurityInfoByKey0(engine, &key, info, none, none, no_list, no_list, &mut found),
            }
        };
        succeeded(status, "reading an object's access list")?;
        let text = descriptor_text(found, info);
        free(found);
        text
    }
}

/// The access list inside `descriptor`; the result points into it.
fn access_list(descriptor: &Descriptor) -> Result<*const ACL> {
    let (mut present, mut defaulted) = (0, 0);
    let mut list: *mut ACL = std::ptr::null_mut();
    // SAFETY: the descriptor is valid and the three outputs are live.
    let read = unsafe {
        GetSecurityDescriptorDacl(
            descriptor.pointer(),
            &mut present,
            &mut list,
            &mut defaulted,
        )
    };
    check(read, "GetSecurityDescriptorDacl")?;
    anyhow::ensure!(
        present != 0 && !list.is_null(),
        "the descriptor has no access list"
    );
    Ok(list.cast_const())
}
