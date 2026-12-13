//! The user's input method composes in the Viewer during a Takeover, and
//! the target gets only the finished text (issue #117, ADR 0008). The
//! script makes the input method's own calls on the Viewer's view,
//! setMarkedText and insertText, as pinyin makes them while the user types
//! "nihao" and picks 你好: Field gets nothing while the text is marked,
//! then exactly 你好, and the marked text sits at Field's caret. Keys typed
//! with a plain keyboard layout, keys with no text and Command shortcuts
//! go to Field as keys. A composition left when the Takeover ends is
//! dropped at once, even when the agent's request card is up, and text the
//! input method commits later never comes back; a click commits it. A
//! key the input method passes through, as in a view with no text, goes as
//! the key itself. In Field's password field keys skip the input method. A
//! field on an Electron page composes from the first word. With a keyboard
//! layout the Viewer never looks up the target's focus, and no key waits
//! on a lookup. The input method's part is played by the script, through
//! the view's own `NSTextInputClient` calls. Everything goes through the
//! Viewer's own handlers, so the user's keyboard, pointer and input source
//! are untouched.
//!
//!     AGENTSCREEN_INSTANCE=e2e cargo e2e viewerime
//!
//! Makes 2 displays: the stage and the one the Viewer shows. Needs
//! Field.app, which `cargo e2e ime` makes; the Electron part runs when
//! target/e2e/Electron.app is there.

use std::cell::RefCell;
use std::path::PathBuf;
use std::process::ExitCode;

#[path = "viewerime/electron.rs"]
mod electron;

use agent_screen_tests::{
    Control, capture, check, e2e_eprintln, e2e_println, field_app, fixture, instance, json,
    kill_ours, open_stage, our_binary, out, run, sleep_ms, start_test_app, stop_test_app,
};
use anyhow::{Context, Result};
use electron::{electron_field, routes, routes_after, secure_found};
use serde_json::Value;

fn main() -> ExitCode {
    if instance().is_none() {
        e2e_eprintln!("run with AGENTSCREEN_INSTANCE=e2e");
        return ExitCode::FAILURE;
    }
    run(|| {
        let field = field_app()?;
        start_test_app(&[("AGENTSCREEN_LANG", "en")])?;
        let result = test(&field);
        kill_ours(our_binary("Field"));
        kill_ours(fixture("electron"));
        stop_test_app();
        result
    })
}

/// What Field holds: its text, its marked text, its password field and
/// the keys its key view got.
#[derive(Debug, Default, PartialEq)]
struct Field {
    text: String,
    marked: String,
    password: String,
    keys: String,
    down: String,
    pin: String,
}

/// What the script knows of the Viewer test: the display, Field's window
/// and the files Field writes.
struct Ime<'a> {
    control: &'a Control,
    key: &'a str,
    id: u64,
    width: f64,
    height: f64,
    saved: PathBuf,
    moves: PathBuf,
    window: Value,
    content_top: f64,
    /// What the Viewer knew of the focus when it routed the last key.
    routed_by: RefCell<String>,
}

fn holds(text: &str) -> Field {
    Field {
        text: text.into(),
        ..Field::default()
    }
}

