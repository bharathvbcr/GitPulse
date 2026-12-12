//! Standard OIDC (RFC 7515/7517/7519), JWKS (`EdDSA` Ed25519 & `ES256` P-256),
//! W3C WebAuthn step-up assertion verification, and enterprise governance
//! assertions (pause-lock release, consolidated multi-approver quorum verdicts,
//! and signed capability grants).
//!
//! All cryptographic operations strictly use standard protocols (`ed25519-dalek`,
//! `p256::ecdsa`, `sha2::Sha256`, base64url JWS/JWKS, W3C WebAuthn) with zero
//! custom cryptographic primitives.

use crate::error::{ProtocolError, Result};
use crate::wire::ApprovalDecisionKind;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use ed25519_dalek::{
    Signature as Ed25519Signature, Signer as _, SigningKey, Verifier as _, VerifyingKey,
};
use p256::ecdsa::{Signature as P256Signature, VerifyingKey as P256VerifyingKey};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Maximum tolerated clock skew (in seconds) when validating `iat` / `nbf` / `exp`.
pub const MAX_OIDC_CLOCK_SKEW_SECS: i64 = 120;

/// Maximum validity window for a short-lived pause-lock release assertion (10 minutes).
pub const MAX_PAUSE_RELEASE_TTL_SECS: i64 = 600;

/// Maximum validity window for a consolidated quorum verdict (15 minutes).
pub const MAX_QUORUM_VERDICT_TTL_SECS: i64 = 900;

/// The five canonical Waylode enterprise RBAC roles mapped from IdP OIDC group claims.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum WaylodeRole {
    /// Read-only compliance auditor.
    Auditor,
    /// Standard developer member.
    Developer,
    /// Designated reviewer authorized to co-sign quorum approvals and issue capability grants.
    Approver,
    /// Space administrator authorized to pause/resume spaces, release pause locks, and approve.
    Admin,
    /// Space owner with full governance authority.
    Owner,
}

impl WaylodeRole {
    /// Canonical lowercase wire string for this role.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Admin => "admin",
            Self::Approver => "approver",
            Self::Developer => "developer",
            Self::Auditor => "auditor",
        }
    }

    /// Parses a role string (case-insensitive). Maps legacy `"member"` to [`Self::Developer`].
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "owner" => Some(Self::Owner),
            "admin" => Some(Self::Admin),
            "approver" => Some(Self::Approver),
            "developer" | "member" => Some(Self::Developer),
            "auditor" => Some(Self::Auditor),
            _ => None,
        }
    }

    /// Numeric privilege rank used to select the highest-privilege role when a user
    /// belongs to multiple mapped IdP groups.
    pub const fn privilege_rank(self) -> u8 {
        match self {
            Self::Auditor => 1,
            Self::Developer => 2,
            Self::Approver => 3,
            Self::Admin => 4,
            Self::Owner => 5,
        }
    }

    /// Returns `true` if this role may pause/resume spaces or manage IdP mappings.
    pub const fn is_admin_or_owner(self) -> bool {
        matches!(self, Self::Admin | Self::Owner)
    }

    /// Returns `true` if this role may release a paused enterprise repository lock.
    pub const fn can_release_pause_lock(self) -> bool {
        self.is_admin_or_owner()
    }

    /// Returns `true` if this role may co-sign quorum approvals or mint capability grants.
    pub const fn can_approve(self) -> bool {
        matches!(self, Self::Approver | Self::Admin | Self::Owner)
    }
}

impl std::fmt::Display for WaylodeRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Mapping from an IdP group claim (Okta, Entra ID, Google Workspace) to a [`WaylodeRole`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdpGroupRoleMapping {
    /// Exact IdP group identifier or display name (e.g. `"sec-approvers"`, Entra group GUID).
    pub group: String,
    /// Target Waylode RBAC role.
    pub role: WaylodeRole,
}

/// Resolves the effective [`WaylodeRole`] from a user's OIDC `groups` claim and
/// space-configured `mappings`, selecting the highest-privilege matching role.
/// Returns `None` when no group matches any configured mapping.
pub fn resolve_role_from_groups(
    groups: &[String],
    mappings: &[IdpGroupRoleMapping],
) -> Option<WaylodeRole> {
    let mut best: Option<WaylodeRole> = None;
    for group in groups {
        let g = group.trim();
        if g.is_empty() {
            continue;
        }
        for mapping in mappings {
            if mapping.group.trim().eq_ignore_ascii_case(g) {
                best = match best {
                    Some(prev) if prev.privilege_rank() >= mapping.role.privilege_rank() => {
                        Some(prev)
                    }
                    _ => Some(mapping.role),
                };
            }
        }
    }
    best
}

/* ── Standard JWKS (RFC 7517) ────────────────────────────────────────────── */

/// A single JSON Web Key (RFC 7517) supporting `OKP`/`Ed25519` (`EdDSA`) and
/// `EC`/`P-256` (`ES256`) public signing keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Jwk {
    /// Key ID matching the JWS `kid` header.
    pub kid: String,
    /// Key type: `"OKP"` or `"EC"`.
    pub kty: String,
    /// Curve name: `"Ed25519"` or `"P-256"`.
    pub crv: String,
    /// Optional JWS algorithm hint (`"EdDSA"` or `"ES256"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub alg: Option<String>,
    /// Optional key usage (`"sig"`).
    #[serde(rename = "use", default, skip_serializing_if = "Option::is_none")]
    pub key_use: Option<String>,
    /// Base64url-encoded `x` coordinate (or 32-byte Ed25519 public key for `OKP`).
    pub x: String,
    /// Base64url-encoded `y` coordinate (required for `EC`/`P-256`, omitted for `OKP`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<String>,
}

impl Jwk {
    /// Constructs an `OKP`/`Ed25519` JWK from raw 32-byte Ed25519 public key bytes.
    pub fn from_ed25519_public_bytes(kid: impl Into<String>, pubkey: &[u8; 32]) -> Self {
        Self {
            kid: kid.into(),
            kty: "OKP".to_string(),
            crv: "Ed25519".to_string(),
            alg: Some("EdDSA".to_string()),
            key_use: Some("sig".to_string()),
            x: URL_SAFE_NO_PAD.encode(pubkey),
            y: None,
        }
    }

