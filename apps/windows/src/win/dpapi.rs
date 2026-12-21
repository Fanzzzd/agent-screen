//! Windows DPAPI-backed `Sealer` (`alg = 3`) for sealed store records.
//!
//! Encrypts `KeyState` with the current user's DPAPI key (`CryptProtectData`
//! with `CRYPTPROTECT_UI_FORBIDDEN` and per-instance additional entropy) and
//! persists updates through a write-through atomic rename (`MoveFileExW` with
//! `MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH` on Windows).

use agent_screen_store::Check;
use agent_screen_store::seal::{KeyState, Sealer, instance_label};
use parking_lot::Mutex;
use std::io;
use std::path::{Path, PathBuf};

/// Seal algorithm tag for Windows DPAPI (`alg 1` is `FileSealer`, `alg 2` is macOS Keychain).
pub const DPAPI_ALG: u8 = 3;

const ENTROPY_PREFIX: &[u8] = b"agent-screen/dpapi-seal/v1\0";

/// Byte-level protection primitive so `DpapiSealer` logic tests on every OS
/// while production Windows builds call real `CryptProtectData` / `CryptUnprotectData`.
pub trait DpapiBackend: Send + Sync {
    fn protect(&self, plaintext: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>>;
    fn unprotect(&self, ciphertext: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>>;
}

/// Real Windows DPAPI backend (`CryptProtectData` / `CryptUnprotectData`).
#[cfg(windows)]
#[derive(Debug, Default, Clone, Copy)]
pub struct WinDpapiBackend;

#[cfg(windows)]
impl DpapiBackend for WinDpapiBackend {
    fn protect(&self, plaintext: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
        win_impl::protect(plaintext, entropy)
    }

    fn unprotect(&self, ciphertext: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
        win_impl::unprotect(ciphertext, entropy)
    }
}

/// DPAPI-backed `Sealer` storing an encrypted `KeyState` blob on disk.
pub struct DpapiSealer<B: DpapiBackend> {
    path: PathBuf,
    entropy: Vec<u8>,
    backend: B,
    lock: Mutex<()>,
}

impl<B: DpapiBackend> std::fmt::Debug for DpapiSealer<B> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DpapiSealer")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

#[cfg(windows)]
impl DpapiSealer<WinDpapiBackend> {
    /// Open a DPAPI sealer in `dir` for `instance` (`None` = default user app).
    pub fn open(dir: &Path, instance: Option<&str>) -> Self {
        Self::with_backend(dir, instance, WinDpapiBackend)
    }
}

impl<B: DpapiBackend> DpapiSealer<B> {
    /// Build a DPAPI sealer using an explicit backend (for tests or injection).
    pub fn with_backend(dir: &Path, instance: Option<&str>, backend: B) -> Self {
        let label = instance_label(instance);
        let file_name = match instance {
            None => "seal-dpapi.bin".to_string(),
            Some(name) => format!("seal-dpapi-{name}.bin"),
        };
        let mut entropy = Vec::with_capacity(ENTROPY_PREFIX.len() + label.len());
        entropy.extend_from_slice(ENTROPY_PREFIX);
        entropy.extend_from_slice(label.as_bytes());
        Self {
            path: dir.join(file_name),
            entropy,
            backend,
            lock: Mutex::new(()),
        }
    }

    /// Path of the encrypted key-state file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    fn load_state(&self) -> LoadState {
        let ciphertext = match fs_err::read(&self.path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return LoadState::Missing,
            Err(err) => {
                tracing::warn!("dpapi: failed reading {}: {err}", self.path.display());
                return LoadState::Failed;
            }
        };
        let mut plaintext = match self.backend.unprotect(&ciphertext, &self.entropy) {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::warn!("dpapi: failed decrypting {}: {err}", self.path.display());
                return LoadState::Failed;
            }
        };
        let parsed = KeyState::from_json(&plaintext);
        zeroize_bytes(&mut plaintext);
        if let Some(state) = parsed {
            LoadState::Loaded(state)
        } else {
            tracing::warn!("dpapi: invalid key state in {}", self.path.display());
            LoadState::Failed
        }
    }

