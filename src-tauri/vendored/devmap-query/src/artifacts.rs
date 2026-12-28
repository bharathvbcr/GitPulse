//! Artifact writers with tmp+rename (V14) and fingerprint skip-on-unchanged.

use crate::artifact_load::ArtifactInputs;
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::escape::html_escape;
use crate::manifest::CONSUMER_MAP_ENGINE;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactFingerprint {
    pub generated_head: String,
    pub built_at: u64,
    pub fingerprint: String,
}

/// Write bytes via tmp+rename; returns true when content changed on disk.
/// Distinguishes concurrent temp files written by one process.
static WRITE_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How long a Windows writer waits out another process's hold on the target.
///
/// Windows refuses to open or replace a file another handle holds without
/// `FILE_SHARE_DELETE` (os error 32, or 5 for a pending delete), which every
/// concurrent writer here does for a moment while it compares or renames. On
/// unix the same moment is invisible. Bounded, so a file held open for good
/// still fails.
#[cfg(windows)]
const WINDOWS_SHARING_DEADLINE: std::time::Duration = std::time::Duration::from_secs(5);

/// An error that means "another handle holds this file right now".
#[cfg(windows)]
fn is_sharing_violation(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::PermissionDenied
        || matches!(error.raw_os_error(), Some(32 | 33))
}

pub fn write_atomic(path: &Path, content: &[u8]) -> std::io::Result<bool> {
    // Every step below is safe to repeat from the top: the comparison reads,
    // the temporary name is new each time, and the rename is the only write.
    // On Windows a sharing violation can surface from any of them while
    // another process holds the same file or directory for a moment, and
    // retrying only the rename and the comparison still let concurrent
    // `devmap claude` runs fail with os error 32; the whole write waits it
    // out instead, within the same deadline.
    #[cfg(windows)]
    {
        let deadline = std::time::Instant::now() + WINDOWS_SHARING_DEADLINE;
        loop {
            match write_atomic_once(path, content) {
                Err(error)
                    if is_sharing_violation(&error) && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                outcome => return outcome,
            }
        }
    }
    #[cfg(not(windows))]
    write_atomic_once(path, content)
}

/// Stream bytes into a newly created sibling temporary file inside a pinned
/// parent directory and atomically rename it onto `path`.
///
/// Enforces the exact same symlink and ownership boundaries as [`write_atomic`]
/// (`preflight_write` + `PinnedDir`) without buffering the full document in
/// memory. Returns the closure's value and the total byte count written.
pub fn write_atomic_streaming<T, F>(path: &Path, write_fn: F) -> anyhow::Result<(T, usize)>
where
    F: FnOnce(&mut dyn std::io::Write) -> anyhow::Result<T>,
{
    use devmap_extract::safe_fs::{Access, Creation, PinnedDir};
    use std::io::{BufWriter, Write};

    struct CountingWriter<W> {
        inner: W,
        bytes: usize,
    }
    impl<W: Write> Write for CountingWriter<W> {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let n = self.inner.write(buf)?;
            self.bytes += n;
            Ok(n)
        }
        fn flush(&mut self) -> std::io::Result<()> {
            self.inner.flush()
        }
    }

    devmap_extract::safe_fs::preflight_write(path)?;
    let parent = PinnedDir::open(path.parent().unwrap_or(Path::new(".")), true)?;
    let target = path.file_name().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "artifact has no filename")
    })?;

    // Verify any existing target file is owned and not a symlink, matching `write_atomic`.
    match parent.open_file(target, Access::Read, Creation::Never) {
        Ok(existing) => existing.require_owned()?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }

    let mut created = None;
    for _ in 0..16 {
        let stamp = WRITE_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut name = target.to_os_string();
        name.push(format!(".{}.{}.tmp", std::process::id(), stamp));
        match parent.open_file(&name, Access::ReadWrite, Creation::New) {
            Ok(file) => {
                created = Some((name, file));
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    let (temporary, file) = created.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "all 16 artifact temporary names already exist",
        )
    })?;

    struct SafeFileWriter(devmap_extract::safe_fs::SafeFile);
    impl Write for SafeFileWriter {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.write_all(buf)?;
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let result = (|| -> anyhow::Result<(T, usize)> {
        let mut writer = CountingWriter {
            inner: BufWriter::with_capacity(64 * 1024, SafeFileWriter(file)),
            bytes: 0,
        };
        let value = write_fn(&mut writer)?;
        writer.flush()?;
        let bytes = writer.bytes;
        let SafeFileWriter(file) = writer.inner.into_inner().map_err(|err| err.into_error())?;
        file.sync_all()?;
        drop(file);
        #[cfg(windows)]
        {
            let deadline = std::time::Instant::now() + WINDOWS_SHARING_DEADLINE;
            loop {
                match parent.rename_child(&temporary, target) {
                    Ok(()) => break,
                    Err(error)
                        if is_sharing_violation(&error) && std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(error) => return Err(error.into()),
                }
            }
        }
        #[cfg(not(windows))]
        parent.rename_child(&temporary, target)?;
        Ok((value, bytes))
    })();

    if result.is_err() {
        let _ = parent.remove_child(&temporary);
    }
    result
}