    /// Constructs an `EC`/`P-256` JWK from an uncompressed SEC1 P-256 public key
    /// (`65` bytes starting with `0x04`).
    pub fn from_p256_uncompressed(kid: impl Into<String>, uncompressed: &[u8]) -> Result<Self> {
        if uncompressed.len() != 65 || uncompressed[0] != 0x04 {
            return Err(ProtocolError::InvalidInput(
                "expected 65-byte uncompressed P-256 public key".into(),
            ));
        }
        Ok(Self {
            kid: kid.into(),
            kty: "EC".to_string(),
            crv: "P-256".to_string(),
            alg: Some("ES256".to_string()),
            key_use: Some("sig".to_string()),
            x: URL_SAFE_NO_PAD.encode(&uncompressed[1..33]),
            y: Some(URL_SAFE_NO_PAD.encode(&uncompressed[33..65])),
        })
    }

    fn verify_jws_signature(
        &self,
        alg: &str,
        signing_input: &[u8],
        sig_bytes: &[u8],
    ) -> Result<()> {
        if let Some(ref key_use) = self.key_use {
            if key_use != "sig" {
                return Err(ProtocolError::BadSignature(format!(
                    "JWK {} has non-signing use={key_use}",
                    self.kid
                )));
            }
        }
        if let Some(ref key_alg) = self.alg {
            if key_alg != alg {
                return Err(ProtocolError::BadSignature(format!(
                    "JWK {} alg mismatch: header={alg}, jwk={key_alg}",
                    self.kid
                )));
            }
        }
        match alg {
            "EdDSA" => {
                if self.kty != "OKP" || self.crv != "Ed25519" {
                    return Err(ProtocolError::BadSignature(format!(
                        "JWK {} is not OKP/Ed25519 for EdDSA",
                        self.kid
                    )));
                }
                let raw_pub = URL_SAFE_NO_PAD
                    .decode(self.x.as_bytes())
                    .map_err(|e| ProtocolError::Malformed(format!("invalid Ed25519 JWK x: {e}")))?;
                let pub_arr: [u8; 32] = raw_pub.try_into().map_err(|_| {
                    ProtocolError::Malformed("Ed25519 JWK x must be 32 bytes".into())
                })?;
                let vk = VerifyingKey::from_bytes(&pub_arr)
                    .map_err(|e| ProtocolError::Malformed(format!("invalid Ed25519 JWK: {e}")))?;
                let sig_arr: [u8; 64] = sig_bytes.try_into().map_err(|_| {
                    ProtocolError::BadSignature("EdDSA signature must be 64 bytes".into())
                })?;
                let sig = Ed25519Signature::from_bytes(&sig_arr);
                vk.verify(signing_input, &sig)
                    .map_err(|e| ProtocolError::BadSignature(format!("EdDSA verify failed: {e}")))
            }
            "ES256" => {
                if self.kty != "EC" || self.crv != "P-256" {
                    return Err(ProtocolError::BadSignature(format!(
                        "JWK {} is not EC/P-256 for ES256",
                        self.kid
                    )));
                }
                let x_bytes = URL_SAFE_NO_PAD
                    .decode(self.x.as_bytes())
                    .map_err(|e| ProtocolError::Malformed(format!("invalid P-256 JWK x: {e}")))?;
                let y_str = self.y.as_deref().ok_or_else(|| {
                    ProtocolError::Malformed("P-256 JWK missing y coordinate".into())
                })?;
                let y_bytes = URL_SAFE_NO_PAD
                    .decode(y_str.as_bytes())
                    .map_err(|e| ProtocolError::Malformed(format!("invalid P-256 JWK y: {e}")))?;
                if x_bytes.len() != 32 || y_bytes.len() != 32 {
                    return Err(ProtocolError::Malformed(
                        "P-256 JWK coordinates must be 32 bytes each".into(),
                    ));
                }
                let mut sec1 = [0u8; 65];
                sec1[0] = 0x04;
                sec1[1..33].copy_from_slice(&x_bytes);
                sec1[33..65].copy_from_slice(&y_bytes);
                let vk = P256VerifyingKey::from_sec1_bytes(&sec1).map_err(|e| {
                    ProtocolError::Malformed(format!("invalid P-256 verifying key: {e}"))
                })?;
                // RFC 7515 ES256 uses 64-byte fixed-width R||S; also accept DER if supplied.
                let sig = if sig_bytes.len() == 64 {
                    P256Signature::from_slice(sig_bytes).map_err(|e| {
                        ProtocolError::BadSignature(format!("invalid ES256 raw signature: {e}"))
                    })?
                } else {
                    P256Signature::from_der(sig_bytes).map_err(|e| {
                        ProtocolError::BadSignature(format!("invalid ES256 DER signature: {e}"))
                    })?
                };
                vk.verify(signing_input, &sig)
                    .map_err(|e| ProtocolError::BadSignature(format!("ES256 verify failed: {e}")))
            }
            other => Err(ProtocolError::BadSignature(format!(
                "unsupported JWS algorithm {other:?}; only EdDSA and ES256 are allowed"
            ))),
        }
    }
}

/// Standard JSON Web Key Set (RFC 7517).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct JwkSet {
    /// Active signing keys published by the OIDC provider or governance authority.
    pub keys: Vec<Jwk>,
}

impl JwkSet {
    /// Looks up a JWK by `kid`.
    pub fn find(&self, kid: &str) -> Option<&Jwk> {
        self.keys.iter().find(|k| k.kid == kid)
    }
}

/* ── Compact JWS Helpers (RFC 7515) ──────────────────────────────────────── */

#[derive(Debug, Clone, Serialize, Deserialize)]
struct JwsHeader {
    alg: String,
    kid: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    typ: Option<String>,
}

