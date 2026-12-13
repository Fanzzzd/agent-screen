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
use std::ffi::{CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

#[cfg(debug_assertions)]
static CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Security.framework calls this process made, for `debugAutonomy`: a
/// debug build must make none. Always 0 in a release build.
pub(crate) fn keychain_calls() -> u64 {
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
type SecTrustedApp = *mut c_void;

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
    fn SecKeychainOpen(path: *const c_char, kc: *mut SecKeychainRef) -> OSStatus;
    fn SecKeychainGetStatus(kc: SecKeychainRef, status: *mut u32) -> OSStatus;
    fn SecKeychainGetPath(kc: SecKeychainRef, length: *mut u32, path: *mut c_char) -> OSStatus;
    fn SecKeychainItemCopyKeychain(item: SecKeychainItemRef, kc: *mut SecKeychainRef) -> OSStatus;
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
    fn SecAccessCreate(name: CFStringRef, apps: CFArrayRef, access: *mut SecAccessRef) -> OSStatus;
    fn SecAccessCopyMatchingACLList(access: SecAccessRef, tag: CFTypeRef) -> CFArrayRef;
    fn SecACLCopyContents(
        acl: SecACLRef,
        apps: *mut CFArrayRef,
        description: *mut CFStringRef,
        prompt: *mut u16,
    ) -> OSStatus;
    fn SecTrustedApplicationCreateFromPath(
        path: *const c_char,
        app: *mut SecTrustedApp,
    ) -> OSStatus;
    fn SecTrustedApplicationCopyData(app: SecTrustedApp, data: *mut CFDataRef) -> OSStatus;
    fn SecCodeCopySelf(flags: u32, code: *mut SecCodeRef) -> OSStatus;
    fn SecCodeCopySigningInformation(
        code: SecCodeRef,
        flags: u32,
        info: *mut CFDictionaryRef,
    ) -> OSStatus;
}

fn key(name: CFStringRef) -> CFString {
    // SAFETY: a Security constant string, valid for the process; get rule retains it.
    unsafe { CFString::wrap_under_get_rule(name) }
}

/// One of Security.framework's constant strings, as an owned `CFString`.
macro_rules! constant {
    ($name:ident) => {
        // SAFETY: an extern constant that Security initialises at load and never mutates.
        key(unsafe { $name })
    };
}

/// A Security object returned under the Create rule; None for null.
fn owned(ptr: *const c_void) -> Option<CFType> {
    // SAFETY: a non-null `ptr` is a +1 object from a Security call; the create rule owns it.
    (!ptr.is_null()).then(|| unsafe { CFType::wrap_under_create_rule(ptr.cast()) })
}

/// A dictionary entry of `name` and `value`.
fn entry(name: CFString, value: impl TCFType) -> (CFString, CFType) {
    (name, value.into_CFType())
}

/// Delete `item` from its keychain.
fn delete(item: &CFType) -> OSStatus {
    counted();
    // SAFETY: `item` is a live SecKeychainItem that `item.as_CFTypeRef()` points at.
    unsafe { SecKeychainItemDelete(item.as_CFTypeRef().cast_mut()) }
}

/// The team identifier this process's code signature names: a Developer
/// ID release's. Ad-hoc and unsigned builds name none.
pub(crate) fn team_id() -> Option<String> {
    // SAFETY: each call gets a valid out-pointer to a local; `code` and `info`
    // are checked non-null and wrapped under the create rule, and `code` is a
    // live SecCode when it is passed on.
    unsafe {
        let mut code: SecCodeRef = std::ptr::null_mut();
        counted();
        if SecCodeCopySelf(0, &raw mut code) != ERR_SEC_SUCCESS {
            return None;
        }
        let code = owned(code)?;
        let mut info: CFDictionaryRef = std::ptr::null();
        counted();
        let status = SecCodeCopySigningInformation(
            code.as_CFTypeRef().cast_mut(),
            K_SEC_CS_SIGNING_INFORMATION,
            &raw mut info,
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
    was: u8,
    _turn: MutexGuard<'static, ()>,
}

impl NoInteraction {
    /// None when interaction can't be read or turned off: no keychain call
    /// then, since one might show a dialog or leave the switch changed.
    fn new() -> Option<Self> {
        let turn = KEYCHAIN
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut was = 1u8;
        // SAFETY: `was` is a valid local out-pointer; `KEYCHAIN` is held throughout.
        unsafe {
            counted();
            let got = SecKeychainGetUserInteractionAllowed(&raw mut was);
            if got != ERR_SEC_SUCCESS {
                log::warn!("seal: couldn't read keychain interaction ({got})");
                return None;
            }
            counted();
            let set = SecKeychainSetUserInteractionAllowed(0);
            if set != ERR_SEC_SUCCESS {
                log::warn!("seal: couldn't turn keychain interaction off ({set})");
                return None;
            }
        }
        Some(Self { was, _turn: turn })
    }
}

impl Drop for NoInteraction {
    fn drop(&mut self) {
        if self.was != 0 {
            counted();
            // SAFETY: restores the flag read in `new`, which holds `KEYCHAIN`.
            let set = unsafe { SecKeychainSetUserInteractionAllowed(self.was) };
            if set != ERR_SEC_SUCCESS {
                log::warn!("seal: couldn't restore keychain interaction ({set})");
            }
        }
    }
}

/// The user's home folder, from the user database: never `HOME`.
fn home() -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0 as c_char; 4096];
    // SAFETY: `passwd` is a C struct of integers and pointers; all-zero is valid.
    let mut pwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut out: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: `buf`, `pwd` and `out` are valid writable locals outliving the call.
    let rc = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &raw mut pwd,
            buf.as_mut_ptr(),
            buf.len(),
            &raw mut out,
        )
    };
    if rc != 0 || out.is_null() || pwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: `pw_dir` is non-null (checked) and NUL-terminated, in `buf`.
    let dir = unsafe { std::ffi::CStr::from_ptr(pwd.pw_dir) };
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(dir.to_bytes())))
}

