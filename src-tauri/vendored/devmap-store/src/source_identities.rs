//! The file identities a build hashed under, kept beside the store so a later
//! freshness walk can skip re-reading files that are provably the same.
//!
//! `<db>.source-identities` maps each indexed path to the `stat` identity it had
//! while its content hash was true, plus when that was recorded. A walk still
//! visits, classifies and `stat`s every file; it only skips the open, read and
//! hash of a file whose identity has not moved ([`StatIdentity`]).
//!
//! Only `devmap build` writes it. Every doubt ends in the full hash: a file that
//! is missing, truncated, altered, from another format, root, generation, rule
//! set, extractor, user or filesystem, or recorded later than the clock now
//! reads, is no evidence at all ([`decode`] answers `None`), and an entry whose
//! timestamps were not settled when it was recorded is dropped on its own.
//!
//! It is local to one checkout and is never seeded or packed: a device, an inode
//! and a change time mean nothing in another.

use std::path::{Path, PathBuf};

use devmap_extract::stat_identity::{has_kernel_kept_identities, wall_clock, FileTime};
use devmap_extract::{KnownHashes, ScannedTreeHashes, StatIdentity};
use sha2::{Digest, Sha256};

use crate::Store;

/// Appended to the store's file name; also in [`crate::seed::STORE_SIDECARS`].
pub const SOURCE_IDENTITIES_SUFFIX: &str = ".source-identities";

const MAGIC: &[u8; 8] = b"DMSRCID1";
const GENERATION_AT: std::ops::Range<usize> = 8..12;
const DIGEST_BYTES: usize = 32;
/// Room for about a million files; anything larger is not read.
const MAX_FILE_BYTES: u64 = 128 * 1024 * 1024;

/// What one recording describes. Any difference makes it someone else's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Binding<'a> {
    generation: u32,
    user: u32,
    device: u64,
    /// Canonical repository root.
    root: &'a str,
    /// The path rules the scan ran under.
    rule_set: &'a str,
    /// The extractor whose `content_hash` these are.
    extractor: &'a str,
}

/// One scan's evidence, waiting for the generation the build will commit.
pub struct SourceIdentitiesRecord {
    path: PathBuf,
    body: Vec<u8>,
    adds_evidence: bool,
}

impl SourceIdentitiesRecord {
    /// Whether it says anything the recording this scan started from did not.
    /// A build that commits nothing has no other reason to write.
    pub fn adds_evidence(&self) -> bool {
        self.adds_evidence
    }

    /// Where the record goes, and its bytes, bound to the committed `generation`.
    pub fn for_generation(mut self, generation: u32) -> (PathBuf, Vec<u8>) {
        self.body[GENERATION_AT].copy_from_slice(&generation.to_le_bytes());
        let digest = Sha256::digest(&self.body);
        self.body.extend_from_slice(&digest);
        (self.path, self.body)
    }
}

/// Everything but the digest, or `None` when no row can stand as evidence.
fn encode(binding: Binding<'_>, scan: &ScannedTreeHashes) -> Option<Vec<u8>> {
    let recorded = scan.started?;
    let rows: Vec<_> = settled_rows(scan, binding.device).collect();
    if rows.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(256 + rows.len() * 128);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&binding.generation.to_le_bytes());
    out.extend_from_slice(&binding.user.to_le_bytes());
    out.extend_from_slice(&binding.device.to_le_bytes());
    put_time(&mut out, recorded);
    for text in [binding.root, binding.rule_set, binding.extractor] {
        put_text(&mut out, text)?;
    }
    out.extend_from_slice(&u32::try_from(rows.len()).ok()?.to_le_bytes());
    for (path, identity, hash) in rows {
        put_text(&mut out, path)?;
        out.extend_from_slice(&identity.ino.to_le_bytes());
        out.extend_from_slice(&identity.size.to_le_bytes());
        put_time(&mut out, identity.mtime);
        put_time(&mut out, identity.ctime);
        out.extend_from_slice(&hash.to_le_bytes());
    }
    ((out.len() + DIGEST_BYTES) as u64 <= MAX_FILE_BYTES).then_some(out)
}

