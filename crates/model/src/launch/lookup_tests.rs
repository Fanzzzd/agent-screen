use super::lookup::{
    AppCandidate, AppLookup, AppLookupError, InstalledBundle, find_app, resolve_app,
};
use crate::host::{Path, PathBuf};

fn path_key(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/").to_lowercase()
}

struct FakeMac {
    bundles: Vec<InstalledBundle>,
    ids: Vec<(&'static str, &'static str)>,
    names: Vec<(&'static str, &'static str)>,
}

impl FakeMac {
    fn bundle(
        path: &str,
        bundle_id: Option<&str>,
        display_name: Option<&str>,
        bundle_name: Option<&str>,
    ) -> InstalledBundle {
        InstalledBundle {
            path: PathBuf::from(path),
            bundle_id: bundle_id.map(String::from),
            display_name: display_name.map(String::from),
            bundle_name: bundle_name.map(String::from),
        }
    }
}

impl AppLookup for FakeMac {
    fn by_bundle_id(&self, id: &str) -> Option<PathBuf> {
        self.ids
            .iter()
            .find(|(i, _)| i.eq_ignore_ascii_case(id))
            .map(|(_, p)| PathBuf::from(p))
    }

    fn bundle_at(&self, path: &Path) -> Option<PathBuf> {
        let wanted = path_key(path);
        self.bundles
            .iter()
            .find(|b| path_key(&b.path) == wanted)
            .map(|b| b.path.clone())
    }

    fn by_name(&self, name: &str) -> Option<PathBuf> {
        self.names
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, p)| PathBuf::from(p))
    }

    fn bundles_in(&self, folder: &Path) -> Vec<InstalledBundle> {
        let wanted = path_key(folder);
        self.bundles
            .iter()
            .filter(|b| b.path.parent().is_some_and(|p| path_key(p) == wanted))
            .cloned()
            .collect()
    }
}

const CHROME: &str = "/Applications/Google Chrome.app";
const TEXTEDIT: &str = "/System/Applications/TextEdit.app";
const VSCODE: &str = "/Applications/Visual Studio Code.app";
const WECOM: &str = "/Applications/企业微信.app";

fn rich_mac() -> FakeMac {
    FakeMac {
        bundles: vec![
            FakeMac::bundle(
                CHROME,
                Some("com.google.Chrome"),
                Some("Google Chrome"),
                Some("Chrome"),
            ),
            FakeMac::bundle(
                TEXTEDIT,
                Some("com.apple.TextEdit"),
                Some("TextEdit"),
                Some("TextEdit"),
            ),
            FakeMac::bundle(
                VSCODE,
                Some("com.microsoft.VSCode"),
                Some("Visual Studio Code"),
                Some("Code"),
            ),
            FakeMac::bundle(WECOM, Some("com.tencent.WeWorkMac"), Some("企业微信"), None),
            FakeMac::bundle(
                "/Applications/My-Tool.app",
                Some("com.example.my-tool"),
                Some("My Tool"),
                Some("MyTool"),
            ),
            FakeMac::bundle(
                "/Applications/Custom Name.app",
                Some("com.example.custom"),
                Some("Pretty App"),
                Some("ShortAlias"),
            ),
            FakeMac::bundle(
                "/Applications/Foo Bar.app",
                Some("com.a.foobar"),
                Some("Foo Bar"),
                None,
            ),
            FakeMac::bundle(
                "/Applications/Foo-Bar.app",
                Some("com.b.foobar"),
                Some("Foo-Bar"),
                None,
            ),
            FakeMac::bundle(
                "/tmp/build/Chrome.app",
                Some("com.dev.chrome"),
                Some("Chrome"),
                Some("Chrome"),
            ),
        ],
        ids: vec![
            ("com.google.Chrome", CHROME),
            ("com.apple.TextEdit", TEXTEDIT),
            ("com.microsoft.VSCode", VSCODE),
            ("com.tencent.WeWorkMac", WECOM),
        ],
        names: vec![("OddApp", "/Volumes/Work/OddApp.app")],
    }
}

#[test]
fn explicit_path_and_bundle_id_take_priority_without_fallback() {
    let mac = rich_mac();
    assert_eq!(
        resolve_app("/tmp/build/Chrome.app", "/Users/me", &mac),
        Ok(PathBuf::from("/tmp/build/Chrome.app"))
    );
    assert_eq!(
        resolve_app("/tmp/build/Missing.app", "/Users/me", &mac),
        Err(AppLookupError::NotFound)
    );
    assert_eq!(
        resolve_app("com.google.Chrome", "/Users/me", &mac),
        Ok(PathBuf::from(CHROME))
    );
    assert_eq!(
        resolve_app("com.microsoft.VSCode", "/Users/me", &mac),
        Ok(PathBuf::from(VSCODE))
    );
}

#[test]
fn exact_folder_and_launch_services_beat_fallback() {
    let mut mac = rich_mac();
    mac.bundles.push(FakeMac::bundle(
        "/Applications/Chrome.app",
        Some("com.custom.chrome"),
        Some("Chrome"),
        Some("Chrome"),
    ));
    assert_eq!(
        resolve_app("Chrome", "/Users/me", &mac),
        Ok(PathBuf::from("/Applications/Chrome.app"))
    );
    assert_eq!(
        resolve_app("OddApp", "/Users/me", &mac),
        Ok(PathBuf::from("/Volumes/Work/OddApp.app"))
    );
}