/// `path` itself, never a symlink, a directory or a regular file as `dir`
/// says, owned by this user.
fn own_entry(path: &Path, dir: bool) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let meta = path
        .symlink_metadata()
        .map_err(|e| format!("{}: {e}", path.display()))?;
    let kind = meta.file_type();
    if kind.is_symlink() {
        return Err(format!("{} is a symlink", path.display()));
    }
    if dir && !kind.is_dir() {
        return Err(format!("{} is not a folder", path.display()));
    }
    if !dir && !kind.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    // SAFETY: `getuid` takes no arguments and cannot fail.
    if meta.uid() != unsafe { libc::getuid() } {
        return Err(format!("{} belongs to another user", path.display()));
    }
    Ok(())
}

/// The path a keychain reference stands for.
fn keychain_path(kc: SecKeychainRef) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = vec![0 as c_char; 4096];
    let mut length = u32::try_from(buf.len()).unwrap_or(u32::MAX);
    counted();
    // SAFETY: `buf` holds `length` writable bytes; `length` is a valid in/out pointer.
    if unsafe { SecKeychainGetPath(kc, &raw mut length, buf.as_mut_ptr()) } != ERR_SEC_SUCCESS {
        return None;
    }
    let bytes: Vec<u8> = buf[..(length as usize).min(buf.len())]
        .iter()
        .map(|&c| c.cast_unsigned())
        .take_while(|&b| b != 0)
        .collect();
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
}

/// The user's login keychain, opened by path: `login.keychain-db`, or
/// `login.keychain` only when there is no `-db`. Its home, `Library` and
/// `Keychains` folders and the file itself are this user's own and never
/// symlinks, and the keychain opened is that very file.
fn login_keychain() -> Result<(CFType, PathBuf), String> {
    let home = home().ok_or("no home folder")?;
    if !home.is_absolute() {
        return Err(format!("{} is not an absolute path", home.display()));
    }
    let library = home.join("Library");
    let dir = library.join("Keychains");
    for folder in [&home, &library, &dir] {
        own_entry(folder, true)?;
    }
    let db = dir.join("login.keychain-db");
    let path = if db.symlink_metadata().is_ok() {
        db
    } else {
        dir.join("login.keychain")
    };
    own_entry(&path, false)?;
    let path = std::fs::canonicalize(&path)
        .ok()
        .filter(|real| *real == path)
        .ok_or_else(|| format!("{} is not its own canonical path", path.display()))?;
    let c_path = CString::new(path.as_os_str().as_encoded_bytes())
        .map_err(|_| "a keychain path with a NUL".to_string())?;
    let mut kc: SecKeychainRef = std::ptr::null_mut();
    counted();
    // SAFETY: `c_path` is NUL-terminated and outlives the call; `kc` is a valid out-pointer.
    let status = unsafe { SecKeychainOpen(c_path.as_ptr(), &raw mut kc) };
    if status != ERR_SEC_SUCCESS {
        return Err(format!("couldn't open the login keychain ({status})"));
    }
    let kc = owned(kc).ok_or("the login keychain opened as nothing")?;
    if keychain_path(kc.as_CFTypeRef().cast_mut()).as_deref() != Some(path.as_path()) {
        return Err(format!("the keychain opened is not {}", path.display()));
    }
    Ok((kc, path))
}

