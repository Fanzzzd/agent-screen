use serde_json::{Map, Value, json};

// MARK: Redaction

/// What a removed piece of text becomes.
pub const TITLE: &str = "[window title]";
pub const PRIVATE: &str = "[private]";
pub const TEXT: &str = "[text]";
pub const LINK: &str = "[link]";
pub const PATH: &str = "[path]";
pub const EMAIL: &str = "[email]";
pub const DATA: &str = "[data]";
pub const REMOVED: &str = "[removed]";
pub const HOST: &str = "[host]";
pub const FILE: &str = "[file]";
pub const SECRET: &str = "[secret]";

/// Words quoted text may keep: Agent Screen's own error codes, tool
/// actions and argument names. The caller adds the tool names.
const VOCABULARY: &[&str] = &[
    "invalid",
    "failed",
    "not_found",
    "unavailable",
    "takeover",
    "locked",
    "ended",
    "timeout",
    "input_pending",
    "unsupported",
    "refused",
    "screenshot",
    "left_click",
    "right_click",
    "middle_click",
    "double_click",
    "triple_click",
    "mouse_move",
    "left_click_drag",
    "left_mouse_down",
    "left_mouse_up",
    "scroll",
    "type",
    "key",
    "hold_key",
    "cursor_position",
    "zoom",
    "wait",
    "display_id",
    "window_id",
    "real_input",
    "via_input_method",
    "preview_url",
];

/// Argument keys whose short, plain values a report keeps. Every other
/// value is removed, so `text`, `title`, `url`, `path` and the user's
/// words never leave the Mac.
const KEEP_KEYS: &[&str] = &[
    "display_id",
    "window_id",
    "action",
    "coordinate",
    "start_coordinate",
    "region",
    "scroll_direction",
    "scroll_amount",
    "duration",
    "real_input",
    "via_input_method",
    "new",
    "width",
    "height",
    "x",
    "y",
    "max_depth",
    "timeout",
    "strays",
    "disposition",
    "withdraw",
    "role",
    "mode",
    "scope",
    "index",
    "request_id",
];

/// Removes the user's data from what an agent wrote.
pub struct Redactor {
    /// Text the app knows is the user's, longest first, with its marker:
    /// window titles on the session's displays, and the Display Label's
    /// task title, the project folder and the account name.
    secrets: Vec<(String, &'static str)>,
    /// The user's name, a word at a time, lowercase: matched as whole
    /// words in any case.
    names: Vec<String>,
    /// Words quoted text may keep, on top of `VOCABULARY`.
    words: Vec<String>,
}

impl Redactor {
    /// `titles` are window titles; `words` are the tool names quoted text
    /// may keep.
    pub fn new(
        titles: impl IntoIterator<Item = String>,
        words: impl IntoIterator<Item = String>,
    ) -> Self {
        Self {
            secrets: Vec::new(),
            names: Vec::new(),
            words: words.into_iter().collect(),
        }
        .with(titles, TITLE)
    }

    /// The user's full name: the whole name, each Latin word of three
    /// letters or more as a word of its own, and each Chinese, Japanese or
    /// Korean word of two characters or more wherever it appears, since
    /// that prose has no spaces: "张伟" in "我和张伟一起".
    pub fn with_name(mut self, name: &str) -> Self {
        let words: Vec<&str> = name
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect();
        self.names.extend(
            words
                .iter()
                .filter(|w| !w.chars().any(cjk) && w.chars().count() >= 3)
                .map(|w| w.to_lowercase()),
        );
        let cjk_words = words
            .iter()
            .filter(|w| w.chars().all(cjk))
            .map(|w| w.to_string());
        self.with(std::iter::once(name.to_string()).chain(cjk_words), PRIVATE)
    }

    /// Other text that is the user's: a task title, a folder, a name.
    pub fn with_private(self, private: impl IntoIterator<Item = String>) -> Self {
        self.with(private, PRIVATE)
    }

