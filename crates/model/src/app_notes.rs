//! App Notes (ADR 0037): what agents learned about operating one Mac app,
//! kept per bundle id so the next session starts with the workflow that
//! worked instead of rediscovering it with blind clicks.
//!
//! The rules, one test each below:
//! 1. A bundle id is trimmed, non-empty, at most 255 bytes of ASCII
//!    letters, digits, `.`, `-` and `_`; its case is kept, and lookups
//!    ignore it.
//! 2. A note is at most `NOTE_MAX_BYTES` of UTF-8 after trimming, and at
//!    most `MAX_APPS` apps hold a learned note.
//! 3. A built-in note shows until a learned note replaces it or someone
//!    deletes it; a deleted built-in note stays deleted until reset.
//! 4. Append adds only lines the note doesn't have yet, and fails whole
//!    when the result would pass the size limit.
//! 5. Text that looks like a credential is refused: notes hold UI tips,
//!    never secrets, personal data or message contents.
//! 6. Every built-in note fits the limit and passes the credential check.

use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// The most UTF-8 bytes one app's note holds.
pub const NOTE_MAX_BYTES: usize = 2048;
/// The most apps with a learned note.
pub const MAX_APPS: usize = 64;
/// The longest bundle id accepted.
pub const BUNDLE_ID_MAX_BYTES: usize = 255;

/// Where the note an app shows came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// Shipped with Agent Screen and checked on the app.
    BuiltIn,
    /// Written by an agent or the user.
    Learned,
}

impl Source {
    pub fn as_str(self) -> &'static str {
        match self {
            Source::BuiltIn => "builtIn",
            Source::Learned => "learned",
        }
    }
}

/// One app's note as it shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppNote {
    pub bundle_id: String,
    pub text: String,
    pub source: Source,
}

impl AppNote {
    pub fn to_json(&self) -> Value {
        json!({
            "bundleId": self.bundle_id,
            "note": self.text,
            "source": self.source.as_str(),
            "bytes": self.text.len(),
        })
    }
}

/// Why a note or a bundle id was refused. The text goes to agents.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteError {
    EmptyBundleId,
    BundleIdTooLong,
    BadBundleId,
    EmptyNote,
    TooLong { bytes: usize },
    TooManyApps,
    Credential(&'static str),
}

impl fmt::Display for NoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NoteError::EmptyBundleId => write!(f, "bundle_id is required"),
            NoteError::BundleIdTooLong => {
                write!(f, "bundle_id must be at most {BUNDLE_ID_MAX_BYTES} bytes")
            }
            NoteError::BadBundleId => write!(
                f,
                "bundle_id must be a macOS bundle identifier such as com.apple.Safari: letters, digits, '.', '-' and '_'"
            ),
            NoteError::EmptyNote => write!(f, "note is required and must not be blank"),
            NoteError::TooLong { bytes } => write!(
                f,
                "the note would be {bytes} bytes, over the {NOTE_MAX_BYTES}-byte limit per app; call app_notes with action set and a shorter note that keeps what still matters"
            ),
            NoteError::TooManyApps => write!(
                f,
                "app notes are kept for at most {MAX_APPS} apps; delete one you no longer need first"
            ),
            NoteError::Credential(kind) => write!(
                f,
                "the note looks like it holds a credential ({kind}). App notes keep UI behavior, shortcuts and workarounds only: never credentials, personal data or message contents"
            ),
        }
    }
}

impl std::error::Error for NoteError {}

/// The bundle id `raw` names, trimmed (rule 1).
pub fn bundle_id(raw: &str) -> Result<String, NoteError> {
    let id = raw.trim();
    if id.is_empty() {
        return Err(NoteError::EmptyBundleId);
    }
    if id.len() > BUNDLE_ID_MAX_BYTES {
        return Err(NoteError::BundleIdTooLong);
    }
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return Err(NoteError::BadBundleId);
    }
    Ok(id.to_string())
}