/// Whether `item` sits in the keychain at `path`.
fn in_keychain(item: &CFType, path: &Path) -> bool {
    let mut kc: SecKeychainRef = std::ptr::null_mut();
    counted();
    // SAFETY: `item` is a live SecKeychainItem and `kc` a valid out-pointer.
    let status =
        unsafe { SecKeychainItemCopyKeychain(item.as_CFTypeRef().cast_mut(), &raw mut kc) };
    if status != ERR_SEC_SUCCESS {
        return false;
    }
    owned(kc).is_some_and(|kc| keychain_path(kc.as_CFTypeRef().cast_mut()).as_deref() == Some(path))
}

/// Whether `kc` is unlocked now. A keychain whose status can't be read
/// counts as locked.
fn unlocked(kc: &CFType) -> bool {
    let mut status = 0u32;
    counted();
    // SAFETY: `kc` is a live SecKeychain and `status` a valid out-pointer.
    let got = unsafe { SecKeychainGetStatus(kc.as_CFTypeRef().cast_mut(), &raw mut status) };
    got == ERR_SEC_SUCCESS && status & K_SEC_UNLOCK_STATE_STATUS != 0
}

/// This app as a keychain trusted application, and the data that names it
/// in an ACL.
fn this_app() -> Option<(CFType, Vec<u8>)> {
    let mut app: SecTrustedApp = std::ptr::null_mut();
    counted();
    // SAFETY: a null path names this process, and `app` is a valid out-pointer.
    if unsafe { SecTrustedApplicationCreateFromPath(std::ptr::null(), &raw mut app) }
        != ERR_SEC_SUCCESS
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
    // SAFETY: `app` is a live SecTrustedApplication and `data` a valid out-pointer.
    let status =
        unsafe { SecTrustedApplicationCopyData(app.as_CFTypeRef().cast_mut(), &raw mut data) };
    if status != ERR_SEC_SUCCESS || data.is_null() {
        return None;
    }
    // SAFETY: `data` is non-null (checked) and +1 owned, as the create rule needs.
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
    // SAFETY: `acl` is a live SecACL; the three out-pointers point at locals.
    let status = unsafe {
        SecACLCopyContents(
            acl.cast_mut(),
            &raw mut apps,
            &raw mut description,
            &raw mut prompt,
        )
    };
    // SAFETY: each non-null out-value is +1 owned, as the create rule needs.
    let apps = (!apps.is_null()).then(|| unsafe { CFArray::wrap_under_create_rule(apps) });
    // SAFETY: as for `apps`.
    let description = (!description.is_null())
        .then(|| unsafe { CFString::wrap_under_create_rule(description) }.to_string());
    (status == ERR_SEC_SUCCESS).then_some((apps, description))
}

/// The ACLs of `access` that grant `tag`.
fn acls(access: &CFType, tag: &CFString) -> Vec<CFType> {
    counted();
    // SAFETY: `access` is a live SecAccess and `tag` a live authorization string.
    let list = unsafe {
        SecAccessCopyMatchingACLList(access.as_CFTypeRef().cast_mut(), tag.as_CFTypeRef())
    };
    if list.is_null() {
        return Vec::new();
    }
    // SAFETY: `list` is non-null (checked) and +1 owned, as the create rule needs.
    let list: CFArray<CFType> = unsafe { CFArray::wrap_under_create_rule(list) };
    list.iter().map(|acl| (*acl).clone()).collect()
}