#[test]
fn resolves_common_short_names_and_normalized_names() {
    let mac = rich_mac();
    for query in [
        "Chrome",
        "chrome",
        "CHROME",
        "Chrome.app",
        "google chrome",
        "google-chrome",
    ] {
        assert_eq!(
            resolve_app(query, "/Users/me", &mac),
            Ok(PathBuf::from(CHROME)),
            "{query}"
        );
    }
    for query in [
        "text edit",
        "Text Edit",
        "text-edit",
        "text_edit",
        "TEXTEDIT",
    ] {
        assert_eq!(
            resolve_app(query, "/Users/me", &mac),
            Ok(PathBuf::from(TEXTEDIT)),
            "{query}"
        );
    }
    for query in [
        "vscode",
        "VS Code",
        "vs-code",
        "vs_code",
        "code",
        "Code",
        "visual studio code",
    ] {
        assert_eq!(
            resolve_app(query, "/Users/me", &mac),
            Ok(PathBuf::from(VSCODE)),
            "{query}"
        );
    }
    for query in ["wecom", "WeCom", "wxwork"] {
        assert_eq!(
            resolve_app(query, "/Users/me", &mac),
            Ok(PathBuf::from(WECOM)),
            "{query}"
        );
    }
    assert_eq!(
        resolve_app("pretty-app", "/Users/me", &mac),
        Ok(PathBuf::from("/Applications/Custom Name.app"))
    );
    assert_eq!(
        resolve_app("short alias", "/Users/me", &mac),
        Ok(PathBuf::from("/Applications/Custom Name.app"))
    );
    assert_eq!(
        resolve_app("my tool", "/Users/me", &mac),
        Ok(PathBuf::from("/Applications/My-Tool.app"))
    );
}

#[test]
fn aliases_resolve_from_installed_bundles_even_without_launch_services_and_never_invent_missing() {
    let mac = FakeMac {
        bundles: vec![FakeMac::bundle(
            VSCODE,
            Some("com.microsoft.VSCode"),
            Some("Visual Studio Code"),
            Some("Code"),
        )],
        ids: vec![],
        names: vec![],
    };
    assert_eq!(
        resolve_app("VS Code", "/Users/me", &mac),
        Ok(PathBuf::from(VSCODE))
    );
    for missing in [
        "Chrome", "slack", "firefox", "cursor", "zed", "ghostty", "brave", "arc",
    ] {
        assert_eq!(
            resolve_app(missing, "/Users/me", &mac),
            Err(AppLookupError::NotFound),
            "{missing}"
        );
    }
}

#[test]
fn ambiguous_normalized_matches_return_candidates_instead_of_guessing() {
    let mac = rich_mac();
    assert_eq!(
        resolve_app("Foo Bar", "/Users/me", &mac),
        Ok(PathBuf::from("/Applications/Foo Bar.app"))
    );
    assert_eq!(
        resolve_app("Foo-Bar", "/Users/me", &mac),
        Ok(PathBuf::from("/Applications/Foo-Bar.app"))
    );
    let err = resolve_app("foo_bar", "/Users/me", &mac).expect_err("must be ambiguous");
    assert_eq!(
        err,
        AppLookupError::Ambiguous(vec![
            AppCandidate {
                name: "Foo Bar".into(),
                path: PathBuf::from("/Applications/Foo Bar.app"),
                bundle_id: Some("com.a.foobar".into()),
            },
            AppCandidate {
                name: "Foo-Bar".into(),
                path: PathBuf::from("/Applications/Foo-Bar.app"),
                bundle_id: Some("com.b.foobar".into()),
            },
        ])
    );
    assert_eq!(find_app("foo_bar", "/Users/me", &mac), None);
}

#[test]
fn alias_and_exact_name_refuse_duplicate_installations_even_with_launch_services() {
    let mac = FakeMac {
        bundles: vec![
            FakeMac::bundle(
                "/Applications/Google Chrome.app",
                Some("com.google.Chrome"),
                Some("Google Chrome"),
                Some("Chrome"),
            ),
            FakeMac::bundle(
                "/Users/me/Applications/Google Chrome.app",
                Some("com.google.Chrome"),
                Some("Google Chrome"),
                Some("Chrome"),
            ),
        ],
        ids: vec![("com.google.Chrome", "/Applications/Google Chrome.app")],
        names: vec![
            ("Chrome", "/Applications/Google Chrome.app"),
            ("Google Chrome", "/Applications/Google Chrome.app"),
        ],
    };
    let expected = AppLookupError::Ambiguous(vec![
        AppCandidate {
            name: "Google Chrome".into(),
            path: PathBuf::from("/Applications/Google Chrome.app"),
            bundle_id: Some("com.google.Chrome".into()),
        },
        AppCandidate {
            name: "Google Chrome".into(),
            path: PathBuf::from("/Users/me/Applications/Google Chrome.app"),
            bundle_id: Some("com.google.Chrome".into()),
        },
    ]);
    assert_eq!(
        resolve_app("Chrome", "/Users/me", &mac),
        Err(expected.clone())
    );
    assert_eq!(
        resolve_app("Google Chrome", "/Users/me", &mac),
        Err(expected)
    );
}

#[test]
fn unknown_and_empty_queries_return_not_found_and_duplicate_folders_deduplicate() {
    let mac = rich_mac();
    for query in ["", "   ", "---", "___", ".app", "NoSuchApp", "foo/bar"] {
        assert_eq!(
            resolve_app(query, "/Users/me", &mac),
            Err(AppLookupError::NotFound),
            "{query:?}"
        );
    }
    assert_eq!(
        resolve_app("my_tool", "/", &mac),
        Ok(PathBuf::from("/Applications/My-Tool.app"))
    );
}