/// `raw` trimmed, when it may be kept as a note (rules 2 and 5).
pub fn note_text(raw: &str) -> Result<String, NoteError> {
    let text = raw.trim();
    if text.is_empty() {
        return Err(NoteError::EmptyNote);
    }
    if text.len() > NOTE_MAX_BYTES {
        return Err(NoteError::TooLong { bytes: text.len() });
    }
    if let Some(kind) = credential(text) {
        return Err(NoteError::Credential(kind));
    }
    Ok(text.to_string())
}

/// What kind of credential `text` seems to hold (rule 5). A light check
/// for the common shapes, not a scanner: the tool's description and ADR
/// 0037 carry the rule itself.
pub fn credential(text: &str) -> Option<&'static str> {
    if text.contains("-----BEGIN") && text.contains("PRIVATE KEY") {
        return Some("a private key");
    }
    let tokens: &[(&str, usize, &str)] = &[
        ("ghp_", 20, "a GitHub token"),
        ("gho_", 20, "a GitHub token"),
        ("ghs_", 20, "a GitHub token"),
        ("github_pat_", 20, "a GitHub token"),
        ("sk-", 20, "an API key"),
        ("xoxb-", 10, "a Slack token"),
        ("xoxp-", 10, "a Slack token"),
        ("AKIA", 16, "an AWS access key"),
        ("Bearer ", 20, "a bearer token"),
    ];
    for &(prefix, min, kind) in tokens {
        let mut rest = text;
        while let Some(at) = rest.find(prefix) {
            let after = &rest[at + prefix.len()..];
            let run = after
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
                .count();
            // A prefix inside a word, as "task-" or "risk-", is not one.
            let starts_word = rest[..at]
                .chars()
                .next_back()
                .is_none_or(|c| !c.is_ascii_alphanumeric());
            if starts_word && run >= min {
                return Some(kind);
            }
            rest = &rest[at + prefix.len()..];
        }
    }
    let lower = text.to_ascii_lowercase();
    for key in [
        "password", "passwd", "passcode", "token", "secret", "api_key", "apikey",
    ] {
        let mut rest = lower.as_str();
        while let Some(at) = rest.find(key) {
            let after = rest[at + key.len()..].trim_start_matches(['"', '\'']);
            if let Some(value) = after.strip_prefix(['=', ':']) {
                let value = value.strip_prefix(' ').unwrap_or(value);
                let value = value.trim_start_matches(['"', '\'']);
                let run = value
                    .chars()
                    .take_while(|c| !c.is_whitespace() && !matches!(c, '"' | '\'' | ',' | ')'))
                    .count();
                if run >= 6 && !value.starts_with(['<', '{', '[', '.']) {
                    return Some("a password or token");
                }
            }
            rest = &rest[at + key.len()..];
        }
    }
    None
}

/// The notes Agent Screen ships, checked on each app (rule 6).
pub const BUILT_IN: &[(&str, &str)] = &[
    (
        "com.tencent.xinWeChat",
        "WeChat 4.x (Qt):
- Accessibility exposes only the outer window: get_window_state lists no inner controls, so work from screenshots and don't spend turns expanding the tree.
- If the left chat sidebar is collapsed and the search bar is hidden, widen it first with left_click_drag on the sidebar divider, rightwards, instead of clicking blindly.
- Switch chats: click the search field, computer type the contact name, wait about 0.8 s, then click the matching result. Command+F in the background without focus is unreliable; avoid real_input in unattended tasks.
- Send a message: click the message box at the bottom, computer type the text, check it in a screenshot, then press Return (or click the green Send button at the bottom right).",
    ),
    (
        "com.tencent.WeWorkMac",
        "WeCom (AppKit):
- Accessibility exposes a rich tree: get_window_state with max_depth 4 lists the chat rows and the search textfield; max_depth 2 shows the chat textarea at the bottom without truncation.
- In the background, computer left_click and act_on_element click on chat-list NSTableView rows do not switch chats while WeCom is unfocused.
- Switch chats: if the target row is visible in the left chat list and autonomy permits, computer left_click with real_input: true switches reliably. Background search via act_on_element focus + set_value on the search textfield only opens the results dropdown when focus freshly enters an unfocused field with a changed value (it does not open if the field is already focused with stale text); verify the dropdown opened in a screenshot before pressing Return.
- Send a message: find the chat textarea with get_window_state (max_depth 2, image false), act_on_element insert_text, read_text to check it, focus, then computer key Return.",
    ),
];

