<#
.SYNOPSIS
    Waylode Windows installer with strict Sigstore, SHA-256, and Authenticode verification.
.DESCRIPTION
    Downloads the requested Waylode release over TLS 1.2+ HTTPS, verifies the
    signed Waylode_<version>_SHA256SUMS.txt manifest via cosign verify-blob or
    gh attestation verify pinned to GitHub OIDC and the release workflow identity
    (fail-closed by default), verifies the installer SHA-256 digest, checks
    Authenticode signatures (fail-closed by default; requires -AllowUnsignedBeta
    to run unsigned SHA-256-verified -beta. builds), and installs into the
    user-local directory without elevation.
#>
[CmdletBinding()]
param(
    [ValidateSet("stable", "preview")]
    [string]$Channel = "stable",

    [string]$Version = "v0.2.0-beta.2",

    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Waylode"),

    [switch]$AllowUnsignedBeta,

    [switch]$AllowUnverifiedChecksums,

    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 -bor [Net.SecurityProtocolType]::Tls13

if ($Version -notmatch '^v[0-9]+\.[0-9]+\.[0-9]+([-.][0-9A-Za-z.]+)?$') {
    throw "Invalid version tag '$Version'. Expected format vMAJOR.MINOR.PATCH."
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
$BundleName = "${SumsName}.sigstore.json"
$BaseUrl = "https://github.com/$Repo/releases/download/$Version"
$AssetUrl = "$BaseUrl/$AssetName"
$SumsUrl = "$BaseUrl/$SumsName"
$BundleUrl = "$BaseUrl/$BundleName"
$OidcIssuer = "https://token.actions.githubusercontent.com"
$WorkflowPath = "$Repo/.github/workflows/release.yml"
$WorkflowUri = "https://github.com/$WorkflowPath@refs/tags/$Version"

if ($AssetUrl -notlike "https://*" -or $SumsUrl -notlike "https://*" -or $BundleUrl -notlike "https://*") {
    throw "Refusing non-HTTPS download URL."
}

if ($DryRun) {
    [PSCustomObject]@{
        Channel     = $Channel
        Version     = $Version
        Architecture = $HostArch
        AssetUrl    = $AssetUrl
        SumsUrl     = $SumsUrl
        BundleUrl   = $BundleUrl
        OidcIssuer  = $OidcIssuer
        WorkflowUri = $WorkflowUri
        InstallDir  = $InstallDir
    } | Format-List
    return
}

$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("waylode-install-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TempDir -Force | Out-Null

try {
    $SumsPath = Join-Path $TempDir $SumsName
    $BundlePath = Join-Path $TempDir $BundleName
    $AssetPath = Join-Path $TempDir $AssetName

    Write-Host "Downloading $SumsName, $BundleName, and $AssetName ($Channel)..."
    Invoke-WebRequest -Uri $SumsUrl -OutFile $SumsPath -UseBasicParsing
    Invoke-WebRequest -Uri $BundleUrl -OutFile $BundlePath -UseBasicParsing

    $CosignCmd = Get-Command cosign -ErrorAction SilentlyContinue
    $GhCmd = Get-Command gh -ErrorAction SilentlyContinue
    if ($CosignCmd) {
        & $CosignCmd.Source verify-blob `
            --bundle $BundlePath `
            --certificate-identity $WorkflowUri `
            --certificate-oidc-issuer $OidcIssuer `
            $SumsPath | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "Sigstore verification failed for $SumsName. Refusing to trust checksums."
        }
        Write-Host "Verified $SumsName signature with cosign."
    } elseif ($GhCmd) {
        & $GhCmd.Source attestation verify $SumsPath `
            --repo $Repo `
            --signer-workflow $WorkflowPath `
            --cert-oidc-issuer $OidcIssuer | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "GitHub attestation verification failed for $SumsName. Refusing to trust checksums."
        }
        Write-Host "Verified $SumsName provenance with gh attestation verify."
    } elseif ($AllowUnverifiedChecksums) {
        Write-Warning "Neither 'cosign' nor 'gh' is installed; continuing without checksum signature verification only because -AllowUnverifiedChecksums was explicitly passed."
    } else {
        throw "Neither 'cosign' nor 'gh' is installed; refusing to trust unverified $SumsName. Install cosign or gh, or pass -AllowUnverifiedChecksums to opt out."
    }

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

    $IsBeta = $CleanVersion -match '-beta\.'
    $Sig = Get-AuthenticodeSignature -FilePath $AssetPath
    if ($Sig.Status -ne "Valid") {
        if ($IsBeta -and $AllowUnsignedBeta) {
            Write-Warning "Authenticode signature status is '$($Sig.Status)'; continuing for SHA-256-verified beta build ($Version) because -AllowUnsignedBeta was explicitly passed."
        } elseif ($IsBeta) {
            throw "Authenticode signature verification failed (status: $($Sig.Status)) for beta build ($Version). Pass -AllowUnsignedBeta to allow running an unsigned SHA-256-verified beta installer."
        } else {
            throw "Authenticode signature verification failed (status: $($Sig.Status)). Refusing to execute installer."
        }
    } else {
        Write-Host "Authenticode signature verified: $($Sig.SignerCertificate.Subject)"
    }

    $ConfigDir = if ($env:WAYLODE_CONFIG_DIR) {
        $env:WAYLODE_CONFIG_DIR
    } else {
        Join-Path $env:USERPROFILE ".config\waylode"
    }
    New-Item -ItemType Directory -Path $ConfigDir -Force | Out-Null
    $ChannelJson = "{`"channel`":`"$Channel`"}`n"
    Set-Content -Path (Join-Path $ConfigDir "channel.json") -Value $ChannelJson -Encoding UTF8

    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null
    $Proc = Start-Process -FilePath $AssetPath -ArgumentList "/S", "/D=$InstallDir" -Wait -PassThru
    if ($Proc.ExitCode -ne 0) {
        throw "Installer exited with code $($Proc.ExitCode)."
    }

    Write-Host "Waylode $Version installed to $InstallDir (channel: $Channel)."
} finally {
    if (Test-Path $TempDir) {
        Remove-Item -Path $TempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
