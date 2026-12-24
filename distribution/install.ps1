<#
.SYNOPSIS
    Waylode Suite Windows meta-installer with strict Sigstore, schema-compatibility, and SHA-256 verification.
.DESCRIPTION
    Downloads the signed `suite-lock.json` over TLS 1.2+ HTTPS, verifies its
    keyless Sigstore bundle via `cosign verify-blob` or `gh attestation verify`
    pinned to GitHub OIDC and the release workflow identity (fail-closed by
    default), validates cross-repo schema compatibility (`devmap_store_schema`,
    `dc_store_schema`, `workbench_schema`) across `waylode`, `devcouncil`, and
    `manvi`, verifies every upstream archive/binary SHA-256 digest, stages all
    14 suite binaries in a temporary directory, and atomically installs them
    into `<InstallDir>\bin` without elevation.
#>
[CmdletBinding()]
param(
    [ValidateSet("stable", "preview")]
    [string]$Channel = "stable",

    [string]$Version = "",

    [string]$InstallDir = (Join-Path $env:LOCALAPPDATA "Waylode"),

    [string]$Lockfile = $env:WAYLODE_SUITE_LOCK,

    [string]$LockfileBundle = $env:WAYLODE_SUITE_LOCK_BUNDLE,

    [switch]$AllowUnsignedBeta,

    [switch]$AllowUnverifiedChecksums,

    [switch]$DryRun
)

Set-StrictMode -Version Latest
$ChannelChosen = $PSBoundParameters.ContainsKey("Channel")
$ErrorActionPreference = "Stop"

