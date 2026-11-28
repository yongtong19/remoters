<#
.SYNOPSIS
    Removes a per-user Remote.rs install created by Install-Remote.rs.ps1.

.DESCRIPTION
    Stops running copies, deletes the install directory, the Start Menu and
    Desktop shortcuts, and the HKCU uninstall entry. Settings in
    %APPDATA%\remoters are kept unless -RemoveUserData is given.

    Settings > Apps > Remote.rs > Uninstall runs this script.

.PARAMETER InstallDir
    Install location. Defaults to the registered InstallLocation, then to
    %LOCALAPPDATA%\Programs\Remote.rs.

.PARAMETER RemoveUserData
    Also delete %APPDATA%\remoters (theme, language and other preferences).

.PARAMETER Quiet
    Do not pause for a key press at the end.
#>
[CmdletBinding()]
param(
    [string]$InstallDir,
    [switch]$RemoveUserData,
    [switch]$Quiet
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$AppName = 'Remote.rs'
$ExeName = 'remoters.exe'
$UninstallKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Uninstall\Remote.rs'

function Resolve-InstallDir {
    if ($InstallDir) { return $InstallDir }
    $registered = Get-ItemProperty -Path $UninstallKey -Name 'InstallLocation' -ErrorAction SilentlyContinue
    if ($registered -and $registered.InstallLocation) { return $registered.InstallLocation }
    if ($PSScriptRoot -and (Test-Path -LiteralPath (Join-Path $PSScriptRoot $ExeName))) { return $PSScriptRoot }
    return (Join-Path $env:LOCALAPPDATA 'Programs\Remote.rs')
}

function Remove-ShortcutIfOurs([string]$Path, [string]$TargetExe) {
    if (-not (Test-Path -LiteralPath $Path)) { return }
    $shell = New-Object -ComObject WScript.Shell
    $target = $shell.CreateShortcut($Path).TargetPath
    if ($target -ieq $TargetExe) {
        Remove-Item -LiteralPath $Path -Force
        Write-Host "Removed shortcut $Path"
    }
}

try {
    $dir = Resolve-InstallDir
    $targetExe = Join-Path $dir $ExeName
    Write-Host "Uninstalling $AppName from $dir"

    $running = Get-Process -Name 'remoters' -ErrorAction SilentlyContinue |
        Where-Object { $_.Path -and ($_.Path -ieq $targetExe) }
    foreach ($process in $running) {
        Write-Host "Stopping running Remote.rs (PID $($process.Id))..."
        $null = $process.CloseMainWindow()
        if (-not $process.WaitForExit(5000)) {
            Stop-Process -Id $process.Id -Force
        }
    }

    Remove-ShortcutIfOurs (Join-Path ([Environment]::GetFolderPath('Programs')) "$AppName.lnk") $targetExe
    Remove-ShortcutIfOurs (Join-Path ([Environment]::GetFolderPath('Desktop')) "$AppName.lnk") $targetExe

    if (Test-Path -LiteralPath $UninstallKey) {
        Remove-Item -LiteralPath $UninstallKey -Recurse -Force
        Write-Host "Removed Settings > Apps entry"
    }

    # This script may itself live in $dir; step out before deleting it.
    Set-Location -LiteralPath $env:TEMP
    if (Test-Path -LiteralPath $dir) {
        try {
            Remove-Item -LiteralPath $dir -Recurse -Force
        }
        catch {
            # A file is still locked (e.g. the app is closing); retry once
            # from a detached shell after this process exits.
            $escaped = $dir.Replace('"', '""')
            Start-Process -FilePath "$env:ComSpec" -ArgumentList "/c timeout /t 3 /nobreak >nul & rmdir /s /q `"$escaped`"" -WindowStyle Hidden
        }
        Write-Host "Removed $dir"
    }

    if ($RemoveUserData) {
        $dataDir = Join-Path $env:APPDATA 'remoters'
        if (Test-Path -LiteralPath $dataDir) {
            Remove-Item -LiteralPath $dataDir -Recurse -Force
            Write-Host "Removed user data $dataDir"
        }
    }

    Write-Host ""
    Write-Host "$AppName has been uninstalled." -ForegroundColor Green
    $exitCode = 0
}
catch {
    Write-Host "Uninstall failed: $($_.Exception.Message)" -ForegroundColor Red
    $exitCode = 1
}

if (-not $Quiet -and [Environment]::UserInteractive -and $Host.Name -eq 'ConsoleHost') {
    Write-Host ""
    Read-Host 'Press Enter to close' | Out-Null
}
exit $exitCode
