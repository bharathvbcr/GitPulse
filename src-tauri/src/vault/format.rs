//! The vault's cryptography and byte formats: version 1 for version files,
//! version 2 for `master.gpk`. Pure: no file, no enclave, no clock.
//! `docs/secrets-vault.md` carries the argument.
//!
//! ## Keys
//!
//! * **Enclave key.** A P-256 key inside the Secure Enclave, made with a user
//!   presence access control. Only its opaque blob and public key are ever in a
//!   vault file; the private key never leaves the hardware, which will not use
//!   it until Touch ID or the device password has been given.
//! * **Wrapping key.** `HKDF-SHA256` over the ECDH shared secret of that key
//!   and a throwaway software key whose private half is discarded at once
//!   ([`master_wrap_key`]). Never stored.
//! * **Vault key (master).** 32 random bytes, stored in `master.gpk` encrypted
//!   under the wrapping key ([`wrap_master`]).
//! * **File key.** One per stored version:
//!   `HKDF-SHA256(salt = 32 random bytes in the file, ikm = master,
//!   info = DOMAIN_FILE_KEY || repo_id || file_id || version)`. A fresh salt per
//!   version means a fresh key per version, so the random 96-bit nonce can never
//!   repeat under one key.
//!
//! ## Version file (`.gpv`), all integers big-endian
//!
//! ```text
//!  0  "GPVF"                       magic
//!  4  version = 1            u8
//!  5  repo_id               [16]   SHA-256(DOMAIN_REPO || anchor path)[..16]
//! 21  file_id               [16]   random, names the file inside the slot
//! 37  file_version           u32   1, 2, 3 ...
//! 41  created_at             u64   unix seconds
//! 49  plaintext_len          u32
//! 53  salt                  [32]
//! 85  nonce                 [12]
//! 97  ciphertext || tag      plaintext_len + 16 bytes
//! ```
//!
//! The AEAD is ChaCha20-Poly1305. Its associated data is `DOMAIN_FILE_AAD ||
//! bytes 0..97` (the whole header, nonce included), so every byte of the file
//! is authenticated: a flipped header byte, nonce byte, ciphertext byte or tag
//! byte, a file moved to another repository's slot, one renamed to another
//! file id or version, and a truncated or extended file all fail the same way
//! ([`VaultError::Unreadable`]). The caller supplies the slot and version it
//! expects (from the path it read); the header must agree and the AAD and key
//! derivation both bind them, so editing the header to match a new slot breaks
//! the key.
//!
//! The plaintext is `kind u8 | name_len u16 | name | content`.
//!
//! ## Master wrap (`master.gpk`, version 2), all integers big-endian
//!
//! ```text
//!  0  "GPVK"                       magic
//!  4  version = 2            u8
//!  5  blob_len               u16   1 ..= MAX_ENCLAVE_BLOB
//!  7  enclave_blob          [blob_len]   opaque, only this Mac's enclave can use it
//!  .  enclave_public        [65]   X9.63 uncompressed P-256 (leading 0x04)
//!  .  ephemeral_public      [65]   X9.63 uncompressed P-256 (leading 0x04)
//!  .  nonce                 [12]
//!  .  ct(32) || tag(16)
//! ```
//!
//! salt = `SHA-256(DOMAIN_MASTER_SALT || enclave_public || ephemeral_public)`;
//! wrapping key = `HKDF-SHA256(salt, ikm = shared secret, info =
//! DOMAIN_MASTER_KEY)`; AAD = `DOMAIN_MASTER_AAD ||` every byte before the
//! ciphertext. So the blob, both public keys and the nonce are all
//! authenticated, and the public keys also change the key. Version 1 of this
//! file (a Keychain-wrapped key, 97 bytes) is recognised and refused with
//! [`VaultError::EarlierFormat`]: it is never read as damage and never replaced.

use super::error::{Result, VaultError};
use chacha20poly1305::{AeadInOut, ChaCha20Poly1305, Key, KeyInit, Nonce};
use hkdf::Hkdf;
use sha2_11::{Digest, Sha256};
use zeroize::Zeroizing;

pub const FILE_MAGIC: &[u8; 4] = b"GPVF";
pub const MASTER_MAGIC: &[u8; 4] = b"GPVK";
pub const FORMAT_VERSION: u8 = 1;

