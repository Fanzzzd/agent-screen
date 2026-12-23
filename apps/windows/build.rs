use image::codecs::ico::{IcoEncoder, IcoFrame};
use image::{ExtendedColorType, imageops::FilterType};
use std::path::PathBuf;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo:rerun-if-env-changed=AGENTSCREEN_VERSION");
    let version = std::env::var("AGENTSCREEN_VERSION")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| env!("CARGO_PKG_VERSION").into());
    if !version
        .bytes()
        .all(|c| c.is_ascii_alphanumeric() || b".-+".contains(&c))
    {
        return Err("invalid AGENTSCREEN_VERSION".into());
    }
    println!("cargo:rustc-env=AGENTSCREEN_BUILD_VERSION={version}");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return Ok(());
    }
    let output = PathBuf::from(std::env::var_os("OUT_DIR").ok_or("missing OUT_DIR")?);
    let icon = output.join("agent-screen.ico");
    println!("cargo:rerun-if-changed=../../crates/ui/assets/app-icon.png");
    let original = image::load_from_memory(include_bytes!("../../crates/ui/assets/app-icon.png"))?;
    let frames = [16, 20, 24, 32, 40, 48, 64, 128, 256]
        .into_iter()
        .map(|size| {
            let pixels = original
                .resize_exact(size, size, FilterType::Lanczos3)
                .into_rgba8();
            IcoFrame::as_png(&pixels, size, size, ExtendedColorType::Rgba8)
        })
        .collect::<Result<Vec<_>, _>>()?;
    IcoEncoder::new(fs_err::File::create(&icon)?).encode_images(&frames)?;
    // VERSIONINFO has four 16-bit fields. The string entries retain the full nightly suffix.
    let base = version.split(['-', '+']).next().ok_or("missing version")?;
    let parts = base
        .split('.')
        .map(str::parse::<u16>)
        .collect::<Result<Vec<_>, _>>()?;
    let [major, minor, patch] = parts.as_slice() else {
        return Err("expected major.minor.patch".into());
    };
    let numeric = format!("{major},{minor},{patch},0");
    let rc = output.join("app.rc");
    let path = icon.to_string_lossy().replace('\\', "/");
    fs_err::write(
        &rc,
        format!(
            r#"1 ICON "{path}"
1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
FILEOS 0x40004
FILETYPE 1
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "FileDescription", "Agent Screen\0"
            VALUE "ProductName", "Agent Screen\0"
            VALUE "FileVersion", "{version}\0"
            VALUE "ProductVersion", "{version}\0"
            VALUE "OriginalFilename", "agent-screen-windows.exe\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x0409, 1200
    END
END
"#
        ),
    )?;
    embed_resource::compile_for(rc, ["agent-screen-windows"], embed_resource::NONE)
        .manifest_required()?;
    Ok(())
}
