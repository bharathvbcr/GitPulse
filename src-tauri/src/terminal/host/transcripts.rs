//! Each session's output, on disk, so it can be read after the session is gone.
//!
//! The ring (`terminal::ring`) keeps the newest 512 KiB in memory for a view
//! that takes a session over, and the receipts (`receipts.rs`) keep how a
//! session ended. Neither keeps what it printed: a host that dies, or a reboot,
//! lost the output of a run that finished while no one watched. This keeps it,
//! as `<host dir>/transcripts/<session id>.log`, `0600` in a `0700` directory,
//! opened `O_NOFOLLOW` and named only by a well-formed session id, exactly the
//! rules the receipts follow.
//!
//! **The reader never waits on the disk.** The ring copies every chunk to a
//! [`Tap`] inside `Ring::push`, which runs with the ring's lock held, so the tap
//! only appends to an in-memory queue bounded in bytes. A single supervised
//! writer thread drains it. When the queue is full the chunk is dropped, its
//! size is remembered, and a `[gitpulse: N bytes of output were not recorded]`
//! line is written ahead of the next chunk that fits (or when the session ends),
//! so a gap is in the text, never silent.
//!
//! **Bounds.** A session's log is two segments, `<id>.log` (current) and
//! `<id>.log.1` (previous), each at most [`Limits::segment_bytes`]; when the
//! current one is full it becomes the previous one and the old previous one is
//! deleted. Every segment after the session's first begins with
//! [`CONTINUED`], which is how a read knows the start of the output is gone.
//! The directory as a whole is held to [`Limits::total_bytes`] by deleting whole
//! sessions, least recently written first, never one still running; if running
//! sessions alone exceed it their previous segments go next. Transcripts older
//! than [`Limits::max_age`] are deleted when the host starts.
//!
//! **Lifecycle.** A transcript is created when its session is armed (just
//! before the spawn), closed and synced when the session's ring is dropped,
//! and removed when the session never started (`discard`, beside the receipt's).
//! It is *not* removed when the app `forget`s the receipt: forgetting means the
//! app has recorded the exit, which is long before anyone reopens the run's
//! output. Eviction and age are what end a finished session's transcript.
//!
//! **A transcript is a run's, not only an id's.** Terminal ids are
//! `term-<pid>-<count>` and repeat across reboots. A session spawned for a run
//! writes the run id to `<id>.log.meta`; a new session under an id deletes the old
//! files only if they were recorded for the same run or for none, and otherwise
//! keeps them as `<id>.<tag of the run>.*` (one per run, counted toward the
//! directory limits under that name). A read that names a run is answered from
//! that run's files or as [`TranscriptRead::Reused`], never from another
//! session's.
//!
//! **How it ended is on disk too.** What a host knows only in memory is gone
//! when it is, and a log that simply stops reads like a log that is complete.
//! So closing a session appends [`ENDED`] to its newest segment, and a write
//! that fails leaves `<id>.log.err` holding the reason. A read strips the
//! marker like [`CONTINUED`]; one that finds a finished session with neither
//! the marker nor a note says its end may be missing (the host that wrote it
//! died, or was killed, mid-session) instead of answering as if it were whole.

use crate::terminal::ring::Tap;
use crate::terminal::{TranscriptRead, TranscriptTail, MAX_TRANSCRIPT_TAIL_BYTES};
use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Key, KeyInit, Nonce};
use hkdf::Hkdf;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};
use zeroize::Zeroizing;

/// Legacy continuation marker constant retained for test capacity assertions.
#[cfg_attr(not(test), allow(dead_code))]
const CONTINUED: &[u8] = b"[gitpulse: transcript continues]\r\n";
/// The last bytes of a session's newest segment once it was closed normally.
const ENDED: &[u8] = b"\r\n[gitpulse: transcript ends]\r\n";
/// What a read says of a finished session whose segment lacks [`ENDED`] and
/// whose recording left no note: the host that wrote it did not get to close it.
const UNCLOSED: &str =
    "the host that wrote this did not close it, so the end of the output may be missing";
/// Most bytes of a failure note, written or read.
const NOTE_MAX: usize = 2048;
/// Most bytes of a run id the host keeps beside a transcript, and compares. An
/// id is clipped the same way wherever it is read, so a longer one still names
/// one run.
const RUN_ID_MAX: usize = 256;
/// How much older output a masking read looks at beyond the bytes it returns,
/// so a name or a key's first line just before the window still marks what
/// follows as secret.
const REDACT_LOOKBACK: usize = 64 * 1024;
/// What a gap marker's text ends with; the count of these in a tail is
/// [`TranscriptTail::gap_markers`].
const GAP_TAIL: &[u8] = b" bytes of output were not recorded]";
/// What each queued operation is counted as in addition to its bytes, so a
/// flood of tiny chunks cannot grow the queue past its bound.
const OP_COST: usize = 64;
/// How long a read waits for the writer to catch up with what it was given.
const SETTLE_DEADLINE: Duration = Duration::from_secs(2);
/// How long an idle writer holding unsynced output waits before syncing it.
const SYNC_EVERY: Duration = Duration::from_secs(5);
/// Most entries one directory scan looks at.
const MAX_SCANNED: usize = 16 * 1024;
/// How often a read starts over when a rotation lands between its two opens.
const READ_ATTEMPTS: usize = 3;
const MIN_SEGMENT_BYTES: u64 = 256;

/// Magic header bytes identifying a versioned encrypted transcript segment.
const SEGMENT_MAGIC: [u8; 8] = *b"WLDTLOG\0";
/// Current encrypted transcript segment format version.
const SEGMENT_FORMAT_VERSION: u8 = 1;
/// Header flag indicating this segment is a continuation after rotation.
const FLAG_CONTINUED: u8 = 0x01;
/// Random salt length in each segment header (16 bytes).
const SEGMENT_SALT_LEN: usize = 16;
/// Fixed segment header length: 8-byte magic + 1-byte version + 1-byte flags + 16-byte salt + 8-byte LE segment index.
const SEGMENT_HEADER_LEN: usize = 8 + 1 + 1 + SEGMENT_SALT_LEN + 8;
/// Maximum plaintext bytes per AEAD frame (4 KiB).
const FRAME_PLAINTEXT_MAX: usize = 4096;
/// Poly1305 authentication tag length (16 bytes).
const AEAD_TAG_LEN: usize = 16;
/// Per-frame on-disk overhead: 4-byte LE plaintext length + 16-byte AEAD tag.
const FRAME_OVERHEAD: usize = 4 + AEAD_TAG_LEN;
/// HKDF-SHA256 domain separation prefix for per-segment transcript keys.
const HKDF_INFO_PREFIX: &[u8] = b"waylode.terminal.transcript.segment.v1";
/// OS Keychain service and account for the persistent transcript master key.
#[cfg(unix)]
const KEYCHAIN_SERVICE: &str = "dev.vbcr.waylode.terminal-transcript-key.app";
#[cfg(unix)]
const KEYCHAIN_ACCOUNT: &str = "transcript-master-key";
/// Maximum bytes held by the streaming write-path redactor while inside an
/// unclosed PEM private-key block.
const MAX_PEM_HOLD: usize = 64 * 1024;
/// Minimum overlap bytes retained when force-flushing an overly long single
/// line so a token straddling the cut boundary is still caught.
const MIN_TOKEN_OVERLAP: usize = 128;

/// Process-lifetime ephemeral master key used when no OS Keychain is available
/// (headless Linux, CI, hermetic test homes, or locked keychain).
static PROCESS_EPHEMERAL_KEY: OnceLock<Zeroizing<[u8; 32]>> = OnceLock::new();

/// 32-byte host master key for encrypting transcript segments at rest.
/// Always wrapped in [`Zeroizing`] so key material is wiped on drop.
#[derive(Clone)]
pub(super) struct TranscriptKey(Zeroizing<[u8; 32]>);

