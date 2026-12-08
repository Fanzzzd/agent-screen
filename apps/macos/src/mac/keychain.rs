//! The seal key of a signed release (ADR 0036): a generic password in the
//! user's login keychain, service `<bundle id>.seal`, account the
//! instance's label, never synced. Its value is the key and the counters,
//! `{"k": "<base64>", "seq": {...}}` (`seal::KeyState`).
//!
//! Every call goes to `~/Library/Keychains/login.keychain-db`, opened by
//! path: never the user's search list or default keychain, which any
//! process of the user's can change. An item there counts only when this
//! build's team made it and this app alone may read it: its partition list
//! is exactly `teamid:<our team>`, and every ACL that decrypts it trusts
//! this app alone. Anything else is deleted and made anew.
//!
//! The Keychain never shows a dialog for it: interaction is off for every
//! call, and a call that would need one fails. A locked keychain is a key
//! missing for that launch (`Check::NoKey`), and its item is left alone.
//! In an unlocked keychain, an item that holds no key, fails those checks
//! or that this build can't read is deleted and made anew, which voids
//! every seal before it: the Autonomy Mode then reads as Ask.
//!
//! Only a build signed by a team uses it (`team_id`): a debug or unsigned
//! build keeps its key in a file, and never calls Security.framework.
//! The key is never logged.

use agent_screen_store::seal::{KeyState, Sealer};
use agent_screen_store::{Check, seal};
use core_foundation::array::{CFArray, CFArrayRef};
use core_foundation::base::{CFType, CFTypeRef, OSStatus, TCFType};
use core_foundation::boolean::CFBoolean;
use core_foundation::data::{CFData, CFDataRef};
use core_foundation::dictionary::{CFDictionary, CFDictionaryRef};
use core_foundation::string::{CFString, CFStringRef};
use std::ffi::{CString, c_void};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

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
type SecKeychainRef = *mut c_void;
type SecKeychainItemRef = *mut c_void;
type SecAccessRef = *mut c_void;
type SecACLRef = *mut c_void;
type SecTrustedApplicationRef = *mut c_void;

const ERR_SEC_SUCCESS: OSStatus = 0;
const ERR_SEC_ITEM_NOT_FOUND: OSStatus = -25300;
const ERR_SEC_DUPLICATE_ITEM: OSStatus = -25299;
const ERR_SEC_AUTH_FAILED: OSStatus = -25293;
const ERR_SEC_INTERACTION_NOT_ALLOWED: OSStatus = -25308;
const K_SEC_CS_SIGNING_INFORMATION: u32 = 1 << 1;
/// `kSecUnlockStateStatus` of `SecKeychainStatus`.
const K_SEC_UNLOCK_STATE_STATUS: u32 = 1 << 0;

