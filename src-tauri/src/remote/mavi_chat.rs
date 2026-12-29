// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The host's switch for Mavi chat from a paired phone.
//!
//! This build has no relay host, so nothing receives these requests yet. A
//! [`RelayRuntime`](crate::remote::RelayRuntime) that does passes each decoded
//! event through [`MaviChatGate::admit`] before it acts on it, and each event it
//! is about to send through [`MaviChatGate::may_send`]. The phone hides the chat
//! while the switch is off, but that is a courtesy: this is the check.
//!
//! The switch alone does not make a host ready. Before one calls this gate it
//! also has to check, for every request: the repository's trust and the
//! requested model and resume target at a start; the thread's own mode at an
//! answer; the limits the desktop puts on a message's text; how the thread's
//! session rules apply; the device, its revocation, replay, rate and the
//! thread it is bound to; and the switch itself, read again each time, where a
//! config that cannot be read counts as off.

use super::config::RemoteControlConfig;
use waylode_protocol::wire::ControlPlaneEvent;

/// The permission modes a phone may use. Each one asks before it changes
/// anything, so an action is still allowed by a signed answer. A thread the
/// desktop runs in a wider mode can be read from the phone, not written to.
pub const PHONE_MODES: [&str; 3] = ["inspect", "ask", "plan"];

/// What the host does with an event it was sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaviAdmission {
    /// Not a Mavi request; this gate has no say in it.
    NotMavi,
    /// The request may be carried out.
    Proceed,
    /// An answer to a permission request. It may be applied only once
    /// `waylode_protocol::crypto::verify_approval_decision` accepted its
    /// signature for that request's own input hash.
    VerifySignature,
}

/// Whether a phone may use Mavi chat on this host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MaviChatGate {
    on: bool,
}

impl MaviChatGate {
    /// On only when the edition has remote control, the person turned remote
    /// control on, and turned Mavi chat on as well.
    pub fn from_config(config: &RemoteControlConfig) -> Self {
        Self {
            on: config.tier.allows_remote_control()
                && config.remote_control_enabled
                && config.mavi_chat_enabled,
        }
    }

    /// What the host's snapshot says in `mavi_chat_enabled`.
    pub fn is_on(self) -> bool {
        self.on
    }

