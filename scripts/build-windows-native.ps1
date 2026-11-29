[CmdletBinding()]
param(
    [ValidateSet("Debug", "Release")]
    [string]$Config = "Release",
    [switch]$RunTests
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$Manifest = Join-Path $RepoRoot "crates\windows-shell\Cargo.toml"

if (-not (Test-Path $Manifest)) {
    throw "Manifest not found: $Manifest"
}

Write-Host "Manifest: $Manifest"
Write-Host "Config:   $Config"

if ($RunTests) {
    Write-Host "Running unit tests..."
    & cargo test --manifest-path $Manifest
    if ($LASTEXITCODE -ne 0) {
        throw "cargo test failed with exit code $LASTEXITCODE"
    }
}

$buildArgs = @("build", "--manifest-path", $Manifest)
if ($Config -eq "Release") {
    $buildArgs += "--release"
}

Write-Host "Building pure-Rust Windows shell..."
& cargo @buildArgs
if ($LASTEXITCODE -ne 0) {
    throw "cargo build failed with exit code $LASTEXITCODE"
}

$profileDir = if ($Config -eq "Release") { "release" } else { "debug" }
$exePath = Join-Path $RepoRoot "crates\windows-shell\target\$profileDir\remoters-win.exe"
if (-not (Test-Path $exePath)) {
    throw "Expected output binary not found: $exePath"
}

$sizeKb = [Math]::Round((Get-Item $exePath).Length / 1KB, 1)
Write-Host "SUCCESS: Built $exePath ($sizeKb KB)"
