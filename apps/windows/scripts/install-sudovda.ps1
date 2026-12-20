<#
.SYNOPSIS
    Install the SudoVDA virtual display driver for Agent Screen Windows Beta.
.DESCRIPTION
    Checks Administrator privileges, optionally enables Windows Test Signing for
    unsigned/test-signed SudoVDA builds, installs the provided .cer certificate
    (if given) into LocalMachine\Root and LocalMachine\TrustedPublisher, installs
    the SudoVDA .inf package via pnputil, and verifies readiness with
    `agent-screen-windows diagnostics --json` when present.
.PARAMETER DriverInf
    Path to the SudoVDA driver INF file (for example, .\SudoVDA\SudoVDA.inf).
.PARAMETER Certificate
    Optional path to the SudoVDA test-signing .cer file to trust on this host.
.PARAMETER EnableTestSigning
    Run `bcdedit /set testsigning on` before installing the driver. Requires a
    reboot before Windows loads a test-signed virtual display driver.
.PARAMETER Binary
    Optional path to agent-screen-windows.exe for post-install diagnostics.
#>
[CmdletBinding(SupportsShouldProcess)]
param(
    [Parameter(Mandatory = $true)]
    [string]$DriverInf,

    [string]$Certificate,

    [switch]$EnableTestSigning,

    [string]$Binary = ".\agent-screen-windows.exe"
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$principal = New-Object Security.Principal.WindowsPrincipal(
    [Security.Principal.WindowsIdentity]::GetCurrent()
)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw "Run install-sudovda.ps1 from an elevated Administrator PowerShell prompt."
}

$resolvedInf = (Resolve-Path -LiteralPath $DriverInf).Path
if (-not (Test-Path -LiteralPath $resolvedInf -PathType Leaf)) {
    throw "Driver INF not found: $DriverInf"
}

if ($EnableTestSigning) {
    if ($PSCmdlet.ShouldProcess("BCD", "Enable Windows Test Signing (bcdedit /set testsigning on)")) {
        & bcdedit /set testsigning on
        if ($LASTEXITCODE -ne 0) {
            throw "bcdedit /set testsigning on failed (Secure Boot may need to be disabled in UEFI)."
        }
        Write-Warning "Test Signing enabled. Reboot Windows after driver installation so the test-signed driver can load."
    }
}

if ($Certificate) {
    $resolvedCert = (Resolve-Path -LiteralPath $Certificate).Path
    if ($PSCmdlet.ShouldProcess($resolvedCert, "Trust SudoVDA test certificate in LocalMachine Root and TrustedPublisher")) {
        Import-Certificate -FilePath $resolvedCert -CertStoreLocation Cert:\LocalMachine\Root | Out-Null
        Import-Certificate -FilePath $resolvedCert -CertStoreLocation Cert:\LocalMachine\TrustedPublisher | Out-Null
    }
}

if ($PSCmdlet.ShouldProcess($resolvedInf, "Install SudoVDA driver package via pnputil")) {
    & pnputil /add-driver $resolvedInf /install
    if ($LASTEXITCODE -ne 0) {
        throw "pnputil failed with exit code $LASTEXITCODE."
    }
}

if (Test-Path -LiteralPath $Binary -PathType Leaf) {
    Write-Host "Running Agent Screen diagnostics..."
    & $Binary diagnostics --json
} else {
    Write-Host "SudoVDA driver package installed. Run 'agent-screen-windows.exe diagnostics --json' to verify."
}