fn write_atomic_once(path: &Path, content: &[u8]) -> std::io::Result<bool> {
    use devmap_extract::safe_fs::{Access, Creation, PinnedDir};
    devmap_extract::safe_fs::preflight_write(path)?;
    let parent = PinnedDir::open(path.parent().unwrap_or(Path::new(".")), true)?;
    let target = path.file_name().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "artifact has no filename")
    })?;
    let unchanged = || -> std::io::Result<bool> {
        // A concurrent atomic publisher can unlink the snapshot between open
        // and comparison. Re-read that snapshot within a finite retry budget;
        // an unsafe live file still refuses publication.
        #[cfg(windows)]
        let deadline = std::time::Instant::now() + WINDOWS_SHARING_DEADLINE;
        let mut attempt = 0;
        loop {
            attempt += 1;
            let comparison = (|| -> std::io::Result<bool> {
                let mut existing = parent.open_file(target, Access::Read, Creation::Never)?;
                existing.require_owned()?;
                existing.matches_contents(content)
            })();
            match comparison {
                Ok(true) => return Ok(true),
                Ok(false) => break,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => break,
                Err(error) if error.kind() == std::io::ErrorKind::Interrupted && attempt < 16 => {
                    continue;
                }
                // Another writer is mid-rename onto this name. It failed the
                // whole emission (concurrent_writers_to_one_artifact_all_succeed
                // and concurrent `devmap claude` on Windows): wait it out.
                #[cfg(windows)]
                Err(error)
                    if is_sharing_violation(&error) && std::time::Instant::now() < deadline =>
                {
                    std::thread::sleep(std::time::Duration::from_millis(5));
                    continue;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(false)
    };
    // An unchanged artifact needs no temporary file or directory write access.
    if unchanged()? {
        return Ok(false);
    }
    // A changed artifact is staged as a copy-on-write clone of the file it
    // replaces with only the differing blocks rewritten, so the new file keeps
    // sharing disk blocks with the old one (and with whatever the old one was
    // cloned from). Where that is not possible it is written whole, as before.
    let mut created = None;
    if let Some(name) = stage_by_patching(&parent, target, content) {
        #[cfg(all(test, unix))]
        CLONE_ROUTE_PUBLICATIONS.with(|count| count.set(count.get() + 1));
        created = Some((name, None));
    }
    for _ in 0..16 {
        if created.is_some() {
            break;
        }
        let stamp = WRITE_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut name = target.to_os_string();
        name.push(format!(".{}.{}.tmp", std::process::id(), stamp));
        match parent.open_file(&name, Access::ReadWrite, Creation::New) {
            Ok(file) => {
                created = Some((name, Some(file)));
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
    let (temporary, plain_file) = created.ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "all 16 artifact temporary names already exist",
        )
    })?;
    let result = (|| -> std::io::Result<bool> {
        if let Some(mut file) = plain_file {
            file.write_all(content)?;
            file.sync_all()?;
            drop(file);
        }
        if unchanged()? {
            return Ok(false);
        }
        #[cfg(windows)]
        {
            // One deadline, not an attempt count as well: under sixteen-way
            // contention a hundred 5 ms attempts ran out long before the time.
            let deadline = std::time::Instant::now() + WINDOWS_SHARING_DEADLINE;
            loop {
                match parent.rename_child(&temporary, target) {
                    Ok(()) => break,
                    Err(error)
                        if is_sharing_violation(&error) && std::time::Instant::now() < deadline =>
                    {
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        #[cfg(not(windows))]
        parent.rename_child(&temporary, target)?;
        Ok(true)
    })();
    if !matches!(result, Ok(true)) {
        // Only remove the temporary file created exclusively by this call.
        // A pre-existing attacker-chosen name was never opened or removed.
        if let Err(cleanup) = parent.remove_child(&temporary) {
            if cleanup.kind() != std::io::ErrorKind::NotFound {
                return Err(std::io::Error::new(
                    cleanup.kind(),
                    format!(
                        "artifact temporary cleanup failed: {cleanup}; write result: {result:?}"
                    ),
                ));
            }
        }
    }
    result
}

/// Granularity of the comparison that decides which bytes are rewritten. Both
/// APFS and the Linux reflink filesystems share data in 4 KiB units.
pub const SHARE_BLOCK_BYTES: usize = 4096;

/// A file smaller than this is written whole: cloning it saves nothing worth
/// the extra open and read-back.
#[cfg(unix)]
const MIN_PATCHED_BYTES: u64 = 64 * 1024;

/// Compared and written in strides of this many blocks, so a rewrite touching
/// scattered blocks does not hold the whole file in memory twice.
#[cfg(unix)]
const PATCH_STRIDE_BLOCKS: usize = 256;

#[cfg(all(test, unix))]
thread_local! {
    /// Publications on this thread that took the clone route, so a test can
    /// tell "wrote the right bytes" from "wrote them the cheap way".
    static CLONE_ROUTE_PUBLICATIONS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    /// Bytes the clone route wrote into clones on this thread; every other byte
    /// of those files is shared with the file it was cloned from.
    static CLONE_BYTES_WRITTEN: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Stage `content` as a new temporary file that is a copy-on-write clone of the
/// existing `target`, with only the 4 KiB blocks that differ rewritten.
///
/// Returns the temporary's name once it holds exactly `content`, has been
/// flushed to disk, and has been read back and compared; the caller renames it
/// over `target`. Returns `None` whenever this route does not apply — no
/// existing file, a small one, a platform or filesystem without clones, any I/O
/// error, or a read-back that disagrees — after removing anything it created,
/// and the caller then writes the whole file as it always did. A route that
/// could not run is therefore never reported as one that did.
///
/// Atomicity is unchanged. `target` is untouched until the caller's rename; a
/// crash before it leaves the old artifact intact plus one `.tmp` clone that
/// owns only the blocks it rewrote. After the rename the name points at a new
/// inode whose unwritten blocks are shared with the old file's, which is the
/// whole point: a linked worktree's export, cloned from the main checkout's,
/// keeps sharing every block this build did not change.
#[cfg(unix)]
fn stage_by_patching(
    parent: &devmap_extract::safe_fs::PinnedDir,
    target: &std::ffi::OsStr,
    content: &[u8],
) -> Option<std::ffi::OsString> {
    use devmap_extract::safe_fs::{Access, Creation};
    use std::os::unix::fs::FileExt;

    let existing = parent
        .open_file(target, Access::Read, Creation::Never)
        .ok()?;
    existing.require_owned().ok()?;
    let old_len = existing.metadata().ok()?.len();
    if old_len < MIN_PATCHED_BYTES {
        return None;
    }
    let mut name = None;
    for _ in 0..16 {
        let stamp = WRITE_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut candidate = target.to_os_string();
        candidate.push(format!(".{}.{}.tmp", std::process::id(), stamp));
        match parent.clone_file_to_child(&existing, &candidate) {
            Ok(()) => {
                name = Some(candidate);
                break;
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => return None,
        }
    }
    let name = name?;
    let patched = (|| -> std::io::Result<bool> {
        let clone = parent.open_file(&name, Access::ReadWrite, Creation::Never)?;
        let stride = SHARE_BLOCK_BYTES * PATCH_STRIDE_BLOCKS;
        let mut old = vec![0u8; stride];
        let mut offset = 0usize;
        while offset < content.len() {
            let want = stride.min(content.len() - offset);
            let have = (old_len as usize).saturating_sub(offset).min(want);
            if have > 0 {
                existing.read_exact_at(&mut old[..have], offset as u64)?;
            }
            let new = &content[offset..offset + want];
            // Coalesce neighbouring differing blocks into one write.
            let mut run: Option<usize> = None;
            let mut block = 0usize;
            while block < want {
                let end = (block + SHARE_BLOCK_BYTES).min(want);
                let same = end <= have && old[block..end] == new[block..end];
                match (same, run) {
                    (false, None) => run = Some(block),
                    (true, Some(start)) => {
                        clone.write_all_at(&new[start..block], (offset + start) as u64)?;
                        #[cfg(all(test, unix))]
                        CLONE_BYTES_WRITTEN.with(|n| n.set(n.get() + (block - start) as u64));
                        run = None;
                    }
                    _ => {}
                }
                block = end;
            }
            if let Some(start) = run {
                clone.write_all_at(&new[start..want], (offset + start) as u64)?;
                #[cfg(all(test, unix))]
                CLONE_BYTES_WRITTEN.with(|n| n.set(n.get() + (want - start) as u64));
            }
            offset += want;
        }
        clone.set_len(content.len() as u64)?;
        clone.sync_all()?;
        // Read back what the clone now holds. The comparison above trusted the
        // old file's bytes; this one trusts nothing it did.
        if clone.metadata()?.len() != content.len() as u64 {
            return Ok(false);
        }
        let mut back = vec![0u8; stride];
        let mut at = 0usize;
        while at < content.len() {
            let want = stride.min(content.len() - at);
            clone.read_exact_at(&mut back[..want], at as u64)?;
            if back[..want] != content[at..at + want] {
                return Ok(false);
            }
            at += want;
        }
        Ok(true)
    })();
    if matches!(patched, Ok(true)) {
        return Some(name);
    }
    let _ = parent.remove_child(&name);
    None
}

/// No clone route off Unix: the caller writes the whole file.
#[cfg(not(unix))]
fn stage_by_patching(
    _parent: &devmap_extract::safe_fs::PinnedDir,
    _target: &std::ffi::OsStr,
    _content: &[u8],
) -> Option<std::ffi::OsString> {
    None
}

// ---- consumer-artifact stamp -------------------------------------------------
//
// `should_regenerate` below answers the same question for the HTML artifacts by
// reading the file back and looking for a marker in it. That is affordable for a
// visualizer page and is not for the pair `manifest` writes: `code_graph.json`
// is 22 MB on this repository, and by the time the marker could be compared the
// generation has already been read out of SQLite and serialized — 0.43 s of a
// 1.39 s `dev hook post-tool-use` spent producing bytes identical to the ones
// already on disk. `write_atomic` then declines the rename, so nothing changed
// and nothing was saved.
//
// The stamp moves the decision in front of all of that. It is a small sidecar
// naming (a) the binary that wrote the artifacts, (b) every input their content
// derives from, and (c) what each output looked like when it was written; when
// all three still hold, the store is never read.

/// What one written artifact looked like immediately after it was written.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactRecord {
    /// Which artifact this is — `repo_map`, `code_graph`, `compact_graph`.
    ///
    /// The stamp used to identify an output by its path alone, which made it
    /// unusable to any consumer that had not reproduced the writer's exact
    /// spelling: the paths are recorded *as resolved*, so a default run stores
    /// `/repo/./.devcouncil/repo_map.json` — with the `./` the CLI's default
    /// argument leaves in — and a consumer joining the repository root with the
    /// relative path builds a string that names the same file and does not
    /// compare equal. The role is the stable key; the path is what the role
    /// resolved to on the run that wrote it.
    pub role: String,
    pub path: String,
    pub len: u64,
    pub mtime_ns: i128,
    /// Inode, 0 where the platform has none. Catches a file swapped for another
    /// of the same length whose mtime was restored with it.
    #[serde(default)]
    pub ino: u64,
    /// Inode change time, the field userspace cannot back-date. `-1` off unix,
    /// where there is none.
    ///
    /// `len`+`mtime_ns`+`ino` alone are all restorable: an in-place rewrite of
    /// the same number of bytes keeps the length and the inode, and
    /// `utimensat` — which is what `cp -p`, `rsync --times`, `tar -x` and
    /// `File::set_times` all reach for — puts the modification time back. The
    /// stamp then matched a file whose contents had changed, and the skip that
    /// quotes it reported `artifacts_unchanged` over bytes belonging to another
    /// generation, permanently: every later run compared against the same
    /// doctored stat. `ctime` moves on any write and cannot be set, which is
    /// the same reason `freshness::stat_key` carries it.
    #[serde(default = "unknown_ctime")]
    pub ctime_ns: i128,
    /// Content identity when the platform has no non-restorable change clock.
    /// Old records without either form of evidence cannot authorize a skip.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_hash: Option<u64>,
    /// Generation id this specific output was written from, when written by a
    /// build that tracks per-artifact currency (e.g. `devmap build --repo-map`
    /// updating `repo_map.json` without rewriting `code_graph.json`). Older v3
    /// stamps omit this and fall back to `inputs["generation_id"]`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generation_id: Option<u64>,
}

/// A stamp written before `ctime_ns` existed has no value for it. `-1` is the
/// same value an unreadable clock yields and matches no real `ctime`, so such a
/// stamp is a miss and its artifacts regenerate once — which is the fail-closed
/// direction.
fn unknown_ctime() -> i128 {
    -1
}

impl ArtifactRecord {
    fn of(role: &str, path: &Path) -> std::io::Result<Self> {
        let meta = fs::metadata(path)?;
        let change_time = ctime_ns(&meta);
        let content_hash = if change_time < 0 {
            use std::io::Read;
            let limit = crate::host::DEFAULT_ARTIFACT_BYTES;
            let mut content = String::new();
            fs::File::open(path)?
                .take(limit + 1)
                .read_to_string(&mut content)?;
            if content.len() as u64 > limit {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    "artifact exceeds the bounded fingerprint read limit",
                ));
            }
            Some(devmap_extract::fnv1a64(content.as_bytes()))
        } else {
            None
        };
        Ok(Self {
            role: role.to_string(),
            path: path.to_string_lossy().into_owned(),
            len: meta.len(),
            mtime_ns: mtime_ns(&meta),
            ino: ino_of(&meta),
            ctime_ns: change_time,
            content_hash,
            generation_id: None,
        })
    }

    fn with_generation(mut self, generation_id: Option<u64>) -> Self {
        self.generation_id = generation_id;
        self
    }

    fn matches_disk_record(&self, current: &Self) -> bool {
        self.role == current.role
            && self.path == current.path
            && self.len == current.len
            && self.mtime_ns == current.mtime_ns
            && self.ino == current.ino
            && self.ctime_ns == current.ctime_ns
            && self.content_hash == current.content_hash
    }

    /// Whether the file this record names is still, byte for byte, the file it
    /// was taken from.
    ///
    /// The one owner of that question: [`ArtifactStamp::still_current`] asks it
    /// of every output before allowing a skip, and a consumer asks it before
    /// believing the engine the stamp names.
    ///
    /// Fail-closed. A path that will not stat is **not** a match, because "the
    /// file is gone" and "the file is the one we wrote" are the two answers this
    /// may never conflate.
    pub fn still_describes_disk(&self) -> bool {
        if self.ctime_ns < 0 && self.content_hash.is_none() {
            return false;
        }
        ArtifactRecord::of(&self.role, Path::new(&self.path))
            .is_ok_and(|current| self.matches_disk_record(&current))
    }
}

fn mtime_ns(meta: &fs::Metadata) -> i128 {
    meta.modified()
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|since| since.as_nanos() as i128)
        .unwrap_or(-1)
}

#[cfg(unix)]
fn ino_of(meta: &fs::Metadata) -> u64 {
    use std::os::unix::fs::MetadataExt;
    meta.ino()
}

#[cfg(not(unix))]
fn ino_of(_meta: &fs::Metadata) -> u64 {
    0
}

#[cfg(unix)]
fn ctime_ns(meta: &fs::Metadata) -> i128 {
    use std::os::unix::fs::MetadataExt;
    meta.ctime() as i128 * 1_000_000_000 + meta.ctime_nsec() as i128
}

/// No portable non-restorable change clock off Unix. Records hash bounded
/// content there instead of treating two unknown clocks as evidence of equality.
#[cfg(not(unix))]
fn ctime_ns(_meta: &fs::Metadata) -> i128 {
    -1
}

/// The layout of the sidecar. A stamp written under a different layout is not
/// read as though it were this one; it is a miss, and the artifacts regenerate.
///
/// `3` is the first version that is *readable*. Under `2` every `inputs` value
/// was a Rust `Debug` rendering — `"Some(\"c2:8261…\")"`, `"None"`, `"1"` — so
/// the file was JSON in syntax only and nothing outside this crate could take a
/// value out of it without reimplementing `Debug for Option<String>`. The values
/// are now real JSON: strings are strings, numbers are numbers, and a digest
/// that could not be computed is `null` rather than the four characters `None`.
const ARTIFACT_STAMP_VERSION: u32 = 3;

/// The sidecar: what produced the consumer artifacts, and from what.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ArtifactStamp {
    pub version: u32,
    /// Identity of the kernel that wrote these artifacts — see
    /// [`writer_identity`]. A rebuilt kernel regenerates once, on purpose: the
    /// same generation emitted by a different binary is a different artifact,
    /// and that is exactly what an extractor or emitter change *is*.
    pub writer: String,
    /// The `map_engine` these artifacts declare of themselves — the one identity
    /// a consumer asking "did the kernel write this" is looking for.
    ///
    /// Taken from the manifest writer's own constant rather than passed in, so
    /// the sidecar cannot name an engine the artifacts do not.
    pub map_engine: String,
    /// The head the artifacts were written from, or `null` where no digest could
    /// be computed.
    ///
    /// Also one of the [`Self::inputs`] the skip decision compares. Repeated
    /// here as a typed field because a *reader* must not have to know which keys
    /// the input bag happens to carry: that bag is free to gain and lose keys,
    /// and every change to it is only ever meant to cost a regeneration.
    pub generated_head: Option<String>,
    /// Every input the artifacts' bytes derive from, named. A map rather than a
    /// struct so that adding an input can only ever cause a regeneration:
    /// an unknown key on either side makes the maps unequal, where a new struct
    /// field would quietly default and compare equal to a stamp that never
    /// carried it.
    ///
    /// The values are `serde_json::Value`, which keeps the property the `{:?}`
    /// renderings were reaching for — `Value::Null` and `Value::String("")` are
    /// unequal, so a digest that could not be computed still cannot compare
    /// equal to one that came out empty — while leaving the file readable.
    pub inputs: BTreeMap<String, serde_json::Value>,
    pub outputs: Vec<ArtifactRecord>,
}

/// `path:len:mtime_ns` of the running binary.
///
/// Two builds of this workspace can share a package version, so that string
/// is not an identity. The executable's own stat is: same bytes on disk,
/// same emitter. Unreadable — a binary deleted or replaced under a running
/// process — yields a value that matches nothing, so the artifacts regenerate
/// rather than being trusted to a writer that cannot be identified.
pub fn writer_identity() -> String {
    let Ok(exe) = std::env::current_exe() else {
        return "unidentified-writer".to_string();
    };
    match fs::metadata(&exe) {
        Ok(meta) => format!("{}:{}:{}", exe.display(), meta.len(), mtime_ns(&meta)),
        Err(_) => "unidentified-writer".to_string(),
    }
}

impl ArtifactStamp {
    /// Stamp `outputs` — each a `(role, path)` — as they are on disk right now.
    pub fn of(
        inputs: BTreeMap<String, serde_json::Value>,
        generated_head: Option<String>,
        outputs: &[(&str, &Path)],
    ) -> std::io::Result<Self> {
        let generation_id = inputs
            .get("generation_id")
            .and_then(serde_json::Value::as_u64);
        Ok(Self {
            version: ARTIFACT_STAMP_VERSION,
            writer: writer_identity(),
            map_engine: CONSUMER_MAP_ENGINE.to_string(),
            generated_head,
            inputs,
            outputs: outputs
                .iter()
                .map(|(role, path)| {
                    Ok(ArtifactRecord::of(role, path)?.with_generation(generation_id))
                })
                .collect::<std::io::Result<Vec<_>>>()?,
        })
    }

    /// Carry forward any roles from `previous` that this write deliberately did
    /// not rewrite (e.g. `code_graph` during a `--repo-map` write), preserving
    /// each carried role's own generation so `ArtifactCurrency` never forgets
    /// or mislabels a lagging sibling artifact.
    pub fn with_preserved_outputs(mut self, previous: Option<&Self>) -> Self {
        let Some(previous) = previous else {
            return self;
        };
        for record in &previous.outputs {
            if self
                .outputs
                .iter()
                .any(|existing| existing.role == record.role)
            {
                continue;
            }
            let effective_gen = previous.record_generation(record);
            self.outputs
                .push(record.clone().with_generation(effective_gen));
        }
        self
    }

    /// The generation id recorded for `record`, falling back to the stamp's
    /// top-level `inputs["generation_id"]` for stamps written before per-output
    /// generation tracking existed.
    pub fn record_generation(&self, record: &ArtifactRecord) -> Option<u64> {
        record.generation_id.or_else(|| {
            self.inputs
                .get("generation_id")
                .and_then(serde_json::Value::as_u64)
        })
    }

    /// The record for one role, or `None` when the stamp does not describe it.
    ///
    /// Role, never path: see [`ArtifactRecord::role`] for why the path a stamp
    /// carries is not a key a consumer can reconstruct.
    pub fn record(&self, role: &str) -> Option<&ArtifactRecord> {
        self.outputs.iter().find(|record| record.role == role)
    }

    pub fn read(path: &Path) -> Option<Self> {
        let text = fs::read_to_string(path).ok()?;
        let stamp: Self = serde_json::from_str(&text).ok()?;
        (stamp.version == ARTIFACT_STAMP_VERSION).then_some(stamp)
    }

    pub fn write(&self, path: &Path) -> std::io::Result<()> {
        let json = serde_json::to_vec(self)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        write_atomic(path, &json).map(|_| ())
    }

    /// True when the artifacts this stamp describes are still exactly the ones
    /// the current inputs would produce.
    ///
    /// Fail-closed in every direction: an unreadable sidecar, a missing output,
    /// a stat that will not answer, a different writer, one differing input, or
    /// any output recorded from an older generation — each is a miss, and a
    /// miss regenerates. The only way to skip is for every question to have
    /// been asked and answered the same.
    pub fn still_current(
        &self,
        inputs: &BTreeMap<String, serde_json::Value>,
        outputs: &[(&str, &Path)],
    ) -> bool {
        if is_inventory_capped(&self.inputs) || is_inventory_capped(inputs) {
            return false;
        }
        if self.writer != writer_identity() || &self.inputs != inputs {
            return false;
        }
        if self.map_engine != CONSUMER_MAP_ENGINE {
            return false;
        }
        if self.outputs.len() != outputs.len() {
            return false;
        }
        let wanted_gen = inputs
            .get("generation_id")
            .and_then(serde_json::Value::as_u64);
        outputs.iter().all(|(role, path)| {
            self.record(role).is_some_and(|record| {
                record.path == path.to_string_lossy()
                    && self.record_generation(record) == wanted_gen
                    && record.still_describes_disk()
            })
        })
    }

    /// Like [`Self::still_current`], but checks only the requested subset of
    /// roles (e.g. `repo_map` alone during `devmap build --repo-map`) while
    /// ignoring any preserved sibling roles (e.g. an older `code_graph`).
    pub fn still_current_roles(
        &self,
        inputs: &BTreeMap<String, serde_json::Value>,
        outputs: &[(&str, &Path)],
    ) -> bool {
        if is_inventory_capped(&self.inputs) || is_inventory_capped(inputs) {
            return false;
        }
        if self.writer != writer_identity() || &self.inputs != inputs {
            return false;
        }
        if self.map_engine != CONSUMER_MAP_ENGINE || outputs.is_empty() {
            return false;
        }
        let wanted_gen = inputs
            .get("generation_id")
            .and_then(serde_json::Value::as_u64);
        outputs.iter().all(|(role, path)| {
            self.record(role).is_some_and(|record| {
                record.path == path.to_string_lossy()
                    && self.record_generation(record) == wanted_gen
                    && record.still_describes_disk()
            })
        })
    }
}

/// Whether the consumer artifacts on disk were written from the store's
/// current generation.
///
/// The question a consumer that reads `repo_map.json` / `code_graph.json`
/// directly has no cheap way to ask: a plain `devmap build` advances the store
/// and writes neither file, so the files keep describing an older generation
/// and, read on their own, look healthy. The answer comes from the sidecar —
/// bytes the artifacts' own `freshness.generation_id` already agrees with — so
/// asking never opens a 78 MB file.
///
/// Fail-closed: no sidecar, no recorded generation, a store with no generation,
/// or an output that no longer stats as written is `current: false`, with the
/// reason named. "Could not tell" never reads as "current".
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ArtifactCurrency {
    pub current: bool,
    /// The oldest generation among the sidecar's outputs (fail-closed: if one
    /// artifact lags behind another, this reports the lagging generation).
    pub written_from_generation: Option<u64>,
    pub store_generation: Option<u64>,
    /// How many generations the oldest artifact trails `store_generation`
    /// (`Some(0)` when current, `None` when either generation is unknown).
    pub lag_generations: Option<u64>,
    /// Why `current` is false; `None` when it is true.
    pub reason: Option<String>,
    /// Per output role, whether the file still stats exactly as it was written.
    pub outputs: BTreeMap<String, bool>,
    /// Per output role, the generation it was written from.
    pub output_generations: BTreeMap<String, u64>,
}

impl ArtifactCurrency {
    pub fn of(stamp: Option<&ArtifactStamp>, store_generation: Option<u32>) -> Self {
        let store_generation = store_generation.map(u64::from);
        let Some(stamp) = stamp else {
            return Self {
                current: false,
                written_from_generation: None,
                store_generation,
                lag_generations: None,
                reason: Some(
                    "no artifact stamp: the consumer artifacts were never written by \
                     this store, or were written before stamps existed"
                        .to_string(),
                ),
                outputs: BTreeMap::new(),
                output_generations: BTreeMap::new(),
            };
        };
        let outputs: BTreeMap<String, bool> = stamp
            .outputs
            .iter()
            .map(|record| (record.role.clone(), record.still_describes_disk()))
            .collect();
        let output_generations: BTreeMap<String, u64> = stamp
            .outputs
            .iter()
            .filter_map(|record| Some((record.role.clone(), stamp.record_generation(record)?)))
            .collect();
        let top_gen = stamp
            .inputs
            .get("generation_id")
            .and_then(serde_json::Value::as_u64);
        let written = if !output_generations.is_empty() {
            output_generations.values().copied().min()
        } else {
            top_gen
        };
        let lag_generations = match (written, store_generation) {
            (Some(w), Some(s)) if s >= w => Some(s - w),
            _ => None,
        };
        let capped_from = stamp
            .inputs
            .get("inventory_capped_from")
            .filter(|value| !value.is_null());
        let reason = if let Some(capped) = capped_from {
            Some(format!(
                "the artifact stamp was built from a capped inventory \
                 (inventory_capped_from: {capped}); a capped stamp is never fresh"
            ))
        } else {
            match (written, store_generation) {
                (_, None) => Some("the store holds no generation to compare against".to_string()),
                (None, _) => Some("the artifact stamp records no generation".to_string()),
                (Some(written), Some(store)) if written != store => {
                    let delta_clause = if store > written {
                        format!(" ({} generation(s) behind)", store - written)
                    } else {
                        String::new()
                    };
                    let lagging_roles: Vec<&str> = output_generations
                        .iter()
                        .filter(|(_, gen)| **gen != store)
                        .map(|(role, _)| role.as_str())
                        .collect();
                    let current_roles: Vec<&str> = output_generations
                        .iter()
                        .filter(|(role, gen)| {
                            **gen == store && outputs.get(role.as_str()) == Some(&true)
                        })
                        .map(|(role, _)| role.as_str())
                        .collect();
                    if !lagging_roles.is_empty() && !current_roles.is_empty() {
                        Some(format!(
                            "{} was written from generation {written} and the store is at \
                             {store}{delta_clause}; {} is current at generation {store} and \
                             queries use devmap.sqlite directly — run `devmap build --manifest` to \
                             rewrite all artifacts",
                            lagging_roles.join(", "),
                            current_roles.join(", "),
                        ))
                    } else {
                        Some(format!(
                            "the artifacts were written from generation {written} and the store is at \
                             {store}{delta_clause}; queries use devmap.sqlite directly — run \
                             `devmap build --repo-map` to refresh repo_map.json only or \
                             `devmap build --manifest` to rewrite all artifacts"
                        ))
                    }
                }
                _ => outputs
                    .iter()
                    .find(|(_, intact)| !**intact)
                    .map(|(role, _)| format!("{role} no longer stats as it was written")),
            }
        };
        Self {
            current: reason.is_none() && !outputs.is_empty(),
            written_from_generation: written,
            store_generation,
            lag_generations,
            reason: reason.or_else(|| {
                outputs
                    .is_empty()
                    .then(|| "the artifact stamp lists no outputs".to_string())
            }),
            outputs,
            output_generations,
        }
    }
}

/// Skip regeneration when fingerprint matches existing artifact header (V14).
pub fn should_regenerate(path: &Path, fp: &ArtifactFingerprint) -> bool {
    if !path.exists() {
        return true;
    }
    let Ok(text) = fs::read_to_string(path) else {
        return true;
    };
    let marker = format!("fingerprint:{}", fp.fingerprint);
    let escaped_marker = format!("fingerprint:{}", html_escape(&fp.fingerprint));
    !text.contains(&marker) && !text.contains(&escaped_marker)
}

/// Directory area label for a repo-relative file path (`"."` at the repository root).
pub(crate) fn file_area(path: &str) -> String {
    Path::new(path)
        .parent()
        .and_then(|parent| parent.to_str())
        .filter(|parent| !parent.is_empty() && *parent != ".")
        .unwrap_or(".")
        .replace('\\', "/")
}

/// Publish `content` atomically to `path` unless a non-`devmap-rust` artifact
/// already lives there (checked at `engine_pointer`) and `force` is false.
pub(crate) fn write_consumer_artifact(
    path: &Path,
    content: &[u8],
    force: bool,
    engine_pointer: &str,
    artifact_label: &str,
) -> anyhow::Result<bool> {
    refuse_foreign_artifact(path, force, engine_pointer, artifact_label)?;
    Ok(write_atomic(path, content)?)
}

/// Refuse to overwrite a foreign (e.g. Python-generated) artifact at `path`
/// unless `force` is set. Identity is read at `engine_pointer` (JSON Pointer).
pub(crate) fn refuse_foreign_artifact(
    path: &Path,
    force: bool,
    engine_pointer: &str,
    artifact_label: &str,
) -> anyhow::Result<()> {
    // Only a regular file can hold a foreign artifact. Anything else at the
    // path (a directory, a socket) is left to the managed write, which refuses
    // it as "not a regular file"; reading it here instead surfaced a raw
    // `Is a directory` from the identity probe. `metadata` follows a symlink,
    // as the `exists` check this replaces did.
    let regular_file = fs::metadata(path).is_ok_and(|meta| meta.is_file());
    if regular_file && !force && is_foreign_artifact(path, engine_pointer)? {
        anyhow::bail!(
            "refuse to overwrite a non-devmap-rust {artifact_label} at {} (pass --force to replace)",
            path.display()
        );
    }
    Ok(())
}

pub(crate) fn is_foreign_artifact(path: &Path, engine_pointer: &str) -> anyhow::Result<bool> {
    let existing = fs::read_to_string(path)?;
    // A check that could not run must never report the same result as a check
    // that ran and passed: a document that is not JSON, to its last byte, is
    // foreign.
    Ok(!matches!(
        string_at(&existing, engine_pointer),
        Ok(Some(engine)) if engine == CONSUMER_MAP_ENGINE
    ))
}

/// The string a `/`-separated path of object keys leads to in a JSON document,
/// or `None` when it leads nowhere or to something else. An error when `json` is
/// not one JSON value.
///
/// The rest of the document is checked and stepped over, never built: the
/// question is asked of `code_graph.json`, and a [`serde_json::Value`] of its
/// 100 MB takes a gigabyte to answer for one key.
pub(crate) fn string_at(json: &str, pointer: &str) -> serde_json::Result<Option<String>> {
    use serde::de::DeserializeSeed;
    let keys: Vec<&str> = pointer.split('/').skip(1).collect();
    let mut document = serde_json::Deserializer::from_str(json);
    let found = PointerProbe(&keys).deserialize(&mut document)?;
    document.end()?;
    Ok(found)
}

/// See [`string_at`]: the keys still to follow.
struct PointerProbe<'a>(&'a [&'a str]);

impl<'de> serde::de::DeserializeSeed<'de> for PointerProbe<'_> {
    type Value = Option<String>;

    fn deserialize<D: serde::Deserializer<'de>>(
        self,
        deserializer: D,
    ) -> Result<Self::Value, D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> serde::de::Visitor<'de> for PointerProbe<'_> {
    type Value = Option<String>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON value")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut found = None;
        while let Some(key) = map.next_key::<std::borrow::Cow<'de, str>>()? {
            match self.0.split_first() {
                // The last of a repeated key counts, as it does in a `Value`.
                Some((want, rest)) if key == *want => {
                    found = map.next_value_seed(PointerProbe(rest))?;
                }
                _ => {
                    map.next_value::<serde::de::IgnoredAny>()?;
                }
            }
        }
        Ok(found)
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        while seq.next_element::<serde::de::IgnoredAny>()?.is_some() {}
        Ok(None)
    }

    fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Self::Value, E> {
        Ok(self.0.is_empty().then(|| text.to_string()))
    }

    fn visit_bool<E: serde::de::Error>(self, _: bool) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_i64<E: serde::de::Error>(self, _: i64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_u64<E: serde::de::Error>(self, _: u64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_f64<E: serde::de::Error>(self, _: f64) -> Result<Self::Value, E> {
        Ok(None)
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(None)
    }
}

/// The exports of an index that a clean-up came upon and did not write again.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct UnrenewedExports {
    /// Left as they are: made on request, a link or in a linked directory, or
    /// what another program wrote.
    pub left: Vec<std::path::PathBuf>,
    /// Ours, and deleted because they cannot be written beside a foreign one.
    pub removed: Vec<std::path::PathBuf>,
}

impl UnrenewedExports {
    /// What to say of them, if there are any.
    pub fn note(&self) -> Option<String> {
        let list = |paths: &[std::path::PathBuf]| {
            let names: Vec<_> = paths
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            names.join(", ")
        };
        let mut parts = Vec::new();
        if !self.left.is_empty() {
            parts.push(format!(
                "made from an earlier index and not written again, so they may hold text that \
                 this version withholds; make them again or delete them: {}",
                list(&self.left)
            ));
        }
        if !self.removed.is_empty() {
            parts.push(format!(
                "deleted, because they were made from an earlier index and cannot be written \
                 again beside a file of another program: {}",
                list(&self.removed)
            ));
        }
        (!parts.is_empty()).then(|| parts.join("; "))
    }
}

/// Whose an export is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Export {
    Absent,
    Ours,
    NotOurs,
}

fn whose_export(path: &Path, engine_pointer: &str) -> anyhow::Result<Export> {
    let missing = |error: &std::io::Error| error.kind() == std::io::ErrorKind::NotFound;
    match fs::symlink_metadata(path) {
        Err(error) if missing(&error) => return Ok(Export::Absent),
        Err(error) => return Err(error.into()),
        Ok(meta) if !meta.is_file() => return Ok(Export::NotOurs),
        Ok(_) => {}
    }
    // The writer refuses a linked directory, whose files are somebody else's.
    if devmap_extract::safe_fs::PinnedDir::open(path.parent().unwrap_or(Path::new(".")), false)
        .is_err()
        || is_foreign_artifact(path, engine_pointer)?
    {
        return Ok(Export::NotOurs);
    }
    Ok(Export::Ours)
}

/// Delete an export of ours from the directory itself, never through a link.
fn remove_own_export(path: &Path, engine_pointer: &str) -> anyhow::Result<bool> {
    if whose_export(path, engine_pointer)? != Export::Ours {
        return Ok(false);
    }
    let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
        return Ok(false);
    };
    devmap_extract::safe_fs::PinnedDir::open(parent, false)?.remove_child(name)?;
    Ok(true)
}

