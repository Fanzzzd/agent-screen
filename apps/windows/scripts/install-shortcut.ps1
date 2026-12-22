# Install a per-user Start menu shortcut from an extracted Windows Beta package.
[CmdletBinding()]
param(
    [string]$Binary = (Join-Path $PSScriptRoot "..\agent-screen-windows.exe"),
    [string]$Folder = [Environment]::GetFolderPath("Programs")
)

$ErrorActionPreference = "Stop"
$exe = (Get-Item -LiteralPath $Binary -ErrorAction Stop).FullName
$path = Join-Path $Folder "Agent Screen.lnk"
$shell = New-Object -ComObject WScript.Shell
$shortcut = $shell.CreateShortcut($path)
$shortcut.TargetPath = $exe
$shortcut.WorkingDirectory = Split-Path -Parent $exe
$shortcut.IconLocation = "$exe,0"
$shortcut.Description = "Agent Screen"
$shortcut.Save()
Write-Host "Installed $path"
