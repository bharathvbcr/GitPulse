// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Transcript segments, encrypted at rest.
//!
//! ```text
//! segment = header frame*
//! header  = MAGIC (8) || salt (16, random per segment)
//! frame   = ciphertext length (u32 LE) || ChaCha20-Poly1305 ciphertext and tag
//! ```
//!
//! The segment's key is HKDF-SHA256 of the host's transcript key with the
//! segment's salt, so no two segments share a (key, nonce) pair. A frame's nonce
//! is its index in the segment and the header is the associated data: a frame
//! moved, repeated, dropped from the middle or taken from another segment does
//! not authenticate, and a reader returns no bytes from it.
//!
//! Not told from a crash: a segment that stops early, whether whole frames were
//! cut off its end or the last one's length was raised past it. The reader says
//! which bytes it could not use, and the end marker of a closed session is inside
//! the encrypted stream, so a finished segment that stops early is reported.
//!
//! What is sealed here has been through the stream redactor: encryption comes
//! after redaction, never instead of it.

use crate::secitem::GenericPasswords;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, KeyInit, Nonce};
use hkdf::Hkdf;
use sha2_011::Sha256;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};
use waylode_protocol::canonical::{hex_decode, hex_encode};
use zeroize::Zeroizing;

/// First bytes of an encrypted segment. A segment that does not start with them
/// was written by a host that did not encrypt, and is read as it is.
pub(super) const MAGIC: &[u8; 8] = b"WLDTLOG1";
const SALT_LEN: usize = 16;
const HEADER_LEN: usize = MAGIC.len() + SALT_LEN;
const TAG_LEN: usize = 16;
/// Most plaintext bytes in one frame.
const FRAME_PLAIN_MAX: usize = 64 * 1024;
/// What a frame takes on disk beyond its output.
const FRAME_OVERHEAD: u64 = 4 + TAG_LEN as u64;
const KEY_INFO: &[u8] = b"waylode terminal transcript segment key v1";

/// 32 random bytes, wiped on drop, never printed.
#[derive(Clone, PartialEq)]
pub(super) struct TranscriptKey(Zeroizing<[u8; 32]>);

impl TranscriptKey {
    pub(super) fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(Zeroizing::new(bytes))
    }

    fn generate() -> Result<Self, String> {
        let mut bytes = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *bytes)
            .map_err(|e| format!("the system's random source failed: {e}"))?;
        Ok(Self(bytes))
    }

    fn from_hex(text: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(text).ok()?;
        hex_decode::<32>(text.trim()).ok().map(Self::from_bytes)
    }

    fn to_hex(&self) -> Zeroizing<String> {
        Zeroizing::new(hex_encode(&self.0[..]))
    }

    fn segment_cipher(&self, salt: &[u8]) -> Result<ChaCha20Poly1305, String> {
        let mut okm = Zeroizing::new([0u8; 32]);
        Hkdf::<Sha256>::new(Some(salt), &self.0[..])
            .expand(KEY_INFO, &mut okm[..])
            .map_err(|e| format!("a transcript segment's key could not be derived: {e}"))?;
        Ok(ChaCha20Poly1305::new(&Key::from(*okm)))
    }
}

impl std::fmt::Debug for TranscriptKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("TranscriptKey(..)")
    }
}

/// The keys a host has: one it writes under, and every one it can read with.
/// A host that could not reach the keychain once wrote under the key file's, so
/// both are tried.
#[derive(Debug)]
pub(super) struct Keys {
    write: TranscriptKey,
    also: Option<TranscriptKey>,
    /// A place that has, or may have, a key this host could not read.
    missing: Option<String>,
    /// That place may give it later: a keychain that was locked, or slow.
    retry: bool,
}

fn nonce(index: u64) -> Nonce {
    let mut bytes = [0u8; 12];
    bytes[4..].copy_from_slice(&index.to_be_bytes());
    Nonce::from(bytes)
}