#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    static kSecClass: CFStringRef;
    static kSecClassGenericPassword: CFStringRef;
    static kSecAttrService: CFStringRef;
    static kSecAttrAccount: CFStringRef;
    static kSecAttrSynchronizable: CFStringRef;
    static kSecAttrAccess: CFStringRef;
    static kSecReturnRef: CFStringRef;
    static kSecMatchLimit: CFStringRef;
    static kSecMatchLimitOne: CFStringRef;
    static kSecMatchSearchList: CFStringRef;
    static kSecUseKeychain: CFStringRef;
    static kSecValueData: CFStringRef;
    static kSecUseAuthenticationUI: CFStringRef;
    static kSecUseAuthenticationUIFail: CFStringRef;
    static kSecCodeInfoTeamIdentifier: CFStringRef;
    static kSecACLAuthorizationPartitionID: CFStringRef;
    static kSecACLAuthorizationDecrypt: CFStringRef;
    static kSecACLAuthorizationExportClear: CFStringRef;

    fn SecItemCopyMatching(query: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
    fn SecItemAdd(attributes: CFDictionaryRef, result: *mut CFTypeRef) -> OSStatus;
    fn SecKeychainGetUserInteractionAllowed(state: *mut u8) -> OSStatus;
    fn SecKeychainSetUserInteractionAllowed(state: u8) -> OSStatus;
    fn SecKeychainOpen(path: *const std::ffi::c_char, keychain: *mut SecKeychainRef) -> OSStatus;
    fn SecKeychainGetStatus(keychain: SecKeychainRef, status: *mut u32) -> OSStatus;
    fn SecKeychainItemCopyAccess(item: SecKeychainItemRef, access: *mut SecAccessRef) -> OSStatus;
    fn SecKeychainItemCopyContent(
        item: SecKeychainItemRef,
        item_class: *mut u32,
        attributes: *mut c_void,
        length: *mut u32,
        data: *mut *mut c_void,
    ) -> OSStatus;
    fn SecKeychainItemFreeContent(attributes: *mut c_void, data: *mut c_void) -> OSStatus;
    fn SecKeychainItemModifyAttributesAndData(
        item: SecKeychainItemRef,
        attributes: *const c_void,
        length: u32,
        data: *const c_void,
    ) -> OSStatus;
    fn SecKeychainItemDelete(item: SecKeychainItemRef) -> OSStatus;
    fn SecAccessCreate(
        descriptor: CFStringRef,
        trusted: CFArrayRef,
        access: *mut SecAccessRef,
    ) -> OSStatus;
    fn SecAccessCopyMatchingACLList(access: SecAccessRef, tag: CFTypeRef) -> CFArrayRef;
    fn SecACLCopyContents(
        acl: SecACLRef,
        applications: *mut CFArrayRef,
        description: *mut CFStringRef,
        prompt: *mut u16,
    ) -> OSStatus;
    fn SecTrustedApplicationCreateFromPath(
        path: *const std::ffi::c_char,
        app: *mut SecTrustedApplicationRef,
    ) -> OSStatus;
    fn SecTrustedApplicationCopyData(
        app: SecTrustedApplicationRef,
        data: *mut CFDataRef,
    ) -> OSStatus;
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

/// A Security object returned under the Create rule; None for null.
fn owned(ptr: *const c_void) -> Option<CFType> {
    (!ptr.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(ptr as CFTypeRef) })
}

/// The team identifier this process's code signature names: a Developer
/// ID release's. Ad-hoc and unsigned builds name none.
pub fn team_id() -> Option<String> {
    unsafe {
        let mut code: SecCodeRef = std::ptr::null_mut();
        counted();
        if SecCodeCopySelf(0, &mut code) != ERR_SEC_SUCCESS {
            return None;
        }
        let code = owned(code)?;
        let mut info: CFDictionaryRef = std::ptr::null();
        counted();
        let status = SecCodeCopySigningInformation(
            code.as_CFTypeRef() as SecCodeRef,
            K_SEC_CS_SIGNING_INFORMATION,
            &mut info,
        );
        if status != ERR_SEC_SUCCESS || info.is_null() {
            return None;
        }
        let info: CFDictionary<CFString, CFType> = CFDictionary::wrap_under_create_rule(info);
        info.find(key(kSecCodeInfoTeamIdentifier))
            .and_then(|team| team.downcast::<CFString>())
            .map(|team| team.to_string())
            .filter(|team| !team.is_empty())
    }
}

/// One keychain session at a time in the whole process: interaction is
/// a process-wide switch.
static KEYCHAIN: Mutex<()> = Mutex::new(());

/// Keychain interaction off while it lives, as it was after, holding
/// `KEYCHAIN` throughout.
struct NoInteraction {
    was: Option<u8>,
    _turn: MutexGuard<'static, ()>,
}

impl NoInteraction {
    fn new() -> NoInteraction {
        let turn = KEYCHAIN.lock().unwrap_or_else(|e| e.into_inner());
        let mut was = 1u8;
        unsafe {
            counted();
            let got = SecKeychainGetUserInteractionAllowed(&mut was);
            if got != ERR_SEC_SUCCESS {
                log::warn!("seal: couldn't read keychain interaction ({got})");
            }
            counted();
            let set = SecKeychainSetUserInteractionAllowed(0);
            if set != ERR_SEC_SUCCESS {
                log::warn!("seal: couldn't turn keychain interaction off ({set})");
            }
            NoInteraction {
                was: (got == ERR_SEC_SUCCESS).then_some(was),
                _turn: turn,
            }
        }
    }
}

impl Drop for NoInteraction {
    fn drop(&mut self) {
        if let Some(was) = self.was.filter(|&was| was != 0) {
            counted();
            let set = unsafe { SecKeychainSetUserInteractionAllowed(was) };
            if set != ERR_SEC_SUCCESS {
                log::warn!("seal: couldn't restore keychain interaction ({set})");
            }
        }
    }
}

