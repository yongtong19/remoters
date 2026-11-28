<#
.SYNOPSIS
    Installs Remote.rs for the current user without administrator rights.

.DESCRIPTION
    Copies remoters.exe into %LOCALAPPDATA%\Programs\Remote.rs, creates Start
    Menu and Desktop shortcuts, and registers an uninstall entry under
    HKCU\Software\Microsoft\Windows\CurrentVersion\Uninstall\Remote.rs so the
    app can be removed from Settings > Apps like any other program.

    Run it from the extracted installer bundle (double-click Install.cmd), or:
        powershell -NoProfile -ExecutionPolicy Bypass -File .\Install-Remote.rs.ps1

.PARAMETER InstallDir
    Install location. Defaults to %LOCALAPPDATA%\Programs\Remote.rs.

.PARAMETER NoDesktopShortcut
    Skip the Desktop shortcut.

.PARAMETER Launch
    Start Remote.rs when the install finishes.

.PARAMETER Quiet
    Do not pause for a key press at the end (for scripted installs).
#>
[CmdletBinding()]
param(
    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA 'Programs\Remote.rs'),
    [switch]$NoDesktopShortcut,
    [switch]$Launch,
    [switch]$Quiet
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$AppName = 'Remote.rs'
$ExeName = 'remoters.exe'
$UninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Remote.rs'
$SourceDir = $PSScriptRoot

function Get-BundleVersion {
    $versionFile = Join-Path $SourceDir 'VERSION'
    if (Test-Path -LiteralPath $versionFile) {
        $text = (Get-Content -LiteralPath $versionFile -Raw).Trim()
        if ($text) { return $text }
    }
    $info = (Get-Item -LiteralPath (Join-Path $SourceDir $ExeName)).VersionInfo
    if ($info.ProductVersion) { return $info.ProductVersion }
    return '0.0.0'
}

function New-Shortcut([string]$Path, [string]$Target, [string]$Icon) {
    $shell = New-Object -ComObject WScript.Shell
    $link = $shell.CreateShortcut($Path)
    $link.TargetPath = $Target
    $link.WorkingDirectory = Split-Path -Parent $Target
    $link.Description = 'Low-latency remote desktop'
    $link.IconLocation = "$Icon,0"
    $link.Save()
}

function Stop-InstalledInstances([string]$Dir) {
    $exePath = Join-Path $Dir $ExeName
    $running = Get-Process -Name 'remoters' -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -and ($_.Path -ieq $exePath) }
    foreach ($process in $running) {
        Write-Host "Stopping running Remote.rs (PID $($process.Id))..."
        $null = $process.CloseMainWindow()
        if (-not $process.WaitForExit(5000)) {
            Stop-Process -Id $process.Id -Force
        }
    }
}

try {
    $sourceExe = Join-Path $SourceDir $ExeName
    if (-not (Test-Path -LiteralPath $sourceExe)) {
        throw "$ExeName was not found next to this script ($SourceDir). Extract the whole zip before installing."
    }
    if (-not [Environment]::Is64BitOperatingSystem) {
        throw "$AppName requires 64-bit Windows 10 1903 or newer."
    }

    $version = Get-BundleVersion
    Write-Host "Installing $AppName $version to $InstallDir"

    Stop-InstalledInstances $InstallDir
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null

    $files = @($ExeName, 'remoters.ico', 'Uninstall-Remote.rs.ps1', 'VERSION')
    foreach ($name in $files) {
        $src = Join-Path $SourceDir $name
        if (Test-Path -LiteralPath $src) {
            Copy-Item -LiteralPath $src -Destination (Join-Path $InstallDir $name) -Force
        }
    }
    # Files extracted from a downloaded zip carry Mark-of-the-Web; clear it so
    # SmartScreen does not re-prompt on every launch of the installed copy.
    Get-ChildItem -LiteralPath $InstallDir -File | Unblock-File -ErrorAction SilentlyContinue

    $targetExe = Join-Path $InstallDir $ExeName
    $iconPath = Join-Path $InstallDir 'remoters.ico'
    if (-not (Test-Path -LiteralPath $iconPath)) { $iconPath = $targetExe }

    $startMenuDir = [Environment]::GetFolderPath('Programs')
    New-Shortcut (Join-Path $startMenuDir "$AppName.lnk") $targetExe $iconPath
    Write-Host "Created Start Menu shortcut"
    if (-not $NoDesktopShortcut) {
        $desktopDir = [Environment]::GetFolderPath('Desktop')
        New-Shortcut (Join-Path $desktopDir "$AppName.lnk") $targetExe $iconPath
        Write-Host "Created Desktop shortcut"
    }

    $uninstallScript = Join-Path $InstallDir 'Uninstall-Remote.rs.ps1'
    $powershell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
    $uninstallCmd = "`"$powershell`" -NoProfile -ExecutionPolicy Bypass -File `"$uninstallScript`""
    $sizeKb = [int][Math]::Ceiling(((Get-ChildItem -LiteralPath $InstallDir -File | Measure-Object -Property Length -Sum).Sum) / 1KB)

    New-Item -Path $UninstallKey -Force | Out-Null
    $values = [ordered]@{
        DisplayName          = $AppName
        DisplayVersion       = $version
        Publisher            = 'Remote.rs'
        DisplayIcon          = "$iconPath,0"
        InstallLocation      = $InstallDir
        InstallDate          = (Get-Date -Format 'yyyyMMdd')
        UninstallString      = $uninstallCmd
        QuietUninstallString = "$uninstallCmd -Quiet"
        URLInfoAbout         = 'https://github.com/yongtong19/remoters'
    }
    foreach ($entry in $values.GetEnumerator()) {
        New-ItemProperty -Path $UninstallKey -Name $entry.Key -Value $entry.Value -PropertyType String -Force | Out-Null
    }
    foreach ($flag in 'NoModify', 'NoRepair') {
        New-ItemProperty -Path $UninstallKey -Name $flag -Value 1 -PropertyType DWord -Force | Out-Null
    }
    New-ItemProperty -Path $UninstallKey -Name 'EstimatedSize' -Value $sizeKb -PropertyType DWord -Force | Out-Null
    Write-Host "Registered uninstaller in Settings > Apps"

    Write-Host ""
    Write-Host "$AppName $version installed." -ForegroundColor Green
    Write-Host "Windows Firewall asks for network access the first time you start sharing; allow it on private networks."

    if ($Launch) {
        Start-Process -FilePath $targetExe -WorkingDirectory $InstallDir
    }
    $exitCode = 0
}
catch {
    Write-Host "Install failed: $($_.Exception.Message)" -ForegroundColor Red
    $exitCode = 1
}

if (-not $Quiet -and [Environment]::UserInteractive -and $Host.Name -eq 'ConsoleHost') {
    Write-Host ""
    Read-Host 'Press Enter to close' | Out-Null
}
exit $exitCode