pub const ID_LEN: usize = 16;
pub const SALT_LEN: usize = 32;
pub const NONCE_LEN: usize = 12;
pub const TAG_LEN: usize = 16;
/// Bytes before the ciphertext in a version file.
pub const FILE_HEADER_LEN: usize = 97;
/// The master wrap's format version. The version files keep [`FORMAT_VERSION`].
pub const MASTER_VERSION: u8 = 2;
/// The version of the Keychain-wrapped master this build refuses to open.
pub const EARLIER_MASTER_VERSION: u8 = 1;
/// Non-macOS OS-keyring-wrapped master format version (`GPVK` v3).
#[cfg(any(not(target_os = "macos"), test))]
pub const MASTER_V3_VERSION: u8 = 3;
#[cfg(any(not(target_os = "macos"), test))]
pub const MAX_V3_KEY_ID_LEN: usize = 128;
/// Argon2id passphrase-wrapped master format version (`GPVK` v4).
pub const MASTER_V4_VERSION: u8 = 4;
/// Bytes before the ciphertext in a version-4 `master.gpk`:
/// magic(4) | version(1) | flags(1) | m_cost_kib(4) | t_cost(4) | p_cost(4) | salt(32) | nonce(12).
pub const MASTER_V4_HEADER_LEN: usize = 4 + 1 + 1 + 4 + 4 + 4 + SALT_LEN + NONCE_LEN;
/// Exact length of a version-4 `master.gpk` file.
pub const MASTER_V4_FILE_LEN: usize = MASTER_V4_HEADER_LEN + MASTER_SEALED_LEN;
/// Minimum Argon2id memory cost (KiB) accepted by `parse_master_v4`.
pub const MIN_ARGON2_M_COST_KIB: u32 = 8;
/// Maximum Argon2id memory cost (KiB) accepted by `parse_master_v4` (512 MiB).
pub const MAX_ARGON2_M_COST_KIB: u32 = 512 * 1024;
/// Maximum Argon2id iterations accepted by `parse_master_v4`.
pub const MAX_ARGON2_T_COST: u32 = 16;
/// Maximum Argon2id parallelism accepted by `parse_master_v4`.
pub const MAX_ARGON2_P_COST: u32 = 16;
/// An X9.63 uncompressed P-256 public key.
pub const PUBLIC_LEN: usize = 65;
/// The most bytes an enclave key blob may take in `master.gpk` (CryptoKit's is
/// about 430; this leaves room for the format to grow, and bounds the parse).
pub const MAX_ENCLAVE_BLOB: usize = 1024;
/// Bytes before the enclave blob: magic, version, blob length.
const MASTER_PREFIX_LEN: usize = 7;
/// Bytes after the blob and before the ciphertext: both public keys, the nonce.
const MASTER_AFTER_BLOB_LEN: usize = 2 * PUBLIC_LEN + NONCE_LEN;
/// The sealed master and its tag.
const MASTER_SEALED_LEN: usize = 32 + TAG_LEN;
/// The largest `master.gpk`.
pub const MAX_MASTER_FILE_LEN: usize =
    MASTER_PREFIX_LEN + MAX_ENCLAVE_BLOB + MASTER_AFTER_BLOB_LEN + MASTER_SEALED_LEN;

/// The longest file name the payload carries.
pub const MAX_NAME_BYTES: usize = 255;

const DOMAIN_REPO: &[u8] = b"gitpulse-vault/v1/repo\0";
const DOMAIN_FILE_KEY: &[u8] = b"gitpulse-vault/v1/file-key\0";
const DOMAIN_FILE_AAD: &[u8] = b"gitpulse-vault/v1/file-aad\0";
const DOMAIN_MASTER_SALT: &[u8] = b"gitpulse-vault/v2/master-salt\0";
const DOMAIN_MASTER_KEY: &[u8] = b"gitpulse-vault/v2/master-key\0";
const DOMAIN_MASTER_AAD: &[u8] = b"gitpulse-vault/v2/master-aad\0";
#[cfg(any(not(target_os = "macos"), test))]
const DOMAIN_MASTER_V3_KEY: &[u8] = b"gitpulse-vault/v3/master-key\0";
#[cfg(any(not(target_os = "macos"), test))]
const DOMAIN_MASTER_V3_AAD: &[u8] = b"gitpulse-vault/v3/master-aad\0";
const DOMAIN_MASTER_V4_AAD: &[u8] = b"gitpulse-vault/v4/master-aad\0";

/// A repository's slot: the id derived from its anchor path.
pub type RepoId = [u8; ID_LEN];
/// A file's id inside a slot.
pub type FileId = [u8; ID_LEN];

/// The slot id of the repository whose worktree family is anchored at
/// `anchor`: the same string the ledger keys on, hashed so no path is a
/// directory name.
pub fn repo_id(anchor: &str) -> RepoId {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_REPO);
    hasher.update(anchor.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; ID_LEN];
    out.copy_from_slice(&digest[..ID_LEN]);
    out
}

/// How a file is delivered at launch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Dotenv,
    File,
}

impl Kind {
    fn byte(self) -> u8 {
        match self {
            Self::Dotenv => 1,
            Self::File => 2,
        }
    }

    fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            1 => Some(Self::Dotenv),
            2 => Some(Self::File),
            _ => None,
        }
    }
}

/// What one version holds, once opened. Wiped when dropped.
pub struct Payload {
    pub kind: Kind,
    pub name: String,
    pub content: Zeroizing<Vec<u8>>,
}