/// The user's home folder, from the user database: never `HOME`.
fn home() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0 as libc::c_char; 4096];
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &mut out,
        )
    };
    if rc != 0 || out.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    let dir = unsafe { std::ffi::CStr::from_ptr(pwd.pw_dir) };
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())))
}

/// The user's login keychain, opened by path: `login.keychain-db`, or
/// `login.keychain` only when there is no `-db`. A regular file the user
/// owns, never a symlink.
fn login_keychain() -> Result<CFType, String> {
    use std::os::unix::fs::MetadataExt;
    let dir = home().ok_or("no home folder")?.join("Library/Keychains");
    let db = dir.join("login.keychain-db");
    let path = if db.symlink_metadata().is_ok() {
        db
    } else {
        dir.join("login.keychain")
    };
    let meta = path
        .symlink_metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.uid() != unsafe { libc::getuid() } {
        return Err(format!("{} belongs to another user", path.display()));
    }
    let c_path = CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| "a keychain path with a NUL".to_string())?;
    let mut kc: SecKeychainRef = std::ptr::null_mut();
    counted();
    let status = unsafe { SecKeychainOpen(c_path.as_ptr(), &mut kc) };
    if status != ERR_SEC_SUCCESS {
        return Err(format!("couldn't open the login keychain ({status})"));
    }
    owned(kc).ok_or_else(|| "the login keychain opened as nothing".into())
}

/// Whether `kc` is unlocked now. A keychain whose status can't be read
/// counts as locked.
fn unlocked(kc: &CFType) -> bool {
    let mut status = 0u32;
    counted();
    let got = unsafe { SecKeychainGetStatus(kc.as_CFTypeRef() as SecKeychainRef, &mut status) };
    got == ERR_SEC_SUCCESS && status & K_SEC_UNLOCK_STATE_STATUS != 0
}

/// This app as a keychain trusted application, and the data that names it
/// in an ACL.
fn this_app() -> Option<(CFType, Vec<u8>)> {
    let mut app: SecTrustedApplicationRef = std::ptr::null_mut();
    counted();
    if unsafe { SecTrustedApplicationCreateFromPath(std::ptr::null(), &mut app) } != ERR_SEC_SUCCESS
    {
        return None;
    }
    let app = owned(app)?;
    let data = app_data(&app)?;
    Some((app, data))
}

/// The data of a trusted application, without trailing NULs.
fn app_data(app: &CFType) -> Option<Vec<u8>> {
    let mut data: CFDataRef = std::ptr::null();
    counted();
    let status = unsafe {
        SecTrustedApplicationCopyData(app.as_CFTypeRef() as SecTrustedApplicationRef, &mut data)
    };
    if status != ERR_SEC_SUCCESS || data.is_null() {
        return None;
    }
    let data = unsafe { CFData::wrap_under_create_rule(data) };
    let mut bytes = data.bytes().to_vec();
    while bytes.last() == Some(&0) {
        bytes.pop();
    }
    Some(bytes)
}

/// An ACL's trusted applications and description. The list is None when
/// the ACL trusts every application.
fn acl_contents(acl: *const c_void) -> Option<(Option<CFArray<CFType>>, Option<String>)> {
    let mut apps: CFArrayRef = std::ptr::null();
    let mut description: CFStringRef = std::ptr::null();
    let mut prompt = 0u16;
    counted();
    let status =
        unsafe { SecACLCopyContents(acl as SecACLRef, &mut apps, &mut description, &mut prompt) };
    let apps = (!apps.is_null()).then(|| unsafe { CFArray::wrap_under_create_rule(apps) });
    let description = (!description.is_null())
        .then(|| unsafe { CFString::wrap_under_create_rule(description) }.to_string());
    (status == ERR_SEC_SUCCESS).then_some((apps, description))
}

/// The ACLs of `access` that grant `tag`.
fn acls(access: &CFType, tag: CFStringRef) -> Vec<CFType> {
    counted();
    let list = unsafe {
        SecAccessCopyMatchingACLList(access.as_CFTypeRef() as SecAccessRef, tag as CFTypeRef)
    };
    if list.is_null() {
        return Vec::new();
    }
    let list: CFArray<CFType> = unsafe { CFArray::wrap_under_create_rule(list) };
    list.iter().map(|acl| (*acl).clone()).collect()
}