/// Why `item` can't be trusted as the one this team's build made for
/// this app alone, or None when it can. Reads its access list only: never
/// its data, never a dialog.
fn untrusted(item: &CFType, team: &str, me: &[u8]) -> Option<&'static str> {
    let mut access: SecAccessRef = std::ptr::null_mut();
    counted();
    // SAFETY: `item` is a live SecKeychainItem and `access` a valid out-pointer.
    let status =
        unsafe { SecKeychainItemCopyAccess(item.as_CFTypeRef().cast_mut(), &raw mut access) };
    if status != ERR_SEC_SUCCESS {
        return Some("unreadable access list");
    }
    let Some(access) = owned(access) else {
        return Some("unreadable access list");
    };
    // Made by this team's build alone: the partition list names our team
    // and nothing else.
    let partitions = acls(&access, &constant!(kSecACLAuthorizationPartitionID));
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
    let decrypt = acls(&access, &constant!(kSecACLAuthorizationDecrypt));
    if decrypt.is_empty() {
        return Some("untrusted acl");
    }
    let export = acls(&access, &constant!(kSecACLAuthorizationExportClear));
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
pub(crate) struct KeychainSealer {
    service: String,
    account: String,
    team: String,
}

impl KeychainSealer {
    pub(crate) const ALG: u8 = 2;

    pub(crate) fn new(bundle_id: &str, team: &str, instance: Option<&str>) -> Self {
        Self {
            service: format!("{bundle_id}.seal"),
            account: seal::instance_label(instance),
            team: team.to_string(),
        }
    }

    fn item(&self) -> Vec<(CFString, CFType)> {
        vec![
            entry(constant!(kSecClass), constant!(kSecClassGenericPassword)),
            entry(constant!(kSecAttrService), CFString::new(&self.service)),
            entry(constant!(kSecAttrAccount), CFString::new(&self.account)),
            entry(constant!(kSecAttrSynchronizable), CFBoolean::false_value()),
            entry(
                constant!(kSecUseAuthenticationUI),
                constant!(kSecUseAuthenticationUIFail),
            ),
        ]
    }