    /// Whether a phone's request may go ahead. `thread_mode` is the current
    /// mode of the thread the event names, as the host knows it; `None` when it
    /// knows no such thread.
    pub fn admit(
        self,
        event: &ControlPlaneEvent,
        thread_mode: Option<&str>,
    ) -> Result<MaviAdmission, &'static str> {
        use ControlPlaneEvent as E;
        let admission = match event {
            E::MaviListReq { .. }
            | E::MaviEventsReq { .. }
            | E::MaviInterruptReq { .. }
            | E::MaviFileDiffReq { .. }
            | E::MaviStartReq { .. }
            | E::MaviSendReq { .. } => MaviAdmission::Proceed,
            E::MaviAnswerReq { .. } => MaviAdmission::VerifySignature,
            // Named one by one, so that a new event does not compile until
            // someone has decided whether this gate covers it.
            E::InboxSnapshot { .. }
            | E::SessionDelta { .. }
            | E::ApprovalCreated { .. }
            | E::ApprovalDecide { .. }
            | E::ApprovalResolved { .. }
            | E::SteeringPreviewReq { .. }
            | E::SteeringPreviewResp { .. }
            | E::SteeringConfirmReq { .. }
            | E::SteeringConfirmResp { .. }
            | E::SteeringExpired { .. }
            | E::CursorGap { .. }
            | E::SnapshotResyncReq { .. }
            | E::PtyOutput { .. }
            | E::PtyInput { .. }
            | E::PtyConsentGranted { .. }
            | E::PtyConsentRevoked { .. }
            | E::RevocationListUpdate { .. }
            | E::MaviListResp { .. }
            | E::MaviStartResp { .. }
            | E::MaviEventsResp { .. }
            | E::MaviEventBatch { .. }
            | E::MaviStatusUpdate { .. }
            | E::MaviSendResp { .. }
            | E::MaviInterruptResp { .. }
            | E::MaviAnswerResp { .. }
            | E::MaviFileDiffResp { .. }
            | E::Ping { .. }
            | E::Pong { .. } => return Ok(MaviAdmission::NotMavi),
        };
        if !self.on {
            return Err("Manvi chat from the phone is turned off on this computer.");
        }
        match event {
            E::MaviStartReq {
                mode, acknowledged, ..
            } if *acknowledged || !PHONE_MODES.contains(&mode.as_str()) => {
                Err("A phone can start a thread only in a mode that asks before it acts.")
            }
            E::MaviSendReq { .. } if !thread_mode.is_some_and(|m| PHONE_MODES.contains(&m)) => {
                Err("A phone can write only to a thread that asks before it acts.")
            }
            E::MaviAnswerReq {
                permission_request_id,
                decision,
                ..
            } if decision.ticket_id != *permission_request_id => {
                Err("That answer was signed for another request.")
            }
            _ => Ok(admission),
        }
    }

    /// Whether the host may send `event` to a phone. Transcripts and thread
    /// summaries stay on the computer while the switch is off; an answer that
    /// carries only an error may go out.
    pub fn may_send(self, event: &ControlPlaneEvent) -> bool {
        use ControlPlaneEvent as E;
        self.on
            || match event {
                E::MaviEventBatch { .. } | E::MaviStatusUpdate { .. } => false,
                E::MaviListResp { threads, .. } => threads.is_empty(),
                E::MaviStartResp { thread, .. } => thread.is_none(),
                E::MaviEventsResp {
                    entries, summary, ..
                } => entries.is_empty() && summary.is_none(),
                E::MaviFileDiffResp { patch, .. } => patch.is_empty(),
                E::InboxSnapshot {
                    mavi_chat_enabled, ..
                } => !mavi_chat_enabled,
                // Named one by one, as in `admit`.
                E::SessionDelta { .. }
                | E::ApprovalCreated { .. }
                | E::ApprovalDecide { .. }
                | E::ApprovalResolved { .. }
                | E::SteeringPreviewReq { .. }
                | E::SteeringPreviewResp { .. }
                | E::SteeringConfirmReq { .. }
                | E::SteeringConfirmResp { .. }
                | E::SteeringExpired { .. }
                | E::CursorGap { .. }
                | E::SnapshotResyncReq { .. }
                | E::PtyOutput { .. }
                | E::PtyInput { .. }
                | E::PtyConsentGranted { .. }
                | E::PtyConsentRevoked { .. }
                | E::RevocationListUpdate { .. }
                | E::MaviListReq { .. }
                | E::MaviStartReq { .. }
                | E::MaviEventsReq { .. }
                | E::MaviSendReq { .. }
                | E::MaviInterruptReq { .. }
                | E::MaviAnswerReq { .. }
                | E::MaviFileDiffReq { .. }
                | E::MaviSendResp { .. }
                | E::MaviInterruptResp { .. }
                | E::MaviAnswerResp { .. }
                | E::Ping { .. }
                | E::Pong { .. } => true,
            }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::config::REMOTE_CONFIG_FILE;
    use serde_json::{json, Value};

    const ON: MaviChatGate = MaviChatGate { on: true };
    const OFF: MaviChatGate = MaviChatGate { on: false };

    /// The vectors the phone and the protocol crate are held to.
    fn vectors() -> Vec<(String, ControlPlaneEvent)> {
        let doc: Value = serde_json::from_str(include_str!(
            "../../crates/waylode-protocol/tests/vectors/control_plane_events_v1.json"
        ))
        .unwrap();
        doc["events"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| {
                (
                    v["direction"].as_str().unwrap().to_owned(),
                    serde_json::from_value(v["event"].clone()).unwrap(),
                )
            })
            .collect()
    }

    fn is_mavi(event: &ControlPlaneEvent) -> bool {
        serde_json::to_value(event).unwrap()["type"]
            .as_str()
            .unwrap()
            .starts_with("mavi_")
    }

    fn event(value: Value) -> ControlPlaneEvent {
        serde_json::from_value(value).unwrap()
    }

    fn start(mode: &str, acknowledged: bool) -> ControlPlaneEvent {
        event(json!({
            "type": "mavi_start_req", "request_id": "r", "repo_path": "/repo",
            "mode": mode, "acknowledged": acknowledged
        }))
    }

    #[test]
    fn it_is_off_unless_it_was_turned_on_itself() {
        assert!(!MaviChatGate::default().is_on());
        assert!(!MaviChatGate::from_config(&RemoteControlConfig::default()).is_on());

        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(REMOTE_CONFIG_FILE),
            r#"{"version":1,"tier":"free","remote_control_enabled":true}"#,
        )
        .unwrap();
        let config = RemoteControlConfig::load_from_dir(dir.path()).unwrap();
        assert!(
            !config.mavi_chat_enabled,
            "remote control does not turn it on"
        );
        // This edition has no remote control, so the file alone cannot either.
        let config = RemoteControlConfig {
            remote_control_enabled: true,
            mavi_chat_enabled: true,
            ..Default::default()
        };
        assert!(!MaviChatGate::from_config(&config).is_on());
    }

    #[test]
    fn while_off_every_mavi_request_is_refused_and_no_chat_is_sent() {
        let mut asked = 0;
        for (direction, event) in vectors() {
            if direction == "phone_to_host" && is_mavi(&event) {
                asked += 1;
                assert!(OFF.admit(&event, Some("ask")).is_err(), "{event:?}");
            } else if !is_mavi(&event) {
                assert_eq!(OFF.admit(&event, None), Ok(MaviAdmission::NotMavi));
            }
        }
        assert_eq!(asked, 7);
        for value in [
            json!({"type": "mavi_event_batch", "thread_id": "m", "entries": []}),
            json!({"type": "mavi_events_resp", "request_id": "r", "thread_id": "m", "next_seq": 1,
                "entries": [{"seq": 1, "line": "{}", "at_ms": 1}]}),
            json!({"type": "mavi_file_diff_resp", "request_id": "r", "thread_id": "m",
                "path": "a", "patch": "+x", "chunk_index": 0, "total_chunks": 1,
                "truncated": false}),
        ] {
            let event = event(value);
            assert!(!OFF.may_send(&event), "{event:?}");
            assert!(ON.may_send(&event), "{event:?}");
        }
        assert!(OFF.may_send(&event(
            json!({"type": "mavi_list_resp", "request_id": "r", "error": "off"})
        )));
    }

    #[test]
    fn a_phone_only_starts_and_writes_to_threads_that_ask() {
        for mode in PHONE_MODES {
            assert_eq!(
                ON.admit(&start(mode, false), None),
                Ok(MaviAdmission::Proceed)
            );
        }
        for mode in ["edit", "auto_review", "preapproved", "bypass", "", "Ask"] {
            assert!(ON.admit(&start(mode, false), None).is_err(), "{mode}");
        }
        assert!(ON.admit(&start("ask", true), None).is_err());

        let send = event(json!({
            "type": "mavi_send_req", "request_id": "r", "thread_id": "m", "text": "hi"
        }));
        assert_eq!(ON.admit(&send, Some("ask")), Ok(MaviAdmission::Proceed));
        assert!(ON.admit(&send, Some("bypass")).is_err());
        assert!(ON.admit(&send, None).is_err(), "an unknown thread");
    }

    #[test]
    fn an_answer_always_needs_its_signature_checked() {
        let answer = |request: &str| {
            event(json!({
                "type": "mavi_answer_req", "request_id": "r", "thread_id": "m",
                "permission_request_id": request,
                "decision": {
                    "host_id": "h", "ticket_id": "perm-1", "input_sha256": "a".repeat(64),
                    "decision": "allow_once", "nonce": "n", "issued_at": 1, "expires_at": 2,
                    "device_id": "d", "sig_p256_der_b64": "AQID"
                }
            }))
        };
        assert_eq!(
            ON.admit(&answer("perm-1"), Some("ask")),
            Ok(MaviAdmission::VerifySignature)
        );
        assert!(ON.admit(&answer("perm-2"), Some("ask")).is_err());
    }
}
