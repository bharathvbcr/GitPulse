<#
.SYNOPSIS
    Download and verify a published Waylode Windows installer against Waylode_<version>_SHA256SUMS.txt.

.DESCRIPTION
    Resolves the Windows installer asset matching scripts/check-release-assets.mjs
    (Waylode_<version>_<arch>-setup.exe or Waylode_<version>_<arch>_en-US.msi),
    downloads Waylode_<version>_SHA256SUMS.txt, and verifies the SHA-256 digest
    before launching or saving the installer.

    Signing notice:
    Windows installers are currently UNSIGNED (no Authenticode certificate yet).
    Windows SmartScreen will show "Windows protected your PC" on first run; choose
    "More info" -> "Run anyway" only after SHA-256 verification succeeds.

.PARAMETER Version
    Release version without leading 'v' (default: 0.2.0-beta.2).

.PARAMETER Arch
    Target Windows architecture: x64 or arm64 (auto-detected when omitted).

.PARAMETER Format
    Installer format: exe (NSIS, default) or msi (WiX).

.PARAMETER DryRun
    Emit resolved asset and checksum URLs without downloading or executing anything.
#>
[CmdletBinding()]
param(
    [string]$Version = "0.2.0-beta.2",
    [ValidateSet("", "x64", "arm64")]
    [string]$Arch = "",
    [ValidateSet("exe", "msi")]
    [string]$Format = "exe",
    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$Repo = "bharathvbcr/GitPulse"
$NormalizedVersion = $Version.TrimStart("v")

if ([string]::IsNullOrEmpty($Arch)) {
    $ProcArch = $env:PROCESSOR_ARCHITECTURE
    if ($ProcArch -eq "ARM64") {
        $Arch = "arm64"
    } else {
        $Arch = "x64"
    }
}

if ($Format -eq "msi") {
    $AssetName = "Waylode_${NormalizedVersion}_${Arch}_en-US.msi"
} else {
    $AssetName = "Waylode_${NormalizedVersion}_${Arch}-setup.exe"
}

$Tag = "v${NormalizedVersion}"
$BaseUrl = "https://github.com/${Repo}/releases/download/${Tag}"
$ChecksumsName = "Waylode_${NormalizedVersion}_SHA256SUMS.txt"
$AssetUrl = "${BaseUrl}/${AssetName}"
$ChecksumsUrl = "${BaseUrl}/${ChecksumsName}"

if ($DryRun) {
    Write-Output "VERSION=${NormalizedVersion}"
    Write-Output "ARCH=${Arch}"
    Write-Output "FORMAT=${Format}"
    Write-Output "ASSET_NAME=${AssetName}"
    Write-Output "ASSET_URL=${AssetUrl}"
    Write-Output "CHECKSUMS_NAME=${ChecksumsName}"
    Write-Output "CHECKSUMS_URL=${ChecksumsUrl}"
    exit 0
}

Write-Warning "Waylode Windows installers are currently unsigned (no Authenticode certificate yet). SmartScreen may prompt after verification."

$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("waylode-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TempDir -Force | Out-Null

try {
    $ChecksumsPath = Join-Path $TempDir $ChecksumsName
    $AssetPath = Join-Path $TempDir $AssetName

    Write-Host "Downloading ${ChecksumsName}..."
    Invoke-WebRequest -Uri $ChecksumsUrl -OutFile $ChecksumsPath -UseBasicParsing

    Write-Host "Downloading ${AssetName}..."
    Invoke-WebRequest -Uri $AssetUrl -OutFile $AssetPath -UseBasicParsing

    $ExpectedLine = Get-Content -Path $ChecksumsPath | Where-Object { $_ -match "^([a-fA-F0-9]{64})\s+$([regex]::Escape($AssetName))$" } | Select-Object -First 1
    if (-not $ExpectedLine) {
        throw "Asset ${AssetName} was not found in ${ChecksumsName}."
    }

    $ExpectedHash = ($ExpectedLine -split "\s+")[0].ToLowerInvariant()
    $ActualHash = (Get-FileHash -Path $AssetPath -Algorithm SHA256).Hash.ToLowerInvariant()

    if ($ActualHash -ne $ExpectedHash) {
        throw "SHA-256 mismatch for ${AssetName}: expected ${ExpectedHash}, got ${ActualHash}."
    }

    Write-Host "SHA-256 verified (${ActualHash})."
    $DestPath = Join-Path (Get-Location).Path $AssetName
    Copy-Item -Path $AssetPath -Destination $DestPath -Force
    Write-Host "Saved verified installer to ${DestPath}."
    Write-Host "Run the installer to complete installation (SmartScreen: More info -> Run anyway)."
} finally {
    if (Test-Path $TempDir) {
        Remove-Item -Path $TempDir -Recurse -Force
    }
}
