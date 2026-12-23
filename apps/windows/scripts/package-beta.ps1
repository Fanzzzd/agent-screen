<#
.SYNOPSIS
    Build and package an unsigned x86_64 Windows Preview archive for Agent Screen.
.DESCRIPTION
    Builds `agent-screen-windows` in release mode on Windows x64, stages the
    binary, SudoVDA helper scripts, beta guide, and license notices into a
    zip archive, and writes a matching SHA-256 checksum file.
.PARAMETER OutputDir
    Destination directory for the zip archive and .sha256 file (default: dist).
.PARAMETER Version
    Stable or nightly release version. Defaults to AGENTSCREEN_VERSION or the manifest.
.PARAMETER Profile
    Use debug for a smoke test with CI's existing dependencies.
.PARAMETER SkipBuild
    Package an already-built `target/release/agent-screen-windows.exe` without
    invoking `cargo build`.
#>
[CmdletBinding()]
param(
    [string]$OutputDir = "dist",
    [switch]$SkipBuild,
    [string]$Version = $env:AGENTSCREEN_VERSION,
    [ValidateSet("release", "debug")][string]$Profile = "release"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path
$previousVersion = $env:AGENTSCREEN_VERSION
$stageDir = $null
Push-Location $repoRoot
try {
    $cargoToml = Get-Content -LiteralPath "apps/windows/Cargo.toml" -Raw
    if ($cargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
        throw "Could not parse version from apps/windows/Cargo.toml."
    }
    if (-not $Version) { $Version = $Matches[1] }
    if ($Version -cnotmatch '^\d+\.\d+\.\d+(-nightly\.\d+\.\d+)?$') {
        throw "Invalid package version: $Version."
    }
    if ($env:PROCESSOR_ARCHITECTURE -ne "AMD64") { throw "Requires Windows x64." }
    $env:AGENTSCREEN_VERSION = $Version

    if (-not $SkipBuild) {
        $cargoProfile = if ($Profile -eq "debug") { "dev" } else { "release" }
        & cargo build --profile $cargoProfile --locked -p agent-screen-windows
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build failed with exit code $LASTEXITCODE."
        }
    }

    $target = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "target" }
    $exePath = Join-Path $target "$Profile\agent-screen-windows.exe"
    if (-not (Test-Path -LiteralPath $exePath -PathType Leaf)) {
        throw "Built binary not found at $exePath."
    }

    $distRoot = if ([System.IO.Path]::IsPathRooted($OutputDir)) {
        $OutputDir
    } else {
        Join-Path $repoRoot $OutputDir
    }
    New-Item -ItemType Directory -Path $distRoot -Force | Out-Null

    $bundleName = "AgentScreen-$Version-windows-x86_64-preview"
    $stageDir = Join-Path ([IO.Path]::GetTempPath()) ([IO.Path]::GetRandomFileName())
    New-Item -ItemType Directory -Path (Join-Path $stageDir "scripts") -Force | Out-Null

    Copy-Item -LiteralPath $exePath -Destination (Join-Path $stageDir "agent-screen-windows.exe")
    Copy-Item -LiteralPath "apps/windows/scripts/install-shortcut.ps1" -Destination (Join-Path $stageDir "scripts/install-shortcut.ps1")
    Copy-Item -LiteralPath "apps/windows/scripts/install-sudovda.ps1" -Destination (Join-Path $stageDir "scripts/install-sudovda.ps1")
    Copy-Item -LiteralPath "apps/windows/scripts/uninstall-sudovda.ps1" -Destination (Join-Path $stageDir "scripts/uninstall-sudovda.ps1")
    Copy-Item -LiteralPath "docs/windows-beta.md" -Destination (Join-Path $stageDir "WINDOWS_BETA.md")
    Copy-Item -LiteralPath "LICENSE" -Destination (Join-Path $stageDir "LICENSE")
    Copy-Item -LiteralPath "THIRD_PARTY_NOTICES.md" -Destination (Join-Path $stageDir "THIRD_PARTY_NOTICES.md")

    Copy-Item -LiteralPath "apps/macos/resources/webpki-roots-LICENSE.txt" -Destination $stageDir
    "Windows Preview. The executable is unsigned. SudoVDA is test-signed and must be installed separately. See WINDOWS_BETA.md." |
        Set-Content -LiteralPath (Join-Path $stageDir "PREVIEW.txt") -Encoding Ascii

    $zipPath = Join-Path $distRoot "$bundleName.zip"
    Compress-Archive -Path (Join-Path $stageDir "*") -DestinationPath $zipPath -Force

    $hash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $shaPath = "$zipPath.sha256"
    [IO.File]::WriteAllText($shaPath, "$hash  $bundleName.zip`n", [Text.Encoding]::ASCII)
    $actual = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ((Get-Content -LiteralPath $shaPath -Raw) -cne "$actual  $bundleName.zip`n") {
        throw "Checksum mismatch for $zipPath."
    }
    $smoke = Join-Path $stageDir "unpacked"
    Expand-Archive -LiteralPath $zipPath -DestinationPath $smoke
    $exe = Join-Path $smoke "agent-screen-windows.exe"
    $reported = & $exe --version
    if ($LASTEXITCODE -ne 0 -or $reported -notlike "AgentScreen $Version (*") {
        throw "Unexpected CLI version: $reported."
    }
    $info = (Get-Item -LiteralPath $exe).VersionInfo
    if ($info.FileVersion -ne $Version -or $info.ProductVersion -ne $Version) {
        throw "Executable version metadata does not match $Version."
    }

    Write-Host "Packaged: $zipPath"
    Write-Host "SHA-256:  $hash"
} finally {
    $env:AGENTSCREEN_VERSION = $previousVersion
    Pop-Location
    if ($stageDir -and (Test-Path -LiteralPath $stageDir)) {
        Remove-Item -LiteralPath $stageDir -Recurse -Force
    }
}
