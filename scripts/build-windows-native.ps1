[CmdletBinding()]
param(
    [ValidateSet("Debug", "Release")]
    [string]$Config = "Release",
    [switch]$RunTests
)

$ErrorActionPreference = "Stop"

$RepoRoot = (Resolve-Path (Join-Path $PSScriptRoot "..")).Path
$WorkspaceManifest = Join-Path $RepoRoot "Cargo.toml"

if (-not (Test-Path $WorkspaceManifest)) {
    throw "Workspace manifest not found: $WorkspaceManifest"
}

Write-Host "Manifest: $WorkspaceManifest"
Write-Host "Config:   $Config"

if ($RunTests) {
    Write-Host "Running unit tests..."
    & cargo test --locked --manifest-path $WorkspaceManifest -p remoters-windows-shell
    if ($LASTEXITCODE -ne 0) {
        throw "cargo test failed with exit code $LASTEXITCODE"
    }
}

$buildArgs = @("build", "--locked", "--manifest-path", $WorkspaceManifest, "-p", "remoters-windows-shell")
if ($Config -eq "Release") {
    $buildArgs += "--release"
}

Write-Host "Building pure-Rust Windows shell..."
& cargo @buildArgs
if ($LASTEXITCODE -ne 0) {
    throw "cargo build failed with exit code $LASTEXITCODE"
}

$profileDir = if ($Config -eq "Release") { "release" } else { "debug" }
$exePath = Join-Path $RepoRoot "target\$profileDir\remoters-win.exe"
if (-not (Test-Path $exePath)) {
    throw "Expected output binary not found: $exePath"
}

$sizeKb = [Math]::Round((Get-Item $exePath).Length / 1KB, 1)
Write-Host "SUCCESS: Built $exePath ($sizeKb KB)"