fn built_in(id: &str) -> Option<(&'static str, &'static str)> {
    BUILT_IN
        .iter()
        .copied()
        .find(|(key, _)| key.eq_ignore_ascii_case(id))
}

/// Every app's learned note, and the built-in notes deleted.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AppNotes {
    learned: BTreeMap<String, String>,
    /// Built-in notes someone deleted, by their built-in bundle id.
    dismissed: BTreeSet<String>,
}

impl AppNotes {
    fn learned_key(&self, id: &str) -> Option<String> {
        self.learned
            .keys()
            .find(|key| key.eq_ignore_ascii_case(id))
            .cloned()
    }

    fn is_dismissed(&self, id: &str) -> bool {
        self.dismissed.iter().any(|d| d.eq_ignore_ascii_case(id))
    }

    /// The note app `id` shows: its learned note, else its built-in one
    /// unless deleted (rule 3).
    pub fn get(&self, id: &str) -> Option<AppNote> {
        let id = bundle_id(id).ok()?;
        if let Some(key) = self.learned_key(&id) {
            return Some(AppNote {
                text: self.learned[&key].clone(),
                bundle_id: key,
                source: Source::Learned,
            });
        }
        let (key, text) = built_in(&id)?;
        (!self.is_dismissed(key)).then(|| AppNote {
            bundle_id: key.to_string(),
            text: text.to_string(),
            source: Source::BuiltIn,
        })
    }

    /// Replace app `id`'s note with `text`.
    pub fn set(&mut self, id: &str, text: &str) -> Result<AppNote, NoteError> {
        let id = bundle_id(id)?;
        let text = note_text(text)?;
        let key = match self.learned_key(&id) {
            Some(key) => key,
            None if self.learned.len() >= MAX_APPS => return Err(NoteError::TooManyApps),
            None => built_in(&id).map_or(id, |(key, _)| key.to_string()),
        };
        self.learned.insert(key.clone(), text.clone());
        Ok(AppNote {
            bundle_id: key,
            text,
            source: Source::Learned,
        })
    }

    /// Add the lines of `text` that app `id`'s note lacks, after the note
    /// it shows (rule 4). The note, and whether it changed.
    pub fn append(&mut self, id: &str, text: &str) -> Result<(AppNote, bool), NoteError> {
        let id = bundle_id(id)?;
        let added = note_text(text)?;
        let current = self.get(&id);
        let mut lines: Vec<String> = current
            .as_ref()
            .map(|n| n.text.lines().map(str::to_string).collect())
            .unwrap_or_default();
        let mut changed = false;
        for line in added
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
        {
            if !lines.iter().any(|l| l.trim() == line.trim()) {
                lines.push(line.to_string());
                changed = true;
            }
        }
        if !changed && let Some(current) = current {
            return Ok((current, false));
        }
        let joined = lines.join("\n");
        if joined.trim().len() > NOTE_MAX_BYTES {
            return Err(NoteError::TooLong {
                bytes: joined.trim().len(),
            });
        }
        self.set(&id, &joined).map(|note| (note, true))
    }

    /// Delete app `id`'s note: its learned note, and its built-in note
    /// until reset. Whether a note showed.
    pub fn delete(&mut self, id: &str) -> bool {
        let Ok(id) = bundle_id(id) else {
            return false;
        };
        let shown = self.get(&id).is_some();
        if let Some(key) = self.learned_key(&id) {
            self.learned.remove(&key);
        }
        if let Some((key, _)) = built_in(&id) {
            self.dismissed.insert(key.to_string());
        }
        shown
    }

    /// Back to what Agent Screen ships for app `id`: no learned note, its
    /// built-in note if it has one. Whether anything changed.
    pub fn reset(&mut self, id: &str) -> bool {
        let Ok(id) = bundle_id(id) else {
            return false;
        };
        let mut changed = false;
        if let Some(key) = self.learned_key(&id) {
            self.learned.remove(&key);
            changed = true;
        }
        let before = self.dismissed.len();
        self.dismissed.retain(|d| !d.eq_ignore_ascii_case(&id));
        changed || self.dismissed.len() != before
    }

