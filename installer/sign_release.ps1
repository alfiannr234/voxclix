<#
.SYNOPSIS
    Signs VoxClix release binaries (.exe and .msi) with Authenticode using standard Windows APIs.
.DESCRIPTION
    Supports signing with:
      1. A commercial OV/EV Code Signing .pfx certificate (-PfxPath) for public distribution without SmartScreen warnings.
      2. An existing Code Signing certificate in Cert:\CurrentUser\My (-Thumbprint).
      3. Optional local self-signed Authenticode certificate (-CreateLocalCert) for personal testing on this machine.
.EXAMPLE
    .\installer\sign_release.ps1 -PfxPath C:\certs\voxclix.pfx
.EXAMPLE
    .\installer\sign_release.ps1 -CreateLocalCert
#>
[CmdletBinding()]
param(
    [string[]]$FilePath = @(),
    [string]$PfxPath = "",
    [string]$Thumbprint = "",
    [string]$TimestampServer = "http://timestamp.digicert.com",
    [switch]$CreateLocalCert,
    [switch]$TrustOnThisMachine
)

$ErrorActionPreference = "Stop"

$InstallerDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Split-Path -Parent $InstallerDir

if ($FilePath.Count -eq 0) {
    $candidates = @(
        (Join-Path $RepoRoot "target\release\voxclix.exe"),
        (Join-Path $RepoRoot "dist\VoxClix-Setup-0.1.0.msi")
    )
    $FilePath = @($candidates | Where-Object { Test-Path $_ })
}

if ($FilePath.Count -eq 0) {
    throw "Tidak ada file .exe atau .msi yang ditemukan untuk ditandatangani."
}

$cert = $null

if ($PfxPath) {
    if (-not (Test-Path $PfxPath)) {
        throw "File sertifikat PFX tidak ditemukan: $PfxPath"
    }
    $pwd = Read-Host -Prompt "Masukkan password sertifikat PFX" -AsSecureString
    $cert = New-Object System.Security.Cryptography.X509Certificates.X509Certificate2
    $cert.Import($PfxPath, $pwd, [System.Security.Cryptography.X509Certificates.X509KeyStorageFlags]::DefaultKeySet)
} elseif ($Thumbprint) {
    $cleanThumb = $Thumbprint -replace "\s+", ""
    $cert = Get-ChildItem -Path Cert:\CurrentUser\My | Where-Object { $_.Thumbprint -eq $cleanThumb } | Select-Object -First 1
    if (-not $cert) {
        throw "Sertifikat dengan thumbprint $cleanThumb tidak ditemukan di Cert:\CurrentUser\My."
    }
} elseif ($CreateLocalCert) {
    $subject = "CN=VoxClix Local Code Signing"
    $cert = Get-ChildItem -Path Cert:\CurrentUser\My |
        Where-Object { $_.Subject -eq $subject -and $_.HasPrivateKey } |
        Sort-Object NotAfter -Descending |
        Select-Object -First 1

    if (-not $cert) {
        Write-Host "Membuat sertifikat Authenticode lokal ($subject) di Cert:\CurrentUser\My..." -ForegroundColor Cyan
        $cert = New-SelfSignedCertificate `
            -Type CodeSigningCert `
            -Subject $subject `
            -CertStoreLocation "Cert:\CurrentUser\My" `
            -KeyAlgorithm RSA `
            -KeyLength 2048 `
            -HashAlgorithm SHA256 `
            -NotAfter (Get-Date).AddYears(3)
    }

    if ($TrustOnThisMachine) {
        $cerTmp = Join-Path $env:TEMP "voxclix_local_signing.cer"
        Export-Certificate -Cert $cert -FilePath $cerTmp -Force | Out-Null
        Import-Certificate -FilePath $cerTmp -CertStoreLocation "Cert:\CurrentUser\Root" | Out-Null
        Import-Certificate -FilePath $cerTmp -CertStoreLocation "Cert:\CurrentUser\TrustedPublisher" | Out-Null
        Remove-Item $cerTmp -Force -ErrorAction SilentlyContinue
        Write-Host "Sertifikat lokal ditambahkan ke CurrentUser\Root dan CurrentUser\TrustedPublisher." -ForegroundColor Green
    } else {
        Write-Host "Catatan: Sertifikat self-signed baru hanya berlaku di PC ini jika Anda juga menjalankan dengan -TrustOnThisMachine." -ForegroundColor Yellow
        Write-Host "Untuk distribusi ke PC lain tanpa peringatan SmartScreen, gunakan sertifikat CA resmi (OV/EV / Azure Trusted Signing)." -ForegroundColor Yellow
    }
} else {
    throw "Pilih salah satu: -PfxPath <file.pfx>, -Thumbprint <sha1>, atau -CreateLocalCert."
}

foreach ($target in $FilePath) {
    Write-Host "Menandatangani: $target" -ForegroundColor Cyan
    $sigParams = @{
        FilePath      = $target
        Certificate   = $cert
        HashAlgorithm = "SHA256"
    }
    if (-not $CreateLocalCert -and $TimestampServer) {
        $sigParams["TimestampServer"] = $TimestampServer
    }
    $result = Set-AuthenticodeSignature @sigParams
    Write-Host ("  Status: {0} ({1})" -f $result.Status, $result.StatusMessage)
}
