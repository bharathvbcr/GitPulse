//! Integration tests for bounded macOS browser DOM edit validation,
//! `WKContentWorld.defaultClientWorld` script generation, and worktree-scoped
//! JSON edit manifest / scratch PNG persistence.

mod common;

use std::fs;
use waylode_lib::browser::{
    apply_edit_batch_script, is_allowed_edit_attribute, is_allowed_style_property,
    parse_edit_batch_eval_result, reset_edits_script, validate_edit_batch,
    write_browser_snapshot_png, write_worktree_edit_manifest, BrowserDomEdit, BrowserDomEditKind,
    BrowserEditManifest, BrowserEditManifestTarget, MAX_EDIT_BATCH,
};

fn edit(
    id: &str,
    selector: &str,
    kind: BrowserDomEditKind,
    property: Option<&str>,
    value: &str,
) -> BrowserDomEdit {
    BrowserDomEdit {
        id: id.into(),
        selector: selector.into(),
        frame_url: None,
        shadow_host: None,
        kind,
        property: property.map(str::to_owned),
        value: value.into(),
        original_value: None,
    }
}

#[test]
fn validates_allowlisted_edits_and_rejects_unsafe_inputs() {
    assert!(is_allowed_style_property("padding-top"));
    assert!(is_allowed_style_property("Color"));
    assert!(!is_allowed_style_property("behavior"));
    assert!(!is_allowed_style_property("background-image"));

    assert!(is_allowed_edit_attribute("aria-label"));
    assert!(is_allowed_edit_attribute("href"));
    assert!(!is_allowed_edit_attribute("onclick"));
    assert!(!is_allowed_edit_attribute("ONERROR"));
    assert!(!is_allowed_edit_attribute("srcdoc"));
    assert!(!is_allowed_edit_attribute("src"));
    assert!(!is_allowed_edit_attribute("style"));

    let batch = vec![
        edit(
            "e1",
            "button#deploy",
            BrowserDomEditKind::Text,
            None,
            "Ship it",
        ),
        edit(
            "e2",
            "button#deploy",
            BrowserDomEditKind::Classes,
            None,
            "btn primary  rounded ",
        ),
        edit(
            "e3",
            "button#deploy",
            BrowserDomEditKind::Style,
            Some("padding-top"),
            "12px",
        ),
        edit(
            "e4",
            "a.docs",
            BrowserDomEditKind::Attribute,
            Some("href"),
            "/docs/getting-started",
        ),
        // Rejected cases:
        edit(
            "bad-pw",
            "input[type=\"password\"]",
            BrowserDomEditKind::Text,
            None,
            "1234",
        ),
        edit(
            "bad-js-url",
            "a.docs",
            BrowserDomEditKind::Attribute,
            Some("href"),
            "  JaVa\tScRiPt:alert(1)",
        ),
        edit(
            "bad-onclick",
            "button#deploy",
            BrowserDomEditKind::Attribute,
            Some("onclick"),
            "alert(1)",
        ),
        edit(
            "bad-css-url",
            "button#deploy",
            BrowserDomEditKind::Style,
            Some("color"),
            "red; background: url(https://evil.example/x)",
        ),
        edit(
            "bad-css-prop",
            "button#deploy",
            BrowserDomEditKind::Style,
            Some("background-image"),
            "none",
        ),
        edit(
            "bad-class",
            "button#deploy",
            BrowserDomEditKind::Classes,
            None,
            "ok <script>",
        ),
    ];

    let (valid, rejected) = validate_edit_batch(&batch).expect("batch size ok");
    assert_eq!(valid.len(), 4);
    assert_eq!(valid[1].value, "btn primary rounded");
    assert_eq!(rejected.len(), 6);
    let rejected_ids: Vec<&str> = rejected.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(
        rejected_ids,
        vec![
            "bad-pw",
            "bad-js-url",
            "bad-onclick",
            "bad-css-url",
            "bad-css-prop",
            "bad-class"
        ]
    );
}