/// Signs any JSON-serializable payload as an RFC 7515 compact `EdDSA` JWS using an
/// Ed25519 signing key.
pub fn sign_ed25519_jws<T: Serialize>(
    signing_key: &SigningKey,
    kid: &str,
    typ: &str,
    payload: &T,
) -> Result<String> {
    let header = JwsHeader {
        alg: "EdDSA".to_string(),
        kid: kid.to_string(),
        typ: Some(typ.to_string()),
    };
    let header_b64 = URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(&header).map_err(|e| ProtocolError::Json(e.to_string()))?);
    let payload_b64 = URL_SAFE_NO_PAD
        .encode(serde_json::to_vec(payload).map_err(|e| ProtocolError::Json(e.to_string()))?);
    let signing_input = format!("{header_b64}.{payload_b64}");
    let sig = signing_key.sign(signing_input.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(sig.to_bytes());
    Ok(format!("{signing_input}.{sig_b64}"))
}

/// Verifies an RFC 7515 compact JWS against `jwks` and deserializes its payload.
pub fn verify_compact_jws<T: DeserializeOwned>(
    token: &str,
    jwks: &JwkSet,
    expected_typ: Option<&str>,
) -> Result<T> {
    let mut parts = token.trim().split('.');
    let Some(header_b64) = parts.next() else {
        return Err(ProtocolError::Malformed("empty JWS token".into()));
    };
    let Some(payload_b64) = parts.next() else {
        return Err(ProtocolError::Malformed(
            "JWS missing payload segment".into(),
        ));
    };
    let Some(sig_b64) = parts.next() else {
        return Err(ProtocolError::Malformed(
            "JWS missing signature segment".into(),
        ));
    };
    if parts.next().is_some() {
        return Err(ProtocolError::Malformed(
            "JWS contains unexpected extra segments".into(),
        ));
    }

    let header_bytes = URL_SAFE_NO_PAD
        .decode(header_b64.as_bytes())
        .map_err(|e| ProtocolError::Malformed(format!("invalid JWS header base64url: {e}")))?;
    let header: JwsHeader = serde_json::from_slice(&header_bytes)
        .map_err(|e| ProtocolError::Malformed(format!("invalid JWS header JSON: {e}")))?;

    if header.alg.eq_ignore_ascii_case("none") {
        return Err(ProtocolError::BadSignature(
            "unsigned alg=none JWS is strictly forbidden".into(),
        ));
    }
    if let Some(want_typ) = expected_typ {
        let got_typ = header.typ.as_deref().unwrap_or("");
        if !got_typ.eq_ignore_ascii_case(want_typ) {
            return Err(ProtocolError::BindingMismatch(format!(
                "JWS typ mismatch: expected {want_typ:?}, got {got_typ:?}"
            )));
        }
    }

    let jwk = jwks
        .find(&header.kid)
        .ok_or_else(|| ProtocolError::BadSignature(format!("unknown JWK kid {:?}", header.kid)))?;
    let sig_bytes = URL_SAFE_NO_PAD
        .decode(sig_b64.as_bytes())
        .map_err(|e| ProtocolError::Malformed(format!("invalid JWS signature base64url: {e}")))?;
    let signing_input = format!("{header_b64}.{payload_b64}");
    jwk.verify_jws_signature(&header.alg, signing_input.as_bytes(), &sig_bytes)?;

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64.as_bytes())
        .map_err(|e| ProtocolError::Malformed(format!("invalid JWS payload base64url: {e}")))?;
    serde_json::from_slice(&payload_bytes)
        .map_err(|e| ProtocolError::Malformed(format!("invalid JWS payload JSON: {e}")))
}

/* ── OIDC Identity / Role Assertion Claims (RFC 7519) ────────────────────── */

/// Verified OIDC identity and role assertion claims.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OidcClaims {
    /// Issuer URL (`iss`).
    pub iss: String,
    /// Subject identifier (`sub`).
    pub sub: String,
    /// Intended audience (`aud`).
    pub aud: String,
    /// Expiration timestamp (Unix seconds).
    pub exp: i64,
    /// Issued-at timestamp (Unix seconds).
    pub iat: i64,
    /// Optional not-before timestamp (Unix seconds).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nbf: Option<i64>,
    /// Optional user email claim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// Standard OIDC `groups` claim (Okta, Entra ID, Google Workspace).
    #[serde(default)]
    pub groups: Vec<String>,
    /// Optional resolved Waylode role embedded by the governance authority.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waylode_role: Option<WaylodeRole>,
    /// Optional Team Space ID scoped to this assertion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
    /// Standard OIDC `amr` (Authentication Methods References, e.g. `["hwk", "user"]`).
    #[serde(default)]
    pub amr: Vec<String>,
    /// Optional JWT ID (`jti`) for replay detection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jti: Option<String>,
}

impl OidcClaims {
    /// Resolves the caller's effective [`WaylodeRole`] from `groups` + `mappings`,
    /// falling back to `waylode_role` if no mappings are supplied.
    pub fn effective_role(&self, mappings: &[IdpGroupRoleMapping]) -> Option<WaylodeRole> {
        if !mappings.is_empty() {
            if let Some(mapped) = resolve_role_from_groups(&self.groups, mappings) {
                return Some(mapped);
            }
        }
        self.waylode_role
    }
}

/// Verifies an OIDC JWT against `jwks`, checking signature, `iss`, `aud`, `exp`,
/// `nbf`, `iat`, and non-empty `sub`.
pub fn verify_oidc_jwt(
    token: &str,
    jwks: &JwkSet,
    expected_issuer: &str,
    expected_audience: &str,
    now_sec: i64,
) -> Result<OidcClaims> {
    let claims: OidcClaims = verify_compact_jws(token, jwks, None)?;
    if claims.sub.trim().is_empty() {
        return Err(ProtocolError::InvalidInput(
            "OIDC token missing sub claim".into(),
        ));
    }
    if claims.iss != expected_issuer {
        return Err(ProtocolError::BindingMismatch(format!(
            "OIDC iss mismatch: expected {expected_issuer:?}, got {:?}",
            claims.iss
        )));
    }
    if claims.aud != expected_audience {
        return Err(ProtocolError::BindingMismatch(format!(
            "OIDC aud mismatch: expected {expected_audience:?}, got {:?}",
            claims.aud
        )));
    }
    if now_sec >= claims.exp {
        return Err(ProtocolError::Expired("OIDC token has expired".into()));
    }
    if claims.iat > now_sec + MAX_OIDC_CLOCK_SKEW_SECS {
        return Err(ProtocolError::NotYetValid(
            "OIDC token iat is in the future".into(),
        ));
    }
    if let Some(nbf) = claims.nbf {
        if now_sec + MAX_OIDC_CLOCK_SKEW_SECS < nbf {
            return Err(ProtocolError::NotYetValid(
                "OIDC token is not yet valid (nbf)".into(),
            ));
        }
    }
    Ok(claims)
}

