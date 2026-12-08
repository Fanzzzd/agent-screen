//! The seal key of a signed release (ADR 0036): a generic password in the
//! user's login keychain, service `<bundle id>.seal`, account the
//! instance's label, never synced. Its value is the key and the counters,
//! `{"k": "<base64>", "seq": {...}}` (`seal::KeyState`).
//!
//! The Keychain never shows a dialog for it: interaction is off for every
//! call, and a call that would need one fails, so the key is missing for
//! that launch (`Check::NoKey`). An item that exists but holds no key, or
//! that this app can't see, is deleted and made anew, which voids every
//! seal before it: the Autonomy Mode then reads as Ask.
//!
//! Only a build signed by a team uses it (`signed_by_a_team`): a debug or
//! unsigned build keeps its key in a file, and never calls Security.framework.
//! The key is never logged.

use agent_screen_store::seal::{KeyState, Sealer};
use agent_screen_store::{Check, seal};
use core_foundation::base::{CFType, CFTypeRef, OSStatus, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::data::{CFData, CFDataRef};
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::string::{CFString, CFStringRef};
use std::ffi::c_void;
use std::sync::Mutex;

#[cfg(debug_assertions)]
static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Security.framework calls this process made, for `debugAutonomy`: a
/// debug build must make none. Always 0 in a release build.
pub fn keychain_calls() -> u64 {
    #[cfg(debug_assertions)]
    {
        CALLS.load(std::sync::atomic::Ordering::Relaxed)
    }
    #[cfg(not(debug_assertions))]
    {
        0
    }
}

fn counted() {
    #[cfg(debug_assertions)]
    CALLS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

type SecCodeRef = *mut c_void;

const ERR_SEC_SUCCESS: OSStatus = 0;
const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
const K_SEC_CS_SIGNING_INFORMATION: u32 = 1 << 1;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecClass: CFStringRef;
    static kSecClassGenericPassword: CFStringRef;
    static kSecAttrService: CFStringRef;
    static kSecAttrAccount: CFStringRef;
    static kSecAttrSynchronizable: CFStringRef;
    static kSecReturnData: CFStringRef;
    static kSecMatchLimit: CFStringRef;
    static kSecMatchLimitOne: CFStringRef;
    static kSecValueData: CFStringRef;
    static kSecUseAuthenticationUI: CFStringRef;
    static kSecUseAuthenticationUIFail: CFStringRef;
    static kSecCodeInfoTeamIdentifier: CFStringRef;

    fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
    fn SecItemAdd(attributes: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
    fn SecItemUpdate(query: CFDictionaryRef, attributes: CFDictionaryRef) -> OSStatus;
    fn SecItemDelete(query: CFDictionaryRef) -> OSStatus;
    fn SecKeychainGetUserInteractionAllowed(state: *mut u8) -> OSStatus;
    fn SecKeychainSetUserInteractionAllowed(state: u8) -> OSStatus;
    fn SecCodeCopySelf(flags: u32, code: *mut SecCodeRef) -> OSStatus;
    fn SecCodeCopySigningInformation(
        code: SecCodeRef,
        flags: u32,
        information: *mut CFDictionaryRef,
    ) -> OSStatus;
}

fn key(name: CFStringRef) -> CFString {
    unsafe { CFString::wrap_under_get_rule(name) }
}

/// Whether this process's code signature names a team: a Developer ID
/// release. Ad-hoc and unsigned builds name none.
pub fn signed_by_a_team() -> bool {
    unsafe {
        let mut code: SecCodeRef = std::ptr::null_mut();
        counted();
        if SecCodeCopySelf(0, &mut code) != ERR_SEC_SUCCESS || code.is_null() {
            return false;
        }
        let code = CFType::wrap_under_create_rule(code as CFTypeRef);
        let mut info: CFDictionaryRef = std::ptr::null();
        counted();
        let status = SecCodeCopySigningInformation(
            code.as_CFTypeRef() as SecCodeRef,
            K_SEC_CS_SIGNING_INFORMATION,
            &mut info,
        );
        if status != ERR_SEC_SUCCESS || info.is_null() {
            return false;
        }
        let info: CFDictionary<CFString, CFType> = CFDictionary::wrap_under_create_rule(info);
        info.find(key(kSecCodeInfoTeamIdentifier))
            .and_then(|team| team.downcast::<CFString>())
            .is_some_and(|team| !team.to_string().is_empty())
    }
}

/// Keychain interaction off while it lives, as it was after.
struct NoInteraction(u8);

impl NoInteraction {
    fn new() -> NoInteraction {
        let mut was = 1u8;
        unsafe {
            counted();
            SecKeychainGetUserInteractionAllowed(&mut was);
            counted();
            SecKeychainSetUserInteractionAllowed(0);
        }
        NoInteraction(was)
    }
}

impl Drop for NoInteraction {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                counted();
                SecKeychainSetUserInteractionAllowed(self.0);
            }
        }
    }
}

/// What reading the item found.
enum Read {
    Found(KeyState),
    Missing,
    /// An item that holds no key: made anew.
    Garbled,
    /// The keychain wouldn't answer without a dialog, or is locked.
    NoAccess(OSStatus),
}

/// The seal key in the login keychain (alg 2).
pub struct KeychainSealer {
    service: String,
    account: String,
    /// One keychain change at a time in this process.
    turn: Mutex<()>,
}

impl KeychainSealer {
    pub const ALG: u8 = 2;

    pub fn new(bundle_id: &str, instance: Option<&str>) -> KeychainSealer {
        KeychainSealer {
            service: format!("{bundle_id}.seal"),
            account: seal::instance_label(instance),
            turn: Mutex::new(()),
        }
    }

