// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! In-memory zeroizing credential store for `waylode-cred-broker`.
//!
//! Secrets live strictly in RAM inside [`Zeroizing`] containers and are NEVER
//! written to disk, temp files, logs, or process environment variables. When
//! replaced via in-memory rotation or dropped on shutdown (`SIGTERM`/`SIGINT`),
//! every secret buffer is zeroized automatically.

use crate::protocol::{BundlePayload, Scope, MAX_BUNDLE_BYTES};
use base64::Engine as _;
use std::collections::BTreeMap;
use std::io::Read;
use std::sync::RwLock;
use zeroize::Zeroizing;

/// Decoded, validated in-memory credential bundle.
#[derive(Default)]
pub struct SecretBundle {
    /// 32-byte trust anchor values keyed by account name.
    trust_anchors: BTreeMap<String, Zeroizing<[u8; 32]>>,
    /// Claude API key and setup tokens.
    claude_keys: BTreeMap<String, Zeroizing<String>>,
    /// Forge / tracker tokens keyed by `"<service>/<account>"`.
    forge_tokens: BTreeMap<String, Zeroizing<String>>,
    /// Manvi provider maps: `provider -> (env_var -> secret)`.
    manvi_providers: BTreeMap<String, BTreeMap<String, Zeroizing<String>>>,
    /// Per-scope role tokens and optional `"admin"` rotation token.
    role_tokens: BTreeMap<String, Zeroizing<String>>,
}

impl SecretBundle {
    /// Validates and seals a deserialized JSON bundle into [`Zeroizing`] buffers.
    ///
    /// Returns only static error messages so bundle identifiers (such as account
    /// names or keys) and secret bytes can never flow into stderr or log sinks.
    pub fn from_payload(payload: BundlePayload) -> Result<Self, &'static str> {
        let mut bundle = Self::default();

        for (account, raw) in payload.trust_anchors {
            validate_key_name(&account, "invalid trust_anchor key name")?;
            let bytes = decode_32_bytes(&raw)?;
            bundle.trust_anchors.insert(account, bytes);
        }

        for (key, raw) in payload.claude_keys {
            validate_key_name(&key, "invalid claude_key key name")?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("claude_key entry must not be empty");
            }
            bundle
                .claude_keys
                .insert(key, Zeroizing::new(trimmed.to_string()));
        }

        for (key, raw) in payload.forge_tokens {
            validate_key_name(&key, "invalid forge_token key name")?;
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return Err("forge_token entry must not be empty");
            }
            bundle
                .forge_tokens
                .insert(key, Zeroizing::new(trimmed.to_string()));
        }

        for (provider, vars) in payload.manvi_providers {
            validate_key_name(&provider, "invalid manvi_provider key name")?;
            let mut sealed_vars = BTreeMap::new();
            for (var_name, raw) in vars {
                validate_key_name(&var_name, "invalid manvi_provider_var key name")?;
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    return Err("manvi_provider entry must not be empty");
                }
                sealed_vars.insert(var_name, Zeroizing::new(trimmed.to_string()));
            }
            if !sealed_vars.is_empty() {
                bundle.manvi_providers.insert(provider, sealed_vars);
            }
        }

        for (scope_name, token) in payload.role_tokens {
            validate_key_name(&scope_name, "invalid role_token key name")?;
            let trimmed = token.trim();
            if !trimmed.is_empty() {
                bundle
                    .role_tokens
                    .insert(scope_name, Zeroizing::new(trimmed.to_string()));
            }
        }

        Ok(bundle)
    }

    /// Reads and parses a bounded JSON bundle once from any reader (stdin or inherited FD).
    /// Zeroizes the raw JSON buffer immediately after parsing.
    pub fn read_once<R: Read>(reader: &mut R) -> Result<Self, &'static str> {
        let mut raw = Zeroizing::new(Vec::new());
        let mut limited = reader.take((MAX_BUNDLE_BYTES + 1) as u64);
        limited
            .read_to_end(&mut raw)
            .map_err(|_| "failed reading credential bundle")?;
        if raw.len() > MAX_BUNDLE_BYTES {
            return Err("credential bundle exceeds maximum allowed size");
        }
        if raw.is_empty() {
            return Err("credential bundle input is empty");
        }
        let payload: BundlePayload =
            serde_json::from_slice(&raw).map_err(|_| "credential bundle is not valid JSON")?;
        Self::from_payload(payload)
    }

    pub fn populated_scopes(&self) -> Vec<String> {
        let mut scopes = Vec::new();
        if !self.trust_anchors.is_empty() {
            scopes.push(Scope::TrustAnchor.as_str().to_string());
        }
        if !self.claude_keys.is_empty() {
            scopes.push(Scope::ClaudeKey.as_str().to_string());
        }
        if !self.forge_tokens.is_empty() {
            scopes.push(Scope::ForgeToken.as_str().to_string());
        }
        if !self.manvi_providers.is_empty() {
            scopes.push(Scope::ManviProvider.as_str().to_string());
        }
        scopes
    }

    pub fn role_token_for(&self, name: &str) -> Option<&str> {
        self.role_tokens.get(name).map(|s| s.as_str())
    }

    pub fn get_trust_anchor_b64(&self, account: &str) -> Option<String> {
        self.trust_anchors
            .get(account)
            .map(|bytes| base64::engine::general_purpose::STANDARD.encode(**bytes))
    }

    pub fn exists_trust_anchor(&self, account: &str) -> bool {
        self.trust_anchors.contains_key(account)
    }

    pub fn get_claude_key(&self, key: &str) -> Option<String> {
        self.claude_keys.get(key).map(|s| (**s).clone())
    }

    pub fn exists_claude_key(&self, key: &str) -> bool {
        self.claude_keys.contains_key(key)
    }

    pub fn get_forge_token(&self, key: &str) -> Option<String> {
        self.forge_tokens.get(key).map(|s| (**s).clone())
    }

    pub fn exists_forge_token(&self, key: &str) -> bool {
        self.forge_tokens.contains_key(key)
    }

    pub fn get_manvi_provider(&self, provider: &str) -> Option<BTreeMap<String, String>> {
        self.manvi_providers.get(provider).map(|vars| {
            vars.iter()
                .map(|(k, v)| (k.clone(), (**v).clone()))
                .collect()
        })
    }

    pub fn exists_manvi_provider(&self, provider: &str) -> bool {
        self.manvi_providers.contains_key(provider)
    }
}

