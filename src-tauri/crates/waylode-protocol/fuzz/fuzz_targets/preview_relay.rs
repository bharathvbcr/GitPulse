#![no_main]
// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Sealed wake-push previews and relay request signatures arrive from the relay.
//! Opening or verifying them must never panic, and only the genuine bytes may
//! authenticate.

use libfuzzer_sys::fuzz_target;
use std::sync::OnceLock;
use waylode_protocol::crypto::{
    ed25519_public_from_secret, open_preview, seal_preview, sign_relay_request,
    verify_relay_request,
};
use waylode_protocol_fuzz::{fields, patch, HOST_ED_SEED, HOST_X_SECRET, MOBILE_ED_SEED};

const PLAINTEXT: &[u8] = b"build finished";
const METHOD: &str = "POST";
const URI: &str = "/v1/frames";
const TS: i64 = 1_800_000_000_000;
const BODY: &[u8] = b"{}";

fn sealed() -> &'static [u8] {
    static SEALED: OnceLock<Vec<u8>> = OnceLock::new();
    SEALED.get_or_init(|| {
        seal_preview(
            "dev_host_01",
            &HOST_ED_SEED,
            &waylode_protocol::crypto::x25519_public_from_secret(&HOST_X_SECRET),
            PLAINTEXT,
        )
        .expect("seal")
    })
}

fn signature() -> &'static str {
    static SIG: OnceLock<String> = OnceLock::new();
    SIG.get_or_init(|| {
        sign_relay_request("dev_mobile_01", &MOBILE_ED_SEED, METHOD, URI, TS, BODY)
            .expect("sign")
            .signature_b64
    })
}

fuzz_target!(|data: &[u8]| {
    let Some((mode, rest)) = data.split_first() else {
        return;
    };
    let host_pub = ed25519_public_from_secret(&HOST_ED_SEED);
    let mobile_pub = ed25519_public_from_secret(&MOBILE_ED_SEED);

    let candidate = if mode & 1 == 0 {
        rest.to_vec()
    } else {
        patch(sealed(), rest)
    };
    if let Ok(opened) = open_preview(&candidate, &HOST_X_SECRET, &host_pub, "dev_host_01") {
        assert_eq!(
            &opened[..],
            PLAINTEXT,
            "opened a preview that was not sealed"
        );
        assert_eq!(candidate, sealed(), "a different byte string authenticated");
    }

    let f = fields(rest, 4);
    let (method, uri, body, sig) = if mode & 2 == 0 {
        (
            f[0].clone(),
            f[1].clone(),
            f[2].clone().into_bytes(),
            f[3].clone(),
        )
    } else {
        let sig_bytes = patch(signature().as_bytes(), rest);
        (
            if rest.first().is_some_and(|b| b & 1 == 1) {
                f[0].clone()
            } else {
                METHOD.to_string()
            },
            if rest.len() > 1 && rest[1] & 1 == 1 {
                f[1].clone()
            } else {
                URI.to_string()
            },
            if rest.len() > 2 && rest[2] & 1 == 1 {
                f[2].clone().into_bytes()
            } else {
                BODY.to_vec()
            },
            String::from_utf8_lossy(&sig_bytes).into_owned(),
        )
    };
    let ts = if rest.len() > 3 && rest[3] & 1 == 1 {
        TS + 1
    } else {
        TS
    };
    if verify_relay_request(&mobile_pub, &method, &uri, ts, &body, &sig).is_ok() {
        assert_eq!(
            (method.as_str(), uri.as_str(), ts, &body[..], sig.as_str()),
            (METHOD, URI, TS, BODY, signature()),
            "a different request authenticated"
        );
    }
});
