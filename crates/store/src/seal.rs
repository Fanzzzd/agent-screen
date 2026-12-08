//! Sealed records (ADR 0036): a record the app alone may write, such as
//! the Autonomy Mode, carries a seal beside its value. A `Sealer` holds a
//! key the store never sees and a counter per record, so a seal proves
//! the app wrote this value last: a value edited by hand is `Forged`, an
//! older row put back is `Stale`.
//!
//! A seal is 41 bytes: `alg: u8 | seq: u64 big-endian | mac: [u8; 32]`,
//! `mac = HMAC-SHA256(key, "agent-screen/seal/v1\0" || domain || "\0" ||
//! seq || payload)`. The domain names the instance and the record, so a
//! seal never moves between them.
//!
//! `FileSealer` (alg 1) keeps its key in a file beside the store: it
//! stops a hand edit of the database, not a process that reads the file.
//! Debug builds and unsigned builds use it; a signed release uses the
//! macOS Keychain (alg 2, in the app).

use base64::Engine;
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use subtle::ConstantTimeEq;

/// A sealed record as `get_sealed` and `take_sealed` read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sealed<R> {
    /// The seal checks: the app wrote this value last.
    Good(R),
    /// No record.
    Missing,
    /// A record whose seal doesn't check, with its text as stored.
    Rejected { why: Check, raw: String },
}

/// What checking a seal found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    Good,
    /// The row has no seal: written by a version before seals, or by hand.
    Unsealed,
    /// A seal the key made, for an earlier write: an older row put back.
    Stale,
    /// A seal the key never made for this value, or of another sealer.
    Forged,
    /// The key can't be read, so nothing can be checked or sealed.
    NoKey,
}

impl Check {
    pub fn as_str(self) -> &'static str {
        match self {
            Check::Good => "good",
            Check::Unsealed => "unsealed",
            Check::Stale => "stale",
            Check::Forged => "forged",
            Check::NoKey => "no_key",
        }
    }
}

/// Where the key and the counters live.
pub trait Sealer: Send + Sync {
    /// Produce a seal strictly newer than every earlier seal for `domain`.
    /// The counter is advanced and kept before the seal is returned, so a
    /// crash before the record is written leaves the old row `Stale`.
    /// None when the key can't be had: the caller must store nothing.
    fn seal(&self, domain: &str, payload: &[u8]) -> Option<Vec<u8>>;
    fn check(&self, domain: &str, payload: &[u8], seal: &[u8]) -> Check;
    /// Advance `domain` so no earlier seal ever checks `Good` again.
    /// False when the key can't be had.
    fn retire(&self, domain: &str) -> bool;
}

/// A seal's length: alg, seq and the MAC.
pub const SEAL_LEN: usize = 1 + 8 + 32;

const CONTEXT: &[u8] = b"agent-screen/seal/v1\0";

/// The label of `instance` in seal domains and key names: `default` for
/// the user's app, `named:<name>` for a named one, so an instance named
/// `default` never shares the user's seals.
pub fn instance_label(instance: Option<&str>) -> String {
    match instance {
        None => "default".into(),
        Some(name) => format!("named:{name}"),
    }
}

/// A sealer's key and the latest seq of each domain.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyState {
    pub key: [u8; 32],
    pub seq: BTreeMap<String, u64>,
}

impl std::fmt::Debug for KeyState {
    /// Never the key.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("KeyState")
            .field("seq", &self.seq)
            .finish_non_exhaustive()
    }
}