    /// Delete every learned note; deleted built-in notes stay deleted.
    /// How many there were.
    pub fn clear_learned(&mut self) -> usize {
        let count = self.learned.len();
        self.learned.clear();
        count
    }

    /// Every built-in note back, replacing learned notes of those apps;
    /// other apps' learned notes stay. Whether anything changed.
    pub fn restore_built_in(&mut self) -> bool {
        let mut changed = !self.dismissed.is_empty();
        self.dismissed.clear();
        for (key, _) in BUILT_IN {
            if let Some(learned) = self.learned_key(key) {
                self.learned.remove(&learned);
                changed = true;
            }
        }
        changed
    }

    /// Back to what Agent Screen ships for every app.
    pub fn reset_all(&mut self) {
        self.learned.clear();
        self.dismissed.clear();
    }

    /// Every note that shows, by bundle id.
    pub fn list(&self) -> Vec<AppNote> {
        let mut ids: Vec<String> = self.learned.keys().cloned().collect();
        for (key, _) in BUILT_IN {
            if self.learned_key(key).is_none() {
                ids.push(key.to_string());
            }
        }
        ids.sort_by_key(|id| id.to_ascii_lowercase());
        ids.iter().filter_map(|id| self.get(id)).collect()
    }

    /// How many apps hold a learned note.
    pub fn learned_count(&self) -> usize {
        self.learned.len()
    }

    /// Whether any built-in note is deleted.
    pub fn any_dismissed(&self) -> bool {
        !self.dismissed.is_empty()
    }

    pub fn to_json(&self) -> Value {
        json!({
            "v": 1,
            "notes": self.learned,
            "dismissed": self.dismissed,
        })
    }

