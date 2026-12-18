//! Integration tests for Ed25519-signed sidecar release manifests, schema
//! parity (`devmap-store`, `dc-store`, `WORKBENCH_SCHEMA`), fallback
//! resolution, and compiler-free onboarding preflight/ladder assessment.

use base64::Engine as _;
use ed25519_dalek::{Signer as _, SigningKey};
use waylode_lib::tool_install::release::{
    canonical_sidecar_manifest_payload, resolve_manifest_release, resolve_with_fallback,
    verify_schema_parity, verify_sidecar_manifest_signature, verify_sidecar_manifest_signature_any,
    AssetFormat, ManifestAssetEntry, PinnedRelease, ReleaseAvailability, SignedReleaseManifest,
    SUPPORTED_TARGET_TRIPLES,
};
use waylode_lib::tool_install::{
    assess_ladder_for_status, assess_ladder_with_pins, preflight_with, ExternalTool, InstallRung,
    PUBLIC_DEVMAP_REPO, PUBLIC_MANVI_REPO,
};

fn build_signed_manifest(
    signing: &SigningKey,
    tool: &str,
    version: &str,
    devmap_store_schema: Option<i32>,
    dc_store_schema: Option<u32>,
    workbench_schema: Option<i64>,
) -> SignedReleaseManifest {
    let assets = SUPPORTED_TARGET_TRIPLES
        .iter()
        .filter(|triple| !(tool == "manvi" && triple.contains("windows")))
        .map(|triple| {
            let (ext, format) = if triple.contains("windows") {
                ("zip", "zip")
            } else if tool == "manvi" {
                ("bin", "raw")
            } else {
                ("tar.xz", "tar.xz")
            };
            let asset_name = format!("{tool}-{version}-{triple}.{ext}");
            let repo = if tool == "manvi" {
                PUBLIC_MANVI_REPO
            } else {
                PUBLIC_DEVMAP_REPO
            };
            ManifestAssetEntry {
                target: (*triple).to_string(),
                asset_url: format!("{repo}/releases/download/{version}/{asset_name}"),
                asset_name,
                sha256: "ab".repeat(32),
                format: format.to_string(),
            }
        })
        .collect();

    let mut manifest = SignedReleaseManifest {
        schema_version: 1,
        tool: tool.to_string(),
        version: version.to_string(),
        devmap_store_schema,
        dc_store_schema,
        workbench_schema,
        signature: String::new(),
        assets,
    };
    let payload = canonical_sidecar_manifest_payload(&manifest);
    let sig = signing.sign(&payload);
    manifest.signature = base64::engine::general_purpose::STANDARD.encode(sig.to_bytes());
    manifest
}

#[test]
fn signed_manifest_verifies_all_five_targets_and_enforces_schema_parity() {
    let signing = SigningKey::from_bytes(&[7u8; 32]);
    let verifying = signing.verifying_key().to_bytes();

    let devmap = build_signed_manifest(
        &signing,
        "devmap",
        "v0.3.0",
        Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
        Some(dc_store::SCHEMA_VERSION),
        Some(dc_store::workbench::WORKBENCH_SCHEMA),
    );
    assert!(verify_sidecar_manifest_signature(&devmap, &verifying).is_ok());
    assert!(verify_schema_parity(ExternalTool::Devmap, &devmap).is_ok());

    for triple in SUPPORTED_TARGET_TRIPLES {
        let ladder = assess_ladder_with_pins(
            ExternalTool::Devmap,
            &[],
            Some((&devmap, &verifying)),
            triple,
            None,
        );
        let prebuilt = ladder
            .rungs
            .iter()
            .find(|r| r.rung == InstallRung::PrebuiltRelease)
            .expect("prebuilt rung");
        assert!(prebuilt.available, "devmap unavailable on {triple}");
    }

    let manvi = build_signed_manifest(
        &signing,
        "manvi",
        "v0.1.0",
        Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
        Some(dc_store::SCHEMA_VERSION),
        Some(dc_store::workbench::WORKBENCH_SCHEMA),
    );
    assert!(verify_schema_parity(ExternalTool::Manvi, &manvi).is_ok());

    for triple in SUPPORTED_TARGET_TRIPLES {
        let ladder = assess_ladder_with_pins(
            ExternalTool::Manvi,
            &[],
            Some((&manvi, &verifying)),
            triple,
            None,
        );
        let prebuilt = ladder
            .rungs
            .iter()
            .find(|r| r.rung == InstallRung::PrebuiltRelease)
            .expect("prebuilt rung");
        if triple.contains("windows") {
            assert!(!prebuilt.available, "manvi must be unavailable on Windows");
        } else {
            assert!(prebuilt.available, "manvi unavailable on {triple}");
        }
    }
}