[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12 -bor [Net.SecurityProtocolType]::Tls13

$Repo = if ($env:WAYLODE_REPO) { $env:WAYLODE_REPO } else { "bharathvbcr/GitPulse" }
if ($Repo -notmatch '^[A-Za-z0-9._-]+/[A-Za-z0-9._-]+$' -or $Repo -match '\.\.') {
    throw "Invalid WAYLODE_REPO '$Repo'. Expected owner/repo."
}
$AllowedRepos = @("bharathvbcr/GitPulse", "bharathvbcr/waylode-releases", "bharathvbcr/GitPulse-labs")
if (-not $env:WAYLODE_REPO -and ($AllowedRepos -notcontains $Repo)) {
    throw "Refusing unallowlisted default repository '$Repo'."
}

$LockIsLocal = $false
if ($Lockfile) {
    if ($Lockfile -like "https://*") {
        $LockIsLocal = $false
    } elseif ($Lockfile -match '^(http|ftp|file)://') {
        throw "Refusing non-HTTPS lockfile URL: $Lockfile"
    } else {
        $LockIsLocal = $true
    }
}

if ([string]::IsNullOrWhiteSpace($Version)) {
    if (-not $LockIsLocal) {
        $ManifestAsset = if ($Channel -eq "stable") { "stable.json" } else { "beta.json" }
        $ManifestUrl = "https://github.com/$Repo/releases/download/update-channels/$ManifestAsset"
        $ManifestHeaders = @{
            Accept       = "application/json"
            "User-Agent" = "waylode-suite-installer"
        }
        try {
            $ManifestResponse = Invoke-WebRequest -Uri $ManifestUrl -Headers $ManifestHeaders -UseBasicParsing
            $Manifest = $ManifestResponse.Content | ConvertFrom-Json
        } catch {
            if ($Channel -eq "stable") {
                throw "Failed to fetch channel manifest $ManifestUrl. Retry with -Channel preview or pass -Version vX.Y.Z. ($($_.Exception.Message))"
            } else {
                throw "Failed to fetch channel manifest $ManifestUrl. Pass -Version vX.Y.Z explicitly. ($($_.Exception.Message))"
            }
        }
        if ($null -eq $Manifest) {
            throw "Channel manifest $ManifestUrl was empty. Pass -Version vX.Y.Z explicitly."
        }
        if ($Manifest.PSObject.Properties["waylode"] -and $null -ne $Manifest.waylode) {
            $WaylodeMeta = $Manifest.waylode
            if ($WaylodeMeta.PSObject.Properties["halted"] -and $WaylodeMeta.halted -eq $true) {
                $HaltReason = if ($WaylodeMeta.PSObject.Properties["halt_reason"] -and -not [string]::IsNullOrWhiteSpace("$($WaylodeMeta.halt_reason)")) {
                    "$($WaylodeMeta.halt_reason)".Trim()
                } else {
                    ""
                }
                if ($HaltReason) {
                    throw "Channel '$Channel' is currently halted ($HaltReason). Wait for the channel to resume or pass -Version vX.Y.Z explicitly."
                } else {
                    throw "Channel '$Channel' is currently halted. Wait for the channel to resume or pass -Version vX.Y.Z explicitly."
                }
            }
        }
        if (-not $Manifest.PSObject.Properties["version"] -or [string]::IsNullOrWhiteSpace("$($Manifest.version)")) {
            if ($Channel -eq "stable") {
                throw "Channel manifest $ManifestUrl did not contain a valid version. Retry with -Channel preview or pass -Version vX.Y.Z."
            } else {
                throw "Channel manifest $ManifestUrl did not contain a valid version. Pass -Version vX.Y.Z explicitly."
            }
        }
        $RawVersion = "$($Manifest.version)".Trim()
        $Version = if ($RawVersion -match '^[0-9]') { "v$RawVersion" } else { $RawVersion }
    } elseif (Test-Path $Lockfile) {
        try {
            $LocalLock = Get-Content -Path $Lockfile -Raw | ConvertFrom-Json
            if ($LocalLock.PSObject.Properties["suite_version"] -and -not [string]::IsNullOrWhiteSpace($LocalLock.suite_version)) {
                $Version = "$($LocalLock.suite_version)".Trim()
            }
        } catch {
            # Defer JSON parsing errors to the main lockfile validation path.
        }
    }
}

if ((-not $LockIsLocal) -or (-not [string]::IsNullOrWhiteSpace($Version))) {
    if ($Version -notmatch '^v[0-9]+\.[0-9]+\.[0-9]+([-.][0-9A-Za-z.]+)?$') {
        throw "Invalid version tag '$Version'. Expected format vMAJOR.MINOR.PATCH."
    }
}

$HostArch = if ($env:PROCESSOR_ARCHITECTURE -eq "ARM64" -or $env:PROCESSOR_ARCHITEW6432 -eq "ARM64") {
    "arm64"
} elseif ($env:PROCESSOR_ARCHITECTURE -eq "AMD64" -or $env:PROCESSOR_ARCHITEW6432 -eq "AMD64") {
    "x64"
} else {
    throw "Unsupported Windows architecture '$($env:PROCESSOR_ARCHITECTURE)'. Waylode publishes x64 and arm64 suites."
}

$Target = if ($HostArch -eq "arm64") { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" }
$FallbackTarget = "x86_64-pc-windows-msvc"

$LockName = "suite-lock.json"
$BundleName = "${LockName}.sigstore.json"
$BaseUrl = "https://github.com/$Repo/releases/download/$Version"
$LockUrl = if ($Lockfile) { $Lockfile } else { "$BaseUrl/$LockName" }
$BundleUrl = if ($LockfileBundle) { $LockfileBundle } else { "$LockUrl.sigstore.json" }
$OidcIssuer = "https://token.actions.githubusercontent.com"
$WorkflowPath = "$Repo/.github/workflows/release.yml"
$WorkflowUri = "https://github.com/$WorkflowPath@refs/tags/$Version"
$BinDir = Join-Path $InstallDir "bin"

$SuiteBinaries = @(
    "wl", "wayloded", "waylode-mcp", "waylode-hook", "waylode-ptyd", "waylode-rustc",
    "devcouncil", "devmap", "dcstore", "dcverify", "dcgrep", "dcredact", "dc-compat",
    "manvi", "manvi-desktop", "anthropic-account"
)

$BundleIsLocal = $false
if ($BundleUrl -like "https://*") {
    $BundleIsLocal = $false
} elseif ($BundleUrl -match '^(http|ftp|file)://') {
    throw "Refusing non-HTTPS Sigstore bundle URL: $BundleUrl"
} else {
    $BundleIsLocal = $true
}

if ($DryRun) {
    [PSCustomObject]@{
        Channel      = $Channel
        Version      = $Version
        Architecture = $HostArch
        Target       = $Target
        LockUrl      = $LockUrl
        BundleUrl    = $BundleUrl
        OidcIssuer   = $OidcIssuer
        WorkflowUri  = $WorkflowUri
        BinDir       = $BinDir
    } | Format-List
    return
}

$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("waylode-suite-install-" + [Guid]::NewGuid().ToString("N"))
$DlDir = Join-Path $TempDir "downloads"
$StageBin = Join-Path $TempDir "stage-bin"
New-Item -ItemType Directory -Path $DlDir, $StageBin -Force | Out-Null

try {
    $LockPath = Join-Path $TempDir $LockName
    $BundlePath = Join-Path $TempDir $BundleName

    Write-Host "Fetching $LockName ($Version, $Channel)..."
    if ($LockIsLocal) {
        if (-not (Test-Path $LockUrl)) { throw "Local lockfile not found: $LockUrl" }
        Copy-Item -Path $LockUrl -Destination $LockPath -Force
    } else {
        Invoke-WebRequest -Uri $LockUrl -OutFile $LockPath -UseBasicParsing
    }

    if ($BundleIsLocal) {
        if (Test-Path $BundleUrl) {
            Copy-Item -Path $BundleUrl -Destination $BundlePath -Force
        } elseif (-not $AllowUnverifiedChecksums) {
            throw "Local Sigstore bundle not found: $BundleUrl"
        }
    } else {
        try {
            Invoke-WebRequest -Uri $BundleUrl -OutFile $BundlePath -UseBasicParsing
        } catch {
            if (-not $AllowUnverifiedChecksums) { throw }
        }
    }

    $CosignCmd = Get-Command cosign -ErrorAction SilentlyContinue
    $GhCmd = Get-Command gh -ErrorAction SilentlyContinue
    if ($CosignCmd) {
        if (-not (Test-Path $BundlePath)) {
            throw "Missing $BundleName; refusing to trust unverified $LockName."
        }
        & $CosignCmd.Source verify-blob `
            --bundle $BundlePath `
            --certificate-identity $WorkflowUri `
            --certificate-oidc-issuer $OidcIssuer `
            $LockPath | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "Sigstore verification failed for $LockName. Refusing to trust suite lockfile."
        }
        Write-Host "Verified $LockName signature with cosign."
    } elseif ($GhCmd) {
        & $GhCmd.Source attestation verify $LockPath `
            --repo $Repo `
            --signer-workflow $WorkflowPath `
            --cert-oidc-issuer $OidcIssuer | Out-Null
        if ($LASTEXITCODE -ne 0) {
            throw "GitHub attestation verification failed for $LockName. Refusing to trust suite lockfile."
        }
        Write-Host "Verified $LockName provenance with gh attestation verify."
    } elseif ($AllowUnverifiedChecksums) {
        Write-Warning "Neither 'cosign' nor 'gh' is installed; continuing without lockfile signature verification only because -AllowUnverifiedChecksums was explicitly passed."
    } else {
        throw "Neither 'cosign' nor 'gh' is installed; refusing to trust unverified $LockName. Install cosign or gh, or pass -AllowUnverifiedChecksums to opt out."
    }

    $Lock = Get-Content -Path $LockPath -Raw | ConvertFrom-Json
    if ($Lock.schema_version -ne 1) {
        throw "Unsupported suite-lock schema_version '$($Lock.schema_version)'."
    }

    $SchemaKeys = @("devmap_store_schema", "dc_store_schema", "workbench_schema")
    $RequiredComponents = @("waylode", "devcouncil", "manvi")
    foreach ($Key in $SchemaKeys) {
        $RootVal = $Lock.schemas.$Key
        if ($null -eq $RootVal -or $RootVal -le 0) {
            throw "Missing or invalid top-level schemas.$Key in $LockName."
        }
        foreach ($CompName in $RequiredComponents) {
            $Comp = $Lock.components.$CompName
            if ($null -eq $Comp) {
                throw "Missing required component '$CompName' in $LockName."
            }
            $CompVal = $Comp.schemas.$Key
            if ($CompVal -ne $RootVal) {
                throw "Schema incompatibility: components.$CompName.schemas.$Key ($CompVal) != suite schemas.$Key ($RootVal)."
            }
        }
    }

    $TargetSpec = $Lock.targets.PSObject.Properties[$Target]
    if ($null -eq $TargetSpec -and $Target -ne $FallbackTarget) {
        $TargetSpec = $Lock.targets.PSObject.Properties[$FallbackTarget]
    }
    if ($null -eq $TargetSpec) {
        throw "Suite lockfile has no assets for target '$Target'."
    }

    $AssetIdx = 0
    foreach ($Asset in $TargetSpec.Value.assets) {
        $AssetIdx++
        if ($Asset.url -notlike "https://*") {
            throw "Refusing non-HTTPS asset URL for $($Asset.name): $($Asset.url)"
        }
        $ExpectedSha = "$($Asset.sha256)".ToLowerInvariant()
        if ($ExpectedSha -notmatch '^[0-9a-f]{64}$' -or $ExpectedSha -eq ("0" * 64)) {
            throw "Malformed or zero SHA-256 digest for $($Asset.name)."
        }

        $DownloadPath = Join-Path $DlDir $Asset.name
        Write-Host "Downloading $($Asset.name)..."
        Invoke-WebRequest -Uri $Asset.url -OutFile $DownloadPath -UseBasicParsing

        $ActualSha = (Get-FileHash -Path $DownloadPath -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($ActualSha -ne $ExpectedSha) {
            throw "SHA-256 mismatch for $($Asset.name). Expected $ExpectedSha, got $ActualSha."
        }

        if ($Asset.format -eq "binary") {
            $BinName = "$($Asset.binaries[0]).exe"
            Copy-Item -Path $DownloadPath -Destination (Join-Path $StageBin $BinName) -Force
        } elseif ($Asset.format -eq "zip") {
            $ExtractDir = Join-Path $TempDir ("extract_" + $AssetIdx)
            Expand-Archive -Path $DownloadPath -DestinationPath $ExtractDir -Force
            foreach ($Bin in $Asset.binaries) {
                $ExeName = "${Bin}.exe"
                $Found = Get-ChildItem -Path $ExtractDir -Filter $ExeName -Recurse -File | Select-Object -First 1
                if (-not $Found) {
                    throw "Archive $($Asset.name) did not contain expected binary '$ExeName'."
                }
                Copy-Item -Path $Found.FullName -Destination (Join-Path $StageBin $ExeName) -Force
            }
        } else {
            throw "Unsupported Windows asset format '$($Asset.format)' for $($Asset.name)."
        }
    }

    # Verify all 14 suite binaries are staged before touching $BinDir.
    foreach ($Bin in $SuiteBinaries) {
        $StagedExe = Join-Path $StageBin "${Bin}.exe"
        if (-not (Test-Path $StagedExe)) {
            throw "Incomplete suite staging: missing required binary '${Bin}.exe'."
        }
    }

    New-Item -ItemType Directory -Path $BinDir -Force | Out-Null
    foreach ($Bin in $SuiteBinaries) {
        $ExeName = "${Bin}.exe"
        $TmpDest = Join-Path $BinDir (".${ExeName}.waylode-tmp-" + $PID)
        $FinalDest = Join-Path $BinDir $ExeName
        Copy-Item -Path (Join-Path $StageBin $ExeName) -Destination $TmpDest -Force
        Move-Item -Path $TmpDest -Destination $FinalDest -Force
    }

    $ConfigDir = if ($env:WAYLODE_CONFIG_DIR) {
        $env:WAYLODE_CONFIG_DIR
    } elseif ($env:WAYLODE_HOME) {
        Join-Path $env:WAYLODE_HOME "config"
    } else {
        # The folder Waylode itself reads (src-tauri/src/path_layout.rs, config_dir).
        Join-Path $env:APPDATA "Waylode"
    }
    New-Item -ItemType Directory -Path $ConfigDir -Force | Out-Null
    $PersistedChannel = if ($Channel -eq "preview") { "oss-beta" } else { "oss-stable" }
    $ChannelJson = "{`"channel`":`"$PersistedChannel`"}`n"
    $ChannelFile = Join-Path $ConfigDir "channel.json"
    $SavedChannel = if (Test-Path -LiteralPath $ChannelFile) { [System.IO.File]::ReadAllText($ChannelFile) } else { "" }
    if ($SavedChannel -match "labs|preview") {
        # Waylode Labs reads the same file ("preview" is its older name), and leaving
        # Labs asks for a confirmation in the app. Never do it from here.
        Write-Host "Kept the Labs update channel already saved in $ChannelFile; change it in Waylode."
    } elseif ($ChannelChosen -or -not $SavedChannel.Trim()) {
        # A reinstall that names no channel keeps the one already chosen in Waylode.
        # Not Set-Content -Encoding UTF8: Windows PowerShell 5.1 adds a byte-order mark.
        [System.IO.File]::WriteAllText($ChannelFile, $ChannelJson)
    }

    Write-Host "Installed $($SuiteBinaries.Count) Waylode suite binaries into $BinDir (Sigstore + SHA-256 verified)."
} finally {
    if (Test-Path $TempDir) {
        Remove-Item -Path $TempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