    fn with(mut self, secrets: impl IntoIterator<Item = String>, marker: &'static str) -> Self {
        self.secrets.extend(
            secrets
                .into_iter()
                .map(|s| s.trim().to_string())
                // Two Chinese characters make a name; two letters don't.
                .filter(|s| {
                    let n = s.chars().count();
                    n >= 3 || n == 2 && s.chars().all(cjk)
                })
                .map(|s| (s, marker)),
        );
        self.secrets
            .sort_by_key(|(s, _)| std::cmp::Reverse(s.len()));
        self.secrets.dedup_by(|a, b| a.0 == b.0);
        self
    }

    pub(super) fn known_word(&self, word: &str) -> bool {
        VOCABULARY.contains(&word)
            || self.words.iter().any(|w| w == word)
            || [
                TITLE, PRIVATE, TEXT, LINK, PATH, EMAIL, DATA, REMOVED, HOST, FILE, SECRET,
            ]
            .contains(&word)
    }

    /// Free text from the agent or a log line, with the user's data
    /// replaced by markers.
    pub fn text(&self, input: &str) -> String {
        // Paths and links first: a secret inside one, such as the project
        // folder in a path, would split it at the marker's space.
        let mut out = tokens(input);
        for (secret, marker) in &self.secrets {
            out = out.replace(secret.as_str(), marker);
        }
        let out = self.name_words(&out);
        let out = self.quotes(&out);
        // Markers stay readable when an agent quoted one.
        out.replace(&format!("\"{TITLE}\""), TITLE)
            .replace(&format!("\"{PRIVATE}\""), PRIVATE)
    }

    /// The user's name, word by word, in any case: "alice", "Alice's" and
    /// "Alice说". A Chinese character ends a Latin word.
    fn name_words(&self, input: &str) -> String {
        if self.names.is_empty() {
            return input.to_string();
        }
        let mut out = String::with_capacity(input.len());
        let mut word = String::new();
        let push = |word: &mut String, out: &mut String| {
            if self.names.contains(&word.to_lowercase()) {
                out.push_str(PRIVATE);
            } else {
                out.push_str(word);
            }
            word.clear();
        };
        for c in input.chars() {
            if c.is_alphanumeric() && !cjk(c) {
                word.push(c);
            } else {
                push(&mut word, &mut out);
                out.push(c);
            }
        }
        push(&mut word, &mut out);
        out
    }

    /// Quoted text, which is how agents write what they typed or what a
    /// window said: kept only when it is one of Agent Screen's own words.
    fn quotes(&self, input: &str) -> String {
        let chars: Vec<char> = input.chars().collect();
        let mut out = String::with_capacity(input.len());
        let mut i = 0;
        while i < chars.len() {
            let c = chars[i];
            let close = match c {
                '"' => Some('"'),
                '`' => Some('`'),
                '“' => Some('”'),
                '‘' => Some('’'),
                '「' => Some('」'),
                '『' => Some('』'),
                '«' => Some('»'),
                // An apostrophe inside a word, as in "didn't", opens nothing.
                '\'' if i == 0 || !chars[i - 1].is_alphanumeric() => Some('\''),
                _ => None,
            };
            let end = close.and_then(|close| {
                chars[i + 1..]
                    .iter()
                    .take(1000)
                    .position(|&d| d == close || d == '\n')
                    .map(|p| i + 1 + p)
                    .filter(|&e| chars[e] == close)
                    // A closing apostrophe ends a word, as in "the users' ".
                    .filter(|&e| {
                        close != '\'' || chars.get(e + 1).is_none_or(|n| !n.is_alphanumeric())
                    })
            });
            match end {
                Some(end) => {
                    let inner: String = chars[i + 1..end].iter().collect();
                    out.push(c);
                    if self.known_word(inner.trim()) {
                        out.push_str(&inner);
                    } else if !inner.is_empty() {
                        out.push_str(TEXT);
                    }
                    out.push(chars[end]);
                    i = end + 1;
                }
                None => {
                    out.push(c);
                    i += 1;
                }
            }
        }
        out
    }

    /// A tool call's arguments: the keys, and only the values of keys that
    /// carry Agent Screen's own data, such as coordinates and handles.
    pub fn arguments(&self, args: &Map<String, Value>) -> Map<String, Value> {
        args.iter()
            .take(30)
            .map(|(key, value)| {
                let plain_key =
                    key.len() <= 40 && key.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
                let name = if plain_key {
                    key.clone()
                } else {
                    "[key]".into()
                };
                let kept = plain_key && KEEP_KEYS.contains(&key.as_str());
                (name, self.value(value, kept))
            })
            .collect()
    }