    fn item(&self) -> Vec<(CFString, CFType)> {
        vec![
            (
                key(unsafe { kSecClass }),
                key(unsafe { kSecClassGenericPassword }).as_CFType(),
            ),
            (
                key(unsafe { kSecAttrService }),
                CFString::new(&self.service).as_CFType(),
            ),
            (
                key(unsafe { kSecAttrAccount }),
                CFString::new(&self.account).as_CFType(),
            ),
            (
                key(unsafe { kSecAttrSynchronizable }),
                CFBoolean::false_value().as_CFType(),
            ),
            (
                key(unsafe { kSecUseAuthenticationUI }),
                key(unsafe { kSecUseAuthenticationUIFail }).as_CFType(),
            ),
        ]
    }

    fn read(&self) -> Read {
        let mut query = self.item();
        query.push((
            key(unsafe { kSecReturnData }),
            CFBoolean::true_value().as_CFType(),
        ));
        query.push((
            key(unsafe { kSecMatchLimit }),
            key(unsafe { kSecMatchLimitOne }).as_CFType(),
        ));
        let query = CFDictionary::from_CFType_pairs(&query);
        let mut out: CFTypeRef = std::ptr::null();
        counted();
        let status = unsafe { SecItemCopyMatching(query.as_concrete_TypeRef(), &mut out) };
        match status {
            ERR_SEC_SUCCESS if !out.is_null() => {
                let data = unsafe { CFData::wrap_under_create_rule(out as CFDataRef) };
                match KeyState::from_json(data.bytes()) {
                    Some(state) => Read::Found(state),
                    None => Read::Garbled,
                }
            }
            ERR_SEC_SUCCESS => Read::Garbled,
            ERR_SEC_ITEM_NOT_FOUND => Read::Missing,
            status => Read::NoAccess(status),
        }
    }

    fn delete(&self) -> OSStatus {
        let query = CFDictionary::from_CFType_pairs(&self.item());
        counted();
        unsafe { SecItemDelete(query.as_concrete_TypeRef()) }
    }

    /// Add the item; one that exists but couldn't be read is deleted and
    /// added again.
    fn add(&self, state: &KeyState) -> bool {
        let mut attributes = self.item();
        attributes.push((
            key(unsafe { kSecValueData }),
            CFData::from_buffer(state.to_json().as_bytes()).as_CFType(),
        ));
        let attributes = CFDictionary::from_CFType_pairs(&attributes);
        for _ in 0..2 {
            counted();
            let status =
                unsafe { SecItemAdd(attributes.as_concrete_TypeRef(), std::ptr::null_mut()) };
            match status {
                ERR_SEC_SUCCESS => return true,
                ERR_SEC_DUPLICATE_ITEM => {
                    log::warn!(
                        "seal: a keychain item this app can't read is in the way; making it anew"
                    );
                    let deleted = self.delete();
                    if deleted != ERR_SEC_SUCCESS && deleted != ERR_SEC_ITEM_NOT_FOUND {
                        log::warn!("seal: couldn't delete it ({deleted})");
                        return false;
                    }
                }
                status => {
                    log::warn!("seal: couldn't add the keychain item ({status})");
                    return false;
                }
            }
        }
        false
    }

    fn update(&self, state: &KeyState) -> bool {
        let query = CFDictionary::from_CFType_pairs(&self.item());
        let attributes = CFDictionary::from_CFType_pairs(&[(
            key(unsafe { kSecValueData }),
            CFData::from_buffer(state.to_json().as_bytes()).as_CFType(),
        )]);
        counted();
        let status = unsafe {
            SecItemUpdate(
                query.as_concrete_TypeRef(),
                attributes.as_concrete_TypeRef(),
            )
        };
        if status != ERR_SEC_SUCCESS {
            log::warn!("seal: couldn't update the keychain item ({status})");
        }
        status == ERR_SEC_SUCCESS
    }

    /// Run `job` on the key state, making a key when there is none, and
    /// write it back when `job` says so. None when the keychain can't be
    /// used without a dialog.
    fn with<T>(&self, job: impl FnOnce(&mut KeyState) -> (T, bool)) -> Option<T> {
        let _turn = self.turn.lock().unwrap_or_else(|e| e.into_inner());
        let _quiet = NoInteraction::new();
        match self.read() {
            Read::Found(mut state) => {
                let (out, changed) = job(&mut state);
                (!changed || self.update(&state)).then_some(out)
            }
            Read::Missing => {
                let mut state = KeyState::fresh()?;
                let (out, _) = job(&mut state);
                self.add(&state).then_some(out)
            }
            Read::Garbled => {
                log::warn!("seal: the keychain item holds no key; a new key voids every seal");
                let deleted = self.delete();
                if deleted != ERR_SEC_SUCCESS && deleted != ERR_SEC_ITEM_NOT_FOUND {
                    log::warn!("seal: couldn't delete it ({deleted})");
                    return None;
                }
                let mut state = KeyState::fresh()?;
                let (out, _) = job(&mut state);
                self.add(&state).then_some(out)
            }
            Read::NoAccess(status) => {
                log::warn!("seal: the keychain didn't answer without a dialog ({status})");
                None
            }
        }
    }
}

impl Sealer for KeychainSealer {
    fn seal(&self, domain: &str, payload: &[u8]) -> Option<Vec<u8>> {
        self.with(|state| (state.seal(Self::ALG, domain, payload), true))
    }

    fn check(&self, domain: &str, payload: &[u8], seal: &[u8]) -> Check {
        self.with(|state| (state.check(Self::ALG, domain, payload, seal), false))
            .unwrap_or(Check::NoKey)
    }

    fn retire(&self, domain: &str) -> bool {
        self.with(|state| {
            state.advance(domain);
            ((), true)
        })
        .is_some()
    }
}