impl TranscriptKey {
    /// Generates a fresh, isolated 32-byte ephemeral master key.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn ephemeral() -> Result<Self, String> {
        let mut bytes = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *bytes)
            .map_err(|e| format!("failed to generate ephemeral transcript key: {e}"))?;
        Ok(Self(bytes))
    }

    /// Resolves the host master key from the OS Keychain when available
    /// non-interactively, or falls back to a process-lifetime ephemeral key.
    /// Never blocks startup on interactive Keychain unlock prompts.
    pub(super) fn system() -> Result<Self, String> {
        if let Some(key) = Self::load_or_create_keychain() {
            return Ok(Self(key));
        }
        Self::process_ephemeral()
    }

    fn process_ephemeral() -> Result<Self, String> {
        if let Some(existing) = PROCESS_EPHEMERAL_KEY.get() {
            return Ok(Self(existing.clone()));
        }
        let mut fresh = Zeroizing::new([0u8; 32]);
        getrandom::fill(&mut *fresh)
            .map_err(|e| format!("failed to generate ephemeral transcript key: {e}"))?;
        let key = PROCESS_EPHEMERAL_KEY.get_or_init(|| fresh);
        Ok(Self(key.clone()))
    }

    fn decode_key_bytes(raw: &[u8]) -> Option<Zeroizing<[u8; 32]>> {
        let trimmed = std::str::from_utf8(raw)
            .ok()?
            .trim_end_matches(['\r', '\n', ' ', '\t']);
        let decoded = Zeroizing::new(BASE64.decode(trimmed.as_bytes()).ok()?);
        if decoded.len() != 32 {
            return None;
        }
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(&decoded);
        Some(out)
    }

    #[cfg(target_os = "macos")]
    fn load_or_create_keychain() -> Option<Zeroizing<[u8; 32]>> {
        use crate::secitem::{GenericPasswords, SecItems};
        if crate::harness::login_keychain::refusal().is_some() {
            return None;
        }
        let items = SecItems;
        match items.read(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT) {
            Ok(Some(raw)) => {
                let raw = Zeroizing::new(raw);
                if let Some(key) = Self::decode_key_bytes(&raw) {
                    return Some(key);
                }
                log::warn!(
                    target: "terminal_host",
                    "stored transcript key in Keychain had invalid length; falling back to ephemeral key"
                );
                None
            }
            Ok(None) => {
                let mut fresh = Zeroizing::new([0u8; 32]);
                if getrandom::fill(&mut *fresh).is_err() {
                    return None;
                }
                let encoded = Zeroizing::new(BASE64.encode(&*fresh));
                match items.add(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT, encoded.as_bytes()) {
                    Ok(()) => Some(fresh),
                    Err(_) => {
                        // Another host process may have raced to create the item.
                        if let Ok(Some(raw)) = items.read(KEYCHAIN_SERVICE, KEYCHAIN_ACCOUNT) {
                            let raw = Zeroizing::new(raw);
                            return Self::decode_key_bytes(&raw);
                        }
                        None
                    }
                }
            }
            Err(_) => None,
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    fn load_or_create_keychain() -> Option<Zeroizing<[u8; 32]>> {
        use crate::engine::process::{
            build_capture_command, find_external_tool, run_bounded_capped,
        };
        const TIMEOUT: Duration = Duration::from_secs(2);
        const CAP: usize = 1024;
        // Never touch Secret Service on headless Linux / CI / hermetic test homes.
        if std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_none() {
            return None;
        }
        #[cfg(test)]
        if crate::harness::login_keychain::refusal().is_some() {
            return None;
        }
        let tool = find_external_tool("secret-tool")?;
        let lookup = build_capture_command(
            &tool,
            &[
                "lookup",
                "service",
                KEYCHAIN_SERVICE,
                "account",
                KEYCHAIN_ACCOUNT,
            ],
            None,
            &[],
            None,
            None,
        );
        if let Ok(out) = run_bounded_capped(lookup, "secret-tool", TIMEOUT, None, CAP) {
            let stdout = Zeroizing::new(out.stdout);
            if out.success {
                if let Some(key) = Self::decode_key_bytes(&stdout) {
                    return Some(key);
                }
            }
        }
        let mut fresh = Zeroizing::new([0u8; 32]);
        if getrandom::fill(&mut *fresh).is_err() {
            return None;
        }
        let encoded = Zeroizing::new(BASE64.encode(&*fresh));
        let store = build_capture_command(
            &tool,
            &[
                "store",
                "--label=Waylode Terminal Transcript Key",
                "service",
                KEYCHAIN_SERVICE,
                "account",
                KEYCHAIN_ACCOUNT,
            ],
            None,
            &[],
            None,
            None,
        );
        match run_bounded_capped(store, "secret-tool", TIMEOUT, Some(encoded.as_bytes()), CAP) {
            Ok(out) if out.success => Some(fresh),
            _ => None,
        }
    }

    #[cfg(not(unix))]
    fn load_or_create_keychain() -> Option<Zeroizing<[u8; 32]>> {
        None
    }
}

fn derive_segment_cipher(
    master_key: &TranscriptKey,
    salt: &[u8; SEGMENT_SALT_LEN],
    segment_index: u64,
) -> Result<ChaCha20Poly1305, String> {
    let mut info = [0u8; HKDF_INFO_PREFIX.len() + 8];
    info[..HKDF_INFO_PREFIX.len()].copy_from_slice(HKDF_INFO_PREFIX);
    info[HKDF_INFO_PREFIX.len()..].copy_from_slice(&segment_index.to_le_bytes());
    let hk = Hkdf::<sha2_11::Sha256>::new(Some(salt), &*master_key.0);
    let mut derived = Zeroizing::new([0u8; 32]);
    hk.expand(&info, &mut *derived)
        .map_err(|_| "transcript segment key derivation failed".to_owned())?;
    let key = Zeroizing::new(Key::from(*derived));
    Ok(ChaCha20Poly1305::new(&key))
}

fn frame_nonce(frame_counter: u64) -> Nonce {
    let mut nonce = [0u8; 12];
    nonce[4..12].copy_from_slice(&frame_counter.to_le_bytes());
    Nonce::from(nonce)
}

fn frame_aad(
    flags: u8,
    salt: &[u8; SEGMENT_SALT_LEN],
    segment_index: u64,
    frame_counter: u64,
    plaintext_len: u32,
) -> [u8; 46] {
    let mut aad = [0u8; 46];
    aad[0..8].copy_from_slice(&SEGMENT_MAGIC);
    aad[8] = SEGMENT_FORMAT_VERSION;
    aad[9] = flags;
    aad[10..26].copy_from_slice(salt);
    aad[26..34].copy_from_slice(&segment_index.to_le_bytes());
    aad[34..42].copy_from_slice(&frame_counter.to_le_bytes());
    aad[42..46].copy_from_slice(&plaintext_len.to_le_bytes());
    aad
}

fn encode_segment_header(
    flags: u8,
    salt: &[u8; SEGMENT_SALT_LEN],
    segment_index: u64,
) -> [u8; SEGMENT_HEADER_LEN] {
    let mut header = [0u8; SEGMENT_HEADER_LEN];
    header[0..8].copy_from_slice(&SEGMENT_MAGIC);
    header[8] = SEGMENT_FORMAT_VERSION;
    header[9] = flags;
    header[10..26].copy_from_slice(salt);
    header[26..34].copy_from_slice(&segment_index.to_le_bytes());
    header
}

/// Redacts secrets in `bytes` using [`crate::ledger::redact::text`] while
/// preserving raw bytes losslessly when no secret pattern matches.
fn redact_bytes_lossless(bytes: &[u8]) -> Vec<u8> {
    if bytes.is_empty() {
        return Vec::new();
    }
    match std::str::from_utf8(bytes) {
        Ok(text) => crate::ledger::redact::text(text).into_bytes(),
        Err(_) => {
            let lossy = String::from_utf8_lossy(bytes);
            let redacted = crate::ledger::redact::text(&lossy);
            if redacted.as_str() == lossy.as_ref() {
                bytes.to_vec()
            } else {
                redacted.into_bytes()
            }
        }
    }
}

/// Streaming write-path redactor that buffers incomplete trailing lines (and
/// unclosed PEM private-key blocks) across PTY chunk boundaries so secrets
/// split across chunks are masked before encryption and never reach disk.
struct WriteRedactor {
    buf: Vec<u8>,
    max_hold: usize,
}

impl WriteRedactor {
    fn new(max_hold: usize) -> Self {
        Self {
            buf: Vec::new(),
            max_hold: max_hold.max(MIN_TOKEN_OVERLAP),
        }
    }

    fn in_unclosed_pem(&self) -> bool {
        let lower = String::from_utf8_lossy(&self.buf).to_ascii_lowercase();
        let Some((begin, _)) = key_marker(&lower, "-----begin") else {
            return false;
        };
        match key_marker(&lower[begin..], "-----end") {
            Some(_) => false,
            None => true,
        }
    }

    fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        if chunk.is_empty() {
            return Vec::new();
        }
        self.buf.extend_from_slice(chunk);
        if self.in_unclosed_pem() {
            if self.buf.len() < MAX_PEM_HOLD {
                return Vec::new();
            }
            return self.flush_all();
        }
        if let Some(nl) = self.buf.iter().rposition(|&b| b == b'\n') {
            let cut = nl + 1;
            let remainder = self.buf.split_off(cut);
            let complete = std::mem::replace(&mut self.buf, remainder);
            let mut out = redact_bytes_lossless(&complete);
            if self.buf.len() > self.max_hold {
                out.extend_from_slice(&self.flush_prefix());
            }
            return out;
        }
        if self.buf.len() > self.max_hold {
            return self.flush_prefix();
        }
        Vec::new()
    }

    /// Flushes the leading portion of an overly long single line while keeping
    /// a small overlap tail (at a UTF-8 boundary) for secrets straddling the cut.
    fn flush_prefix(&mut self) -> Vec<u8> {
        let keep = MIN_TOKEN_OVERLAP.min(self.buf.len());
        let mut cut = self.buf.len().saturating_sub(keep);
        while cut > 0 && (self.buf[cut] & 0b1100_0000) == 0b1000_0000 {
            cut -= 1;
        }
        if cut == 0 {
            return Vec::new();
        }
        let remainder = self.buf.split_off(cut);
        let head = std::mem::replace(&mut self.buf, remainder);
        redact_bytes_lossless(&head)
    }

    fn flush_all(&mut self) -> Vec<u8> {
        if self.buf.is_empty() {
            return Vec::new();
        }
        let pending = std::mem::take(&mut self.buf);
        redact_bytes_lossless(&pending)
    }

    fn peek_redacted(&self) -> Vec<u8> {
        redact_bytes_lossless(&self.buf)
    }
}

