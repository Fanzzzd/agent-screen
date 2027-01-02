//! The one list of the scripts in `src/bin`: what each covers, how it
//! drives the app, and what it costs to run. `suite` picks scripts from it,
//! `run` reads its sign and its build from it, and a unit test fails when a
//! file in `src/bin` has no entry or an entry has no file.

mod labels {
    use std::str::FromStr as _;
    use strum::{EnumString, IntoStaticStr, VariantArray};

    /// A part of Agent Screen a script covers, in CONTEXT.md's words. A change
    /// to the app maps to areas (`select::PATHS`), and areas map to scripts.
    #[derive(
        Clone,
        Copy,
        Debug,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        EnumString,
        IntoStaticStr,
        VariantArray,
        clap::ValueEnum,
    )]
    #[strum(serialize_all = "kebab-case")]
    pub enum Area {
        ViewerInput,
        InputMethod,
        AgentInput,
        InputQueue,
        Displays,
        Windows,
        WindowAccess,
        Takeover,
        Autonomy,
        Peek,
        Viewer,
        Elements,
        Browser,
        Screenshots,
        Phones,
        Recording,
        Settings,
        Release,
        Performance,
    }

    impl Area {
        pub const ALL: &[Self] = <Self as VariantArray>::VARIANTS;

        /// The name `--area` takes and the docs' headings use.
        pub fn name(self) -> &'static str {
            self.into()
        }

        pub fn about(self) -> &'static str {
            match self {
                Self::ViewerInput => "the user's clicks, keys, drags and scrolls in the Viewer",
                Self::InputMethod => {
                    "composing with an input method in the Viewer, and the agent's Keyboard Borrow"
                }
                Self::AgentInput => {
                    "the agent's clicks, keys, typing and scrolls, sent in the background"
                }
                Self::InputQueue => {
                    "Input Requests, the Input Queue, Input Grants and Input Loans, which use the user's real pointer"
                }
                Self::Displays => {
                    "an Agent Display's life, from creation and parking to spares and review"
                }
                Self::Windows => "Placement, launch_app, and whose a new window is",
                Self::WindowAccess => "Window Requests, Handovers and Window Authorization",
                Self::Takeover => {
                    "Takeover, Help Requests, Control Requests and conversation control"
                }
                Self::Autonomy => "Autonomy Modes, In Use, At Rest and Stop",
                Self::Peek => "Peek and the menu bar icon",
                Self::Viewer => "the Viewer's picture, header and Agent Pointer",
                Self::Elements => {
                    "get_window_state and act_on_element on menus, selects and controls"
                }
                Self::Browser => "web pages in Chrome, Safari and Electron, and the DevTools pipe",
                Self::Screenshots => "the agent's screenshots",
                Self::Phones => {
                    "connected Phone Screens through use_display, their tiles, Viewer and Takeover"
                }
                Self::Recording => "a Recording's video, sound and timeline",
                Self::Settings => "the Settings window and permission setup",
                Self::Release => "self-update and the release bundle",
                Self::Performance => "what displays, launches and input cost, in numbers",
            }
        }

        pub fn named(name: &str) -> Option<Self> {
            Self::from_str(name).ok()
        }
    }

    /// When `suite` runs a script.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, EnumString, IntoStaticStr, clap::ValueEnum)]
    #[strum(serialize_all = "kebab-case")]
    pub enum Tier {
        /// The small set that gives fast confidence across every area.
        Core,
        /// Every script `suite` runs; the core tier is part of it.
        Full,
        /// Never run by `suite`: a tool, a measurement or recorder with no
        /// checks, or a script with needs of its own, which `note` names.
        #[value(skip)]
        Manual,
    }

    impl Tier {
        pub fn name(self) -> &'static str {
            self.into()
        }
    }

    /// How a script drives the path it checks. It takes the first that fits.
    #[derive(Clone, Copy, Debug, PartialEq, Eq, IntoStaticStr)]
    #[strum(serialize_all = "kebab-case")]
    pub enum Drive {
        /// Real HID events, or a real input method, on the path it checks:
        /// what the user's hands and the system do. Other steps of the script
        /// may still go through a debug method.
        Real,
        /// A debug control method plays the user's part, so the code between
        /// the user's hand and that method never runs, and a pass says nothing
        /// about it (#117).
        Hook,
        /// Only what an agent sends, over the control socket or MCP. For an
        /// agent's tools this is the real path.
        Agent,
    }

    impl Drive {
        pub fn name(self) -> &'static str {
            self.into()
        }
    }
}