impl std::fmt::Debug for Payload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Payload")
            .field("kind", &self.kind)
            .field("name", &self.name)
            .field("content", &format_args!("<{} bytes>", self.content.len()))
            .finish()
    }
}

impl Payload {
    /// A file name: a relative path of plain components joined by `/` (a file
    /// in a repository is named by its path from the root, so `apps/a/.env` and
    /// `apps/b/.env` are two files), or one component for a file from elsewhere.
    pub fn check_name(name: &str) -> Result<()> {
        let bad = name.is_empty()
            || name.len() > MAX_NAME_BYTES
            || name
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
            || name.chars().any(|c| c == '\\' || c.is_control());
        if bad {
            Err(VaultError::InvalidFile(
                "the file name is not usable".into(),
            ))
        } else {
            Ok(())
        }
    }

    fn encode(&self) -> Result<Zeroizing<Vec<u8>>> {
        Self::check_name(&self.name)?;
        if self.content.len() > super::MAX_FILE_BYTES {
            return Err(VaultError::TooLarge);
        }
        let name_len = u16::try_from(self.name.len()).map_err(|_| VaultError::Unreadable)?;
        let mut out = Zeroizing::new(Vec::with_capacity(3 + self.name.len() + self.content.len()));
        out.push(self.kind.byte());
        out.extend_from_slice(&name_len.to_be_bytes());
        out.extend_from_slice(self.name.as_bytes());
        out.extend_from_slice(&self.content);
        Ok(out)
    }

    fn decode(bytes: &[u8]) -> Result<Self> {
        let kind = bytes
            .first()
            .copied()
            .and_then(Kind::from_byte)
            .ok_or(VaultError::Unreadable)?;
        let name_len = bytes
            .get(1..3)
            .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
            .ok_or(VaultError::Unreadable)?;
        let name_end = 3usize
            .checked_add(name_len)
            .filter(|end| *end <= bytes.len())
            .ok_or(VaultError::Unreadable)?;
        let name = std::str::from_utf8(&bytes[3..name_end])
            .map_err(|_| VaultError::Unreadable)?
            .to_owned();
        Self::check_name(&name).map_err(|_| VaultError::Unreadable)?;
        Ok(Self {
            kind,
            name,
            content: Zeroizing::new(bytes[name_end..].to_vec()),
        })
    }
}

/// The public, authenticated fields of a version file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub repo_id: RepoId,
    pub file_id: FileId,
    pub version: u32,
    pub created_at: u64,
    /// Length of the encoded payload (kind, name length, name, content).
    pub payload_len: u32,
}

/// Reads the header fields of `bytes` without authenticating them. For
/// listing and pruning only: nothing that decides access may use this.
pub fn peek_header(bytes: &[u8]) -> Result<Header> {
    if bytes.len() < FILE_HEADER_LEN + TAG_LEN
        || &bytes[0..4] != FILE_MAGIC
        || bytes[4] != FORMAT_VERSION
    {
        return Err(VaultError::Unreadable);
    }
    let take = |from: usize, len: usize| &bytes[from..from + len];
    let mut repo = [0u8; ID_LEN];
    repo.copy_from_slice(take(5, ID_LEN));
    let mut file = [0u8; ID_LEN];
    file.copy_from_slice(take(21, ID_LEN));
    let word = |from: usize| {
        u32::from_be_bytes([
            bytes[from],
            bytes[from + 1],
            bytes[from + 2],
            bytes[from + 3],
        ])
    };
    let mut created = [0u8; 8];
    created.copy_from_slice(take(41, 8));
    Ok(Header {
        repo_id: repo,
        file_id: file,
        version: word(37),
        created_at: u64::from_be_bytes(created),
        payload_len: word(49),
    })
}

pub(crate) fn file_key(
    master: &[u8; 32],
    salt: &[u8; SALT_LEN],
    repo: &RepoId,
    file: &FileId,
    version: u32,
) -> Zeroizing<[u8; 32]> {
    let mut info = Vec::with_capacity(DOMAIN_FILE_KEY.len() + 2 * ID_LEN + 4);
    info.extend_from_slice(DOMAIN_FILE_KEY);
    info.extend_from_slice(repo);
    info.extend_from_slice(file);
    info.extend_from_slice(&version.to_be_bytes());
    let mut key = Zeroizing::new([0u8; 32]);
    // 32 bytes is far below HKDF-SHA256's output limit, so `expand` cannot fail.
    let _ = Hkdf::<sha2_11::Sha256>::new(Some(salt), master).expand(&info, &mut *key);
    key
}

fn file_aad(header: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(DOMAIN_FILE_AAD.len() + header.len());
    aad.extend_from_slice(DOMAIN_FILE_AAD);
    aad.extend_from_slice(header);
    aad
}

/// Fresh random bytes from the OS.
pub(crate) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|_| VaultError::KeyStore("no random bytes".into()))?;
    Ok(out)
}