/// The files a build exports for `root`, and where each names its maker.
fn build_exports(root: &Path) -> [(std::path::PathBuf, &'static str); 3] {
    use devmap_extract::paths;
    [
        (paths::repo_map_path(root), "/map_engine"),
        (paths::code_graph_path(root), "/meta/map_engine"),
        (paths::compact_code_graph_path(root), "/meta/map_engine"),
    ]
}

/// Delete what an earlier index of `root` exported, for a worktree that gets
/// the index of another one, and its exports.
pub fn remove_own_exports(root: &Path) -> anyhow::Result<()> {
    let root = root.canonicalize()?;
    for (path, engine) in build_exports(&root) {
        remove_own_export(&path, engine)?;
    }
    Ok(())
}

/// Write the files again that were exported from `root`'s index, for a store
/// that is about to be cleaned of what an earlier extractor put into it: they
/// repeat it.
pub fn renew_exports(store: &devmap_store::Store, root: &Path) -> anyhow::Result<UnrenewedExports> {
    use devmap_extract::paths;
    let mut unrenewed = UnrenewedExports::default();
    let root = root.canonicalize()?;
    let db = paths::store_path(&root);
    // The files beside `root` come from its own store, not from a staged or a
    // separate one.
    let open = store.path().and_then(|path| path.canonicalize().ok());
    if open.is_none() || open != db.canonicalize().ok() {
        return Ok(unrenewed);
    }
    let state = paths::state_dir(&root);
    unrenewed.left.extend(
        devmap_store::EXPORTS_ON_REQUEST
            .iter()
            .map(|name| state.join(name))
            .filter(|path| path.symlink_metadata().is_ok()),
    );
    let exports = build_exports(&root);
    let mut whose = [Export::Absent; 3];
    for (whose, (path, engine)) in whose.iter_mut().zip(&exports) {
        *whose = whose_export(path, engine)?;
        if *whose == Export::NotOurs {
            unrenewed.left.push(path.clone());
        }
    }
    let [(map, _), (graph, _), (compact, _)] = &exports;
    let [map_is, graph_is, compact_is] = whose;
    // The writer always writes the map, and the compact graph with the graph.
    let writes_map =
        map_is == Export::Ours || (map_is == Export::Absent && graph_is == Export::Ours);
    let writes_graph = writes_map && graph_is == Export::Ours;
    if writes_map {
        write_consumer_artifacts_default(
            store,
            ConsumerArtifactRequest {
                path: &root,
                db: &db,
                output: map,
                graph_output: graph,
                compact_graph_output: (compact_is == Export::Ours).then_some(compact.as_path()),
                include_code_graph: writes_graph,
                force: false,
                supplied_stamps: None,
                inventory: crate::freshness::InventoryLimits::default(),
                guides: GuideRefreshMode::None,
                cancel: None,
                build_cancel: None,
            },
        )?;
    }
    if !writes_graph {
        for (path, engine) in &exports[1..] {
            if remove_own_export(path, engine)? {
                unrenewed.removed.push(path.clone());
            }
        }
    }
    Ok(unrenewed)
}

/// `<db>.artifacts.json` — the stamp beside the store the artifacts came from.
///
/// Beside the store rather than beside the artifacts: it describes what *this*
/// store's current generation produced, and two stores pointed at one output
/// path must not share one stamp. It also keeps it out of the git inventory,
/// so it can never change the fingerprint it helps compute.
pub fn artifact_stamp_path(db: &Path) -> std::path::PathBuf {
    std::path::PathBuf::from(format!("{}.artifacts.json", db.display()))
}

/// Sentinel error returned when a cancellable artifact write stops early
/// because its cancellation token was tripped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArtifactWriteCancelled;

impl std::fmt::Display for ArtifactWriteCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("artifact refresh cancelled")
    }
}