pub use labels::{Area, Drive, Tier};

#[derive(Clone, Copy, Debug)]
pub struct Script {
    /// The file in `src/bin`, without `.rs`.
    pub name: &'static str,
    /// What it covers, the main area first. Empty for a tool.
    pub areas: &'static [Area],
    pub tier: Tier,
    pub drive: Drive,
    /// It moves the user's pointer, takes their keyboard or input source,
    /// mutes their sound, or puts windows, alerts, cards or focus on their
    /// screen. Its sign asks the user to keep their hands off.
    pub hands_off: bool,
    /// What the user does during the run, as the script asks, in English
    /// and Chinese: its sign shows this in orange instead of asking them to
    /// keep their hands off, and their input doesn't count against the run.
    /// Empty for none.
    pub user_acts: Option<(&'static str, &'static str)>,
    /// `run` builds the debug app for it before the countdown.
    pub app: bool,
    /// The most displays it makes. `suite` holds it back until the display
    /// budget has room for that many.
    pub displays: usize,
    /// Environment the script refuses to run without.
    pub env: &'static [(&'static str, &'static str)],
    /// For the manual tier: why `suite` leaves it to the user.
    pub note: &'static str,
}

impl Script {
    const fn hands_off(mut self) -> Self {
        self.hands_off = true;
        self
    }

    const fn user_acts(mut self, en: &'static str, zh: &'static str) -> Self {
        self.user_acts = Some((en, zh));
        self
    }

    const fn no_app(mut self) -> Self {
        self.app = false;
        self
    }

    const fn env(mut self, env: &'static [(&'static str, &'static str)]) -> Self {
        self.env = env;
        self
    }

    const fn manual(mut self, note: &'static str) -> Self {
        self.tier = Tier::Manual;
        self.note = note;
        self
    }

    pub fn covers(&self, area: Area) -> bool {
        self.areas.contains(&area)
    }
}

const fn script(
    name: &'static str,
    areas: &'static [Area],
    tier: Tier,
    drive: Drive,
    displays: usize,
) -> Script {
    Script {
        name,
        areas,
        tier,
        drive,
        hands_off: false,
        user_acts: None,
        app: true,
        displays,
        env: &[],
        note: "",
    }
}

use Area::{
    AgentInput, Autonomy, Browser, Displays, Elements, InputMethod, InputQueue, Peek, Performance,
    Phones, Recording, Release, Screenshots, Settings, Takeover, Viewer, ViewerInput, WindowAccess,
    Windows,
};
use Drive::{Agent, Hook, Real};
use Tier::{Core, Full};

const MEASURES: &str = "a measurement: it prints numbers and checks nothing";
const NEEDS_APP: &str = "it needs a debug build already running, and starts none";
const HOLDS_KEYS: &str =
    "it holds your keys for up to 3 s and moves your pointer: run it when the user is away or asks";