/// Writes one encrypted segment, a frame at a time.
pub(super) struct SealedWriter {
    file: File,
    cipher: ChaCha20Poly1305,
    header: [u8; HEADER_LEN],
    index: u64,
    /// The file's size, which is where its last whole frame ends.
    len: u64,
    /// A write failed: nothing may follow a frame that is not whole.
    broken: bool,
}

impl SealedWriter {
    /// Starts a segment in `file`, which must be empty and opened to append.
    pub(super) fn start(mut file: File, keys: &Keys) -> io::Result<Self> {
        if file.metadata()?.len() != 0 {
            return Err(io::Error::other(
                "the segment already holds data, which an encrypted segment does not extend",
            ));
        }
        let mut header = [0u8; HEADER_LEN];
        header[..MAGIC.len()].copy_from_slice(MAGIC);
        getrandom::fill(&mut header[MAGIC.len()..]).map_err(|e| io::Error::other(e.to_string()))?;
        let cipher = keys
            .write
            .segment_cipher(&header[MAGIC.len()..])
            .map_err(io::Error::other)?;
        file.write_all(&header)?;
        Ok(Self {
            file,
            cipher,
            header,
            index: 0,
            len: HEADER_LEN as u64,
            broken: false,
        })
    }

    /// Most bytes of output the next frame may hold with the file kept to
    /// `limit` bytes.
    pub(super) fn room(&self, limit: u64) -> usize {
        let room = limit.saturating_sub(self.len + FRAME_OVERHEAD);
        usize::try_from(room).map_or(FRAME_PLAIN_MAX, |room| room.min(FRAME_PLAIN_MAX))
    }

    /// Seals `output`, which is not empty and fits in [`Self::room`], as one
    /// frame.
    pub(super) fn append(&mut self, output: &[u8]) -> io::Result<()> {
        if self.broken {
            return Err(io::Error::other("an earlier write to this segment failed"));
        }
        let payload = Payload {
            msg: output,
            aad: &self.header,
        };
        let ciphertext = self
            .cipher
            .encrypt(&nonce(self.index), payload)
            .map_err(|_| io::Error::other("a transcript frame could not be encrypted"))?;
        let mut frame = Vec::with_capacity(4 + ciphertext.len());
        frame.extend_from_slice(&(ciphertext.len() as u32).to_le_bytes());
        frame.extend_from_slice(&ciphertext);
        // Its nonce is used up even if the write fails.
        self.index += 1;
        if let Err(error) = self.file.write_all(&frame) {
            self.broken = true;
            // Leave no partial frame, so what came before it still reads.
            let _ = self.file.set_len(self.len);
            return Err(error);
        }
        self.len += frame.len() as u64;
        Ok(())
    }

    pub(super) fn sync(&self) -> io::Result<()> {
        self.file.sync_data()
    }
}

/// The output in an encrypted segment.
#[derive(Debug, PartialEq)]
pub(super) struct Opened {
    pub output: Vec<u8>,
    /// Every byte of the file was used. Otherwise it stops inside a frame.
    pub whole: bool,
}

#[derive(Debug)]
pub(super) enum Refused {
    /// No key this host has opens the first frame.
    UnknownKey(String),
    /// Something in it is not what a host wrote.
    Changed(String),
}

impl Refused {
    pub(super) fn why(self) -> String {
        match self {
            Self::UnknownKey(why) | Self::Changed(why) => why,
        }
    }
}