    fn write_state(&self, state: &KeyState) -> io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs_err::create_dir_all(parent)?;
        }
        let mut plaintext = state.to_json().into_bytes();
        let protected = self.backend.protect(&plaintext, &self.entropy);
        zeroize_bytes(&mut plaintext);
        let ciphertext = protected?;
        write_atomic_durable(&self.path, &ciphertext)
    }
}

enum LoadState {
    Loaded(KeyState),
    Missing,
    Failed,
}

impl<B: DpapiBackend> Sealer for DpapiSealer<B> {
    fn seal(&self, domain: &str, payload: &[u8]) -> Option<Vec<u8>> {
        let _guard = self.lock.lock();
        let mut state = match self.load_state() {
            LoadState::Loaded(existing) => existing,
            LoadState::Missing => KeyState::fresh()?,
            LoadState::Failed => return None,
        };
        let seal = state.seal(DPAPI_ALG, domain, payload);
        self.write_state(&state).ok()?;
        Some(seal)
    }

    fn check(&self, domain: &str, payload: &[u8], seal: &[u8]) -> Check {
        let _guard = self.lock.lock();
        let LoadState::Loaded(state) = self.load_state() else {
            return Check::NoKey;
        };
        state.check(DPAPI_ALG, domain, payload, seal)
    }

    fn retire(&self, domain: &str) -> bool {
        let _guard = self.lock.lock();
        let LoadState::Loaded(mut state) = self.load_state() else {
            return false;
        };
        state.advance(domain);
        self.write_state(&state).is_ok()
    }
}

fn zeroize_bytes(bytes: &mut [u8]) {
    for b in bytes {
        // SAFETY: `b` is a valid mutable reference to an initialized byte; volatile
        // write prevents dead-store elimination of key material before drop.
        unsafe { std::ptr::write_volatile(b, 0) };
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

fn write_atomic_durable(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write as _;

    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "seal path has no parent"))?;
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("seal-dpapi.bin");
    let tmp = parent.join(format!(".{name}.{}.tmp", uuid::Uuid::new_v4().simple()));

    let write_res = (|| -> io::Result<()> {
        let mut file = create_private_file(&tmp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        fs_err::remove_file(&tmp).ok();
        return Err(err);
    }

    if let Err(err) = replace_durable(&tmp, path) {
        fs_err::remove_file(&tmp).ok();
        return Err(err);
    }
    Ok(())
}

fn create_private_file(path: &Path) -> io::Result<fs_err::File> {
    let mut opts = fs_err::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use fs_err::os::unix::fs::OpenOptionsExt as _;
        opts.mode(0o600);
    }
    opts.open(path)
}

fn replace_durable(src: &Path, dst: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        win_impl::move_file_write_through(src, dst)
    }
    #[cfg(not(windows))]
    {
        fs_err::rename(src, dst)?;
        if let Some(parent) = dst.parent() {
            fs_err::File::open(parent)?.sync_all()?;
        }
        Ok(())
    }
}

#[cfg(windows)]
mod win_impl {
    use std::ffi::OsStr;
    use std::io;
    use std::os::windows::ffi::OsStrExt as _;
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    struct LocalBlob(CRYPT_INTEGER_BLOB);

    impl Drop for LocalBlob {
        fn drop(&mut self) {
            if !self.0.pbData.is_null() {
                // SAFETY: `pbData` was allocated by CryptProtectData/CryptUnprotectData
                // and must be released with `LocalFree`.
                unsafe {
                    if self.0.cbData > 0 {
                        let slice =
                            std::slice::from_raw_parts_mut(self.0.pbData, self.0.cbData as usize);
                        super::zeroize_bytes(slice);
                    }
                    LocalFree(self.0.pbData.cast());
                }
            }
        }
    }