    fn value(&self, value: &Value, kept: bool) -> Value {
        match value {
            Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
            Value::String(s) if kept && plain(s) => value.clone(),
            Value::Array(items) if items.len() <= 8 && items.iter().all(|v| v.is_number()) => {
                value.clone()
            }
            Value::Object(object) => Value::Object(self.arguments(object)),
            _ => json!(REMOVED),
        }
    }
}

/// A short value with no room for the user's words: `left_click`, `cmd+c`.
fn plain(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 40
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_+.-".contains(&b))
}

/// Links, host names, addresses, paths, file names, email addresses,
/// secrets and encoded data, a token at a time. Tokens end at whitespace,
/// at full-width punctuation, and where Chinese, Japanese or Korean text
/// meets Latin text, since that prose has no spaces: "打开了report.pdf"
/// has the token "report.pdf". A path keeps its characters together across
/// a slash: "/Users/x/文档/a.pdf" is one token. The token after "Bearer",
/// "Basic", "password:" or "密码：" is a secret.
fn tokens(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut token = String::new();
    // The next token is a secret.
    let mut secret_next = false;
    // The last token was a key such as "password", which a full-width
    // colon makes a secret's key.
    let mut last_key = false;
    let flush =
        |token: &mut String, out: &mut String, secret_next: &mut bool, last_key: &mut bool| {
            if token.is_empty() {
                return;
            }
            out.push_str(&if *secret_next {
                wrap(token, |_| Some(SECRET))
            } else {
                token_marker(token)
            });
            let lower = token
                .trim_matches(|c: char| !c.is_alphanumeric() && c != '_')
                .to_ascii_lowercase();
            *last_key = SECRET_KEYS.contains(&lower.as_str());
            *secret_next = lower == "bearer"
                || lower == "basic"
                || token.ends_with([':', '=']) && *last_key
                || cjk_secret_key(token);
            token.clear();
        };
    let path = |c: char| c == '/' || c == '\\';
    for c in input.chars() {
        if c.is_whitespace() || wide_punctuation(c) {
            flush(&mut token, &mut out, &mut secret_next, &mut last_key);
            if (c == '：' || c == '＝') && last_key {
                secret_next = true;
            }
            out.push(c);
            continue;
        }
        if let Some(last) = token.chars().last()
            && cjk(last) != cjk(c)
            && !path(last)
            && !path(c)
        {
            flush(&mut token, &mut out, &mut secret_next, &mut last_key);
        }
        token.push(c);
    }
    flush(&mut token, &mut out, &mut secret_next, &mut last_key);
    out
}

/// A Chinese, Japanese or Korean character, or a full-width form.
fn cjk(c: char) -> bool {
    matches!(c,
        '\u{2E80}'..='\u{303F}'
        | '\u{3040}'..='\u{30FF}'
        | '\u{3100}'..='\u{31FF}'
        | '\u{3400}'..='\u{4DBF}'
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{AC00}'..='\u{D7AF}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FF00}'..='\u{FFEF}'
    )
}

/// Full-width punctuation, which ends a token as a space does:
/// "，。：；（）、「」《》！？".
fn wide_punctuation(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{303F}')
        || matches!(c, '\u{FF00}'..='\u{FFEF}') && !c.is_alphanumeric()
}

/// Chinese words before a secret: "密码", "密码是", "令牌为".
fn cjk_secret_key(token: &str) -> bool {
    let token = token.trim_end_matches(['是', '为', '：', ':', '=', '＝']);
    [
        "密码",
        "口令",
        "密钥",
        "令牌",
        "验证码",
        "秘钥",
        "パスワード",
    ]
    .iter()
    .any(|key| token.ends_with(key))
}

fn token_marker(token: &str) -> String {
    // `password=…`, `token: …`: the key stays, the value goes.
    if let Some((key, value)) = token.split_once(['=', ':'])
        && !value.is_empty()
        && SECRET_KEYS.contains(
            &key.trim_matches(|c: char| !c.is_alphanumeric() && c != '_')
                .to_ascii_lowercase()
                .as_str(),
        )
    {
        let cut = key.len() + 1;
        return format!("{}{}", &token[..cut], wrap(&token[cut..], |_| Some(SECRET)));
    }
    wrap(token, classify)
}

