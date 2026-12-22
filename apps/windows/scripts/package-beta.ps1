<#
.SYNOPSIS
    Build and package an unsigned Windows Beta archive for Agent Screen.
.DESCRIPTION
    Builds `agent-screen-windows` in release mode on Windows x64, stages the
    binary, SudoVDA helper scripts, beta guide, and license notices into a
    zip archive, and writes a matching SHA-256 checksum file.
.PARAMETER OutputDir
    Destination directory for the zip archive and .sha256 file (default: dist).
.PARAMETER SkipBuild
    Package an already-built `target/release/agent-screen-windows.exe` without
    invoking `cargo build`.
#>
[CmdletBinding()]
param(
    [string]$OutputDir = "dist",
    [switch]$SkipBuild
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..\..\..")).Path
Push-Location $repoRoot
try {
    $cargoToml = Get-Content -LiteralPath "apps/windows/Cargo.toml" -Raw
    if ($cargoToml -notmatch '(?m)^version\s*=\s*"([^"]+)"') {
        throw "Could not parse version from apps/windows/Cargo.toml."
    }
    $version = $Matches[1]

    if (-not $SkipBuild) {
        & cargo build --release --locked -p agent-screen-windows
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release failed with exit code $LASTEXITCODE."
        }
    }

    $exePath = Join-Path $repoRoot "target\release\agent-screen-windows.exe"
    if (-not (Test-Path -LiteralPath $exePath -PathType Leaf)) {
        throw "Built binary not found at $exePath."
    }

    $distRoot = if ([System.IO.Path]::IsPathRooted($OutputDir)) {
        $OutputDir
    } else {
        Join-Path $repoRoot $OutputDir
    }
    New-Item -ItemType Directory -Path $distRoot -Force | Out-Null

    $arch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64") { "arm64" } else { "x86_64" }
    $bundleName = "agent-screen-windows-$version-$arch"
    $stageDir = Join-Path $distRoot $bundleName
    if (Test-Path -LiteralPath $stageDir) {
        Remove-Item -LiteralPath $stageDir -Recurse -Force
    }
    New-Item -ItemType Directory -Path (Join-Path $stageDir "scripts") -Force | Out-Null

    Copy-Item -LiteralPath $exePath -Destination (Join-Path $stageDir "agent-screen-windows.exe")
    Copy-Item -LiteralPath "apps/windows/scripts/install-shortcut.ps1" -Destination (Join-Path $stageDir "scripts/install-shortcut.ps1")
    Copy-Item -LiteralPath "apps/windows/scripts/install-sudovda.ps1" -Destination (Join-Path $stageDir "scripts/install-sudovda.ps1")
    Copy-Item -LiteralPath "apps/windows/scripts/uninstall-sudovda.ps1" -Destination (Join-Path $stageDir "scripts/uninstall-sudovda.ps1")
    Copy-Item -LiteralPath "docs/windows-beta.md" -Destination (Join-Path $stageDir "WINDOWS_BETA.md")
    Copy-Item -LiteralPath "LICENSE" -Destination (Join-Path $stageDir "LICENSE")
    Copy-Item -LiteralPath "THIRD_PARTY_NOTICES.md" -Destination (Join-Path $stageDir "THIRD_PARTY_NOTICES.md")

    $zipPath = Join-Path $distRoot "$bundleName.zip"
    if (Test-Path -LiteralPath $zipPath) {
        Remove-Item -LiteralPath $zipPath -Force
    }
    Compress-Archive -Path (Join-Path $stageDir "*") -DestinationPath $zipPath -Force

    $hash = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash.ToLowerInvariant()
    $shaPath = "$zipPath.sha256"
    "$hash  $bundleName.zip" | Set-Content -LiteralPath $shaPath -Encoding Ascii

    Write-Host "Packaged: $zipPath"
    Write-Host "SHA-256:  $hash"
} finally {
    Pop-Location
}
