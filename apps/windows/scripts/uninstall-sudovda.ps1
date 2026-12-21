<#
.SYNOPSIS
    Remove the SudoVDA virtual display driver installed for Agent Screen Windows Beta.
.DESCRIPTION
    Removes any root-enumerated SudoVDA display device nodes (`root\sudomaker\sudovda`)
    and deletes all installed SudoVDA OEM INF driver packages using locale-independent
    CIM and DISM queries (`Win32_PnPEntity`, `Win32_PnPSignedDriver`, `Get-WindowsDriver`),
    optionally disabling Windows Test Signing and purging local Agent Screen state.
.PARAMETER DisableTestSigning
    Run `bcdedit /set testsigning off` after removing the driver.
.PARAMETER PurgeState
    Also delete `%LOCALAPPDATA%\Agent Screen` (SQLite state and DPAPI-sealed settings).
#>
[CmdletBinding(SupportsShouldProcess)]
param(
    [switch]$DisableTestSigning,
    [switch]$PurgeState
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$HardwareId = "root\sudomaker\sudovda"

$principal = New-Object Security.Principal.WindowsPrincipal(
    [Security.Principal.WindowsIdentity]::GetCurrent()
)
if (-not $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
    throw "Run uninstall-sudovda.ps1 from an elevated Administrator PowerShell prompt."
}

$rebootRequired = $false
$oemInfs = [System.Collections.Generic.HashSet[string]]::new([System.StringComparer]::OrdinalIgnoreCase)

# 1. Record signed driver OEM INFs before device removal, plus all driver store packages via DISM.
# Match strictly on SudoVDA hardware/device/INF identity (never provider name alone).
$signedDrivers = @(Get-CimInstance -ClassName Win32_PnPSignedDriver)
foreach ($drv in $signedDrivers) {
    $hwId = [string]$drv.HardwareID
    $devName = [string]$drv.DeviceName
    $infName = [string]$drv.InfName
    if (($hwId -ieq $HardwareId -or $hwId -match "(?i)sudovda" -or $devName -match "(?i)sudovda") -and
        $infName -match "(?i)^oem\d+\.inf$") {
        [void]$oemInfs.Add($infName)
    }
}

$dismDrivers = @(Get-WindowsDriver -Online)
foreach ($drv in $dismDrivers) {
    $orig = [string]$drv.OriginalFileName
    $published = [string]$drv.Driver
    if ($orig -match "(?i)(?:^|[\\/])sudovda[^\\/]*\.inf$" -and
        $published -match "(?i)^oem\d+\.inf$") {
        [void]$oemInfs.Add($published)
    }
}

# 2. Remove any root-enumerated SudoVDA device nodes via locale-independent CIM properties.
$devices = @(Get-CimInstance -ClassName Win32_PnPEntity | Where-Object {
    $ids = @($_.HardwareID)
    @($ids | Where-Object { $_ -ieq $HardwareId }).Count -gt 0
})
$removedDevices = 0
foreach ($dev in $devices) {
    $instanceId = [string]$dev.PNPDeviceID
    if ($PSCmdlet.ShouldProcess($instanceId, "Remove root-enumerated SudoVDA device node")) {
        & pnputil /remove-device $instanceId
        if ($LASTEXITCODE -eq 3010) {
            $rebootRequired = $true
        } elseif ($LASTEXITCODE -ne 0) {
            throw "pnputil /remove-device '$instanceId' failed with exit code $LASTEXITCODE."
        }
        $removedDevices += 1
    }
}

# 3. Uninstall and delete all matching OEM INF packages from the Windows driver store.

$removedPackages = 0
foreach ($oemInf in @($oemInfs | Sort-Object)) {
    if ($PSCmdlet.ShouldProcess($oemInf, "Uninstall and delete SudoVDA driver package")) {
        & pnputil /delete-driver $oemInf /uninstall /force
        if ($LASTEXITCODE -eq 3010) {
            $rebootRequired = $true
        } elseif ($LASTEXITCODE -ne 0) {
            throw "pnputil /delete-driver $oemInf failed with exit code $LASTEXITCODE."
        }
        $removedPackages += 1
    }
}

if ($removedDevices -eq 0 -and $removedPackages -eq 0) {
    Write-Host "No SudoVDA devices or driver packages found on this machine."
} else {
    Write-Host "Removed $removedDevices SudoVDA device node(s) and $removedPackages driver package(s)."
}

if ($DisableTestSigning) {
    if ($PSCmdlet.ShouldProcess("BCD", "Disable Windows Test Signing (bcdedit /set testsigning off)")) {
        & bcdedit /set testsigning off
        if ($LASTEXITCODE -ne 0) {
            throw "bcdedit /set testsigning off failed with exit code $LASTEXITCODE."
        }
        $rebootRequired = $true
        Write-Warning "Test Signing disabled. Reboot Windows to return to standard driver enforcement."
    }
}

if ($PurgeState) {
    foreach ($folder in @("Agent Screen", "AgentScreen")) {
        $stateDir = Join-Path $env:LOCALAPPDATA $folder
        if (Test-Path -LiteralPath $stateDir) {
            if ($PSCmdlet.ShouldProcess($stateDir, "Remove local Agent Screen state directory")) {
                Remove-Item -LiteralPath $stateDir -Recurse -Force
                Write-Host "Removed $stateDir."
            }
        }
    }
}

if ($rebootRequired) {
    Write-Warning "Windows reported that a reboot is required to complete driver cleanup."
}