impl Ime<'_> {
    fn number(&self, name: &str) -> f64 {
        self.window[name].as_f64().unwrap_or(0.0)
    }

    fn at(&self, down: f64) -> Value {
        json!({
            "kind": "click",
            "x": (self.number("x") + self.number("width") / 2.0) / self.width,
            "y": (self.content_top + down) / self.height,
            "source": "inputMethod",
        })
    }

    fn input(&self, params: Value) -> Result<Value> {
        self.control.call("debugViewerInput", params)
    }

    fn viewer(&self) -> Value {
        self.control
            .call("debugViewer", json!({}))
            .unwrap_or_default()
    }

    fn marked(&self) -> Option<String> {
        self.viewer()["marked"].as_str().map(str::to_string)
    }

    /// Field once the file holds it; Field writes its line ten times a second.
    fn read(&self) -> Field {
        sleep_ms(400);
        let line = std::fs::read_to_string(&self.saved).unwrap_or_default();
        let mut parts = line.split('\t').map(str::to_string);
        Field {
            text: parts.next().unwrap_or_default(),
            marked: parts.next().unwrap_or_default(),
            password: parts.next().unwrap_or_default(),
            keys: parts.next().unwrap_or_default(),
            down: parts.next().unwrap_or_default(),
            pin: parts.next().unwrap_or_default().trim().to_string(),
        }
    }

    /// Field once it holds what is wanted, within 2 s; for text on its way.
    fn until(&self, want: &dyn Fn(&Field) -> bool) -> Field {
        let mut now = self.read();
        for _ in 0..8 {
            if want(&now) {
                break;
            }
            now = self.read();
        }
        now
    }

    /// A key typed with `source`, the input method doing `ime` with it:
    /// what the key came to.
    fn typed_key(&self, code: u16, characters: &str, source: &str, ime: &str) -> String {
        let mut key =
            json!({ "kind": "key", "code": code, "characters": characters, "source": source });
        if !ime.is_empty() {
            key["ime"] = json!(ime);
        }
        let reply = self.input(key);
        *self.routed_by.borrow_mut() = reply
            .as_ref()
            .map(|r| r["secrecy"].to_string())
            .unwrap_or_default();
        reply.map_or_else(|e| e.to_string(), |r| r["route"].to_string())
    }

    /// The marked text once it is `want`, or as it is after 2 s.
    fn until_marked(&self, want: Option<&str>) -> Option<String> {
        for _ in 0..40 {
            if self.marked().as_deref() == want {
                break;
            }
            sleep_ms(50);
        }
        self.marked()
    }

    /// The user clicks Field's text in the Viewer with a keyboard layout: a
    /// Takeover, and no lookup of the focus.
    fn click_looks_nothing_up(&self) -> Result<()> {
        let Self { key, id, .. } = *self;
        // The user clicks Field's text in the Viewer with a keyboard layout: a
        // Takeover, and no lookup of the focus.
        let inspections = || self.viewer()["inspections"].as_u64();
        let before = inspections();
        let mut click = self.at(100.0);
        click["source"] = json!("layout");
        self.input(click)?;
        sleep_ms(600);
        check(
            "a click with a keyboard layout looks nothing up",
            before.is_some() && inspections() == before,
            format!("{before:?} then {:?}", inspections()),
        );
        let typed = self.control.call(
            "type",
            json!({ "sessionKey": key, "displayId": id, "text": "x" }),
        );
        check(
            "the click took the display over",
            typed.is_err(),
            format!("{typed:?}"),
        );
        Ok(())
    }

    /// With an input method, the user clicks the field and types at once,
    /// before the click's lookup can answer: the letter waits for it, then
    /// pinyin marks it, and Field gets nothing.
    fn first_letter_composes(&self) -> Result<()> {
        // With an input method, the user clicks the field and types at once,
        // before the click's lookup can answer: the letter waits for it, then
        // pinyin marks it, and Field gets nothing.
        self.input(self.at(100.0))?;
        let from = routes(self.control).len();
        let routed = self.typed_key(45, "n", "inputMethod", "mark:n");
        let shown = self.until_marked(Some("n"));
        let went = routes_after(self.control, from, 1);
        check(
            "the first letter typed at once after a click composes",
            went == [(45, "inputMethod".to_string())] && shown.as_deref() == Some("n"),
            format!("{routed} then {went:?}: {shown:?}"),
        );
        for text in ["ni", "ni h", "ni hao"] {
            self.input(json!({ "kind": "mark", "text": text }))?;
        }
        check(
            "the Viewer shows the marked text",
            self.marked().as_deref() == Some("ni hao"),
            format!("{:?}", self.marked()),
        );
        check(
            "Field gets nothing while the text is marked",
            self.read() == holds(""),
            format!("{:?}", self.read()),
        );
        Ok(())
    }

    /// The marked text and the input method's candidates sit at Field's
    /// caret, at the start of its first line: under the title bar, not at
    /// the click lower down.
    fn caret_under_title_bar(&self) -> Result<()> {
        let width = self.width;
        let height = self.height;
        let content_top = self.content_top;
        let window = &self.window;
        // The marked text and the input method's candidates sit at Field's
        // caret, at the start of its first line: under the title bar, not at
        // the click lower down.
        let shown = self.viewer();
        let rect = |name: &str| -> Vec<f64> {
            shown[name]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_f64).collect())
                .unwrap_or_default()
        };
        let (frame, image, caret) = (rect("frame"), rect("image"), rect("caret"));
        let on_display = (caret.len() == 4 && image.len() == 4).then(|| {
            (
                (frame[0] + caret[0] - image[0]) / image[2] * width,
                (frame[1] + caret[1] + caret[3] / 2.0 - image[1]) / image[3] * height,
            )
        });
        check(
            "the caret is at the start of Field's first line, under its title bar",
            on_display.is_some_and(|(cx, cy)| {
                cx >= self.number("x")
                    && cx < self.number("x") + self.number("width") / 3.0
                    && cy >= self.number("y") + 28.0
                    && cy < content_top + 60.0
            }),
            format!("{on_display:?} in {window}"),
        );
        if frame.len() == 4 {
            let shot = capture("viewerime-marked", [frame[0], frame[1], frame[2], frame[3]])?;
            e2e_println!("     the Viewer while composing: {}", shot.display());
        }
        Ok(())
    }

    /// Return commits 你好: Field gets it as text; a plain layout sends keys.
    fn commit_and_plain_layout(&self) {
        // Return commits 你好: Field gets it as text.
        let routed = self.typed_key(36, "\r", "inputMethod", "insert:你好");
        check(
            "Return that commits sends the composed text",
            routed == "\"text\"",
            &routed,
        );
        let now = self.until(&|f| *f == holds("你好"));
        check(
            "Field gets exactly 你好 after the commit",
            now == holds("你好"),
            format!("{now:?}"),
        );
        check(
            "the Viewer shows no marked text after the commit",
            self.marked().is_none(),
            format!("{:?}", self.marked()),
        );

        // A plain layout: keys go to Field as keys, as before.
        for (code, characters) in [(0, "a"), (11, "b")] {
            let routed = self.typed_key(code, characters, "layout", "");
            check(
                "a key typed with a plain layout goes to Field as a key",
                routed == "\"raw\"",
                &routed,
            );
        }
        let now = self.until(&|f| *f == holds("你好ab"));
        check(
            "Field shows 你好ab",
            now == holds("你好ab"),
            format!("{now:?}"),
        );
    }

    /// The agent asks for the display back while the user composes, and the
    /// user lets it continue on the card: the composition is dropped, at
    /// once and for good.
    fn hand_back_drops_composition(&self) -> Result<()> {
        let Self { key, id, .. } = *self;
        // The agent asks for the display back while the user composes, and the
        // user lets it continue on the card: the composition is dropped, at
        // once and for good.
        self.typed_key(45, "n", "inputMethod", "mark:ni");
        self.control.call(
            "requestControl",
            json!({ "sessionKey": key, "displayId": id, "reason": "I'll finish the form." }),
        )?;
        sleep_ms(400);
        self.control.call(
            "debugShow",
            json!({ "surface": "card-continue", "displayId": id }),
        )?;
        sleep_ms(600);
        check(
            "handing back on the card drops the composition",
            self.marked().is_none() && self.read() == holds("你好ab"),
            format!("{:?} {:?}", self.marked(), self.read()),
        );
        // An input method that commits when told to discard, late.
        self.input(json!({ "kind": "commit", "text": "ni" }))?;
        check(
            "text the input method commits after the hand-back is dropped",
            self.read() == holds("你好ab"),
            format!("{:?}", self.read()),
        );
        let typed = self.control.call(
            "type",
            json!({ "sessionKey": key, "displayId": id, "text": "x" }),
        );
        check(
            "the agent types once the display is handed back",
            typed.is_ok(),
            format!("{typed:?}"),
        );
        let now = self.until(&|f| *f == holds("你好abx"));
        check(
            "Field gets only the agent's text",
            now == holds("你好abx"),
            format!("{now:?}"),
        );
        // A new Takeover: a late commit from the old one is still dropped.
        self.input(self.at(100.0))?;
        sleep_ms(600);
        self.input(json!({ "kind": "commit", "text": "ni" }))?;
        check(
            "a late commit after the next click is dropped",
            self.marked().is_none() && self.read() == holds("你好abx"),
            format!("{:?} {:?}", self.marked(), self.read()),
        );
        Ok(())
    }

    /// The next word composes without waiting; Korean and click commits.
    fn next_composition(&self) -> Result<()> {
        self.typed_key(4, "h", "inputMethod", "mark:h");
        let routed = self.typed_key(49, " ", "inputMethod", "insert:好");
        // The next word's first letter, typed at once after the commit,
        // composes without waiting: text moves no focus.
        let started = std::time::Instant::now();
        let next = self.typed_key(45, "n", "inputMethod", "mark:n");
        let after_commit = started.elapsed().as_secs_f64() * 1000.0;
        let next = format!("{next} by {}", self.routed_by.borrow());
        let now = self.until(&|f| *f == holds("你好abx好"));
        check(
            "the next composition sends only its own text",
            routed == "\"text\"" && now == holds("你好abx好"),
            format!("{routed} {now:?}"),
        );
        check(
            "the first letter typed at once after a commit composes without waiting",
            next == "\"inputMethod\" by \"open\"" && self.marked().as_deref() == Some("n"),
            format!("{next}: {:?}", self.marked()),
        );
        e2e_println!("     first letter after a commit: {next}, its reply in {after_commit:.1} ms");
        // Korean 2-Set: Return after a syllable commits it, then asks for its
        // command: Field gets the syllable, then Return as the key.
        self.typed_key(5, "g", "inputMethod", "mark:하");
        let routed = self.typed_key(36, "\r", "inputMethod", "insertcommand:한");
        let now = self.until(&|f| *f == holds("你好abx好한\n"));
        check(
            "a command after composed text sends the text, then the key",
            routed == "\"textThenKey\"" && now == holds("你好abx好한\n"),
            format!("{routed} {now:?}"),
        );
        // A click while composing commits the marked text where it was typed.
        self.typed_key(4, "h", "inputMethod", "mark:ha");
        self.input(self.at(100.0))?;
        sleep_ms(300);
        let now = self.until(&|f| *f == holds("你好abx好한\nha"));
        check(
            "a click commits the marked text",
            self.marked().is_none() && now == holds("你好abx好한\nha"),
            format!("{:?} {now:?}", self.marked()),
        );
        Ok(())
    }

    /// Field's password field, typed into at once after the click: the
    /// letter waits for the lookup, then skips the input method.
    fn password_field(&self) -> Result<()> {
        // Field's password field, typed into at once after the click: the
        // letter waits for the lookup, then skips the input method.
        self.input(self.at(232.0))?;
        let (from, found) = (routes(self.control).len(), secure_found(self.control));
        let routed = self.typed_key(0, "a", "inputMethod", "mark:a");
        let now = self.until(&|f| f.password == "a");
        let went = routes_after(self.control, from, 1);
        check(
            "the first letter typed at once into a password field goes as a key, never composed",
            went == [(0, "raw".to_string())]
                && secure_found(self.control) == found
                && now.password == "a",
            format!(
                "{routed} then {went:?}, compositions dropped {found} then {}: {now:?}",
                secure_found(self.control)
            ),
        );
        check(
            "nothing is marked over a password field",
            self.marked().is_none(),
            format!("{:?}", self.marked()),
        );
        check(
            "the Viewer sees the password field",
            self.viewer()["secure"] == true,
            self.viewer()["secure"].to_string(),
        );
        Ok(())
    }

    /// A view that takes keys but holds no text, as a game: pinyin passes
    /// its letters through, and they arrive as keys, keycodes and all, as
    /// do arrows and shortcuts.
    fn key_view(&self) -> Result<()> {
        // A view that takes keys but holds no text, as a game: pinyin passes
        // its letters through, and they arrive as keys, keycodes and all, as
        // do arrows and shortcuts.
        self.input(self.at(276.0))?;
        sleep_ms(600);
        let routed = self.typed_key(0, "a", "inputMethod", "pass");
        check(
            "a letter the input method passes through goes as the key",
            routed == "\"raw\"",
            &routed,
        );
        let routed = self.typed_key(123, "\u{f702}", "inputMethod", "nothing");
        check(
            "Left Arrow the input method doesn't take goes as the key",
            routed == "\"raw\"",
            &routed,
        );
        let routed = self.input(
        json!({ "kind": "key", "code": 124, "command": 1, "characters": "\u{f703}", "source": "inputMethod", "ime": "mark:x" }),
    )
    .map_or_else(|e| e.to_string(), |r| r["route"].to_string());
        check(
            "a Command shortcut skips the input method",
            routed == "\"raw\"",
            &routed,
        );
        let now = self.until(&|f| f.keys == "a\u{f702}\u{f703}");
        check(
            "the key view got the letter and the arrows",
            now.keys == "a\u{f702}\u{f703}",
            format!("{now:?}"),
        );
        check(
            "Field's text is unchanged",
            self.read().text == "你好abx好한\nha",
            format!("{:?}", self.read()),
        );
        Ok(())
    }

    /// Return held down in the key view as the Takeover ends.
    fn held_return_at_takeover_end(&self) -> Result<()> {
        let Self { key, id, .. } = *self;
        // Return held down in the key view: its press goes as the key and may
        // move the focus, so its repeat waits for the lookup. The user hands
        // the display back on the agent's request at once, Return still down:
        // the repeat is dropped, and the key view gets Return's release from
        // the Takeover's end, before any release reaches the Viewer. (A
        // Command shortcut's key stays down there: AppKit sends no keyUp for
        // one.)
        let enter = |phase: &str, repeat: u8| {
            self.input(
                json!({ "kind": "key", "code": 36, "characters": "\r", "source": "inputMethod",
                      "ime": "pass", "phase": phase, "repeat": repeat }),
            )
            .map_or_else(|e| e.to_string(), |r| r["route"].to_string())
        };
        self.control.call(
            "requestControl",
            json!({ "sessionKey": key, "displayId": id, "reason": "I'll finish the form." }),
        )?;
        sleep_ms(400);
        let pressed = enter("down", 0);
        let repeated = enter("down", 1);
        self.control.call(
            "debugShow",
            json!({ "surface": "card-continue", "displayId": id }),
        )?;
        sleep_ms(600);
        let now = self.until(&|f| !f.down.split(',').any(|c| c == "36"));
        // The release on the keyboard, later, goes nowhere.
        enter("up", 0);
        check(
            "a key held down as the Takeover ends, its repeat dropped, comes up in the target",
            pressed == "\"raw\""
                && repeated == "\"held\""
                && !now.down.split(',').any(|c| c == "36")
                && now.keys.matches('\r').count() == 1,
            format!(
                "{pressed} then {repeated}: down {:?}, keys {:?}",
                now.down, now.keys
            ),
        );
        Ok(())
    }

    /// Shift right after a click into the key view waits with the keys, so
    /// the target gets Shift, the letter and Shift's release in order.
    fn shift_waits_with_keys(&self) -> Result<()> {
        // Shift right after a click into the key view waits with the keys, so
        // the target gets Shift, the letter and Shift's release in order.
        self.input(self.at(276.0))?;
        let shift = |down: u8| {
            self.input(json!({ "kind": "shift", "down": down, "source": "inputMethod" }))
                .map_or_else(|e| e.to_string(), |r| r["secrecy"].to_string())
        };
        let pressed = shift(1);
        self.input(
            json!({ "kind": "key", "code": 0, "shift": 1, "characters": "A",
                  "source": "inputMethod", "ime": "pass" }),
        )?;
        shift(0);
        let now = self.until(&|f| f.keys.ends_with("[S]A[s]"));
        check(
            "Shift typed at once after a click waits with the letter and arrives in order",
            pressed == "\"unknown\"" && now.keys.ends_with("[S]A[s]"),
            format!("Shift by {pressed}: {:?}", now.keys),
        );
        Ok(())
    }

    /// Field moves its focus to the password field by itself while the
    /// user composes: the composition is dropped, never committed.
    fn focus_turns_password(&self) -> Result<()> {
        let saved = &self.saved;
        // Field moves its focus to the password field by itself while the
        // user composes: the composition is dropped, never committed, and the
        // letters typed for it reach the field as keys. Taking the keyboard
        // selects what the password field holds, so they replace it. Nothing
        // the Viewer sees moves the focus here, so no lookup can come first:
        // the composition shows until the next one.
        self.input(self.at(100.0))?;
        let first = self.typed_key(45, "n", "inputMethod", "mark:n");
        let first = format!(
            "{first} by {}: {:?}",
            self.routed_by.borrow(),
            self.until_marked(Some("n"))
        );
        std::fs::write(format!("{}.focus", saved.display()), "")?;
        sleep_ms(500);
        let second = self.typed_key(34, "i", "inputMethod", "mark:ni");
        let second = format!("{second} by {}", self.routed_by.borrow());
        let now = self.until(&|f| f.password == "ni");
        check(
            "once the focus turns out to be a password field, no letter is lost",
            self.marked().is_none() && now.password == "ni" && now.text == "你好abx好한\nha",
            format!("{first}, {second}: {:?} {now:?}", self.marked()),
        );
        self.input(json!({ "kind": "commit", "text": "ni" }))?;
        let now = self.read();
        check(
            "the dropped composition never reaches the password field as text",
            now.password == "ni",
            format!("{now:?}"),
        );
        Ok(())
    }

    /// Tab from the text view into the password field, then typing at once,
    /// before any lookup answers: every letter goes to the field as a key.
    fn tab_into_password(&self) -> Result<()> {
        // Tab from the text view into the password field, then typing at once,
        // before any lookup answers: every letter goes to the field as a key.
        // Field moves its focus 60 ms after the Tab, as Chrome does: a look
        // right after the key still sees the text view.
        self.input(self.at(100.0))?;
        sleep_ms(600);
        let (from, found) = (routes(self.control).len(), secure_found(self.control));
        let tabbed = self.typed_key(48, "\t", "inputMethod", "nothing");
        for (code, c) in [(7, "x"), (16, "y"), (6, "z")] {
            self.typed_key(code, c, "inputMethod", &format!("mark:{c}"));
        }
        let now = self.until(&|f| f.password == "xyz");
        let went = routes_after(self.control, from, 4);
        let raw = |code: u64| (code, "raw".to_string());
        check(
            "after Tab into a password field, pinyin's letters go as keys, never composed",
            went == [raw(48), raw(7), raw(16), raw(6)]
                && secure_found(self.control) == found
                && self.marked().is_none(),
            format!(
                "{tabbed} then {went:?}, compositions dropped {found} then {}: {:?}",
                secure_found(self.control),
                self.marked()
            ),
        );
        check(
            "the password field gets every letter",
            now.password == "xyz" && now.text == "你好abx好한\nha",
            format!("{now:?}"),
        );
        Ok(())
    }

    /// A form that advances on a commit moves its focus to a PIN field; the
    /// next letter goes as a key, never composed.
    fn commit_moves_focus(&self) -> Result<()> {
        // Field turns secure input on while its password field has the
        // keyboard, and input methods are off everywhere then: leave it.
        self.input(self.at(100.0))?;
        sleep_ms(600);
        // A form that advances on a commit: 60 ms after its text ends in "→",
        // Field moves its focus to the PIN field, a password field that turns
        // no secure input on. The commit's looks find it, so the letter typed
        // 300 ms on goes as a key, never composed.
        self.typed_key(17, "t", "inputMethod", "mark:t");
        let (from, found) = (routes(self.control).len(), secure_found(self.control));
        self.typed_key(49, " ", "inputMethod", "insert:→");
        sleep_ms(300);
        let letter = self.typed_key(12, "q", "inputMethod", "mark:q");
        let letter = format!("{letter} by {}", self.routed_by.borrow());
        let now = self.until(&|f| f.pin == "q");
        let went = routes_after(self.control, from, 2);
        check(
            "after a commit moves the focus to a password field, the next letter goes as a key",
            went == [(49, "text".to_string()), (12, "raw".to_string())]
                && secure_found(self.control) == found
                && self.marked().is_none()
                && now.pin == "q",
            format!(
                "{letter}, {went:?}, compositions dropped {found} then {}: {:?} {now:?}",
                secure_found(self.control),
                self.marked()
            ),
        );
        check(
            "no key waited on a lookup on the main thread",
            self.viewer()["mainThreadLookups"] == 0,
            self.viewer()["mainThreadLookups"].to_string(),
        );
        Ok(())
    }

    /// What the wait for the lookup costs.
    fn report_costs(&self) {
        let moves = &self.moves;
        // What the wait for the lookup costs.
        let shown = self.viewer();
        for (name, field) in [
            ("focus lookups", "lookupMs"),
            ("held keys waited", "heldMs"),
        ] {
            let mut list: Vec<f64> = shown[field]
                .as_array()
                .map(|a| a.iter().filter_map(Value::as_f64).collect())
                .unwrap_or_default();
            let in_order: Vec<String> = list.iter().map(|ms| format!("{ms:.0}")).collect();
            list.sort_by(f64::total_cmp);
            if let (Some(p50), Some(max)) = (list.get(list.len() / 2), list.last()) {
                e2e_println!(
                    "     {name}: {} times, p50 {p50:.1} ms, max {max:.1} ms; in order: {}",
                    list.len(),
                    in_order.join(" ")
                );
            }
        }
        let moved = std::fs::read_to_string(moves).unwrap_or_default();
        e2e_println!(
            "     Field's 60 ms focus moves ran after: {} ms",
            moved.split_whitespace().collect::<Vec<_>>().join(" ")
        );
    }
}