impl std::error::Error for ArtifactWriteCancelled {}

/// How guide files (`AGENTS.md`, `CLAUDE.md`, `.cursor/rules/devmap.mdc`,
/// `agent_reference.md`) should be handled during a consumer artifact write.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuideRefreshMode {
    /// Do not read or write guide files.
    None,
    /// Explicitly requested (`--guides` / `--adopt-guides`): creates or updates
    /// the guide set according to `HandWrittenGuides`.
    Explicit(crate::guides::HandWrittenGuides),
    /// Background settled refresh: update marker-guarded guides and
    /// `agent_reference.md` only when those files already exist on disk.
    /// Never creates new `AGENTS.md`, `CLAUDE.md`, or reference files.
    ExistingOnly,
}

/// Optional phase timing and diagnostic callbacks for [`write_consumer_artifacts`].
pub trait ArtifactHooks {
    fn run_phase(
        &mut self,
        _label: &str,
        work: &mut dyn FnMut() -> anyhow::Result<()>,
    ) -> anyhow::Result<()> {
        work()
    }

    fn diagnostic(&mut self, _message: String) {}
}

/// Default no-op hooks for callers that do not report CLI progress.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoopArtifactHooks;

impl ArtifactHooks for NoopArtifactHooks {}

/// Everything one generation-to-artifact write needs, shared across
/// `devmap manifest`, `devmap build --manifest/--repo-map`, and the watch daemon.
pub struct ConsumerArtifactRequest<'a> {
    /// The tree the caller named. Used only when the store cannot say where its
    /// repository root is.
    pub path: &'a Path,
    pub db: &'a Path,
    pub output: &'a Path,
    pub graph_output: &'a Path,
    pub compact_graph_output: Option<&'a Path>,
    /// When `false` (`--repo-map` / `--repo-map-only`), emit `repo_map.json`
    /// only and skip generating or rewriting `code_graph.json`.
    pub include_code_graph: bool,
    pub force: bool,
    pub supplied_stamps: Option<crate::StampedFreshness>,
    pub inventory: crate::freshness::InventoryLimits,
    pub guides: GuideRefreshMode,
    /// Optional cooperative cancellation token checked between phases.
    pub cancel: Option<&'a std::sync::atomic::AtomicBool>,
    /// Optional `Cancel` handle (e.g. daemon shutdown) checked alongside `cancel`.
    pub build_cancel: Option<&'a crate::Cancel>,
}

/// What a consumer artifact write did.
#[derive(Debug, Clone)]
pub struct ConsumerArtifactOutcome {
    pub guides: Vec<crate::guides::GuideOutcome>,
    pub output: std::path::PathBuf,
    pub graph_output: Option<std::path::PathBuf>,
    pub compact_graph_output: Option<std::path::PathBuf>,
    pub generation_id: u32,
    /// True when the artifacts on disk were already exactly the ones this run
    /// would have written, and the store was therefore never read.
    pub artifacts_unchanged: bool,
    /// `caller` / `kernel` / `unavailable` — where the three stamps came from.
    pub freshness_source: &'static str,
    pub freshness_unavailable_reason: String,
}

fn check_artifact_cancel(request: &ConsumerArtifactRequest<'_>) -> anyhow::Result<()> {
    if request
        .cancel
        .is_some_and(|flag| flag.load(std::sync::atomic::Ordering::SeqCst))
        || request
            .build_cancel
            .is_some_and(crate::Cancel::is_cancelled)
    {
        return Err(anyhow::Error::new(ArtifactWriteCancelled));
    }
    Ok(())
}

fn load_inputs(
    store: &devmap_store::Store,
    request: &ConsumerArtifactRequest<'_>,
    artifact: &str,
) -> anyhow::Result<ArtifactInputs> {
    crate::artifact_load::load_artifact_inputs(store, artifact, &mut || {
        check_artifact_cancel(request).is_err()
    })?
    .ok_or_else(|| anyhow::Error::new(ArtifactWriteCancelled))
}

fn ensure_parent_dir(path: &Path) -> anyhow::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    Ok(())
}

fn run_hook_phase<T>(
    hooks: &mut dyn ArtifactHooks,
    label: &str,
    work: impl FnOnce() -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    let mut work = Some(work);
    let mut out: Option<T> = None;
    hooks.run_phase(label, &mut || {
        let f = work
            .take()
            .expect("ArtifactHooks::run_phase must invoke its closure at most once");
        out = Some(f()?);
        Ok(())
    })?;
    out.ok_or_else(|| anyhow::anyhow!("artifact phase {label:?} did not run"))
}