/* ── W3C WebAuthn Step-Up Assertion Verification ─────────────────────────── */

/// Standard W3C WebAuthn `AuthenticatorAssertionResponse` payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebAuthnAssertion {
    /// Credential ID (base64url).
    pub credential_id: String,
    /// Base64url-encoded `authenticatorData` bytes (>= 37 bytes).
    pub authenticator_data_b64u: String,
    /// Base64url-encoded UTF-8 `clientDataJSON`.
    pub client_data_json_b64u: String,
    /// Base64url-encoded signature over `authenticatorData || SHA256(clientDataJSON)`.
    pub signature_b64u: String,
    /// Algorithm identifier (`"ES256"` or `"EdDSA"`).
    pub alg: String,
}

#[derive(Debug, Deserialize)]
struct WebAuthnClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
}

/// Verifies a standard W3C WebAuthn step-up assertion against `rp_id`, `expected_origin`,
/// `expected_challenge_b64u`, and the credential's [`Jwk`]. Enforces both User Present
/// (`UP`, bit 0) and User Verified (`UV`, bit 2) flags.
pub fn verify_webauthn_assertion(
    assertion: &WebAuthnAssertion,
    credential_jwk: &Jwk,
    expected_rp_id: &str,
    expected_origin: &str,
    expected_challenge_b64u: &str,
) -> Result<u32> {
    let auth_data = URL_SAFE_NO_PAD
        .decode(assertion.authenticator_data_b64u.as_bytes())
        .map_err(|e| ProtocolError::Malformed(format!("invalid authenticatorData: {e}")))?;
    if auth_data.len() < 37 {
        return Err(ProtocolError::Malformed(
            "WebAuthn authenticatorData must be at least 37 bytes".into(),
        ));
    }

    // 1. Check rpIdHash == SHA256(expected_rp_id).
    let expected_rp_hash = Sha256::digest(expected_rp_id.as_bytes());
    if auth_data[..32] != expected_rp_hash[..] {
        return Err(ProtocolError::BindingMismatch(
            "WebAuthn rpIdHash mismatch".into(),
        ));
    }

    // 2. Check UP (0x01) and UV (0x04) flags for step-up authentication.
    let flags = auth_data[32];
    if (flags & 0x01) == 0 {
        return Err(ProtocolError::Refused(
            "WebAuthn User Present (UP) flag not set".into(),
        ));
    }
    if (flags & 0x04) == 0 {
        return Err(ProtocolError::Refused(
            "WebAuthn User Verified (UV) step-up flag not set".into(),
        ));
    }

    let sign_count =
        u32::from_be_bytes([auth_data[33], auth_data[34], auth_data[35], auth_data[36]]);

    // 3. Parse and validate clientDataJSON.
    let client_data_bytes = URL_SAFE_NO_PAD
        .decode(assertion.client_data_json_b64u.as_bytes())
        .map_err(|e| ProtocolError::Malformed(format!("invalid clientDataJSON: {e}")))?;
    let client_data: WebAuthnClientData = serde_json::from_slice(&client_data_bytes)
        .map_err(|e| ProtocolError::Malformed(format!("invalid clientDataJSON JSON: {e}")))?;
    if client_data.kind != "webauthn.get" {
        return Err(ProtocolError::BindingMismatch(format!(
            "WebAuthn clientData.type must be webauthn.get, got {:?}",
            client_data.kind
        )));
    }
    if client_data.origin != expected_origin {
        return Err(ProtocolError::BindingMismatch(format!(
            "WebAuthn origin mismatch: expected {expected_origin:?}, got {:?}",
            client_data.origin
        )));
    }
    if client_data.challenge != expected_challenge_b64u {
        return Err(ProtocolError::BindingMismatch(
            "WebAuthn challenge mismatch".into(),
        ));
    }

    // 4. Verify signature over authenticatorData || SHA256(clientDataJSON).
    let client_data_hash = Sha256::digest(&client_data_bytes);
    let mut signed_bytes = Vec::with_capacity(auth_data.len() + 32);
    signed_bytes.extend_from_slice(&auth_data);
    signed_bytes.extend_from_slice(&client_data_hash);

    let sig_bytes = URL_SAFE_NO_PAD
        .decode(assertion.signature_b64u.as_bytes())
        .map_err(|e| ProtocolError::Malformed(format!("invalid WebAuthn signature: {e}")))?;
    credential_jwk.verify_jws_signature(&assertion.alg, &signed_bytes, &sig_bytes)?;

    Ok(sign_count)
}

/* ── Pause-Lock Admin WebAuthn Release Assertion ─────────────────────────── */

/// Single-use, authority-signed assertion authorizing detachment or movement of a
/// specific repository out of a paused enterprise space after admin WebAuthn step-up.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PauseLockReleaseAssertion {
    /// Target Team Space ID.
    pub space_id: String,
    /// SHA-256 hex repository identifier (never raw source code).
    pub repo_id: String,
    /// Verified OIDC subject of the admin who authorized the release.
    pub admin_sub: String,
    /// Verified Waylode role (must be `admin` or `owner`).
    pub admin_role: WaylodeRole,
    /// Must be `true`: confirms WebAuthn step-up succeeded on the authority.
    pub webauthn_verified: bool,
    /// Single-use replay-prevention nonce.
    pub nonce: String,
    /// Issued-at timestamp (Unix seconds).
    pub iat: i64,
    /// Expiration timestamp (Unix seconds).
    pub exp: i64,
}

