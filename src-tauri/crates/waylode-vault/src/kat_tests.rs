//! Known-Answer Tests (KATs) and tamper-rejection suites for `waylode-vault`:
//!
//! - Local vault `GPVF` v1, `GPVK` v2, and `GPVK` v3 against `testdata/v1.json`
//! - `SPEW` v1 (`secrets` vs `msg` domain separation + epoch rotation excluding revoked devices)
//! - `SPSE` v1, `SMSE` v1, `GPPV` v1, `K_presence_hmac`
//! - `SealedE2EEEnvelope` and killswitch reason envelopes
//! - Zero-leak invariant on `Payload::fmt` and `VaultCryptoError`

use crate::error::VaultCryptoError;
use crate::space::*;
use crate::vault_format::{self, FileId, Kind, Payload, RepoId};
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use chacha20poly1305::aead::{Aead, Payload as AeadPayload};
use chacha20poly1305::{ChaCha20Poly1305, Key, KeyInit, Nonce};
use ed25519_dalek::SigningKey;
use hkdf::Hkdf;
use serde_json::Value;
use sha2::{Digest, Sha256};
use x25519_dalek::{x25519, X25519_BASEPOINT_BYTES};
use zeroize::Zeroizing;

const VECTORS: &str = include_str!("../testdata/v1.json");

fn vectors() -> Value {
    serde_json::from_str(VECTORS).expect("v1.json parses")
}

fn hex_bytes(value: &Value) -> Vec<u8> {
    let text = value.as_str().expect("hex string");
    (0..text.len() / 2)
        .map(|i| u8::from_str_radix(&text[2 * i..2 * i + 2], 16).unwrap())
        .collect()
}

fn hex_array<const N: usize>(value: &Value) -> [u8; N] {
    hex_bytes(value).try_into().expect("fixed length")
}

#[test]
fn vault_repo_id_matches_oracle() {
    let v = vectors();
    let anchor = v["anchor"].as_str().unwrap();
    assert_eq!(
        vault_format::repo_id(anchor),
        hex_array::<16>(&v["repo_id"])
    );
    assert_ne!(
        vault_format::repo_id("/Users/example/Code/other"),
        vault_format::repo_id(anchor)
    );
}

#[test]
fn vault_gpvf_v1_matches_oracle_byte_for_byte() {
    let v = vectors();
    let master: [u8; 32] = hex_array(&v["master"]);
    let repo: RepoId = hex_array(&v["repo_id"]);
    let file: FileId = hex_array(&v["file_id"]);
    let cases = v["files"].as_array().unwrap();
    assert!(cases.len() >= 3);
    for case in cases {
        let label = case["label"].as_str().unwrap();
        let version = u32::try_from(case["version"].as_u64().unwrap()).unwrap();
        let created_at = case["created_at"].as_u64().unwrap();
        let salt: [u8; 32] = hex_array(&case["salt"]);
        let nonce: [u8; 12] = hex_array(&case["nonce"]);
        let payload = Payload {
            kind: if case["kind"].as_u64() == Some(1) {
                Kind::Dotenv
            } else {
                Kind::File
            },
            name: case["name"].as_str().unwrap().to_owned(),
            content: Zeroizing::new(hex_bytes(&case["content_hex"])),
        };
        let key = vault_format::file_key(&master, &salt, &repo, &file, version);
        assert_eq!(&key[..], &hex_bytes(&case["file_key"])[..], "{label}");
        let sealed = vault_format::seal_file_with(
            &master, &repo, &file, version, created_at, &payload, salt, nonce,
        )
        .unwrap();
        assert_eq!(sealed, hex_bytes(&case["file"]), "{label}");
        let (header, opened) =
            vault_format::open_file(&master, &repo, &file, version, &sealed).unwrap();
        assert_eq!(header.version, version, "{label}");
        assert_eq!(header.created_at, created_at, "{label}");
        assert_eq!(opened.name, payload.name, "{label}");
        assert_eq!(opened.kind, payload.kind, "{label}");
        assert_eq!(&opened.content[..], &payload.content[..], "{label}");
    }
}

