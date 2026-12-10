//! Pinned literal JSON tests for the frozen protocol-6 compatibility dialect.

use super::*;

fn bytes_of(header: &impl Serialize, payload: &[u8]) -> Vec<u8> {
    let mut wire = Vec::new();
    write_frame(&mut wire, header, payload).unwrap();
    wire
}

#[test]
fn the_requests_are_the_bytes_a_v6_host_was_built_to_read() {
    let cases: [(Request, u64, &str); 5] = [
        (
            Request::Hello {
                protocol: 6,
                build: "1.5.0".into(),
            },
            1,
            r#"{"id":1,"op":"hello","protocol":6,"build":"1.5.0"}"#,
        ),
        (Request::List, 2, r#"{"id":2,"op":"list"}"#),
        (
            Request::Kill {
                session: "term-1-a".into(),
            },
            3,
            r#"{"id":3,"op":"kill","session":"term-1-a"}"#,
        ),
        (
            Request::Transcript {
                session: "term-1-a".into(),
                max_bytes: 4096,
                redact: true,
                run_id: None,
            },
            4,
            r#"{"id":4,"op":"transcript","session":"term-1-a","max_bytes":4096,"redact":true}"#,
        ),
        (
            Request::Transcript {
                session: "term-1-a".into(),
                max_bytes: 10,
                redact: false,
                run_id: Some("run-7".into()),
            },
            5,
            r#"{"id":5,"op":"transcript","session":"term-1-a","max_bytes":10,"redact":false,"run_id":"run-7"}"#,
        ),
    ];
    for (request, id, literal) in cases {
        let envelope = Envelope { id, request };
        assert_eq!(serde_json::to_string(&envelope).unwrap(), literal);
        assert_eq!(decode::<Envelope>(literal.as_bytes()).unwrap(), envelope);
    }
}

#[test]
fn v6_replies_and_listings_decode_and_other_frames_are_skipped() {
    let ok = decode::<HostFrame>(br#"{"kind":"reply","id":2,"ok":[]}"#).unwrap();
    assert_eq!(
        ok,
        HostFrame::Reply {
            id: 2,
            ok: Some(serde_json::json!([])),
            error: None
        }
    );
    for literal in [
        r#"{"kind":"output","session":"term-1-a"}"#,
        r#"{"kind":"end","session":"term-1-a"}"#,
        r#"{"kind":"notice","notice":{"key":"term-1-a"}}"#,
        r#"{"kind":"exit","ended":{"payload":{"id":"term-1-a"}}}"#,
    ] {
        assert_eq!(
            decode::<HostFrame>(literal.as_bytes()).unwrap(),
            HostFrame::Other,
            "{literal}"
        );
    }
    let listing = br#"{"id":"term-6-a","shell":"claude","cwd":"/w","repo":"/r","launcher":"claude","run_id":null,"detached":true,"ending":false,"name":"worker-1","quiet_ms":5}"#;
    let decoded = decode::<Listing>(listing).unwrap();
    assert_eq!(decoded.id, "term-6-a");
    assert_eq!(decoded.name.as_deref(), Some("worker-1"));
    assert_eq!(decoded.quiet_ms, Some(5));
}

#[test]
fn v6_frame_bounds_reject_truncated_and_oversized_inputs() {
    let wire = bytes_of(
        &Envelope {
            id: 1,
            request: Request::List,
        },
        b"xyz",
    );
    for cut in 1..wire.len() {
        assert!(read_frame(&mut &wire[..cut]).is_err(), "cut at {cut}");
    }
    assert!(read_frame(&mut &[][..]).unwrap().is_none());
    assert!(write_frame(&mut Vec::new(), &1, &vec![0; MAX_PAYLOAD_BYTES + 1]).is_err());
}