/// The rows of `scan` that can stand as evidence later: hashed under one
/// identity, on the root's own device, settled before the scan began.
fn settled_rows(
    scan: &ScannedTreeHashes,
    device: u64,
) -> impl Iterator<Item = (&str, &StatIdentity, u64)> {
    let recorded = scan.started.unwrap_or_default();
    scan.hashes
        .iter()
        .zip(&scan.identities)
        .filter_map(|((path, hash), identity)| Some((path.as_str(), identity.as_ref()?, *hash)))
        .filter(move |(_, identity, _)| identity.dev == device && identity.settled_before(recorded))
}

fn put_time(out: &mut Vec<u8>, (secs, nanos): FileTime) {
    out.extend_from_slice(&secs.to_le_bytes());
    out.extend_from_slice(&nanos.to_le_bytes());
}

fn put_text(out: &mut Vec<u8>, text: &str) -> Option<()> {
    out.extend_from_slice(&u32::try_from(text.len()).ok()?.to_le_bytes());
    out.extend_from_slice(text.as_bytes());
    Some(())
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, len: usize) -> Option<&'a [u8]> {
        let (head, rest) = self.0.split_at_checked(len)?;
        self.0 = rest;
        Some(head)
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes(self.bytes(4)?.try_into().ok()?))
    }
    fn u64(&mut self) -> Option<u64> {
        Some(u64::from_le_bytes(self.bytes(8)?.try_into().ok()?))
    }
    fn time(&mut self) -> Option<FileTime> {
        let secs = i64::from_le_bytes(self.bytes(8)?.try_into().ok()?);
        let nanos = i64::from_le_bytes(self.bytes(8)?.try_into().ok()?);
        Some((secs, nanos))
    }
    fn text(&mut self) -> Option<&'a str> {
        let len = usize::try_from(self.u32()?).ok()?;
        std::str::from_utf8(self.bytes(len)?).ok()
    }
}

/// The entries of `file` that are evidence at `now`, or `None` when the file as
/// a whole is not.
fn decode(file: &[u8], expected: Binding<'_>, now: FileTime) -> Option<KnownHashes> {
    let (body, digest) = file.split_at_checked(file.len().checked_sub(DIGEST_BYTES)?)?;
    let mut reader = Reader(body);
    if reader.bytes(MAGIC.len())? != MAGIC || Sha256::digest(body).as_slice() != digest {
        return None;
    }
    let (generation, user, device) = (reader.u32()?, reader.u32()?, reader.u64()?);
    let recorded = reader.time()?;
    let found = Binding {
        generation,
        user,
        device,
        root: reader.text()?,
        rule_set: reader.text()?,
        extractor: reader.text()?,
    };
    // A recording from the future: the clock has moved back since, so "older
    // than the recording" no longer orders an edit made now.
    if found != expected || recorded > now {
        return None;
    }
    let count = reader.u32()?;
    let mut known = KnownHashes::default();
    for _ in 0..count {
        let path = reader.text()?;
        let identity = StatIdentity {
            dev: device,
            ino: reader.u64()?,
            size: reader.u64()?,
            mtime: reader.time()?,
            ctime: reader.time()?,
        };
        let hash = reader.u64()?;
        if identity.settled_before(recorded) {
            known.insert(path.to_string(), identity, hash);
        }
    }
    reader.0.is_empty().then_some(known)
}

#[cfg(unix)]
fn device_of(path: &Path) -> Option<u64> {
    Some(StatIdentity::of(&std::fs::metadata(path).ok()?).dev)
}

#[cfg(not(unix))]
fn device_of(_: &Path) -> Option<u64> {
    None
}

fn current_user() -> u32 {
    #[cfg(unix)]
    {
        // SAFETY: geteuid has no preconditions.
        unsafe { libc::geteuid() }
    }
    #[cfg(not(unix))]
    0
}

