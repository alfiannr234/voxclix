<#
.SYNOPSIS
    Builds the VoxClix release binary and packages a native Windows Installer (.msi) in dist/.
.PARAMETER SkipCargoBuild
    Skip `cargo build --release` and package the existing target/release/voxclix.exe.
.PARAMETER PfxPath
    Optional path to an Authenticode code-signing .pfx certificate to sign both voxclix.exe and the .msi.
.PARAMETER Thumbprint
    Optional SHA-1 thumbprint of an Authenticode code-signing certificate in Cert:\CurrentUser\My.
#>
[CmdletBinding()]
param(
    [switch]$SkipCargoBuild,
    [string]$PfxPath = "",
    [string]$Thumbprint = ""
)

$ErrorActionPreference = "Stop"

$InstallerDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Split-Path -Parent $InstallerDir
$DistDir = Join-Path $RepoRoot "dist"
$ExePath = Join-Path $RepoRoot "target\release\voxclix.exe"
$MsiPath = Join-Path $DistDir "VoxClix-Setup-0.1.0.msi"
$WxsPath = Join-Path $InstallerDir "VoxClix.wxs"

if (-not $SkipCargoBuild) {
    $running = Get-Process -Name "voxclix" -ErrorAction SilentlyContinue
    if ($running) {
        throw "VoxClix sedang berjalan. Tutup aplikasi VoxClix terlebih dahulu sebelum membangun ulang binary release."
    }

    Write-Host "[1/4] Membangun binary release VoxClix..." -ForegroundColor Cyan
    Push-Location $RepoRoot
    try {
        & cargo build --release
        if ($LASTEXITCODE -ne 0) {
            throw "cargo build --release gagal dengan kode keluar $LASTEXITCODE."
        }
    } finally {
        Pop-Location
    }
}

if (-not (Test-Path $ExePath)) {
    throw "Binary release tidak ditemukan: $ExePath"
}

if ($PfxPath -or $Thumbprint) {
    Write-Host "[2/4] Menandatangani binary voxclix.exe..." -ForegroundColor Cyan
    $signScript = Join-Path $InstallerDir "sign_release.ps1"
    $signArgs = @{ FilePath = @($ExePath) }
    if ($PfxPath) { $signArgs["PfxPath"] = $PfxPath }
    if ($Thumbprint) { $signArgs["Thumbprint"] = $Thumbprint }
    & $signScript @signArgs
}

$LocalWix = Join-Path $InstallerDir ".wix-tool\wix.exe"
if (Test-Path $LocalWix) {
    $WixExe = $LocalWix
} elseif (Get-Command wix -ErrorAction SilentlyContinue) {
    $WixExe = (Get-Command wix).Source
} else {
    Write-Host "Memasang WiX Toolset v4 secara lokal di installer\.wix-tool..." -ForegroundColor Cyan
    & dotnet tool install --tool-path (Join-Path $InstallerDir ".wix-tool") wix --version 4.0.5
    if ($LASTEXITCODE -ne 0) {
        throw "Gagal memasang WiX Toolset v4. Pastikan .NET SDK terpasang."
    }
    $WixExe = $LocalWix
    & $WixExe extension add WixToolset.UI.wixext/4.0.5
}

New-Item -ItemType Directory -Force -Path $DistDir | Out-Null

Write-Host "[3/4] Membangun paket Windows Installer (.msi)..." -ForegroundColor Cyan
& $WixExe build `
    -arch x64 `
    -ext WixToolset.UI.wixext `
    -d "RepoRoot=$RepoRoot" `
    -d "InstallerDir=$InstallerDir" `
    -o $MsiPath `
    $WxsPath

if ($LASTEXITCODE -ne 0) {
    throw "WiX build gagal dengan kode keluar $LASTEXITCODE."
}

if ($PfxPath -or $Thumbprint) {
    Write-Host "[4/4] Menandatangani paket MSI..." -ForegroundColor Cyan
    $signScript = Join-Path $InstallerDir "sign_release.ps1"
    $signArgs = @{ FilePath = @($MsiPath) }
    if ($PfxPath) { $signArgs["PfxPath"] = $PfxPath }
    if ($Thumbprint) { $signArgs["Thumbprint"] = $Thumbprint }
    & $signScript @signArgs
}

$exeHash = (Get-FileHash -Path $ExePath -Algorithm SHA256).Hash
$msiHash = (Get-FileHash -Path $MsiPath -Algorithm SHA256).Hash

Write-Host ""
Write-Host "Installer VoxClix berhasil dibuat:" -ForegroundColor Green
Write-Host "  MSI : $MsiPath"
Write-Host "  SHA256 (MSI): $msiHash"
Write-Host "  EXE : $ExePath"
Write-Host "  SHA256 (EXE): $exeHash"