/// How much a host keeps.
#[derive(Debug, Clone, Copy)]
pub(super) struct Limits {
    /// Most bytes in one segment; a session keeps at most two.
    pub segment_bytes: u64,
    /// Most bytes in the directory, running sessions aside.
    pub total_bytes: u64,
    /// Most bytes (and, at [`OP_COST`] each, operations) waiting for the writer.
    pub queue_bytes: usize,
    /// How long a finished session's transcript is kept.
    pub max_age: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            segment_bytes: 4 * 1024 * 1024,
            total_bytes: 256 * 1024 * 1024,
            queue_bytes: 4 * 1024 * 1024,
            max_age: Duration::from_secs(14 * 24 * 60 * 60),
        }
    }
}

#[derive(Debug)]
pub(super) enum ArmError {
    /// The session is already being recorded.
    Duplicate,
    /// The store has stopped.
    Closed,
}

enum Op {
    /// A new session, with the run it was spawned for. A transcript left under
    /// its id is replaced, unless it was another run's: that one is kept
    /// under a name of its own.
    Open(String, Option<String>),
    Data(String, Vec<u8>),
    Gap(String, u64),
    /// The session ended: sync and release its file.
    Close(String),
    /// The session never started.
    Discard(String),
}

impl Op {
    fn session(&self) -> &str {
        match self {
            Op::Open(session, _)
            | Op::Data(session, _)
            | Op::Gap(session, _)
            | Op::Close(session)
            | Op::Discard(session) => session,
        }
    }
}

/// The operations the writer took in one go. However it ends, they all count
/// as finished, so a read waiting on them is released; if the writer panicked
/// part-way, the sessions whose operations it did not apply are marked failed,
/// not left looking whole.
struct Batch<'a> {
    inner: &'a Inner,
    ops: VecDeque<Op>,
    total: u64,
    current: Option<String>,
}

impl<'a> Batch<'a> {
    fn take(inner: &'a Inner, queue: &mut Queue) -> Self {
        let ops: VecDeque<Op> = std::mem::take(&mut queue.ops);
        queue.cost = 0;
        Self {
            inner,
            total: ops.len() as u64,
            ops,
            current: None,
        }
    }

    fn next(&mut self) -> Option<Op> {
        let op = self.ops.pop_front()?;
        self.current = Some(op.session().to_owned());
        Some(op)
    }
}

impl Drop for Batch<'_> {
    fn drop(&mut self) {
        if std::thread::panicking() {
            let mut lost: Vec<String> = self.current.take().into_iter().collect();
            lost.extend(self.ops.iter().map(|op| op.session().to_owned()));
            for session in lost {
                self.inner.fail(
                    &session,
                    "the transcript writer stopped unexpectedly, so later output is not here"
                        .to_owned(),
                );
            }
        }
        let mut queue = lock(&self.inner.queue);
        // A marker the writer will never append no longer holds its bytes back
        // from a read: the session is marked failed above, which a read says.
        for op in self.ops.drain(..) {
            if let Op::Gap(session, dropped) = op {
                queue.marked(&session, dropped);
            }
        }
        queue.done += self.total;
        drop(queue);
        self.inner.settled.notify_all();
    }
}

#[derive(Default)]
struct Queue {
    ops: VecDeque<Op>,
    /// Bytes (and per-op costs) of `ops`, which the bound is on.
    cost: usize,
    /// Bytes dropped per session that no gap marker has been queued for: held
    /// back until a chunk fits or the session ends, and, once the writer is
    /// stopping, for good. A read reports it (`TranscriptTail::unrecorded_bytes`).
    gaps: HashMap<String, u64>,
    /// Bytes per session whose gap marker has left `gaps` and is not yet in the
    /// file: queued behind other operations, or taken by the writer and not yet
    /// appended. Added where the marker is queued, released by the writer only
    /// once it has appended the marker (or can no longer), so a byte is always
    /// in `gaps`, here, or in the file's markers. A read reports `gaps` and this.
    marking: HashMap<String, u64>,
    /// Sessions armed and not yet closed.
    recording: HashSet<String>,
    /// Operations ever queued, and ever finished by the writer.
    queued: u64,
    done: u64,
    shutdown: bool,
}

/// One session's open encrypted log, owned by the writer.
struct Log {
    file: File,
    /// On-disk byte length (header + all written frames).
    len: u64,
    dirty: bool,
    flags: u8,
    segment_index: u64,
    salt: [u8; SEGMENT_SALT_LEN],
    frame_counter: u64,
    cipher: ChaCha20Poly1305,
}

struct Inner {
    dir: PathBuf,
    limits: Limits,
    master_key: TranscriptKey,
    queue: Mutex<Queue>,
    /// The writer waits here for operations.
    work: Condvar,
    /// Readers wait here for the writer to finish what was queued.
    settled: Condvar,
    /// Open logs. Only the writer takes this lock.
    files: Mutex<HashMap<String, Log>>,
    /// Per-session streaming write-path redactors, holding incomplete lines
    /// across chunk boundaries before encryption.
    redactors: Mutex<HashMap<String, WriteRedactor>>,
    /// Why a session's recording stopped, for the sessions it has. The same
    /// reason is written to the session's `.log.err` for a later host.
    failures: Mutex<HashMap<String, String>>,
    /// Monotonic content bytes written per session stem during this host's life.
    written: Mutex<HashMap<String, u64>>,
    /// A session whose next data write panics, for the test of what that costs.
    #[cfg(test)]
    panic_on: Mutex<Option<String>>,
    /// Held by a test to stop the writer before it writes a gap marker, with
    /// the marker's operation already taken from the queue.
    #[cfg(test)]
    gap_hold: Mutex<()>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The host's transcript store.
pub(super) struct Transcripts {
    inner: Arc<Inner>,
    writer: Mutex<Option<JoinHandle<()>>>,
}

/// The copy one session's ring takes. Dropping it (with the ring) ends the
/// session's transcript.
struct SessionTap {
    inner: Arc<Inner>,
    session: String,
}

impl Tap for SessionTap {
    fn chunk(&self, data: &[u8]) {
        self.inner.push_data(&self.session, data);
    }
}

impl Drop for SessionTap {
    fn drop(&mut self) {
        self.inner.close(&self.session);
    }
}

impl Transcripts {
    /// The store in `dir`, created private and refused if it is a link, with
    /// what the limits no longer allow already deleted.
    pub(super) fn open(dir: PathBuf, limits: Limits) -> Result<Self, String> {
        let key = TranscriptKey::system()?;
        Self::open_with_key(dir, limits, key)
    }

    /// Like [`Self::open`], using an explicit [`TranscriptKey`].
    pub(super) fn open_with_key(
        dir: PathBuf,
        limits: Limits,
        master_key: TranscriptKey,
    ) -> Result<Self, String> {
        crate::local_socket::private_dir(&dir)?;
        let limits = Limits {
            segment_bytes: limits.segment_bytes.max(MIN_SEGMENT_BYTES),
            ..limits
        };
        let inner = Arc::new(Inner {
            dir,
            limits,
            master_key,
            queue: Mutex::default(),
            work: Condvar::new(),
            settled: Condvar::new(),
            files: Mutex::default(),
            redactors: Mutex::default(),
            failures: Mutex::default(),
            written: Mutex::default(),
            #[cfg(test)]
            panic_on: Mutex::default(),
            #[cfg(test)]
            gap_hold: Mutex::default(),
        });
        inner.evict_legacy_unencrypted();
        inner.sweep(&HashSet::new())?;
        let worker = inner.clone();
        let writer = crate::supervisor::spawn_service("terminal-transcripts", move || worker.run())
            .map_err(|e| format!("could not start the transcript writer: {e}"))?;
        Ok(Self {
            inner,
            writer: Mutex::new(Some(writer)),
        })
    }

    /// Starts recording `session`, spawned for `run_id` when it has one. The
    /// tap goes to the session's ring.
    pub(super) fn arm(
        &self,
        session: &str,
        run_id: Option<&str>,
    ) -> Result<Arc<dyn Tap>, ArmError> {
        let mut queue = lock(&self.inner.queue);
        if queue.shutdown {
            return Err(ArmError::Closed);
        }
        if !queue.recording.insert(session.to_owned()) {
            return Err(ArmError::Duplicate);
        }
        // An id is never armed twice in one host's life (`next_session_id`), so
        // `gaps` is cleared defensively; `marking` is left alone, because a
        // marker still in flight releases its own bytes and clearing them here
        // would let that release take another session's count.
        queue.gaps.remove(session);
        queue.push(
            Op::Open(
                session.to_owned(),
                run_id.map(|id| clip_run_id(id).to_owned()),
            ),
            0,
        );
        drop(queue);
        self.inner.work.notify_one();
        Ok(Arc::new(SessionTap {
            inner: self.inner.clone(),
            session: session.to_owned(),
        }))
    }

    /// The session never started: nothing it recorded is worth keeping.
    pub(super) fn discard(&self, session: &str) {
        let mut queue = lock(&self.inner.queue);
        if queue.recording.contains(session) || queue.shutdown {
            return;
        }
        queue.push(Op::Discard(session.to_owned()), 0);
        drop(queue);
        self.inner.work.notify_one();
    }

    /// Waits until everything queued so far is on disk, or `within` passes.
    pub(super) fn flush(&self, within: Duration) -> bool {
        self.inner.settle(within)
    }

    /// The newest `max_bytes` of `session`'s output. With `run_id`, only that
    /// run's: an id a later session reused answers [`TranscriptRead::Reused`]
    /// (or the run's own kept transcript, when it was kept).
    pub(super) fn read(
        &self,
        session: &str,
        max_bytes: usize,
        redact: bool,
        run_id: Option<&str>,
    ) -> TranscriptRead {
        self.inner.read(session, max_bytes, redact, run_id)
    }

