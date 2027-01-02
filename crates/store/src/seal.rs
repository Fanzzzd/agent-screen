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
use hmac::{Hmac, KeyInit as _, Mac};
use serde_json::{Value, json};
use sha2::Sha256;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use subtle::ConstantTimeEq;

/// A sealed record as `get_sealed` reads it.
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
            Self::Good => "good",
            Self::Unsealed => "unsealed",
            Self::Stale => "stale",
            Self::Forged => "forged",
            Self::NoKey => "no_key",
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
    pub fn fresh() -> Option<Self> {
        let mut key = [0u8; 32];
        getrandom::fill(&mut key).ok()?;
        if key == [0u8; 32] {
            return None;
        }
        Some(Self {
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
    pub fn from_json(text: &[u8]) -> Option<Self> {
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
        Some(Self { key, seq })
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
/// names, from its description: an XML plist, hex-encoded as the Keychain
/// stores it, of exactly this shape:
///
/// ```text
/// <?xml version="1.0" encoding="UTF-8"?>          (optional)
/// <!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "…PropertyList-1.0.dtd">  (optional)
/// <plist version="1.0">
/// <dict><key>Partitions</key><array><string>teamid:…</string>…</array></dict>
/// </plist>
/// ```
///
/// Only whitespace may sit between those tags. None for anything else:
/// another key, a comment, an entity or character reference, CDATA,
/// attributes, nesting or text after the end, since any of them could make
/// this reading differ from the Keychain's.
pub fn acl_partitions(description: &str) -> Option<Vec<String>> {
    let description = description.trim();
    let text = if description.starts_with('<') {
        description.to_string()
    } else {
        if description.is_empty() {
            return None;
        }
        let bytes = hex::decode(description).ok()?;
        String::from_utf8(bytes).ok()?
    };
    PlistReader { rest: &text }.partitions()
}

const PLIST_PROLOG: &str = r#"<?xml version="1.0" encoding="UTF-8"?>"#;
const PLIST_DOCTYPE: &str = r#"<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">"#;

/// A strict reader of the one plist shape `acl_partitions` accepts.
struct PlistReader<'a> {
    rest: &'a str,
}

impl PlistReader<'_> {
    fn partitions(mut self) -> Option<Vec<String>> {
        self.space();
        self.optional(PLIST_PROLOG);
        self.space();
        self.optional(PLIST_DOCTYPE);
        self.space();
        if !self.optional(r#"<plist version="1.0">"#) {
            self.tag("<plist>")?;
        }
        self.tag("<dict>")?;
        self.tag("<key>")?;
        if self.text()? != "Partitions" {
            return None;
        }
        self.tag("</key>")?;
        let mut partitions = Vec::new();
        if !self.optional("<array/>") {
            self.tag("<array>")?;
            self.space();
            while self.optional("<string>") {
                partitions.push(self.text()?.to_string());
                self.tag("</string>")?;
                self.space();
            }
            self.tag("</array>")?;
        }
        self.tag("</dict>")?;
        self.tag("</plist>")?;
        self.space();
        self.rest.is_empty().then_some(partitions)
    }

    /// Skip XML whitespace.
    fn space(&mut self) {
        self.rest = self.rest.trim_start_matches([' ', '\t', '\n', '\r']);
    }

    /// Take `exact` when the input starts with it.
    fn optional(&mut self, exact: &str) -> bool {
        match self.rest.strip_prefix(exact) {
            Some(rest) => {
                self.rest = rest;
                true
            }
            None => false,
        }
    }

    /// Whitespace, then `exact`.
    fn tag(&mut self, exact: &str) -> Option<()> {
        self.space();
        self.optional(exact).then_some(())
    }

    /// Character data up to the next tag: no markup, references or control
    /// characters in it.
    fn text(&mut self) -> Option<&str> {
        let end = self.rest.find('<')?;
        let (text, rest) = self.rest.split_at(end);
        if text.contains(['>', '&']) || text.chars().any(char::is_control) {
            return None;
        }
        self.rest = rest;
        Some(text)
    }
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

    pub fn open(dir: &Path, instance: Option<&str>) -> Self {
        let name = match instance {
            None => "seal.key".to_string(),
            Some(name) => format!("seal-{name}.key"),
        };
        Self {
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
        let mut lock_name = self.path.file_name()?.to_os_string();
        lock_name.push(".lock");
        let _lock = match crate::part::lock_file(
            &self.path.with_file_name(lock_name),
            crate::part::Lock::Exclusive,
        ) {
            Ok(lock) => lock,
            Err(error) => {
                tracing::warn!("seal: {} lock: {error}", self.path.display());
                return None;
            }
        };
        let (mut state, made) = match fs_err::read(&self.path) {
            Ok(text) => {
                if let Some(state) = KeyState::from_json(&text) {
                    (state, false)
                } else {
                    tracing::warn!(
                        "seal: {} can't be read; a new key voids every seal",
                        self.path.display()
                    );
                    (KeyState::fresh()?, true)
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => (KeyState::fresh()?, true),
            Err(e) => {
                tracing::warn!("seal: {}: {e}", self.path.display());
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
    fn temp(&self) -> Option<(PathBuf, fs_err::File)> {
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
            let mut opts = fs_err::OpenOptions::new();
            opts.write(true).create_new(true);
            #[cfg(unix)]
            {
                use fs_err::os::unix::fs::OpenOptionsExt;
                opts.mode(0o600);
            }
            match opts.open(&temp) {
                Ok(file) => return Some((temp, file)),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(e) => {
                    tracing::warn!("seal: temp {}: {e}", temp.display());
                    return None;
                }
            }
        }
        tracing::warn!("seal: no free temp name beside {}", self.path.display());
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
            .and_then(|()| {
                // Close the handle before replacing the target so Windows does not reject the rename.
                drop(file);
                fs_err::rename(&temp, &self.path)
            })
            .and_then(|()| {
                crate::part::sync_dir(self.path.parent().unwrap_or_else(|| Path::new(".")))
            });
        if let Err(e) = written {
            tracing::warn!("seal: write {}: {e}", self.path.display());
            if let Err(e) = fs_err::remove_file(&temp) {
                tracing::warn!("seal: remove {}: {e}", temp.display());
            }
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
        hex::encode(text)
    }

    fn plist(strings: &[&str]) -> String {
        let items: String = strings
            .iter()
            .map(|s| ["\t\t<string>", s, "</string>\n"].concat())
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
        // The exact description macOS 26 stores for an item a Developer ID
        // build made (seal smoke test, 2026-12-08).
        let stored = concat!(
            "3c3f786d6c2076657273696f6e3d22312e302220656e636f64696e673d225554",
            "462d38223f3e0a3c21444f435459504520706c697374205055424c494320222d",
            "2f2f4170706c652f2f44544420504c49535420312e302f2f454e222022687474",
            "703a2f2f7777772e6170706c652e636f6d2f445444732f50726f70657274794c",
            "6973742d312e302e647464223e0a3c706c6973742076657273696f6e3d22312e",
            "30223e0a3c646963743e0a093c6b65793e506172746974696f6e733c2f6b6579",
            "3e0a093c61727261793e0a09093c737472696e673e7465616d69643a35394157",
            "3650575237333c2f737472696e673e0a093c2f61727261793e0a3c2f64696374",
            "3e0a3c2f706c6973743e0a",
        );
        assert_eq!(
            acl_partitions(stored),
            Some(vec!["teamid:59AW6PWR73".to_string()])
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
    fn partitions_reject_any_other_plist_shape() {
        let team = "<string>teamid:59AW6PWR73</string>";
        let wrap = |body: &str| format!("<plist version=\"1.0\"><dict>{body}</dict></plist>");
        let good = wrap(&format!("<key>Partitions</key><array>{team}</array>"));
        assert_eq!(
            acl_partitions(&hex(&good)),
            Some(vec!["teamid:59AW6PWR73".to_string()])
        );
        for bad in [
            // Comments, CDATA, references and processing instructions.
            wrap(&format!(
                "<key>Partitions</key><array><!-- x -->{team}</array>"
            )),
            wrap(&format!(
                "<!-- <key>Partitions</key><array>{team}</array> -->"
            )),
            wrap(
                "<key>Partitions</key><array><string><![CDATA[teamid:59AW6PWR73]]></string></array>",
            ),
            wrap("<key>Partitions</key><array><string>teamid:59AW6PWR73&#x0;</string></array>"),
            wrap("<key>Partitions</key><array><string>teamid:&amp;59AW6PWR73</string></array>"),
            wrap("<key>Part&#105;tions</key><array><string>teamid:59AW6PWR73</string></array>"),
            wrap(&format!(
                "<?pi x?><key>Partitions</key><array>{team}</array>"
            )),
            // Other keys, nesting and other value types.
            wrap(&format!("<key>Other</key><array>{team}</array>")),
            wrap(&format!(
                "<key>Partitions</key><array>{team}</array><key>Partitions</key><array/>"
            )),
            wrap(&format!(
                "<key>Other</key><string>x</string><key>Partitions</key><array>{team}</array>"
            )),
            wrap(&format!(
                "<key>Partitions</key><array><array>{team}</array></array>"
            )),
            wrap(&format!(
                "<key>Partitions</key><array><dict><key>Partitions</key><array>{team}</array></dict></array>"
            )),
            wrap("<key>Partitions</key><string>teamid:59AW6PWR73</string>"),
            wrap(&format!(
                "<key>Partitions</key><array>{team}<integer>1</integer></array>"
            )),
            wrap(&format!("<key>Partitions</key><array>{team}text</array>")),
            wrap(&format!("<key> Partitions</key><array>{team}</array>")),
            // Attributes, other roots and anything after the end.
            format!(
                "<plist version=\"1.0\"><dict x=\"1\"><key>Partitions</key><array>{team}</array></dict></plist>"
            ),
            format!(
                "<plist version=\"2.0\"><dict><key>Partitions</key><array>{team}</array></dict></plist>"
            ),
            format!("<dict><key>Partitions</key><array>{team}</array></dict>"),
            format!("{good}<plist><dict><key>Partitions</key><array/></dict></plist>"),
            format!("{good}x"),
            format!("x{good}"),
            // Unclosed or mismatched tags and markup in text.
            wrap(&format!("<key>Partitions</key><array>{team}")),
            wrap("<key>Partitions</key><array><string>teamid:59AW6PWR73</array>"),
            wrap("<key>Partitions</key><array><string>teamid:59AW6PWR73></string></array>"),
            wrap("<key>Partitions</key><array><string>teamid:59AW6PWR73\u{1}</string></array>"),
            // A doctype other than Apple's, which could declare entities.
            format!("<!DOCTYPE plist [<!ENTITY t \"teamid:59AW6PWR73\">]>{good}"),
            format!("<?xml version=\"1.0\" encoding=\"UTF-16\"?>{good}"),
        ] {
            assert_eq!(acl_partitions(&hex(&bad)), None, "{bad}");
            assert_eq!(acl_partitions(&bad), None, "{bad}");
        }
        // Hex that isn't UTF-8, or hex with text around it.
        assert_eq!(acl_partitions("ff"), None);
        assert_eq!(acl_partitions(&format!("{}zz", hex(&good))), None);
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

    /// Saved keys and seals outlive the crates that made them.
    #[test]
    fn a_saved_key_and_seal_keep_their_bytes() {
        let saved = br#"{"k":"AAECAwQFBgcICQoLDA0ODxAREhMUFRYXGBkaGxwdHh8=","seq":{}}"#;
        let mut state = KeyState::from_json(saved).unwrap();
        let seal = state.seal(1, "default/autonomy", b"payload");
        assert_eq!(
            hex::encode(seal),
            concat!(
                "01",
                "0000000000000001",
                "1543045143acc7b3f08da46c29ba7ff46c68a822f5b06701f580cdc8eacc899f"
            )
        );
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
        let mut bumped = seal;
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