fn relative_guide_path(tree: &Path, absolute: &Path) -> String {
    let text = absolute
        .strip_prefix(tree)
        .unwrap_or(absolute)
        .to_string_lossy()
        .replace('\\', "/");
    text.strip_prefix("./").unwrap_or(&text).to_string()
}

/// The guides, and in `loaded` what rendering them read of the store, for the
/// artifacts that are rendered from the same generation next.
fn write_guides_for_mode(
    store: &devmap_store::Store,
    request: &ConsumerArtifactRequest<'_>,
    tree: &Path,
    generation: u32,
    loaded: &mut Option<(u32, ArtifactInputs)>,
) -> anyhow::Result<Vec<crate::guides::GuideOutcome>> {
    let map_rel = relative_guide_path(tree, &devmap_extract::paths::repo_map_path(tree));
    let graph_rel = relative_guide_path(tree, &devmap_extract::paths::code_graph_path(tree));
    let store_rel = relative_guide_path(tree, request.db);

    match request.guides {
        GuideRefreshMode::None => return Ok(Vec::new()),
        GuideRefreshMode::ExistingOnly => {
            if !crate::guides::has_existing_guides(tree, &map_rel) {
                return Ok(Vec::new());
            }
        }
        GuideRefreshMode::Explicit(_) => {}
    }

    check_artifact_cancel(request)?;
    let (_, inputs) = loaded.insert((generation, load_inputs(store, request, "guides")?));
    check_artifact_cancel(request)?;

    let placeholder = crate::FreshnessInfo {
        head_sha: String::new(),
        generation_id: 0,
        pending_count: 0,
        stamped: crate::StampedFreshness::default(),
    };
    let (_manifest, json_str) = crate::generate_manifest_with_edges_and_packages(
        &inputs.extractions,
        &inputs.analysis,
        placeholder,
        &inputs.edges,
        Some(tree),
        None,
        Some(&inputs.package_manifests),
    );
    let map: serde_json::Value = serde_json::from_str(&json_str)?;
    check_artifact_cancel(request)?;

    match request.guides {
        GuideRefreshMode::None => Ok(Vec::new()),
        GuideRefreshMode::Explicit(hand_written) => Ok(crate::guides::agent_guides(
            tree,
            &map,
            &map_rel,
            &graph_rel,
            &store_rel,
            hand_written,
            crate::guides::GuidePass::Write,
        )?),
        GuideRefreshMode::ExistingOnly => Ok(crate::guides::refresh_existing_agent_guides(
            tree,
            &map,
            &map_rel,
            &graph_rel,
            &store_rel,
            crate::guides::GuidePass::Write,
        )?),
    }
}

/// The file an output path names, for comparing two outputs before either
/// exists: the parent directory resolved as [`directory_identity`] does,
/// joined with the file name (a link at the name itself is replaced by the
/// write, not followed).
///
/// Limit: names that differ only in letter case, in the part that does not
/// exist yet or in the file name, compare unequal although a case-insensitive
/// file system would make them one file.
fn output_identity(path: &Path) -> std::path::PathBuf {
    match (path.parent(), path.file_name()) {
        (Some(parent), Some(name)) => directory_identity(parent).join(name),
        _ => directory_identity(path),
    }
}

/// A directory path resolved as far as it exists: the deepest existing
/// ancestor through the file system (links, `.` and `..` included), the rest
/// lexically. A `..` in the rest removes the previous component, or climbs
/// from the resolved ancestor, so two spellings of one directory that does
/// not exist yet compare equal. Nothing in the rest exists, so no link there
/// can be resolved.
fn directory_identity(path: &Path) -> std::path::PathBuf {
    use std::path::{Component, PathBuf};
    let path = if path.as_os_str().is_empty() {
        Path::new(".")
    } else {
        path
    };
    let parts: Vec<Component<'_>> = path.components().collect();
    for split in (0..=parts.len()).rev() {
        let prefix: PathBuf = parts[..split].iter().collect();
        let prefix = if prefix.as_os_str().is_empty() {
            PathBuf::from(".")
        } else {
            prefix
        };
        let Ok(mut resolved) = prefix.canonicalize() else {
            continue;
        };
        for part in &parts[split..] {
            match part {
                Component::CurDir => {}
                Component::ParentDir => {
                    resolved.pop();
                }
                other => resolved.push(other.as_os_str()),
            }
        }
        return resolved;
    }
    path.components()
        .filter(|part| !matches!(part, Component::CurDir))
        .collect()
}

/// Convenience wrapper for [`write_consumer_artifacts`] with [`NoopArtifactHooks`].
pub fn write_consumer_artifacts_default(
    store: &devmap_store::Store,
    request: ConsumerArtifactRequest<'_>,
) -> anyhow::Result<ConsumerArtifactOutcome> {
    write_consumer_artifacts(store, request, &mut NoopArtifactHooks)
}

/// Write `repo_map.json` (and optionally `code_graph.json`, compact graph, and
/// guides) from the store's current generation — or prove they are already
/// written and touch nothing.
///
/// Single deterministic writer shared by `devmap manifest`, `devmap build`,
/// and `devmap serve`.
pub fn write_consumer_artifacts(
    store: &devmap_store::Store,
    request: ConsumerArtifactRequest<'_>,
    hooks: &mut dyn ArtifactHooks,
) -> anyhow::Result<ConsumerArtifactOutcome> {
    check_artifact_cancel(&request)?;
    let gen_id = store.latest_generation_id()?.ok_or_else(|| {
        anyhow::anyhow!("manifest unavailable: build a persisted generation first")
    })?;
    let status = run_hook_phase(hooks, "artifacts:status", || {
        Ok(store.status(&request.db.display().to_string())?)
    })?;
    check_artifact_cancel(&request)?;
    let built_head = store
        .latest_generation_head()?
        .unwrap_or_else(|| devmap_store::UNAVAILABLE_HEAD.to_string());
    let repo_root = store.latest_repo_root()?.or_else(|| {
        request
            .path
            .canonicalize()
            .ok()
            .map(|root| root.to_string_lossy().into_owned())
    });

    let tree = repo_root
        .as_deref()
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| request.path.to_path_buf());

    let dest = crate::resolve_manifest_output(repo_root.as_deref(), request.output);
    let graph_dest = crate::resolve_manifest_output(repo_root.as_deref(), request.graph_output);
    let compact_dest = request
        .compact_graph_output
        .map(|destination| crate::resolve_manifest_output(repo_root.as_deref(), destination));
    // Two roles at one file would let the later write replace the earlier
    // while the stamp records both as current: refuse before writing anything.
    let mut requested: Vec<(&str, &Path)> = vec![("repo map", dest.as_path())];
    if request.include_code_graph {
        requested.push(("code graph", graph_dest.as_path()));
        if let Some(compact) = &compact_dest {
            requested.push(("compact code graph", compact.as_path()));
        }
    }
    for (index, (role, path)) in requested.iter().enumerate() {
        for (other_role, other_path) in &requested[..index] {
            if output_identity(path) == output_identity(other_path) {
                anyhow::bail!(
                    "the {other_role} and the {role} outputs name the same file ({}); give \
                     each output its own path",
                    path.display()
                );
            }
        }
    }

    let mut guide_inputs = None;
    let guides = write_guides_for_mode(store, &request, &tree, gen_id, &mut guide_inputs)?;
    check_artifact_cancel(&request)?;

    let (stamped, freshness_source, freshness_unavailable_reason, inventory_capped_from) =
        match request.supplied_stamps.clone() {
            Some(supplied) => (supplied, "caller", String::new(), None),
            None => {
                let file_hashes = run_hook_phase(hooks, "artifacts:file_hashes", || {
                    Ok(store.latest_file_hashes()?)
                })?;
                check_artifact_cancel(&request)?;
                let digests = run_hook_phase(hooks, "artifacts:freshness", || {
                    Ok(crate::freshness::compute_from_generation(
                        &tree,
                        &file_hashes,
                        request.inventory,
                    ))
                })?;
                check_artifact_cancel(&request)?;
                let source = if digests.unavailable_reason.is_empty() {
                    "kernel"
                } else {
                    "unavailable"
                };
                (
                    crate::StampedFreshness {
                        generated_head: digests.generated_head,
                        indexed_hash: digests.indexed_hash,
                        content_fingerprint: digests.content_fingerprint,
                    },
                    source,
                    digests.unavailable_reason,
                    digests.inventory_capped_from,
                )
            }
        };

    let mut inputs: BTreeMap<String, serde_json::Value> = BTreeMap::new();
    inputs.insert("generation_id".into(), gen_id.into());
    inputs.insert("pending_count".into(), status.pending_count.into());
    inputs.insert("built_head".into(), built_head.clone().into());
    inputs.insert("repo_root".into(), repo_root.clone().into());
    inputs.insert(
        "generated_head".into(),
        stamped.generated_head.clone().into(),
    );
    inputs.insert("indexed_hash".into(), stamped.indexed_hash.clone().into());
    inputs.insert(
        "content_fingerprint".into(),
        stamped.content_fingerprint.clone().into(),
    );
    inputs.insert("inventory_capped_from".into(), inventory_capped_from.into());
    inputs.insert(
        "code_graph_schema".into(),
        crate::CODE_GRAPH_SCHEMA_VERSION.into(),
    );
    inputs.insert(
        "churn_window_day".into(),
        crate::inventory::churn_window_day().into(),
    );
    inputs.insert(
        "compact".into(),
        match &compact_dest {
            Some(path) => path.to_string_lossy().into_owned().into(),
            None => serde_json::Value::Null,
        },
    );

    let stamp_generated_head = stamped.generated_head.clone();

    let stamp_path = artifact_stamp_path(request.db);
    let previous_stamp = ArtifactStamp::read(&stamp_path);
    let mut outputs: Vec<(&str, &Path)> = vec![("repo_map", dest.as_path())];
    if request.include_code_graph {
        outputs.push(("code_graph", graph_dest.as_path()));
        if let Some(compact) = &compact_dest {
            outputs.push(("compact_graph", compact.as_path()));
        }
    }
    let stamp_holds = run_hook_phase(hooks, "artifacts:stamp_check", || {
        Ok(previous_stamp.as_ref().is_some_and(|stamp| {
            if request.include_code_graph {
                stamp.still_current(&inputs, &outputs)
            } else {
                stamp.still_current_roles(&inputs, &outputs)
            }
        }))
    })?;
    if stamp_holds {
        return Ok(ConsumerArtifactOutcome {
            output: dest,
            graph_output: request.include_code_graph.then_some(graph_dest),
            compact_graph_output: if request.include_code_graph {
                compact_dest
            } else {
                None
            },
            generation_id: gen_id,
            artifacts_unchanged: true,
            guides,
            freshness_source,
            freshness_unavailable_reason,
        });
    }

    check_artifact_cancel(&request)?;
    let inputs_loaded = run_hook_phase(hooks, "artifacts:load", || {
        // The guides were rendered from this generation a moment ago. Read again
        // when the store has moved on since, so a guide never lends the
        // artifacts another generation's rows.
        match guide_inputs.take() {
            Some((generation, inputs)) if store.latest_generation_id()? == Some(generation) => {
                Ok(inputs)
            }
            _ => load_inputs(store, &request, "manifest"),
        }
    })?;
    check_artifact_cancel(&request)?;

    let freshness = crate::FreshnessInfo {
        head_sha: built_head,
        generation_id: gen_id,
        pending_count: status.pending_count,
        stamped,
    };
    let include_code_graph = request.include_code_graph;
    let want_compact = compact_dest.is_some();
    let (json_str, graph_json, compact_graph_json) =
        run_hook_phase(hooks, "artifacts:render", move || {
            // Moved in, so the inputs are gone before the write lays the graph
            // out beside the previous file.
            let ArtifactInputs {
                extractions,
                analysis,
                edges,
                package_manifests,
            } = inputs_loaded;
            let (_manifest, json_str) = crate::manifest::generate_manifest_with_edges_and_packages(
                &extractions,
                &analysis,
                freshness.clone(),
                &edges,
                Some(tree.as_path()),
                inventory_capped_from,
                Some(&package_manifests),
            );
            let (graph_json, compact_graph_json) = if include_code_graph {
                let (graph, compact) =
                    crate::code_graph::generate_code_graph_encodings_with_inventory_cap(
                        &extractions,
                        &analysis,
                        &edges,
                        &freshness,
                        repo_root.as_deref(),
                        want_compact,
                        inventory_capped_from,
                    )?;
                (Some(graph), compact)
            } else {
                (None, None)
            };
            Ok((json_str, graph_json, compact_graph_json))
        })?;
    check_artifact_cancel(&request)?;

    run_hook_phase(hooks, "artifacts:write", || {
        ensure_parent_dir(&dest)?;
        crate::write_manifest_atomically(&dest, &json_str, request.force)?;
        if let Some(graph_json) = &graph_json {
            ensure_parent_dir(&graph_dest)?;
            crate::write_verbose_code_graph_atomically(&graph_dest, graph_json, request.force)?;
        }
        if let (Some(destination), Some(json)) = (&compact_dest, &compact_graph_json) {
            ensure_parent_dir(destination)?;
            crate::write_code_graph_atomically(destination, json, request.force)?;
        }
        Ok(())
    })?;

    let mut note_message: Option<String> = None;
    run_hook_phase(hooks, "artifacts:stamp_write", || {
        match ArtifactStamp::of(inputs, stamp_generated_head, &outputs) {
            Ok(stamp) => {
                let stamp = if request.include_code_graph {
                    stamp
                } else {
                    stamp.with_preserved_outputs(previous_stamp.as_ref())
                };
                if let Err(error) = stamp.write(&stamp_path) {
                    note_message = Some(format!(
                        "  note: could not record the artifact stamp at {} ({error}); \
                         the next manifest will regenerate rather than skip",
                        stamp_path.display()
                    ));
                }
            }
            Err(error) => {
                note_message = Some(format!(
                    "  note: could not stat the artifacts just written ({error}); \
                     the next manifest will regenerate rather than skip"
                ));
            }
        }
        Ok(())
    })?;
    if let Some(message) = note_message {
        hooks.diagnostic(message);
    }

    Ok(ConsumerArtifactOutcome {
        output: dest,
        graph_output: request.include_code_graph.then_some(graph_dest),
        compact_graph_output: if request.include_code_graph {
            compact_dest
        } else {
            None
        },
        generation_id: gen_id,
        artifacts_unchanged: false,
        guides,
        freshness_source,
        freshness_unavailable_reason,
    })
}

