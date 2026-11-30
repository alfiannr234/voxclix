<#
.SYNOPSIS
    Builds and packages the VoxClix Virtual Audio Cable WDK driver (voxclix_vac.sys + .inf + .cat).

.DESCRIPTION
    Requires Visual Studio 2022 (MSVC C++ x64) and Windows Driver Kit (WDK 10).
    Output is staged to driver/dist/x64/ where VoxClix's built-in Driver Manager automatically detects it.

.PARAMETER Configuration
    Build configuration (Release or Debug). Default: Release.

.PARAMETER CertThumbprint
    Optional SHA1 thumbprint of a Code Signing / EV / Test certificate in CurrentUser\My or LocalMachine\My.
#>
param(
    [ValidateSet("Release", "Debug")]
    [string]$Configuration = "Release",
    [string]$CertThumbprint = ""
)

$ErrorActionPreference = "Stop"
$driverRoot = Split-Path -Parent $MyInvocation.MyCommand.Path
$distDir = Join-Path $driverRoot "dist\x64"
$vcxproj = Join-Path $driverRoot "voxclix_vac.vcxproj"

$vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
if (-not (Test-Path $vswhere)) {
    throw "Visual Studio Installer (vswhere.exe) tidak ditemukan. Pasang Visual Studio 2022 + Desktop C++ + Windows Driver Kit (WDK) terlebih dahulu."
}

$msbuild = & $vswhere -latest -requires Microsoft.Component.MSBuild -find "MSBuild\**\Bin\MSBuild.exe" | Select-Object -First 1
if (-not $msbuild) {
    throw "MSBuild.exe tidak ditemukan. Pastikan komponen C++ Build Tools dan WDK 10 sudah terpasang."
}

Write-Host "[VoxClix Driver] Membangun voxclix_vac.sys ($Configuration|x64)..."
& $msbuild $vcxproj /p:Configuration=$Configuration /p:Platform=x64 /m
if ($LASTEXITCODE -ne 0) {
    throw "MSBuild gagal dengan kode keluar $LASTEXITCODE."
}

New-Item -ItemType Directory -Force -Path $distDir | Out-Null
Copy-Item -Force (Join-Path $driverRoot "voxclix_vac.inf") (Join-Path $distDir "voxclix_vac.inf")

$sysPath = Join-Path $distDir "voxclix_vac.sys"
if (-not (Test-Path $sysPath)) {
    throw "Build selesai tetapi $sysPath tidak ditemukan."
}

# Generate catalog file with Inf2Cat if WDK bin is installed
$inf2cat = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x86\inf2cat.exe" -ErrorAction SilentlyContinue |
    Sort-Object FullName -Descending | Select-Object -First 1
if ($inf2cat) {
    Write-Host "[VoxClix Driver] Membuat voxclix_vac.cat dengan Inf2Cat..."
    & $inf2cat.FullName /driver:$distDir /os:10_X64
}

# Sign binary and catalog if a certificate thumbprint was supplied
if ($CertThumbprint) {
    $signtool = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1
    if (-not $signtool) {
        throw "signtool.exe tidak ditemukan di Windows Kits."
    }
    Write-Host "[VoxClix Driver] Menandatangani driver dengan sertifikat $CertThumbprint..."
    & $signtool.FullName sign /fd SHA256 /sha1 $CertThumbprint /tr http://timestamp.digicert.com /td SHA256 $sysPath
    $catPath = Join-Path $distDir "voxclix_vac.cat"
    if (Test-Path $catPath) {
        & $signtool.FullName sign /fd SHA256 /sha1 $CertThumbprint /tr http://timestamp.digicert.com /td SHA256 $catPath
    }
}

Write-Host "[VoxClix Driver] Paket driver siap di: $distDir"
Write-Host "Buka aplikasi VoxClix > Settings > Driver Virtual Audio Cable untuk memasangnya dengan 1 klik."