/// The output in an encrypted segment, given its whole file. A frame that does
/// not authenticate, or a length that cannot be one, is an error. A frame cut off
/// by the end of the file is not: it is a write in progress, a crash, or a length
/// that was changed. It is left out, and [`Opened::whole`] says so.
pub(super) fn open_segment(bytes: &[u8], keys: &Keys) -> Result<Opened, Refused> {
    let Some((header, mut rest)) = bytes.split_at_checked(HEADER_LEN) else {
        return Ok(Opened {
            output: Vec::new(),
            whole: false,
        });
    };
    let salt = &header[MAGIC.len()..];
    let mut candidates = std::iter::once(&keys.write).chain(&keys.also);
    let mut cipher = None;
    let mut plain = Vec::with_capacity(bytes.len());
    let mut index = 0u64;
    while let Some((prefix, after)) = rest.split_first_chunk::<4>() {
        let length = u32::from_le_bytes(*prefix) as usize;
        if !(TAG_LEN + 1..=FRAME_PLAIN_MAX + TAG_LEN).contains(&length) {
            return Err(Refused::Changed(format!(
                "the file was changed: frame {index} has an impossible length ({length})"
            )));
        }
        let Some((ciphertext, after)) = after.split_at_checked(length) else {
            break;
        };
        let open = |cipher: &ChaCha20Poly1305| {
            let payload = Payload {
                msg: ciphertext,
                aad: header,
            };
            cipher.decrypt(&nonce(index), payload).ok()
        };
        let frame = match &cipher {
            Some(cipher) => open(cipher),
            // The first frame says which key wrote the segment.
            None => loop {
                let Some(key) = candidates.next() else {
                    break None;
                };
                let candidate = key.segment_cipher(salt).map_err(Refused::Changed)?;
                if let Some(frame) = open(&candidate) {
                    cipher = Some(candidate);
                    break Some(frame);
                }
            },
        };
        let Some(frame) = frame else {
            return Err(match (&cipher, &keys.missing) {
                (Some(_), _) => Refused::Changed(format!(
                    "the file was changed: frame {index} is not authentic"
                )),
                (None, None) => Refused::UnknownKey(
                    "it was written with a key this host does not have, or the file was changed"
                        .to_owned(),
                ),
                (None, Some(missing)) => Refused::UnknownKey(format!(
                    "it was written with a key this host does not have, or the file was changed ({missing})"
                )),
            });
        };
        plain.extend_from_slice(&frame);
        rest = after;
        index += 1;
    }
    Ok(Opened {
        output: plain,
        whole: rest.is_empty(),
    })
}

// -- where the key is kept ----------------------------------------------------

/// Where the key is kept when it is not in the keychain: beside `transcripts/`,
/// not in it, so retention never deletes it and a copy of the transcripts does
/// not carry it.
pub(super) const KEY_FILE: &str = "transcript.key";
/// Not the Labs app's service (`dev.vbcr.waylode.transcript-key`): two apps with
/// different signatures would each find an item only the other may read.
const KEYCHAIN_SERVICE: &str = "dev.vbcr.waylode.terminal-transcripts";
const KEYCHAIN_ACCOUNT: &str = "transcript-key";
/// How long the keychain may take before the key file is used instead.
const KEYCHAIN_DEADLINE: Duration = Duration::from_secs(3);
/// The least time between two later tries at a keychain that could not be used.
const RETRY_EVERY: Duration = Duration::from_secs(10);

/// Loads the keys, giving a keychain that long to answer.
pub(super) type KeySource = Arc<dyn Fn(Duration) -> Result<Keys, String> + Send + Sync>;
type SharedKeychain = Arc<dyn GenericPasswords>;

/// Loads the host's keys, on the writer's thread: neither the host's start nor a
/// session's output waits for a keychain. A failure is kept, and what it cost is
/// said, until the writer asks again for the next session.
///
/// A keychain that was locked or slow when the host started may not be later.
/// So keys got without it are used at once and looked for again, on a thread of
/// their own, when a segment is started or a read needs another key: never more
/// than one such try at a time, or more often than `every`.
pub(super) struct KeyRing {
    source: KeySource,
    shared: Arc<Shared>,
    every: Duration,
}

#[derive(Default)]
struct Shared {
    state: Mutex<Ring>,
    loaded: Condvar,
}