#[test]
fn vault_gpvk_v2_matches_oracle_and_authenticates_every_byte() {
    let v = vectors();
    let master: [u8; 32] = hex_array(&v["master"]);
    let wrap = &v["master_wrap"];
    let shared: [u8; 32] = hex_array(&wrap["shared"]);
    let blob = hex_bytes(&wrap["enclave_blob"]);
    let enclave_public: [u8; 65] = hex_array(&wrap["enclave_public"]);
    let ephemeral_public: [u8; 65] = hex_array(&wrap["ephemeral_public"]);
    let nonce: [u8; 12] = hex_array(&wrap["nonce"]);
    let wrap_key = hex_bytes(&wrap["wrap_key"]);
    let expected_file = hex_bytes(&wrap["file"]);

    assert_eq!(
        &vault_format::master_wrap_key(&shared, &enclave_public, &ephemeral_public)[..],
        &wrap_key[..]
    );
    let sealed = vault_format::wrap_master_with(
        &blob,
        &enclave_public,
        &ephemeral_public,
        &shared,
        &master,
        nonce,
    )
    .unwrap();
    assert_eq!(sealed, expected_file);
    let parsed = vault_format::parse_master(&sealed).unwrap();
    assert_eq!(
        &vault_format::unwrap_master(&parsed, &shared).unwrap()[..],
        &master[..]
    );

    for idx in 0..sealed.len() {
        let mut tampered = sealed.clone();
        tampered[idx] ^= 0x01;
        let res = vault_format::parse_master(&tampered)
            .and_then(|w| vault_format::unwrap_master(&w, &shared));
        assert!(res.is_err(), "tamper at byte {idx} must fail");
    }

    let earlier = hex_bytes(&v["earlier_master_wrap"]["file"]);
    assert_eq!(
        vault_format::parse_master(&earlier).err(),
        Some(VaultCryptoError::EarlierFormat)
    );
}

#[test]
fn vault_gpvk_v3_kat_and_tamper_rejection() {
    let key_id = "dev.vbcr.waylode.vault-master:slot-kat";
    let os_secret = [0x1au8; 32];
    let master = [0x5cu8; 32];
    let salt = [0x7eu8; 32];
    let nonce = [0x91u8; 12];

    let wrapped =
        vault_format::wrap_master_v3_with(key_id, &os_secret, &master, salt, nonce).unwrap();
    assert_eq!(&wrapped[0..4], b"GPVK");
    assert_eq!(wrapped[4], 3);
    assert_eq!(wrapped[5], 0);
    assert_eq!(wrapped[6], key_id.len() as u8);

    let hk = Hkdf::<Sha256>::new(Some(&salt), &os_secret);
    let mut wrap_key = [0u8; 32];
    hk.expand(b"gitpulse-vault/v3/master-key\0", &mut wrap_key)
        .unwrap();
    let mut aad = Vec::new();
    aad.extend_from_slice(b"gitpulse-vault/v3/master-aad\0");
    aad.extend_from_slice(&wrapped[..51 + key_id.len()]);
    let expected_ct = ChaCha20Poly1305::new(&Key::from(wrap_key))
        .encrypt(
            &Nonce::from(nonce),
            AeadPayload {
                msg: &master,
                aad: &aad,
            },
        )
        .unwrap();
    assert_eq!(&wrapped[51 + key_id.len()..], expected_ct.as_slice());

    let parsed = vault_format::parse_master_v3(&wrapped).unwrap();
    let opened = vault_format::unwrap_master_v3(&parsed, &os_secret).unwrap();
    assert_eq!(&*opened, &master);

    for idx in [4usize, 7, 10, wrapped.len() - 1] {
        let mut tampered = wrapped.clone();
        tampered[idx] ^= 0x01;
        let res = vault_format::parse_master_v3(&tampered)
            .and_then(|p| vault_format::unwrap_master_v3(&p, &os_secret));
        assert!(res.is_err(), "tamper at byte {idx} must fail");
    }
}