/// Every script, by name.
#[rustfmt::skip]
pub const SCRIPTS: &[Script] = &[
    script("agentbrowser", &[Browser, AgentInput], Full, Agent, 1),
    script("agentfront", &[Browser, Windows], Full, Agent, 1),
    script("agentshots", &[Screenshots], Core, Agent, 1),
    script("alerts", &[Windows], Full, Hook, 1).hands_off(),
    script("androidstream", &[Phones, Viewer], Full, Hook, 0).hands_off(),
    script("appnotes", &[Elements, Settings], Full, Agent, 1),
    script("appturn", &[AgentInput, Windows], Full, Agent, 2).hands_off(),
    script("appwhere", &[Peek, WindowAccess], Full, Hook, 1).hands_off(),
    script("arrangement", &[Displays], Full, Agent, 2),
    script("asksave", &[Displays, Windows], Full, Hook, 1),
    script("autofront", &[Autonomy, InputQueue, AgentInput], Full, Real, 1).hands_off(),
    script("autoinput", &[Autonomy, InputQueue], Core, Real, 1).hands_off(),
    script("autonomyseal", &[Autonomy, Settings], Full, Hook, 0).hands_off(),
    script("autonomysettings", &[Autonomy, Settings], Full, Hook, 0).hands_off(),
    script("autowindow", &[Autonomy, WindowAccess, Windows], Core, Hook, 2).hands_off(),
    script("awaywindow", &[WindowAccess, Windows], Full, Agent, 1).hands_off(),
    script("closedwindow", &[WindowAccess, Windows, Autonomy], Full, Agent, 2).hands_off(),
    script("barleak", &[Screenshots], Full, Agent, 1),
    script("browsers", &[Browser, AgentInput], Full, Agent, 1).hands_off(),
    script("changecost", &[Performance, Displays], Full, Agent, 1).manual(MEASURES),
    script("chrome", &[Browser, AgentInput], Full, Agent, 2).hands_off(),
    script("chrometakeover", &[Browser, Takeover], Full, Real, 2).hands_off(),
    script("claims", &[Windows], Full, Hook, 1).hands_off(),
    script("closetwindow", &[WindowAccess, Windows], Full, Hook, 1).hands_off(),
    script("clickescape", &[InputQueue, Windows], Full, Real, 1).hands_off(),
    script("coldflash", &[Windows, Browser], Full, Agent, 1).hands_off(),
    script("compactstate", &[Elements], Core, Agent, 1),
    script("control", &[Takeover], Full, Hook, 1).no_app().manual(NEEDS_APP),
    script("conversation", &[Takeover, WindowAccess], Full, Hook, 1),
    script("crashreport", &[Settings], Full, Hook, 0).hands_off(),
    script("cursormenu", &[Elements], Full, Agent, 1).hands_off(),
    script("demo", &[], Full, Hook, 3)
        .manual("it records the README's demo and writes docs/media/demo.gif"),
    script("diafocused", &[AgentInput, Browser], Full, Agent, 1)
        .user_acts("Keep typing in your browser window", "请在你的浏览器窗口里继续打字")
        .manual(
        "it needs your own browser in front: run it with E2E_BROWSER=\"Google Chrome\" E2E_CHROME=1 while a Chrome window of yours has focus; Dia skips until it is verified",
    ),
    script("diapress", &[AgentInput, Browser, Elements], Full, Agent, 1)
        .hands_off()
        .manual("it drives your own Dia: run it with E2E_DIA=1 from another app; it sets Dia's AXEnhancedUserInterface for a minute and, if Dia has a window of yours, brings Dia forward twice for a few seconds"),
    script("diaqueue", &[AgentInput, Browser, InputQueue], Full, Agent, 1)
        .hands_off()
        .manual("it drives your own Dia: run it with E2E_DIA=1 from another app; it brings Dia forward twice for a few seconds"),
    script("diarealclick", &[InputQueue, AgentInput, Browser], Full, Real, 1)
        .hands_off()
        .manual("it drives your own Dia: run it with E2E_DIA=1; it moves your pointer twice and brings Dia forward twice"),
    script("diashared", &[AgentInput, Browser], Full, Agent, 1)
        .user_acts("Keep typing in your Dia window", "请在你的 Dia 窗口里继续打字")
        .manual(
        "it drives your own Dia: run it with E2E_DIA=1 while you type in another Dia window",
    ),
    script("displaychange", &[Peek, Displays], Full, Hook, 2).hands_off(),
    script("displayspanel", &[Displays, Settings], Full, Hook, 1).hands_off(),
    script("electron", &[AgentInput, Windows, Browser], Full, Agent, 1).hands_off(),
    script("electronfront", &[AgentInput, Browser], Full, Agent, 1).hands_off(),
    script("endedaway", &[Displays, Windows], Full, Agent, 1).hands_off(),
    script("endedreason", &[Displays], Full, Agent, 1),
    script("endhandover", &[WindowAccess, Windows], Full, Hook, 3),
    script("endpanel", &[WindowAccess, Windows, Displays, Viewer], Full, Hook, 3).hands_off(),
    script("filedrag", &[InputQueue, AgentInput, Browser], Full, Real, 1).hands_off(),
    script("firstclick", &[Browser, AgentInput], Full, Agent, 1),
    script("flash", &[Performance, Windows], Full, Agent, 1).hands_off().manual(MEASURES),
    script("glow", &[InputQueue, InputMethod], Full, Hook, 1).hands_off(),
    script("handoverclicks", &[Browser, AgentInput, WindowAccess], Full, Agent, 1).hands_off(),
    script("handoverfront", &[WindowAccess, AgentInput], Full, Hook, 2),
    script("givesearch", &[Viewer, Windows], Full, Real, 1).hands_off(),
    script("handoverpopups", &[WindowAccess, AgentInput, InputQueue, Autonomy, Elements], Full, Real, 2).hands_off(),
    script("helpanswers", &[Takeover, WindowAccess], Full, Hook, 2).hands_off(),
    script("replykeys", &[Takeover], Full, Real, 2).hands_off(),
    script("helpcard", &[Takeover], Full, Hook, 1).hands_off(),
    script("holdmode", &[Displays], Full, Agent, 1),
    script("idlespare", &[Displays], Full, Real, 3).hands_off(),
    script("hover", &[AgentInput], Core, Agent, 1).hands_off(),
    script("ime", &[InputMethod, AgentInput], Core, Real, 1).hands_off(),
    script("inputfront", &[Windows, AgentInput], Full, Hook, 1).hands_off(),
    script("inputqueue", &[InputQueue], Full, Hook, 1).hands_off(),
    script("ioscd", &[Phones, Viewer], Full, Hook, 0).hands_off(),
    script("iosclean", &[Phones, Viewer], Full, Hook, 0).hands_off(),
    script("iosreplug", &[Phones, Viewer], Full, Agent, 0)
        .user_acts("Keep the cable connected until prompted", "请按提示操作，暂时不要拔线")
        .manual("it needs you to unplug and replug a USB iPhone on iOS 27 or later"),
    script("keys", &[AgentInput, Browser], Full, Agent, 1),
    script("lastapp", &[Displays, Windows], Full, Agent, 1),
    script("latedialog", &[AgentInput], Core, Agent, 1).hands_off(),
    script("latewindow", &[Windows], Full, Agent, 1).hands_off(),
    script("hiddenpopup", &[Windows], Full, Agent, 1).hands_off(),
    script("hiddenrecovery", &[Windows], Full, Agent, 1).hands_off(),
    script("launchflash", &[Windows], Full, Agent, 1).hands_off(),
    script("launchagain", &[Windows], Full, Agent, 1).hands_off(),
    script("launchfront", &[Windows], Full, Agent, 1).hands_off(),
    script("launchhere", &[Windows, ViewerInput], Full, Hook, 2).hands_off(),
    script("listdrag", &[AgentInput], Full, Agent, 1).hands_off(),
    script("load", &[Performance], Full, Agent, 12).hands_off().manual(MEASURES),
    script("loanfocus", &[InputQueue, Windows], Full, Hook, 1).hands_off(),
    script("mcpclients", &[Displays], Full, Agent, 0),
    script("mcporphan", &[Displays], Full, Agent, 0),
    script("mcpv1", &[Displays], Full, Agent, 1),
    script("menuchoice", &[Elements], Full, Hook, 1).hands_off(),
    script("menuclosed", &[Elements, Browser], Full, Agent, 1),
    script("menupress", &[Elements, InputQueue], Full, Real, 1).hands_off(),
    script("mirrorsafe", &[Displays], Full, Agent, 1),
    script("monitorbounce", &[Displays, Windows], Full, Agent, 1)
        .hands_off()
        .manual("it attaches a monitor beside the main screen: run it in a VM"),
    script("nativeclick", &[ViewerInput], Full, Real, 1).hands_off(),
    script("noscreen", &[InputQueue, Autonomy], Core, Hook, 1),
    script("oneclick", &[ViewerInput], Core, Real, 1).hands_off(),
    script("operate", &[Elements, AgentInput], Core, Agent, 2).hands_off(),
    script("openpanel", &[AgentInput, Elements], Full, Agent, 1).hands_off(),
    script("parksafe", &[Displays], Full, Agent, 2),
    script("edgemask", &[Displays, Windows], Full, Hook, 0),
    script("parkside", &[Displays, Settings], Full, Hook, 2),
    script("peekanim", &[Peek], Full, Hook, 2).hands_off(),
    script("peekhover", &[Peek], Core, Hook, 1).hands_off(),
    script("peekmisroute", &[Peek, Displays], Full, Hook, 1).hands_off(),
    script("peekrapid", &[Peek, Displays], Full, Hook, 4).hands_off(),
    script("perf", &[Performance], Full, Agent, 6).manual(MEASURES),
    script("placebrowser", &[Windows, Browser], Full, Agent, 1),
    script("placeheld", &[Windows], Full, Agent, 2),
    script("placefront", &[Windows, WindowAccess], Full, Hook, 3).hands_off(),
    script("placesize", &[Windows], Core, Agent, 1),
    script("onboarding", &[Settings], Full, Hook, 0).hands_off().env(&[("E2E_NOW", "1")]),
    script("popupanchor", &[Windows], Full, Agent, 2).hands_off(),
    script("pointer", &[Viewer], Full, Hook, 2)
        .manual("it records the Agent Pointer to judge by eye and checks nothing"),
    script("promptshome", &[Windows, InputQueue], Full, Real, 1).hands_off(),
    script("realfront", &[InputQueue, AgentInput, Browser], Full, Real, 1).hands_off(),
    script("realclick", &[InputQueue, AgentInput], Core, Real, 1).hands_off(),
    script("realdrag", &[InputQueue], Full, Real, 1).hands_off(),
    script("recording", &[Recording], Core, Hook, 1),
    script("reopened", &[Windows], Full, Agent, 1).hands_off(),
    script("reportissue", &[Settings], Full, Hook, 0).hands_off(),
    script("spacemove", &[Displays, Windows], Full, Hook, 2).hands_off(),
    script("reviewtyping", &[ViewerInput, Displays], Core, Real, 2).hands_off(),
    script("requestcontrol", &[Takeover], Full, Hook, 1).hands_off(),
    script("requestwindow", &[WindowAccess, Windows], Full, Hook, 2).hands_off(),
    script("restart", &[Displays, Windows], Full, Hook, 2).hands_off(),
    script("restarttakeback", &[Displays, Windows], Full, Hook, 2).hands_off(),
    script("robust", &[AgentInput, Windows, Screenshots, Takeover], Core, Hook, 2).hands_off(),
    script("run", &[ViewerInput, Peek, Settings], Full, Real, 4).hands_off().manual(
        "it quits the installed Agent Screen and moves your pointer: run it when the user is away or asks",
    ),
    script("samebundle", &[Windows], Full, Agent, 1).hands_off(),
    script("scrolljump", &[AgentInput, Browser], Full, Agent, 1),
    script("secondwindow", &[Windows], Full, Agent, 1).hands_off(),
    script("selectvalue", &[Elements, Browser], Full, Agent, 1),
    script("selfupdate", &[Release], Full, Hook, 3).no_app().hands_off().manual(
        "it needs SPARKLE_ED_KEY_FILE and builds the release bundle, which takes minutes",
    ),
    script("serials", &[Displays], Full, Agent, 6),
    script("sessiondisplays", &[Displays, Windows, WindowAccess], Full, Agent, 2),
    script("settings", &[Settings], Core, Hook, 0).hands_off().env(&[("E2E_NOW", "1")]),
    script("shared", &[AgentInput], Full, Hook, 1).hands_off(),
    script("sharedbrowser", &[AgentInput, Browser, Elements, InputQueue], Full, Real, 1).hands_off(),
    script("shotdiff", &[], Full, Agent, 0)
        .no_app()
        .manual("a tool: it compares two folders `shots` wrote, with no app"),
    script("shots", &[], Full, Hook, 1)
        .manual("a tool: it captures the app's surfaces for review and shotdiff"),
    script("signupcontrols", &[Elements, Browser], Full, Agent, 1),
    script("slowwindow", &[Windows, Browser], Full, Agent, 1).hands_off(),
    script("smoke", &[AgentInput, Screenshots], Full, Agent, 1).no_app().manual(NEEDS_APP),
    script("sound", &[Recording], Full, Agent, 1).hands_off(),
    script("spares", &[Displays], Core, Agent, 2),
    script("sparerepark", &[Displays], Full, Agent, 1).hands_off(),
    script("sparesize", &[Displays], Full, Agent, 2),
    script("sparewindow", &[Displays, Windows], Full, Agent, 6),
    script("staleelement", &[Elements, AgentInput], Full, Agent, 1).hands_off(),
    script("statusicon", &[Peek], Full, Agent, 1),
    script("stop", &[], Full, Agent, 0)
        .no_app()
        .manual("a tool: it quits a test instance a stopped script left running"),
    script("subtreestate", &[Elements], Full, Agent, 1).hands_off(),
    script("suite", &[], Full, Agent, 0).no_app().manual("a tool: it runs the others"),
    script("takeover", &[Takeover, ViewerInput], Core, Hook, 2).hands_off(),
    script("takeoverend", &[Takeover], Core, Hook, 1).hands_off(),
    script("timing", &[Performance, Displays], Full, Agent, 11).hands_off().manual(MEASURES),
    script("transit", &[WindowAccess, Windows, Displays], Full, Hook, 3),
    script("transitdock", &[WindowAccess, Windows, Displays], Full, Real, 3).hands_off(),
    script("turnfail", &[WindowAccess, Windows], Full, Hook, 3).hands_off(),
    script("turnplace", &[WindowAccess, Windows], Full, Hook, 3),
    script("siblings", &[AgentInput, Windows], Core, Agent, 1).hands_off(),
    script("twowindows", &[AgentInput], Core, Agent, 1).hands_off(),
    script("typedrops", &[AgentInput, Browser], Full, Agent, 1),
    script("unheldwindow", &[WindowAccess, Windows, Autonomy], Full, Hook, 3).hands_off(),
    script("unmirror", &[Displays], Full, Agent, 4).hands_off(),
    script("updatecard", &[Displays], Full, Hook, 3),
    script("updatechannel", &[Settings], Full, Hook, 0).hands_off(),
    script("phoneadd", &[Phones, Peek], Core, Hook, 0).hands_off(),
    script("phonescreen", &[Phones, Takeover], Core, Hook, 0).hands_off(),
    script("phonesetup", &[Phones, Peek, Viewer], Core, Hook, 0).hands_off(),
    script("phoneviewer", &[Phones, Viewer], Core, Hook, 0).hands_off(),
    script("panelfront", &[Windows, AgentInput], Full, Agent, 1).hands_off(),
    script("panelshadow", &[Peek, Viewer, Settings], Core, Hook, 0).hands_off(),
    script("userscreens", &[Autonomy, Settings, Displays], Full, Hook, 0).hands_off(),
    script("viewerchatlist", &[ViewerInput], Core, Real, 1).hands_off(),
    script("viewerdrag", &[ViewerInput], Full, Real, 2).hands_off(),
    script("viewerheader", &[Viewer, Takeover], Full, Hook, 2).hands_off(),
    script("viewerime", &[InputMethod, ViewerInput], Core, Hook, 2).hands_off(),
    script("viewerkey", &[ViewerInput], Full, Hook, 2),
    script("viewerpicture", &[Viewer, Screenshots, Displays], Core, Hook, 3),
    script("viewerpopup", &[ViewerInput], Core, Real, 2).hands_off(),
    script("viewerqt", &[ViewerInput], Core, Real, 1).hands_off(),
    script("viewersidebar", &[Viewer], Full, Hook, 4),
    script("viewerwetype", &[InputMethod, ViewerInput], Core, Real, 1).hands_off(),
    script("waitchange", &[Elements], Full, Agent, 1),
    script("wallpapers", &[Settings, Displays], Full, Hook, 1),
    script("warmspare", &[Displays], Full, Agent, 3),
    script("webdrag", &[Browser, AgentInput, InputQueue, Elements], Core, Hook, 1).hands_off(),
    script("webpreview", &[Viewer, Screenshots, Displays], Full, Agent, 1),
    script("windowaccess", &[WindowAccess], Core, Hook, 2),
    script("windowturn", &[WindowAccess, Windows], Full, Hook, 3).hands_off(),
    script("yoloinput", &[Autonomy, InputQueue], Full, Real, 1).hands_off().manual(HOLDS_KEYS),
];

