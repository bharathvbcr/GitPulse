use base64::{engine::general_purpose::STANDARD as B64, Engine as _};
use waylode_protocol::{
    uniffi_api::{
        vt100_feed_bytes, vt100_resize, vt100_session_new, vt100_snapshot_scrollback,
        vt100_snapshot_visible_rows,
    },
    vt100_grid::{TerminalColor, TerminalGridSnapshot, TerminalRow},
    wire::{ApprovalDecisionKind, ControlPlaneEvent, SignedApprovalDecision},
};

#[test]
fn uniffi_vt100_session_renders_ansi_utf8_cursor_alt_screen_and_scrollback() {
    let mut grid = vt100_session_new(4, 40, 200);

    // Feed 6 lines including ANSI green bold and UTF-8 glyphs so 2 lines enter scrollback.
    let payload = concat!(
        "\x1b[1;32m✔ build passed\x1b[0m\r\n",
        "line-2\r\n",
        "line-3\r\n",
        "line-4\r\n",
        "line-5\r\n",
        "\x1b[38;2;142;213;255mprompt $ \x1b[0m"
    );
    vt100_feed_bytes(&mut grid, payload.as_bytes());

    let snap_json = vt100_snapshot_visible_rows(&mut grid).expect("snapshot visible");
    let snap: TerminalGridSnapshot =
        serde_json::from_str(&snap_json).expect("decode visible snapshot JSON");
    assert_eq!(snap.rows, 4);
    assert_eq!(snap.cols, 40);
    assert!(!snap.alternate_screen);
    assert!(snap.scrollback_len >= 2);

    // Verify RGB foreground color on visible prompt row
    let has_rgb_prompt = snap.visible_rows.iter().any(|row| {
        row.spans.iter().any(|span| {
            span.text.contains("prompt $")
                && span.fg
                    == TerminalColor::Rgb {
                        r: 142,
                        g: 213,
                        b: 255,
                    }
        })
    });
    assert!(has_rgb_prompt, "expected RGB styled prompt in visible rows");

    // Verify scrollback contains the bold green first line
    let sb_json = vt100_snapshot_scrollback(&mut grid, 0, 10).expect("snapshot scrollback");
    let scrollback: Vec<TerminalRow> =
        serde_json::from_str(&sb_json).expect("decode scrollback JSON");
    assert!(!scrollback.is_empty());
    let has_green_build = scrollback.iter().any(|row| {
        row.spans.iter().any(|span| {
            span.text.contains("✔ build passed")
                && span.bold
                && span.fg == TerminalColor::Idx { idx: 2 }
        })
    });
    assert!(
        has_green_build,
        "expected bold green UTF-8 line in scrollback"
    );

    // Resize and enter alternate screen buffer
    vt100_resize(&mut grid, 10, 60);
    vt100_feed_bytes(&mut grid, b"\x1b[?1049h\x1b[2;5HALT-UI");
    let alt_json = vt100_snapshot_visible_rows(&mut grid).expect("alt snapshot");
    let alt_snap: TerminalGridSnapshot =
        serde_json::from_str(&alt_json).expect("decode alt snapshot JSON");
    assert_eq!(alt_snap.rows, 10);
    assert_eq!(alt_snap.cols, 60);
    assert!(alt_snap.alternate_screen);
    assert_eq!(alt_snap.visible_rows[1].spans[0].text.trim(), "ALT-UI");
}

#[test]
fn control_plane_pty_lifecycle_and_unlock_events_roundtrip() {
    let events = vec![
        ControlPlaneEvent::PtyAttach {
            session_key: "sess-1".into(),
            rows: 32,
            cols: 110,
            replay_bytes: Some(32_768),
        },
        ControlPlaneEvent::PtyResize {
            session_key: "sess-1".into(),
            rows: 40,
            cols: 120,
        },
        ControlPlaneEvent::PtyInputUnlock {
            session_key: "sess-1".into(),
            consent_grant_id: "audit-123".into(),
            step_up: SignedApprovalDecision {
                host_id: "host-1".into(),
                ticket_id: "pty-unlock:sess-1:audit-123".into(),
                input_sha256: "a".repeat(64),
                decision: ApprovalDecisionKind::AllowOnce,
                nonce: "nonce-1".into(),
                issued_at: 1_700_000_000,
                expires_at: 1_700_000_300,
                device_id: "dev-1".into(),
                sig_p256_der_b64: B64.encode(b"der-sig"),
            },
        },
        ControlPlaneEvent::PtyDetach {
            session_key: "sess-1".into(),
        },
    ];

    for event in events {
        let json = serde_json::to_string(&event).expect("serialize ControlPlaneEvent");
        let parsed: ControlPlaneEvent =
            serde_json::from_str(&json).expect("deserialize ControlPlaneEvent");
        assert_eq!(parsed, event);
    }
}