/// Encrypts `payload` as version `version` of `file` in `repo`, with a fresh
/// salt and nonce.
pub fn seal_file(
    master: &[u8; 32],
    repo: &RepoId,
    file: &FileId,
    version: u32,
    created_at: u64,
    payload: &Payload,
) -> Result<Vec<u8>> {
    seal_file_with(
        master,
        repo,
        file,
        version,
        created_at,
        payload,
        random::<SALT_LEN>()?,
        random::<NONCE_LEN>()?,
    )
}

/// [`seal_file`] with the salt and nonce supplied. The only production caller
/// is [`seal_file`]; a known-answer test is the other, which is the point of the
/// split.
#[allow(clippy::too_many_arguments)]
pub(crate) fn seal_file_with(
    master: &[u8; 32],
    repo: &RepoId,
    file: &FileId,
    version: u32,
    created_at: u64,
    payload: &Payload,
    salt: [u8; SALT_LEN],
    nonce: [u8; NONCE_LEN],
) -> Result<Vec<u8>> {
    let plain = payload.encode()?;
    let payload_len = u32::try_from(plain.len()).map_err(|_| VaultError::TooLarge)?;
    let mut out = Vec::with_capacity(FILE_HEADER_LEN + plain.len() + TAG_LEN);
    out.extend_from_slice(FILE_MAGIC);
    out.push(FORMAT_VERSION);
    out.extend_from_slice(repo);
    out.extend_from_slice(file);
    out.extend_from_slice(&version.to_be_bytes());
    out.extend_from_slice(&created_at.to_be_bytes());
    out.extend_from_slice(&payload_len.to_be_bytes());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    debug_assert_eq!(out.len(), FILE_HEADER_LEN);
    let key = file_key(master, &salt, repo, file, version);
    let mut buffer = Zeroizing::new(plain.to_vec());
    ChaCha20Poly1305::new(&Key::from(*key))
        .encrypt_in_place(&Nonce::from(nonce), &file_aad(&out), &mut *buffer)
        .map_err(|_| VaultError::Unreadable)?;
    out.extend_from_slice(&buffer);
    Ok(out)
}

/// Opens `bytes` as version `version` of `file` in `repo`. Every failure,
/// whatever its cause, is [`VaultError::Unreadable`].
pub fn open_file(
    master: &[u8; 32],
    repo: &RepoId,
    file: &FileId,
    version: u32,
    bytes: &[u8],
) -> Result<(Header, Payload)> {
    let header = peek_header(bytes)?;
    if header.repo_id != *repo
        || header.file_id != *file
        || header.version != version
        || usize::try_from(header.payload_len).ok()
            != bytes.len().checked_sub(FILE_HEADER_LEN + TAG_LEN)
    {
        return Err(VaultError::Unreadable);
    }
    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(&bytes[53..53 + SALT_LEN]);
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&bytes[85..85 + NONCE_LEN]);
    let key = file_key(master, &salt, repo, file, version);
    let mut buffer = Zeroizing::new(bytes[FILE_HEADER_LEN..].to_vec());
    ChaCha20Poly1305::new(&Key::from(*key))
        .decrypt_in_place(
            &Nonce::from(nonce),
            &file_aad(&bytes[..FILE_HEADER_LEN]),
            &mut *buffer,
        )
        .map_err(|_| VaultError::Unreadable)?;
    Ok((header, Payload::decode(&buffer)?))
}

/// The key that wraps the vault key: `HKDF-SHA256` over the ECDH `shared`
/// secret, salted with a hash that binds both public keys, so the same shared
/// secret under other keys is another wrapping key.
pub(crate) fn master_wrap_key(
    shared: &[u8; 32],
    enclave_public: &[u8; PUBLIC_LEN],
    ephemeral_public: &[u8; PUBLIC_LEN],
) -> Zeroizing<[u8; 32]> {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_MASTER_SALT);
    hasher.update(enclave_public);
    hasher.update(ephemeral_public);
    let salt = hasher.finalize();
    let mut key = Zeroizing::new([0u8; 32]);
    // 32 bytes is far below HKDF-SHA256's output limit, so `expand` cannot fail.
    let _ = Hkdf::<sha2_11::Sha256>::new(Some(&salt), shared).expand(DOMAIN_MASTER_KEY, &mut *key);
    key
}

fn master_aad(header: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(DOMAIN_MASTER_AAD.len() + header.len());
    aad.extend_from_slice(DOMAIN_MASTER_AAD);
    aad.extend_from_slice(header);
    aad
}

/// A parsed `master.gpk`: every field bounded and checked, nothing authenticated
/// yet ([`unwrap_master`] does that).
pub struct MasterWrap {
    /// The enclave key blob, to hand to the enclave.
    pub blob: Vec<u8>,
    pub enclave_public: [u8; PUBLIC_LEN],
    pub ephemeral_public: [u8; PUBLIC_LEN],
    nonce: [u8; NONCE_LEN],
    /// Every byte before the ciphertext: the AAD's body.
    header: Vec<u8>,
    sealed: [u8; MASTER_SEALED_LEN],
}