/// Computes the privacy-preserving repository ID (SHA-256 hex) from a canonical
/// repository key so no local paths or source code leave the device.
pub fn compute_repo_id_sha256(canonical_repo_key: &str) -> String {
    let digest = Sha256::digest(canonical_repo_key.as_bytes());
    crate::canonical::hex_encode(&digest)
}

/// Verifies an authority-signed [`PauseLockReleaseAssertion`] JWS against `jwks`.
pub fn verify_pause_lock_release(
    token: &str,
    jwks: &JwkSet,
    expected_space_id: &str,
    expected_repo_id: &str,
    now_sec: i64,
) -> Result<PauseLockReleaseAssertion> {
    let assertion: PauseLockReleaseAssertion =
        verify_compact_jws(token, jwks, Some("waylode-pause-release+jwt"))?;
    if assertion.space_id != expected_space_id {
        return Err(ProtocolError::BindingMismatch(format!(
            "pause release space_id mismatch: expected {expected_space_id:?}, got {:?}",
            assertion.space_id
        )));
    }
    if !assertion.repo_id.eq_ignore_ascii_case(expected_repo_id) {
        return Err(ProtocolError::BindingMismatch(
            "pause release repo_id does not match target repository".into(),
        ));
    }
    if assertion.admin_sub.trim().is_empty() {
        return Err(ProtocolError::InvalidInput(
            "pause release missing admin_sub".into(),
        ));
    }
    if !assertion.admin_role.can_release_pause_lock() {
        return Err(ProtocolError::Refused(format!(
            "role {} is not authorized to release a pause lock",
            assertion.admin_role
        )));
    }
    if !assertion.webauthn_verified {
        return Err(ProtocolError::Refused(
            "pause release requires WebAuthn step-up verification".into(),
        ));
    }
    if assertion.nonce.trim().is_empty() {
        return Err(ProtocolError::InvalidInput(
            "pause release missing single-use nonce".into(),
        ));
    }
    if assertion.exp.saturating_sub(assertion.iat) > MAX_PAUSE_RELEASE_TTL_SECS {
        return Err(ProtocolError::Expired(
            "pause release assertion TTL exceeds maximum allowed window".into(),
        ));
    }
    if now_sec >= assertion.exp {
        return Err(ProtocolError::Expired(
            "pause release assertion has expired".into(),
        ));
    }
    if assertion.iat > now_sec + MAX_OIDC_CLOCK_SKEW_SECS {
        return Err(ProtocolError::NotYetValid(
            "pause release assertion iat is in the future".into(),
        ));
    }
    Ok(assertion)
}

/* ── Consolidated Multi-Approver Quorum Verdict ──────────────────────────── */

/// One reviewer's verified co-signature recorded inside a consolidated quorum verdict.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuorumCoSignature {
    /// Verified OIDC subject (`sub`) of the reviewer.
    pub sub: String,
    /// Verified Waylode role (must be `approver`, `admin`, or `owner`).
    pub role: WaylodeRole,
    /// Expiration timestamp of the reviewer's OIDC claim at signing time.
    pub oidc_exp: i64,
    /// Whether this reviewer completed WebAuthn step-up verification.
    pub webauthn_verified: bool,
    /// Optional client surface (`"desktop"` or `"mobile"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub surface: Option<String>,
    /// Timestamp when this co-signature was recorded (Unix seconds).
    pub signed_at: i64,
}

/// Authority-signed consolidated multi-approver quorum verdict verified by
/// `ApprovalBroker` and `ManviTicketBridge` against cached JWKS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedQuorumVerdict {
    /// Approval ticket identifier.
    pub ticket_id: String,
    /// Target desktop host identifier.
    pub host_id: String,
    /// Enterprise Team Space identifier.
    pub space_id: String,
    /// Lowercase hex SHA-256 of the canonical tool input (no raw source code).
    pub input_sha256: String,
    /// Final consolidated decision (`allow_once`, `deny`, or `deny_and_interrupt`).
    pub decision: ApprovalDecisionKind,
    /// Optional OIDC subject of the developer who initiated the action (for self-approval prevention).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requester_sub: Option<String>,
    /// Minimum number of distinct approvers required by space policy.
    pub required_quorum: u8,
    /// Distinct verified co-signers that produced this verdict.
    pub co_signers: Vec<QuorumCoSignature>,
    /// Replay-prevention nonce.
    pub nonce: String,
    /// Issued-at timestamp (Unix seconds).
    pub issued_at: i64,
    /// Expiration timestamp (Unix seconds).
    pub expires_at: i64,
}

/// Policy parameters enforced when verifying a [`SignedQuorumVerdict`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuorumVerificationPolicy {
    /// Minimum distinct co-signers required for `AllowOnce`.
    pub min_approvers: u8,
    /// Require every co-signer to have `webauthn_verified == true`.
    pub require_webauthn: bool,
    /// Reject any verdict where a co-signer's `sub` equals `requester_sub`.
    pub disallow_self_approval: bool,
}

impl Default for QuorumVerificationPolicy {
    fn default() -> Self {
        Self {
            min_approvers: 2,
            require_webauthn: true,
            disallow_self_approval: true,
        }
    }
}