    /// Find the item in `kc` alone, check where it came from, then read
    /// that exact item.
    fn read(&self, kc: &CFType, path: &Path, me: &[u8]) -> Read {
        if !unlocked(kc) {
            return Read::NoAccess(ERR_SEC_INTERACTION_NOT_ALLOWED);
        }
        let mut query = self.item();
        let lists = CFArray::from_CFTypes(std::slice::from_ref(kc));
        query.push(entry(constant!(kSecMatchSearchList), lists));
        query.push(entry(constant!(kSecReturnRef), CFBoolean::true_value()));
        query.push(entry(
            constant!(kSecMatchLimit),
            constant!(kSecMatchLimitOne),
        ));
        let query = CFDictionary::from_CFType_pairs(&query);
        let mut out: CFTypeRef = std::ptr::null();
        counted();
        // SAFETY: `query` is a live CFDictionary and `out` a valid out-pointer.
        let status = unsafe { SecItemCopyMatching(query.as_concrete_TypeRef(), &raw mut out) };
        let item = match status {
            ERR_SEC_SUCCESS => match owned(out) {
                Some(item) => item,
                None => return Read::NoAccess(status),
            },
            ERR_SEC_ITEM_NOT_FOUND => return Read::Missing,
            status => return Read::NoAccess(status),
        };
        if !in_keychain(&item, path) {
            return Read::NoAccess(ERR_SEC_ITEM_NOT_FOUND);
        }
        if let Some(why) = untrusted(&item, &self.team, me) {
            return Read::Replace(item, why);
        }
        let mut length = 0u32;
        let mut data: *mut c_void = std::ptr::null_mut();
        counted();
        // SAFETY: `item` is live; the null class and attribute pointers skip those
        // outputs; `length` and `data` are valid out-pointers.
        let status = unsafe {
            SecKeychainItemCopyContent(
                item.as_CFTypeRef().cast_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &raw mut length,
                &raw mut data,
            )
        };
        match status {
            ERR_SEC_SUCCESS => {
                let state = if data.is_null() {
                    None
                } else {
                    // SAFETY: `data` holds `length` readable bytes until the free below.
                    let bytes =
                        unsafe { std::slice::from_raw_parts(data.cast::<u8>(), length as usize) };
                    let state = KeyState::from_json(bytes);
                    counted();
                    // SAFETY: frees the buffer the copy returned; `bytes` is not used again.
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

    /// Add a new item to the keychain `kc` at `path` that this app alone
    /// may read, then check the item made as `read` would: one that landed
    /// elsewhere or that the Keychain stored with another access list is
    /// deleted, so the next launch doesn't replace it again.
    fn add(
        &self,
        kc: &CFType,
        path: &Path,
        (app, me): (&CFType, &[u8]),
        state: &KeyState,
    ) -> Added {
        // A locked keychain would make the legacy add path ask for, or
        // fall back to, another keychain.
        if !unlocked(kc) {
            log::warn!("seal: the login keychain locked before the add");
            return Added::No;
        }
        let mut access: SecAccessRef = std::ptr::null_mut();
        counted();
        // SAFETY: the name and app array are live CF objects; `access` is a valid out-pointer.
        let status = unsafe {
            SecAccessCreate(
                CFString::new("Agent Screen seal key").as_concrete_TypeRef(),
                CFArray::from_CFTypes(std::slice::from_ref(app)).as_concrete_TypeRef(),
                &raw mut access,
            )
        };
        let Some(access) = owned(access).filter(|_| status == ERR_SEC_SUCCESS) else {
            log::warn!("seal: couldn't make the keychain item's access list ({status})");
            return Added::No;
        };
        let mut attributes = self.item();
        let data = CFData::from_buffer(state.to_json().as_bytes());
        attributes.push(entry(constant!(kSecUseKeychain), kc.clone()));
        attributes.push(entry(constant!(kSecAttrAccess), access));
        attributes.push(entry(constant!(kSecValueData), data));
        attributes.push(entry(constant!(kSecReturnRef), CFBoolean::true_value()));
        let attributes = CFDictionary::from_CFType_pairs(&attributes);
        let mut out: CFTypeRef = std::ptr::null();
        counted();
        // SAFETY: `attributes` is a live CFDictionary and `out` a valid out-pointer.
        let status = unsafe { SecItemAdd(attributes.as_concrete_TypeRef(), &raw mut out) };
        let added = owned(out);
        match status {
            ERR_SEC_SUCCESS => {}
            ERR_SEC_DUPLICATE_ITEM => return Added::Duplicate,
            status => {
                log::warn!("seal: couldn't add the keychain item ({status})");
                return Added::No;
            }
        }
        let Some(added) = added else {
            log::warn!("seal: the keychain added an item it didn't return");
            return Added::No;
        };
        let why = if in_keychain(&added, path) {
            untrusted(&added, &self.team, me)
        } else {
            Some("added outside the login keychain")
        };
        let Some(why) = why else {
            return Added::Yes;
        };
        log::warn!("seal: the keychain item just added can't be trusted ({why}); deleting it");
        let deleted = delete(&added);
        if deleted != ERR_SEC_SUCCESS {
            log::warn!("seal: couldn't delete it ({deleted})");
        }
        Added::No
    }

    /// Write `state` into the item `read` checked, keeping its access list.
    fn update(item: &CFType, state: &KeyState) -> bool {
        let json = state.to_json();
        let Ok(length) = u32::try_from(json.len()) else {
            log::warn!("seal: the key state is too long to store");
            return false;
        };
        counted();
        // SAFETY: `item` is live; null attributes keep its own; `json` holds `length` bytes.
        let status = unsafe {
            SecKeychainItemModifyAttributesAndData(
                item.as_CFTypeRef().cast_mut(),
                std::ptr::null(),
                length,
                json.as_ptr().cast::<c_void>(),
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
        // No keychain call unless interaction is surely off.
        let _quiet = NoInteraction::new()?;
        let (kc, path) = match login_keychain() {
            Ok(found) => found,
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
            match self.read(&kc, &path, &me) {
                Read::Found(item, mut state) => {
                    let (out, changed) = job(&mut state);
                    return (!changed || Self::update(&item, &state)).then_some(out);
                }
                Read::Missing => {}
                Read::Replace(item, why) => {
                    log::warn!(
                        "seal: the keychain item can't be trusted ({why}); a new key voids every seal"
                    );
                    let deleted = delete(&item);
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
            match self.add(&kc, &path, (&app, &me), &state) {
                Added::Yes => return Some(out),
                Added::No => return None,
                // Another writer's item: the next pass checks and uses it
                // rather than deleting it.
                Added::Duplicate => {}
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