/// Reads `bytes` as a `master.gpk`. A version-1 file is
/// [`VaultError::EarlierFormat`]; any other shape problem (magic, version,
/// length, a public key that is not an uncompressed point) is
/// [`VaultError::Unreadable`]. Lengths are checked before any slice is taken.
pub fn parse_master(bytes: &[u8]) -> Result<MasterWrap> {
    if bytes.len() < MASTER_PREFIX_LEN || &bytes[0..4] != MASTER_MAGIC {
        return Err(VaultError::Unreadable);
    }
    if bytes[4] == EARLIER_MASTER_VERSION {
        return Err(VaultError::EarlierFormat);
    }
    if bytes[4] != MASTER_VERSION || bytes.len() > MAX_MASTER_FILE_LEN {
        return Err(VaultError::Unreadable);
    }
    let blob_len = usize::from(u16::from_be_bytes([bytes[5], bytes[6]]));
    if blob_len == 0 || blob_len > MAX_ENCLAVE_BLOB {
        return Err(VaultError::Unreadable);
    }
    let header_len = MASTER_PREFIX_LEN + blob_len + MASTER_AFTER_BLOB_LEN;
    if bytes.len() != header_len + MASTER_SEALED_LEN {
        return Err(VaultError::Unreadable);
    }
    let blob_end = MASTER_PREFIX_LEN + blob_len;
    let mut enclave_public = [0u8; PUBLIC_LEN];
    enclave_public.copy_from_slice(&bytes[blob_end..blob_end + PUBLIC_LEN]);
    let mut ephemeral_public = [0u8; PUBLIC_LEN];
    ephemeral_public.copy_from_slice(&bytes[blob_end + PUBLIC_LEN..blob_end + 2 * PUBLIC_LEN]);
    if enclave_public[0] != 0x04 || ephemeral_public[0] != 0x04 {
        return Err(VaultError::Unreadable);
    }
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&bytes[blob_end + 2 * PUBLIC_LEN..header_len]);
    let mut sealed = [0u8; MASTER_SEALED_LEN];
    sealed.copy_from_slice(&bytes[header_len..]);
    Ok(MasterWrap {
        blob: bytes[MASTER_PREFIX_LEN..blob_end].to_vec(),
        enclave_public,
        ephemeral_public,
        nonce,
        header: bytes[..header_len].to_vec(),
        sealed,
    })
}

/// Encrypts the vault key under the wrapping key derived from `shared`, with a
/// fresh nonce, as a version-2 `master.gpk`.
pub fn wrap_master(
    blob: &[u8],
    enclave_public: &[u8; PUBLIC_LEN],
    ephemeral_public: &[u8; PUBLIC_LEN],
    shared: &[u8; 32],
    master: &[u8; 32],
) -> Result<Vec<u8>> {
    wrap_master_with(
        blob,
        enclave_public,
        ephemeral_public,
        shared,
        master,
        random::<NONCE_LEN>()?,
    )
}

pub(crate) fn wrap_master_with(
    blob: &[u8],
    enclave_public: &[u8; PUBLIC_LEN],
    ephemeral_public: &[u8; PUBLIC_LEN],
    shared: &[u8; 32],
    master: &[u8; 32],
    nonce: [u8; NONCE_LEN],
) -> Result<Vec<u8>> {
    let blob_len = u16::try_from(blob.len())
        .ok()
        .filter(|len| *len != 0 && usize::from(*len) <= MAX_ENCLAVE_BLOB)
        .ok_or(VaultError::Unreadable)?;
    let mut out = Vec::with_capacity(MAX_MASTER_FILE_LEN);
    out.extend_from_slice(MASTER_MAGIC);
    out.push(MASTER_VERSION);
    out.extend_from_slice(&blob_len.to_be_bytes());
    out.extend_from_slice(blob);
    out.extend_from_slice(enclave_public);
    out.extend_from_slice(ephemeral_public);
    out.extend_from_slice(&nonce);
    let key = master_wrap_key(shared, enclave_public, ephemeral_public);
    let mut buffer = Zeroizing::new(master.to_vec());
    ChaCha20Poly1305::new(&Key::from(*key))
        .encrypt_in_place(&Nonce::from(nonce), &master_aad(&out), &mut *buffer)
        .map_err(|_| VaultError::Unreadable)?;
    out.extend_from_slice(&buffer);
    Ok(out)
}

/// Opens the master wrap with the enclave's `shared` secret. A wrong secret and
/// a damaged file are the same refusal.
pub fn unwrap_master(wrap: &MasterWrap, shared: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>> {
    let key = master_wrap_key(shared, &wrap.enclave_public, &wrap.ephemeral_public);
    let mut buffer = Zeroizing::new(wrap.sealed.to_vec());
    ChaCha20Poly1305::new(&Key::from(*key))
        .decrypt_in_place(
            &Nonce::from(wrap.nonce),
            &master_aad(&wrap.header),
            &mut *buffer,
        )
        .map_err(|_| VaultError::Unreadable)?;
    let mut master = Zeroizing::new([0u8; 32]);
    if buffer.len() != 32 {
        return Err(VaultError::Unreadable);
    }
    master.copy_from_slice(&buffer);
    Ok(master)
}

fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push(char::from(DIGITS[usize::from(b >> 4)]));
        out.push(char::from(DIGITS[usize::from(b & 0x0f)]));
    }
    out
}