/// Verifies a consolidated [`SignedQuorumVerdict`] JWS against cached `jwks`,
/// enforcing ticket bindings, expiry, distinct OIDC approver roles, unexpired
/// reviewer OIDC claims, WebAuthn step-up, and no self-approvals.
#[allow(clippy::too_many_arguments)]
pub fn verify_quorum_verdict(
    token: &str,
    jwks: &JwkSet,
    expected_host_id: &str,
    expected_ticket_id: &str,
    expected_input_sha256: &str,
    expected_requester_sub: Option<&str>,
    policy: &QuorumVerificationPolicy,
    now_sec: i64,
) -> Result<SignedQuorumVerdict> {
    let verdict: SignedQuorumVerdict =
        verify_compact_jws(token, jwks, Some("waylode-quorum-verdict+jwt"))?;

    if verdict.host_id != expected_host_id {
        return Err(ProtocolError::BindingMismatch(format!(
            "quorum verdict host_id mismatch: expected {expected_host_id:?}, got {:?}",
            verdict.host_id
        )));
    }
    if verdict.ticket_id != expected_ticket_id {
        return Err(ProtocolError::BindingMismatch(format!(
            "quorum verdict ticket_id mismatch: expected {expected_ticket_id:?}, got {:?}",
            verdict.ticket_id
        )));
    }
    if !verdict
        .input_sha256
        .eq_ignore_ascii_case(expected_input_sha256)
    {
        return Err(ProtocolError::BindingMismatch(
            "quorum verdict input_sha256 mismatch".into(),
        ));
    }
    if verdict.nonce.trim().is_empty() {
        return Err(ProtocolError::InvalidInput(
            "quorum verdict missing nonce".into(),
        ));
    }
    if verdict.expires_at.saturating_sub(verdict.issued_at) > MAX_QUORUM_VERDICT_TTL_SECS {
        return Err(ProtocolError::Expired(
            "quorum verdict TTL exceeds maximum window".into(),
        ));
    }
    if now_sec >= verdict.expires_at {
        return Err(ProtocolError::Expired("quorum verdict has expired".into()));
    }
    if verdict.issued_at > now_sec + MAX_OIDC_CLOCK_SKEW_SECS {
        return Err(ProtocolError::NotYetValid(
            "quorum verdict issued_at is in the future".into(),
        ));
    }

    let requester = expected_requester_sub
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            verdict
                .requester_sub
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        });

    let mut seen_subs = std::collections::HashSet::new();
    for signer in &verdict.co_signers {
        let sub = signer.sub.trim();
        if sub.is_empty() {
            return Err(ProtocolError::InvalidInput(
                "quorum co-signer missing OIDC sub".into(),
            ));
        }
        if !seen_subs.insert(sub.to_string()) {
            return Err(ProtocolError::Refused(format!(
                "duplicate quorum co-signer {sub:?}"
            )));
        }
        if !signer.role.can_approve() {
            return Err(ProtocolError::Refused(format!(
                "co-signer {sub:?} has unauthorized role {}",
                signer.role
            )));
        }
        if now_sec >= signer.oidc_exp {
            return Err(ProtocolError::Expired(format!(
                "co-signer {sub:?} OIDC claim has expired"
            )));
        }
        if policy.require_webauthn && !signer.webauthn_verified {
            return Err(ProtocolError::Refused(format!(
                "co-signer {sub:?} did not complete WebAuthn step-up"
            )));
        }
        if policy.disallow_self_approval {
            if let Some(req_sub) = requester {
                if req_sub.eq_ignore_ascii_case(sub) {
                    return Err(ProtocolError::Refused(format!(
                        "self-approval rejected for requester {sub:?}"
                    )));
                }
            }
        }
    }

    // For AllowOnce, require full quorum; any single verified approver may Deny.
    let needed = match verdict.decision {
        ApprovalDecisionKind::AllowOnce => {
            usize::from(policy.min_approvers.max(verdict.required_quorum).max(1))
        }
        ApprovalDecisionKind::Deny | ApprovalDecisionKind::DenyAndInterrupt => 1,
    };
    if seen_subs.len() < needed {
        return Err(ProtocolError::Refused(format!(
            "quorum not met: have {} distinct approvers, need {needed}",
            seen_subs.len()
        )));
    }

    Ok(verdict)
}

/* ── Authority-Signed Capability Grant Assertion ─────────────────────────── */

/// Authority-signed capability grant assertion verified before persisting
/// `.waylode/capability-grants.json` in an enterprise-governed repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedGrantAssertion {
    /// Enterprise Team Space ID.
    pub space_id: String,
    /// Privacy-preserving SHA-256 hex repository ID.
    pub repo_id: String,
    /// Verified OIDC subject (`sub`) of the approver/admin who minted the grant.
    pub granter_sub: String,
    /// Verified Waylode role (must be `approver`, `admin`, or `owner`).
    pub granter_role: WaylodeRole,
    /// Requested TTL in seconds.
    pub ttl_secs: u64,
    /// Centrally configured maximum TTL ceiling in seconds.
    pub max_ttl_secs: u64,
    /// Scoped path globs covered by this grant.
    pub path_globs: Vec<String>,
    /// Scoped argv prefixes covered by this grant.
    pub argv_prefixes: Vec<String>,
    /// Human-readable audit reason.
    pub reason: String,
    /// Unique nonce / jti.
    pub nonce: String,
    /// Issued-at timestamp (Unix seconds).
    pub iat: i64,
    /// Assertion expiration timestamp (Unix seconds).
    pub exp: i64,
}

/// Verifies an authority-signed [`SignedGrantAssertion`] JWS against `jwks`,
/// enforcing role authorization, repository binding, TTL ceiling, and freshness.
pub fn verify_grant_assertion(
    token: &str,
    jwks: &JwkSet,
    expected_space_id: &str,
    expected_repo_id: &str,
    enforced_max_ttl_secs: u64,
    now_sec: i64,
) -> Result<SignedGrantAssertion> {
    let grant: SignedGrantAssertion =
        verify_compact_jws(token, jwks, Some("waylode-grant-assertion+jwt"))?;
    if grant.space_id != expected_space_id {
        return Err(ProtocolError::BindingMismatch(format!(
            "grant assertion space_id mismatch: expected {expected_space_id:?}, got {:?}",
            grant.space_id
        )));
    }
    if !grant.repo_id.eq_ignore_ascii_case(expected_repo_id) {
        return Err(ProtocolError::BindingMismatch(
            "grant assertion repo_id mismatch".into(),
        ));
    }
    if grant.granter_sub.trim().is_empty() {
        return Err(ProtocolError::InvalidInput(
            "grant assertion missing granter_sub".into(),
        ));
    }
    if !grant.granter_role.can_approve() {
        return Err(ProtocolError::Refused(format!(
            "role {} is not authorized to issue capability grants",
            grant.granter_role
        )));
    }
    let ceiling = grant.max_ttl_secs.min(enforced_max_ttl_secs);
    if grant.ttl_secs == 0 || grant.ttl_secs > ceiling {
        return Err(ProtocolError::Refused(format!(
            "grant ttl_secs {} exceeds centrally configured ceiling {ceiling}",
            grant.ttl_secs
        )));
    }
    if now_sec >= grant.exp {
        return Err(ProtocolError::Expired("grant assertion has expired".into()));
    }
    if grant.iat > now_sec + MAX_OIDC_CLOCK_SKEW_SECS {
        return Err(ProtocolError::NotYetValid(
            "grant assertion iat is in the future".into(),
        ));
    }
    Ok(grant)
}