    fn as_blob(bytes: &[u8]) -> io::Result<CRYPT_INTEGER_BLOB> {
        let len = u32::try_from(bytes.len())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "DPAPI buffer exceeds u32"))?;
        Ok(CRYPT_INTEGER_BLOB {
            cbData: len,
            pbData: bytes.as_ptr().cast_mut(),
        })
    }

    pub(super) fn protect(plaintext: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
        let input = as_blob(plaintext)?;
        let mut entropy_blob = as_blob(entropy)?;
        let mut output = LocalBlob(CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        });
        // SAFETY: `input` and `entropy_blob` remain valid for the duration of the call;
        // `output.0` receives a newly LocalAlloc'd buffer freed on drop.
        let ok = unsafe {
            CryptProtectData(
                &raw const input,
                null(),
                &raw mut entropy_blob,
                null_mut(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output.0,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CryptProtectData` succeeded so `pbData` points to `cbData` initialized bytes.
        let slice =
            unsafe { std::slice::from_raw_parts(output.0.pbData, output.0.cbData as usize) };
        Ok(slice.to_vec())
    }

    pub(super) fn unprotect(ciphertext: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
        let input = as_blob(ciphertext)?;
        let mut entropy_blob = as_blob(entropy)?;
        let mut output = LocalBlob(CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: null_mut(),
        });
        // SAFETY: `input` and `entropy_blob` remain valid for the duration of the call;
        // `output.0` receives a newly LocalAlloc'd buffer freed on drop.
        let ok = unsafe {
            CryptUnprotectData(
                &raw const input,
                null_mut(),
                &raw mut entropy_blob,
                null_mut(),
                null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &raw mut output.0,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CryptUnprotectData` succeeded so `pbData` points to `cbData` initialized bytes.
        let slice =
            unsafe { std::slice::from_raw_parts(output.0.pbData, output.0.cbData as usize) };
        Ok(slice.to_vec())
    }

    fn wide_nul(s: &OsStr) -> Vec<u16> {
        s.encode_wide().chain(std::iter::once(0)).collect()
    }

    pub(super) fn move_file_write_through(src: &Path, dst: &Path) -> io::Result<()> {
        let src_w = wide_nul(src.as_os_str());
        let dst_w = wide_nul(dst.as_os_str());
        // SAFETY: Both pointers are NUL-terminated UTF-16 paths valid for the call.
        let ok = unsafe {
            MoveFileExW(
                src_w.as_ptr(),
                dst_w.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Deterministic reversible transform keyed by entropy so non-Windows hosts
    /// exercise every `DpapiSealer` state transition and tamper case.
    struct XorBackend {
        fail_unprotect: bool,
    }

    impl DpapiBackend for XorBackend {
        fn protect(&self, plaintext: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
            let mut out = Vec::with_capacity(entropy.len() + 4 + plaintext.len());
            let len = u32::try_from(entropy.len()).unwrap_or(0);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(entropy);
            for (i, &b) in plaintext.iter().enumerate() {
                let mask = entropy
                    .get(i % entropy.len().max(1))
                    .copied()
                    .unwrap_or(0x5A);
                out.push(b ^ mask ^ 0xA5);
            }
            Ok(out)
        }

        fn unprotect(&self, ciphertext: &[u8], entropy: &[u8]) -> io::Result<Vec<u8>> {
            if self.fail_unprotect || ciphertext.len() < 4 {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "decrypt failed",
                ));
            }
            let elen =
                u32::from_le_bytes([ciphertext[0], ciphertext[1], ciphertext[2], ciphertext[3]])
                    as usize;
            if ciphertext.len() < 4 + elen || &ciphertext[4..4 + elen] != entropy {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "entropy mismatch",
                ));
            }
            let body = &ciphertext[4 + elen..];
            let mut plain = Vec::with_capacity(body.len());
            for (i, &b) in body.iter().enumerate() {
                let mask = entropy
                    .get(i % entropy.len().max(1))
                    .copied()
                    .unwrap_or(0x5A);
                plain.push(b ^ mask ^ 0xA5);
            }
            Ok(plain)
        }
    }

    #[test]
    fn seal_check_stale_forged_and_retire_lifecycle() {
        let dir = tempfile::tempdir().unwrap();
        let sealer = DpapiSealer::with_backend(
            dir.path(),
            Some("win-test"),
            XorBackend {
                fail_unprotect: false,
            },
        );

        // No key yet: check fails closed without creating a file.
        assert_eq!(sealer.check("autonomy", b"ask", &[0; 41]), Check::NoKey);
        assert!(!sealer.path().exists());

        let first = sealer.seal("autonomy", b"ask").unwrap();
        assert_eq!(first[0], DPAPI_ALG);
        assert_eq!(sealer.check("autonomy", b"ask", &first), Check::Good);
        assert_eq!(sealer.check("autonomy", b"yolo", &first), Check::Forged);

        let second = sealer.seal("autonomy", b"auto").unwrap();
        assert_eq!(sealer.check("autonomy", b"auto", &second), Check::Good);
        assert_eq!(sealer.check("autonomy", b"ask", &first), Check::Stale);

        assert!(sealer.retire("autonomy"));
        assert_eq!(sealer.check("autonomy", b"auto", &second), Check::Stale);
    }

    #[test]
    fn different_instance_entropy_rejects_key_file() {
        let dir = tempfile::tempdir().unwrap();
        let a = DpapiSealer::with_backend(
            dir.path(),
            Some("alpha"),
            XorBackend {
                fail_unprotect: false,
            },
        );
        let seal = a.seal("autonomy", b"auto").unwrap();

        // Copy alpha's ciphertext to beta's filename: entropy mismatch must fail closed.
        let b = DpapiSealer::with_backend(
            dir.path(),
            Some("beta"),
            XorBackend {
                fail_unprotect: false,
            },
        );
        fs_err::copy(a.path(), b.path()).unwrap();
        assert_eq!(b.check("autonomy", b"auto", &seal), Check::NoKey);
    }

    #[test]
    fn corrupt_or_unreadable_ciphertext_fails_closed_without_overwriting() {
        let dir = tempfile::tempdir().unwrap();
        let good = DpapiSealer::with_backend(
            dir.path(),
            Some("preserve"),
            XorBackend {
                fail_unprotect: false,
            },
        );
        let original_seal = good.seal("autonomy", b"ask").unwrap();
        let original_bytes = fs_err::read(good.path()).unwrap();

        // Simulate a transient decryption failure: seal/check/retire must fail closed
        // and leave the existing key file untouched on disk.
        let failing = DpapiSealer::with_backend(
            dir.path(),
            Some("preserve"),
            XorBackend {
                fail_unprotect: true,
            },
        );
        assert_eq!(failing.seal("autonomy", b"auto"), None);
        assert_eq!(
            failing.check("autonomy", b"ask", &original_seal),
            Check::NoKey
        );
        assert!(!failing.retire("autonomy"));
        assert_eq!(fs_err::read(good.path()).unwrap(), original_bytes);

        // Once the transient failure clears, the prior seal still verifies Good.
        assert_eq!(good.check("autonomy", b"ask", &original_seal), Check::Good);

        // Invalid JSON bytes on disk must also fail closed without overwriting.
        let corrupt = DpapiSealer::with_backend(
            dir.path(),
            Some("corrupt"),
            XorBackend {
                fail_unprotect: false,
            },
        );
        let bad_payload = XorBackend {
            fail_unprotect: false,
        }
        .protect(b"not-json", &corrupt.entropy)
        .unwrap();
        fs_err::write(corrupt.path(), &bad_payload).unwrap();
        assert_eq!(corrupt.seal("autonomy", b"ask"), None);
        assert_eq!(fs_err::read(corrupt.path()).unwrap(), bad_payload);
    }

    #[cfg(windows)]
    #[test]
    fn real_windows_dpapi_round_trip_and_retire() {
        let dir = tempfile::tempdir().unwrap();
        let sealer = DpapiSealer::open(dir.path(), Some("ci-dpapi"));
        let seal = sealer.seal("autonomy", b"auto").expect("DPAPI seal");
        assert_eq!(sealer.check("autonomy", b"auto", &seal), Check::Good);
        assert_eq!(sealer.check("autonomy", b"yolo", &seal), Check::Forged);
        assert!(sealer.retire("autonomy"));
        assert_eq!(sealer.check("autonomy", b"auto", &seal), Check::Stale);
    }
}
