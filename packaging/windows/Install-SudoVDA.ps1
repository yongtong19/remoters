<#
.SYNOPSIS
    Installs or uninstalls the SudoVDA virtual display driver for Remote.rs.

.DESCRIPTION
    Trusts sudovda.cer in LocalMachine Root and TrustedPublisher stores,
    creates the root\sudomaker\sudovda device node via nefconc.exe, and installs
    SudoVDA.inf. When run without -Force, skips installation if SudoMaker Virtual
    Display Adapter is already present and healthy.

.PARAMETER Force
    Reinstall the device node and driver even if SudoVDA is already present.

.PARAMETER Uninstall
    Remove the root\sudomaker\sudovda device node.

.PARAMETER Quiet
    Suppress interactive UAC self-elevation and non-essential output (for use
    from installers; fails with a non-zero exit code if not already elevated).
#>
[CmdletBinding()]
param(
    [switch]$Force,
    [switch]$Uninstall,
    [switch]$Quiet
)

Set-StrictMode -Version Latest
$ErrorActionPreference = 'Stop'

function Test-IsAdministrator {
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $principal = [Security.Principal.WindowsPrincipal]::new($identity)
    return $principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

if (-not (Test-IsAdministrator)) {
    if ($Quiet) {
        Write-Error 'Install-SudoVDA.ps1 requires Administrator privileges when run with -Quiet.'
        exit 1
    }
    $relaunchArgs = @(
        '-NoProfile',
        '-ExecutionPolicy', 'Bypass',
        '-File', ('"{0}"' -f $PSCommandPath)
    )
    if ($Force) { $relaunchArgs += '-Force' }
    if ($Uninstall) { $relaunchArgs += '-Uninstall' }
    $proc = Start-Process -FilePath 'powershell.exe' -ArgumentList $relaunchArgs -Verb RunAs -Wait -PassThru
    exit $proc.ExitCode
}

$DriverDir = $PSScriptRoot
$ClassGuid = '4D36E968-E325-11CE-BFC1-08002BE10318'
$HardwareId = 'root\sudomaker\sudovda'
$Nefconc = Join-Path $DriverDir 'nefconc.exe'
$InfPath = Join-Path $DriverDir 'SudoVDA.inf'
$CerPath = Join-Path $DriverDir 'sudovda.cer'
$DllPath = Join-Path $DriverDir 'SudoVDA.dll'
$CatPath = Join-Path $DriverDir 'sudovda.cat'
$Certutil = Join-Path $env:SystemRoot 'System32\certutil.exe'

function Test-SudoVdaHealthy {
    $devices = Get-PnpDevice -Class Display -ErrorAction SilentlyContinue
    if (-not $devices) { return $false }
    foreach ($dev in $devices) {
        if ($dev.Status -ne 'OK') { continue }
        if ($dev.FriendlyName -like '*SudoMaker*') { return $true }
        $hwProp = Get-PnpDeviceProperty -InstanceId $dev.InstanceId -KeyName 'DEVPKEY_Device_HardwareIds' -ErrorAction SilentlyContinue
        if ($hwProp -and $hwProp.Data) {
            foreach ($entry in @($hwProp.Data)) {
                if ([string]::Equals([string]$entry, $HardwareId, [System.StringComparison]::OrdinalIgnoreCase)) {
                    return $true
                }
            }
        }
    }
    return $false
}

if (-not (Test-Path -LiteralPath $Nefconc)) {
    throw "nefconc.exe not found at $Nefconc"
}

if ($Uninstall) {
    if (-not $Quiet) { Write-Host '==> Removing SudoVDA virtual display device node...' }
    & $Nefconc --remove-device-node --hardware-id $HardwareId --class-guid $ClassGuid
    if ($LASTEXITCODE -ne 0) {
        if (-not $Quiet) {
            Write-Warning "nefconc returned exit code $LASTEXITCODE while removing $HardwareId (device may already be absent)."
        }
        exit 0
    }
    if (-not $Quiet) { Write-Host '==> SudoVDA virtual display driver removed.' }
    exit 0
}

foreach ($required in @($DllPath, $InfPath, $CatPath, $CerPath)) {
    if (-not (Test-Path -LiteralPath $required)) {
        throw "Required SudoVDA driver file not found: $required"
    }
}

if (-not $Force -and (Test-SudoVdaHealthy)) {
    if (-not $Quiet) { Write-Host '==> SudoVDA virtual display driver is already installed and healthy; skipping.' }
    exit 0
}

if (-not $Quiet) { Write-Host '==> Installing SudoVDA driver certificate...' }
& $Certutil -addstore -f root $CerPath | Out-Null
if ($LASTEXITCODE -ne 0) { throw "certutil (-addstore root) failed with exit code $LASTEXITCODE" }
& $Certutil -addstore -f TrustedPublisher $CerPath | Out-Null
if ($LASTEXITCODE -ne 0) { throw "certutil (-addstore TrustedPublisher) failed with exit code $LASTEXITCODE" }

if (-not $Quiet) { Write-Host '==> Registering SudoVDA virtual display device node...' }
& $Nefconc --remove-device-node --hardware-id $HardwareId --class-guid $ClassGuid *> $null
& $Nefconc --create-device-node --class-name Display --class-guid $ClassGuid --hardware-id $HardwareId
if ($LASTEXITCODE -ne 0) { throw "nefconc --create-device-node failed with exit code $LASTEXITCODE" }
& $Nefconc --install-driver --inf-path $InfPath
if ($LASTEXITCODE -ne 0) { throw "nefconc --install-driver failed with exit code $LASTEXITCODE" }

if (-not $Quiet) { Write-Host '==> SudoVDA virtual display driver installed successfully.' }
exit 0
