//! macOS keychain without password popups (docs/ARCHITECTURE.md section 2).
//!
//! macOS ties a keychain entry to the exact build that saved it, unless the app is signed with an Apple certificate.
//! After an update the new build would ask for the Mac password on every read. Popups are switched off for this
//! process instead, and an entry that another build saved is removed: the employee signs in once after an update.

use std::ffi::{c_char, c_void};
use std::ptr::{null, null_mut};

const ERR_AUTH_FAILED: i32 = -25293;
const ERR_INTERACTION_NOT_ALLOWED: i32 = -25308;
const STATUS_UNLOCKED: u32 = 1;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecKeychainSetUserInteractionAllowed(state: u8) -> i32;
    fn SecKeychainFindGenericPassword(
        keychain_or_array: *const c_void,
        service_len: u32,
        service: *const c_char,
        account_len: u32,
        account: *const c_char,
        password_len: *mut u32,
        password: *mut *mut c_void,
        item: *mut *mut c_void,
    ) -> i32;
    fn SecKeychainItemFreeContent(attributes: *const c_void, data: *mut c_void) -> i32;
    fn SecKeychainItemCopyKeychain(item: *const c_void, keychain: *mut *mut c_void) -> i32;
    fn SecKeychainGetStatus(keychain: *const c_void, status: *mut u32) -> i32;
    fn SecKeychainItemDelete(item: *const c_void) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(cf: *const c_void);
}

/// From here on, a keychain call that would need a popup fails instead.
pub fn disable_popups() {
    // SAFETY: takes a plain Boolean and only sets a flag of this process.
    let status = unsafe { SecKeychainSetUserInteractionAllowed(0) };
    if status != 0 {
        log::warn!("keychain popups could not be switched off ({status})");
    }
}

/// Remove the entry if another build of the app saved it, so this build can save its own. An entry that is merely
/// unavailable (the keychain is locked) is left alone. Needs `disable_popups` first.
pub fn remove_if_from_another_build(service: &str, account: &str) {
    let status = read_status(service, account);
    if status != ERR_INTERACTION_NOT_ALLOWED && status != ERR_AUTH_FAILED {
        return;
    }
    match delete_if_unlocked(service, account) {
        Ok(true) => log::info!("removed the {account} entry that another build of the app saved"),
        Ok(false) => log::warn!("the keychain is locked; {account} is not available"),
        Err(e) => log::warn!("the {account} entry of another build could not be removed ({e})"),
    }
}

/// Result code of reading the value (the value itself is dropped).
fn read_status(service: &str, account: &str) -> i32 {
    let (mut len, mut data) = (0u32, null_mut());
    // SAFETY: the strings outlive the call and are passed with their lengths; `data` is freed below.
    unsafe {
        let status = SecKeychainFindGenericPassword(
            null(),
            service.len() as u32,
            service.as_ptr().cast(),
            account.len() as u32,
            account.as_ptr().cast(),
            &mut len,
            &mut data,
            null_mut(),
        );
        if !data.is_null() {
            SecKeychainItemFreeContent(null(), data);
        }
        status
    }
}

/// `Ok(false)` when the keychain is locked. Finding and deleting an entry without reading its value needs no access.
fn delete_if_unlocked(service: &str, account: &str) -> Result<bool, i32> {
    let check = |status: i32| if status == 0 { Ok(()) } else { Err(status) };
    let (mut item, mut keychain, mut state) = (null_mut(), null_mut(), 0u32);
    // SAFETY: as above; `item` and `keychain` are owned references, released once after their last use.
    unsafe {
        check(SecKeychainFindGenericPassword(
            null(),
            service.len() as u32,
            service.as_ptr().cast(),
            account.len() as u32,
            account.as_ptr().cast(),
            null_mut(),
            null_mut(),
            &mut item,
        ))?;
        let result = check(SecKeychainItemCopyKeychain(item, &mut keychain)).and_then(|()| {
            let status = check(SecKeychainGetStatus(keychain, &mut state));
            CFRelease(keychain);
            status?;
            if state & STATUS_UNLOCKED == 0 {
                return Ok(false);
            }
            check(SecKeychainItemDelete(item)).map(|()| true)
        });
        CFRelease(item);
        result
    }
}
