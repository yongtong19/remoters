<#
.SYNOPSIS
    Builds the Remote.rs Windows installers.

.DESCRIPTION
    Produces, in the output directory (default: dist):
      Remote.rs-<ver>-windows-x64-installer.zip   always; per-user PowerShell
                                                   installer bundle, no admin needed
      Remote.rs-Setup-<ver>-x64.exe               when Inno Setup 6.3+ (ISCC.exe)
                                                   is available
    plus a .sha256 file next to each artifact.

.PARAMETER SkipBuild
    Reuse target\release\remoters.exe instead of running cargo build.

.PARAMETER Version
    Version to stamp into file names and the installers. Defaults to the
    [workspace.package] version in Cargo.toml.

.PARAMETER OutputDir
    Output directory. Defaults to <repo>\dist.

.PARAMETER IsccPath
    Explicit path to ISCC.exe.

.PARAMETER NoInno
    Only build the zip bundle, even if Inno Setup is installed.

.PARAMETER RequireInno
    Fail if Inno Setup is not available (used by CI).
#>
[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [string]$Version,
    [string]$OutputDir,
    [string]$IsccPath,
    [switch]$NoInno,
    [switch]$RequireInno
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..')).Path
$WindowsPackaging = Join-Path $RepoRoot 'packaging\windows'
if (-not $OutputDir) { $OutputDir = Join-Path $RepoRoot 'dist' }

function Get-WorkspaceVersion {
    $inPackage = $false
    foreach ($line in Get-Content -LiteralPath (Join-Path $RepoRoot 'Cargo.toml')) {
        if ($line -match '^\[workspace\.package\]') { $inPackage = $true; continue }
        if ($line -match '^\[') { $inPackage = $false }
        if ($inPackage -and $line -match '^\s*version\s*=\s*"([^"]+)"') { return $Matches[1] }
    }
    throw 'Could not read [workspace.package] version from Cargo.toml'
}

function Find-Iscc {
    if ($IsccPath) {
        if (-not (Test-Path -LiteralPath $IsccPath)) { throw "ISCC.exe not found at $IsccPath" }
        return $IsccPath
    }
    $candidates = @()
    if ($env:ISCC) { $candidates += $env:ISCC }
    $command = Get-Command 'iscc.exe' -ErrorAction SilentlyContinue
    if ($command) { $candidates += $command.Source }
    foreach ($base in @(${env:ProgramFiles(x86)}, $env:ProgramFiles, (Join-Path $env:LOCALAPPDATA 'Programs'))) {
        if ($base) { $candidates += (Join-Path $base 'Inno Setup 6\ISCC.exe') }
    }
    foreach ($candidate in $candidates) {
        if ($candidate -and (Test-Path -LiteralPath $candidate)) { return $candidate }
    }
    return $null
}

function Write-Sha256([string]$Path) {
    $hash = (Get-FileHash -LiteralPath $Path -Algorithm SHA256).Hash.ToLowerInvariant()
    $name = Split-Path -Leaf $Path
    Set-Content -LiteralPath "$Path.sha256" -Value "$hash  $name" -Encoding ascii -NoNewline
    return $hash
}

if (-not $Version) { $Version = Get-WorkspaceVersion }
New-Item -ItemType Directory -Force -Path $OutputDir | Out-Null
$OutputDir = (Resolve-Path $OutputDir).Path

Push-Location $RepoRoot
try {
    if (-not $SkipBuild) {
        Write-Host "==> Building remoters $Version (release)"
        cargo build --release --locked -p remoters
        if ($LASTEXITCODE -ne 0) { throw "cargo build failed with exit code $LASTEXITCODE" }
    }

    $exe = Join-Path $RepoRoot 'target\release\remoters.exe'
    if (-not (Test-Path -LiteralPath $exe)) {
        throw "Release binary not found: $exe. Build it first or drop -SkipBuild."
    }
    $icon = Join-Path $RepoRoot 'packaging\icons\remoters.ico'
    if (-not (Test-Path -LiteralPath $icon)) {
        Write-Warning "Icon not found at $icon; shortcuts will use the icon embedded in remoters.exe"
        $icon = $null
    }

    # Portable per-user installer bundle (always built).
    $bundleName = "Remote.rs-$Version-windows-x64-installer"
    $stage = Join-Path $OutputDir $bundleName
    $zip = Join-Path $OutputDir "$bundleName.zip"
    if (Test-Path -LiteralPath $stage) { Remove-Item -LiteralPath $stage -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $stage | Out-Null

    Copy-Item -LiteralPath $exe -Destination (Join-Path $stage 'remoters.exe')
    if ($icon) { Copy-Item -LiteralPath $icon -Destination (Join-Path $stage 'remoters.ico') }
    Copy-Item -LiteralPath (Join-Path $WindowsPackaging 'Install-Remote.rs.ps1') -Destination $stage
    Copy-Item -LiteralPath (Join-Path $WindowsPackaging 'Uninstall-Remote.rs.ps1') -Destination $stage
    Set-Content -LiteralPath (Join-Path $stage 'VERSION') -Value $Version -Encoding ascii -NoNewline

    # Double-clickable entry point; -ExecutionPolicy Bypass also covers
    # scripts that carry Mark-of-the-Web after being downloaded.
    $installCmd = @(
        '@echo off',
        'powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0Install-Remote.rs.ps1" %*',
        'exit /b %ERRORLEVEL%'
    ) -join "`r`n"
    Set-Content -LiteralPath (Join-Path $stage 'Install.cmd') -Value $installCmd -Encoding ascii

    $readme = @(
        "Remote.rs $Version for Windows 10 1903+ (x64)",
        '',
        'Install:   double-click Install.cmd',
        '           (installs to %LOCALAPPDATA%\Programs\Remote.rs, no administrator rights needed)',
        'Uninstall: Settings > Apps > Remote.rs > Uninstall',
        '',
        'Scripted:  powershell -NoProfile -ExecutionPolicy Bypass -File Install-Remote.rs.ps1 -Quiet [-NoDesktopShortcut] [-Launch]',
        '',
        'Allow Remote.rs through Windows Firewall on private networks when prompted.',
        'Sharing uses UDP port 47821 by default; browser signaling uses TCP port 47822.'
    ) -join "`r`n"
    Set-Content -LiteralPath (Join-Path $stage 'README.txt') -Value $readme -Encoding ascii

    if (Test-Path -LiteralPath $zip) { Remove-Item -LiteralPath $zip -Force }
    Compress-Archive -Path (Join-Path $stage '*') -DestinationPath $zip -CompressionLevel Optimal
    Remove-Item -LiteralPath $stage -Recurse -Force
    $zipHash = Write-Sha256 $zip
    Write-Host "==> Built $zip"
    Write-Host "    sha256 $zipHash"

    # Inno Setup installer (when available).
    if ($NoInno) {
        Write-Host '==> Skipping Inno Setup installer (-NoInno)'
    }
    else {
        $iscc = Find-Iscc
        if (-not $iscc) {
            if ($RequireInno) { throw 'Inno Setup (ISCC.exe) not found. Install it with: winget install JRSoftware.InnoSetup' }
            Write-Warning 'Inno Setup (ISCC.exe) not found; skipping the .exe installer. Install it with: winget install JRSoftware.InnoSetup'
        }
        else {
            Write-Host "==> Compiling Inno Setup installer with $iscc"
            $isccArgs = @(
                '/Qp',
                "/DAppVersion=$Version",
                "/DSourceExe=$exe",
                "/DOutputDir=$OutputDir"
            )
            if ($icon) { $isccArgs += "/DIconFile=$icon" }
            $isccArgs += (Join-Path $WindowsPackaging 'remoters.iss')
            & $iscc @isccArgs
            if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }

            $setup = Join-Path $OutputDir "Remote.rs-Setup-$Version-x64.exe"
            if (-not (Test-Path -LiteralPath $setup)) { throw "Expected installer not found: $setup" }
            $setupHash = Write-Sha256 $setup
            Write-Host "==> Built $setup"
            Write-Host "    sha256 $setupHash"
        }
    }
}
finally {
    Pop-Location
}
