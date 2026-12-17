<#
.SYNOPSIS
    Waylode Windows installer with strict SHA-256 and Authenticode verification.
.DESCRIPTION
    Downloads the requested Waylode release over TLS 1.2+ HTTPS, verifies the
    installer SHA-256 digest against Waylode_<version>_SHA256SUMS.txt, enforces
    a valid Authenticode signature (fail-closed by default; -AllowUnsignedBeta
    may only opt out for -beta. prerelease builds), and installs into the
    user-local directory without elevation.
#>
[CmdletBinding()]
param(
    [ValidateSet("stable", "beta")]
    [string]$Channel = "stable",

    [string]$Version = "v0.2.0-beta.2",

    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Waylode"),

    [switch]$AllowUnsignedBeta,

    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 -bor [Net.SecurityProtocolType]::Tls13

if ($Version -notmatch '^v[0-9]+\.[0-9]+\.[0-9]+(-beta\.[0-9]+)?$') {
    throw "Invalid version tag '$Version'. Expected format vMAJOR.MINOR.PATCH or vMAJOR.MINOR.PATCH-beta.N."
}

$Repo = if ($env:WAYLODE_REPO) { $env:WAYLODE_REPO } else { "bharathvbcr/GitPulse" }
if ($Repo -notmatch '^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$' -or $Repo -match '\.\.') {
    throw "Invalid WAYLODE_REPO '$Repo'. Expected owner/repo."
}

$CleanVersion = $Version.TrimStart("v")
$HostArch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64" -or $env:PROCESSOR_ARCHITEW6432 -eq "ARM64") {
    "arm64"
} elseif ($env:PROCESSOR_ARCHITECTURE -eq "AMD64" -or $env:PROCESSOR_ARCHITEW6432 -eq "AMD64") {
    "x64"
} else {
    throw "Unsupported Windows architecture '$($env:PROCESSOR_ARCHITECTURE)'. Waylode publishes x64 and arm64 installers."
}

$AssetName = "Waylode_${CleanVersion}_${HostArch}-setup.exe"
$SumsName = "Waylode_${CleanVersion}_SHA256SUMS.txt"
$BaseUrl = "https://github.com/$Repo/releases/download/$Version"
$AssetUrl = "$BaseUrl/$AssetName"
$SumsUrl = "$BaseUrl/$SumsName"

if ($AssetUrl -notlike "https://*" -or $SumsUrl -notlike "https://*") {
    throw "Refusing non-HTTPS download URL."
}

if ($DryRun) {
    [PSCustomObject]@{
        Channel           = $Channel
        Version           = $Version
        Architecture      = $HostArch
        AssetUrl          = $AssetUrl
        SumsUrl           = $SumsUrl
        AllowUnsignedBeta = [bool]$AllowUnsignedBeta
        InstallDir        = $InstallDir
    } | Format-List
    return
}

$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("waylode-install-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TempDir -Force | Out-Null

try {
    $SumsPath = Join-Path $TempDir $SumsName
    $AssetPath = Join-Path $TempDir $AssetName

    Write-Host "Downloading $SumsName and $AssetName ($Channel)..."
    Invoke-WebRequest -Uri $SumsUrl -OutFile $SumsPath -UseBasicParsing
    Invoke-WebRequest -Uri $AssetUrl -OutFile $AssetPath -UseBasicParsing

    $ExpectedSha = $null
    foreach ($line in Get-Content -Path $SumsPath) {
        if ($line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
            if ($Matches[2] -eq $AssetName) {
                $ExpectedSha = $Matches[1].ToLowerInvariant()
                break
            }
        }
    }

    if (-not $ExpectedSha) {
        throw "$SumsName did not contain a checksum entry for $AssetName."
    }

    $ActualSha = (Get-FileHash -Path $AssetPath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ActualSha -ne $ExpectedSha) {
        throw "SHA-256 mismatch for $AssetName. Expected $ExpectedSha, got $ActualSha."
    }
    Write-Host "SHA-256 verified: $ActualSha"

    # Fail-closed Authenticode verification by default. Only an explicit
    # -AllowUnsignedBeta flag on a -beta. prerelease may bypass this check.
    $IsBeta = $CleanVersion -match '-beta\.'
    $Sig = Get-AuthenticodeSignature -FilePath $AssetPath
    if ($Sig.Status -ne "Valid") {
        if ($AllowUnsignedBeta -and $IsBeta) {
            Write-Warning "Authenticode signature status is '$($Sig.Status)'; continuing for SHA-256-verified beta build ($Version) because -AllowUnsignedBeta was explicitly passed."
        } elseif ($AllowUnsignedBeta -and -not $IsBeta) {
            throw "Authenticode signature verification failed (status: $($Sig.Status)). -AllowUnsignedBeta is only permitted for -beta. prereleases, never stable releases."
        } else {
            throw "Authenticode signature verification failed (status: $($Sig.Status)). Refusing to execute installer. For unsigned -beta. prereleases only, pass -AllowUnsignedBeta."
        }
    } else {
        Write-Host "Authenticode signature verified: $($Sig.SignerCertificate.Subject)"
    }

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $Proc = Start-Process -FilePath $AssetPath -ArgumentList "/S", "/D=$InstallDir" -Wait -PassThru
    if ($Proc.ExitCode -ne 0) {
        throw "Installer exited with code $($Proc.ExitCode)."
    }

    Write-Host "Waylode $Version installed to $InstallDir."
} finally {
    if (Test-Path $TempDir) {
        Remove-Item -Path $TempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