#[cfg(test)]
mod tests {
    use super::*;
    use p256::ecdsa::SigningKey as P256SigningKey;

    fn test_ed25519_key(seed: u8) -> (SigningKey, JwkSet) {
        let sk = SigningKey::from_bytes(&[seed; 32]);
        let jwk = Jwk::from_ed25519_public_bytes("kid-ed-1", sk.verifying_key().as_bytes());
        (sk, JwkSet { keys: vec![jwk] })
    }

    #[test]
    fn resolves_five_roles_from_idp_groups_with_highest_privilege() {
        let mappings = vec![
            IdpGroupRoleMapping {
                group: "eng-auditors".into(),
                role: WaylodeRole::Auditor,
            },
            IdpGroupRoleMapping {
                group: "eng-devs".into(),
                role: WaylodeRole::Developer,
            },
            IdpGroupRoleMapping {
                group: "sec-approvers".into(),
                role: WaylodeRole::Approver,
            },
            IdpGroupRoleMapping {
                group: "sec-admins".into(),
                role: WaylodeRole::Admin,
            },
            IdpGroupRoleMapping {
                group: "org-owners".into(),
                role: WaylodeRole::Owner,
            },
        ];
        assert_eq!(
            resolve_role_from_groups(&["eng-auditors".into()], &mappings),
            Some(WaylodeRole::Auditor)
        );
        assert_eq!(
            resolve_role_from_groups(&["eng-devs".into(), "sec-approvers".into()], &mappings),
            Some(WaylodeRole::Approver)
        );
        assert_eq!(
            resolve_role_from_groups(&["sec-approvers".into(), "sec-admins".into()], &mappings),
            Some(WaylodeRole::Admin)
        );
        assert_eq!(
            resolve_role_from_groups(&["org-owners".into(), "eng-devs".into()], &mappings),
            Some(WaylodeRole::Owner)
        );
        assert_eq!(
            resolve_role_from_groups(&["unrelated-group".into()], &mappings),
            None
        );
        assert_eq!(WaylodeRole::parse("member"), Some(WaylodeRole::Developer));
    }

    #[test]
    fn verifies_oidc_jwt_and_rejects_expired_or_tampered() {
        let (sk, jwks) = test_ed25519_key(7);
        let now = 1_800_000_000;
        let claims = OidcClaims {
            iss: "https://idp.example.com".into(),
            sub: "oidc|alice".into(),
            aud: "waylode-desktop".into(),
            exp: now + 300,
            iat: now - 10,
            nbf: None,
            email: Some("alice@example.com".into()),
            groups: vec!["sec-approvers".into()],
            waylode_role: Some(WaylodeRole::Approver),
            space_id: Some("sp_ent".into()),
            amr: vec!["hwk".into(), "user".into()],
            jti: Some("jti-1".into()),
        };
        let jwt = sign_ed25519_jws(&sk, "kid-ed-1", "JWT", &claims).unwrap();
        let verified = verify_oidc_jwt(
            &jwt,
            &jwks,
            "https://idp.example.com",
            "waylode-desktop",
            now,
        )
        .unwrap();
        assert_eq!(verified.sub, "oidc|alice");
        assert_eq!(verified.waylode_role, Some(WaylodeRole::Approver));

        // Expired token fails closed.
        let err = verify_oidc_jwt(
            &jwt,
            &jwks,
            "https://idp.example.com",
            "waylode-desktop",
            now + 301,
        )
        .unwrap_err();
        assert!(matches!(err, ProtocolError::Expired(_)));

        // Wrong issuer fails closed.
        let err = verify_oidc_jwt(&jwt, &jwks, "https://evil.example", "waylode-desktop", now)
            .unwrap_err();
        assert!(matches!(err, ProtocolError::BindingMismatch(_)));
    }

    #[test]
    fn verifies_webauthn_p256_step_up_and_rejects_missing_uv_flag() {
        let sk = P256SigningKey::from_slice(&[0x33u8; 32]).unwrap();
        let vk = sk.verifying_key();
        let point = vk.to_sec1_point(false);
        let jwk = Jwk::from_p256_uncompressed("webauthn-1", point.as_bytes()).unwrap();

        let rp_id = "governance.waylode.dev";
        let origin = "https://governance.waylode.dev";
        let challenge = URL_SAFE_NO_PAD.encode(b"challenge-nonce-123");
        let client_data = serde_json::json!({
            "type": "webauthn.get",
            "challenge": challenge,
            "origin": origin,
        });
        let client_data_bytes = serde_json::to_vec(&client_data).unwrap();
        let client_data_hash = Sha256::digest(&client_data_bytes);

        let mut auth_data = Vec::new();
        auth_data.extend_from_slice(&Sha256::digest(rp_id.as_bytes()));
        auth_data.push(0x05); // UP (0x01) | UV (0x04)
        auth_data.extend_from_slice(&42u32.to_be_bytes());

        let mut signed_msg = auth_data.clone();
        signed_msg.extend_from_slice(&client_data_hash);
        let sig: P256Signature = sk.sign(&signed_msg);

        let assertion = WebAuthnAssertion {
            credential_id: "cred-1".into(),
            authenticator_data_b64u: URL_SAFE_NO_PAD.encode(&auth_data),
            client_data_json_b64u: URL_SAFE_NO_PAD.encode(&client_data_bytes),
            signature_b64u: URL_SAFE_NO_PAD.encode(sig.to_bytes()),
            alg: "ES256".into(),
        };
        assert_eq!(
            verify_webauthn_assertion(&assertion, &jwk, rp_id, origin, &challenge).unwrap(),
            42
        );

        // Clearing UV bit must fail closed.
        let mut auth_data_no_uv = auth_data.clone();
        auth_data_no_uv[32] = 0x01; // UP only, no UV
        let mut signed_no_uv = auth_data_no_uv.clone();
        signed_no_uv.extend_from_slice(&client_data_hash);
        let sig_no_uv: P256Signature = sk.sign(&signed_no_uv);
        let bad_assertion = WebAuthnAssertion {
            authenticator_data_b64u: URL_SAFE_NO_PAD.encode(&auth_data_no_uv),
            signature_b64u: URL_SAFE_NO_PAD.encode(sig_no_uv.to_bytes()),
            ..assertion
        };
        assert!(matches!(
            verify_webauthn_assertion(&bad_assertion, &jwk, rp_id, origin, &challenge),
            Err(ProtocolError::Refused(_))
        ));
    }