/// Thread-safe in-memory store supporting lock-free reads and atomic rotation.
pub struct SecretStore {
    inner: RwLock<SecretBundle>,
}

impl SecretStore {
    pub fn new(bundle: SecretBundle) -> Self {
        Self {
            inner: RwLock::new(bundle),
        }
    }

    pub fn with_read<T>(&self, f: impl FnOnce(&SecretBundle) -> T) -> Result<T, String> {
        let guard = self
            .inner
            .read()
            .map_err(|_| "credential store lock poisoned".to_string())?;
        Ok(f(&guard))
    }

    /// Atomically replaces the in-memory bundle; the previous bundle is dropped
    /// immediately, zeroizing all replaced secret buffers.
    pub fn rotate(&self, next: SecretBundle) -> Result<(), String> {
        let mut guard = self
            .inner
            .write()
            .map_err(|_| "credential store lock poisoned".to_string())?;
        let old = std::mem::replace(&mut *guard, next);
        drop(old);
        Ok(())
    }

    /// Explicitly clears and zeroizes all secrets in memory (called on shutdown).
    pub fn wipe(&self) {
        if let Ok(mut guard) = self.inner.write() {
            let old = std::mem::take(&mut *guard);
            drop(old);
        }
    }
}

/// Best-effort `mlockall(MCL_CURRENT | MCL_FUTURE)` so broker secrets stay out
/// of swap when `RLIMIT_MEMLOCK` allows it. Returns `Ok(())` if locked, or
/// `Err(reason)` if the kernel refused (callers may decide whether to warn or
/// fail closed via `--require-mlock`).
#[cfg(target_os = "linux")]
pub fn try_lock_memory() -> Result<(), String> {
    // SAFETY: `mlockall` with standard POSIX flags has no memory safety hazards.
    let rc = unsafe { libc::mlockall(libc::MCL_CURRENT | libc::MCL_FUTURE) };
    if rc == 0 {
        Ok(())
    } else {
        Err(format!(
            "mlockall(MCL_CURRENT|MCL_FUTURE) failed: {}",
            std::io::Error::last_os_error()
        ))
    }
}

#[cfg(not(target_os = "linux"))]
pub fn try_lock_memory() -> Result<(), String> {
    Ok(())
}

fn validate_key_name(name: &str, err: &'static str) -> Result<(), &'static str> {
    if name.is_empty() || name.len() > 256 || name.chars().any(|c| c.is_control() || c == '\0') {
        return Err(err);
    }
    Ok(())
}

fn decode_32_bytes(raw: &str) -> Result<Zeroizing<[u8; 32]>, &'static str> {
    let trimmed = raw.trim();
    if trimmed.len() == 64 && trimmed.bytes().all(|b| b.is_ascii_hexdigit()) {
        let mut out = Zeroizing::new([0u8; 32]);
        for i in 0..32 {
            out[i] = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16)
                .map_err(|_| "trust_anchor entry has invalid hex")?;
        }
        return Ok(out);
    }
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(trimmed)
        .map_err(|_| "trust_anchor entry must be 64-char hex or base64 32 bytes")?;
    if decoded.len() != 32 {
        return Err("trust_anchor entry must decode to 32 bytes");
    }
    let mut out = Zeroizing::new([0u8; 32]);
    out.copy_from_slice(&decoded);
    Ok(out)
}