    /// Writes out what is queued and stops the writer.
    pub(super) fn shutdown(&self) {
        lock(&self.inner.queue).shutdown = true;
        self.inner.work.notify_all();
        let writer = lock(&self.writer).take();
        if let Some(writer) = writer {
            let _ = writer.join();
        }
    }
}

impl Drop for Transcripts {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Queue {
    fn push(&mut self, op: Op, cost: usize) {
        self.cost += cost;
        self.queued += 1;
        self.ops.push_back(op);
    }

    /// Queues the marker for the bytes `session` has had dropped since its last
    /// one, moving them from `gaps` to `marking` in the same critical section.
    fn mark_gap(&mut self, session: &str, cost: usize) {
        if let Some(dropped) = self.gaps.remove(session) {
            let marking = self.marking.entry(session.to_owned()).or_insert(0);
            *marking = marking.saturating_add(dropped);
            self.push(Op::Gap(session.to_owned(), dropped), cost);
        }
    }

    /// The marker for `dropped` bytes is in the file, or never will be.
    fn marked(&mut self, session: &str, dropped: u64) {
        if let Some(marking) = self.marking.get_mut(session) {
            *marking = marking.saturating_sub(dropped);
            if *marking == 0 {
                self.marking.remove(session);
            }
        }
    }

    /// Dropped bytes of `session` that are not in its file's markers yet.
    fn unrecorded(&self, session: &str) -> u64 {
        let pending = self.gaps.get(session).copied().unwrap_or(0);
        let queued = self.marking.get(session).copied().unwrap_or(0);
        pending.saturating_add(queued)
    }
}

/// Releases a gap marker's bytes from [`Queue::marking`] when the writer is
/// done with it, including when it panics part-way.
struct Marked<'a> {
    inner: &'a Inner,
    session: &'a str,
    dropped: u64,
}

impl Drop for Marked<'_> {
    fn drop(&mut self) {
        lock(&self.inner.queue).marked(self.session, self.dropped);
    }
}

impl Inner {
    fn path(&self, session: &str) -> PathBuf {
        self.dir.join(format!("{session}.log"))
    }

    fn previous(&self, session: &str) -> PathBuf {
        self.dir.join(format!("{session}.log.1"))
    }

    /// Why this session's recording stopped, when it did.
    fn note(&self, session: &str) -> PathBuf {
        self.dir.join(format!("{session}.log.err"))
    }

    /// The run this session was spawned for, when it was spawned for one.
    fn meta(&self, session: &str) -> PathBuf {
        self.dir.join(format!("{session}.log.meta"))
    }

    /// Every file a session (or a kept earlier run's stem) can have, the run's
    /// record first: moved in this order, a partly moved transcript still has
    /// the record that says whose it is.
    fn files_of(&self, stem: &str) -> [PathBuf; 4] {
        [
            self.meta(stem),
            self.path(stem),
            self.previous(stem),
            self.note(stem),
        ]
    }

    // -- the reader's side: never waits on the disk -------------------------

    fn push_data(&self, session: &str, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let owned = data.to_vec();
        let cost = data.len() + OP_COST;
        let mut queue = lock(&self.queue);
        // Once the writer is stopping nothing queued would be written, and no
        // later chunk will carry a marker for these bytes either. They are
        // counted all the same, in the one place a read looks, so it can say
        // they are missing instead of leaving the text to read as complete.
        if queue.shutdown || queue.cost + cost > self.limits.queue_bytes {
            let dropped = queue.gaps.entry(session.to_owned()).or_insert(0);
            *dropped = dropped.saturating_add(data.len() as u64);
            return;
        }
        queue.mark_gap(session, OP_COST);
        queue.push(Op::Data(session.to_owned(), owned), cost);
        drop(queue);
        self.work.notify_one();
    }

    fn close(&self, session: &str) {
        let mut queue = lock(&self.queue);
        queue.recording.remove(session);
        if queue.shutdown {
            // Never written, so the file keeps no end marker: a later host
            // reads that as a session its host did not get to close. Bytes
            // dropped and not yet marked stay counted: no gap marker will
            // ever be written for them, and a read still reports them.
            return;
        }
        queue.mark_gap(session, 0);
        queue.push(Op::Close(session.to_owned()), 0);
        drop(queue);
        self.work.notify_one();
    }

