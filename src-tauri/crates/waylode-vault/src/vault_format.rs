//! Pure local-vault cryptography and binary wire formats:
//!
//! - `GPVF` v1: per-version encrypted secret files (HKDF-SHA256 + ChaCha20-Poly1305)
//! - `GPVK` v2: macOS Secure Enclave ECDH master-key wrap
//! - `GPVK` v3: cross-platform OS keychain master-key wrap (Linux Secret Service /
//!   Windows Credential Manager)
//!
//! Zero filesystem, keychain, UI, or network I/O.

use crate::error::{Result, VaultCryptoError};
use crate::MAX_FILE_BYTES;
use chacha20poly1305::{AeadInOut, ChaCha20Poly1305, Key, KeyInit, Nonce};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

pub const FILE_MAGIC: &[u8; 4] = b"GPVF";
pub const MASTER_MAGIC: &[u8; 4] = b"GPVK";
pub const FORMAT_VERSION: u8 = 1;

pub const ID_LEN: usize = 16;
pub const SALT_LEN: usize = 32;
pub const NONCE_LEN: usize = 12;
pub const TAG_LEN: usize = 16;
/// Bytes before the ciphertext in a `GPVF` v1 version file.
pub const FILE_HEADER_LEN: usize = 97;
/// `GPVK` v2 Secure Enclave master wrap version.
pub const MASTER_VERSION: u8 = 2;
/// Earlier `GPVK` v1 format refused with [`VaultCryptoError::EarlierFormat`].
pub const EARLIER_MASTER_VERSION: u8 = 1;
/// `GPVK` v3 cross-platform OS keychain master wrap version.
pub const MASTER_V3_VERSION: u8 = 3;
pub const MAX_V3_KEY_ID_LEN: usize = 128;
/// An X9.63 uncompressed P-256 public key.
pub const PUBLIC_LEN: usize = 65;
/// Maximum bytes for an enclave key blob in `master.gpk`.
pub const MAX_ENCLAVE_BLOB: usize = 1024;
/// Bytes before the enclave blob: magic (4), version (1), blob_len (2).
const MASTER_PREFIX_LEN: usize = 7;
/// Bytes after the blob and before ciphertext: both P-256 public keys + nonce.
const MASTER_AFTER_BLOB_LEN: usize = 2 * PUBLIC_LEN + NONCE_LEN;
/// Sealed 32-byte master key + 16-byte Poly1305 tag.
const MASTER_SEALED_LEN: usize = 32 + TAG_LEN;
/// Maximum byte length of a `GPVK` v2 `master.gpk`.
pub const MAX_MASTER_FILE_LEN: usize =
    MASTER_PREFIX_LEN + MAX_ENCLAVE_BLOB + MASTER_AFTER_BLOB_LEN + MASTER_SEALED_LEN;

/// Maximum UTF-8 byte length of a payload file name.
pub const MAX_NAME_BYTES: usize = 255;

const DOMAIN_REPO: &[u8] = b"gitpulse-vault/v1/repo\0";
const DOMAIN_FILE_KEY: &[u8] = b"gitpulse-vault/v1/file-key\0";
const DOMAIN_FILE_AAD: &[u8] = b"gitpulse-vault/v1/file-aad\0";
const DOMAIN_MASTER_SALT: &[u8] = b"gitpulse-vault/v2/master-salt\0";
const DOMAIN_MASTER_KEY: &[u8] = b"gitpulse-vault/v2/master-key\0";
const DOMAIN_MASTER_AAD: &[u8] = b"gitpulse-vault/v2/master-aad\0";
const DOMAIN_MASTER_V3_KEY: &[u8] = b"gitpulse-vault/v3/master-key\0";
const DOMAIN_MASTER_V3_AAD: &[u8] = b"gitpulse-vault/v3/master-aad\0";

/// A repository's slot ID derived from its anchor path.
pub type RepoId = [u8; ID_LEN];
/// A file's random ID inside a repository slot.
pub type FileId = [u8; ID_LEN];

