<#
.SYNOPSIS
    Install the SudoVDA virtual display driver for Agent Screen Windows Beta.
.DESCRIPTION
    Checks Administrator privileges, optionally enables Windows Test Signing for
    unsigned/test-signed SudoVDA builds, trusts the provided .cer certificate
    (if given) in LocalMachine\Root and LocalMachine\TrustedPublisher, stages the
    SudoVDA .inf package via pnputil, creates the root-enumerated display device
    node (`root\sudomaker\sudovda`) if not already present using native Windows
    SetupAPI/NewDev, binds the INF driver to it, and enforces readiness
    verification via `Win32_PnPEntity` and `agent-screen-windows diagnostics --json`.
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

$HardwareId = "root\sudomaker\sudovda"
$DisplayClassGuid = [Guid]"4d36e968-e325-11ce-bfc1-08002be10318"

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

if ($PSBoundParameters.ContainsKey("Binary") -and -not (Test-Path -LiteralPath $Binary -PathType Leaf)) {
    throw "Agent Screen binary not found at -Binary path: $Binary"
}

function Get-SudoVdaDevices {
    @(Get-CimInstance -ClassName Win32_PnPEntity | Where-Object {
        $ids = @($_.HardwareID)
        @($ids | Where-Object { $_ -ieq $HardwareId }).Count -gt 0
    })
}