fn test(field: &std::path::Path) -> Result<()> {
    let control = Control::connect()?;
    let key = "viewerime";
    let saved = out().join("viewerime-field.txt");
    std::fs::remove_file(&saved).ok();
    let moves = out().join("viewerime-field.txt.moves");
    std::fs::remove_file(&moves).ok();
    kill_ours(our_binary("Field"));
    open_stage(&control)?;
    let (width, height) = (900.0, 600.0);
    let display = control.call(
        "createDisplay",
        json!({ "sessionKey": key, "title": "Viewer IME", "width": width, "height": height }),
    )?;
    let id = display["displayId"].as_u64().context("display id")?;
    control.call(
        "launchApp",
        json!({ "sessionKey": key, "displayId": id, "app": &field.to_string_lossy(),
                "environment": { "FIELD_OUT": &saved.to_string_lossy(), "FIELD_CONTROLS": "1" } }),
    )?;
    sleep_ms(800);
    let windows = control.call("listWindows", json!({ "sessionKey": key, "displayId": id }))?;
    let window = windows["windows"]
        .as_array()
        .and_then(|w| w.iter().find(|w| w["title"] == "Field"))
        .context(format!("no Field window: {windows}"))?;
    let number = |name: &str| window[name].as_f64().unwrap_or(0.0);
    // Field's content is 300 points high under its title bar: the text
    // view on top, the password field 232 points down, the key view 276.
    let content_top = number("y") + number("height") - 300.0;
    control.call("debugShow", json!({ "surface": "viewer", "displayId": id }))?;
    sleep_ms(1200);
    let ime = Ime {
        control: &control,
        key,
        id,
        width,
        height,
        saved,
        moves,
        window: window.clone(),
        content_top,
        routed_by: RefCell::new(String::new()),
    };
    ime.click_looks_nothing_up()?;
    ime.first_letter_composes()?;
    ime.caret_under_title_bar()?;
    ime.commit_and_plain_layout();
    ime.hand_back_drops_composition()?;
    ime.next_composition()?;
    ime.password_field()?;
    ime.key_view()?;
    ime.held_return_at_takeover_end()?;
    ime.shift_waits_with_keys()?;
    ime.focus_turns_password()?;
    ime.tab_into_password()?;
    ime.commit_moves_focus()?;
    electron_field(&control, key, id, (width, height))?;
    ime.report_costs();
    control.call("endDisplay", json!({ "sessionKey": key, "displayId": id }))?;
    Ok(())
}