    fn settle(&self, within: Duration) -> bool {
        let deadline = std::time::Instant::now() + within;
        let mut queue = lock(&self.queue);
        let target = queue.queued;
        while queue.done < target {
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            queue = self
                .settled
                .wait_timeout(queue, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        true
    }

    // -- the writer ----------------------------------------------------------

    /// The writer's body: runs until shut down and drained. Safe to run again
    /// after a panic, since everything it keeps is in `self`.
    fn run(&self) {
        loop {
            // Read before the queue is taken: the queue's lock is the
            // reader's, and nothing here may hold it while waiting on a file.
            let dirty = lock(&self.files).values().any(|log| log.dirty);
            let mut queue = lock(&self.queue);
            if queue.ops.is_empty() {
                if queue.shutdown {
                    drop(queue);
                    self.close_all();
                    return;
                }
                if dirty {
                    let (woken, timeout) = self
                        .work
                        .wait_timeout(queue, SYNC_EVERY)
                        .unwrap_or_else(PoisonError::into_inner);
                    queue = woken;
                    if timeout.timed_out() && queue.ops.is_empty() {
                        drop(queue);
                        self.sync_dirty();
                        continue;
                    }
                } else {
                    queue = self
                        .work
                        .wait(queue)
                        .unwrap_or_else(PoisonError::into_inner);
                }
                if queue.ops.is_empty() {
                    continue;
                }
            }
            let mut batch = Batch::take(self, &mut queue);
            drop(queue);
            while let Some(op) = batch.next() {
                self.apply(op);
            }
        }
    }

    fn apply(&self, op: Op) {
        #[cfg(test)]
        if let Op::Data(session, _) = &op {
            if lock(&self.panic_on).as_deref() == Some(session.as_str()) {
                panic!("a test made the transcript writer panic on {session}");
            }
        }
        #[cfg(test)]
        if let Op::Gap(..) = &op {
            drop(lock(&self.gap_hold));
        }
        match op {
            Op::Open(session, run_id) => {
                lock(&self.failures).remove(&session);
                let kept = self.retire_previous(&session, run_id.as_deref());
                lock(&self.written).insert(session.clone(), 0);
                lock(&self.redactors).insert(
                    session.clone(),
                    WriteRedactor::new(self.redactor_max_hold()),
                );
                let log = self.create(&session, 0, false);
                let made = log.is_ok();
                self.install(&session, log);
                if let (true, Some(run_id)) = (made, &run_id) {
                    // Without it a read cannot tell this run's output from a
                    // later session's under the same id, so the recording
                    // is marked failed rather than left to look identified.
                    if let Err(error) = self.write_meta(&session, run_id) {
                        self.fail(&session, error);
                    }
                }
                if kept {
                    self.enforce();
                }
            }
            Op::Data(session, bytes) => {
                let safe = self.redact_write(&session, &bytes);
                if !safe.is_empty() {
                    self.append(&session, &safe);
                }
            }
            Op::Gap(session, dropped) => {
                // Released only after the append: a read between the two
                // names the bytes twice, never zero times.
                let _release = Marked {
                    inner: self,
                    session: &session,
                    dropped,
                };
                let pending = self.flush_redactor(&session);
                if !pending.is_empty() {
                    self.append(&session, &pending);
                }
                self.append(&session, gap_marker(dropped).as_bytes());
            }
            Op::Close(session) => {
                let pending = self.finish_redactor(&session);
                if !pending.is_empty() {
                    self.append(&session, &pending);
                }
                let log = lock(&self.files).remove(&session);
                if let Some(mut log) = log {
                    // A recording that failed already says why, in its note;
                    // an end marker would claim a close it did not have.
                    if !self.failed(&session) {
                        if let Err(error) = self.write_ended(&session, &mut log) {
                            self.fail(&session, error);
                        }
                    }
                    if let Err(error) = log.file.sync_data() {
                        log::warn!(target: "terminal_host", "a transcript could not be synced as its session ended: {error}");
                    }
                }
                self.enforce();
            }
            Op::Discard(session) => {
                lock(&self.redactors).remove(&session);
                if !lock(&self.files).contains_key(&session) {
                    self.remove_files(&session);
                    lock(&self.failures).remove(&session);
                }
            }
        }
    }

    fn install(&self, session: &str, log: Result<Log, String>) {
        match log {
            Ok(log) => {
                lock(&self.files).insert(session.to_owned(), log);
            }
            Err(error) => self.fail(session, error),
        }
    }

    fn fail(&self, session: &str, reason: String) {
        let first = lock(&self.failures)
            .insert(session.to_owned(), reason.clone())
            .is_none();
        if first {
            log::error!(target: "terminal_host", "a session's transcript stopped being recorded: {reason}");
            // For a host that starts later and has no memory of this one.
            if let Err(error) = self.write_note(session, &reason) {
                log::warn!(target: "terminal_host", "could not keep a note of why a transcript stopped: {error}");
            }
        }
    }

    fn failed(&self, session: &str) -> bool {
        lock(&self.failures).contains_key(session)
    }

    /// A fresh segment file: truncated, `0600`, never through a link, and ours.
    ///
    /// `O_NONBLOCK` is for the open alone: a named pipe planted by the same
    /// user would otherwise block it for ever. It does nothing to a regular
    /// file, and a pipe is refused by the check below.
    fn create_file(path: &Path) -> Result<File, String> {
        let mut options = OpenOptions::new();
        options
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let file = options
            .open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let meta = file
            .metadata()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        // SAFETY: `getuid` reads this process's real user id and cannot fail.
        if !meta.is_file() || meta.uid() != unsafe { libc::getuid() } {
            return Err(format!("{} is not a file this host owns", path.display()));
        }
        if meta.permissions().mode() & 0o777 != 0o600 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        Ok(file)
    }

    fn write_frame(&self, session: &str, log: &mut Log, plaintext: &[u8]) -> Result<(), String> {
        let pt_len = u32::try_from(plaintext.len())
            .map_err(|_| "transcript frame length overflow".to_owned())?;
        let nonce = frame_nonce(log.frame_counter);
        let aad = frame_aad(
            log.flags,
            &log.salt,
            log.segment_index,
            log.frame_counter,
            pt_len,
        );
        let ciphertext = log
            .cipher
            .encrypt(
                &nonce,
                Payload {
                    msg: plaintext,
                    aad: &aad,
                },
            )
            .map_err(|_| "transcript frame encryption failed".to_owned())?;
        let mut frame = Vec::with_capacity(4 + ciphertext.len());
        frame.extend_from_slice(&pt_len.to_le_bytes());
        frame.extend_from_slice(&ciphertext);
        log.file
            .write_all(&frame)
            .map_err(|e| format!("{}: {e}", self.path(session).display()))?;
        log.frame_counter = log.frame_counter.saturating_add(1);
        log.len = log.len.saturating_add(frame.len() as u64);
        log.dirty = true;
        Ok(())
    }

    /// Writes [`ENDED`] as the last encrypted frame of the session's newest
    /// segment, under the segment size like any other bytes: when it would not
    /// fit the segment rotates first.
    fn write_ended(&self, session: &str, log: &mut Log) -> Result<(), String> {
        let needed = (FRAME_OVERHEAD + ENDED.len()) as u64;
        let room = self.limits.segment_bytes.saturating_sub(log.len);
        if room < needed {
            self.rotate(session, log)?;
        }
        self.write_frame(session, log, ENDED)
    }

    /// Records why `session` stopped being recorded, beside its log.
    fn write_note(&self, session: &str, reason: &str) -> Result<(), String> {
        Self::write_small(&self.note(session), reason, NOTE_MAX)
    }

    /// Records which run `session` was spawned for, beside its log.
    fn write_meta(&self, session: &str, run_id: &str) -> Result<(), String> {
        Self::write_small(&self.meta(session), run_id, RUN_ID_MAX)
    }

    /// Replaces the small file at `path` with the first `max` bytes of `text`
    /// (cut on a character boundary): `0600`, never through a link, and ours.
    fn write_small(path: &Path, text: &str, max: usize) -> Result<(), String> {
        let mut options = OpenOptions::new();
        options
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let mut file = options
            .open(path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let meta = file
            .metadata()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        // SAFETY: `getuid` reads this process's real user id and cannot fail.
        if !meta.is_file() || meta.uid() != unsafe { libc::getuid() } {
            return Err(format!("{} is not a file this host owns", path.display()));
        }
        let mut end = text.len().min(max);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        file.write_all(&text.as_bytes()[..end])
            .and_then(|()| file.sync_data())
            .map_err(|e| format!("{}: {e}", path.display()))
    }

    /// The text of the small file at `path`, at most `max` bytes: `None` when
    /// there is no such file, and an error saying why when there is one that
    /// cannot be read (a link, a file of another user, a failed read).
    fn read_small(path: &Path, max: usize) -> Result<Option<String>, String> {
        let mut options = OpenOptions::new();
        options
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let file = match options.open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        let meta = file.metadata().map_err(|e| e.to_string())?;
        // SAFETY: `getuid` reads this process's real user id and cannot fail.
        if !meta.is_file() || meta.uid() != unsafe { libc::getuid() } {
            return Err("it is not a file this host wrote".to_owned());
        }
        let mut bytes = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(&file, max as u64), &mut bytes)
            .map_err(|e| e.to_string())?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    }

    /// The reason an earlier host left for `session`'s recording stopping, if
    /// it left one. A note that is there and cannot be read is reported as that,
    /// not as no note.
    fn read_note(&self, session: &str) -> Option<String> {
        let path = self.note(session);
        match Self::read_small(&path, NOTE_MAX) {
            Ok(note) => note,
            Err(why) => Some(unreadable_note(&path, &why)),
        }
    }

    /// The run `stem`'s transcript was recorded for: `None` when it was not
    /// spawned for one, an error when the record is there and unreadable.
    fn read_meta(&self, stem: &str) -> Result<Option<String>, String> {
        let path = self.meta(stem);
        Self::read_small(&path, RUN_ID_MAX).map_err(|why| format!("{}: {why}", path.display()))
    }

    /// Whether any segment of `stem` is on disk.
    fn holds(&self, stem: &str) -> bool {
        [self.path(stem), self.previous(stem)]
            .iter()
            .any(|path| std::fs::symlink_metadata(path).is_ok())
    }

    /// Clears the way for a new session under `session`. What an earlier
    /// session left there is deleted, unless it was recorded for a different
    /// run than the new one: terminal ids are `term-<pid>-<count>`, so after a
    /// reboot a new session can carry an id an earlier run's output is filed
    /// under, and that output is still the earlier run's to read. It is kept
    /// under a name of its own (at most one per run), subject to the directory's
    /// limits like any other. Returns whether something was kept.
    fn retire_previous(&self, session: &str, run_id: Option<&str>) -> bool {
        let any = self
            .files_of(session)
            .iter()
            .any(|path| std::fs::symlink_metadata(path).is_ok());
        if !any {
            return false;
        }
        match self.read_meta(session) {
            Ok(Some(earlier)) if Some(earlier.as_str()) != run_id => {
                match self.keep_under_own_name(session, &earlier) {
                    Ok(()) => return true,
                    Err(error) => {
                        log::warn!(target: "terminal_host", "an earlier run's transcript could not be kept, so a new session replaces it: {error}")
                    }
                }
            }
            Ok(_) => {}
            Err(error) => {
                log::warn!(target: "terminal_host", "an earlier transcript's run could not be read, so a new session replaces it: {error}")
            }
        }
        self.remove_files(session);
        false
    }

    /// Moves every file of `session` to the stem kept for `run_id`, replacing
    /// what was kept for that run before.
    fn keep_under_own_name(&self, session: &str, run_id: &str) -> Result<(), String> {
        let stem = kept_stem(session, run_id);
        self.remove_files(&stem);
        for (from, to) in self.files_of(session).into_iter().zip(self.files_of(&stem)) {
            match std::fs::rename(&from, &to) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    return Err(format!("{} to {}: {error}", from.display(), to.display()))
                }
            }
        }
        let mut written = lock(&self.written);
        if let Some(bytes) = written.remove(session) {
            written.insert(stem, bytes);
        }
        Ok(())
    }

    fn redactor_max_hold(&self) -> usize {
        (self.limits.segment_bytes as usize)
            .saturating_sub(SEGMENT_HEADER_LEN + FRAME_OVERHEAD)
            .clamp(MIN_TOKEN_OVERLAP, FRAME_PLAINTEXT_MAX)
    }

    fn redact_write(&self, session: &str, bytes: &[u8]) -> Vec<u8> {
        let max_hold = self.redactor_max_hold();
        let mut redactors = lock(&self.redactors);
        redactors
            .entry(session.to_owned())
            .or_insert_with(|| WriteRedactor::new(max_hold))
            .push(bytes)
    }

    fn flush_redactor(&self, session: &str) -> Vec<u8> {
        lock(&self.redactors)
            .get_mut(session)
            .map(WriteRedactor::flush_all)
            .unwrap_or_default()
    }

    fn finish_redactor(&self, session: &str) -> Vec<u8> {
        lock(&self.redactors)
            .remove(session)
            .map(|mut r| r.flush_all())
            .unwrap_or_default()
    }