/// Derives the 16-byte slot ID for a repository worktree-family anchor path.
pub fn repo_id(anchor: &str) -> RepoId {
    let mut hasher = Sha256::new();
    hasher.update(DOMAIN_REPO);
    hasher.update(anchor.as_bytes());
    let digest = hasher.finalize();
    let mut out = [0u8; ID_LEN];
    out.copy_from_slice(&digest[..ID_LEN]);
    out
}

/// How a vault file is delivered at launch.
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

/// Decrypted payload of one vault file version. Wiped on drop; `Debug` redacts content.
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
    /// Validates a vault file name (relative POSIX-style path with no `.`, `..`,
    /// backslashes, or control characters).
    pub fn check_name(name: &str) -> Result<()> {
        let bad = name.is_empty()
            || name.len() > MAX_NAME_BYTES
            || name
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
            || name.chars().any(|c| c == '\\' || c.is_control());
        if bad {
            Err(VaultCryptoError::InvalidInput("file name"))
        } else {
            Ok(())
        }
    }

    fn encode(&self) -> Result<Zeroizing<Vec<u8>>> {
        Self::check_name(&self.name)?;
        if self.content.len() > MAX_FILE_BYTES {
            return Err(VaultCryptoError::TooLarge("vault file"));
        }
        let name_len = u16::try_from(self.name.len()).map_err(|_| VaultCryptoError::Unreadable)?;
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
            .ok_or(VaultCryptoError::Unreadable)?;
        let name_len = bytes
            .get(1..3)
            .map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))
            .ok_or(VaultCryptoError::Unreadable)?;
        let name_end = 3usize
            .checked_add(name_len)
            .filter(|end| *end <= bytes.len())
            .ok_or(VaultCryptoError::Unreadable)?;
        let name = std::str::from_utf8(&bytes[3..name_end])
            .map_err(|_| VaultCryptoError::Unreadable)?
            .to_owned();
        Self::check_name(&name).map_err(|_| VaultCryptoError::Unreadable)?;
        Ok(Self {
            kind,
            name,
            content: Zeroizing::new(bytes[name_end..].to_vec()),
        })
    }
}

/// Public header fields of a `GPVF` v1 version file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub repo_id: RepoId,
    pub file_id: FileId,
    pub version: u32,
    pub created_at: u64,
    pub payload_len: u32,
}

/// Parses unauthenticated header fields of a `GPVF` v1 file.
pub fn peek_header(bytes: &[u8]) -> Result<Header> {
    if bytes.len() < FILE_HEADER_LEN + TAG_LEN
        || &bytes[0..4] != FILE_MAGIC
        || bytes[4] != FORMAT_VERSION
    {
        return Err(VaultCryptoError::Unreadable);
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

/// Derives the per-version AEAD key via HKDF-SHA256.
pub fn file_key(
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
    let _ = Hkdf::<Sha256>::new(Some(salt), master).expand(&info, &mut *key);
    key
}

fn file_aad(header: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(DOMAIN_FILE_AAD.len() + header.len());
    aad.extend_from_slice(DOMAIN_FILE_AAD);
    aad.extend_from_slice(header);
    aad
}

/// Fills an array with fresh OS CSPRNG bytes.
pub fn random<const N: usize>() -> Result<[u8; N]> {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).map_err(|_| VaultCryptoError::RandomUnavailable)?;
    Ok(out)
}

/// Encrypts `payload` into a `GPVF` v1 blob with a fresh salt and nonce.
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

/// Deterministic `GPVF` v1 sealing with explicit salt and nonce (for KATs).
#[allow(clippy::too_many_arguments)]
pub fn seal_file_with(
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
    let payload_len =
        u32::try_from(plain.len()).map_err(|_| VaultCryptoError::TooLarge("vault file"))?;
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
        .map_err(|_| VaultCryptoError::Unreadable)?;
    out.extend_from_slice(&buffer);
    Ok(out)
}

/// Authenticates and decrypts a `GPVF` v1 blob for `(repo, file, version)`.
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
        return Err(VaultCryptoError::Unreadable);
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
        .map_err(|_| VaultCryptoError::Unreadable)?;
    Ok((header, Payload::decode(&buffer)?))
}