#[cfg(all(test, feature = "parse"))]
pub(crate) mod test_support {
    use std::path::PathBuf;

    use crate::model::FreshnessInfo;
    use devmap_analyze::model::{
        AnalysisStatus, AnalysisSummary, CommunityReport, DeadSymbolReport,
    };

    pub(crate) fn freshness() -> FreshnessInfo {
        FreshnessInfo {
            head_sha: "abc123".to_string(),
            generation_id: 1,
            pending_count: 0,
            stamped: Default::default(),
        }
    }

    pub(crate) fn analysis(
        dead: Vec<DeadSymbolReport>,
        communities: Vec<CommunityReport>,
    ) -> AnalysisSummary {
        AnalysisSummary {
            // No discovery step ran over this hand-built corpus, so there is no
            // refusal count to report. `None` says that; `0` would claim a walk.
            discovery_refused_files: None,
            total_files: 0,
            total_symbols: 0,
            total_edges: 0,
            dead_symbols: dead,
            communities,
            status: AnalysisStatus::Ok,
            unresolved_calls: 0,
            clone_coverage: Default::default(),
            ..Default::default()
        }
    }

    pub(crate) fn empty_analysis() -> AnalysisSummary {
        analysis(Vec::new(), Vec::new())
    }

    pub(crate) fn tmp_scratch_dir(prefix: &str) -> PathBuf {
        crate::testdir::create(prefix)
    }

    pub(crate) fn tmp_artifact_file(prefix: &str, filename: &str, contents: &str) -> PathBuf {
        let dir = tmp_scratch_dir(prefix);
        let path = dir.join(filename);
        std::fs::write(&path, contents).unwrap();
        path
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn fp() -> ArtifactFingerprint {
        ArtifactFingerprint {
            generated_head: "abc123".into(),
            built_at: 1,
            fingerprint: "fp-test".into(),
        }
    }

    #[test]
    fn test_v14_atomic_write_and_fingerprint_skip() {
        // closes V14
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("devmap-artifact-{stamp}.html"));
        let html = format!("<!-- fingerprint:{} -->\n<p>artifact</p>", fp().fingerprint);
        assert!(write_atomic(&path, html.as_bytes()).unwrap());
        assert!(!should_regenerate(&path, &fp()));
        let fp2 = ArtifactFingerprint {
            fingerprint: "other".into(),
            ..fp()
        };
        assert!(should_regenerate(&path, &fp2));
        let _ = fs::remove_file(&path);
    }