/// The token's core, without the punctuation around it, replaced by its
/// marker: "(see /Users/x/a.txt)." keeps "(" and ").".
fn wrap(token: &str, marker: impl Fn(&str) -> Option<&'static str>) -> String {
    let start = token
        .char_indices()
        .find(|(_, c)| !"([{<\"'`“‘「（《『【［｛＜".contains(*c))
        .map_or(token.len(), |(i, _)| i);
    let end = token
        .char_indices()
        .rev()
        .find(|(_, c)| !".,;:!?)]}>\"'`”’」，。：；）、》』】！？］｝＞".contains(*c))
        .map_or(start, |(i, c)| i + c.len_utf8())
        .max(start);
    let (lead, core, tail) = (&token[..start], &token[start..end], &token[end..]);
    if core.is_empty() {
        return token.to_string();
    }
    match marker(core) {
        Some(marker) => format!("{lead}{marker}{tail}"),
        None => token.to_string(),
    }
}

/// Keys whose value is a secret, as in `password=…`.
const SECRET_KEYS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "token",
    "access_token",
    "refresh_token",
    "secret",
    "client_secret",
    "api_key",
    "apikey",
    "access_key",
    "secret_key",
    "private_key",
    "authorization",
    "cookie",
    "signature",
];

/// How secrets start: GitHub, OpenAI and Anthropic, Slack, AWS, GitLab,
/// npm, Stripe and Google keys.
const SECRET_PREFIXES: &[&str] = &[
    "ghp_",
    "gho_",
    "ghu_",
    "ghs_",
    "ghr_",
    "github_pat_",
    "sk-",
    "sk_",
    "pk_live_",
    "rk_live_",
    "xoxb-",
    "xoxp-",
    "xoxa-",
    "xoxr-",
    "xoxs-",
    "xapp-",
    "glpat-",
    "npm_",
    "AIza",
    "ya29.",
];

/// Paths that are words: "and/or".
const SLASH_WORDS: &[&str] = &[
    "and/or",
    "n/a",
    "i/o",
    "w/o",
    "yes/no",
    "on/off",
    "read/write",
    "true/false",
];

/// File name extensions, for `report.pdf`: anything else after a dot is a
/// host name.
const EXTENSIONS: &[&str] = &[
    "txt", "md", "rtf", "pdf", "doc", "docx", "xls", "xlsx", "csv", "tsv", "ppt", "pptx", "key",
    "numbers", "pages", "png", "jpg", "jpeg", "gif", "heic", "webp", "svg", "tif", "tiff", "bmp",
    "mov", "mp4", "m4a", "mp3", "wav", "zip", "tar", "gz", "tgz", "rar", "7z", "dmg", "pkg", "app",
    "json", "yaml", "yml", "toml", "xml", "html", "htm", "css", "js", "mjs", "ts", "tsx", "jsx",
    "rs", "py", "rb", "go", "java", "kt", "swift", "c", "h", "cpp", "hpp", "m", "mm", "sh", "zsh",
    "log", "plist", "db", "sqlite", "sql", "ini", "conf", "cfg", "env", "pem", "p12", "crt", "cer",
    "ics", "vcf", "eml", "epub", "sketch", "fig", "psd", "ai", "lock", "bak", "tmp",
];

