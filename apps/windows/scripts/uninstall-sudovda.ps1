<#
.SYNOPSIS
    Remove the SudoVDA virtual display driver installed for Agent Screen Windows Beta.
.DESCRIPTION
    Finds installed SudoVDA OEM INF driver packages via `pnputil /enum-drivers`,
    removes each matching package with `/uninstall /force`, and optionally disables
    Windows Test Signing.
.PARAMETER DisableTestSigning
    Run `bcdedit /set testsigning off` after removing the driver.
.PARAMETER PurgeState
    Also delete `%LOCALAPPDATA%\AgentScreen` (SQLite state and DPAPI-sealed settings).
#>
[CmdletBinding(SupportsShouldProcess)]
param(
    [switch]$DisableTestSigning,
    [switch]$PurgeState
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$principal = New-Object Security.Principal.WindowsPrincipal(
    [Security.Principal.WindowsIdentity]::GetCurrent()
)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw "Run uninstall-sudovda.ps1 from an elevated Administrator PowerShell prompt."
}

$raw = (& pnputil /enum-drivers) -join "`n"
$blocks = $raw -split "(?m)^\s*$"
$removed = 0

foreach ($block in $blocks) {
    if ($block -match "(?i)sudovda") {
        if ($block -match "(?im)Published Name\s*:\s*(oem\d+\.inf)") {
            $oemInf = $Matches[1]
            if ($PSCmdlet.ShouldProcess($oemInf, "Uninstall and delete SudoVDA driver package")) {
                & pnputil /delete-driver $oemInf /uninstall /force
                if ($LASTEXITCODE -ne 0) {
                    throw "pnputil /delete-driver $oemInf failed with exit code $LASTEXITCODE."
                }
                $removed += 1
            }
        }
    }
}

if ($removed -eq 0) {
    Write-Host "No SudoVDA driver packages found in the Windows driver store."
} else {
    Write-Host "Removed $removed SudoVDA driver package(s)."
}

if ($DisableTestSigning) {
    if ($PSCmdlet.ShouldProcess("BCD", "Disable Windows Test Signing (bcdedit /set testsigning off)")) {
        & bcdedit /set testsigning off
        if ($LASTEXITCODE -ne 0) {
            throw "bcdedit /set testsigning off failed with exit code $LASTEXITCODE."
        }
        Write-Warning "Test Signing disabled. Reboot Windows to return to standard driver enforcement."
    }
}

if ($PurgeState) {
    $stateDir = Join-Path $env:LOCALAPPDATA "AgentScreen"
    if (Test-Path -LiteralPath $stateDir) {
        if ($PSCmdlet.ShouldProcess($stateDir, "Remove local Agent Screen state directory")) {
            Remove-Item -LiteralPath $stateDir -Recurse -Force
            Write-Host "Removed $stateDir."
        }
    }
}