impl KeyState {
    /// A new key from the system's random source; None when it can't be
    /// read.
    pub fn fresh() -> Option<KeyState> {
        use std::io::Read;
        let mut key = [0u8; 32];
        std::fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut key))
            .ok()?;
        if key == [0u8; 32] {
            return None;
        }
        Some(KeyState {
            key,
            seq: BTreeMap::new(),
        })
    }

    /// `{"k": "<base64>", "seq": {"<domain>": n}}`.
    pub fn to_json(&self) -> String {
        json!({
            "k": base64::engine::general_purpose::STANDARD.encode(self.key),
            "seq": self.seq,
        })
        .to_string()
    }

    /// None unless the key is 32 bytes and every seq a number.
    pub fn from_json(text: &[u8]) -> Option<KeyState> {
        let value: Value = serde_json::from_slice(text).ok()?;
        let key = base64::engine::general_purpose::STANDARD
            .decode(value.get("k")?.as_str()?)
            .ok()?;
        let key: [u8; 32] = key.try_into().ok()?;
        let seq = match value.get("seq") {
            None => BTreeMap::new(),
            Some(Value::Object(map)) => map
                .iter()
                .map(|(d, n)| Some((d.clone(), n.as_u64()?)))
                .collect::<Option<_>>()?,
            Some(_) => return None,
        };
        Some(KeyState { key, seq })
    }

    /// Advance `domain` and seal `payload` at the new seq.
    pub fn seal(&mut self, alg: u8, domain: &str, payload: &[u8]) -> Vec<u8> {
        let seq = self.advance(domain);
        encode(alg, seq, &mac(&self.key, domain, seq, payload))
    }

    /// The new seq of `domain`, past every earlier one.
    pub fn advance(&mut self, domain: &str) -> u64 {
        let seq = self.seq.entry(domain.to_string()).or_insert(0);
        *seq = seq.saturating_add(1);
        *seq
    }

    /// Check `seal` of `payload` for `domain`, made by a sealer of `alg`.
    pub fn check(&self, alg: u8, domain: &str, payload: &[u8], seal: &[u8]) -> Check {
        if seal.len() != SEAL_LEN || seal[0] != alg {
            return Check::Forged;
        }
        let seq = u64::from_be_bytes(seal[1..9].try_into().expect("8 bytes"));
        let expected = mac(&self.key, domain, seq, payload);
        if !bool::from(expected.ct_eq(&seal[9..])) {
            return Check::Forged;
        }
        match self.seq.get(domain) {
            Some(&current) if current == seq => Check::Good,
            _ => Check::Stale,
        }
    }
}

fn feed(mac: &mut Hmac<Sha256>, domain: &str, seq: u64, payload: &[u8]) {
    mac.update(CONTEXT);
    mac.update(domain.as_bytes());
    mac.update(b"\0");
    mac.update(&seq.to_be_bytes());
    mac.update(payload);
}

fn mac(key: &[u8; 32], domain: &str, seq: u64, payload: &[u8]) -> [u8; 32] {
    let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("any key length");
    feed(&mut mac, domain, seq, payload);
    mac.finalize().into_bytes().into()
}

fn encode(alg: u8, seq: u64, mac: &[u8; 32]) -> Vec<u8> {
    let mut seal = Vec::with_capacity(SEAL_LEN);
    seal.push(alg);
    seal.extend_from_slice(&seq.to_be_bytes());
    seal.extend_from_slice(mac);
    seal
}

/// The partitions a keychain item's `kSecACLAuthorizationPartitionID` ACL
/// names, from its description: a hex-encoded XML plist,
/// `<dict><key>Partitions</key><array><string>teamid:…</string>…</array></dict>`.
/// None when the description isn't one.
pub fn acl_partitions(description: &str) -> Option<Vec<String>> {
    let description = description.trim();
    let text = if description.starts_with('<') {
        description.to_string()
    } else {
        if !description.len().is_multiple_of(2)
            || !description.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return None;
        }
        let bytes = (0..description.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&description[i..i + 2], 16).ok())
            .collect::<Option<Vec<u8>>>()?;
        String::from_utf8(bytes).ok()?
    };
    let after = &text[text.find("<key>Partitions</key>")? + "<key>Partitions</key>".len()..];
    let after = after.trim_start();
    if after.starts_with("<array/>") {
        return Some(Vec::new());
    }
    let body = after.strip_prefix("<array>")?;
    let body = &body[..body.find("</array>")?];
    let mut partitions = Vec::new();
    let mut rest = body.trim();
    while !rest.is_empty() {
        let inner = rest.strip_prefix("<string>")?;
        let end = inner.find("</string>")?;
        partitions.push(inner[..end].to_string());
        rest = inner[end + "</string>".len()..].trim_start();
    }
    Some(partitions)
}