#[test]
fn rejects_oversized_edit_batch() {
    let batch: Vec<BrowserDomEdit> = (0..=MAX_EDIT_BATCH)
        .map(|i| {
            edit(
                &format!("e{i}"),
                "div.card",
                BrowserDomEditKind::Text,
                None,
                "x",
            )
        })
        .collect();
    let err = validate_edit_batch(&batch).unwrap_err();
    assert!(
        err.contains("exceeding the maximum"),
        "unexpected err: {err}"
    );
}

#[test]
fn generated_edit_and_reset_scripts_stay_isolated_and_guard_password_inputs() {
    let batch = vec![edit(
        "e1",
        "button#deploy",
        BrowserDomEditKind::Style,
        Some("color"),
        "#ffffff",
    )];
    let apply_js = apply_edit_batch_script(&batch);
    assert!(apply_js.contains("__waylodeStagedEditBaselines"));
    assert!(apply_js.contains("isSensitiveInput"));
    assert!(apply_js.contains("restoreAll()"));
    assert!(!apply_js.contains("window.ipc"));
    assert!(!apply_js.contains("__TAURI_INTERNALS__"));

    let reset_js = reset_edits_script();
    assert!(reset_js.contains("__waylodeStagedEditBaselines"));
    assert!(reset_js.contains("restoreAll()"));
    assert!(!reset_js.contains("window.ipc"));
    assert!(!reset_js.contains("__TAURI_INTERNALS__"));

    let (applied, rejected) = parse_edit_batch_eval_result(
        r#"{"applied_count":2,"rejected":[{"id":"e3","reason":"nope"}]}"#,
    )
    .expect("valid eval outcome");
    assert_eq!(applied, 2);
    assert_eq!(rejected.len(), 1);
    assert_eq!(rejected[0].id, "e3");
}

#[test]
fn writes_worktree_scoped_json_manifest_and_png_with_owner_permissions() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let manifest = BrowserEditManifest {
        version: 1,
        page_url: "http://localhost:5173/dashboard".into(),
        note: Some("Tighten CTA padding".into()),
        snapshot_path: Some("/tmp/snap.png".into()),
        targets: vec![BrowserEditManifestTarget {
            selector: "button#deploy".into(),
            short_selector: Some("button#deploy".into()),
            tag: "button".into(),
            test_id: Some("deploy-cta".into()),
            role: Some("button".into()),
            frame_url: None,
            shadow_host: None,
        }],
        edits: vec![
            edit(
                "e1",
                "button#deploy",
                BrowserDomEditKind::Style,
                Some("padding-top"),
                "12px",
            ),
            // Unsafe edit should be stripped before writing manifest
            edit(
                "bad",
                "button#deploy",
                BrowserDomEditKind::Attribute,
                Some("onclick"),
                "alert(1)",
            ),
        ],
    };

    let manifest_path = write_worktree_edit_manifest(tmp.path(), "tab-1", &manifest).unwrap();
    assert!(manifest_path.starts_with(tmp.path().join(".gitpulse/browser-edits")));
    let raw = fs::read_to_string(&manifest_path).unwrap();
    let parsed: BrowserEditManifest = serde_json::from_str(&raw).unwrap();
    assert_eq!(parsed.edits.len(), 1);
    assert_eq!(parsed.edits[0].id, "e1");
    assert_eq!(parsed.targets.len(), 1);

    let mut sample_png = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1a, b'\n'];
    sample_png.extend_from_slice(&[0, 0, 0, 13, b'I', b'H', b'D', b'R']);
    let png_path =
        write_browser_snapshot_png(Some(tmp.path()), "browser", "tab-1", &sample_png).unwrap();
    assert!(png_path.starts_with(tmp.path().join(".gitpulse/browser-edits")));

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&manifest_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let png_mode = fs::metadata(&png_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(png_mode, 0o600);
    }
}