if (-not ([System.Management.Automation.PSTypeName]"AgentScreen.SudoVdaInstaller").Type) {
    Add-Type -TypeDefinition @"
using System;
using System.ComponentModel;
using System.Runtime.InteropServices;
using System.Text;

namespace AgentScreen
{
    public static class SudoVdaInstaller
    {
        private const uint DICD_GENERATE_ID = 0x00000001;
        private const uint SPDRP_HARDWAREID = 0x00000001;
        private const uint DIF_REMOVE = 0x00000005;
        private const uint DIF_REGISTERDEVICE = 0x00000019;
        private const uint INSTALLFLAG_FORCE = 0x00000001;

        [StructLayout(LayoutKind.Sequential)]
        private struct SP_DEVINFO_DATA
        {
            public uint cbSize;
            public Guid ClassGuid;
            public uint DevInst;
            public IntPtr Reserved;
        }

        [DllImport("setupapi.dll", SetLastError = true)]
        private static extern IntPtr SetupDiCreateDeviceInfoList(
            ref Guid classGuid,
            IntPtr hwndParent);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool SetupDiCreateDeviceInfoW(
            IntPtr deviceInfoSet,
            string deviceName,
            ref Guid classGuid,
            string deviceDescription,
            IntPtr hwndParent,
            uint creationFlags,
            ref SP_DEVINFO_DATA deviceInfoData);

        [DllImport("setupapi.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool SetupDiSetDeviceRegistryPropertyW(
            IntPtr deviceInfoSet,
            ref SP_DEVINFO_DATA deviceInfoData,
            uint property,
            byte[] propertyBuffer,
            uint propertyBufferSize);

        [DllImport("setupapi.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool SetupDiCallClassInstaller(
            uint installFunction,
            IntPtr deviceInfoSet,
            ref SP_DEVINFO_DATA deviceInfoData);

        [DllImport("setupapi.dll", SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool SetupDiDestroyDeviceInfoList(IntPtr deviceInfoSet);

        [DllImport("newdev.dll", CharSet = CharSet.Unicode, SetLastError = true)]
        [return: MarshalAs(UnmanagedType.Bool)]
        private static extern bool UpdateDriverForPlugAndPlayDevicesW(
            IntPtr hwndParent,
            string hardwareId,
            string fullInfPath,
            uint installFlags,
            [MarshalAs(UnmanagedType.Bool)] out bool rebootRequired);

        public static bool EnsureRootDeviceAndBindDriver(Guid classGuid, string hardwareId, string infPath, bool createDevice)
        {
            IntPtr invalid = new IntPtr(-1);
            IntPtr devInfoSet = invalid;
            SP_DEVINFO_DATA devInfoData = new SP_DEVINFO_DATA();
            bool registered = false;

            try
            {
                if (createDevice)
                {
                    Guid localClass = classGuid;
                    devInfoSet = SetupDiCreateDeviceInfoList(ref localClass, IntPtr.Zero);
                    if (devInfoSet == invalid)
                    {
                        throw new Win32Exception(Marshal.GetLastWin32Error(), "SetupDiCreateDeviceInfoList failed");
                    }

                    devInfoData.cbSize = (uint)Marshal.SizeOf(typeof(SP_DEVINFO_DATA));
                    if (!SetupDiCreateDeviceInfoW(
                        devInfoSet,
                        "DISPLAY",
                        ref localClass,
                        "SudoVDA Virtual Display Adapter",
                        IntPtr.Zero,
                        DICD_GENERATE_ID,
                        ref devInfoData))
                    {
                        throw new Win32Exception(Marshal.GetLastWin32Error(), "SetupDiCreateDeviceInfoW failed");
                    }

                    byte[] hwIdBytes = Encoding.Unicode.GetBytes(hardwareId + "\0\0");
                    if (!SetupDiSetDeviceRegistryPropertyW(
                        devInfoSet,
                        ref devInfoData,
                        SPDRP_HARDWAREID,
                        hwIdBytes,
                        (uint)hwIdBytes.Length))
                    {
                        throw new Win32Exception(Marshal.GetLastWin32Error(), "SetupDiSetDeviceRegistryPropertyW(SPDRP_HARDWAREID) failed");
                    }

                    if (!SetupDiCallClassInstaller(DIF_REGISTERDEVICE, devInfoSet, ref devInfoData))
                    {
                        throw new Win32Exception(Marshal.GetLastWin32Error(), "SetupDiCallClassInstaller(DIF_REGISTERDEVICE) failed");
                    }
                    registered = true;
                }

                bool rebootRequired = false;
                if (!UpdateDriverForPlugAndPlayDevicesW(
                    IntPtr.Zero,
                    hardwareId,
                    infPath,
                    INSTALLFLAG_FORCE,
                    out rebootRequired))
                {
                    int err = Marshal.GetLastWin32Error();
                    if (registered && devInfoSet != invalid)
                    {
                        SetupDiCallClassInstaller(DIF_REMOVE, devInfoSet, ref devInfoData);
                    }
                    throw new Win32Exception(err, "UpdateDriverForPlugAndPlayDevicesW failed");
                }
                return rebootRequired;
            }
            finally
            {
                if (devInfoSet != invalid)
                {
                    SetupDiDestroyDeviceInfoList(devInfoSet);
                }
            }
        }
    }
}
"@
}

$rebootRequired = $false

if ($EnableTestSigning) {
    if ($PSCmdlet.ShouldProcess("BCD", "Enable Windows Test Signing (bcdedit /set testsigning on)")) {
        & bcdedit /set testsigning on
        if ($LASTEXITCODE -ne 0) {
            throw "bcdedit /set testsigning on failed (Secure Boot may need to be disabled in UEFI)."
        }
        $rebootRequired = $true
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

if ($PSCmdlet.ShouldProcess($resolvedInf, "Stage SudoVDA driver package via pnputil")) {
    & pnputil /add-driver $resolvedInf /install
    if ($LASTEXITCODE -eq 3010) {
        $rebootRequired = $true
    } elseif ($LASTEXITCODE -ne 0) {
        throw "pnputil /add-driver failed with exit code $LASTEXITCODE."
    }
}

$existingDevices = @(Get-SudoVdaDevices)
$needCreateDevice = ($existingDevices.Count -eq 0)
$deviceAction = if ($needCreateDevice) {
    "Create root-enumerated device ($HardwareId) and bind SudoVDA driver"
} else {
    "Update existing root-enumerated device ($HardwareId) with SudoVDA driver"
}

if ($PSCmdlet.ShouldProcess($HardwareId, $deviceAction)) {
    $driverReboot = [AgentScreen.SudoVdaInstaller]::EnsureRootDeviceAndBindDriver(
        $DisplayClassGuid,
        $HardwareId,
        $resolvedInf,
        $needCreateDevice
    )
    if ($driverReboot) {
        $rebootRequired = $true
    }
}

if (-not $WhatIfPreference) {
    $devicesAfter = @(Get-SudoVdaDevices)
    if ($devicesAfter.Count -eq 0) {
        throw "Root-enumerated device '$HardwareId' was not found after installation."
    }

    if (Test-Path -LiteralPath $Binary -PathType Leaf) {
        Write-Host "Running Agent Screen readiness diagnostics..."
        $diagOutput = (& $Binary diagnostics --json) -join "`n"
        if ($LASTEXITCODE -ne 0) {
            throw "Agent Screen diagnostics failed with exit code $LASTEXITCODE.`n$diagOutput"
        }
        Write-Host $diagOutput
        $diag = $diagOutput | ConvertFrom-Json
        if (-not $diag.sudovdaAvailable) {
            if ($rebootRequired) {
                Write-Warning "SudoVDA is installed, but Windows requires a reboot before the driver can start. Re-run '$Binary diagnostics --json' after rebooting."
            } else {
                $detail = if ($diag.sudovdaError) { $diag.sudovdaError } else { "sudovdaAvailable=false" }
                throw "SudoVDA driver installed but readiness verification failed: $detail"
            }
        }
    } elseif ($rebootRequired) {
        Write-Warning "SudoVDA installed; reboot Windows and run 'agent-screen-windows.exe diagnostics --json' to confirm readiness."
    } else {
        $unhealthy = @($devicesAfter | Where-Object { $_.ConfigManagerErrorCode -ne 0 })
        if ($unhealthy.Count -gt 0) {
            $codes = ($unhealthy | ForEach-Object { "$($_.PNPDeviceID) (CM error $($_.ConfigManagerErrorCode))" }) -join ", "
            throw "SudoVDA device node exists but is not running cleanly: $codes"
        }
        Write-Host "SudoVDA device node ($HardwareId) is installed and healthy. Run 'agent-screen-windows.exe diagnostics --json' to verify IOCTL readiness."
    }
}