    /// The notes `value` holds. Entries that break the rules are dropped,
    /// so a hand edit can't smuggle in an oversized note or a credential.
    pub fn from_json(value: &Value) -> Option<AppNotes> {
        let mut notes = AppNotes::default();
        for (id, text) in value.get("notes")?.as_object()? {
            let (Ok(id), Some(Ok(text))) = (bundle_id(id), text.as_str().map(note_text)) else {
                continue;
            };
            if notes.learned.len() < MAX_APPS && notes.learned_key(&id).is_none() {
                notes.learned.insert(id, text);
            }
        }
        for id in value
            .get("dismissed")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if let Some((key, _)) = built_in(id) {
                notes.dismissed.insert(key.to_string());
            }
        }
        Some(notes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WECHAT: &str = "com.tencent.xinWeChat";
    const WECOM: &str = "com.tencent.WeWorkMac";

    #[test]
    fn rule_1_bundle_ids_are_trimmed_checked_and_matched_without_case() {
        assert_eq!(
            bundle_id("  com.apple.Safari \n").unwrap(),
            "com.apple.Safari"
        );
        assert_eq!(bundle_id("   "), Err(NoteError::EmptyBundleId));
        assert_eq!(bundle_id("com apple"), Err(NoteError::BadBundleId));
        assert_eq!(bundle_id("com/apple"), Err(NoteError::BadBundleId));
        assert_eq!(bundle_id("com.例子"), Err(NoteError::BadBundleId));
        assert_eq!(
            bundle_id(&"a".repeat(BUNDLE_ID_MAX_BYTES + 1)),
            Err(NoteError::BundleIdTooLong)
        );
        assert!(bundle_id(&"a".repeat(BUNDLE_ID_MAX_BYTES)).is_ok());
        assert!(bundle_id("org.example.My_App-2").is_ok());

        let mut notes = AppNotes::default();
        notes.set("com.Example.App", "Use the toolbar.").unwrap();
        let got = notes.get("com.example.app").unwrap();
        assert_eq!(got.bundle_id, "com.Example.App");
        // A second set in another case keeps the first key.
        notes.set("COM.EXAMPLE.APP", "Use the menu.").unwrap();
        assert_eq!(notes.list().len(), BUILT_IN.len() + 1);
        assert_eq!(notes.get("com.example.app").unwrap().text, "Use the menu.");
        // The built-in note's id keeps its own case.
        assert_eq!(
            notes.get("COM.TENCENT.XINWECHAT").unwrap().bundle_id,
            WECHAT
        );
    }

    #[test]
    fn rule_2_notes_have_a_size_limit_and_apps_a_count_limit() {
        let mut notes = AppNotes::default();
        assert_eq!(notes.set("a.b", "  \n "), Err(NoteError::EmptyNote));
        let exact = "x".repeat(NOTE_MAX_BYTES);
        assert!(notes.set("a.b", &format!("  {exact}  ")).is_ok());
        assert_eq!(
            notes.set("a.b", &format!("{exact}y")),
            Err(NoteError::TooLong {
                bytes: NOTE_MAX_BYTES + 1
            })
        );
        // Multi-byte text counts bytes, not characters.
        let wide = "界".repeat(NOTE_MAX_BYTES / 3 + 1);
        assert!(matches!(
            notes.set("a.b", &wide),
            Err(NoteError::TooLong { .. })
        ));
        let mut notes = AppNotes::default();
        for i in 0..MAX_APPS {
            notes.set(&format!("app.n{i}"), "tip").unwrap();
        }
        assert_eq!(notes.set("app.more", "tip"), Err(NoteError::TooManyApps));
        // Replacing one that is there still works.
        assert!(notes.set("app.n3", "new tip").is_ok());
        assert_eq!(notes.learned_count(), MAX_APPS);
    }

    #[test]
    fn rule_3_built_in_notes_show_until_replaced_or_deleted_and_reset_restores_them() {
        let mut notes = AppNotes::default();
        let seeded = notes.get(WECOM).unwrap();
        assert_eq!(seeded.source, Source::BuiltIn);
        assert!(seeded.text.contains("set_value"));

        notes.set(WECOM, "Learned tip.").unwrap();
        let learned = notes.get(WECOM).unwrap();
        assert_eq!(
            (learned.source, learned.text.as_str()),
            (Source::Learned, "Learned tip.")
        );

        // Deleting the learned note deletes the built-in one too, and it
        // stays deleted, also in a round trip.
        assert!(notes.delete(WECOM));
        assert_eq!(notes.get(WECOM), None);
        let reread = AppNotes::from_json(&notes.to_json()).unwrap();
        assert_eq!(reread.get(WECOM), None);
        assert!(!notes.delete(WECOM));

        // Setting again shows the learned note; reset brings the built-in.
        notes.set(WECOM, "Again.").unwrap();
        assert!(notes.reset(WECOM));
        assert_eq!(notes.get(WECOM).unwrap().source, Source::BuiltIn);
        assert!(!notes.reset(WECOM));

        // Clearing learned notes keeps deleted built-in notes deleted;
        // reset_all brings them back.
        notes.delete(WECHAT);
        notes.set("a.b", "tip").unwrap();
        assert_eq!(notes.clear_learned(), 1);
        assert_eq!(notes.get(WECHAT), None);
        assert!(notes.any_dismissed());
        notes.reset_all();
        assert_eq!(notes.get(WECHAT).unwrap().source, Source::BuiltIn);
        assert_eq!(notes, AppNotes::default());

        // Restoring built-in notes keeps other apps' learned notes.
        notes.set(WECOM, "Learned.").unwrap();
        notes.delete(WECHAT);
        notes.set("a.b", "tip").unwrap();
        assert!(notes.restore_built_in());
        assert_eq!(notes.get(WECOM).unwrap().source, Source::BuiltIn);
        assert_eq!(notes.get(WECHAT).unwrap().source, Source::BuiltIn);
        assert_eq!(notes.get("a.b").unwrap().text, "tip");
        assert!(!notes.restore_built_in());
        notes.reset_all();

        // A plain app has nothing to delete or reset.
        assert!(!notes.delete("a.b"));
        assert!(!notes.reset("a.b"));
        assert_eq!(notes.get("bad id"), None);
    }

    #[test]
    fn rule_4_append_adds_new_lines_only_and_fails_whole_past_the_limit() {
        let mut notes = AppNotes::default();
        let (note, changed) = notes
            .append("a.b", "- Cmd+L focuses the address bar.")
            .unwrap();
        assert!(changed);
        assert_eq!(note.text, "- Cmd+L focuses the address bar.");
        let (note, changed) = notes
            .append(
                "a.b",
                "- Cmd+L focuses the address bar.\n- Cmd+T opens a tab.\n",
            )
            .unwrap();
        assert!(changed);
        assert_eq!(
            note.text,
            "- Cmd+L focuses the address bar.\n- Cmd+T opens a tab."
        );
        let (_, changed) = notes.append("a.b", "  - Cmd+T opens a tab.  ").unwrap();
        assert!(!changed);

        // Appending to a built-in note keeps it and makes it learned.
        let (note, _) = notes.append(WECHAT, "- Extra tip.").unwrap();
        assert_eq!(note.source, Source::Learned);
        assert!(note.text.starts_with("WeChat 4.x") && note.text.ends_with("- Extra tip."));

        let mut notes = AppNotes::default();
        notes.set("a.b", &"x".repeat(NOTE_MAX_BYTES - 5)).unwrap();
        let error = notes.append("a.b", "more text").unwrap_err();
        assert!(matches!(error, NoteError::TooLong { bytes } if bytes > NOTE_MAX_BYTES));
        assert!(error.to_string().contains("action set"));
        assert_eq!(notes.get("a.b").unwrap().text.len(), NOTE_MAX_BYTES - 5);
    }

    #[test]
    fn rule_5_credentials_are_refused_and_ui_tips_are_not() {
        for secret in [
            "token ghp_abcdefghijklmnopqrstuvwxyz0123",
            "key sk-abcdefghijklmnopqrstuvwx",
            "AKIAABCDEFGHIJKLMNOP",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----",
            "login with password=hunter22!",
            "Password: Tr0ub4dor&3",
            "api_key=\"0123456789abcdef\"",
            "Authorization: Bearer abcdefghijklmnopqrstuvwxyz",
            "xoxb-1234567890-abcdef",
        ] {
            let error = AppNotes::default().set("a.b", secret).unwrap_err();
            assert!(matches!(error, NoteError::Credential(_)), "{secret}");
            assert!(error.to_string().contains("never credentials"), "{secret}");
        }
        for tip in [
            "The password field is below the user name; click it, then request_help.",
            "Password: ask the user with request_help.",
            "token=<from the user>",
            "Use the task-list view; risk-free to press Escape.",
            "Press Cmd+K, then type the channel name.",
            "act_on_element set_value with value=\"Name\"",
        ] {
            assert_eq!(credential(tip), None, "{tip}");
        }
    }

    #[test]
    fn rule_6_built_in_notes_fit_and_pass_the_check() {
        for (id, text) in BUILT_IN {
            assert_eq!(bundle_id(id).as_deref(), Ok(*id));
            assert_eq!(note_text(text).as_deref(), Ok(*text), "{id}");
            assert!(text.is_ascii(), "{id}: agent text is English");
        }
    }

    #[test]
    fn json_round_trips_and_drops_entries_that_break_the_rules() {
        let mut notes = AppNotes::default();
        notes
            .set("com.apple.Safari", "Cmd+L for the address bar.")
            .unwrap();
        notes.delete(WECHAT);
        let value = notes.to_json();
        assert_eq!(AppNotes::from_json(&value), Some(notes.clone()));

        let hand_edited = json!({
            "v": 1,
            "notes": {
                "com.apple.Safari": "Cmd+L for the address bar.",
                "bad id": "x",
                "a.big": "y".repeat(NOTE_MAX_BYTES + 1),
                "a.secret": "password=hunter22!",
                "a.number": 3
            },
            "dismissed": [WECHAT, "not.built.in"]
        });
        assert_eq!(AppNotes::from_json(&hand_edited), Some(notes));
        assert_eq!(AppNotes::from_json(&json!([])), None);
        let listed: Vec<_> = AppNotes::default()
            .list()
            .into_iter()
            .map(|n| n.bundle_id)
            .collect();
        assert_eq!(listed, [WECOM, WECHAT]);
        assert_eq!(
            AppNotes::default().get(WECHAT).unwrap().to_json()["source"],
            "builtIn"
        );
    }
}
