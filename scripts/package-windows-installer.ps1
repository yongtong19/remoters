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

.PARAMETER SudoVdaDir
    Optional directory containing SudoVDA.dll, SudoVDA.inf, sudovda.cat,
    sudovda.cer, and nefconc.exe. When omitted, downloads and SHA-256 verifies
    the official driver bundle into target\sudovda-cache.

.PARAMETER SkipSudoVda
    Omit the bundled SudoVDA virtual display driver from the installers.
#>
[CmdletBinding()]
param(
    [switch]$SkipBuild,
    [string]$Version,
    [string]$OutputDir,
    [string]$IsccPath,
    [switch]$NoInno,
    [switch]$RequireInno,
    [string]$SudoVdaDir,
    [switch]$SkipSudoVda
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

function Find-SevenZip {
    foreach ($cmdName in @('7z', '7za')) {
        $cmd = Get-Command $cmdName -ErrorAction SilentlyContinue
        if ($cmd) { return $cmd.Source }
    }
    foreach ($base in @($env:ProgramFiles, ${env:ProgramFiles(x86)})) {
        if ($base) {
            $candidate = Join-Path $base '7-Zip\7z.exe'
            if (Test-Path -LiteralPath $candidate) { return $candidate }
        }
    }
    return $null
}

$SudoVdaDriverFiles = @(
    'SudoVDA.dll',
    'SudoVDA.inf',
    'sudovda.cat',
    'sudovda.cer',
    'nefconc.exe'
)

function Test-SudoVdaFilesPresent([string]$Dir) {
    if (-not $Dir -or -not (Test-Path -LiteralPath $Dir)) { return $false }
    foreach ($name in $SudoVdaDriverFiles) {
        if (-not (Test-Path -LiteralPath (Join-Path $Dir $name))) { return $false }
    }
    return $true
}

function Resolve-SudoVdaDir {
    if ($SkipSudoVda) {
        Write-Host '==> Skipping SudoVDA driver bundle (-SkipSudoVda)'
        return $null
    }
    if ($SudoVdaDir) {
        $resolved = (Resolve-Path -LiteralPath $SudoVdaDir).Path
        if (-not (Test-SudoVdaFilesPresent $resolved)) {
            throw "SudoVDA directory '$resolved' is missing one or more required files: $($SudoVdaDriverFiles -join ', ')"
        }
        return $resolved
    }

    $cacheDir = Join-Path $RepoRoot 'target\sudovda-cache\v0.4.6'
    if (Test-SudoVdaFilesPresent $cacheDir) {
        Write-Host "==> Using cached SudoVDA driver files at $cacheDir"
        return $cacheDir
    }

    $sevenZip = Find-SevenZip
    if (-not $sevenZip) {
        throw '7-Zip (7z.exe) is required to extract SudoVDA from the upstream bundle. Install 7-Zip or pass -SudoVdaDir / -SkipSudoVda.'
    }

    $apolloUrl = 'https://github.com/ClassicOldSong/Apollo/releases/download/v0.4.6/Apollo-0.4.6.exe'
    $expectedSha256 = '42b2aefaacb3474511517a56b96ee9f0517f30ac38b5dd2fda9fd5b478f5021a'
    $tmpInstaller = Join-Path $env:TEMP ("apollo-sudovda-{0}.exe" -f ([System.Guid]::NewGuid().ToString('N')))
    New-Item -ItemType Directory -Force -Path $cacheDir | Out-Null
    try {
        Write-Host '==> Downloading SudoVDA virtual display driver bundle (Apollo v0.4.6)...'
        [Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 -bor [Net.ServicePointManager]::SecurityProtocol
        Invoke-WebRequest -Uri $apolloUrl -OutFile $tmpInstaller -UseBasicParsing
        $actualSha256 = (Get-FileHash -LiteralPath $tmpInstaller -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualSha256 -ne $expectedSha256) {
            throw "SHA-256 mismatch for upstream SudoVDA archive: expected $expectedSha256, got $actualSha256"
        }

        $archiveEntries = $SudoVdaDriverFiles | ForEach-Object { "drivers\sudovda\$_" }
        & $sevenZip e -y ("-o{0}" -f $cacheDir) $tmpInstaller @archiveEntries | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "7z extraction of SudoVDA driver files failed with exit code $LASTEXITCODE"
        }
    }
    finally {
        if (Test-Path -LiteralPath $tmpInstaller) {
            Remove-Item -LiteralPath $tmpInstaller -Force -ErrorAction SilentlyContinue
        }
    }

    if (-not (Test-SudoVdaFilesPresent $cacheDir)) {
        throw "Extracted SudoVDA directory '$cacheDir' is missing required files."
    }
    return $cacheDir
}

function Populate-SudoVdaStage([string]$DriverSrc, [string]$DestDir) {
    if (Test-Path -LiteralPath $DestDir) { Remove-Item -LiteralPath $DestDir -Recurse -Force }
    New-Item -ItemType Directory -Force -Path $DestDir | Out-Null

    foreach ($name in $SudoVdaDriverFiles) {
        Copy-Item -LiteralPath (Join-Path $DriverSrc $name) -Destination $DestDir
    }
    Copy-Item -LiteralPath (Join-Path $WindowsPackaging 'Install-SudoVDA.ps1') -Destination $DestDir

    $installDriverCmd = @(
        '@echo off',
        'powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0Install-SudoVDA.ps1" %*',
        'exit /b %ERRORLEVEL%'
    ) -join "`r`n"
    Set-Content -LiteralPath (Join-Path $DestDir 'Install-VirtualDisplay.cmd') -Value $installDriverCmd -Encoding ascii

    $uninstallDriverCmd = @(
        '@echo off',
        'powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0Install-SudoVDA.ps1" -Uninstall %*',
        'exit /b %ERRORLEVEL%'
    ) -join "`r`n"
    Set-Content -LiteralPath (Join-Path $DestDir 'Uninstall-VirtualDisplay.cmd') -Value $uninstallDriverCmd -Encoding ascii

    $notice = @(
        'Bundled Virtual Display Driver Components',
        '=======================================',
        '',
        '1. SudoVDA (SudoVDA.dll, SudoVDA.inf, sudovda.cat, sudovda.cer)',
        '   Upstream: https://github.com/SudoMaker/SudoVDA (packaged in Apollo v0.4.6)',
        '   License:  MIT / CC0 (Public Domain) over Microsoft Indirect Display Driver sample',
        '',
        '2. nefcon / nefconc (nefconc.exe)',
        '   Upstream: https://github.com/nefarius/nefcon',
        '   License:  MIT License'
    ) -join "`r`n"
    Set-Content -LiteralPath (Join-Path $DestDir 'NOTICE-SudoVDA.txt') -Value $notice -Encoding ascii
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
    $resolvedSudoVda = Resolve-SudoVdaDir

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
    if ($resolvedSudoVda) {
        Populate-SudoVdaStage $resolvedSudoVda (Join-Path $stage 'drivers\sudovda')
    }

    # Double-clickable entry point; -ExecutionPolicy Bypass also covers
    # scripts that carry Mark-of-the-Web after being downloaded.
    $installCmd = @(
        '@echo off',
        'powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%~dp0Install-Remote.rs.ps1" %*',
        'exit /b %ERRORLEVEL%'
    ) -join "`r`n"
    Set-Content -LiteralPath (Join-Path $stage 'Install.cmd') -Value $installCmd -Encoding ascii

    $readmeLines = @(
        "Remote.rs $Version for Windows 10 1903+ (x64)",
        '',
        'Install:   double-click Install.cmd',
        '           (installs to %LOCALAPPDATA%\Programs\Remote.rs, no administrator rights needed)'
    )
    if ($resolvedSudoVda) {
        $readmeLines += @(
            '',
            'Virtual display (optional, for headless / adaptive viewer resolution):',
            '           double-click drivers\sudovda\Install-VirtualDisplay.cmd (requests administrator privileges)'
        )
    }
    $readmeLines += @(
        'Uninstall: Settings > Apps > Remote.rs > Uninstall',
        '',
        'Scripted:  powershell -NoProfile -ExecutionPolicy Bypass -File Install-Remote.rs.ps1 -Quiet [-NoDesktopShortcut] [-Launch]',
        '',
        'Allow Remote.rs through Windows Firewall on private networks when prompted.',
        'Sharing uses UDP port 47821 by default; browser signaling uses TCP port 47822.'
    )
    $readme = $readmeLines -join "`r`n"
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
            $sudoVdaStage = $null
            if ($resolvedSudoVda) {
                $sudoVdaStage = Join-Path $RepoRoot 'target\sudovda-stage'
                Populate-SudoVdaStage $resolvedSudoVda $sudoVdaStage
            }
            try {
                $isccArgs = @(
                    '/Qp',
                    "/DAppVersion=$Version",
                    "/DSourceExe=$exe",
                    "/DOutputDir=$OutputDir"
                )
                if ($icon) { $isccArgs += "/DIconFile=$icon" }
                if ($sudoVdaStage) { $isccArgs += "/DSudoVdaDir=$sudoVdaStage" }
                $isccArgs += (Join-Path $WindowsPackaging 'remoters.iss')
                & $iscc @isccArgs
                if ($LASTEXITCODE -ne 0) { throw "ISCC failed with exit code $LASTEXITCODE" }
            }
            finally {
                if ($sudoVdaStage -and (Test-Path -LiteralPath $sudoVdaStage)) {
                    Remove-Item -LiteralPath $sudoVdaStage -Recurse -Force -ErrorAction SilentlyContinue
                }
            }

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