fn hex_decode<const N: usize>(text: &str) -> Option<[u8; N]> {
    let raw = text.as_bytes();
    if raw.len() != N * 2 {
        return None;
    }
    let nibble = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let mut out = [0u8; N];
    for (slot, pair) in out.iter_mut().zip(raw.as_chunks::<2>().0) {
        *slot = nibble(pair[0])? << 4 | nibble(pair[1])?;
    }
    Some(out)
}

/// Lowercase hex, for file and slot directory names.
pub fn hex(bytes: &[u8]) -> String {
    hex_encode(bytes)
}

/// Parses `hex` into a 16-byte id (lowercase or uppercase).
pub fn parse_id(text: &str) -> Option<[u8; ID_LEN]> {
    hex_decode::<ID_LEN>(text)
}

/// SHA-256 lowercase hex digest of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    hex_encode(&digest)
}

/// Decodes an even-length hex string (bounded by `max_bytes`) into raw bytes.
pub fn decode_hex_bounded(text: &str, max_bytes: usize) -> Option<Vec<u8>> {
    let trimmed = text.trim();
    if trimmed.is_empty() || !trimmed.len().is_multiple_of(2) || trimmed.len() > max_bytes * 2 {
        return None;
    }
    let nibble = |c: u8| match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    };
    let raw = trimmed.as_bytes();
    let mut out = Vec::with_capacity(raw.len() / 2);
    for pair in raw.as_chunks::<2>().0 {
        out.push((nibble(pair[0])? << 4) | nibble(pair[1])?);
    }
    Some(out)
}

/// Parsed `GPVK` v3 OS-keyring master wrap (non-macOS only at runtime).
#[cfg(any(not(target_os = "macos"), test))]
pub struct MasterWrapV3 {
    pub flags: u8,
    pub key_id: String,
    pub salt: [u8; SALT_LEN],
    pub nonce: [u8; NONCE_LEN],
    header: Vec<u8>,
    sealed: [u8; MASTER_SEALED_LEN],
}

#[cfg(any(not(target_os = "macos"), test))]
pub(crate) fn master_v3_wrap_key(
    os_keyring_secret: &[u8; 32],
    salt: &[u8; SALT_LEN],
) -> Zeroizing<[u8; 32]> {
    let mut key = Zeroizing::new([0u8; 32]);
    let _ = Hkdf::<sha2_11::Sha256>::new(Some(salt), os_keyring_secret)
        .expand(DOMAIN_MASTER_V3_KEY, &mut *key);
    key
}

#[cfg(any(not(target_os = "macos"), test))]
fn master_v3_aad(header: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(DOMAIN_MASTER_V3_AAD.len() + header.len());
    aad.extend_from_slice(DOMAIN_MASTER_V3_AAD);
    aad.extend_from_slice(header);
    aad
}

#[cfg(any(not(target_os = "macos"), test))]
pub fn wrap_master_v3(
    key_id: &str,
    os_keyring_secret: &[u8; 32],
    master: &[u8; 32],
) -> Result<Vec<u8>> {
    wrap_master_v3_with(
        key_id,
        os_keyring_secret,
        master,
        random::<SALT_LEN>()?,
        random::<NONCE_LEN>()?,
    )
}

#[cfg(any(not(target_os = "macos"), test))]
pub(crate) fn wrap_master_v3_with(
    key_id: &str,
    os_keyring_secret: &[u8; 32],
    master: &[u8; 32],
    salt: [u8; SALT_LEN],
    nonce: [u8; NONCE_LEN],
) -> Result<Vec<u8>> {
    if key_id.is_empty()
        || key_id.len() > MAX_V3_KEY_ID_LEN
        || key_id.bytes().any(|b| b.is_ascii_control())
    {
        return Err(VaultError::Unreadable);
    }
    let key_id_len = u8::try_from(key_id.len()).map_err(|_| VaultError::Unreadable)?;
    let header_len = 7 + key_id.len() + SALT_LEN + NONCE_LEN;
    let mut out = Vec::with_capacity(header_len + MASTER_SEALED_LEN);
    out.extend_from_slice(MASTER_MAGIC);
    out.push(MASTER_V3_VERSION);
    out.push(0); // flags
    out.push(key_id_len);
    out.extend_from_slice(key_id.as_bytes());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    let key = master_v3_wrap_key(os_keyring_secret, &salt);
    let mut buffer = Zeroizing::new(master.to_vec());
    ChaCha20Poly1305::new(&Key::from(*key))
        .encrypt_in_place(&Nonce::from(nonce), &master_v3_aad(&out), &mut *buffer)
        .map_err(|_| VaultError::Unreadable)?;
    out.extend_from_slice(&buffer);
    Ok(out)
}