    fn create(&self, session: &str, segment_index: u64, continued: bool) -> Result<Log, String> {
        let path = self.path(session);
        let mut file = Self::create_file(&path)?;
        let mut salt = [0u8; SEGMENT_SALT_LEN];
        getrandom::fill(&mut salt)
            .map_err(|e| format!("{}: failed to generate segment salt: {e}", path.display()))?;
        let flags = if continued { FLAG_CONTINUED } else { 0 };
        let cipher = derive_segment_cipher(&self.master_key, &salt, segment_index)?;
        let header = encode_segment_header(flags, &salt, segment_index);
        file.write_all(&header)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Log {
            file,
            len: SEGMENT_HEADER_LEN as u64,
            dirty: true,
            flags,
            segment_index,
            salt,
            frame_counter: 0,
            cipher,
        })
    }

    fn remove_files(&self, session: &str) {
        lock(&self.written).remove(session);
        for path in self.files_of(session) {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => {
                    log::warn!(target: "terminal_host", "could not remove {}: {error}", path.display())
                }
            }
        }
    }

    fn append(&self, session: &str, mut bytes: &[u8]) {
        if self.failed(session) {
            return;
        }
        let mut rotated = false;
        let mut appended = 0u64;
        {
            let mut files = lock(&self.files);
            if !files.contains_key(session) {
                match self.create(session, 0, false) {
                    Ok(log) => {
                        files.insert(session.to_owned(), log);
                    }
                    Err(error) => {
                        drop(files);
                        self.fail(session, error);
                        return;
                    }
                }
            }
            let Some(log) = files.get_mut(session) else {
                return;
            };
            while !bytes.is_empty() {
                let room = self.limits.segment_bytes.saturating_sub(log.len);
                if room <= FRAME_OVERHEAD as u64 {
                    match self.rotate(session, log) {
                        Ok(()) => rotated = true,
                        Err(error) => {
                            drop(files);
                            if appended > 0 {
                                let mut w = lock(&self.written);
                                let entry = w.entry(session.to_owned()).or_insert(0);
                                *entry = entry.saturating_add(appended);
                            }
                            self.fail(session, error);
                            return;
                        }
                    }
                    continue;
                }
                let max_plain =
                    usize::try_from(room - FRAME_OVERHEAD as u64).unwrap_or(FRAME_PLAINTEXT_MAX);
                let take = max_plain.min(FRAME_PLAINTEXT_MAX).min(bytes.len());
                if let Err(error) = self.write_frame(session, log, &bytes[..take]) {
                    drop(files);
                    if appended > 0 {
                        let mut w = lock(&self.written);
                        let entry = w.entry(session.to_owned()).or_insert(0);
                        *entry = entry.saturating_add(appended);
                    }
                    self.fail(session, error);
                    return;
                }
                appended = appended.saturating_add(take as u64);
                bytes = &bytes[take..];
            }
        }
        if appended > 0 {
            let mut w = lock(&self.written);
            let entry = w.entry(session.to_owned()).or_insert(0);
            *entry = entry.saturating_add(appended);
        }
        if rotated {
            self.enforce();
        }
    }

    /// The current segment becomes the previous one, replacing it, and a new
    /// current one starts with an encrypted header marked [`FLAG_CONTINUED`].
    fn rotate(&self, session: &str, log: &mut Log) -> Result<(), String> {
        if let Err(error) = log.file.sync_data() {
            log::warn!(target: "terminal_host", "a transcript segment could not be synced as it was closed: {error}");
        }
        let (current, previous) = (self.path(session), self.previous(session));
        std::fs::rename(&current, &previous).map_err(|e| format!("{}: {e}", current.display()))?;
        let next_index = log.segment_index.saturating_add(1);
        *log = self.create(session, next_index, true)?;
        Ok(())
    }

    fn sync_dirty(&self) {
        for log in lock(&self.files).values_mut().filter(|log| log.dirty) {
            match log.file.sync_data() {
                Ok(()) => log.dirty = false,
                Err(error) => {
                    log::warn!(target: "terminal_host", "a transcript could not be synced: {error}")
                }
            }
        }
    }

    fn close_all(&self) {
        // Flush any buffered incomplete lines from write-path redactors before
        // syncing and releasing open segments (without writing ENDED, since
        // shutdown means the host stopped before the session closed).
        let pending: Vec<(String, Vec<u8>)> = lock(&self.redactors)
            .drain()
            .filter_map(|(session, mut redactor)| {
                let bytes = redactor.flush_all();
                (!bytes.is_empty()).then_some((session, bytes))
            })
            .collect();
        for (session, bytes) in pending {
            self.append(&session, &bytes);
        }
        let logs: Vec<Log> = lock(&self.files).drain().map(|(_, log)| log).collect();
        for log in logs {
            if let Err(error) = log.file.sync_data() {
                log::warn!(target: "terminal_host", "a transcript could not be synced as the host stopped: {error}");
            }
        }
    }

    /// Evicts legacy unencrypted `.log` / `.log.1` files left by earlier
    /// versions so plaintext and ciphertext segments are never mixed.
    fn evict_legacy_unencrypted(&self) {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return;
        };
        for entry in entries.take(MAX_SCANNED).flatten() {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let stem = name
                .strip_suffix(".log.1")
                .or_else(|| name.strip_suffix(".log"));
            let Some(stem) = stem else { continue };
            if !is_stem(stem) {
                continue;
            }
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let path = entry.path();
            let mut options = OpenOptions::new();
            options
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            let Ok(mut file) = options.open(&path) else {
                continue;
            };
            let mut magic = [0u8; SEGMENT_MAGIC.len()];
            let is_encrypted = file.read_exact(&mut magic).is_ok() && magic == SEGMENT_MAGIC;
            if !is_encrypted {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    // -- retention -----------------------------------------------------------

    /// What the directory holds, per session, from at most `cap` entries. The
    /// flag is whether there were more: a total counted from a capped scan is
    /// short, and the caller must not treat it as the directory's size.
    fn scan_up_to(&self, cap: usize) -> Result<(HashMap<String, Held>, bool), String> {
        let entries =
            std::fs::read_dir(&self.dir).map_err(|e| format!("{}: {e}", self.dir.display()))?;
        let mut held: HashMap<String, Held> = HashMap::new();
        let mut capped = false;
        for (seen, entry) in entries.enumerate() {
            if seen >= cap {
                capped = true;
                break;
            }
            let entry = entry.map_err(|e| format!("{}: {e}", self.dir.display()))?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let (session, previous) = if let Some(session) = name.strip_suffix(".log.1") {
                (session, true)
            } else if let Some(session) = name
                .strip_suffix(".log.err")
                .or_else(|| name.strip_suffix(".log.meta"))
                .or_else(|| name.strip_suffix(".log"))
            {
                (session, false)
            } else {
                continue;
            };
            // A session's own id, or the stem of an earlier run's transcript
            // kept after a later session took the id.
            if !is_stem(session) {
                continue;
            }
            // `DirEntry::metadata` does not follow a link.
            let Ok(meta) = entry.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let held = held.entry(session.to_owned()).or_default();
            held.bytes += meta.len();
            held.newest = held
                .newest
                .max(meta.modified().unwrap_or(SystemTime::UNIX_EPOCH));
            if previous {
                held.previous = Some(entry.path());
            }
            held.paths.push(entry.path());
        }
        Ok((held, capped))
    }

    /// Deletes what the age and size limits no longer allow, except `live`.
    fn sweep(&self, live: &HashSet<String>) -> Result<(), String> {
        let (mut held, capped) = self.scan_up_to(MAX_SCANNED)?;
        if capped {
            log::warn!(target: "terminal_host", "the transcript directory holds more than {MAX_SCANNED} entries; limits are enforced on the {MAX_SCANNED} read, so it may stay over them");
        }
        let now = SystemTime::now();
        held.retain(|session, entry| {
            let expired = !live.contains(session)
                && now
                    .duration_since(entry.newest)
                    .is_ok_and(|age| age > self.limits.max_age);
            if expired {
                entry.remove();
            }
            !expired
        });
        let mut total: u64 = held.values().map(|entry| entry.bytes).sum();
        if total <= self.limits.total_bytes {
            return Ok(());
        }
        let mut finished: Vec<(&String, &Held)> =
            held.iter().filter(|(s, _)| !live.contains(*s)).collect();
        finished.sort_by_key(|(_, entry)| entry.newest);
        for (_, entry) in finished {
            if total <= self.limits.total_bytes {
                return Ok(());
            }
            total = total.saturating_sub(entry.bytes);
            entry.remove();
        }
        // Only running sessions are left, and they alone are over: their
        // previous segments are the oldest output there is.
        let mut running: Vec<&Held> = held
            .iter()
            .filter(|(s, _)| live.contains(*s))
            .map(|(_, entry)| entry)
            .collect();
        running.sort_by_key(|entry| entry.newest);
        for entry in running {
            if total <= self.limits.total_bytes {
                break;
            }
            if let Some(previous) = &entry.previous {
                let freed = std::fs::metadata(previous).map_or(0, |m| m.len());
                if std::fs::remove_file(previous).is_ok() {
                    total = total.saturating_sub(freed);
                }
            }
        }
        if total > self.limits.total_bytes {
            log::warn!(target: "terminal_host", "running sessions' transcripts hold {total} bytes, over the {} byte limit; they shrink as they rotate", self.limits.total_bytes);
        }
        Ok(())
    }

    fn enforce(&self) {
        let live: HashSet<String> = lock(&self.files).keys().cloned().collect();
        if let Err(error) = self.sweep(&live) {
            log::warn!(target: "terminal_host", "transcript limits could not be enforced: {error}");
        }
    }

    // -- reading -------------------------------------------------------------

    /// Which transcript answers a read of `session`, and the run it was
    /// recorded for. Without `expected` it is whatever the id holds. With one it
    /// is that run's: the id's own transcript when it was recorded for it, else
    /// the copy kept when a later session took the id. Anything else under the
    /// id is not this run's, and is answered as such (or, when what is there
    /// cannot be told apart from a transcript still being opened, as unreadable)
    /// instead of being shown as the run's output.
    fn choose(
        &self,
        session: &str,
        expected: Option<&str>,
        settled: bool,
    ) -> Result<(String, Option<String>), TranscriptRead> {
        let unreadable = |reason: String| TranscriptRead::Unreadable {
            reason: format!("which run this transcript belongs to could not be read: {reason}"),
        };
        let current = self.read_meta(session).map_err(unreadable)?;
        let Some(want) = expected.map(clip_run_id) else {
            return Ok((session.to_owned(), current));
        };
        if current.as_deref() == Some(want) {
            return Ok((session.to_owned(), current));
        }
        let kept = kept_stem(session, want);
        if self.read_meta(&kept).map_err(unreadable)?.as_deref() == Some(want) {
            return Ok((kept, Some(want.to_owned())));
        }
        if !self.holds(session) {
            // Nothing under the id at all: the ordinary missing / could-not-be
            // -recorded answer, not a claim about another session.
            return Ok((session.to_owned(), current));
        }
        if current.is_none() {
            // A transcript with no run on record is a session spawned without
            // one, or one whose opening was not finished or whose record was not
            // written; only the first is another session's.
            let failure = lock(&self.failures)
                .get(session)
                .cloned()
                .or_else(|| self.read_note(session));
            if let Some(error) = failure {
                return Err(TranscriptRead::Unreadable {
                    reason: format!(
                        "whether this transcript is this run's could not be confirmed: {error}"
                    ),
                });
            }
            if !settled {
                return Err(TranscriptRead::Unreadable {
                    reason: "the host had not finished opening this session's transcript, so whether it is this run's could not be confirmed".to_owned(),
                });
            }
        }
        Err(TranscriptRead::Reused {
            reason: match current {
                Some(_) => "a later session reused this terminal id, so the output saved under it is not this run's".to_owned(),
                None => "no run was recorded for the output saved under this terminal id, so it is not shown as this run's".to_owned(),
            },
        })
    }

    fn read(
        &self,
        session: &str,
        max_bytes: usize,
        redact: bool,
        expected: Option<&str>,
    ) -> TranscriptRead {
        if !crate::terminal::is_session_id(session) {
            return TranscriptRead::Unreadable {
                reason: format!("{session:?} is not a session id"),
            };
        }
        let settled = self.settle(SETTLE_DEADLINE);
        let (stem, run_id) = match self.choose(session, expected, settled) {
            Ok(chosen) => chosen,
            Err(answer) => return answer,
        };
        let session = stem.as_str();
        // One look at the queue for both facts, taken before the files are
        // read: a count and a liveness from two moments could disagree. Bytes
        // counted here that a gap marker reaches the file for before the read
        // below are named twice, never zero times.
        let (live, unrecorded_bytes) = {
            let queue = lock(&self.queue);
            (queue.recording.contains(session), queue.unrecorded(session))
        };
        // This host's memory first; a host that started later has only the
        // note the earlier one left. A running session has no earlier host.
        let remembered = lock(&self.failures).get(session).cloned();
        let failure = match remembered {
            Some(error) => Some(error),
            None if live => None,
            None => self.read_note(session),
        };
        let max = max_bytes.clamp(1, MAX_TRANSCRIPT_TAIL_BYTES);
        // Masking needs what came before the window: the name a value follows,
        // the first line of a key. It looks that much further back, then clips.
        let want = if redact {
            max.saturating_add(REDACT_LOOKBACK)
        } else {
            max
        };
        let mut raw = match self.read_tail(session, want) {
            Ok(Some(raw)) => raw,
            Ok(None) => {
                return match failure {
                    Some(error) => TranscriptRead::Unreadable {
                        reason: format!("this session's output could not be recorded: {error}"),
                    },
                    None => TranscriptRead::Missing,
                }
            }
            Err(reason) => return TranscriptRead::Unreadable { reason },
        };
        // Include any redacted pending tail held in the write-path redactor
        // for a live session (incomplete line not yet flushed to disk).
        if live {
            let pending = lock(&self.redactors)
                .get(session)
                .map(WriteRedactor::peek_redacted)
                .unwrap_or_default();
            if !pending.is_empty() {
                raw.retained = raw.retained.saturating_add(pending.len() as u64);
                raw.bytes.extend_from_slice(&pending);
                if raw.bytes.len() > want {
                    let drop_front = raw.bytes.len() - want;
                    raw.bytes.drain(..drop_front);
                    raw.clipped = true;
                }
            }
        }
        // A new session under the id may have taken it between the check above
        // and the read: the bytes are the run's only if the record still says so.
        if let Some(want) = expected.map(clip_run_id) {
            match self.read_meta(session) {
                Ok(now) if now.as_deref() == Some(want) => {}
                Ok(_) => {
                    return TranscriptRead::Reused {
                        reason: "a later session took this terminal id while its output was being read, so what was read is not shown as this run's".to_owned(),
                    }
                }
                Err(reason) => {
                    return TranscriptRead::Unreadable {
                        reason: format!(
                            "which run this transcript belongs to could not be read: {reason}"
                        ),
                    }
                }
            }
        }
        let mut clipped = raw.clipped;
        let bytes = if redact {
            let (bytes, cut) = redacted(&raw.bytes, max);
            clipped |= cut;
            bytes
        } else {
            raw.bytes
        };
        let gap_markers = count(&bytes, GAP_TAIL);
        // A finished session whose newest segment was never closed and left no
        // note: its host died or was killed. Whether anything is missing is
        // unknown, which is not the same as nothing missing.
        let recording_error =
            failure.or_else(|| (!live && !raw.ended).then(|| UNCLOSED.to_owned()));
        let total_bytes = lock(&self.written)
            .get(session)
            .copied()
            .unwrap_or(raw.retained)
            .max(raw.retained);
        TranscriptRead::Found(TranscriptTail {
            data_b64: BASE64.encode(&bytes),
            bytes: bytes.len(),
            retained: raw.retained,
            total_bytes,
            truncated: raw.rotated || clipped,
            rotated: raw.rotated,
            clipped,
            gap_markers,
            unrecorded_bytes,
            redacted: redact,
            live,
            settled,
            recording_error,
            run_id,
        })
    }

    /// The newest `max` bytes across both segments, with each continuation
    /// line and the end marker taken out; `None` when there is neither segment.
    fn read_tail(&self, session: &str, max: usize) -> Result<Option<RawTail>, String> {
        self.read_tail_between(session, max, &mut || {})
    }

    /// [`Self::read_tail`], calling `between` after the older segment is open
    /// and before the newer one is: where a rotation can slip in.
    fn read_tail_between(
        &self,
        session: &str,
        max: usize,
        between: &mut dyn FnMut(),
    ) -> Result<Option<RawTail>, String> {
        let (previous_path, current_path) = (self.previous(session), self.path(session));
        for _ in 0..READ_ATTEMPTS {
            let previous = Segment::open(&previous_path, &self.master_key)?;
            between();
            let current = Segment::open(&current_path, &self.master_key)?;
            // A rotation between the two opens leaves the older name on what
            // was the newest segment, and a read of the pair would skip it.
            if Segment::is_current(&previous, &previous_path)?
                && Segment::is_current(&current, &current_path)?
            {
                let segments: Vec<Segment> = previous.into_iter().chain(current).collect();
                return Self::tail_of(&segments, max);
            }
        }
        Err(format!(
            "{} was rotated again and again while it was being read",
            current_path.display()
        ))
    }

    fn tail_of(segments: &[Segment], max: usize) -> Result<Option<RawTail>, String> {
        let (Some(first), Some(last)) = (segments.first(), segments.last()) else {
            return Ok(None);
        };
        let rotated = first.continued;
        let retained: u64 = segments.iter().map(|s| s.effective).sum();
        let take = retained.min(max as u64);
        let start = retained - take;
        let mut bytes = Vec::with_capacity(take as usize);
        let mut at = 0u64;
        for segment in segments {
            let (from, to) = (at.max(start), (at + segment.effective).min(retained));
            if from < to {
                let lo = (segment.skip + (from - at)) as usize;
                let hi = (segment.skip + (to - at)) as usize;
                bytes.extend_from_slice(&segment.plaintext[lo..hi]);
            }
            at += segment.effective;
        }
        Ok(Some(RawTail {
            bytes,
            retained,
            rotated,
            clipped: start > 0,
            ended: last.ended,
        }))
    }
}

struct RawTail {
    bytes: Vec<u8>,
    retained: u64,
    /// The start of the session's output was rotated off the disk.
    rotated: bool,
    /// Older saved output was left out to fit the bound asked for.
    clipped: bool,
    /// The newest segment ends with [`ENDED`]: its session was closed.
    ended: bool,
}

/// One segment opened, authenticated, and decrypted to be read.
struct Segment {
    /// Keeps the opened file descriptor alive until `is_current` checks the
    /// path, preventing the filesystem from reusing an unlinked segment's inode
    /// during a concurrent rotation.
    _file: File,
    /// Authenticated, decrypted plaintext of the segment.
    plaintext: Vec<u8>,
    /// Which file this is, to tell it from whatever the name points to later.
    device: u64,
    inode: u64,
    /// Bytes of continuation line at its head, which the read leaves out.
    skip: u64,
    /// Bytes it contributes to the output.
    effective: u64,
    continued: bool,
    /// It ends with [`ENDED`], which the read leaves out.
    ended: bool,
}

impl Segment {
    fn open(path: &Path, master_key: &TranscriptKey) -> Result<Option<Self>, String> {
        // `O_NONBLOCK` keeps a named pipe planted here from holding the open
        // for ever; it does nothing to a regular file, and the check below
        // refuses anything that is not one.
        let mut options = OpenOptions::new();
        options
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        let mut file = match options.open(path) {
            Ok(file) => file,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                // `O_NOFOLLOW` on a link is ELOOP; say what it means.
                let why = if error.raw_os_error() == Some(libc::ELOOP) {
                    "it is a symbolic link, which the host never follows".to_owned()
                } else {
                    error.to_string()
                };
                return Err(format!("{}: {why}", path.display()));
            }
        };
        let meta = file
            .metadata()
            .map_err(|e| format!("{}: {e}", path.display()))?;
        // SAFETY: `getuid` reads this process's real user id and cannot fail.
        if !meta.is_file() || meta.uid() != unsafe { libc::getuid() } {
            return Err(format!("{} is not a file this host wrote", path.display()));
        }
        let mut raw = Vec::with_capacity(meta.len().min(16 * 1024 * 1024) as usize);
        file.read_to_end(&mut raw)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        if raw.len() < SEGMENT_HEADER_LEN || raw[0..8] != SEGMENT_MAGIC {
            return Err(format!(
                "{}: invalid or truncated encrypted transcript header",
                path.display()
            ));
        }
        let version = raw[8];
        if version != SEGMENT_FORMAT_VERSION {
            return Err(format!(
                "{}: unsupported encrypted transcript version {version}",
                path.display()
            ));
        }
        let flags = raw[9];
        if flags & !FLAG_CONTINUED != 0 {
            return Err(format!(
                "{}: unsupported encrypted transcript flags {flags:#x}",
                path.display()
            ));
        }
        let mut salt = [0u8; SEGMENT_SALT_LEN];
        salt.copy_from_slice(&raw[10..26]);
        let segment_index = u64::from_le_bytes(
            raw[26..34]
                .try_into()
                .map_err(|_| format!("{}: invalid segment index", path.display()))?,
        );
        let cipher = derive_segment_cipher(master_key, &salt, segment_index)?;
        let mut plaintext = Vec::new();
        let mut offset = SEGMENT_HEADER_LEN;
        let mut frame_counter = 0u64;
        while offset < raw.len() {
            if raw.len() - offset < 4 {
                return Err(format!(
                    "{}: truncated encrypted transcript frame header",
                    path.display()
                ));
            }
            let pt_len = u32::from_le_bytes(
                raw[offset..offset + 4]
                    .try_into()
                    .map_err(|_| format!("{}: invalid frame length", path.display()))?,
            );
            let pt_len_usize = pt_len as usize;
            if pt_len_usize > FRAME_PLAINTEXT_MAX {
                return Err(format!(
                    "{}: encrypted transcript frame exceeds maximum size",
                    path.display()
                ));
            }
            let ct_len = pt_len_usize + AEAD_TAG_LEN;
            if raw.len() - (offset + 4) < ct_len {
                return Err(format!(
                    "{}: truncated encrypted transcript frame payload",
                    path.display()
                ));
            }
            let ct = &raw[offset + 4..offset + 4 + ct_len];
            let nonce = frame_nonce(frame_counter);
            let aad = frame_aad(flags, &salt, segment_index, frame_counter, pt_len);
            let decrypted = cipher
                .decrypt(&nonce, Payload { msg: ct, aad: &aad })
                .map_err(|_| {
                    format!(
                        "{}: encrypted transcript authentication failed",
                        path.display()
                    )
                })?;
            plaintext.extend_from_slice(&decrypted);
            offset += 4 + ct_len;
            frame_counter = frame_counter.saturating_add(1);
        }
        let len = plaintext.len() as u64;
        let continued = (flags & FLAG_CONTINUED) != 0;
        let skip = 0;
        let ended = len >= ENDED.len() as u64 && plaintext.ends_with(ENDED);
        let marker = if ended { ENDED.len() as u64 } else { 0 };
        Ok(Some(Self {
            _file: file,
            plaintext,
            device: meta.dev(),
            inode: meta.ino(),
            skip,
            effective: len - skip - marker,
            continued,
            ended,
        }))
    }

    /// Whether `path` still names the file `opened` is (or still names no
    /// file, when none was opened). A file unlinked since it was opened is
    /// still a whole, consistent snapshot, so that counts.
    fn is_current(opened: &Option<Self>, path: &Path) -> Result<bool, String> {
        match (std::fs::symlink_metadata(path), opened) {
            (Ok(meta), Some(segment)) => {
                Ok(meta.dev() == segment.device && meta.ino() == segment.inode)
            }
            (Ok(_), None) => Ok(false),
            (Err(error), _) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
            (Err(error), _) => Err(format!("{}: {error}", path.display())),
        }
    }
}

