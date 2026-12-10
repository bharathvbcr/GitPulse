use std::collections::HashSet;
use std::path::PathBuf;

use manvi_serve_sdk::*;
use serde::Deserialize;
use serde_json::Value;

#[derive(Debug, Deserialize)]
struct WireFixture {
    name: String,
    kind: String,
    #[serde(default)]
    request: Option<Value>,
    #[serde(default)]
    response: Option<Value>,
    #[serde(default)]
    payload: Option<Value>,
    #[serde(default)]
    expect_ok: Option<bool>,
    #[serde(default)]
    error_code: Option<String>,
}

fn fixtures_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("..")
        .join("contracts")
        .join("serve.conformance.ndjson")
}

#[test]
fn sdk_declares_protocol_v1_all_91_ops_and_all_21_error_codes() {
    assert_eq!(PROTOCOL_VERSION, 1);
    assert_eq!(ALWAYS_OPS.len(), 8);
    assert_eq!(OPTIONAL_OPS.len(), 83);
    assert_eq!(ALL_OPS.len(), 91);
    assert_eq!(ALL_ERROR_CODES.len(), 21);

    let unique_ops: HashSet<&str> = ALL_OPS.iter().copied().collect();
    assert_eq!(unique_ops.len(), 91);
    let unique_errs: HashSet<&str> = ALL_ERROR_CODES.iter().copied().collect();
    assert_eq!(unique_errs.len(), 21);
}

#[test]
fn rust_sdk_passes_all_black_box_ndjson_wire_conformance_fixtures() {
    let raw = std::fs::read_to_string(fixtures_path()).expect("read contracts/serve.conformance.ndjson");
    let mut seen_errors = HashSet::new();
    let mut count = 0usize;

    for line in raw.lines().filter(|l| !l.trim().is_empty()) {
        let fx: WireFixture = serde_json::from_str(line).expect("parse fixture line");
        count += 1;
        match fx.kind.as_str() {
            "live_roundtrip" => {
                let req_val = fx.request.expect("live_roundtrip request");
                let req: Request = serde_json::from_value(req_val).expect("decode Request");
                let reencoded = serde_json::to_string(&req).expect("encode Request");
                let roundtripped: Request = serde_json::from_str(&reencoded).expect("roundtrip Request");
                assert_eq!(roundtripped.id, req.id);
                assert_eq!(roundtripped.op, req.op);
            }
            "response_decode" => {
                let resp_val = fx.response.expect("response_decode response");
                let resp: Response = serde_json::from_value(resp_val).expect("decode Response");
                assert_eq!(Some(resp.ok), fx.expect_ok, "{}", fx.name);
                let result = resp.result.expect("result value");
                match fx.name.as_str() {
                    "decode_hello_tristate_absent" | "decode_hello_tristate_null" => {
                        let hello: HelloResult = serde_json::from_value(result).expect("decode HelloResult");
                        assert!(hello.managed_providers.is_none(), "{}", fx.name);
                        assert!(matches!(
                            hello.managed_adapter("codex"),
                            ManagedAdapter::Unknown { .. }
                        ));
                    }
                    "decode_hello_tristate_present_and_unknown_field" => {
                        let hello: HelloResult = serde_json::from_value(result).expect("decode HelloResult");
                        assert_eq!(hello.managed_adapter("codex"), ManagedAdapter::Present);
                        assert_eq!(
                            hello.managed_adapter("grok"),
                            ManagedAdapter::Absent {
                                published: vec!["codex".into(), "claude".into()]
                            }
                        );
                        assert_eq!(hello.withholds_provider_credentials, Some(true));
                    }
                    "decode_serve_status" => {
                        let status: ServeStatusResult = serde_json::from_value(result).expect("decode ServeStatusResult");
                        assert_eq!(status.protocol, PROTOCOL_VERSION);
                        assert_eq!(status.jobs.len(), 1);
                        assert_eq!(status.jobs[0].phase, "running");
                    }
                    "decode_policy_decision" => {
                        let decision: RawDecision = serde_json::from_value(result).expect("decode RawDecision");
                        assert_eq!(decision.action, "allow");
                        assert_eq!(decision.task_id, "t-1");
                    }
                    other => panic!("unexpected response_decode fixture: {other}"),
                }
            }
            "error_code" => {
                let resp_val = fx.response.expect("error_code response");
                let resp: Response = serde_json::from_value(resp_val).expect("decode error Response");
                assert!(!resp.ok, "{}", fx.name);
                let err = resp.error.expect("WireError");
                let want = fx.error_code.expect("error_code");
                assert_eq!(err.code, want, "{}", fx.name);
                assert!(ALL_ERROR_CODES.contains(&err.code.as_str()));
                seen_errors.insert(err.code);
            }
            "version_caps" => {
                let payload = fx.payload.expect("version_caps payload");
                let caps: VersionCapabilities = serde_json::from_value(payload).expect("decode VersionCapabilities");
                if fx.name == "version_caps_socket_supported" {
                    assert!(caps.supports_socket_serve());
                    assert_eq!(caps.serve_protocol, Some(PROTOCOL_VERSION));
                } else if fx.name == "version_caps_socket_absent" {
                    assert!(!caps.supports_socket_serve());
                }
            }
            other => panic!("unknown fixture kind: {other}"),
        }
    }

    assert!(count >= 30, "expected >= 30 fixtures, got {count}");
    assert_eq!(seen_errors.len(), 21, "all 21 E_* error codes must be covered");
}