/// Whether an item's partitions say a build of `team` alone made it:
/// exactly `teamid:<team>`, never `apple:`, `apple-tool:` (the `security`
/// tool), `unsigned:` or another team beside it.
pub fn partitions_are_team(partitions: &[String], team: &str) -> bool {
    !team.is_empty() && partitions.len() == 1 && partitions[0] == format!("teamid:{team}")
}

/// A sealer whose key and counters are a file in the state folder:
/// `seal.key` for the user's app, `seal-<name>.key` for a named instance,
/// readable by the user alone. Each change rewrites it whole, through a
/// temporary file renamed over it, under a `flock` on `<file>.lock`.
pub struct FileSealer {
    path: PathBuf,
}

impl FileSealer {
    pub const ALG: u8 = 1;

    pub fn open(dir: &Path, instance: Option<&str>) -> FileSealer {
        let name = match instance {
            None => "seal.key".to_string(),
            Some(name) => format!("seal-{name}.key"),
        };
        FileSealer {
            path: dir.join(name),
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Run `job` on the key state under the lock, making a key when there
    /// is none, and write it back when `job` says so. None when the file
    /// can't be read, made or written.
    fn with<T>(&self, job: impl FnOnce(&mut KeyState) -> (T, bool)) -> Option<T> {
        use std::os::unix::fs::OpenOptionsExt;
        let dir = self.path.parent()?;
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(dir)
                .ok()?;
        }
        let mut lock_name = self.path.file_name()?.to_os_string();
        lock_name.push(".lock");
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(self.path.with_file_name(lock_name))
            .ok()?;
        lock.lock().ok()?;
        let (mut state, made) = match std::fs::read(&self.path) {
            Ok(text) => match KeyState::from_json(&text) {
                Some(state) => (state, false),
                None => {
                    log::warn!(
                        "seal: {} can't be read; a new key voids every seal",
                        self.path.display()
                    );
                    (KeyState::fresh()?, true)
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (KeyState::fresh()?, true),
            Err(e) => {
                log::warn!("seal: {}: {e}", self.path.display());
                return None;
            }
        };
        let (out, changed) = job(&mut state);
        if (changed || made) && !self.write(&state) {
            return None;
        }
        Some(out)
    }

    /// A new temp file beside the key, made here with mode 0600: never one
    /// that was already there, whose mode another process chose.
    fn temp(&self) -> Option<(PathBuf, std::fs::File)> {
        use std::os::unix::fs::OpenOptionsExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..8 {
            let mut temp = self.path.as_os_str().to_os_string();
            temp.push(format!(
                ".tmp-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            let temp = PathBuf::from(temp);
            match std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&temp)
            {
                Ok(file) => return Some((temp, file)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => {
                    log::warn!("seal: temp {}: {e}", temp.display());
                    return None;
                }
            }
        }
        log::warn!("seal: no free temp name beside {}", self.path.display());
        None
    }

    fn write(&self, state: &KeyState) -> bool {
        use std::io::Write;
        let Some((temp, mut file)) = self.temp() else {
            return false;
        };
        let written = file
            .write_all(state.to_json().as_bytes())
            .and_then(|()| file.sync_all())
            .and_then(|()| std::fs::rename(&temp, &self.path))
            .and_then(|()| {
                std::fs::File::open(self.path.parent().unwrap_or(Path::new(".")))?.sync_all()
            });
        if let Err(e) = written {
            log::warn!("seal: write {}: {e}", self.path.display());
            let _ = std::fs::remove_file(&temp);
            return false;
        }
        true
    }
}

impl Sealer for FileSealer {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> String {
        text.bytes().map(|b| format!("{b:02x}")).collect()
    }

    fn plist(strings: &[&str]) -> String {
        let items: String = strings
            .iter()
            .map(|s| format!("\t\t<string>{s}</string>\n"))
            .collect();
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\">\n<dict>\n\t<key>Partitions</key>\n\t<array>\n{items}\t</array>\n</dict>\n</plist>\n"
        )
    }

    #[test]
    fn partitions_read_from_the_acl_description() {
        let one = hex(&plist(&["teamid:59AW6PWR73"]));
        assert_eq!(
            acl_partitions(&one),
            Some(vec!["teamid:59AW6PWR73".to_string()])
        );
        assert_eq!(
            acl_partitions(&one.to_uppercase()),
            Some(vec!["teamid:59AW6PWR73".to_string()])
        );
        assert_eq!(
            acl_partitions(&plist(&["apple-tool:", "apple:"])),
            Some(vec!["apple-tool:".to_string(), "apple:".to_string()])
        );
        assert_eq!(
            acl_partitions(&hex(
                "<plist><dict><key>Partitions</key><array/></dict></plist>"
            )),
            Some(vec![])
        );
        assert_eq!(acl_partitions(""), None);
        assert_eq!(acl_partitions("abc"), None);
        assert_eq!(acl_partitions("zz"), None);
        assert_eq!(acl_partitions(&hex("<plist><dict></dict></plist>")), None);
        assert_eq!(
            acl_partitions(&hex("<key>Partitions</key><array><string>x</array>")),
            None
        );
    }

    #[test]
    fn only_our_team_alone_is_trusted() {
        let team = "59AW6PWR73";
        let parts =
            |strings: &[&str]| -> Vec<String> { acl_partitions(&hex(&plist(strings))).unwrap() };
        assert!(partitions_are_team(&parts(&["teamid:59AW6PWR73"]), team));
        for bad in [
            &[][..],
            &[""][..],
            &["apple:"][..],
            &["apple-tool:"][..],
            &["unsigned:"][..],
            &["teamid:OTHERTEAM1"][..],
            &["teamid:59AW6PWR73", "apple-tool:"][..],
            &["teamid:59AW6PWR73", "teamid:59AW6PWR73"][..],
            &["teamid:59aw6pwr73"][..],
        ] {
            assert!(!partitions_are_team(&parts(bad), team), "{bad:?}");
        }
        assert!(!partitions_are_team(&parts(&["teamid:"]), ""));
    }

    #[test]
    fn a_seal_checks_only_for_its_domain_payload_and_latest_seq() {
        let mut state = KeyState::fresh().unwrap();
        let seal = state.seal(1, "default/autonomy", b"a");
        assert_eq!(seal.len(), SEAL_LEN);
        assert_eq!(state.check(1, "default/autonomy", b"a", &seal), Check::Good);
        assert_eq!(
            state.check(1, "default/autonomy", b"b", &seal),
            Check::Forged
        );
        assert_eq!(
            state.check(1, "named:default/autonomy", b"a", &seal),
            Check::Forged
        );
        assert_eq!(
            state.check(2, "default/autonomy", b"a", &seal),
            Check::Forged
        );
        assert_eq!(
            state.check(1, "default/autonomy", b"a", &seal[..40]),
            Check::Forged
        );
        let newer = state.seal(1, "default/autonomy", b"b");
        assert_eq!(
            state.check(1, "default/autonomy", b"a", &seal),
            Check::Stale
        );
        assert_eq!(
            state.check(1, "default/autonomy", b"b", &newer),
            Check::Good
        );
        // The seq is under the MAC: raising it forges.
        let mut bumped = seal.clone();
        bumped[8] = bumped[8].wrapping_add(1);
        assert_eq!(
            state.check(1, "default/autonomy", b"a", &bumped),
            Check::Forged
        );
    }

    #[test]
    fn key_state_round_trips_and_never_prints_its_key() {
        let mut state = KeyState::fresh().unwrap();
        state.advance("x");
        let again = KeyState::from_json(state.to_json().as_bytes()).unwrap();
        assert_eq!(again, state);
        let shown = format!("{state:?}");
        let key = base64::engine::general_purpose::STANDARD.encode(state.key);
        assert!(!shown.contains(&key), "{shown}");
        assert!(KeyState::from_json(br#"{"k":"AAAA"}"#).is_none());
    }

    #[test]
    fn labels_keep_the_users_app_apart_from_an_instance_named_default() {
        assert_eq!(instance_label(None), "default");
        assert_eq!(instance_label(Some("default")), "named:default");
        assert_ne!(instance_label(None), instance_label(Some("default")));
    }
}