/// One session's files on disk.
struct Held {
    bytes: u64,
    newest: SystemTime,
    previous: Option<PathBuf>,
    paths: Vec<PathBuf>,
}

impl Default for Held {
    fn default() -> Self {
        Self {
            bytes: 0,
            newest: SystemTime::UNIX_EPOCH,
            previous: None,
            paths: Vec::new(),
        }
    }
}

impl Held {
    fn remove(&self) {
        for path in &self.paths {
            if let Err(error) = std::fs::remove_file(path) {
                if error.kind() != std::io::ErrorKind::NotFound {
                    log::warn!(target: "terminal_host", "could not remove {}: {error}", path.display());
                }
            }
        }
    }
}

/// `run_id` cut to [`RUN_ID_MAX`] bytes on a character boundary.
fn clip_run_id(run_id: &str) -> &str {
    let mut end = run_id.len().min(RUN_ID_MAX);
    while !run_id.is_char_boundary(end) {
        end -= 1;
    }
    &run_id[..end]
}

/// A fixed-width name for a run id (FNV-1a), to file its kept transcript under.
/// It only names a file: a read trusts the run id recorded inside, so two ids
/// that shared a name could cost a kept transcript but never be confused.
fn run_tag(run_id: &str) -> String {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in run_id.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{hash:016x}")
}