#[derive(Default)]
struct Ring {
    keys: Option<Result<Arc<Keys>, String>>,
    /// When the keychain was last asked, and whether a later try is still out.
    asked: Option<Instant>,
    asking: bool,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Ring> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl KeyRing {
    pub(super) fn new(source: KeySource) -> Self {
        Self::retrying(source, RETRY_EVERY)
    }

    pub(super) fn retrying(source: KeySource, every: Duration) -> Self {
        Self {
            source,
            shared: Arc::default(),
            every,
        }
    }

    /// The keys to write with, loaded now when they have not been. For the
    /// writer alone.
    pub(super) fn load(&self) -> Result<Arc<Keys>, String> {
        {
            let mut ring = self.shared.lock();
            if let Some(Ok(keys)) = &ring.keys {
                let keys = keys.clone();
                self.ask_again(&mut ring, &keys);
                return Ok(keys);
            }
        }
        let keys = (self.source)(KEYCHAIN_DEADLINE).map(Arc::new).map_err(|why| {
            format!("saved output is only ever written encrypted, and the host has no key to encrypt it with: {why}")
        });
        let mut ring = self.shared.lock();
        ring.keys = Some(keys.clone());
        ring.asked = Some(Instant::now());
        drop(ring);
        self.shared.loaded.notify_all();
        keys
    }

    /// Starts a try at the keychain `keys` were got without, when one is due.
    /// It is given all the time the keychain takes, so one that never answers
    /// costs one thread, not one for every try.
    fn ask_again(&self, ring: &mut Ring, keys: &Keys) {
        let due = ring.asked.is_none_or(|at| at.elapsed() >= self.every);
        if !keys.retry || ring.asking || !due {
            return;
        }
        ring.asked = Some(Instant::now());
        let (source, shared) = (self.source.clone(), self.shared.clone());
        let asking = crate::supervisor::spawn_one_of_many(
            "terminal-transcript-key-retry",
            "terminal transcript key retry",
            move || {
                // Released however this ends.
                let _done = Asked(shared.clone());
                match source(Duration::MAX) {
                    Ok(keys) if !keys.retry => {
                        log::info!(target: "terminal_host", "the keychain now has the transcript key");
                        shared.lock().keys = Some(Ok(Arc::new(keys)));
                    }
                    Ok(_) => {}
                    Err(why) => {
                        log::info!(target: "terminal_host", "the transcript key could not be looked for again: {why}")
                    }
                }
            },
        );
        match asking {
            Ok(_) => ring.asking = true,
            Err(error) => {
                log::warn!(target: "terminal_host", "the keychain could not be asked again: {error}")
            }
        }
    }

    /// Keys got since `had`, which did not open something: the keychain's, when
    /// it can be used now. Waits at most `within` for it to say.
    pub(super) fn newer(&self, had: &Arc<Keys>, within: Duration) -> Option<Arc<Keys>> {
        let deadline = Instant::now() + within;
        let mut ring = self.shared.lock();
        let mut asked = false;
        loop {
            let now = match &ring.keys {
                Some(Ok(keys)) => keys.clone(),
                _ => return None,
            };
            if !Arc::ptr_eq(&now, had) {
                return Some(now);
            }
            if !asked {
                self.ask_again(&mut ring, &now);
                asked = true;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if !ring.asking || left.is_zero() {
                return None;
            }
            ring = self
                .shared
                .loaded
                .wait_timeout(ring, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// The keys to read with, waiting at most `within` for the writer to have
    /// loaded them.
    pub(super) fn get(&self, within: Duration) -> Result<Arc<Keys>, String> {
        let deadline = Instant::now() + within;
        let mut ring = self.shared.lock();
        loop {
            match &ring.keys {
                Some(Ok(keys)) => return Ok(keys.clone()),
                Some(Err(why)) => return Err(why.clone()),
                None => {}
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err("the host is still loading its transcript key; try again".to_owned());
            }
            ring = self
                .shared
                .loaded
                .wait_timeout(ring, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// Ends a later try at the keychain, whatever became of it.
struct Asked(Arc<Shared>);

impl Drop for Asked {
    fn drop(&mut self) {
        self.0.lock().asking = false;
        self.0.loaded.notify_all();
    }
}

/// The keys of the host whose directory is `dir`, giving the keychain `within`
/// to answer.
pub(super) fn host_keys(dir: &Path, within: Duration) -> Result<Keys, String> {
    load_keys(dir, system_keychain(dir), within)
}

/// [`host_keys`] with a keychain a test made, `locked` or not.
#[cfg(test)]
pub(super) fn keys_with(
    dir: &Path,
    items: Arc<crate::secitem::MemGenericPasswords>,
    locked: bool,
    within: Duration,
) -> Result<Keys, String> {
    struct Locked;
    impl GenericPasswords for Locked {
        fn read(&self, _: &str, _: &str) -> Result<Option<Vec<u8>>, String> {
            Err("it is locked".to_owned())
        }
        fn exists(&self, _: &str, _: &str) -> Result<bool, String> {
            Err("it is locked".to_owned())
        }
        fn add(&self, _: &str, _: &str, _: &[u8]) -> Result<(), String> {
            Err("it is locked".to_owned())
        }
        fn delete(&self, _: &str, _: &str) -> Result<(), String> {
            Err("it is locked".to_owned())
        }
    }
    let keychain: SharedKeychain = if locked { Arc::new(Locked) } else { items };
    load_keys(dir, Ok(keychain), within)
}

/// The user's keychain, or why this host does not use it, which does not change
/// while it runs. Only the user's own
/// host does: one started on another directory, or under an isolated
/// configuration (a test, a probe), keeps its key in its directory. So does one
/// whose build has no signing team: the keychain ties an item to the build that
/// made it, and the next build would find a key it may not read.
fn system_keychain(dir: &Path) -> Result<SharedKeychain, String> {
    if cfg!(test) {
        return Err("unit tests do not use the keychain".to_owned());
    }
    #[cfg(target_os = "macos")]
    {
        if crate::path_layout::any_override_active()
            || crate::terminal::host::default_dir().as_deref() != Some(dir)
        {
            return Err("this host has a directory of its own".to_owned());
        }
        if let Some(why) = crate::harness::login_keychain::refusal() {
            return Err(why);
        }
        Ok(Arc::new(crate::secitem::SecItems::without_prompts()?))
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = dir;
        Err("this system has no keychain the host can use without asking".to_owned())
    }
}

/// The keychain's key, made there when it has none, and the key file's when
/// there is one. Without a usable keychain the key file's, made when there is
/// none. A key that exists and cannot be read is left as it is, wherever it is;
/// with nowhere to keep a key there is none, and nothing is recorded: a key that
/// ended with the host would leave output no one can read.
fn load_keys(
    dir: &Path,
    keychain: Result<SharedKeychain, String>,
    within: Duration,
) -> Result<Keys, String> {
    let path = dir.join(KEY_FILE);
    let from_file = read_key_file(&path);
    let retry = keychain.is_ok();
    match keychain.and_then(|keychain| ask_keychain(keychain, within)) {
        Ok(write) => {
            let (also, missing) = match from_file {
                Ok(also) => (also, None),
                Err(why) => (None, Some(why)),
            };
            Ok(Keys {
                write,
                also,
                missing,
                retry: false,
            })
        }
        Err(why) => {
            let write = match from_file {
                Ok(Some(key)) => key,
                Ok(None) => make_key_file(&path)
                    .map_err(|file| format!("{file}; the keychain was not used: {why}"))?,
                Err(file) => return Err(format!("{file}; the keychain was not used: {why}")),
            };
            log::info!(target: "terminal_host", "the transcript key is in {}: {why}", path.display());
            Ok(Keys {
                write,
                also: None,
                missing: Some(format!("the keychain was not used: {why}")),
                retry,
            })
        }
    }
}

/// [`keychain_key`] on a thread of its own, given up on after `within`.
fn ask_keychain(keychain: SharedKeychain, within: Duration) -> Result<TranscriptKey, String> {
    let (send, answer) = std::sync::mpsc::channel();
    crate::supervisor::spawn_one_of_many(
        "terminal-transcript-key",
        "terminal transcript key",
        move || {
            let _ = send.send(keychain_key(&*keychain));
        },
    )
    .map_err(|e| format!("the keychain could not be asked: {e}"))?;
    answer
        .recv_timeout(within)
        .map_err(|_| "the keychain did not answer".to_owned())?
}

fn keychain_key(keychain: &dyn GenericPasswords) -> Result<TranscriptKey, String> {
    let saved = || -> Result<Option<TranscriptKey>, String> {
        let Some(secret) = keychain.read(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT)? else {
            return Ok(None);
        };
        let secret = Zeroizing::new(secret);
        TranscriptKey::from_hex(&secret)
            .map(Some)
            .ok_or_else(|| "the keychain's transcript key is not a 32-byte key in hex".to_owned())
    };
    if let Some(key) = saved()? {
        return Ok(key);
    }
    let key = TranscriptKey::generate()?;
    let added = keychain.add(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT, key.to_hex().as_bytes());
    // Read back whatever `add` said: another host may have got there first, and
    // a key the keychain did not keep must not be written under.
    match (saved()?, added) {
        (Some(key), _) => Ok(key),
        (None, Err(why)) => Err(why),
        (None, Ok(())) => Err("the keychain did not keep the transcript key".to_owned()),
    }
}

/// Makes the key file, or reads the one another host made first: the key is
/// written under a name of its own and linked into place, which never replaces.
fn make_key_file(path: &Path) -> Result<TranscriptKey, String> {
    let error = |e: io::Error| format!("{}: {e}", path.display());
    let key = TranscriptKey::generate()?;
    let mut unique = [0u8; 8];
    getrandom::fill(&mut unique).map_err(|e| format!("the system's random source failed: {e}"))?;
    let temporary = path.with_extension(format!("{}.tmp", hex_encode(&unique)));
    let linked = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&temporary)?;
        file.write_all(key.to_hex().as_bytes())?;
        file.sync_all()?;
        std::fs::hard_link(&temporary, path)?;
        // The name has to outlive a power cut as well as the bytes do.
        path.parent()
            .map_or(Ok(()), |dir| File::open(dir)?.sync_all())
    })();
    let _ = std::fs::remove_file(&temporary);
    match linked {
        Ok(()) => Ok(key),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => read_key_file(path)?
            .ok_or_else(|| format!("{} vanished as it was being made", path.display())),
        Err(e) => Err(error(e)),
    }
}

/// The key in `path`, or `None` when there is no such file. One that is a link,
/// another user's, or open to others has not been kept secret and is refused.
fn read_key_file(path: &Path) -> Result<Option<TranscriptKey>, String> {
    let error = |e: io::Error| format!("{}: {e}", path.display());
    let opened = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path);
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(error(e)),
    };
    let meta = file.metadata().map_err(error)?;
    // SAFETY: `getuid` reads this process's real user id and cannot fail.
    if !meta.is_file() || meta.uid() != unsafe { libc::getuid() } {
        return Err(format!("{} is not a file this user owns", path.display()));
    }
    if meta.permissions().mode() & 0o077 != 0 {
        return Err(format!("{} is open to other users", path.display()));
    }
    let mut text = Zeroizing::new(Vec::with_capacity(256));
    file.take(256).read_to_end(&mut text).map_err(error)?;
    TranscriptKey::from_hex(&text)
        .map(Some)
        .ok_or_else(|| format!("{} does not hold a 32-byte key in hex", path.display()))
}

#[cfg(test)]
#[path = "seal_tests.rs"]
mod tests;