    fn stamp_dir(tag: &str) -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "devmap-stamp-{tag}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&base).expect("temp dir");
        base
    }

    fn inputs(generation: u32) -> std::collections::BTreeMap<String, serde_json::Value> {
        let mut map = std::collections::BTreeMap::new();
        map.insert("generation_id".to_string(), generation.into());
        map.insert("content_fingerprint".to_string(), "c2:abc".into());
        map
    }

    #[test]
    fn the_engine_probe_reads_one_key_and_checks_the_whole_document() {
        let ours = CONSUMER_MAP_ENGINE;
        let pointer = "/meta/map_engine";
        for (json, want) in [
            (
                format!(
                    r#"{{"edges":[{{"a":[1,-2,0.5,null]}}],"meta":{{"x":{{}},"map_engine":"{ours}"}}}}"#
                ),
                Some(ours),
            ),
            (
                format!("{{\n \"m\\u0065ta\": {{\"map_engine\": \"{ours}\"}}}}  \n"),
                Some(ours),
            ),
            (
                r#"{"meta":{"map_engine":"python"}}"#.to_string(),
                Some("python"),
            ),
            // The last of a repeated key wins, as in a `Value`.
            (
                format!(r#"{{"meta":{{"map_engine":"{ours}"}},"meta":{{}}}}"#),
                None,
            ),
            (r#"{"meta":{"map_engine":7}}"#.to_string(), None),
            (r#"{"meta":["map_engine"]}"#.to_string(), None),
            (format!(r#"{{"map_engine":"{ours}"}}"#), None),
            (r#"["meta"]"#.to_string(), None),
            ("null".to_string(), None),
        ] {
            assert_eq!(
                string_at(&json, pointer).unwrap().as_deref(),
                want,
                "{json}"
            );
            let value: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(
                value.pointer(pointer).and_then(|v| v.as_str()),
                want,
                "{json}"
            );
        }
        for broken in [
            String::new(),
            format!(r#"{{"meta":{{"map_engine":"{ours}"}}"#),
            format!(r#"{{"meta":{{"map_engine":"{ours}"}}}} trailing"#),
            format!(r#"{{"meta":{{"map_engine":"{ours}"}},"nodes":[1,}}"#),
        ] {
            assert!(string_at(&broken, pointer).is_err(), "{broken}");
        }
    }

    /// Currency is false whenever it cannot be proved: no stamp, no store
    /// generation, an older generation, or an output that changed on disk.
    #[test]
    fn artifact_currency_is_proved_never_assumed() {
        let dir = stamp_dir("currency");
        let map = dir.join("repo_map.json");
        fs::write(&map, br#"{"map_engine":"devmap-rust"}"#).unwrap();
        let outputs = [("repo_map", map.as_path())];
        let stamp = ArtifactStamp::of(inputs(7), None, &outputs).unwrap();

        let current = ArtifactCurrency::of(Some(&stamp), Some(7));
        assert!(current.current, "{current:?}");
        assert_eq!(current.written_from_generation, Some(7));
        assert_eq!(current.reason, None);

        let lagging = ArtifactCurrency::of(Some(&stamp), Some(9));
        assert!(!lagging.current);
        let reason = lagging.reason.expect("a lag names its reason");
        assert!(reason.contains('7') && reason.contains('9'), "{reason}");

        assert!(!ArtifactCurrency::of(None, Some(7)).current);
        assert!(!ArtifactCurrency::of(Some(&stamp), None).current);

        fs::write(&map, br#"{"map_engine":"other"}"#).unwrap();
        let changed = ArtifactCurrency::of(Some(&stamp), Some(7));
        assert!(!changed.current, "an edited output is not the one written");
        assert_eq!(changed.outputs.get("repo_map"), Some(&false));
    }

    /// The whole point of the sidecar: after a write, the same inputs skip; any
    /// change to an input, or to an artifact on disk, does not.
    #[test]
    fn the_artifact_stamp_skips_only_when_every_question_answers_the_same() {
        let dir = stamp_dir("current");
        let map = dir.join("repo_map.json");
        let graph = dir.join("code_graph.json");
        let sidecar = dir.join("devmap.sqlite.artifacts.json");
        fs::write(&map, br#"{"map_engine":"devmap-rust"}"#).unwrap();
        fs::write(&graph, br#"{"meta":{}}"#).unwrap();
        let outputs = [("repo_map", map.as_path()), ("code_graph", graph.as_path())];

        // Nothing written yet: there is no stamp, so nothing may be skipped.
        assert!(ArtifactStamp::read(&sidecar).is_none());

        ArtifactStamp::of(inputs(7), Some("abc123".to_string()), &outputs)
            .unwrap()
            .write(&sidecar)
            .unwrap();
        let stamp = ArtifactStamp::read(&sidecar).expect("the stamp reads back");
        assert!(stamp.still_current(&inputs(7), &outputs));

        // A moved generation is a different artifact.
        assert!(!stamp.still_current(&inputs(8), &outputs));

        // An input this run does not know about must not compare equal to a
        // stamp that never carried it.
        let mut extra = inputs(7);
        extra.insert("pending_count".to_string(), 3.into());
        assert!(!stamp.still_current(&extra, &outputs));

        // A role that moved to a different file is a different artifact set,
        // even when both paths still stat exactly as recorded.
        let swapped = [("repo_map", graph.as_path()), ("code_graph", map.as_path())];
        assert!(!stamp.still_current(&inputs(7), &swapped));

        // An artifact edited or replaced under us is not the one we wrote.
        fs::write(&graph, br#"{"meta":{"tampered":true}}"#).unwrap();
        assert!(!stamp.still_current(&inputs(7), &outputs));

        // …and one that is simply gone certainly is not.
        fs::remove_file(&graph).unwrap();
        assert!(!stamp.still_current(&inputs(7), &outputs));

        let _ = fs::remove_dir_all(&dir);
    }

    /// A corrupt, truncated or foreign-layout sidecar must read as "no stamp",
    /// never as a stamp that happens to match.
    #[test]
    fn an_unreadable_stamp_is_a_miss_not_a_match() {
        let dir = stamp_dir("corrupt");
        let sidecar = dir.join("stamp.json");
        for body in [
            "".as_bytes(),
            b"not json at all",
            br#"{"version": 999, "writer": "x", "inputs": {}, "outputs": []}"#,
            br#"{"version": 1, "writer": "x"}"#,
            // The version-2 layout: string inputs, no engine, no roles. It is a
            // miss, so the artifacts regenerate once and the next stamp is
            // readable — rather than being read as a stamp whose engine and
            // roles happen to be absent.
            br#"{"version": 2, "writer": "x",
                 "inputs": {"generation_id": "7"},
                 "outputs": [{"path": "/tmp/repo_map.json", "len": 2,
                              "mtime_ns": 1, "ino": 1, "ctime_ns": 1}]}"#,
        ] {
            fs::write(&sidecar, body).unwrap();
            assert!(
                ArtifactStamp::read(&sidecar).is_none(),
                "must not parse: {}",
                String::from_utf8_lossy(body)
            );
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// A stamp written by another binary is not this binary's evidence.
    #[test]
    fn a_stamp_from_a_different_writer_never_matches() {
        let dir = stamp_dir("writer");
        let artifact = dir.join("repo_map.json");
        fs::write(&artifact, b"{}").unwrap();
        let outputs = [("repo_map", artifact.as_path())];
        let mut stamp = ArtifactStamp::of(inputs(1), None, &outputs).unwrap();
        assert!(stamp.still_current(&inputs(1), &outputs));
        stamp.writer = "/some/other/devmap:123:456".to_string();
        assert!(!stamp.still_current(&inputs(1), &outputs));
        let _ = fs::remove_dir_all(&dir);
    }

    /// A stamp naming an engine that is not this kernel's is not this kernel's
    /// evidence either.
    ///
    /// `map_engine` is what a consumer reads out of the sidecar *instead of*
    /// parsing the artifact, so a stamp whose engine has been edited must not
    /// go on authorising skips: the skip is what keeps the artifacts — and the
    /// engine they declare — on disk unexamined.
    #[test]
    fn a_stamp_naming_another_engine_never_matches() {
        let dir = stamp_dir("engine");
        let artifact = dir.join("repo_map.json");
        fs::write(&artifact, b"{}").unwrap();
        let outputs = [("repo_map", artifact.as_path())];
        let mut stamp = ArtifactStamp::of(inputs(1), None, &outputs).unwrap();
        assert_eq!(stamp.map_engine, CONSUMER_MAP_ENGINE);
        assert!(stamp.still_current(&inputs(1), &outputs));
        stamp.map_engine = "some-other-mapper".to_string();
        assert!(!stamp.still_current(&inputs(1), &outputs));
        let _ = fs::remove_dir_all(&dir);
    }

    /// The record for a role is found by role, and it is the one that answers
    /// for the file on disk.
    #[test]
    fn a_consumer_reads_an_artifact_by_role_and_checks_it_against_disk() {
        let dir = stamp_dir("role");
        let map = dir.join("repo_map.json");
        let graph = dir.join("code_graph.json");
        fs::write(&map, br#"{"map_engine":"devmap-rust"}"#).unwrap();
        fs::write(&graph, br#"{"meta":{}}"#).unwrap();
        let outputs = [("repo_map", map.as_path()), ("code_graph", graph.as_path())];
        let stamp = ArtifactStamp::of(inputs(1), None, &outputs).unwrap();

        let record = stamp.record("code_graph").expect("the role is described");
        assert_eq!(record.path, graph.to_string_lossy());
        assert!(record.still_describes_disk());
        assert!(stamp.record("no_such_role").is_none());

        // Once the file moves, the stamp no longer answers for it — which is
        // what stops a consumer quoting an engine for bytes it never saw.
        fs::write(&graph, br#"{"meta":{"tampered":true}}"#).unwrap();
        assert!(!stamp
            .record("code_graph")
            .expect("still described")
            .still_describes_disk());
        let _ = fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod concurrency_tests {
    use super::*;
    use std::sync::Arc;
    use std::thread;

    /// Concurrent writers to one artifact must all succeed.
    ///
    /// `path.with_extension("tmp")` gave every writer the same temp name: the
    /// first rename moved it away and the rest failed with ENOENT. Measured
    /// through the CLI at 24-way concurrency, **8 of 24** `dev map` workers died
    /// in `manifest` with `No such file or directory (os error 2)`. The store
    /// itself was already safe (SC28); this was the last unguarded writer.
    ///
    /// Threads, not processes, so the test is cheap — the pid component of the
    /// temp name is constant here, which means this exercises exactly the
    /// same-process collision the sequence counter exists to prevent.
    #[test]
    fn concurrent_writers_to_one_artifact_all_succeed() {
        let dir = tempdir();
        let target = Arc::new(dir.join("repo_map.json"));

        let handles: Vec<_> = (0..16)
            .map(|worker| {
                let target = Arc::clone(&target);
                thread::spawn(move || {
                    let body = format!("{{\"worker\": {worker}}}");
                    write_atomic(&target, body.as_bytes())
                })
            })
            .collect();

        for (worker, handle) in handles.into_iter().enumerate() {
            let outcome = handle.join().expect("writer panicked");
            assert!(
                outcome.is_ok(),
                "writer {worker} failed: {:?}",
                outcome.err()
            );
        }

        // Exactly one payload survives, and it is one a writer actually wrote —
        // never a truncated or interleaved file.
        let final_text = fs::read_to_string(target.as_path()).expect("artifact must exist");
        assert!(
            (0..16).any(|worker| final_text == format!("{{\"worker\": {worker}}}")),
            "surviving artifact is not any writer's complete payload: {final_text}"
        );

        // No temp file may outlive the write; a stray one is what the next run
        // would trip over.
        let strays: Vec<_> = fs::read_dir(&dir)
            .expect("readable dir")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .filter(|name| name.contains(".tmp"))
            .collect();
        assert!(strays.is_empty(), "temp files left behind: {strays:?}");
    }

    fn tempdir() -> std::path::PathBuf {
        let base = std::env::temp_dir().join(format!(
            "devmap-artifacts-{}-{}",
            std::process::id(),
            WRITE_SEQUENCE.load(std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir_all(&base).expect("temp dir");
        base
    }
}

/// The clone-and-patch route of `write_atomic`: copy-on-write staging, bounded
/// rewrites, and a torn write that leaves the old artifact whole.
#[cfg(all(test, unix))]
mod patch_tests {
    use super::*;
    use devmap_extract::safe_fs::{Access, Creation, PinnedDir};
    use std::ffi::OsStr;

    const BLOCKS: usize = 40;

    fn scratch(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "devmap-patch-{tag}-{}-{}",
            std::process::id(),
            WRITE_SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    /// Bytes that differ from block to block, so a mis-aligned write is seen.
    fn pattern(blocks: usize) -> Vec<u8> {
        (0..blocks * SHARE_BLOCK_BYTES)
            .map(|i| ((i / 7) as u8) ^ ((i / SHARE_BLOCK_BYTES) as u8).wrapping_mul(31))
            .collect()
    }

    /// Whether this filesystem can clone at all. Where it cannot, a test does
    /// not pass vacuously: it takes [`no_clone_arm`], which proves the other
    /// half of the contract, and says so.
    fn clones_here(dir: &std::path::Path) -> bool {
        let probe = dir.join("probe-source");
        fs::write(&probe, pattern(2)).unwrap();
        let parent = PinnedDir::open(dir, false).unwrap();
        let source = parent
            .open_file(OsStr::new("probe-source"), Access::Read, Creation::Never)
            .unwrap();
        let cloned = parent
            .clone_file_to_child(&source, OsStr::new("probe-clone"))
            .is_ok();
        let _ = fs::remove_file(dir.join("probe-clone"));
        let _ = fs::remove_file(&probe);
        cloned
    }

    /// What a filesystem without reflinks must do instead: the clone route
    /// declines, leaves nothing behind, and the artifact is published whole.
    fn no_clone_arm(dir: &std::path::Path) {
        eprintln!(
            "{} has no copy-on-write clone: asserting the whole-file fallback instead",
            dir.display()
        );
        let path = dir.join("graph.json");
        let old = pattern(BLOCKS);
        fs::write(&path, &old).unwrap();
        let mut new = old.clone();
        new[9 * SHARE_BLOCK_BYTES] ^= 0x55;
        assert!(
            stage(dir, &new).is_none(),
            "no clone: the route must decline"
        );
        assert!(write_atomic(&path, &new).unwrap());
        assert_eq!(fs::read(&path).unwrap(), new);
        let names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["graph.json".to_string()]);
        fs::remove_dir_all(dir).unwrap();
    }

    fn stage(dir: &std::path::Path, content: &[u8]) -> Option<std::ffi::OsString> {
        let parent = PinnedDir::open(dir, false).unwrap();
        stage_by_patching(&parent, OsStr::new("graph.json"), content)
    }

    fn bytes_written() -> u64 {
        CLONE_BYTES_WRITTEN.with(|n| n.get())
    }

    #[test]
    fn only_the_blocks_that_differ_are_written_and_the_target_is_untouched() {
        let dir = scratch("bounded");
        if !clones_here(&dir) {
            return no_clone_arm(&dir);
        }
        let old = pattern(BLOCKS);
        fs::write(dir.join("graph.json"), &old).unwrap();
        let mut new = old.clone();
        new[5 * SHARE_BLOCK_BYTES + 17] ^= 0xff;
        new[6 * SHARE_BLOCK_BYTES] ^= 0x01;
        new[30 * SHARE_BLOCK_BYTES + 4095] ^= 0x80;
        let written = bytes_written();
        let staged = stage(&dir, &new).expect("a clone is available, so the route applies");
        // Blocks 5, 6 and 30: one write for the adjacent pair, one for the other.
        assert_eq!(bytes_written() - written, 3 * SHARE_BLOCK_BYTES as u64);
        assert_eq!(fs::read(dir.join(&staged)).unwrap(), new);
        // Not renamed yet: a crash here leaves the old artifact whole.
        assert_eq!(fs::read(dir.join("graph.json")).unwrap(), old);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_shorter_and_a_longer_replacement_are_both_exact() {
        let dir = scratch("resize");
        if !clones_here(&dir) {
            return no_clone_arm(&dir);
        }
        let old = pattern(BLOCKS);
        fs::write(dir.join("graph.json"), &old).unwrap();
        let shorter = old[..old.len() - 3 * SHARE_BLOCK_BYTES - 100].to_vec();
        let staged = stage(&dir, &shorter).expect("route applies");
        assert_eq!(fs::read(dir.join(&staged)).unwrap(), shorter);
        let mut longer = old.clone();
        longer.extend_from_slice(&pattern(3));
        longer.extend_from_slice(b"tail");
        let written = bytes_written();
        let staged = stage(&dir, &longer).expect("route applies");
        assert_eq!(fs::read(dir.join(&staged)).unwrap(), longer);
        // Only the appended region was written; the shared prefix was not.
        assert_eq!(
            bytes_written() - written,
            (longer.len() - old.len()) as u64,
            "appending must not rewrite the shared prefix"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn write_atomic_publishes_the_new_bytes_through_the_clone_route() {
        let dir = scratch("publish");
        if !clones_here(&dir) {
            return no_clone_arm(&dir);
        }
        let path = dir.join("graph.json");
        let old = pattern(BLOCKS);
        fs::write(&path, &old).unwrap();
        let mut new = old.clone();
        new[9 * SHARE_BLOCK_BYTES] ^= 0x55;
        let before = CLONE_ROUTE_PUBLICATIONS.with(|count| count.get());
        assert!(write_atomic(&path, &new).unwrap());
        assert_eq!(
            CLONE_ROUTE_PUBLICATIONS.with(|count| count.get()),
            before + 1,
            "the publication must have gone through the clone route"
        );
        assert_eq!(fs::read(&path).unwrap(), new);
        assert!(
            !write_atomic(&path, &new).unwrap(),
            "unchanged writes nothing"
        );
        // No temporary survives a successful publication.
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["graph.json".to_string()]);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_small_or_missing_target_is_written_whole() {
        let dir = scratch("whole");
        // Missing.
        assert!(stage(&dir, &pattern(BLOCKS)).is_none());
        // Below the threshold.
        fs::write(dir.join("graph.json"), b"tiny").unwrap();
        assert!(stage(&dir, &pattern(BLOCKS)).is_none());
        let path = dir.join("graph.json");
        assert!(write_atomic(&path, &pattern(BLOCKS)).unwrap());
        assert_eq!(fs::read(&path).unwrap(), pattern(BLOCKS));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_symlinked_target_is_refused_and_leaves_no_temporary() {
        let dir = scratch("symlink");
        let old = pattern(BLOCKS);
        // A symlinked name is refused by the pinned open: the route reports "did
        // not apply" and creates no temporary.
        std::os::unix::fs::symlink(dir.join("elsewhere"), dir.join("graph.json")).unwrap();
        assert!(stage(&dir, &old).is_none());
        let leftovers = fs::read_dir(&dir)
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .ends_with(".tmp")
            })
            .count();
        assert_eq!(leftovers, 0);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn file_area_normalizes_parents_and_root_files() {
        assert_eq!(file_area("README.md"), ".");
        assert_eq!(file_area("./README.md"), ".");
        assert_eq!(file_area("src/lib.rs"), "src");
        assert_eq!(
            file_area("rust/devmap-query/src/lib.rs"),
            "rust/devmap-query/src"
        );
        #[cfg(windows)]
        assert_eq!(file_area(r"pkg\sub\mod.rs"), "pkg/sub");
    }

    #[test]
    fn write_consumer_artifact_checks_json_pointer_engine_marker() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-consumer-art-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();

        let foreign = dir.join("code_graph.json");
        fs::write(&foreign, r#"{"meta":{"other":"python"}}"#).unwrap();
        let err = write_consumer_artifact(
            &foreign,
            br#"{"meta":{"map_engine":"devmap-rust"}}"#,
            false,
            "/meta/map_engine",
            "code graph",
        )
        .unwrap_err();
        assert!(
            err.to_string().contains("non-devmap-rust code graph"),
            "err={err}"
        );

        assert!(write_consumer_artifact(
            &foreign,
            br#"{"meta":{"map_engine":"devmap-rust"}}"#,
            true,
            "/meta/map_engine",
            "code graph"
        )
        .unwrap());
        assert!(!write_consumer_artifact(
            &foreign,
            br#"{"meta":{"map_engine":"devmap-rust"}}"#,
            false,
            "/meta/map_engine",
            "code graph"
        )
        .unwrap());

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn artifact_stamp_preserves_older_sibling_generations_and_reports_lag() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-stamp-mixed-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let repo_map = dir.join("repo_map.json");
        let code_graph = dir.join("code_graph.json");
        fs::write(&repo_map, b"{\"gen\":1}").unwrap();
        fs::write(&code_graph, b"{\"gen\":1}").unwrap();

        let mut inputs_v1 = BTreeMap::new();
        inputs_v1.insert("generation_id".to_string(), serde_json::json!(5));
        let stamp_v1 = ArtifactStamp::of(
            inputs_v1.clone(),
            Some("head-1".to_string()),
            &[("repo_map", &repo_map), ("code_graph", &code_graph)],
        )
        .unwrap();
        assert!(stamp_v1.still_current(
            &inputs_v1,
            &[("repo_map", &repo_map), ("code_graph", &code_graph)]
        ));
        let currency_v1 = ArtifactCurrency::of(Some(&stamp_v1), Some(5));
        assert!(currency_v1.current);
        assert_eq!(currency_v1.lag_generations, Some(0));
        assert_eq!(currency_v1.output_generations.get("repo_map"), Some(&5));
        assert_eq!(currency_v1.output_generations.get("code_graph"), Some(&5));

        // Legacy stamp JSON without per-record `generation_id` falls back to inputs["generation_id"].
        let mut legacy = stamp_v1.clone();
        for record in &mut legacy.outputs {
            record.generation_id = None;
        }
        let legacy_currency = ArtifactCurrency::of(Some(&legacy), Some(8));
        assert!(!legacy_currency.current);
        assert_eq!(legacy_currency.written_from_generation, Some(5));
        assert_eq!(legacy_currency.lag_generations, Some(3));
        assert!(legacy_currency
            .reason
            .as_deref()
            .unwrap()
            .contains("devmap build --repo-map"));

        // Refresh only repo_map at generation 10 while preserving code_graph at generation 5.
        fs::write(&repo_map, b"{\"gen\":10}").unwrap();
        let mut inputs_v2 = BTreeMap::new();
        inputs_v2.insert("generation_id".to_string(), serde_json::json!(10));
        let stamp_v2 = ArtifactStamp::of(
            inputs_v2.clone(),
            Some("head-2".to_string()),
            &[("repo_map", &repo_map)],
        )
        .unwrap()
        .with_preserved_outputs(Some(&stamp_v1));

        // repo_map alone is current for `--repo-map`, but full `--manifest` must NOT skip.
        assert!(stamp_v2.still_current_roles(&inputs_v2, &[("repo_map", &repo_map)]));
        assert!(!stamp_v2.still_current(
            &inputs_v2,
            &[("repo_map", &repo_map), ("code_graph", &code_graph)]
        ));

        let mixed = ArtifactCurrency::of(Some(&stamp_v2), Some(10));
        assert!(!mixed.current);
        assert_eq!(mixed.written_from_generation, Some(5));
        assert_eq!(mixed.store_generation, Some(10));
        assert_eq!(mixed.lag_generations, Some(5));
        assert_eq!(mixed.output_generations.get("repo_map"), Some(&10));
        assert_eq!(mixed.output_generations.get("code_graph"), Some(&5));
        let reason = mixed.reason.as_deref().unwrap();
        assert!(reason.contains("code_graph"), "{reason}");
        assert!(
            reason.contains("repo_map is current at generation 10"),
            "{reason}"
        );
        assert!(reason.contains("5 generation(s) behind"), "{reason}");

        // Store rebuilt at lower generation: lag is None and must not claim "0 generation(s) behind".
        let reset = ArtifactCurrency::of(Some(&stamp_v1), Some(2));
        assert!(!reset.current);
        assert_eq!(reset.lag_generations, None);
        assert!(!reset.reason.as_deref().unwrap().contains("behind"));

        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn capped_inventory_stamp_is_never_current_or_skippable() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-capped-stamp-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let repo_map = dir.join("repo_map.json");
        fs::write(&repo_map, b"{\"ok\":true}").unwrap();

        let mut inputs = BTreeMap::new();
        inputs.insert("generation_id".to_string(), serde_json::json!(7));
        inputs.insert("inventory_capped_from".to_string(), serde_json::json!(42));

        let stamp = ArtifactStamp::of(
            inputs.clone(),
            Some("head-1".to_string()),
            &[("repo_map", &repo_map)],
        )
        .unwrap();

        assert!(!stamp.still_current(&inputs, &[("repo_map", &repo_map)]));
        assert!(!stamp.still_current_roles(&inputs, &[("repo_map", &repo_map)]));

        let currency = ArtifactCurrency::of(Some(&stamp), Some(7));
        assert!(!currency.current, "capped stamp must never report current");
        let reason = currency.reason.as_deref().unwrap_or("");
        assert!(
            reason.contains("inventory_capped_from"),
            "reason must name inventory_capped_from: {reason}"
        );

        fs::remove_dir_all(&dir).unwrap();
    }
}

fn is_inventory_capped(inputs: &BTreeMap<String, serde_json::Value>) -> bool {
    inputs
        .get("inventory_capped_from")
        .is_some_and(|value| !value.is_null())
}

#[cfg(test)]
#[cfg(feature = "parse")]
mod existing_guide_tests {
    use super::*;

    /// The background refresh (`GuideRefreshMode::ExistingOnly`) must still
    /// publish the map when an existing guide cannot be read; the guide is
    /// reported as refused instead of failing the whole refresh.
    #[test]
    fn an_unreadable_existing_guide_does_not_block_the_background_map_refresh() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-existing-guide-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        let dir = dir.canonicalize().unwrap();
        let source = "def helper(x):\n    return x + 1\n";
        fs::write(dir.join("lib.py"), source).unwrap();
        // Not UTF-8: the guide reader refuses it.
        let agents = dir.join("AGENTS.md");
        fs::write(&agents, [0xff, 0xfe, b'#', b'\n']).unwrap();

        let db = dir.join("devmap-test.sqlite");
        let store = devmap_store::Store::open(&db).unwrap();
        let extractions = vec![devmap_extract::extract_file("lib.py", source)];
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&extractions);
        let resolved = resolver.resolve_all(&extractions).unwrap();
        let analysis = devmap_analyze::analyze(&extractions, &resolved);
        store
            .save_generation_with_metadata(
                &extractions,
                &resolved,
                &analysis,
                devmap_store::GenerationWriteOpts {
                    repo_root: Some(dir.to_string_lossy().into_owned()),
                    ..Default::default()
                },
                "unavailable",
            )
            .unwrap();

        let output = dir.join("out/repo_map.json");
        let graph_output = dir.join("out/code_graph.json");
        let outcome = write_consumer_artifacts_default(
            &store,
            ConsumerArtifactRequest {
                path: &dir,
                db: &db,
                output: &output,
                graph_output: &graph_output,
                compact_graph_output: None,
                include_code_graph: false,
                force: false,
                supplied_stamps: None,
                inventory: crate::freshness::InventoryLimits::default(),
                guides: GuideRefreshMode::ExistingOnly,
                cancel: None,
                build_cancel: None,
            },
        )
        .expect("an unreadable guide must not fail the map refresh");

        assert!(output.is_file(), "repo_map.json was not written");
        let agents_outcome = outcome
            .guides
            .iter()
            .find(|o| o.path == agents)
            .expect("AGENTS.md outcome");
        assert!(
            matches!(
                agents_outcome.disposition,
                crate::guides::GuideDisposition::Refused(_)
            ),
            "{:?}",
            agents_outcome.disposition
        );
        assert_eq!(fs::read(&agents).unwrap(), vec![0xff, 0xfe, b'#', b'\n']);

        drop(store);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Two outputs at one path would let the later write replace the earlier
    /// one while the stamp records both as current. The writer refuses before
    /// it writes anything.
    #[test]
    fn two_outputs_at_one_path_are_refused_before_any_write() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-same-output-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("out")).unwrap();
        let dir = dir.canonicalize().unwrap();
        let source = "def helper(x):\n    return x + 1\n";
        fs::write(dir.join("lib.py"), source).unwrap();

        let db = dir.join("devmap-test.sqlite");
        let store = devmap_store::Store::open(&db).unwrap();
        let extractions = vec![devmap_extract::extract_file("lib.py", source)];
        let mut resolver = devmap_resolve::Resolver::new();
        resolver.index_extractions(&extractions);
        let resolved = resolver.resolve_all(&extractions).unwrap();
        let analysis = devmap_analyze::analyze(&extractions, &resolved);
        store
            .save_generation_with_metadata(
                &extractions,
                &resolved,
                &analysis,
                devmap_store::GenerationWriteOpts {
                    repo_root: Some(dir.to_string_lossy().into_owned()),
                    ..Default::default()
                },
                "unavailable",
            )
            .unwrap();

        let request = |output: &'_ Path, graph_output: &'_ Path| {
            write_consumer_artifacts_default(
                &store,
                ConsumerArtifactRequest {
                    path: &dir,
                    db: &db,
                    output,
                    graph_output,
                    compact_graph_output: None,
                    include_code_graph: true,
                    force: true,
                    supplied_stamps: None,
                    inventory: crate::freshness::InventoryLimits::default(),
                    guides: GuideRefreshMode::None,
                    cancel: None,
                    build_cancel: None,
                },
            )
        };

        // The same file, spelled once absolute and once relative to the root.
        let output = dir.join("out/artifact.json");
        let error = request(&output, Path::new("out/./artifact.json"))
            .expect_err("one path for both outputs must be refused");
        assert!(
            error.to_string().contains("same file"),
            "unexpected error: {error}"
        );
        assert!(!output.exists(), "an output was written before the refusal");
        assert!(
            !artifact_stamp_path(&db).exists(),
            "a stamp was written for refused outputs"
        );

        // Distinct paths still write both.
        // The same not-yet-existing file, spelled through a `..` under a
        // directory that does not exist yet: creating the directories would
        // make both spellings one file.
        let fresh = dir.join("new/map.json");
        let error = request(&fresh, Path::new("new/sub/../map.json"))
            .expect_err("one not-yet-existing path for both outputs must be refused");
        assert!(
            error.to_string().contains("same file"),
            "unexpected error: {error}"
        );
        assert!(
            !dir.join("new").exists(),
            "a directory was created before the refusal"
        );

        let graph_output = dir.join("out/code_graph.json");
        request(&output, &graph_output).expect("distinct outputs are written");
        assert!(output.is_file() && graph_output.is_file());

        drop(store);
        let _ = fs::remove_dir_all(&dir);
    }

    /// Two spellings of one path whose directories do not exist yet compare
    /// equal: the deepest existing ancestor is resolved through the file
    /// system and the rest is normalised lexically, with a `..` that climbs
    /// past the missing part continuing from the resolved ancestor.
    #[cfg(unix)]
    #[test]
    fn output_identity_normalises_the_part_that_does_not_exist_yet() {
        let dir = std::env::temp_dir().join(format!(
            "devmap-output-identity-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(dir.join("real/deep")).unwrap();
        let dir = dir.canonicalize().unwrap();
        std::os::unix::fs::symlink(dir.join("real/deep"), dir.join("link")).unwrap();

        let same =
            |a: &str, b: &str| output_identity(&dir.join(a)) == output_identity(&dir.join(b));

        // `..` inside the missing part.
        assert!(same("new/map.json", "new/sub/../map.json"));
        assert!(same("new/map.json", "new/./sub/.././map.json"));
        // `..` that climbs out of the missing part into the existing ancestor.
        assert!(same("map.json", "new/../map.json"));
        assert!(same("map.json", "new/sub/../../map.json"));
        // `..` that climbs past the missing part continues from the resolved
        // link target, not from the link's lexical parent.
        assert!(same("real/m.json", "link/missing/../../m.json"));
        assert!(!same("m.json", "link/missing/../../m.json"));
        // Distinct files stay distinct.
        assert!(!same("new/map.json", "new/sub/map.json"));
        assert!(!same("new/a.json", "new/sub/../b.json"));

        let _ = fs::remove_dir_all(&dir);
    }
}