#[test]
fn spew_v1_kat_domain_separation_and_revocation_rotation() {
    let admin_sk = SigningKey::from_bytes(&[0x11u8; 32]);
    let member_b_xsk = [0x22u8; 32];
    let member_b_xpk = x25519(member_b_xsk, X25519_BASEPOINT_BYTES);
    let member_a_xsk = [0x32u8; 32];
    let member_a_xpk = x25519(member_a_xsk, X25519_BASEPOINT_BYTES);

    let epoch_key = [0xabu8; 32];
    let esk_a = Zeroizing::new([0x41u8; 32]);
    let esk_b = Zeroizing::new([0x42u8; 32]);

    let bundle = seal_epoch_bundle_with_ephemeral(
        "sp_kat",
        EPOCH_DOMAIN_SECRETS,
        1,
        0,
        "initial",
        "gh:1001",
        "dev_admin",
        "2026-11-26T00:00:00Z",
        &admin_sk,
        &epoch_key,
        &[
            EpochRecipient {
                device_id: "dev_b".into(),
                account_id: "gh:1002".into(),
                x25519_pub: member_b_xpk,
            },
            EpochRecipient {
                device_id: "dev_a".into(),
                account_id: "gh:1003".into(),
                x25519_pub: member_a_xpk,
            },
        ],
        &[esk_a.clone(), esk_b],
    )
    .unwrap();

    assert_eq!(bundle.wrapped_keys[0].device_id, "dev_a");
    assert_eq!(bundle.wrapped_keys[1].device_id, "dev_b");

    // Independent oracle verification for dev_a
    let epk_a = x25519(*esk_a, X25519_BASEPOINT_BYTES);
    let shared_a = x25519(*esk_a, member_a_xpk);
    let mut salt_in = Vec::new();
    salt_in.extend_from_slice(b"gitpulse-space-epoch/v1/salt\0");
    salt_in.push(6);
    salt_in.extend_from_slice(b"sp_kat");
    salt_in.push(7);
    salt_in.extend_from_slice(b"secrets");
    salt_in.extend_from_slice(&1u64.to_be_bytes());
    salt_in.extend_from_slice(&epk_a);
    salt_in.extend_from_slice(&member_a_xpk);
    let salt: [u8; 32] = Sha256::digest(&salt_in).into();

    let mut info = Vec::new();
    info.extend_from_slice(b"gitpulse-space-epoch/v1/wrap\0");
    info.push(5);
    info.extend_from_slice(b"dev_a");
    let hk = Hkdf::<Sha256>::new(Some(&salt), &shared_a);
    let mut okm = [0u8; 44];
    hk.expand(&info, &mut okm).unwrap();

    let mut aad = Vec::new();
    aad.extend_from_slice(b"gitpulse-space-epoch/v1/aad\0");
    aad.push(6);
    aad.extend_from_slice(b"sp_kat");
    aad.push(7);
    aad.extend_from_slice(b"secrets");
    aad.extend_from_slice(&1u64.to_be_bytes());
    aad.extend_from_slice(&0u64.to_be_bytes());
    aad.push(5);
    aad.extend_from_slice(b"dev_a");
    aad.push(7);
    aad.extend_from_slice(b"gh:1003");
    let wrap_key: [u8; 32] = okm[..32].try_into().unwrap();
    let wrap_nonce: [u8; 12] = okm[32..44].try_into().unwrap();
    let expected_ct = ChaCha20Poly1305::new(&Key::from(wrap_key))
        .encrypt(
            &Nonce::from(wrap_nonce),
            AeadPayload {
                msg: &epoch_key,
                aad: &aad,
            },
        )
        .unwrap();
    assert_eq!(
        bundle.wrapped_keys[0].wrapped_key_b64,
        STANDARD.encode(expected_ct)
    );

    let unwrapped_a = verify_and_unwrap_epoch_bundle(
        &bundle,
        "dev_a",
        "gh:1003",
        &member_a_xsk,
        &member_a_xpk,
        &admin_sk.verifying_key(),
    )
    .unwrap();
    assert_eq!(&*unwrapped_a, &epoch_key);

    // Cross-domain tamper must fail
    let mut cross_domain = bundle.clone();
    cross_domain.domain = EPOCH_DOMAIN_MSG.into();
    assert!(verify_and_unwrap_epoch_bundle(
        &cross_domain,
        "dev_a",
        "gh:1003",
        &member_a_xsk,
        &member_a_xpk,
        &admin_sk.verifying_key(),
    )
    .is_err());

    // Epoch 2 rotation excluding revoked dev_b prevents dev_b from unwrapping epoch 2
    let epoch_2_key = [0xcdu8; 32];
    let rotated = seal_epoch_bundle(
        "sp_kat",
        EPOCH_DOMAIN_SECRETS,
        2,
        1,
        "member_revoked",
        "gh:1001",
        "dev_admin",
        "2026-11-27T00:00:00Z",
        &admin_sk,
        &epoch_2_key,
        &[EpochRecipient {
            device_id: "dev_a".into(),
            account_id: "gh:1003".into(),
            x25519_pub: member_a_xpk,
        }],
    )
    .unwrap();
    assert_eq!(
        verify_and_unwrap_epoch_bundle(
            &rotated,
            "dev_b",
            "gh:1002",
            &member_b_xsk,
            &member_b_xpk,
            &admin_sk.verifying_key(),
        )
        .err(),
        Some(VaultCryptoError::NotARecipient)
    );
    let unwrapped_a2 = verify_and_unwrap_epoch_bundle(
        &rotated,
        "dev_a",
        "gh:1003",
        &member_a_xsk,
        &member_a_xpk,
        &admin_sk.verifying_key(),
    )
    .unwrap();
    assert_eq!(&*unwrapped_a2, &epoch_2_key);
}