#[test]
fn signed_manifest_rejects_tamper_schema_mismatch_non_https_and_downgrade() {
    let signing = SigningKey::from_bytes(&[11u8; 32]);
    let verifying = signing.verifying_key().to_bytes();

    // 1. Tampered signature.
    let mut tampered = build_signed_manifest(
        &signing,
        "devmap",
        "v0.3.0",
        Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
        Some(dc_store::SCHEMA_VERSION),
        Some(dc_store::workbench::WORKBENCH_SCHEMA),
    );
    tampered.assets[0].sha256 = "ff".repeat(32);
    assert!(matches!(
        resolve_manifest_release(
            &tampered,
            ExternalTool::Devmap,
            "aarch64-apple-darwin",
            None,
            &verifying,
        ),
        ReleaseAvailability::Unavailable { ref reason } if reason.contains("signature")
    ));

    // 2. Mismatched devmap_store_schema.
    let bad_devmap = build_signed_manifest(
        &signing,
        "devmap",
        "v0.3.0",
        Some(devmap_store::schema::CURRENT_SCHEMA_VERSION + 1),
        Some(dc_store::SCHEMA_VERSION),
        Some(dc_store::workbench::WORKBENCH_SCHEMA),
    );
    assert!(matches!(
        resolve_manifest_release(
            &bad_devmap,
            ExternalTool::Devmap,
            "aarch64-apple-darwin",
            None,
            &verifying,
        ),
        ReleaseAvailability::Unavailable { ref reason } if reason.contains("newer than")
    ));

    // 3. Mismatched dc_store_schema.
    let bad_dc = build_signed_manifest(
        &signing,
        "manvi",
        "v0.1.0",
        None,
        Some(dc_store::SCHEMA_VERSION + 1),
        Some(dc_store::workbench::WORKBENCH_SCHEMA),
    );
    assert!(matches!(
        resolve_manifest_release(
            &bad_dc,
            ExternalTool::Manvi,
            "aarch64-apple-darwin",
            None,
            &verifying,
        ),
        ReleaseAvailability::Unavailable { ref reason } if reason.contains("dc_store schema")
    ));

    // 4. Mismatched workbench_schema.
    let bad_wb = build_signed_manifest(
        &signing,
        "manvi",
        "v0.1.0",
        None,
        Some(dc_store::SCHEMA_VERSION),
        Some(dc_store::workbench::WORKBENCH_SCHEMA - 1),
    );
    assert!(matches!(
        resolve_manifest_release(
            &bad_wb,
            ExternalTool::Manvi,
            "aarch64-apple-darwin",
            None,
            &verifying,
        ),
        ReleaseAvailability::Unavailable { ref reason } if reason.contains("workbench_schema")
    ));

    // 5. Non-HTTPS URL.
    let mut http_m = build_signed_manifest(
        &signing,
        "devmap",
        "v0.3.0",
        Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
        None,
        None,
    );
    http_m.assets[0].asset_url = "http://insecure.example/devmap.tar.xz".to_string();
    let payload = canonical_sidecar_manifest_payload(&http_m);
    http_m.signature =
        base64::engine::general_purpose::STANDARD.encode(signing.sign(&payload).to_bytes());
    assert!(matches!(
        resolve_manifest_release(
            &http_m,
            ExternalTool::Devmap,
            "aarch64-apple-darwin",
            None,
            &verifying,
        ),
        ReleaseAvailability::Unavailable { ref reason } if reason.contains("https://")
    ));

    // 6. Downgrade refusal.
    let ok_m = build_signed_manifest(
        &signing,
        "devmap",
        "v0.3.0",
        Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
        None,
        None,
    );
    assert!(matches!(
        resolve_manifest_release(
            &ok_m,
            ExternalTool::Devmap,
            "aarch64-apple-darwin",
            Some("devmap 0.4.0"),
            &verifying,
        ),
        ReleaseAvailability::Unavailable { ref reason } if reason.contains("downgrade")
    ));
}

#[test]
fn fallback_and_preflight_without_compilers_and_rollover_keys() {
    let primary = SigningKey::from_bytes(&[13u8; 32]);
    let secondary = SigningKey::from_bytes(&[17u8; 32]);
    let keys = [
        primary.verifying_key().to_bytes(),
        secondary.verifying_key().to_bytes(),
    ];

    let manifest = build_signed_manifest(
        &secondary,
        "devmap",
        "v0.3.1",
        Some(devmap_store::schema::CURRENT_SCHEMA_VERSION),
        Some(dc_store::SCHEMA_VERSION),
        Some(dc_store::workbench::WORKBENCH_SCHEMA),
    );
    assert!(verify_sidecar_manifest_signature_any(&manifest, &[]).is_err());
    assert!(verify_sidecar_manifest_signature_any(&manifest, &keys).is_ok());

    let pin = [PinnedRelease {
        tool: "devmap",
        version: "v0.3.0",
        target: "aarch64-apple-darwin",
        asset_name: "devmap-cli-aarch64-apple-darwin.tar.xz",
        format: AssetFormat::TarXz,
        sha256: "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef",
    }];
    let secondary_vk = secondary.verifying_key().to_bytes();

    // Valid manifest activates v0.3.1 over static v0.3.0 pin.
    let res = resolve_with_fallback(
        &pin,
        Some((&manifest, &secondary_vk)),
        ExternalTool::Devmap,
        "aarch64-apple-darwin",
        None,
    );
    assert_eq!(res.source, "signed_manifest");
    assert!(!res.requires_toolchain_fallback);

    // Preflight with verified prebuilt + curl succeeds without cargo, cc, or go.
    let curl_only = |name: &str| (name == "curl").then(|| "/usr/bin/curl".to_string());
    let report = preflight_with(ExternalTool::Devmap, &res.availability, curl_only);
    assert!(report.ok);

    // Cold status ladder runs without panicking or probing network.
    let status_ladder = assess_ladder_for_status(ExternalTool::Devmap);
    assert!(status_ladder
        .rungs
        .iter()
        .any(|r| r.rung == InstallRung::PrebuiltRelease));
}