#[cfg(any(not(target_os = "macos"), test))]
pub fn parse_master_v3(bytes: &[u8]) -> Result<MasterWrapV3> {
    if bytes.len() < 7 + SALT_LEN + NONCE_LEN + MASTER_SEALED_LEN || &bytes[0..4] != MASTER_MAGIC {
        return Err(VaultError::Unreadable);
    }
    if bytes[4] == EARLIER_MASTER_VERSION {
        return Err(VaultError::EarlierFormat);
    }
    if bytes[4] != MASTER_V3_VERSION || bytes[5] != 0 {
        return Err(VaultError::Unreadable);
    }
    let key_id_len = usize::from(bytes[6]);
    if key_id_len == 0 || key_id_len > MAX_V3_KEY_ID_LEN {
        return Err(VaultError::Unreadable);
    }
    let header_len = 7 + key_id_len + SALT_LEN + NONCE_LEN;
    if bytes.len() != header_len + MASTER_SEALED_LEN {
        return Err(VaultError::Unreadable);
    }
    let key_id = std::str::from_utf8(&bytes[7..7 + key_id_len])
        .map_err(|_| VaultError::Unreadable)?
        .to_string();
    let salt_start = 7 + key_id_len;
    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(&bytes[salt_start..salt_start + SALT_LEN]);
    let nonce_start = salt_start + SALT_LEN;
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&bytes[nonce_start..nonce_start + NONCE_LEN]);
    let mut sealed = [0u8; MASTER_SEALED_LEN];
    sealed.copy_from_slice(&bytes[header_len..]);
    Ok(MasterWrapV3 {
        flags: bytes[5],
        key_id,
        salt,
        nonce,
        header: bytes[..header_len].to_vec(),
        sealed,
    })
}

#[cfg(any(not(target_os = "macos"), test))]
pub fn unwrap_master_v3(
    wrap: &MasterWrapV3,
    os_keyring_secret: &[u8; 32],
) -> Result<Zeroizing<[u8; 32]>> {
    let key = master_v3_wrap_key(os_keyring_secret, &wrap.salt);
    let mut buffer = Zeroizing::new(wrap.sealed.to_vec());
    ChaCha20Poly1305::new(&Key::from(*key))
        .decrypt_in_place(
            &Nonce::from(wrap.nonce),
            &master_v3_aad(&wrap.header),
            &mut *buffer,
        )
        .map_err(|_| VaultError::Unreadable)?;
    let mut master = Zeroizing::new([0u8; 32]);
    if buffer.len() != 32 {
        return Err(VaultError::Unreadable);
    }
    master.copy_from_slice(&buffer);
    Ok(master)
}

/// Argon2id cost parameters for `GPVK` v4 passphrase wrapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Argon2Params {
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

impl Argon2Params {
    /// Production OWASP Argon2id parameters: 64 MiB memory, 3 iterations, 1 lane.
    pub const DEFAULT: Self = Self {
        m_cost_kib: 65_536,
        t_cost: 3,
        p_cost: 1,
    };

    /// Lightweight parameters for fast unit tests only.
    #[cfg(test)]
    pub const FAST_TEST: Self = Self {
        m_cost_kib: 64,
        t_cost: 1,
        p_cost: 1,
    };

    fn validate(self) -> Result<argon2::Params> {
        if self.m_cost_kib < MIN_ARGON2_M_COST_KIB
            || self.m_cost_kib > MAX_ARGON2_M_COST_KIB
            || self.t_cost == 0
            || self.t_cost > MAX_ARGON2_T_COST
            || self.p_cost == 0
            || self.p_cost > MAX_ARGON2_P_COST
        {
            return Err(VaultError::Unreadable);
        }
        argon2::Params::new(self.m_cost_kib, self.t_cost, self.p_cost, Some(32))
            .map_err(|_| VaultError::Unreadable)
    }
}

/// Parsed `GPVK` v4 Argon2id passphrase-wrapped master key.
pub struct MasterWrapV4 {
    pub flags: u8,
    pub params: Argon2Params,
    pub salt: [u8; SALT_LEN],
    pub nonce: [u8; NONCE_LEN],
    header: [u8; MASTER_V4_HEADER_LEN],
    sealed: [u8; MASTER_SEALED_LEN],
}

pub(crate) fn master_v4_wrap_key(
    passphrase: &[u8],
    salt: &[u8; SALT_LEN],
    params: Argon2Params,
) -> Result<Zeroizing<[u8; 32]>> {
    let a2_params = params.validate()?;
    let a2 = argon2::Argon2::new(
        argon2::Algorithm::Argon2id,
        argon2::Version::V0x13,
        a2_params,
    );
    let mut key = Zeroizing::new([0u8; 32]);
    a2.hash_password_into(passphrase, salt, &mut *key)
        .map_err(|_| VaultError::Unreadable)?;
    Ok(key)
}