fn classify(core: &str) -> Option<&'static str> {
    let lower = core.to_ascii_lowercase();
    if lower.starts_with("data:") {
        return Some(DATA);
    }
    if core.contains("://") || lower.starts_with("www.") || lower.starts_with("mailto:") {
        return Some(LINK);
    }
    if email(core) {
        return Some(EMAIL);
    }
    if secret(core) {
        return Some(SECRET);
    }
    let windows =
        // Bytes, not a str slice: byte 3 may sit inside a character ("I’ll").
        core.len() > 3
            && core.as_bytes()[0].is_ascii_alphabetic()
            && core.as_bytes().get(1..3) == Some(b":\\");
    if core.starts_with('/') && core.len() > 1
        || core.starts_with('~')
        || core.starts_with("./")
        || core.starts_with("../")
        || windows
        || core.contains('\\')
    {
        return Some(PATH);
    }
    // `Documents/taxes/2025.pdf`: a slash between words. "1/2" stays.
    if core.contains('/')
        && !SLASH_WORDS.contains(&lower.as_str())
        && core.split('/').filter(|part| !part.is_empty()).count() >= 2
        && core.chars().any(char::is_alphabetic)
    {
        return Some(PATH);
    }
    if address(&lower) {
        return Some(HOST);
    }
    if let Some(last) = dotted(&lower) {
        return Some(if EXTENSIONS.contains(&last) {
            FILE
        } else {
            HOST
        });
    }
    if lower == "localhost" || lower.starts_with("localhost:") {
        return Some(HOST);
    }
    // Encoded data or a key: 64 such characters, or 32 that mix letters
    // and digits.
    let encoded = core
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"+/=_-".contains(&b));
    let mixed =
        core.bytes().any(|b| b.is_ascii_digit()) && core.bytes().any(|b| b.is_ascii_alphabetic());
    if encoded && (core.len() >= 64 || core.len() >= 32 && mixed) {
        return Some(DATA);
    }
    None
}

/// A key or token by its shape, at the token's start or after any
/// character that isn't a letter or digit, as in "key:ghp_…" or
/// "(sk-…)": a known prefix, an AWS access key id, a JSON Web Token.
fn secret(core: &str) -> bool {
    let starts = std::iter::once(0).chain(
        core.char_indices()
            .filter(|(_, c)| !c.is_alphanumeric())
            .map(|(i, c)| i + c.len_utf8()),
    );
    starts.map(|i| &core[i..]).any(secret_at)
}

fn secret_at(rest: &str) -> bool {
    if SECRET_PREFIXES
        .iter()
        .any(|p| rest.len() > p.len() && rest.starts_with(p))
    {
        return true;
    }
    let aws = (rest.starts_with("AKIA") || rest.starts_with("ASIA"))
        && rest[4..]
            .bytes()
            .take_while(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            .count()
            >= 12;
    let jwt = rest.starts_with("eyJ")
        && rest
            .split(|c: char| !(c.is_ascii_alphanumeric() || "-_.=".contains(c)))
            .next()
            .is_some_and(|t| t.split('.').count() >= 2);
    aws || jwt
}

fn email(s: &str) -> bool {
    let Some((user, domain)) = s.split_once('@') else {
        return false;
    };
    !user.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
}

/// An IP address, with or without a port: `192.168.1.5:8080`, `fe80::1`.
fn address(lower: &str) -> bool {
    let v4 = lower.split(':').next().unwrap_or_default();
    let parts: Vec<&str> = v4.split('.').collect();
    if parts.len() == 4
        && parts
            .iter()
            .all(|p| !p.is_empty() && p.len() <= 3 && p.bytes().all(|b| b.is_ascii_digit()))
    {
        return true;
    }
    // IPv6: hex groups and colons, with "::" or at least five groups, so a
    // time such as 12:30:45 stays.
    let groups = lower.split(':').count();
    lower.len() >= 3
        && lower
            .bytes()
            .all(|b| b.is_ascii_hexdigit() || b == b':' || b == b'.' || b == b'%')
        && (lower.contains("::") || groups >= 5)
        && lower.bytes().any(|b| b.is_ascii_hexdigit())
}

/// `example.com`, `Alices-MacBook-Pro.local`, `report.pdf`, or
/// `docs.example.com:8080/page`: dotted labels ending in letters. Its last
/// label, lowercase. Versions such as 0.1.41 and "e.g." are not names.
fn dotted(lower: &str) -> Option<&str> {
    let name = lower.split(['/', ':', '?', '#']).next().unwrap_or_default();
    let labels: Vec<&str> = name.split('.').collect();
    let last = *labels.last()?;
    (labels.len() >= 2
        && labels.iter().all(|l| {
            !l.is_empty()
                && l.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
        && last.bytes().all(|b| b.is_ascii_alphabetic())
        && (last.len() >= 2 || labels[0].len() >= 2 && EXTENSIONS.contains(&last)))
    .then_some(last)
}