/// Why `item` can't be trusted as the one this team's build made for
/// this app alone, or None when it can. Reads its access list only: never
/// its data, never a dialog.
fn untrusted(item: &CFType, team: &str, me: &[u8]) -> Option<&'static str> {
    let mut access: SecAccessRef = std::ptr::null_mut();
    counted();
    let status = unsafe {
        SecKeychainItemCopyAccess(item.as_CFTypeRef() as SecKeychainItemRef, &mut access)
    };
    if status != ERR_SEC_SUCCESS {
        return Some("unreadable access list");
    }
    let Some(access) = owned(access) else {
        return Some("unreadable access list");
    };
    // Made by this team's build alone: the partition list names our team
    // and nothing else.
    let partitions = acls(&access, unsafe { kSecACLAuthorizationPartitionID });
    let [partition] = partitions.as_slice() else {
        return Some("untrusted partition");
    };
    let team_only = acl_contents(partition.as_CFTypeRef())
        .and_then(|(_, description)| description)
        .and_then(|description| seal::acl_partitions(&description))
        .is_some_and(|list| seal::partitions_are_team(&list, team));
    if !team_only {
        return Some("untrusted partition");
    }
    // Readable by this app alone: every ACL that decrypts or exports the
    // data trusts exactly this app, never every app (`-A`) or another.
    let decrypt = acls(&access, unsafe { kSecACLAuthorizationDecrypt });
    if decrypt.is_empty() {
        return Some("untrusted acl");
    }
    let export = acls(&access, unsafe { kSecACLAuthorizationExportClear });
    let only_me = |acl: &CFType| {
        acl_contents(acl.as_CFTypeRef())
            .and_then(|(apps, _)| apps)
            .filter(|apps| apps.len() == 1)
            .and_then(|apps| apps.get(0).and_then(|app| app_data(&app)))
            .is_some_and(|data| data == me)
    };
    if !decrypt.iter().chain(export.iter()).all(only_me) {
        return Some("untrusted acl");
    }
    None
}

/// What reading the item found.
enum Read {
    /// This app's item, and its key.
    Found(CFType, KeyState),
    Missing,
    /// An item in an unlocked keychain that holds no key, that this build
    /// can't read, or that another process made: this exact item is
    /// deleted and made anew.
    Replace(CFType, &'static str),
    /// The keychain is locked or wouldn't answer without a dialog.
    NoAccess(OSStatus),
}

enum Added {
    Yes,
    /// Another writer's item got there first: read it again.
    Duplicate,
    No,
}

/// The seal key in the login keychain (alg 2).
pub struct KeychainSealer {
    service: String,
    account: String,
    team: String,
}

impl KeychainSealer {
    pub const ALG: u8 = 2;

