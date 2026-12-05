//! Security.framework identity-only proof for a Cut application bundle.

use super::{IdentityProvider, MAC_TEAM};
use core_foundation::{base::TCFType, string::CFString, url::CFURL};
use std::{ffi::c_void, io, path::Path, ptr::NonNull};

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecStaticCodeCreateWithPath(
        path: *const c_void,
        flags: u32,
        code: *mut *const c_void,
    ) -> i32;
    fn SecRequirementCreateWithString(
        text: *const c_void,
        flags: u32,
        requirement: *mut *const c_void,
    ) -> i32;
    fn SecStaticCodeCheckValidity(
        code: *const c_void,
        flags: u32,
        requirement: *const c_void,
    ) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: *const c_void);
}

// Security.framework SecCode.h and SecStaticCode.h validation flags.
const ALL_ARCHITECTURES: u32 = 1 << 0;
const NESTED_CODE: u32 = 1 << 3;
const STRICT: u32 = 1 << 4;

struct OwnedReference(NonNull<c_void>);

impl Drop for OwnedReference {
    fn drop(&mut self) {
        // SAFETY: this wrapper owns the create-rule reference returned by Security.framework.
        unsafe { CFRelease(self.0.as_ptr()) };
    }
}

fn created(status: i32, object: *const c_void) -> io::Result<OwnedReference> {
    let owned = NonNull::new(object.cast_mut()).map(OwnedReference);
    if status != 0 {
        return Err(io::Error::other(format!(
            "macOS code assessment failed ({status})"
        )));
    }
    owned.ok_or_else(|| io::Error::other("macOS returned no code assessment object"))
}

struct SecurityFramework;

impl IdentityProvider<Path> for SecurityFramework {
    fn verify(&self, bundle: &Path) -> io::Result<()> {
        let url = CFURL::from_path(bundle, true).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid ShellX Cut path")
        })?;
        let mut code = std::ptr::null();
        // SAFETY: the retained URL and the output pointer live through the synchronous call.
        let status = unsafe {
            SecStaticCodeCreateWithPath(url.as_concrete_TypeRef().cast(), 0, &raw mut code)
        };
        let code = created(status, code)?;
        let rule = CFString::new(&format!(
            "anchor apple generic and identifier \"lv.shellx.cut\" \
             and certificate 1[field.1.2.840.113635.100.6.2.6] exists \
             and certificate leaf[field.1.2.840.113635.100.6.1.13] exists \
             and certificate leaf[subject.OU] = \"{MAC_TEAM}\" and notarized"
        ));
        let mut requirement = std::ptr::null();
        // SAFETY: the retained rule and output pointer live through the synchronous call.
        let status = unsafe {
            SecRequirementCreateWithString(
                rule.as_concrete_TypeRef().cast(),
                0,
                &raw mut requirement,
            )
        };
        let requirement = created(status, requirement)?;
        // SAFETY: both owned references remain live throughout evaluation.
        let status = unsafe {
            SecStaticCodeCheckValidity(
                code.0.as_ptr(),
                ALL_ARCHITECTURES | NESTED_CODE | STRICT,
                requirement.0.as_ptr(),
            )
        };
        if status != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("macOS could not verify the ShellX Cut bundle ({status})"),
            ));
        }
        Ok(())
    }
}

/// Checks that Security.framework identifies this app as notarized Cut.
/// This is static assessment only. Callers must never use it to start a mutable pathname.
///
/// # Errors
/// Returns a refusal if the bundle or system signature and notarization checks fail.
pub fn verify_cut_bundle(bundle: &Path) -> io::Result<()> {
    SecurityFramework.verify(bundle)
}