/// Derives the `GPVK` v2 master wrapping key from ECDH `shared` + both P-256 public keys.
pub fn master_wrap_key(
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
    let _ = Hkdf::<Sha256>::new(Some(&salt), shared).expand(DOMAIN_MASTER_KEY, &mut *key);
    key
}

fn master_aad(header: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(DOMAIN_MASTER_AAD.len() + header.len());
    aad.extend_from_slice(DOMAIN_MASTER_AAD);
    aad.extend_from_slice(header);
    aad
}

/// Parsed `GPVK` v2 Secure Enclave master wrap.
pub struct MasterWrap {
    pub blob: Vec<u8>,
    pub enclave_public: [u8; PUBLIC_LEN],
    pub ephemeral_public: [u8; PUBLIC_LEN],
    nonce: [u8; NONCE_LEN],
    header: Vec<u8>,
    sealed: [u8; MASTER_SEALED_LEN],
}

/// Parses a `GPVK` v2 `master.gpk` file.
pub fn parse_master(bytes: &[u8]) -> Result<MasterWrap> {
    if bytes.len() < MASTER_PREFIX_LEN || &bytes[0..4] != MASTER_MAGIC {
        return Err(VaultCryptoError::Unreadable);
    }
    if bytes[4] == EARLIER_MASTER_VERSION {
        return Err(VaultCryptoError::EarlierFormat);
    }
    if bytes[4] != MASTER_VERSION || bytes.len() > MAX_MASTER_FILE_LEN {
        return Err(VaultCryptoError::Unreadable);
    }
    let blob_len = usize::from(u16::from_be_bytes([bytes[5], bytes[6]]));
    if blob_len == 0 || blob_len > MAX_ENCLAVE_BLOB {
        return Err(VaultCryptoError::Unreadable);
    }
    let header_len = MASTER_PREFIX_LEN + blob_len + MASTER_AFTER_BLOB_LEN;
    if bytes.len() != header_len + MASTER_SEALED_LEN {
        return Err(VaultCryptoError::Unreadable);
    }
    let blob_end = MASTER_PREFIX_LEN + blob_len;
    let mut enclave_public = [0u8; PUBLIC_LEN];
    enclave_public.copy_from_slice(&bytes[blob_end..blob_end + PUBLIC_LEN]);
    let mut ephemeral_public = [0u8; PUBLIC_LEN];
    ephemeral_public.copy_from_slice(&bytes[blob_end + PUBLIC_LEN..blob_end + 2 * PUBLIC_LEN]);
    if enclave_public[0] != 0x04 || ephemeral_public[0] != 0x04 {
        return Err(VaultCryptoError::Unreadable);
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

/// Seals a 32-byte vault master key into `GPVK` v2 format with a fresh nonce.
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

/// Deterministic `GPVK` v2 master wrap with explicit nonce (for KATs).
pub fn wrap_master_with(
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
        .ok_or(VaultCryptoError::Unreadable)?;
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
        .map_err(|_| VaultCryptoError::Unreadable)?;
    out.extend_from_slice(&buffer);
    Ok(out)
}

/// Unwraps a parsed `GPVK` v2 master file using the enclave's ECDH `shared` secret.
pub fn unwrap_master(wrap: &MasterWrap, shared: &[u8; 32]) -> Result<Zeroizing<[u8; 32]>> {
    let key = master_wrap_key(shared, &wrap.enclave_public, &wrap.ephemeral_public);
    let mut buffer = Zeroizing::new(wrap.sealed.to_vec());
    ChaCha20Poly1305::new(&Key::from(*key))
        .decrypt_in_place(
            &Nonce::from(wrap.nonce),
            &master_aad(&wrap.header),
            &mut *buffer,
        )
        .map_err(|_| VaultCryptoError::Unreadable)?;
    let mut master = Zeroizing::new([0u8; 32]);
    if buffer.len() != 32 {
        return Err(VaultCryptoError::Unreadable);
    }
    master.copy_from_slice(&buffer);
    Ok(master)
}

/// Parsed `GPVK` v3 OS-keychain master wrap (Linux Secret Service / Windows Credential Manager).
pub struct MasterWrapV3 {
    pub flags: u8,
    pub key_id: String,
    pub salt: [u8; SALT_LEN],
    pub nonce: [u8; NONCE_LEN],
    header: Vec<u8>,
    sealed: [u8; MASTER_SEALED_LEN],
}

/// Derives the `GPVK` v3 master wrapping key from the 32-byte OS keychain secret + salt.
pub fn master_v3_wrap_key(
    os_keyring_secret: &[u8; 32],
    salt: &[u8; SALT_LEN],
) -> Zeroizing<[u8; 32]> {
    let mut key = Zeroizing::new([0u8; 32]);
    let _ =
        Hkdf::<Sha256>::new(Some(salt), os_keyring_secret).expand(DOMAIN_MASTER_V3_KEY, &mut *key);
    key
}

fn master_v3_aad(header: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(DOMAIN_MASTER_V3_AAD.len() + header.len());
    aad.extend_from_slice(DOMAIN_MASTER_V3_AAD);
    aad.extend_from_slice(header);
    aad
}

/// Seals a 32-byte master key into `GPVK` v3 format with fresh salt and nonce.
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

/// Deterministic `GPVK` v3 master wrap with explicit salt and nonce (for KATs).
pub fn wrap_master_v3_with(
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
        return Err(VaultCryptoError::Unreadable);
    }
    let key_id_len = u8::try_from(key_id.len()).map_err(|_| VaultCryptoError::Unreadable)?;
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
        .map_err(|_| VaultCryptoError::Unreadable)?;
    out.extend_from_slice(&buffer);
    Ok(out)
}

/// Parses a `GPVK` v3 `master.gpk` file.
pub fn parse_master_v3(bytes: &[u8]) -> Result<MasterWrapV3> {
    if bytes.len() < 7 + SALT_LEN + NONCE_LEN + MASTER_SEALED_LEN || &bytes[0..4] != MASTER_MAGIC {
        return Err(VaultCryptoError::Unreadable);
    }
    if bytes[4] == EARLIER_MASTER_VERSION {
        return Err(VaultCryptoError::EarlierFormat);
    }
    if bytes[4] != MASTER_V3_VERSION || bytes[5] != 0 {
        return Err(VaultCryptoError::Unreadable);
    }
    let key_id_len = usize::from(bytes[6]);
    if key_id_len == 0 || key_id_len > MAX_V3_KEY_ID_LEN {
        return Err(VaultCryptoError::Unreadable);
    }
    let header_len = 7 + key_id_len + SALT_LEN + NONCE_LEN;
    if bytes.len() != header_len + MASTER_SEALED_LEN {
        return Err(VaultCryptoError::Unreadable);
    }
    let key_id = std::str::from_utf8(&bytes[7..7 + key_id_len])
        .map_err(|_| VaultCryptoError::Unreadable)?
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

/// Unwraps a parsed `GPVK` v3 master file using the 32-byte OS keychain secret.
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
        .map_err(|_| VaultCryptoError::Unreadable)?;
    let mut master = Zeroizing::new([0u8; 32]);
    if buffer.len() != 32 {
        return Err(VaultCryptoError::Unreadable);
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
    for (slot, pair) in out.iter_mut().zip(raw.chunks_exact(2)) {
        *slot = nibble(pair[0])? << 4 | nibble(pair[1])?;
    }
    Some(out)
}

/// Lowercase hex encoding.
pub fn hex(bytes: &[u8]) -> String {
    hex_encode(bytes)
}

/// Parses a 16-byte hex ID.
pub fn parse_id(text: &str) -> Option<[u8; ID_LEN]> {
    hex_decode::<ID_LEN>(text)
}

/// SHA-256 lowercase hex digest.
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
    for pair in raw.chunks_exact(2) {
        out.push((nibble(pair[0])? << 4) | nibble(pair[1])?);
    }
    Some(out)
}