fn master_v4_aad(header: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(DOMAIN_MASTER_V4_AAD.len() + header.len());
    aad.extend_from_slice(DOMAIN_MASTER_V4_AAD);
    aad.extend_from_slice(header);
    aad
}

/// Encrypts `master` under an Argon2id-derived key from `passphrase` with a
/// fresh 32-byte salt and 12-byte nonce, producing a `GPVK` v4 `master.gpk`.
pub fn wrap_master_v4(
    passphrase: &[u8],
    master: &[u8; 32],
    params: Argon2Params,
) -> Result<Vec<u8>> {
    wrap_master_v4_with(
        passphrase,
        master,
        params,
        random::<SALT_LEN>()?,
        random::<NONCE_LEN>()?,
    )
}

pub(crate) fn wrap_master_v4_with(
    passphrase: &[u8],
    master: &[u8; 32],
    params: Argon2Params,
    salt: [u8; SALT_LEN],
    nonce: [u8; NONCE_LEN],
) -> Result<Vec<u8>> {
    if passphrase.is_empty() {
        return Err(VaultError::PresenceRefused);
    }
    let key = master_v4_wrap_key(passphrase, &salt, params)?;
    let mut out = Vec::with_capacity(MASTER_V4_FILE_LEN);
    out.extend_from_slice(MASTER_MAGIC);
    out.push(MASTER_V4_VERSION);
    out.push(0); // flags
    out.extend_from_slice(&params.m_cost_kib.to_be_bytes());
    out.extend_from_slice(&params.t_cost.to_be_bytes());
    out.extend_from_slice(&params.p_cost.to_be_bytes());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&nonce);
    debug_assert_eq!(out.len(), MASTER_V4_HEADER_LEN);
    let mut buffer = Zeroizing::new(master.to_vec());
    ChaCha20Poly1305::new(&Key::from(*key))
        .encrypt_in_place(&Nonce::from(nonce), &master_v4_aad(&out), &mut *buffer)
        .map_err(|_| VaultError::Unreadable)?;
    out.extend_from_slice(&buffer);
    Ok(out)
}

/// Parses `bytes` as a `GPVK` v4 Argon2id passphrase master wrap.
pub fn parse_master_v4(bytes: &[u8]) -> Result<MasterWrapV4> {
    if bytes.len() < 5 || &bytes[0..4] != MASTER_MAGIC {
        return Err(VaultError::Unreadable);
    }
    if bytes[4] == EARLIER_MASTER_VERSION {
        return Err(VaultError::EarlierFormat);
    }
    if bytes[4] != MASTER_V4_VERSION || bytes.len() != MASTER_V4_FILE_LEN || bytes[5] != 0 {
        return Err(VaultError::Unreadable);
    }
    let word = |from: usize| {
        u32::from_be_bytes([
            bytes[from],
            bytes[from + 1],
            bytes[from + 2],
            bytes[from + 3],
        ])
    };
    let params = Argon2Params {
        m_cost_kib: word(6),
        t_cost: word(10),
        p_cost: word(14),
    };
    let _ = params.validate()?;
    let mut salt = [0u8; SALT_LEN];
    salt.copy_from_slice(&bytes[18..18 + SALT_LEN]);
    let mut nonce = [0u8; NONCE_LEN];
    nonce.copy_from_slice(&bytes[50..50 + NONCE_LEN]);
    let mut header = [0u8; MASTER_V4_HEADER_LEN];
    header.copy_from_slice(&bytes[..MASTER_V4_HEADER_LEN]);
    let mut sealed = [0u8; MASTER_SEALED_LEN];
    sealed.copy_from_slice(&bytes[MASTER_V4_HEADER_LEN..]);
    Ok(MasterWrapV4 {
        flags: bytes[5],
        params,
        salt,
        nonce,
        header,
        sealed,
    })
}

/// Opens a `GPVK` v4 master wrap using `passphrase`.
pub fn unwrap_master_v4(wrap: &MasterWrapV4, passphrase: &[u8]) -> Result<Zeroizing<[u8; 32]>> {
    if passphrase.is_empty() {
        return Err(VaultError::PresenceRefused);
    }
    let key = master_v4_wrap_key(passphrase, &wrap.salt, wrap.params)?;
    let mut buffer = Zeroizing::new(wrap.sealed.to_vec());
    ChaCha20Poly1305::new(&Key::from(*key))
        .decrypt_in_place(
            &Nonce::from(wrap.nonce),
            &master_v4_aad(&wrap.header),
            &mut *buffer,
        )
        .map_err(|_| VaultError::Unreadable)?;
    let mut master = Zeroizing::new([0u8; 32]);
    if buffer.len() != 32 {
        return Err(VaultError::Unreadable);
    }
    master.copy_from_slice(&buffer);
    Ok(master)
}