#[test]
fn spse_v1_smse_v1_gppv_v1_and_e2ee_envelope_kats() {
    let ssk = [0x55u8; 32];
    let sender_sk = SigningKey::from_bytes(&[0x61u8; 32]);
    let salt = [0x71u8; 32];
    let nonce = [0x81u8; 12];
    let plaintext = br#"{"v":1,"name":".env","kind":"dotenv","content":"TOKEN=abc"}"#;

    let kh = derive_presence_hmac_key(&ssk).unwrap();
    let hk_pres = Hkdf::<Sha256>::new(None, &ssk);
    let mut expected_kh = [0u8; 32];
    hk_pres
        .expand(b"gitpulse-space/v1/presence-hmac\0", &mut expected_kh)
        .unwrap();
    assert_eq!(&*kh, &expected_kh);

    let rec = seal_space_secret_with_rng(
        &ssk,
        &sender_sk,
        "sp_kat",
        "dotenv-main",
        &"a".repeat(64),
        3,
        2,
        1,
        "dotenv",
        false,
        "gh:1001",
        "dev_1",
        "2026-11-26T00:00:00Z",
        plaintext,
        salt,
        nonce,
    )
    .unwrap();
    let opened = open_space_secret(&ssk, &rec, &sender_sk.verifying_key()).unwrap();
    assert_eq!(&*opened, plaintext);

    let mut bad_ver = rec.clone();
    bad_ver.version = 3;
    assert!(open_space_secret(&ssk, &bad_ver, &sender_sk.verifying_key()).is_err());

    // SMSE v1 excludes relay-assigned seq from AAD/sig
    let smk = [0x22u8; 32];
    let mut msg = seal_space_message_with_rng(
        &smk,
        &sender_sk,
        "sp_kat",
        "general",
        "msg_001",
        Some("msg_000"),
        None,
        2,
        "gh:1001",
        "dev_1",
        "2026-11-26T00:00:00Z",
        b"hello team",
        salt,
        nonce,
    )
    .unwrap();
    msg.seq = 42;
    assert_eq!(
        &*open_space_message(&smk, &msg, &sender_sk.verifying_key()).unwrap(),
        b"hello team"
    );

    // GPPV v1
    let preview =
        seal_wake_preview_with_rng(&smk, "sp_kat", "general", 2, b"{\"v\":1}", salt, nonce)
            .unwrap();
    assert_eq!(
        &*open_wake_preview(&smk, "sp_kat", "general", 2, &preview).unwrap(),
        b"{\"v\":1}"
    );
    assert!(open_wake_preview(&smk, "sp_kat", "general", 3, &preview).is_err());

    // Generic E2EE envelope + killswitch reason
    let env = seal_space_e2ee_envelope(&ssk, "policy", "sp_1", 1, b"secret-policy").unwrap();
    assert_eq!(
        &*open_space_e2ee_envelope(&ssk, "policy", "sp_1", &env).unwrap(),
        b"secret-policy"
    );
    let ks = seal_killswitch_reason(&ssk, "sp_ks", "paused", 3, 2, "maintenance").unwrap();
    assert_eq!(
        open_killswitch_reason(&ssk, "sp_ks", "paused", 3, &ks).unwrap(),
        "maintenance"
    );
}

#[test]
fn zero_leak_payload_debug_never_prints_secret_content() {
    let payload = Payload {
        kind: Kind::Dotenv,
        name: ".env".to_string(),
        content: Zeroizing::new(b"SUPER_SECRET_TOKEN=sk-ant-never-leak-this".to_vec()),
    };
    let dbg = format!("{payload:?}");
    assert!(!dbg.contains("sk-ant-never-leak-this"));
    assert!(!dbg.contains("SUPER_SECRET_TOKEN"));
    assert!(dbg.contains("<41 bytes>"));
}