/// Read the sidecar, refusing a link, another user's file and an oversized one.
fn read_sidecar(path: &Path) -> Option<Vec<u8>> {
    use devmap_extract::safe_fs::{Access, Creation, SafeFile};
    use std::io::Read;
    let mut file = SafeFile::open(path, Access::Read, Creation::Never).ok()?;
    file.require_owned().ok()?;
    let len = file.metadata().ok()?.len();
    if len > MAX_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(usize::try_from(len).ok()?);
    Read::by_ref(&mut *file)
        .take(MAX_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(bytes)
}

impl Store {
    /// The hashes a scan of `root` may reuse for `generation`, or `None` when
    /// every file has to be read. Reads only.
    ///
    /// Never an error: whatever is wrong with the recording costs a full hash.
    pub fn known_source_hashes(&self, generation: u32, root: &Path) -> Option<KnownHashes> {
        let file = read_sidecar(&source_identities_path(self.path()?))?;
        self.with_binding(generation, root, |binding| {
            decode(&file, binding, wall_clock()?)
        })
    }

    /// What `scan` proved, to be written beside this store once its generation
    /// is committed. `known` is what the scan was given. `None` when nothing it
    /// hashed can stand as evidence later.
    pub fn source_identities_record(
        &self,
        root: &Path,
        scan: &ScannedTreeHashes,
        known: Option<&KnownHashes>,
    ) -> Option<SourceIdentitiesRecord> {
        let path = source_identities_path(self.path()?);
        self.with_binding(0, root, |binding| {
            let adds_evidence = known.is_none_or(|known| {
                settled_rows(scan, binding.device)
                    .any(|(path, identity, hash)| known.get(path, identity) != Some(hash))
            });
            Some(SourceIdentitiesRecord {
                path,
                body: encode(binding, scan)?,
                adds_evidence,
            })
        })
    }

    fn with_binding<T>(
        &self,
        generation: u32,
        root: &Path,
        run: impl FnOnce(Binding<'_>) -> Option<T>,
    ) -> Option<T> {
        let root = root.canonicalize().ok()?;
        if !has_kernel_kept_identities(&root) {
            return None;
        }
        run(Binding {
            generation,
            user: current_user(),
            device: device_of(&root)?,
            root: root.to_str()?,
            rule_set: &devmap_extract::PathPolicy::from_env().rule_set_stamp(),
            extractor: devmap_extract::cache::EXTRACTION_SCHEMA_VERSION,
        })
    }
}

/// The sidecar that belongs to the store at `db_path`.
pub fn source_identities_path(db_path: &Path) -> PathBuf {
    crate::seed::sidecar(db_path, SOURCE_IDENTITIES_SUFFIX)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RECORDED: FileTime = (1_000, 0);
    const NOW: FileTime = (1_005, 0);

    fn binding() -> Binding<'static> {
        Binding {
            generation: 7,
            user: 501,
            device: 1,
            root: "/repo",
            rule_set: "rules",
            extractor: "extract-v1",
        }
    }

    fn identity(ctime: FileTime) -> StatIdentity {
        StatIdentity {
            dev: 1,
            ino: 2,
            size: 3,
            mtime: (900, 0),
            ctime,
        }
    }

    fn scan(rows: &[(&str, Option<StatIdentity>, u64)]) -> ScannedTreeHashes {
        ScannedTreeHashes {
            hashes: rows.iter().map(|r| (r.0.to_string(), r.2)).collect(),
            identities: rows.iter().map(|r| r.1).collect(),
            started: Some(RECORDED),
            ..Default::default()
        }
    }

    /// `body` as a complete file, digest and all.
    fn sealed(body: &[u8]) -> Vec<u8> {
        let mut file = body.to_vec();
        file.extend_from_slice(&Sha256::digest(body));
        file
    }

    fn body() -> Vec<u8> {
        encode(
            binding(),
            &scan(&[
                ("src/a.py", Some(identity((900, 1))), 11),
                ("src/b.py", Some(identity((900, 2))), 22),
            ]),
        )
        .unwrap()
    }

    #[test]
    fn what_was_recorded_is_what_is_read_back() {
        let known = decode(&sealed(&body()), binding(), NOW).unwrap();
        assert_eq!(known.len(), 2);
        assert_eq!(known.get("src/a.py", &identity((900, 1))), Some(11));
        assert_eq!(known.get("src/b.py", &identity((900, 2))), Some(22));
        assert_eq!(known.get("src/b.py", &identity((900, 1))), None);
    }

    #[test]
    fn a_damaged_file_is_no_evidence() {
        let whole = sealed(&body());
        for len in 0..whole.len() {
            assert!(decode(&whole[..len], binding(), NOW).is_none(), "cut {len}");
        }
        for at in 0..whole.len() {
            let mut flipped = whole.clone();
            flipped[at] ^= 1;
            assert!(decode(&flipped, binding(), NOW).is_none(), "flip {at}");
        }
        // Damage under a digest that agrees with it: the structure is checked too.
        let mut trailing = body();
        trailing.push(0);
        assert!(decode(&sealed(&trailing), binding(), NOW).is_none());
        let body = body();
        assert!(decode(&sealed(&body[..body.len() - 1]), binding(), NOW).is_none());
        let mut older_format = body.clone();
        older_format[7] = b'0';
        assert!(decode(&sealed(&older_format), binding(), NOW).is_none());
    }

    #[test]
    fn a_recording_of_anything_else_is_no_evidence() {
        let file = sealed(&body());
        let here = binding();
        for other in [
            Binding {
                generation: 8,
                ..here
            },
            Binding { user: 0, ..here },
            Binding { device: 2, ..here },
            Binding {
                root: "/other",
                ..here
            },
            Binding {
                rule_set: "more rules",
                ..here
            },
            Binding {
                extractor: "extract-v2",
                ..here
            },
        ] {
            assert!(decode(&file, other, NOW).is_none(), "{other:?}");
        }
    }

    #[test]
    fn a_clock_that_moved_back_ends_the_recording() {
        let file = sealed(&body());
        assert!(decode(&file, binding(), RECORDED).is_some());
        assert!(decode(&file, binding(), (999, 999_999_999)).is_none());
    }

    #[test]
    fn a_racy_row_is_neither_written_nor_believed() {
        let racy = identity((999, 0));
        let rows = scan(&[
            ("settled.py", Some(identity((900, 1))), 11),
            ("racy.py", Some(racy), 22),
            ("link.py", None, 33),
            (
                "mounted.py",
                Some(StatIdentity {
                    dev: 2,
                    ..identity((900, 1))
                }),
                44,
            ),
        ]);
        let file = sealed(&encode(binding(), &rows).unwrap());
        let known = decode(&file, binding(), NOW).unwrap();
        assert_eq!(
            known.iter().map(|row| row.0).collect::<Vec<_>>(),
            ["settled.py"]
        );

        // A writer that skipped the rule: the row is there and still refused.
        let mut careless = rows;
        careless.started = Some((2_000, 0));
        let mut body = encode(binding(), &careless).unwrap();
        let recorded_at = MAGIC.len() + 4 + 4 + 8;
        let mut recorded = Vec::new();
        put_time(&mut recorded, RECORDED);
        body[recorded_at..recorded_at + recorded.len()].copy_from_slice(&recorded);
        let known = decode(&sealed(&body), binding(), NOW).unwrap();
        assert_eq!(known.get("racy.py", &racy), None);
        assert_eq!(known.len(), 1);
    }

    #[test]
    fn a_scan_with_no_clock_or_nothing_settled_records_nothing() {
        let mut rows = scan(&[("a.py", Some(identity((900, 1))), 11)]);
        rows.started = None;
        assert!(encode(binding(), &rows).is_none());
        assert!(encode(binding(), &scan(&[("a.py", Some(identity(RECORDED)), 1)])).is_none());
        assert!(encode(binding(), &scan(&[])).is_none());
    }
}