    #[test]
    fn verifies_quorum_verdict_and_rejects_self_approval_and_single_signer() {
        let (sk, jwks) = test_ed25519_key(11);
        let now = 1_800_000_000;
        let policy = QuorumVerificationPolicy::default();

        let verdict = SignedQuorumVerdict {
            ticket_id: "t-1".into(),
            host_id: "host-1".into(),
            space_id: "sp_ent".into(),
            input_sha256: "a".repeat(64),
            decision: ApprovalDecisionKind::AllowOnce,
            requester_sub: Some("oidc|dev1".into()),
            required_quorum: 2,
            co_signers: vec![
                QuorumCoSignature {
                    sub: "oidc|approver1".into(),
                    role: WaylodeRole::Approver,
                    oidc_exp: now + 300,
                    webauthn_verified: true,
                    surface: Some("desktop".into()),
                    signed_at: now - 5,
                },
                QuorumCoSignature {
                    sub: "oidc|approver2".into(),
                    role: WaylodeRole::Admin,
                    oidc_exp: now + 300,
                    webauthn_verified: true,
                    surface: Some("mobile".into()),
                    signed_at: now - 2,
                },
            ],
            nonce: "nonce-q-1".into(),
            issued_at: now - 1,
            expires_at: now + 120,
        };
        let jwt =
            sign_ed25519_jws(&sk, "kid-ed-1", "waylode-quorum-verdict+jwt", &verdict).unwrap();
        let verified = verify_quorum_verdict(
            &jwt,
            &jwks,
            "host-1",
            "t-1",
            &"a".repeat(64),
            Some("oidc|dev1"),
            &policy,
            now,
        )
        .unwrap();
        assert_eq!(verified.co_signers.len(), 2);

        // Self-approval rejected when requester matches one of the co-signers.
        let err = verify_quorum_verdict(
            &jwt,
            &jwks,
            "host-1",
            "t-1",
            &"a".repeat(64),
            Some("oidc|approver1"),
            &policy,
            now,
        )
        .unwrap_err();
        assert!(matches!(err, ProtocolError::Refused(_)));

        // Single signer rejected when quorum is 2.
        let mut single = verdict;
        single.co_signers.pop();
        let single_jwt =
            sign_ed25519_jws(&sk, "kid-ed-1", "waylode-quorum-verdict+jwt", &single).unwrap();
        let err = verify_quorum_verdict(
            &single_jwt,
            &jwks,
            "host-1",
            "t-1",
            &"a".repeat(64),
            Some("oidc|dev1"),
            &policy,
            now,
        )
        .unwrap_err();
        assert!(matches!(err, ProtocolError::Refused(_)));
    }

    #[test]
    fn verifies_pause_release_and_grant_assertions() {
        let (sk, jwks) = test_ed25519_key(19);
        let now = 1_800_000_000;
        let repo_id = compute_repo_id_sha256("/tmp/repo/.git");

        let release = PauseLockReleaseAssertion {
            space_id: "sp_ent".into(),
            repo_id: repo_id.clone(),
            admin_sub: "oidc|sec-admin".into(),
            admin_role: WaylodeRole::Admin,
            webauthn_verified: true,
            nonce: "rel-nonce-1".into(),
            iat: now - 5,
            exp: now + 120,
        };
        let rel_jwt =
            sign_ed25519_jws(&sk, "kid-ed-1", "waylode-pause-release+jwt", &release).unwrap();
        assert_eq!(
            verify_pause_lock_release(&rel_jwt, &jwks, "sp_ent", &repo_id, now)
                .unwrap()
                .admin_sub,
            "oidc|sec-admin"
        );

        let grant = SignedGrantAssertion {
            space_id: "sp_ent".into(),
            repo_id: repo_id.clone(),
            granter_sub: "oidc|approver1".into(),
            granter_role: WaylodeRole::Approver,
            ttl_secs: 600,
            max_ttl_secs: 3600,
            path_globs: vec!["scripts/**".into()],
            argv_prefixes: vec!["./scripts/build.sh".into()],
            reason: "release build".into(),
            nonce: "grant-nonce-1".into(),
            iat: now - 5,
            exp: now + 120,
        };
        let grant_jwt =
            sign_ed25519_jws(&sk, "kid-ed-1", "waylode-grant-assertion+jwt", &grant).unwrap();
        assert_eq!(
            verify_grant_assertion(&grant_jwt, &jwks, "sp_ent", &repo_id, 1800, now)
                .unwrap()
                .granter_sub,
            "oidc|approver1"
        );
        // Exceeding enforced ceiling fails closed.
        assert!(matches!(
            verify_grant_assertion(&grant_jwt, &jwks, "sp_ent", &repo_id, 300, now),
            Err(ProtocolError::Refused(_))
        ));
    }
}
