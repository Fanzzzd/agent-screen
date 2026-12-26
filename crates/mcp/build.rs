use std::io::Write;

fn directive(text: std::fmt::Arguments<'_>) {
    let mut out = std::io::stdout().lock();
    // A closed stdout means cargo is gone; there is nobody left to tell.
    writeln!(out, "{text}").ok();
}

fn main() {
    // A Nightly build's version, which release.sh stamps into the bundle
    // too (ADR 0012): diagnostics, crash reports and Settings name it in
    // place of the crate's. Empty for every other build.
    directive(format_args!(
        "cargo:rerun-if-env-changed=AGENTSCREEN_VERSION"
    ));
    directive(format_args!(
        "cargo:rustc-env=AGENTSCREEN_STAMPED_VERSION={}",
        std::env::var("AGENTSCREEN_VERSION").unwrap_or_default()
    ));
    // The commit comes from the app (`diagnostics::set_revision`): it changes
    // with every edit, and would rebuild this crate each time.
    for name in ["PROFILE", "TARGET"] {
        directive(format_args!(
            "cargo:rustc-env=AGENTSCREEN_{name}={}",
            std::env::var(name).unwrap_or_else(|_| "unknown".into())
        ));
    }
}