/// The stem an earlier run's transcript is kept under after a later session
/// took `session`'s id: `<session>.<tag of the run>`.
fn kept_stem(session: &str, run_id: &str) -> String {
    format!("{session}.{}", run_tag(clip_run_id(run_id)))
}

/// Whether `stem` names a session's files: a session id, or a kept earlier
/// run's stem ([`kept_stem`]).
fn is_stem(stem: &str) -> bool {
    match stem.split_once('.') {
        None => crate::terminal::is_session_id(stem),
        Some((session, tag)) => {
            crate::terminal::is_session_id(session)
                && tag.len() == 16
                && tag
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }
    }
}

fn gap_marker(dropped: u64) -> String {
    format!(
        "\r\n[gitpulse: {dropped}{}\r\n",
        String::from_utf8_lossy(GAP_TAIL)
    )
}

fn count(haystack: &[u8], needle: &[u8]) -> u32 {
    let mut found = 0u32;
    let mut from = 0;
    while let Some(at) = haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
    {
        found = found.saturating_add(1);
        from += at + needle.len();
    }
    found
}

fn unreadable_note(path: &Path, why: &str) -> String {
    format!(
        "a note on why recording stopped is at {} but could not be read: {why}",
        path.display()
    )
}

/// Where the first private-key marker of the named kind (`-----begin`,
/// `-----end`) is in `lower` (ASCII-lowercased text): its start, and the end of
/// its closing dashes. The marker has to sit on one line, as the redaction's
/// own pattern requires.
fn key_marker(lower: &str, tag: &str) -> Option<(usize, usize)> {
    const KEY: &str = "private key";
    let mut at = 0;
    while let Some(found) = lower[at..].find(tag) {
        let start = at + found;
        let line_end = lower[start..]
            .find(['\r', '\n'])
            .map_or(lower.len(), |n| start + n);
        let line = &lower[start..line_end];
        if let Some(k) = line.find(KEY) {
            let after = &line[k + KEY.len()..];
            let after = after.trim_prefix(" block");
            if after.starts_with("-----") {
                return Some((start, line_end - after.len() + "-----".len()));
            }
        }
        at = start + tag.len();
    }
    None
}

/// `text` with a private key's body masked when the text starts inside it: the
/// first thing in it is the key's closing line, with no opening one before.
/// The redaction masks a block from its opening line, which this window may
/// not hold; without this its body would pass as plain text. A body longer
/// than the lookback, closing line and all outside the window, is not seen.
fn mask_leading_key_body(text: &str) -> std::borrow::Cow<'_, str> {
    let lower = text.to_ascii_lowercase();
    let Some((end_start, end_to)) = key_marker(&lower, "-----end") else {
        return std::borrow::Cow::Borrowed(text);
    };
    if key_marker(&lower, "-----begin").is_some_and(|(begin, _)| begin < end_start) {
        return std::borrow::Cow::Borrowed(text);
    }
    std::borrow::Cow::Owned(format!("<private key redacted>{}", &text[end_to..]))
}

/// `bytes` with secrets masked by the ledger's redaction, clipped to its
/// newest `max` bytes on a character boundary. The flag says it was clipped.
/// `bytes` should reach back past the `max` it is clipped to (see
/// [`REDACT_LOOKBACK`]), so what the redaction needs to recognise a secret is
/// there when the secret is.
fn redacted(bytes: &[u8], max: usize) -> (Vec<u8>, bool) {
    let lossy = String::from_utf8_lossy(bytes);
    let text = crate::ledger::redact::text(&mask_leading_key_body(&lossy));
    if text.len() <= max {
        return (text.into_bytes(), false);
    }
    let mut cut = text.len() - max;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    (text.as_bytes()[cut..].to_vec(), true)
}

#[cfg(test)]
#[path = "transcripts_tests.rs"]
mod tests;