    pub fn new(bundle_id: &str, team: &str, instance: Option<&str>) -> KeychainSealer {
        KeychainSealer {
            service: format!("{bundle_id}.seal"),
            account: seal::instance_label(instance),
            team: team.to_string(),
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

    /// Find the item in `kc` alone, check where it came from, then read
    /// that exact item.
    fn read(&self, kc: &CFType, me: &[u8]) -> Read {
        if !unlocked(kc) {
            return Read::NoAccess(ERR_SEC_INTERACTION_NOT_ALLOWED);
        }
        let mut query = self.item();
        query.push((
            key(unsafe { kSecMatchSearchList }),
            CFArray::from_CFTypes(std::slice::from_ref(kc)).as_CFType(),
        ));
        query.push((
            key(unsafe { kSecReturnRef }),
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
        let item = match status {
            ERR_SEC_SUCCESS => match owned(out) {
                Some(item) => item,
                None => return Read::NoAccess(status),
            },
            ERR_SEC_ITEM_NOT_FOUND => return Read::Missing,
            status => return Read::NoAccess(status),
        };
        if let Some(why) = untrusted(&item, &self.team, me) {
            return Read::Replace(item, why);
        }
        let mut length = 0u32;
        let mut data: *mut c_void = std::ptr::null_mut();
        counted();
        let status = unsafe {
            SecKeychainItemCopyContent(
                item.as_CFTypeRef() as SecKeychainItemRef,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut length,
                &mut data,
            )
        };
        match status {
            ERR_SEC_SUCCESS => {
                let state = if data.is_null() {
                    None
                } else {
                    let bytes =
                        unsafe { std::slice::from_raw_parts(data as *const u8, length as usize) };
                    let state = KeyState::from_json(bytes);
                    counted();
                    unsafe { SecKeychainItemFreeContent(std::ptr::null_mut(), data) };
                    state
                };
                match state {
                    Some(state) => Read::Found(item, state),
                    None => Read::Replace(item, "garbled"),
                }
            }
            ERR_SEC_AUTH_FAILED | ERR_SEC_INTERACTION_NOT_ALLOWED if unlocked(kc) => {
                Read::Replace(item, "unreadable acl")
            }
            status => Read::NoAccess(status),
        }
    }

    /// Add a new item to `kc` that this app alone may read.
    fn add(&self, kc: &CFType, app: &CFType, state: &KeyState) -> Added {
        let mut access: SecAccessRef = std::ptr::null_mut();
        counted();
        let status = unsafe {
            SecAccessCreate(
                CFString::new("Agent Screen seal key").as_concrete_TypeRef(),
                CFArray::from_CFTypes(std::slice::from_ref(app)).as_concrete_TypeRef(),
                &mut access,
            )
        };
        let Some(access) = owned(access).filter(|_| status == ERR_SEC_SUCCESS) else {
            log::warn!("seal: couldn't make the keychain item's access list ({status})");
            return Added::No;
        };
        let mut attributes = self.item();
        attributes.push((key(unsafe { kSecUseKeychain }), kc.clone()));
        attributes.push((key(unsafe { kSecAttrAccess }), access));
        attributes.push((
            key(unsafe { kSecValueData }),
            CFData::from_buffer(state.to_json().as_bytes()).as_CFType(),
        ));
        let attributes = CFDictionary::from_CFType_pairs(&attributes);
        counted();
        match unsafe { SecItemAdd(attributes.as_concrete_TypeRef(), std::ptr::null_mut()) } {
            ERR_SEC_SUCCESS => Added::Yes,
            ERR_SEC_DUPLICATE_ITEM => Added::Duplicate,
            status => {
                log::warn!("seal: couldn't add the keychain item ({status})");
                Added::No
            }
        }
    }

    /// Write `state` into the item `read` checked, keeping its access list.
    fn update(&self, item: &CFType, state: &KeyState) -> bool {
        let json = state.to_json();
        counted();
        let status = unsafe {
            SecKeychainItemModifyAttributesAndData(
                item.as_CFTypeRef() as SecKeychainItemRef,
                std::ptr::null(),
                json.len() as u32,
                json.as_ptr() as *const c_void,
            )
        };
        if status != ERR_SEC_SUCCESS {
            log::warn!("seal: couldn't update the keychain item ({status})");
        }
        status == ERR_SEC_SUCCESS
    }

    /// Run `job` on the key state, making a key when there is none, and
    /// write it back when `job` says so. None when the keychain can't be
    /// used without a dialog. `job` may run again on a newer state when
    /// another writer adds the item first; only the state written counts.
    fn with<T>(&self, mut job: impl FnMut(&mut KeyState) -> (T, bool)) -> Option<T> {
        let _quiet = NoInteraction::new();
        let kc = match login_keychain() {
            Ok(kc) => kc,
            Err(why) => {
                log::warn!("seal: {why}");
                return None;
            }
        };
        let Some((app, me)) = this_app() else {
            log::warn!("seal: this app can't be named in a keychain access list");
            return None;
        };
        for _ in 0..2 {
            match self.read(&kc, &me) {
                Read::Found(item, mut state) => {
                    let (out, changed) = job(&mut state);
                    return (!changed || self.update(&item, &state)).then_some(out);
                }
                Read::Missing => {}
                Read::Replace(item, why) => {
                    log::warn!(
                        "seal: the keychain item can't be trusted ({why}); a new key voids every seal"
                    );
                    counted();
                    let deleted =
                        unsafe { SecKeychainItemDelete(item.as_CFTypeRef() as SecKeychainItemRef) };
                    if deleted != ERR_SEC_SUCCESS && deleted != ERR_SEC_ITEM_NOT_FOUND {
                        log::warn!("seal: couldn't delete it ({deleted})");
                        return None;
                    }
                }
                Read::NoAccess(status) => {
                    log::warn!(
                        "seal: the login keychain is locked or didn't answer without a dialog ({status})"
                    );
                    return None;
                }
            }
            let mut state = KeyState::fresh()?;
            let (out, _) = job(&mut state);
            match self.add(&kc, &app, &state) {
                Added::Yes => return Some(out),
                Added::No => return None,
                // Another writer's item: check and use it rather than
                // delete it.
                Added::Duplicate => continue,
            }
        }
        log::warn!("seal: the keychain item kept changing under this app");
        None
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