pub fn find(name: &str) -> Option<&'static Script> {
    SCRIPTS.iter().find(|s| s.name == name)
}

/// Whether the script's sign asks the user to keep their hands off. A name
/// the manifest doesn't know asks too.
pub fn hands_off(name: &str) -> bool {
    find(name).is_none_or(|s| s.hands_off)
}

/// What the script's sign asks the user to do during the run, if anything.
pub fn user_acts(name: &str) -> Option<&'static str> {
    if name == "viewerchatlist" && std::env::args().nth(1).as_deref() == Some("hand") {
        return Some(crate::t("Click a row when prompted", "按提示点击列表行"));
    }
    find(name)
        .and_then(|s| s.user_acts)
        .map(|(en, zh)| crate::t(en, zh))
}

/// Whether `run` builds the debug app for the script.
pub fn needs_app(name: &str) -> bool {
    find(name).is_none_or(|s| s.app)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn files() -> BTreeSet<String> {
        let bin = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/bin");
        fs_err::read_dir(bin)
            .unwrap()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().is_some_and(|x| x == "rs"))
            .filter_map(|p| p.file_stem().map(|s| s.to_string_lossy().into_owned()))
            .collect()
    }

    /// A script without an entry would never be picked, and a renamed one
    /// would lose its hands-off sign.
    #[test]
    fn every_script_has_one_entry_and_every_entry_a_script() {
        let files = files();
        let entries: BTreeSet<String> = SCRIPTS.iter().map(|s| s.name.to_string()).collect();
        let unlisted: Vec<_> = files.difference(&entries).collect();
        let gone: Vec<_> = entries.difference(&files).collect();
        assert!(
            unlisted.is_empty(),
            "no manifest entry for src/bin/{unlisted:?}: add one to SCRIPTS in manifest.rs"
        );
        assert!(
            gone.is_empty(),
            "manifest entries with no file in src/bin: {gone:?}"
        );
        assert_eq!(entries.len(), SCRIPTS.len(), "a script is listed twice");
    }

    /// Cargo links and starts a test program for every script Cargo.toml
    /// doesn't exempt, and never runs the tests of one it does.
    #[test]
    fn only_scripts_with_unit_tests_get_a_test_program() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let cargo = fs_err::read_to_string(root.join("Cargo.toml")).unwrap();
        for name in files() {
            let script = root.join(format!("src/bin/{name}.rs"));
            let modules = fs_err::read_dir(script.with_extension(""))
                .into_iter()
                .flatten()
                .map(|e| e.unwrap().path());
            let tested = std::iter::once(script)
                .chain(modules)
                .any(|p| fs_err::read_to_string(p).unwrap().contains("#[test]"));
            let entry = format!("{{ name = \"{name}\", test = false, bench = false }}");
            assert_eq!(
                cargo.contains(&entry),
                !tested,
                "tests/e2e/Cargo.toml's `bin` list holds exactly the scripts \
                 without a #[test]; add or remove `{entry},`"
            );
        }
    }

    #[test]
    fn every_script_the_suite_runs_covers_an_area() {
        for s in SCRIPTS.iter().filter(|s| s.tier != Tier::Manual) {
            assert!(!s.areas.is_empty(), "{} covers no area", s.name);
        }
    }

    #[test]
    fn a_manual_script_says_why() {
        for s in SCRIPTS {
            assert_eq!(s.tier == Tier::Manual, !s.note.is_empty(), "{}", s.name);
        }
    }

    /// The core tier reaches every area the suite has a script for.
    #[test]
    fn the_core_tier_covers_every_area() {
        for &area in Area::ALL {
            let runs = |tier| SCRIPTS.iter().any(|s| s.tier == tier && s.covers(area));
            assert!(
                runs(Core) || !runs(Full),
                "no core script covers {}",
                area.name()
            );
        }
    }

    /// AGENTS.md asks for a line per script in docs/DEVELOPMENT.md. The
    /// list there is grouped by area: a `# area: …` line, then its scripts.
    #[test]
    fn the_docs_list_every_script_under_its_first_area() {
        let doc = fs_err::read_to_string(crate::root().join("docs/DEVELOPMENT.md")).unwrap();
        let mut area = None;
        let mut grouped = std::collections::BTreeMap::new();
        let mut mentioned = BTreeSet::new();
        for line in doc.lines() {
            if line.starts_with("```") {
                area = None;
            } else if let Some(heading) = line.strip_prefix("# ") {
                area = heading
                    .split_once(": ")
                    .and_then(|(name, _)| Area::named(name));
            } else if let Some(name) = line
                .split_once("cargo e2e ")
                .map(|(_, rest)| rest.split(|c: char| !c.is_ascii_alphanumeric()).next())
                // `cargo suite` is the alias for the suite script.
                .or_else(|| line.contains("cargo suite").then_some(Some("suite")))
            {
                let name = name.unwrap_or_default().to_string();
                if let Some(area) = area {
                    grouped.entry(name.clone()).or_insert(area);
                }
                mentioned.insert(name);
            }
        }
        for s in SCRIPTS {
            assert!(
                mentioned.contains(s.name),
                "docs/DEVELOPMENT.md has no `cargo e2e {}` line (`cargo suite` for the suite)",
                s.name
            );
            if let Some(&first) = s.areas.first() {
                assert_eq!(
                    grouped.get(s.name).map(|a| a.name()),
                    Some(first.name()),
                    "docs/DEVELOPMENT.md should list {} under `# {}: …`",
                    s.name,
                    first.name()
                );
            }
        }
    }

    #[test]
    fn area_names_round_trip() {
        for &area in Area::ALL {
            assert_eq!(Area::named(area.name()), Some(area));
        }
        assert_eq!(Area::named("nothing"), None);
    }

    /// The scripts' own doc comments say which need an instance or take the
    /// pointer; `run` takes these facts from the manifest.
    #[test]
    fn the_sign_and_the_build_follow_the_manifest() {
        assert!(hands_off("oneclick"));
        assert!(!hands_off("compactstate"));
        assert!(hands_off("a script nobody listed"));
        assert!(needs_app("takeover"));
        for name in ["control", "selfupdate", "smoke", "stop", "suite"] {
            assert!(!needs_app(name), "{name}");
        }
    }

    /// Any script that moves the pointer/keyboard via `hid`, switches the user's
    /// input source via `plain_keyboard`, allows a window on the user's screen
    /// via `allow_on_your_screen`, or can flash the main display via
    /// `AGENTSCREEN_KEEP_CONNECT_POLICY` must be marked `hands_off` so
    /// `--while-you-work` skips it.
    #[test]
    fn hands_off_covers_scripts_that_touch_screen_or_input() {
        let bin_dir = crate::root().join("tests/e2e/src/bin");
        let markers = [
            "allow_on_your_screen(",
            "hid(",
            "plain_keyboard(",
            "AGENTSCREEN_KEEP_CONNECT_POLICY",
        ];
        for s in SCRIPTS {
            if s.hands_off || s.name == "suite" {
                continue;
            }
            let path = bin_dir.join(format!("{}.rs", s.name));
            let text = fs_err::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
            for marker in markers {
                assert!(
                    !text.contains(marker),
                    "{} calls `{marker}` but is not marked `.hands_off()` in manifest.rs",
                    s.name
                );
            }
        }
    }
}
