//! Copy-on-Write directory and build-cache cloning.
//!
//! AI coding agents parallelize across linked worktrees, but duplicating
//! multi-gigabyte dependency trees (`node_modules`) burns disk space and
//! stalls launches on repeated installations, and a fresh Cargo `target/`
//! recompiles every dependency. This module clones them:
//! - macOS: APFS `copyfile(3)` with `COPYFILE_CLONE | COPYFILE_RECURSIVE`.
//! - Linux: `ioctl(FICLONE)` on files across directory hierarchy (btrfs, XFS).
//! - Windows / Fallback: Bounded recursive copy when CoW is unsupported.
//!
//! A copy is whole or absent. It is made under a staging name beside the
//! destination and renamed into place only once every entry was copied; a
//! bound reached, an unreadable entry or a failed write removes the staging
//! tree and reports the failure. A half-copied `node_modules` used to be
//! reported as success, and because its directory then existed, never
//! repaired.
//!
//! Cargo's `target/` is cloned only by a real clone (never byte-copied: a
//! byte copy of a build directory costs the disk the clone was meant to
//! save), only while no anchor build holds a cargo lock (`.cargo-lock`, and in cargo >= 1.100 `.cargo-build-lock` / `.cargo-artifact-lock`), and with the
//! anchor's absolute paths in recorded build-script output rewritten to the
//! clone's. Registry and git crates' fingerprints carry no workspace path,
//! so the worktree reuses their compiled artifacts; path crates rebuild.

use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use std::ffi::CString;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Instant;

use crate::sysload::{free_bytes, FreeSpace, LowDisk, LowDiskCause, Reading, Why, LOW_DISK_FLOOR};

/// Deepest directory nesting one copy accepts. pnpm and nested npm installs
/// go well past a dozen levels (`.pnpm/<pkg>/node_modules/@scope/<pkg>/...`).
pub const MAX_COW_DEPTH: usize = 64;
/// Most entries (files, directories and links) one copy accepts. A large
/// `node_modules` holds a few hundred thousand.
pub const MAX_COW_ENTRIES: usize = 1_000_000;
/// Most bytes one copy may physically write. A clone writes none; a tree this
/// filesystem can only byte-copy (ext4, NTFS, a non-APFS volume) writes its
/// whole size, which sixteen lanes of a few gigabytes each turns into a full
/// disk.
pub const MAX_COW_BYTES: u64 = 8 << 30;

/// Free space is read again after a byte-copy has written this many bytes, so
/// a volume that fills during a long copy ends it instead of being read once
/// beforehand and trusted.
pub const RECHECK_EVERY_BYTES: u64 = 64 << 20;

/// The bounds one copy runs under. A tree past any is not copied at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CowCaps {
    pub max_depth: usize,
    pub max_entries: usize,
    /// Bytes the copy may write by byte-copying (cloned files cost none).
    pub max_bytes: u64,
    /// The destination volume's block size, when a caller knows it (a test
    /// injecting a volume that rounds differently). `None` reads it from the
    /// destination.
    pub block_size: Option<u64>,
}

impl CowCaps {
    pub const DEFAULT: CowCaps = CowCaps {
        max_depth: MAX_COW_DEPTH,
        max_entries: MAX_COW_ENTRIES,
        max_bytes: MAX_COW_BYTES,
        block_size: None,
    };
}

/// Cache directories cloned by default, each only where the worktree's git
/// ignore rules cover it. `node_modules` and `.turbo` hold no absolute path
/// of the checkout they were made in. Cargo's `target/` reuses compiled
/// registry and git dependencies (their fingerprints name no workspace
/// path); the paths it does record — build-script output — are rewritten
/// for the clone, and it is cloned only by a real clone (see
/// [`CARGO_TARGET_DIR`]). `build/` and `dist/` are not caches: a stale
/// `dist/` would be embedded by the next bundling build. `vendor/` is often
/// tracked.
pub const STANDARD_CACHE_DIRS: &[&str] = &["node_modules", ".turbo", CARGO_TARGET_DIR];

/// Cargo's build directory. Cloned only when every file can be cloned (APFS
/// `clonefile`, or FICLONE on each file), never byte-copied; skipped, with
/// the reason reported, while an anchor build holds a cargo lock in it (see `CARGO_LOCK_FILES`).
pub const CARGO_TARGET_DIR: &str = "target";

/// Profile directories (`target/debug`, `target/release`, ...) whose
/// `.cargo-lock` a target clone takes. Far above any real target directory.
const MAX_TARGET_PROFILES: usize = 256;

/// Largest recorded build-script output rewritten for a target clone. Real
/// ones are a few kilobytes of `cargo:` lines.
const MAX_BUILD_OUTPUT: u64 = 16 * 1024 * 1024;

/// Build scripts' directories under one profile's `build/` the rewrite
/// visits; past it the target clone fails rather than leave some unrewritten.
const MAX_BUILD_SCRIPTS: usize = 100_000;

/// Python virtual environments. `python -m venv` writes its own absolute path
/// into `bin/activate`, `pyvenv.cfg` and every script's shebang, so a copy
/// runs the anchor's interpreter and installs into the anchor's environment.
/// Cloned only when a caller opts in.
pub const VIRTUALENV_DIRS: &[&str] = &[".venv", "venv"];

/// Which caches [`reflink_ignored_caches`] considers, the bounds each copy
/// runs under, and how free space on the worktree's volume is read.
#[derive(Debug, Clone, Copy)]
pub struct CacheSelection {
    pub include_virtualenvs: bool,
    pub caps: CowCaps,
    pub free_space: FreeSpace,
    /// Linked worktrees of the anchor's repository that may hold a cloned
    /// Cargo `target` at once; 0 is no limit. At the limit the new worktree
    /// gets none and `CacheReport::clone_budget` says why. Zero here; real
    /// worktree creation reads the policy through [`Self::for_new_worktree`].
    pub max_target_clones: u32,
}

impl Default for CacheSelection {
    fn default() -> Self {
        Self {
            include_virtualenvs: false,
            caps: CowCaps::DEFAULT,
            free_space: free_bytes,
            max_target_clones: 0,
        }
    }
}

impl CacheSelection {
    /// The selection a new worktree is made with: the defaults plus the
    /// build-cache clone budget from the cleaner policy, which the app, the
    /// MCP server and the `WorktreeCreate` hook all read from the same file.
    pub fn for_new_worktree() -> Self {
        Self {
            max_target_clones: crate::storage::hygiene::global::clone_budget().max_target_clones,
            ..Self::default()
        }
    }
}

/// Where a linked worktree's Cargo `target/` cache came from during provisioning.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TargetCacheSource {
    /// Cloned directly from the anchor checkout's `target/`.
    Anchor,
    /// Cloned from a clean snapshot under `<git-common-dir>/gitpulse/target-snapshots/`.
    Snapshot,
    /// Cloned from an idle linked sibling worktree's `target/`.
    Sibling,
    /// Skipped because the anchor had an active Cargo build lock and no clean fallback was available.
    SkippedActiveBuild,
}

impl TargetCacheSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Anchor => "anchor",
            Self::Snapshot => "snapshot",
            Self::Sibling => "sibling",
            Self::SkippedActiveBuild => "skipped_active_build",
        }
    }
}

/// What copying the caches produced: the copies made, the failures (each
/// named), and, apart from them, what was skipped for want of disk. A skip is
/// advice, not a failure: the worktree is as usable without its caches.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CacheReport {
    pub copied: Vec<ReflinkResult>,
    pub failures: Vec<String>,
    pub low_disk: Option<LowDisk>,
    /// The volume's free space could not be read, so nothing was skipped on
    /// its account and nothing is known to be plentiful.
    pub disk_unknown: bool,
    /// The files `.worktreeinclude` named that were copied, relative to the
    /// worktree root ([`worktree_include`]).
    pub included: Vec<String>,
    /// A Cargo `target` was not cloned because the clone budget was reached:
    /// advice, not a failure, naming the count and the setting.
    pub clone_budget: Option<String>,
    /// Where the Cargo `target/` cache came from (anchor, clean snapshot, idle
    /// sibling, or skipped due to an active build), when a Cargo `target/` was
    /// considered during cache cloning.
    pub target_source: Option<TargetCacheSource>,
}

impl CacheReport {
    /// The failures as one message, `None` when there were none.
    pub fn error(&self) -> Option<String> {
        if self.failures.is_empty() {
            return None;
        }
        let copied = if self.copied.is_empty() {
            String::new()
        } else {
            let names: Vec<&str> = self
                .copied
                .iter()
                .filter_map(|r| Path::new(&r.destination).file_name()?.to_str())
                .collect();
            format!(" (copied: {})", names.join(", "))
        };
        Some(format!(
            "{} of the build caches were not copied: {}{copied}",
            self.failures.len(),
            self.failures.join("; ")
        ))
    }
}

/// Why a copy stopped. The byte cap is a typed stop beside a failure, so the
/// cache loop tells them apart from the value it was handed, on whatever
/// thread the copy ran. The public entry points flatten it to the message.
#[derive(Debug, Clone, PartialEq, Eq)]
enum CopyStop {
    /// The tree would have written more than `cap` bytes by byte-copying.
    CapHit {
        cap: u64,
    },
    /// The volume's free space fell below the floor while the copy ran.
    BelowFloor {
        free: u64,
    },
    Failed(CommandError),
}

impl From<String> for CopyStop {
    fn from(message: String) -> Self {
        Self::Failed(message.into())
    }
}

impl From<CommandError> for CopyStop {
    fn from(error: CommandError) -> Self {
        Self::Failed(error)
    }
}

impl CopyStop {
    /// The error every caller of the public entry points sees.
    fn into_error(self) -> CommandError {
        match self {
            Self::CapHit { cap } => {
                format!("the copy would write more than {cap} bytes (the byte cap), so it was not copied").into()
            }
            Self::BelowFloor { free } => format!(
                "free space fell to {free} bytes during the copy, below the floor, so it was not copied"
            )
            .into(),
            Self::Failed(error) => error,
        }
    }

    /// The text of [`CopyStop::into_error`], for a report line.
    fn into_message(self) -> String {
        self.into_error().into_message()
    }
}

/// Outcome of a CoW directory cloning operation. Only a complete copy has
/// one: a copy that stopped short is an error, and leaves nothing behind.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ReflinkResult {
    pub source: String,
    pub destination: String,
    pub files_cloned: usize,
    pub bytes_cloned: u64,
    pub is_cow: bool,
    pub duration_ms: u64,
}

#[cfg(target_os = "macos")]
extern "C" {
    fn copyfile(
        from: *const libc::c_char,
        to: *const libc::c_char,
        state: *mut libc::c_void,
        flags: u32,
    ) -> libc::c_int;
}

#[cfg(target_os = "macos")]
const COPYFILE_DATA: u32 = 1 << 3;
#[cfg(target_os = "macos")]
const COPYFILE_METADATA: u32 = 1 << 1;
#[cfg(target_os = "macos")]
const COPYFILE_ALL: u32 = COPYFILE_METADATA | COPYFILE_DATA;
#[cfg(target_os = "macos")]
const COPYFILE_RECURSIVE: u32 = 1 << 15;
#[cfg(target_os = "macos")]
const COPYFILE_CLONE: u32 = 1 << 24;

/// What one copy produced, before it is renamed into place.
struct Tally {
    files: usize,
    bytes: u64,
    is_cow: bool,
}

/// What a file occupies on disk: its length rounded up to the volume's block
/// size, or the blocks the filesystem reports, whichever is more. Over-counts
/// (a sparse file counts whole), never under-counts.
#[cfg(unix)]
fn allocated(meta: &fs::Metadata, block: Option<u64>) -> u64 {
    use std::os::unix::fs::MetadataExt;
    let block = block.unwrap_or_else(|| meta.blksize()).max(512);
    meta.len()
        .div_ceil(block)
        .saturating_mul(block)
        .max(meta.blocks().saturating_mul(512))
}

#[cfg(not(unix))]
fn allocated(meta: &fs::Metadata, _block: Option<u64>) -> u64 {
    meta.len()
}

/// The block size files written under `path` are rounded to: the caller's,
/// else the destination volume's (of `path` or its nearest existing
/// ancestor).
fn dest_block(caps: CowCaps, path: &Path) -> Option<u64> {
    caps.block_size.or_else(|| {
        path.ancestors()
            .find(|p| p.exists())
            .and_then(crate::sysload::block_size)
    })
}

/// Copies one file's first `limit` bytes, in chunks of the re-check interval,
/// calling `between` after each chunk that is not the last. A file that grew
/// after it was measured is cut at the measured size, so the bytes charged are
/// the bytes written; a `between` that fails stops the copy mid-file.
fn copy_bounded(
    src: &Path,
    dst: &Path,
    limit: u64,
    between: &mut dyn FnMut() -> Result<(), CopyStop>,
) -> Result<(), CopyStop> {
    let fail =
        |e: std::io::Error| CopyStop::from(format!("Could not copy '{}': {e}", src.display()));
    let mut input = fs::File::open(src).map_err(fail)?;
    let permissions = input.metadata().map_err(fail)?.permissions();
    let mut output = fs::File::create_new(dst).map_err(fail)?;
    let mut left = limit;
    let every = recheck_every_bytes();
    while left > 0 {
        let chunk = left.min(every);
        let copied = std::io::copy(&mut (&mut input).take(chunk), &mut output).map_err(fail)?;
        if copied < chunk {
            break;
        }
        left -= chunk;
        if left > 0 {
            between()?;
        }
    }
    drop(output);
    fs::set_permissions(dst, permissions).map_err(fail)
}

/// Stops the copy when free space, read again, is below the floor. A reading
/// that cannot be taken lets it continue; the caller notes it as unknown.
fn recheck_floor(recheck: Option<Recheck<'_>>) -> Result<(), CopyStop> {
    if let Some(free) = recheck {
        if let Reading::Value(left) = free() {
            if left < LOW_DISK_FLOOR {
                return Err(CopyStop::BelowFloor { free: left });
            }
        }
    }
    Ok(())
}

/// Bytes the byte-copies running in this process have each been allowed to
/// write, by volume. Concurrent lanes take their headroom from what is left
/// after these, so they cannot jointly cross the floor.
static RESERVED: Mutex<Vec<(u64, u64)>> = Mutex::new(Vec::new());

/// A share of a volume's headroom, held while one copy runs.
struct Reservation {
    volume: u64,
    bytes: u64,
    /// The volume's headroom would have covered the request, but copies
    /// already running held part of it.
    contended: bool,
}

impl Reservation {
    /// Takes up to `want` of `headroom` bytes on `volume`, less what other
    /// copies hold. Released when dropped, whether the copy finished, failed
    /// or unwound.
    fn take(volume: u64, headroom: u64, want: u64) -> Self {
        let mut held = RESERVED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let others = held
            .iter()
            .filter(|(v, _)| *v == volume)
            .map(|(_, b)| *b)
            .fold(0u64, u64::saturating_add);
        let bytes = want.min(headroom.saturating_sub(others));
        held.push((volume, bytes));
        Self {
            volume,
            bytes,
            contended: want <= headroom && bytes < want,
        }
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut held = RESERVED
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(at) = held
            .iter()
            .position(|&(v, b)| v == self.volume && b == self.bytes)
        {
            held.swap_remove(at);
        }
    }
}

/// The volume a path is on, for reservations; one shared key where the
/// platform gives none.
fn volume_of(path: &Path) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        // A worktree not yet made is on the volume of its nearest existing
        // ancestor; only a path with none shares the key 0.
        path.ancestors()
            .find_map(|p| fs::metadata(p).ok())
            .map_or(0, |meta| meta.dev())
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        0
    }
}

/// A free-space read that cannot take the caller down: a reader that panics
/// is a volume that could not be read.
pub(crate) fn read_free(reader: FreeSpace, path: &Path) -> Reading<u64> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| reader(path))).unwrap_or_else(|_| {
        log::warn!("the free-space reader panicked for '{}'", path.display());
        Reading::Unavailable(Why::Failed)
    })
}

/// Removes a staging tree when dropped armed, so a panic or an early return
/// between creating it and renaming it never leaves it beside the destination.
struct StagingGuard<'a> {
    path: &'a Path,
    armed: bool,
}

impl Drop for StagingGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_dir_all(self.path);
        }
    }
}

/// Work done on a finished staging tree before it is renamed into place.
type Finish<'a> = &'a dyn Fn(&Path) -> Result<(), CommandError>;

/// Reads the volume's free space again as a byte-copy proceeds.
type Recheck<'a> = &'a dyn Fn() -> Reading<u64>;

/// What one copy demands beyond its bounds.
#[derive(Clone, Copy, Default)]
struct CopyRules<'a> {
    /// Every file must be cloned; a tree this filesystem can only byte-copy
    /// is not copied at all.
    require_clone: bool,
    /// Runs on the finished staging tree; an error discards the copy.
    finish: Option<Finish<'a>>,
}

/// Clones a directory tree from `src` to `dst`, prioritizing Copy-on-Write,
/// under the default bounds.
pub fn reflink_copy_dir(src: &Path, dst: &Path) -> Result<ReflinkResult, CommandError> {
    reflink_copy_dir_bounded(src, dst, CowCaps::DEFAULT, CopyRules::default())
}

struct StagingFileGuard<'a> {
    path: &'a Path,
    armed: bool,
}

impl Drop for StagingFileGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(self.path);
        }
    }
}

/// Clones a single regular file from `src` to `dst`, prioritizing Copy-on-Write
/// (`clonefile(2)` on macOS, `FICLONE` on Linux, bounded byte-copy fallback),
/// staged beside `dst` and atomically renamed into place so `nlink` stays 1.
pub fn reflink_copy_file(src: &Path, dst: &Path) -> Result<ReflinkResult, CommandError> {
    let src_text = utf8_path(src, "Source")?;
    let dst_text = utf8_path(dst, "Destination")?;
    let meta = fs::symlink_metadata(src)
        .map_err(|e| CommandError::from(format!("Cannot inspect '{src_text}': {e}")))?;
    if !meta.file_type().is_file() {
        return Err(CommandError::from(format!(
            "Source path '{src_text}' is not a regular file"
        )));
    }
    if dst.symlink_metadata().is_ok() {
        return Err(CommandError::from(format!(
            "Destination path '{dst_text}' already exists"
        )));
    }

    let start = Instant::now();
    let staging = staging_path(dst)?;
    let mut guard = StagingFileGuard {
        path: &staging,
        armed: true,
    };

    // Only the clonefile (macOS) and FICLONE (Linux) arms below can set this.
    #[cfg_attr(not(any(target_os = "macos", target_os = "linux")), allow(unused_mut))]
    let mut is_cow = false;
    if !byte_copy_forced() {
        #[cfg(target_os = "macos")]
        {
            if let (Ok(src_c), Ok(dst_c)) = (
                CString::new(src_text),
                staging
                    .to_str()
                    .ok_or(())
                    .and_then(|s| CString::new(s).map_err(|_| ())),
            ) {
                // SAFETY: `src_c` and `dst_c` are valid NUL-terminated C strings
                // outliving `clonefile(2)`.
                if unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), 0) } == 0 {
                    is_cow = true;
                } else {
                    let _ = fs::remove_file(&staging);
                }
            }
        }
        #[cfg(target_os = "linux")]
        {
            if try_linux_ficlone(src, &staging).unwrap_or(false) {
                is_cow = true;
            }
        }
    }

    if !is_cow {
        let caps = CowCaps::DEFAULT;
        let block = dest_block(caps, staging.parent().unwrap_or(&staging));
        let cost = allocated(&meta, block);
        if cost > caps.max_bytes {
            return Err(CopyStop::CapHit {
                cap: caps.max_bytes,
            }
            .into_error());
        }
        copy_bounded(src, &staging, meta.len(), &mut || Ok(())).map_err(CopyStop::into_error)?;
    }

    fs::rename(&staging, dst).map_err(|e| {
        CommandError::from(format!("Could not move cloned file into '{dst_text}': {e}"))
    })?;
    guard.armed = false;

    Ok(ReflinkResult {
        source: src_text.to_string(),
        destination: dst_text.to_string(),
        files_cloned: 1,
        bytes_cloned: meta.len(),
        is_cow,
        duration_ms: start.elapsed().as_millis() as u64,
    })
}

/// [`reflink_copy_dir`] under `caps` and `rules`, as a message.
fn reflink_copy_dir_bounded(
    src: &Path,
    dst: &Path,
    caps: CowCaps,
    rules: CopyRules<'_>,
) -> Result<ReflinkResult, CommandError> {
    copy_dir_staged(src, dst, caps, rules).map_err(CopyStop::into_error)
}

/// [`reflink_copy_dir_bounded`], keeping why the copy stopped.
fn copy_dir_staged(
    src: &Path,
    dst: &Path,
    caps: CowCaps,
    rules: CopyRules<'_>,
) -> Result<ReflinkResult, CopyStop> {
    copy_dir_rechecked(src, dst, caps, rules, None)
}

/// [`copy_dir_staged`] that reads free space again as it writes.
fn copy_dir_rechecked(
    src: &Path,
    dst: &Path,
    caps: CowCaps,
    rules: CopyRules<'_>,
    recheck: Option<Recheck<'_>>,
) -> Result<ReflinkResult, CopyStop> {
    // Refused, not respelled: a lossy spelling names a different file, and
    // the clone and its cleanup would act on that one.
    let src_text = utf8_path(src, "Source")?;
    let dst_text = utf8_path(dst, "Destination")?;
    if !src.exists() {
        return Err(CopyStop::from(format!(
            "Source path '{src_text}' does not exist"
        )));
    }
    if !src.is_dir() {
        return Err(CopyStop::from(format!(
            "Source path '{src_text}' is not a directory"
        )));
    }
    // `symlink_metadata`: a dangling link is still something in the way.
    if dst.symlink_metadata().is_ok() {
        return Err(CopyStop::from(format!(
            "Destination path '{dst_text}' already exists"
        )));
    }

    let start = Instant::now();
    let staging = staging_path(dst)?;
    let mut guard = StagingGuard {
        path: &staging,
        armed: true,
    };
    let copied = clone_tree(src, &staging, caps, rules, recheck).and_then(|tally| {
        if let Some(finish) = rules.finish {
            finish(&staging)?;
        }
        fs::rename(&staging, dst).map(|()| tally).map_err(|e| {
            CopyStop::from(format!(
                "Could not move the finished copy into '{dst_text}': {e}"
            ))
        })
    });
    // Past a panic the guard has removed the tree; from here the removal is
    // reported, not silent.
    guard.armed = false;
    match copied {
        Ok(tally) => Ok(ReflinkResult {
            source: src_text.to_string(),
            destination: dst_text.to_string(),
            files_cloned: tally.files,
            bytes_cloned: tally.bytes,
            is_cow: tally.is_cow,
            duration_ms: start.elapsed().as_millis() as u64,
        }),
        Err(CopyStop::Failed(error)) => Err(CopyStop::Failed(
            error.wrap(|error| discard_staging(&staging, error.to_string())),
        )),
        Err(bound) => {
            // The staging tree goes for a bound exactly as for a failure; the
            // stop stays that bound unless its removal failed too.
            let left = discard_staging(&staging, String::new());
            Err(if left.is_empty() {
                bound
            } else {
                CopyStop::Failed(bound.into_error().wrap(|bound| format!("{bound}{left}")))
            })
        }
    }
}

fn utf8_path<'a>(path: &'a Path, role: &str) -> Result<&'a str, CommandError> {
    path.to_str()
        .ok_or_else(|| {
            format!(
                "{role} path '{}' is not valid UTF-8, so it is not copied",
                path.display()
            )
        })
        .map_err(CommandError::from)
}

/// A fresh name beside `dst` that nothing else in this process will pick.
fn staging_path(dst: &Path) -> Result<PathBuf, CommandError> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let parent = dst
        .parent()
        .ok_or_else(|| format!("Destination path '{}' has no parent", dst.display()))?;
    let name = dst
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("Destination path '{}' has no name", dst.display()))?;
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    Ok(parent.join(format!(
        ".{name}.gitpulse-partial-{}-{seq}",
        std::process::id()
    )))
}

/// Removes a staging tree after `error`, and says so when that failed too.
fn discard_staging(staging: &Path, error: String) -> String {
    match fs::remove_dir_all(staging) {
        Ok(()) => error,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => error,
        Err(e) => format!(
            "{error}; the partial copy at '{}' could not be removed: {e}",
            staging.display()
        ),
    }
}

#[cfg(test)]
thread_local! {
    static RECHECK_INTERVAL: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}

/// Bytes a byte-copy writes between free-space readings:
/// [`RECHECK_EVERY_BYTES`], or what a test on this thread set.
fn recheck_every_bytes() -> u64 {
    #[cfg(test)]
    if let Some(bytes) = RECHECK_INTERVAL.with(std::cell::Cell::get) {
        return bytes;
    }
    RECHECK_EVERY_BYTES
}

/// Runs `body` with free space re-read every `bytes` instead of every
/// [`RECHECK_EVERY_BYTES`], so a test reaches a mid-copy re-check without
/// writing 64 MiB (four such tests wrote 390 MiB of the suite's disk-write
/// budget).
#[cfg(test)]
pub(crate) fn with_recheck_every<T>(bytes: u64, body: impl FnOnce() -> T) -> T {
    let _restore = std::mem::DropGuard::new(
        RECHECK_INTERVAL.with(|cell| cell.replace(Some(bytes))),
        |prev| RECHECK_INTERVAL.with(|cell| cell.set(prev)),
    );
    body()
}

/// Why a tree that must be cloned was not copied.
const NOT_CLONED: &str = "this filesystem could not clone it, and a build directory is never byte-copied, so it was skipped";

#[cfg(test)]
thread_local! {
    static FORCE_BYTE_COPY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static EMULATE_CLONE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether a test has ruled out every clone primitive on this thread, so the
/// byte-copy path runs on a filesystem that could clone.
#[cfg(test)]
fn byte_copy_forced() -> bool {
    FORCE_BYTE_COPY.with(std::cell::Cell::get)
}

#[cfg(not(test))]
fn byte_copy_forced() -> bool {
    false
}

/// Runs `body` as if this filesystem could not clone (Windows, ext4, a
/// cross-device FICLONE).
#[cfg(test)]
pub(crate) fn with_forced_byte_copy<T>(body: impl FnOnce() -> T) -> T {
    let _restore =
        std::mem::DropGuard::new(FORCE_BYTE_COPY.with(|cell| cell.replace(true)), |prev| {
            FORCE_BYTE_COPY.with(|cell| cell.set(prev));
        });
    body()
}

/// Runs `body` as if this filesystem could clone a file: where the per-file
/// clone primitive (FICLONE) is refused, the file is copied and counted as
/// cloned. For the tests of what a clone does next (a Cargo `target` clone's
/// rewrite, its locks and budget) on a runner whose filesystem cannot clone at
/// all: ext4, as on ubuntu-latest, where every such test otherwise ends at
/// "could not clone it" before reaching what it is about. That a filesystem
/// that cannot clone gets no `target` at all is tested apart, with
/// [`with_forced_byte_copy`]. macOS clones a whole tree in one call and never
/// reaches the per-file primitive, so there this changes nothing.
#[cfg(test)]
pub(crate) fn with_emulated_clone<T>(body: impl FnOnce() -> T) -> T {
    let _restore =
        std::mem::DropGuard::new(EMULATE_CLONE.with(|cell| cell.replace(true)), |prev| {
            EMULATE_CLONE.with(|cell| cell.set(prev));
        });
    body()
}

/// Copies `src` into `staging`, which must not exist yet. With
/// `require_clone`, a tree that cannot be cloned is not copied.
fn clone_tree(
    src: &Path,
    staging: &Path,
    caps: CowCaps,
    rules: CopyRules<'_>,
    recheck: Option<Recheck<'_>>,
) -> Result<Tally, CopyStop> {
    #[cfg(target_os = "macos")]
    if !byte_copy_forced() {
        let require_clone = rules.require_clone;
        let pre_stats = if !require_clone {
            // `copyfile(3)` clones where it can and writes bytes where it
            // cannot (another volume), and does not say which. What it could
            // write is counted first, against the same cap and floor, while
            // recording `(files, logical_bytes)` in a single pass so a successful
            // clone needs no post-clone directory walk.
            let block = dest_block(caps, staging.parent().unwrap_or(staging));
            let (_, files, bytes) = estimate_allocated(src, caps, block)?;
            Some((files, bytes))
        } else {
            None
        };
        let src_c = CString::new(utf8_path(src, "Source")?)
            .map_err(|e| format!("Invalid source path: {e}"))?;
        let dst_c = CString::new(utf8_path(staging, "Destination")?)
            .map_err(|e| format!("Invalid destination path: {e}"))?;
        let src_is_symlink = src
            .symlink_metadata()
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(true);
        let ret = if require_clone {
            // `copyfile(3)`'s `COPYFILE_CLONE` quietly copies data where it
            // cannot clone, and its `COPYFILE_CLONE_FORCE` refuses
            // directories. `clonefile(2)` clones a whole hierarchy in one
            // call, or fails (ENOTSUP off APFS, EXDEV across volumes).
            // SAFETY: `src_c` and `dst_c` are NUL-terminated strings that
            // outlive the call; `clonefile(2)` only reads them and touches no
            // other Rust-owned memory.
            unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), 0) }
        } else {
            // Prefer 1-syscall APFS `clonefile(2)` on real directory roots before
            // falling back to user-space recursive `copyfile(3)`.
            let direct = if !src_is_symlink {
                // SAFETY: `src_c` and `dst_c` are valid NUL-terminated C strings.
                unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), 0) }
            } else {
                -1
            };
            if direct == 0 {
                0
            } else {
                let _ = fs::remove_dir_all(staging);
                let flags = COPYFILE_ALL | COPYFILE_RECURSIVE | COPYFILE_CLONE;
                // SAFETY: `src_c` and `dst_c` are NUL-terminated strings that
                // outlive the call; `copyfile(3)` only reads them. A null `state`
                // is the documented way to run without a copyfile_state_t.
                unsafe { copyfile(src_c.as_ptr(), dst_c.as_ptr(), std::ptr::null_mut(), flags) }
            }
        };
        if ret == 0 {
            let (files, bytes) = match pre_stats {
                Some(stats) => stats,
                None => count_dir_stats(staging, 0, caps, &mut 0)?,
            };
            return Ok(Tally {
                files,
                bytes,
                is_cow: true,
            });
        }
        // The clone failed (cross-volume, an unreadable entry): whatever it
        // left goes before the walk starts over in the same place.
        if let Err(e) = fs::remove_dir_all(staging) {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(CopyStop::from(format!(
                    "The clone failed and its partial copy at '{}' could not be removed: {e}",
                    staging.display()
                )));
            }
        }
        if require_clone {
            return Err(CopyStop::from(NOT_CLONED.to_string()));
        }
    }

    walk_copy(src, staging, caps, rules, recheck)
}

/// What a byte-copy of `src` would occupy: `(allocated_bytes, file_count, logical_bytes)`.
/// Fails with the cap as soon as `allocated_bytes` passes `caps.max_bytes`, and enforces
/// `max_entries` and `max_depth` in the same single pass.
fn estimate_allocated(
    src: &Path,
    caps: CowCaps,
    block: Option<u64>,
) -> Result<(u64, usize, u64), CopyStop> {
    let mut total = 0u64;
    let mut files = 0usize;
    let mut logical_bytes = 0u64;
    let mut entries = 0usize;
    let mut stack = vec![(src.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let read =
            fs::read_dir(&dir).map_err(|e| format!("Cannot read '{}': {e}", dir.display()))?;
        for entry in read {
            let entry = entry.map_err(|e| format!("Cannot list '{}': {e}", dir.display()))?;
            entries += 1;
            if entries > caps.max_entries {
                return Err(CopyStop::from(format!(
                    "'{}' holds more than {} entries, so it was not copied",
                    src.display(),
                    caps.max_entries
                )));
            }
            let meta = entry
                .metadata()
                .map_err(|e| format!("Cannot read '{}': {e}", entry.path().display()))?;
            let kind = meta.file_type();
            if kind.is_dir() {
                if depth + 1 > caps.max_depth {
                    return Err(CopyStop::from(format!(
                        "'{}' is nested more than {} directories deep, so it was not copied",
                        src.display(),
                        caps.max_depth
                    )));
                }
                stack.push((entry.path(), depth + 1));
            } else if kind.is_file() {
                files += 1;
                logical_bytes = logical_bytes.saturating_add(meta.len());
                total = total.saturating_add(allocated(&meta, block));
                if total > caps.max_bytes {
                    return Err(CopyStop::CapHit {
                        cap: caps.max_bytes,
                    });
                }
            } else if kind.is_symlink() {
                files += 1;
            } else {
                return Err(CopyStop::from(format!(
                    "'{}' is not a file, directory or link, so the tree was not copied",
                    entry.path().display()
                )));
            }
        }
    }
    Ok((total, files, logical_bytes))
}

/// One file cloned rather than copied, where this platform can.
fn try_clone_file(src: &Path, dst: &Path) -> bool {
    if byte_copy_forced() {
        return false;
    }
    if clone_primitive(src, dst) {
        return true;
    }
    #[cfg(test)]
    if EMULATE_CLONE.with(std::cell::Cell::get) {
        return fs::copy(src, dst).is_ok();
    }
    false
}

/// This platform's per-file clone: `clonefile(2)` on macOS, FICLONE on Linux,
/// none elsewhere.
fn clone_primitive(src: &Path, dst: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        if let (Some(src_s), Some(dst_s)) = (src.to_str(), dst.to_str()) {
            if let (Ok(src_c), Ok(dst_c)) = (CString::new(src_s), CString::new(dst_s)) {
                // SAFETY: `src_c` and `dst_c` are valid NUL-terminated C strings.
                if unsafe { libc::clonefile(src_c.as_ptr(), dst_c.as_ptr(), 0) } == 0 {
                    return true;
                }
                let _ = fs::remove_file(dst);
            }
        }
        false
    }
    #[cfg(target_os = "linux")]
    {
        try_linux_ficlone(src, dst).unwrap_or(false)
    }
    #[cfg(windows)]
    {
        try_windows_refs_duplicate_extents(src, dst).unwrap_or(false)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = (src, dst);
        false
    }
}

/// Copy-on-Write backend detected for a filesystem path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CowBackend {
    ApfsClonefile,
    LinuxFiclone,
    WindowsRefsDuplicateExtents,
    ByteCopyFallback,
}

/// Filesystem CoW capability probe result with explicit fallback reporting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CowCapabilityReport {
    pub backend: CowBackend,
    pub supported: bool,
    pub filesystem: Option<String>,
    pub fallback_reason: Option<String>,
}

/// Classifies a macOS `statfs.f_fstypename` string.
pub fn classify_macos_fs_type(fs_type: &str) -> CowCapabilityReport {
    let trimmed = fs_type.trim();
    if trimmed.eq_ignore_ascii_case("apfs") {
        CowCapabilityReport {
            backend: CowBackend::ApfsClonefile,
            supported: true,
            filesystem: Some("APFS".to_owned()),
            fallback_reason: None,
        }
    } else {
        CowCapabilityReport {
            backend: CowBackend::ByteCopyFallback,
            supported: false,
            filesystem: (!trimmed.is_empty()).then(|| trimmed.to_owned()),
            fallback_reason: Some(format!(
                "Filesystem '{}' does not support APFS clonefile(2); falling back to bounded byte copy",
                if trimmed.is_empty() { "unknown" } else { trimmed }
            )),
        }
    }
}

/// Classifies a Linux `statfs.f_type` filesystem magic number for `FICLONE` support.
pub fn classify_linux_fs_magic(f_type: i64) -> CowCapabilityReport {
    const BTRFS_SUPER_MAGIC: i64 = 0x9123_683E;
    const XFS_SUPER_MAGIC: i64 = 0x5846_5342;
    const BCACHEFS_SUPER_MAGIC: i64 = 0xCA45_1A4E;
    const EXT4_SUPER_MAGIC: i64 = 0xEF53;
    const TMPFS_MAGIC: i64 = 0x0102_1994;
    const NFS_SUPER_MAGIC: i64 = 0x6969;

    match f_type {
        BTRFS_SUPER_MAGIC => CowCapabilityReport {
            backend: CowBackend::LinuxFiclone,
            supported: true,
            filesystem: Some("btrfs".to_owned()),
            fallback_reason: None,
        },
        XFS_SUPER_MAGIC => CowCapabilityReport {
            backend: CowBackend::LinuxFiclone,
            supported: true,
            filesystem: Some("XFS".to_owned()),
            fallback_reason: None,
        },
        BCACHEFS_SUPER_MAGIC => CowCapabilityReport {
            backend: CowBackend::LinuxFiclone,
            supported: true,
            filesystem: Some("bcachefs".to_owned()),
            fallback_reason: None,
        },
        other => {
            let fs_name = match other {
                EXT4_SUPER_MAGIC => "ext4/ext3/ext2".to_owned(),
                TMPFS_MAGIC => "tmpfs".to_owned(),
                NFS_SUPER_MAGIC => "nfs".to_owned(),
                magic => format!("linux-fs(0x{magic:x})"),
            };
            CowCapabilityReport {
                backend: CowBackend::ByteCopyFallback,
                supported: false,
                filesystem: Some(fs_name.clone()),
                fallback_reason: Some(format!(
                    "Filesystem '{fs_name}' does not support Linux ioctl(FICLONE); falling back to bounded byte copy"
                )),
            }
        }
    }
}

/// Classifies a Windows volume from `GetVolumeInformationW` filesystem name and flags
/// for ReFS `FSCTL_DUPLICATE_EXTENTS_TO_FILE` support.
pub fn classify_windows_volume_caps(fs_name: &str, fs_flags: u32) -> CowCapabilityReport {
    /// `FILE_SUPPORTS_BLOCK_REFCOUNTING` from `<winnt.h>`.
    const FILE_SUPPORTS_BLOCK_REFCOUNTING: u32 = 0x0800_0000;

    let trimmed = fs_name.trim();
    if trimmed.eq_ignore_ascii_case("ReFS") {
        if (fs_flags & FILE_SUPPORTS_BLOCK_REFCOUNTING) != 0 {
            CowCapabilityReport {
                backend: CowBackend::WindowsRefsDuplicateExtents,
                supported: true,
                filesystem: Some("ReFS".to_owned()),
                fallback_reason: None,
            }
        } else {
            CowCapabilityReport {
                backend: CowBackend::ByteCopyFallback,
                supported: false,
                filesystem: Some("ReFS".to_owned()),
                fallback_reason: Some(
                    "ReFS volume lacks FILE_SUPPORTS_BLOCK_REFCOUNTING for FSCTL_DUPLICATE_EXTENTS_TO_FILE; falling back to bounded byte copy"
                        .to_owned(),
                ),
            }
        }
    } else {
        let name = if trimmed.is_empty() {
            "unknown".to_owned()
        } else {
            trimmed.to_owned()
        };
        CowCapabilityReport {
            backend: CowBackend::ByteCopyFallback,
            supported: false,
            filesystem: Some(name.clone()),
            fallback_reason: Some(format!(
                "Filesystem '{name}' does not support Windows ReFS FSCTL_DUPLICATE_EXTENTS_TO_FILE; falling back to bounded byte copy"
            )),
        }
    }
}

/// Probes Copy-on-Write capability on the volume containing `path` (or its
/// nearest existing ancestor) and returns explicit fallback diagnostics when
/// CoW is unsupported.
pub fn probe_cow_capability(path: &Path) -> CowCapabilityReport {
    let probe_path = {
        let mut cur = Some(path);
        let mut found = None;
        while let Some(p) = cur {
            if p.exists() {
                found = Some(p.to_path_buf());
                break;
            }
            cur = p.parent();
        }
        found.unwrap_or_else(|| path.to_path_buf())
    };

    #[cfg(target_os = "macos")]
    {
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c_path) = CString::new(probe_path.as_os_str().as_bytes()) {
            let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: `c_path` is NUL-terminated and `stat` is writable.
            if unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } == 0 {
                // SAFETY: `f_fstypename` is a NUL-terminated kernel buffer.
                let fs_name = unsafe { std::ffi::CStr::from_ptr(stat.f_fstypename.as_ptr()) }
                    .to_string_lossy()
                    .into_owned();
                return classify_macos_fs_type(&fs_name);
            }
        }
        CowCapabilityReport {
            backend: CowBackend::ByteCopyFallback,
            supported: false,
            filesystem: None,
            fallback_reason: Some(
                "Could not statfs macOS volume for CoW probe; using fallback".to_owned(),
            ),
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c_path) = CString::new(probe_path.as_os_str().as_bytes()) {
            let mut stat: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: `c_path` is NUL-terminated and `stat` is writable.
            if unsafe { libc::statfs(c_path.as_ptr(), &mut stat) } == 0 {
                return classify_linux_fs_magic(stat.f_type as i64);
            }
        }
        CowCapabilityReport {
            backend: CowBackend::ByteCopyFallback,
            supported: false,
            filesystem: None,
            fallback_reason: Some(
                "Could not statfs Linux volume for CoW probe; using fallback".to_owned(),
            ),
        }
    }
    #[cfg(windows)]
    {
        probe_windows_volume_capability(&probe_path)
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    {
        let _ = probe_path;
        CowCapabilityReport {
            backend: CowBackend::ByteCopyFallback,
            supported: false,
            filesystem: None,
            fallback_reason: Some(
                "Copy-on-Write is unsupported on this operating system; using bounded byte copy"
                    .to_owned(),
            ),
        }
    }
}

#[cfg(windows)]
fn probe_windows_volume_capability(path: &Path) -> CowCapabilityReport {
    use std::os::windows::ffi::OsStrExt;

    #[link(name = "kernel32")]
    extern "system" {
        fn GetVolumePathNameW(
            lpszFileName: *const u16,
            lpszVolumePathName: *mut u16,
            cchBufferLength: u32,
        ) -> i32;
        fn GetVolumeInformationW(
            lpRootPathName: *const u16,
            lpVolumeNameBuffer: *mut u16,
            nVolumeNameSize: u32,
            lpVolumeSerialNumber: *mut u32,
            lpMaximumComponentLength: *mut u32,
            lpFileSystemFlags: *mut u32,
            lpFileSystemNameBuffer: *mut u16,
            nFileSystemNameSize: u32,
        ) -> i32;
    }

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut vol_root = [0u16; 260];
    // SAFETY: valid NUL-terminated input and writable output buffer.
    if unsafe { GetVolumePathNameW(wide.as_ptr(), vol_root.as_mut_ptr(), vol_root.len() as u32) }
        == 0
    {
        return CowCapabilityReport {
            backend: CowBackend::ByteCopyFallback,
            supported: false,
            filesystem: None,
            fallback_reason: Some(
                "GetVolumePathNameW failed for Windows CoW probe; falling back to bounded byte copy"
                    .to_owned(),
            ),
        };
    }

    let mut fs_flags: u32 = 0;
    let mut fs_name = [0u16; 64];
    // SAFETY: valid NUL-terminated root path and writable output buffers.
    let ok = unsafe {
        GetVolumeInformationW(
            vol_root.as_ptr(),
            std::ptr::null_mut(),
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut fs_flags,
            fs_name.as_mut_ptr(),
            fs_name.len() as u32,
        )
    };
    if ok == 0 {
        return CowCapabilityReport {
            backend: CowBackend::ByteCopyFallback,
            supported: false,
            filesystem: None,
            fallback_reason: Some(
                "GetVolumeInformationW failed for Windows CoW probe; falling back to bounded byte copy"
                    .to_owned(),
            ),
        };
    }
    let len = fs_name
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(fs_name.len());
    let name = String::from_utf16_lossy(&fs_name[..len]);
    classify_windows_volume_caps(&name, fs_flags)
}

#[cfg(windows)]
fn try_windows_refs_duplicate_extents(src: &Path, dst: &Path) -> Result<bool, ()> {
    use std::ffi::c_void;
    use std::fs::OpenOptions;
    use std::os::windows::io::AsRawHandle;

    /// `FSCTL_DUPLICATE_EXTENTS_TO_FILE` (`CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 209, METHOD_BUFFERED, FILE_WRITE_DATA)`).
    const FSCTL_DUPLICATE_EXTENTS_TO_FILE: u32 = 0x0009_8344;

    #[repr(C)]
    struct DuplicateExtentsData {
        file_handle: *mut c_void,
        source_file_offset: i64,
        target_file_offset: i64,
        byte_count: i64,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            hDevice: *mut c_void,
            dwIoControlCode: u32,
            lpInBuffer: *const c_void,
            nInBufferSize: u32,
            lpOutBuffer: *mut c_void,
            nOutBufferSize: u32,
            lpBytesReturned: *mut u32,
            lpOverlapped: *mut c_void,
        ) -> i32;
    }

    let parent = dst.parent().unwrap_or(dst);
    let cap = probe_windows_volume_capability(parent);
    if !cap.supported || cap.backend != CowBackend::WindowsRefsDuplicateExtents {
        return Ok(false);
    }

    let src_file = OpenOptions::new().read(true).open(src).map_err(|_| ())?;
    let src_len = src_file.metadata().map_err(|_| ())?.len();
    let dst_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|_| ())?;

    if src_len == 0 {
        return Ok(true);
    }

    let cluster_size = crate::sysload::block_size(parent).unwrap_or(4096).max(4096);
    let aligned = src_len
        .checked_add(cluster_size - 1)
        .map(|v| (v / cluster_size) * cluster_size)
        .ok_or(())?;
    if dst_file.set_len(aligned).is_err() {
        let _ = fs::remove_file(dst);
        return Ok(false);
    }

    let req = DuplicateExtentsData {
        file_handle: src_file.as_raw_handle(),
        source_file_offset: 0,
        target_file_offset: 0,
        byte_count: i64::try_from(aligned).map_err(|_| ())?,
    };
    let mut returned: u32 = 0;
    // SAFETY: `dst_file` and `src_file` stay open for the duration of the ioctl,
    // `req` is `#[repr(C)]` matching `DUPLICATE_EXTENTS_DATA`, and output is unused.
    let ok = unsafe {
        DeviceIoControl(
            dst_file.as_raw_handle(),
            FSCTL_DUPLICATE_EXTENTS_TO_FILE,
            (&req as *const DuplicateExtentsData).cast(),
            std::mem::size_of::<DuplicateExtentsData>() as u32,
            std::ptr::null_mut(),
            0,
            &mut returned,
            std::ptr::null_mut(),
        )
    };
    if ok != 0 && dst_file.set_len(src_len).is_ok() {
        Ok(true)
    } else {
        drop(dst_file);
        let _ = fs::remove_file(dst);
        Ok(false)
    }
}

/// [`walk_copy`] as a message, for the callers and tests that read one.
#[cfg(test)]
fn fallback_reflink_copy(
    src: &Path,
    dst: &Path,
    caps: CowCaps,
    require_clone: bool,
) -> Result<Tally, CommandError> {
    let rules = CopyRules {
        require_clone,
        ..CopyRules::default()
    };
    walk_copy(src, dst, caps, rules, None).map_err(CopyStop::into_error)
}

/// Recursive copier that attempts file-level FICLONE on Linux, or `fs::copy`
/// elsewhere. Every entry is copied or the copy fails: an unreadable
/// directory or file, a failed write, an entry that is none of file,
/// directory or link, or a bound reached is an error naming it. With
/// `require_clone`, a file that could not be cloned ends the copy.
fn walk_copy(
    src: &Path,
    dst: &Path,
    caps: CowCaps,
    rules: CopyRules<'_>,
    recheck: Option<Recheck<'_>>,
) -> Result<Tally, CopyStop> {
    let require_clone = rules.require_clone;
    fs::create_dir(dst).map_err(|e| format!("Failed to create destination dir: {e}"))?;

    let mut tally = Tally {
        files: 0,
        bytes: 0,
        is_cow: false,
    };
    let mut entries = 0usize;
    let mut written = 0u64;
    let mut since_check = 0u64;
    let block = dest_block(caps, dst);
    let mut stack: Vec<(PathBuf, PathBuf, usize)> = vec![(src.to_path_buf(), dst.to_path_buf(), 0)];

    while let Some((curr_src, curr_dst, depth)) = stack.pop() {
        let read_dir = fs::read_dir(&curr_src)
            .map_err(|e| format!("Cannot read '{}': {e}", curr_src.display()))?;
        for entry in read_dir {
            let entry = entry.map_err(|e| format!("Cannot list '{}': {e}", curr_src.display()))?;
            entries += 1;
            if entries > caps.max_entries {
                return Err(CopyStop::from(format!(
                    "'{}' holds more than {} entries, so it was not copied",
                    src.display(),
                    caps.max_entries
                )));
            }
            let entry_path = entry.path();
            let target_path = curr_dst.join(entry.file_name());
            // Not followed: a link is copied as a link, never walked into.
            let meta = entry
                .metadata()
                .map_err(|e| format!("Cannot read '{}': {e}", entry_path.display()))?;
            let kind = meta.file_type();

            if kind.is_dir() {
                if depth + 1 > caps.max_depth {
                    return Err(CopyStop::from(format!(
                        "'{}' is nested more than {} directories deep, so it was not copied",
                        src.display(),
                        caps.max_depth
                    )));
                }
                fs::create_dir(&target_path)
                    .map_err(|e| format!("Cannot create '{}': {e}", target_path.display()))?;
                stack.push((entry_path, target_path, depth + 1));
            } else if kind.is_file() {
                if try_clone_file(&entry_path, &target_path) {
                    tally.is_cow = true;
                } else if require_clone {
                    return Err(CopyStop::from(NOT_CLONED.to_string()));
                } else {
                    let cost = allocated(&meta, block);
                    written = written.saturating_add(cost);
                    if written > caps.max_bytes {
                        return Err(CopyStop::CapHit {
                            cap: caps.max_bytes,
                        });
                    }
                    copy_bounded(&entry_path, &target_path, meta.len(), &mut || {
                        recheck_floor(recheck)
                    })?;
                    // A file past the interval was checked between its
                    // chunks; a small one adds to the run since the last check.
                    let every = recheck_every_bytes();
                    since_check = if cost >= every {
                        0
                    } else {
                        since_check.saturating_add(cost)
                    };
                    if since_check >= every {
                        since_check = 0;
                        recheck_floor(recheck)?;
                    }
                }
                tally.files += 1;
                tally.bytes += meta.len();
            } else if kind.is_symlink() {
                copy_link(&entry_path, &target_path)?;
                tally.files += 1;
            } else {
                return Err(CopyStop::from(format!(
                    "'{}' is not a file, directory or link, so the tree was not copied",
                    entry_path.display()
                )));
            }
        }
    }

    Ok(tally)
}

#[cfg(unix)]
fn copy_link(link: &Path, target: &Path) -> Result<(), CommandError> {
    let points_to =
        fs::read_link(link).map_err(|e| format!("Cannot read link '{}': {e}", link.display()))?;
    std::os::unix::fs::symlink(points_to, target)
        .map_err(|e| format!("Could not copy link '{}': {e}", link.display()))
        .map_err(CommandError::from)
}

#[cfg(not(unix))]
fn copy_link(link: &Path, _target: &Path) -> Result<(), CommandError> {
    Err(format!(
        "'{}' is a link, which this platform's copy does not recreate, so the tree was not copied",
        link.display()
    )
    .into())
}

#[cfg(target_os = "linux")]
fn try_linux_ficlone(src: &Path, dst: &Path) -> Result<bool, ()> {
    use std::fs::OpenOptions;
    use std::os::unix::io::AsRawFd;

    const FICLONE: libc::c_ulong = 0x40049409;

    let src_file = OpenOptions::new().read(true).open(src).map_err(|_| ())?;
    let dst_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dst)
        .map_err(|_| ())?;

    // SAFETY: both descriptors come from `File`s that stay open for the whole
    // call (they are dropped at the end of this function), so neither can be
    // closed or reused underneath it. FICLONE takes the source descriptor as
    // its integer argument and writes no memory of ours.
    let res = unsafe { libc::ioctl(dst_file.as_raw_fd(), FICLONE, src_file.as_raw_fd()) };
    if res == 0 {
        Ok(true)
    } else {
        let _ = fs::remove_file(dst);
        Ok(false)
    }
}

/// Counts the files and bytes of a finished clone, under the same bounds as
/// the walk: a tree past them was not one this module accepts, so the clone
/// is discarded rather than reported with a count that stopped short.
#[cfg(target_os = "macos")]
fn count_dir_stats(
    dir: &Path,
    depth: usize,
    caps: CowCaps,
    entries: &mut usize,
) -> Result<(usize, u64), CommandError> {
    let mut files = 0;
    let mut bytes = 0;
    let read_dir = fs::read_dir(dir).map_err(|e| format!("Cannot read {}: {e}", dir.display()))?;

    for entry in read_dir {
        let entry = entry.map_err(|e| format!("Cannot list {}: {e}", dir.display()))?;
        *entries += 1;
        if *entries > caps.max_entries {
            return Err(format!(
                "the tree holds more than {} entries, so it was not copied",
                caps.max_entries
            )
            .into());
        }
        let meta = entry
            .metadata()
            .map_err(|e| format!("Cannot read {}: {e}", entry.path().display()))?;
        if meta.is_dir() {
            if depth + 1 > caps.max_depth {
                return Err(format!(
                    "the tree is nested more than {} directories deep, so it was not copied",
                    caps.max_depth
                )
                .into());
            }
            let (sub_files, sub_bytes) = count_dir_stats(&entry.path(), depth + 1, caps, entries)?;
            files += sub_files;
            bytes += sub_bytes;
        } else if meta.is_file() {
            files += 1;
            bytes += meta.len();
        } else if meta.file_type().is_symlink() {
            files += 1;
        }
    }
    Ok((files, bytes))
}

/// The lock files cargo keeps in a profile directory. cargo <= 1.99 has only
/// `.cargo-lock`; cargo >= 1.100 also keeps `.cargo-build-lock` (build directory) and
/// `.cargo-artifact-lock` (final artifacts) beside it. A build holds whichever its cargo
/// uses, so every one that exists is taken: a lock nobody holds costs nothing.
const CARGO_LOCK_FILES: [&str; 3] = [".cargo-lock", ".cargo-build-lock", ".cargo-artifact-lock"];

/// Why acquiring Cargo reader locks failed.
enum CargoLockError {
    /// An exclusive Cargo build lock is currently held (`WouldBlock`).
    WouldBlock(CommandError),
    /// A non-contention I/O or limit error.
    Other(CommandError),
}

/// Takes, without waiting, shared reader locks on every `<target>/<profile>/<lock>` of
/// [`CARGO_LOCK_FILES`] the source has — the locks cargo holds exclusively for a build of
/// that profile — so no build writes the tree while it is cloned, while allowing concurrent
/// worktree provisioners to clone in parallel. Released when the files drop. A profile with
/// no lock file has no build to wait for.
fn hold_cargo_build_locks(target: &Path) -> Result<Vec<fs::File>, CargoLockError> {
    let profiles = fs::read_dir(target).map_err(|e| {
        CargoLockError::Other(format!("Cannot read '{}': {e}", target.display()).into())
    })?;
    let mut held = Vec::new();
    for (index, profile) in profiles.enumerate() {
        if index >= MAX_TARGET_PROFILES {
            return Err(CargoLockError::Other(
                format!(
                    "'{}' holds more than {MAX_TARGET_PROFILES} entries, so its build locks were not all checked",
                    target.display()
                )
                .into(),
            ));
        }
        let profile = profile.map_err(|e| {
            CargoLockError::Other(format!("Cannot list '{}': {e}", target.display()).into())
        })?;
        for lock_name in CARGO_LOCK_FILES {
            let lock_path = profile.path().join(lock_name);
            let file = match fs::File::open(&lock_path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                // A profile entry that is a file, not a directory.
                Err(_) if !profile.path().is_dir() => continue,
                Err(e) => {
                    return Err(CargoLockError::Other(
                        format!("Cannot open '{}': {e}", lock_path.display()).into(),
                    ))
                }
            };
            match file.try_lock_shared() {
                Ok(()) => held.push(file),
                Err(fs::TryLockError::WouldBlock) => {
                    return Err(CargoLockError::WouldBlock(
                        format!(
                            "anchor build in progress ('{}' is locked)",
                            lock_path.display()
                        )
                        .into(),
                    ))
                }
                Err(fs::TryLockError::Error(e)) => {
                    return Err(CargoLockError::Other(
                        format!("Cannot lock '{}': {e}", lock_path.display()).into(),
                    ))
                }
            }
        }
    }
    Ok(held)
}

#[cfg(test)]
thread_local! {
    static BEFORE_REWRITE_HOOK: std::cell::RefCell<Option<Box<dyn FnMut(&Path)>>> =
        const { std::cell::RefCell::new(None) };
}

/// Points a cloned target directory's recorded build-script output at the
/// clone, prunes checkout-bound `<profile>/incremental` caches, and updates
/// non-binary generated text under `<profile>/build/<script>/out/**` while
/// preserving file timestamps so Cargo fingerprints stay fresh.
fn rewrite_build_outputs(
    staging: &Path,
    replacements: &[(&str, &str)],
) -> Result<(), CommandError> {
    #[cfg(test)]
    BEFORE_REWRITE_HOOK.with(|hook| {
        if let Some(cb) = hook.borrow_mut().as_mut() {
            cb(staging);
        }
    });
    let profiles =
        fs::read_dir(staging).map_err(|e| format!("Cannot read '{}': {e}", staging.display()))?;
    for (index, profile) in profiles.enumerate() {
        if index >= MAX_TARGET_PROFILES {
            return Err(format!(
                "the target directory holds more than {MAX_TARGET_PROFILES} entries"
            )
            .into());
        }
        let profile = profile.map_err(|e| format!("Cannot list '{}': {e}", staging.display()))?;
        let profile_path = profile.path();
        let incremental = profile_path.join("incremental");
        if incremental
            .symlink_metadata()
            .map(|m| m.file_type().is_dir())
            .unwrap_or(false)
        {
            let _ = fs::remove_dir_all(&incremental);
        }
        let build = profile_path.join("build");
        if !build.is_dir() {
            continue;
        }
        let scripts =
            fs::read_dir(&build).map_err(|e| format!("Cannot read '{}': {e}", build.display()))?;
        // One budget for both layouts: every directory visited under `build/` counts,
        // whether it is a `<pkg>-<hash>` unit (cargo <= 1.99) or a `<pkg>` and its
        // `<hash>` children (cargo >= 1.100).
        let mut visited = 0usize;
        for script in scripts {
            visited += 1;
            if visited > MAX_BUILD_SCRIPTS {
                return Err(format!(
                    "'{}' holds more than {MAX_BUILD_SCRIPTS} entries",
                    build.display()
                )
                .into());
            }
            let script = script.map_err(|e| format!("Cannot list '{}': {e}", build.display()))?;
            let script_path = script.path();
            // cargo <= 1.99: `build/<pkg>-<hash>/{output,root-output,out}`.
            rewrite_script_unit(&script_path, &["output", "root-output"], replacements)?;
            // cargo >= 1.100: `build/<pkg>/<hash>/{run/stdout,run/root-output,out}`, where
            // only a unit that has a `run/` directory is a build-script run. The other
            // units hold compiled crates (`out/*.rlib`, `*.rmeta`, `*.d`), which are
            // binary or paths cargo never reads back, and are left untouched rather
            // than read in full.
            let is_dir = script_path
                .symlink_metadata()
                .map(|m| m.file_type().is_dir())
                .unwrap_or(false);
            // A cargo <= 1.99 build-script directory (it has `out` or `output`) is already
            // handled above, and what is under its `out/` is the script's own business: a
            // generated `run/` there is not a cargo 1.100 unit.
            let is_legacy_unit = ["out", "output", "root-output"]
                .iter()
                .any(|name| script_path.join(name).symlink_metadata().is_ok());
            if !is_dir || is_legacy_unit {
                continue;
            }
            let units = fs::read_dir(&script_path)
                .map_err(|e| format!("Cannot read '{}': {e}", script_path.display()))?;
            for unit in units {
                visited += 1;
                if visited > MAX_BUILD_SCRIPTS {
                    return Err(format!(
                        "'{}' holds more than {MAX_BUILD_SCRIPTS} entries",
                        build.display()
                    )
                    .into());
                }
                let unit =
                    unit.map_err(|e| format!("Cannot list '{}': {e}", script_path.display()))?;
                let unit_path = unit.path();
                let is_run_unit = unit_path
                    .join("run")
                    .symlink_metadata()
                    .map(|m| m.file_type().is_dir())
                    .unwrap_or(false);
                if is_run_unit {
                    rewrite_script_unit(
                        &unit_path,
                        &["run/stdout", "run/root-output"],
                        replacements,
                    )?;
                }
            }
        }
    }
    Ok(())
}

/// Rewrites the recorded output files `outputs` (relative to `unit`) and the generated
/// text under `unit/out`, for one build-script run. A path that does not exist is
/// skipped, so the same call serves a directory of either cargo layout.
fn rewrite_script_unit(
    unit: &Path,
    outputs: &[&str],
    replacements: &[(&str, &str)],
) -> Result<(), CommandError> {
    for name in outputs {
        rewrite_one_output(&unit.join(name), replacements)?;
    }
    let out_dir = unit.join("out");
    if out_dir
        .symlink_metadata()
        .map(|m| m.file_type().is_dir())
        .unwrap_or(false)
    {
        rewrite_out_tree_text_files(&out_dir, replacements)?;
    }
    Ok(())
}

fn preserve_file_times(path: &Path, meta: &fs::Metadata) {
    let mut times = fs::FileTimes::new();
    let mut any = false;
    if let Ok(accessed) = meta.accessed() {
        times = times.set_accessed(accessed);
        any = true;
    }
    if let Ok(modified) = meta.modified() {
        times = times.set_modified(modified);
        any = true;
    }
    if any {
        if let Ok(file) = fs::OpenOptions::new().write(true).open(path) {
            let _ = file.set_times(times);
        }
    }
}

fn rewrite_one_output(path: &Path, replacements: &[(&str, &str)]) -> Result<(), CommandError> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(format!("Cannot read '{}': {e}", path.display()).into()),
    };
    if !meta.is_file() {
        return Err(format!("'{}' is not a file", path.display()).into());
    }
    if meta.len() > MAX_BUILD_OUTPUT {
        return Err(format!(
            "'{}' is larger than {MAX_BUILD_OUTPUT} bytes",
            path.display()
        )
        .into());
    }
    let bytes = fs::read(path).map_err(|e| format!("Cannot read '{}': {e}", path.display()))?;
    let text = String::from_utf8(bytes).map_err(|_| {
        format!(
            "'{}' is not UTF-8, so its paths cannot be rewritten",
            path.display()
        )
    })?;
    let rewritten = replace_path_prefixes(&text, replacements);
    if rewritten != text {
        fs::write(path, rewritten)
            .map_err(|e| format!("Cannot rewrite '{}': {e}", path.display()))?;
        preserve_file_times(path, &meta);
    }
    Ok(())
}

fn looks_like_binary_object(bytes: &[u8]) -> bool {
    if bytes.contains(&0) {
        return true;
    }
    if bytes.starts_with(b"\x7fELF")
        || bytes.starts_with(b"!<arch>\n")
        || bytes.starts_with(b"\0asm")
    {
        return true;
    }
    if bytes.len() >= 4 {
        let magic = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]);
        if matches!(
            magic,
            0xFEED_FACE | 0xCEFA_EDFE | 0xFEED_FACF | 0xCFFAEDFE | 0xCAFE_BABE | 0xBEBA_FECA
        ) {
            return true;
        }
    }
    false
}

fn rewrite_out_tree_text_files(
    out_root: &Path,
    replacements: &[(&str, &str)],
) -> Result<(), CommandError> {
    const MAX_OUT_ENTRIES: usize = 8_192;
    const MAX_OUT_DEPTH: usize = 16;

    let mut entries = 0usize;
    let mut stack = vec![(out_root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            entries += 1;
            if entries > MAX_OUT_ENTRIES {
                return Ok(());
            }
            let path = entry.path();
            let Ok(meta) = path.symlink_metadata() else {
                continue;
            };
            let kind = meta.file_type();
            if kind.is_dir() {
                if depth < MAX_OUT_DEPTH {
                    stack.push((path, depth + 1));
                }
            } else if kind.is_file() && meta.len() <= MAX_BUILD_OUTPUT {
                let Ok(bytes) = fs::read(&path) else {
                    continue;
                };
                if looks_like_binary_object(&bytes) {
                    continue;
                }
                let Ok(text) = String::from_utf8(bytes) else {
                    continue;
                };
                let rewritten = replace_path_prefixes(&text, replacements);
                if rewritten != text {
                    fs::write(&path, rewritten)
                        .map_err(|e| format!("Cannot rewrite '{}': {e}", path.display()))?;
                    preserve_file_times(&path, &meta);
                }
            }
        }
    }
    Ok(())
}

fn replace_path_prefixes(text: &str, replacements: &[(&str, &str)]) -> String {
    let mut valid: Vec<(&str, &str)> = replacements
        .iter()
        .copied()
        .filter(|(from, to)| !from.is_empty() && from != to)
        .collect();
    if valid.is_empty() {
        return text.to_string();
    }
    // Longest prefix first so more specific target paths win ties at identical positions.
    valid.sort_by_key(|(from, _)| std::cmp::Reverse(from.len()));

    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while cursor < text.len() {
        let rest = &text[cursor..];
        let mut best: Option<(usize, &str, &str)> = None;
        for &(from, to) in &valid {
            if let Some(rel) = rest.find(from) {
                if best.is_none_or(|(best_rel, _, _)| rel < best_rel) {
                    best = Some((rel, from, to));
                }
            }
        }
        let Some((rel, from, to)) = best else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..rel]);
        let after = &rest[rel + from.len()..];
        let continues_component = after
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'));
        out.push_str(if continues_component { from } else { to });
        cursor += rel + from.len();
    }
    out
}

/// `text` with every occurrence of the path `from` that ends at a path-component
/// boundary replaced by `to`. `/a/target2` and `/w/lane-10` are not inside
/// `/a/target` or `/w/lane-1`, whereas `/a/target/debug`, `"/a/target"`, and
/// `DIR=/a/target:more` are rewritten.
#[cfg(test)]
fn replace_path_prefix(text: &str, from: &str, to: &str) -> String {
    replace_path_prefixes(text, &[(from, to)])
}

#[cfg(target_os = "macos")]
fn mark_macos_backup_excluded(path: &Path) {
    const XATTR_NAME: &[u8] = b"com.apple.metadata:com_apple_backup_excludeItem\0";
    const BACKUP_PLIST: &[u8; 61] = b"bplist00\x5f\x10\x11com.apple.backupd\x08\0\0\0\0\0\0\x01\x01\0\0\0\0\0\0\0\x01\0\0\0\0\0\0\0\0\0\0\0\0\0\0\0\x1c";
    if let Some(s) = path.to_str() {
        if let Ok(c_path) = CString::new(s) {
            // SAFETY: `c_path`, `XATTR_NAME`, and `BACKUP_PLIST` are valid in-bounds buffers.
            unsafe {
                let _ = libc::setxattr(
                    c_path.as_ptr(),
                    XATTR_NAME.as_ptr().cast(),
                    BACKUP_PLIST.as_ptr().cast(),
                    BACKUP_PLIST.len(),
                    0,
                    libc::XATTR_NOFOLLOW,
                );
            }
        }
    }
}

#[cfg(not(target_os = "macos"))]
fn mark_macos_backup_excluded(_path: &Path) {}

/// Discovers nested Cargo `target/` (adjacent to a `Cargo.toml`) and nested
/// `node_modules/` (adjacent to a `package.json`) up to depth 3 under `anchor`
/// whose parent directory already exists in `worktree`.
fn discover_nested_cache_dirs(anchor: &Path, worktree: &Path) -> Vec<(String, bool)> {
    const MAX_NESTED_SCAN_DEPTH: usize = 3;
    const SKIP_DIRS: &[&str] = &[
        ".git",
        "node_modules",
        "target",
        ".turbo",
        "vendored",
        "vendor",
        ".claude",
        ".gitpulse",
        ".devcouncil",
        ".devmap",
        "dist",
        "build",
        ".next",
        ".venv",
        "venv",
    ];

    let mut found: Vec<(String, bool)> = Vec::new();
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(anchor.to_path_buf(), String::new(), 0)];

    while let Some((dir, rel_prefix, depth)) = stack.pop() {
        if depth >= 1 {
            if dir.join("Cargo.toml").is_file() {
                let rel_target = format!("{rel_prefix}/{CARGO_TARGET_DIR}");
                if anchor.join(&rel_target).is_dir()
                    && worktree.join(&rel_prefix).is_dir()
                    && worktree.join(&rel_target).symlink_metadata().is_err()
                {
                    found.push((rel_target, true));
                }
            }
            if dir.join("package.json").is_file() {
                let rel_nm = format!("{rel_prefix}/node_modules");
                if anchor.join(&rel_nm).is_dir()
                    && worktree.join(&rel_prefix).is_dir()
                    && worktree.join(&rel_nm).symlink_metadata().is_err()
                {
                    found.push((rel_nm, false));
                }
            }
        }
        if depth >= MAX_NESTED_SCAN_DEPTH {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        let mut children: Vec<(String, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if !ft.is_dir() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                continue;
            };
            if name.starts_with('.') || SKIP_DIRS.contains(&name.as_str()) {
                continue;
            }
            children.push((name, entry.path()));
        }
        children.sort_by(|a, b| b.0.cmp(&a.0));
        for (name, child_path) in children {
            let next_rel = if rel_prefix.is_empty() {
                name
            } else {
                format!("{rel_prefix}/{name}")
            };
            stack.push((child_path, next_rel, depth + 1));
        }
    }
    found
}

/// Whether the worktree's own ignore rules cover `dir_name/`. Exit 0 is
/// "ignored", 1 is "not ignored"; anything else — including a spawn deferred
/// under load — is no answer, and the caller copies nothing on no answer.
fn ignored_in(worktree: &Path, dir_name: &str) -> Result<bool, CommandError> {
    // The trailing slash: patterns like `node_modules/` match directories
    // only, and check-ignore judges the pathname exactly as given.
    let pathname = format!("{dir_name}/");
    let run = crate::engine::git_cli::git_captured(
        worktree,
        &["check-ignore", "-q", "--", pathname.as_str()],
    )?;
    match run.status_code {
        0 => Ok(true),
        1 => Ok(false),
        code => Err(format!(
            "git check-ignore could not say whether {pathname} is ignored (exit {code}): {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into()),
    }
}

/// Scans the cache directories in the anchor checkout and clones any the
/// worktree lacks and its git ignore rules cover.
///
/// Every candidate is attempted; any that could not be copied, or could not
/// be checked, makes the whole call an error naming each one (and naming
/// what was copied), so a caller never reads "done" over a missing cache.
/// A candidate git does not ignore is skipped, not an error: copying it
/// would put untracked files in the worktree.
pub fn reflink_ignored_caches(
    anchor: &Path,
    worktree: &Path,
    selection: &CacheSelection,
) -> Result<Vec<ReflinkResult>, CommandError> {
    let report = clone_ignored_caches(anchor, worktree, selection)?;
    if let Some(error) = report.error() {
        return Err(error.into());
    }
    match report.low_disk {
        Some(low) => Err(low.message().into()),
        None => Ok(report.copied),
    }
}

/// The anchor repository's linked worktrees other than `worktree`, by path. A
/// listing that fails counts nobody: the budget then cannot refuse, and the
/// clone proceeds as it did before the budget existed.
fn other_worktrees(anchor: &Path, worktree: &Path) -> Vec<PathBuf> {
    let Some(anchor_text) = anchor.to_str() else {
        return vec![];
    };
    match crate::engine::worktree::list_worktrees_lite(anchor_text) {
        Ok(infos) => infos
            .into_iter()
            .filter(|info| !info.is_main && !info.is_bare)
            .map(|info| PathBuf::from(info.path))
            .filter(|path| {
                crate::engine::process::canonicalize_plain(path).ok()
                    != crate::engine::process::canonicalize_plain(worktree).ok()
            })
            .collect(),
        Err(error) => {
            log::warn!(
                "Clone budget not applied: the worktree list could not be read: {}",
                error.message()
            );
            vec![]
        }
    }
}

/// [`reflink_ignored_caches`], reporting a skip for want of disk apart from a
/// failure. Free space is read on the worktree's volume before each cache: a
/// volume below [`LOW_DISK_FLOOR`] gets no copy, and a byte-copied tree may
/// write no more than the cap or what would leave the floor. A volume that
/// cannot be read is unknown, never plentiful, and forces no skip.
pub fn clone_ignored_caches(
    anchor: &Path,
    worktree: &Path,
    selection: &CacheSelection,
) -> Result<CacheReport, CommandError> {
    if !anchor.exists() || !worktree.exists() {
        return Err("Both anchor and worktree paths must exist"
            .to_string()
            .into());
    }
    let mut report = CacheReport::default();
    if anchor == worktree {
        return Ok(report);
    }

    let virtualenvs: &[&str] = if selection.include_virtualenvs {
        VIRTUALENV_DIRS
    } else {
        &[]
    };
    let mut candidates: Vec<(String, bool)> = STANDARD_CACHE_DIRS
        .iter()
        .chain(virtualenvs)
        .map(|name| ((*name).to_string(), *name == CARGO_TARGET_DIR))
        .collect();
    for nested in discover_nested_cache_dirs(anchor, worktree) {
        if !candidates.iter().any(|(existing, _)| existing == &nested.0) {
            candidates.push(nested);
        }
    }

    let mut skipped: Vec<String> = Vec::new();
    // Other linked worktrees of the anchor's repository, listed once and
    // only when a budget applies.
    let mut siblings: Option<Vec<PathBuf>> = None;
    let mut cause = LowDiskCause::BelowFloor;
    let mut free_seen: Option<u64> = None;
    let mut cap_seen: Option<u64> = None;

    for (dir_name, is_cargo_target) in &candidates {
        let anchor_dir = anchor.join(dir_name);
        let worktree_dir = worktree.join(dir_name);
        if !anchor_dir.is_dir() || worktree_dir.symlink_metadata().is_ok() {
            continue;
        }
        let mut _budget_guard = None;
        if *is_cargo_target && selection.max_target_clones > 0 {
            let siblings = siblings.get_or_insert_with(|| other_worktrees(anchor, worktree));
            match TargetBudgetGuard::try_acquire(
                anchor,
                dir_name,
                siblings,
                selection.max_target_clones as usize,
            ) {
                Ok(guard) => _budget_guard = Some(guard),
                Err(holding) => {
                    report.clone_budget = Some(format!(
                        "'{dir_name}' was not cloned: {holding} other worktree(s) already hold one and the build-cache clone budget is {}. A build here starts cold. Change it in Settings → Repo hygiene → Build-cache clones.",
                        selection.max_target_clones
                    ));
                    continue;
                }
            }
        }
        match ignored_in(worktree, dir_name) {
            Ok(true) => {}
            Ok(false) => {
                log::info!(
                    "Not copying '{dir_name}' into '{}': git does not ignore it there",
                    worktree.display()
                );
                continue;
            }
            Err(err) => {
                report
                    .failures
                    .push(format!("{dir_name}: {err}", err = err.message()));
                continue;
            }
        }
        let mut caps = selection.caps;
        let mut reservation = None;
        let unknown_mid_copy = std::cell::Cell::new(false);
        match read_free(selection.free_space, worktree) {
            Reading::Value(free) => {
                free_seen = Some(free);
                if free < LOW_DISK_FLOOR {
                    skipped.push(dir_name.clone());
                    continue;
                }
                // What the copy may write is what the tree occupies on the
                // destination volume; a clone-only copy (target/) writes none.
                let planned = if *is_cargo_target {
                    0
                } else {
                    match estimate_allocated(&anchor_dir, caps, dest_block(caps, worktree)) {
                        Ok((planned, _, _)) => planned,
                        Err(CopyStop::CapHit { .. }) => {
                            cause = LowDiskCause::ByteCap;
                            cap_seen = Some(caps.max_bytes);
                            skipped.push(dir_name.clone());
                            continue;
                        }
                        Err(stop) => {
                            report
                                .failures
                                .push(format!("{dir_name}: {}", stop.into_message()));
                            continue;
                        }
                    }
                };
                let held = Reservation::take(volume_of(worktree), free - LOW_DISK_FLOOR, planned);
                if held.bytes < planned {
                    cause = if held.contended {
                        LowDiskCause::HeadroomReserved
                    } else {
                        LowDiskCause::BelowFloor
                    };
                    skipped.push(dir_name.clone());
                    continue;
                }
                caps.max_bytes = held.bytes;
                reservation = Some(held);
            }
            Reading::Unavailable(_) => report.disk_unknown = true,
        }
        let recheck = || {
            let reading = read_free(selection.free_space, worktree);
            if matches!(reading, Reading::Unavailable(_)) {
                unknown_mid_copy.set(true);
            }
            reading
        };
        if *is_cargo_target {
            let target_res = clone_cargo_target(anchor, worktree, &anchor_dir, &worktree_dir, caps);
            drop(reservation);
            report.disk_unknown |= unknown_mid_copy.get();
            match target_res {
                Ok(res) => {
                    mark_macos_backup_excluded(&worktree_dir);
                    report.copied.push(res);
                    record_target_source(&mut report.target_source, TargetCacheSource::Anchor);
                    maybe_refresh_target_snapshot(
                        anchor,
                        &anchor_dir,
                        dir_name,
                        caps,
                        selection.free_space,
                    );
                }
                Err(TargetCloneError::ActiveBuild(anchor_reason)) => {
                    // Anchor holds an exclusive Cargo build lock. Probe same-volume
                    // fallbacks in order: (1) clean anchor snapshot under
                    // `<git-common-dir>/gitpulse/target-snapshots/`, (2) idle linked
                    // sibling worktree whose Cargo locks permit `try_lock_shared()`.
                    if let Some(res) = try_clone_target_from_snapshot(
                        anchor,
                        worktree,
                        dir_name,
                        &worktree_dir,
                        caps,
                    ) {
                        mark_macos_backup_excluded(&worktree_dir);
                        report.copied.push(res);
                        record_target_source(
                            &mut report.target_source,
                            TargetCacheSource::Snapshot,
                        );
                    } else {
                        let sibling_list =
                            siblings.get_or_insert_with(|| other_worktrees(anchor, worktree));
                        if let Some(res) = try_clone_target_from_siblings(
                            sibling_list,
                            worktree,
                            dir_name,
                            &worktree_dir,
                            caps,
                        ) {
                            mark_macos_backup_excluded(&worktree_dir);
                            report.copied.push(res);
                            record_target_source(
                                &mut report.target_source,
                                TargetCacheSource::Sibling,
                            );
                        } else {
                            record_target_source(
                                &mut report.target_source,
                                TargetCacheSource::SkippedActiveBuild,
                            );
                            report
                                .failures
                                .push(format!("{dir_name}: {}", anchor_reason.into_message()));
                        }
                    }
                }
                Err(TargetCloneError::Stop(CopyStop::BelowFloor { free })) => {
                    cause = LowDiskCause::BelowFloor;
                    free_seen = Some(free);
                    skipped.push(dir_name.clone());
                }
                Err(TargetCloneError::Stop(CopyStop::CapHit { .. })) => {
                    if caps.max_bytes < selection.caps.max_bytes {
                        cause = LowDiskCause::BelowFloor;
                    } else {
                        cause = LowDiskCause::ByteCap;
                        cap_seen = Some(caps.max_bytes);
                    }
                    skipped.push(dir_name.clone());
                }
                Err(TargetCloneError::Stop(stop)) => report
                    .failures
                    .push(format!("{dir_name}: {}", stop.into_message())),
            }
            continue;
        }
        let copied = copy_dir_rechecked(
            &anchor_dir,
            &worktree_dir,
            caps,
            CopyRules::default(),
            Some(&recheck),
        );
        drop(reservation);
        report.disk_unknown |= unknown_mid_copy.get();
        match copied {
            Ok(res) => {
                mark_macos_backup_excluded(&worktree_dir);
                report.copied.push(res);
            }
            Err(CopyStop::BelowFloor { free }) => {
                cause = LowDiskCause::BelowFloor;
                free_seen = Some(free);
                skipped.push(dir_name.clone());
            }
            Err(CopyStop::CapHit { .. }) => {
                // The cap, or the floor when the volume's headroom was the
                // smaller bound: nothing was copied, and that is advice.
                if caps.max_bytes < selection.caps.max_bytes {
                    cause = LowDiskCause::BelowFloor;
                } else {
                    cause = LowDiskCause::ByteCap;
                    cap_seen = Some(caps.max_bytes);
                }
                skipped.push(dir_name.clone());
            }
            Err(stop) => report
                .failures
                .push(format!("{dir_name}: {}", stop.into_message())),
        }
    }

    // After the cache directories, which it never reaches into.
    worktree_include::copy_included(anchor, worktree, selection, &mut report, &mut skipped);

    if !skipped.is_empty() {
        report.low_disk = Some(LowDisk {
            cause,
            free_bytes: free_seen,
            floor_bytes: LOW_DISK_FLOOR,
            cap_bytes: cap_seen,
            skipped,
        });
    }
    Ok(report)
}

/// Records the Cargo `target/` source in `slot`, keeping the most informative
/// outcome when a repository has multiple Cargo targets (preferring skips or
/// fallbacks over plain anchor clones so they are never masked).
fn record_target_source(slot: &mut Option<TargetCacheSource>, next: TargetCacheSource) {
    fn rank(src: TargetCacheSource) -> u8 {
        match src {
            TargetCacheSource::Anchor => 1,
            TargetCacheSource::Snapshot => 2,
            TargetCacheSource::Sibling => 3,
            TargetCacheSource::SkippedActiveBuild => 4,
        }
    }
    if slot.is_none_or(|prev| rank(next) >= rank(prev)) {
        *slot = Some(next);
    }
}

/// Returns true when `a` and `b` reside on the same filesystem volume.
fn same_volume(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        let va = volume_of(a);
        let vb = volume_of(b);
        va != 0 && va == vb
    }
    #[cfg(not(unix))]
    {
        let _ = (a, b);
        true
    }
}

/// Why cloning a Cargo `target/` directory did not succeed.
enum TargetCloneError {
    /// An active Cargo build holds an exclusive lock on the source `target/`.
    ActiveBuild(CommandError),
    /// Any other failure or bound stop.
    Stop(CopyStop),
}

/// Clones a Cargo target directory: a real directory, under its shared build
/// reader locks, by clone only, releasing the locks immediately after the CoW
/// tree copy into staging finishes and before rewriting recorded build-script
/// paths to the destination.
fn clone_cargo_target(
    source_root: &Path,
    worktree_root: &Path,
    source_dir: &Path,
    worktree_dir: &Path,
    caps: CowCaps,
) -> Result<ReflinkResult, TargetCloneError> {
    let from_target = utf8_path(source_dir, "Source")
        .map_err(|e| TargetCloneError::Stop(CopyStop::from(e)))?
        .trim_end_matches(['/', '\\']);
    let is_link = source_dir
        .symlink_metadata()
        .map_err(|e| {
            TargetCloneError::Stop(CopyStop::from(format!("Cannot read '{from_target}': {e}")))
        })?
        .file_type()
        .is_symlink();
    if is_link {
        return Err(TargetCloneError::Stop(CopyStop::from(
            "skipped: the anchor's target is a link to a shared build directory, which a clone would not follow"
                .to_string(),
        )));
    }
    let held = match hold_cargo_build_locks(source_dir) {
        Ok(held) => held,
        Err(CargoLockError::WouldBlock(reason)) => {
            return Err(TargetCloneError::ActiveBuild(
                reason.wrap(|reason| format!("skipped: {reason}")),
            ));
        }
        Err(CargoLockError::Other(reason)) => {
            return Err(TargetCloneError::Stop(CopyStop::from(
                reason.wrap(|reason| format!("skipped: {reason}")),
            )));
        }
    };
    clone_cargo_target_with_locks(
        source_dir,
        source_root,
        source_dir,
        worktree_root,
        worktree_dir,
        caps,
        held,
    )
    .map_err(TargetCloneError::Stop)
}

/// Copies `copy_src_dir` via CoW into staging while holding `held_locks`, drops
/// `held_locks` immediately once the CoW tree copy finishes, then rewrites
/// recorded build-script paths from `(rewrite_from_root, rewrite_from_target)`
/// to `(worktree_root, worktree_dir)` before atomic rename into `worktree_dir`.
fn clone_cargo_target_with_locks(
    copy_src_dir: &Path,
    rewrite_from_root: &Path,
    rewrite_from_target: &Path,
    worktree_root: &Path,
    worktree_dir: &Path,
    caps: CowCaps,
    held_locks: Vec<fs::File>,
) -> Result<ReflinkResult, CopyStop> {
    let from_target = utf8_path(rewrite_from_target, "Source")?.trim_end_matches(['/', '\\']);
    let to_target = utf8_path(worktree_dir, "Destination")?.trim_end_matches(['/', '\\']);
    let from_root = utf8_path(rewrite_from_root, "Source")?.trim_end_matches(['/', '\\']);
    let to_root = utf8_path(worktree_root, "Destination")?.trim_end_matches(['/', '\\']);
    let copy_src_str = utf8_path(copy_src_dir, "Source")?.trim_end_matches(['/', '\\']);
    let mut pairs = vec![(from_target, to_target), (from_root, to_root)];
    if copy_src_str != from_target && copy_src_str != from_root {
        pairs.push((copy_src_str, to_target));
    }
    pairs.sort_by_key(|a| std::cmp::Reverse(a.0.len()));
    let held = std::cell::RefCell::new(Some(held_locks));
    let rewrite = |staging: &Path| {
        // Release shared reader locks as soon as the CoW tree copy into
        // staging has completed, before mutating the private staging directory.
        drop(held.borrow_mut().take());
        rewrite_build_outputs(staging, &pairs)
    };
    copy_dir_staged(
        copy_src_dir,
        worktree_dir,
        caps,
        CopyRules {
            require_clone: true,
            finish: Some(&rewrite),
        },
    )
}

/// Tracks in-flight Cargo `target/` clones per `(anchor, dir_name)` so
/// concurrent worktree provisions using shared reader locks cannot exceed
/// `selection.max_target_clones`.
struct TargetBudgetGuard {
    key: (PathBuf, String),
}

impl TargetBudgetGuard {
    fn map() -> &'static Mutex<std::collections::HashMap<(PathBuf, String), usize>> {
        static INFLIGHT: std::sync::LazyLock<
            Mutex<std::collections::HashMap<(PathBuf, String), usize>>,
        > = std::sync::LazyLock::new(|| Mutex::new(std::collections::HashMap::new()));
        &INFLIGHT
    }

    fn try_acquire(
        anchor: &Path,
        dir_name: &str,
        siblings: &[PathBuf],
        limit: usize,
    ) -> Result<Self, usize> {
        let key = (
            fs::canonicalize(anchor).unwrap_or_else(|_| anchor.to_path_buf()),
            dir_name.to_string(),
        );
        let mut guard = Self::map().lock().unwrap_or_else(|e| e.into_inner());
        let holding = siblings
            .iter()
            .filter(|sibling| sibling.join(dir_name).is_dir())
            .count();
        let inflight = guard.get(&key).copied().unwrap_or(0);
        let total = holding.saturating_add(inflight);
        if total >= limit {
            return Err(total);
        }
        *guard.entry(key.clone()).or_insert(0) += 1;
        Ok(Self { key })
    }
}

impl Drop for TargetBudgetGuard {
    fn drop(&mut self) {
        let mut guard = Self::map().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = guard.get_mut(&self.key) {
            if *count <= 1 {
                guard.remove(&self.key);
            } else {
                *count -= 1;
            }
        }
    }
}

/// Relative path under `<git-common-dir>` where clean CoW Cargo `target/`
/// snapshots live, outside every working tree.
pub(crate) const TARGET_SNAPSHOTS_REL: &str = "gitpulse/target-snapshots";

/// Returns `<git-common-dir>/gitpulse/target-snapshots` for `repo`, if the
/// Git common directory can be resolved.
pub(crate) fn target_snapshots_dir(repo: &Path) -> Option<PathBuf> {
    crate::engine::git_cli::resolve_git_common_dir(repo)
        .ok()
        .map(|common| common.join(TARGET_SNAPSHOTS_REL))
}

fn is_real_dir(path: &Path) -> bool {
    path.symlink_metadata()
        .map(|m| m.file_type().is_dir())
        .unwrap_or(false)
}

fn is_symlink_or_non_dir(path: &Path) -> Result<bool, std::io::Error> {
    match path.symlink_metadata() {
        Ok(m) => Ok(!m.file_type().is_dir()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Reclaims all clean Cargo target snapshots under `snapshots_dir` if no
/// reader or refresher currently holds `.snapshot.lock`. Returns the logical
/// bytes removed.
#[allow(dead_code)]
pub(crate) fn reclaim_target_snapshots(snapshots_dir: &Path) -> Result<u64, CommandError> {
    reclaim_target_snapshots_with_check(snapshots_dir, |_| Ok(()))
}

/// Reclaims all clean Cargo target snapshots under `snapshots_dir` after
/// acquiring the exclusive `.snapshot.lock` and running `check_under_lock`
/// (e.g. a retention-age recheck). Keeps `.snapshot.lock` at its stable path
/// so concurrent readers/refreshers never lose mutual exclusion.
pub(crate) fn reclaim_target_snapshots_with_check<F>(
    snapshots_dir: &Path,
    check_under_lock: F,
) -> Result<u64, CommandError>
where
    F: FnOnce(&Path) -> Result<(), CommandError>,
{
    match snapshots_dir.symlink_metadata() {
        Ok(meta) => {
            if !meta.file_type().is_dir() {
                return Err(format!(
                    "Refusing to reclaim non-directory or symlinked snapshot path '{}'",
                    snapshots_dir.display()
                )
                .into());
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        Err(e) => {
            return Err(format!("Cannot inspect '{}': {e}", snapshots_dir.display()).into());
        }
    }
    if let Some(parent) = snapshots_dir.parent() {
        if !is_real_dir(parent) {
            return Err(format!(
                "Refusing to reclaim snapshot directory under symlinked parent '{}'",
                parent.display()
            )
            .into());
        }
    }
    let lock_path = snapshots_dir.join(".snapshot.lock");
    if let Ok(meta) = lock_path.symlink_metadata() {
        if meta.file_type().is_symlink() {
            return Err(format!(
                "Refusing to open symlinked snapshot lock '{}'",
                lock_path.display()
            )
            .into());
        }
    }
    let _guard = match fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
    {
        Ok(file) => match file.try_lock() {
            Ok(()) => file,
            Err(fs::TryLockError::WouldBlock) => {
                return Err("Cargo target snapshot is currently in use".into());
            }
            Err(fs::TryLockError::Error(e)) => {
                return Err(format!("Cannot lock '{}': {e}", lock_path.display()).into());
            }
        },
        Err(e) => return Err(format!("Cannot open '{}': {e}", lock_path.display()).into()),
    };
    check_under_lock(snapshots_dir)?;
    let bytes = estimate_allocated(snapshots_dir, CowCaps::DEFAULT, Some(4096))
        .map_or(0, |(_, _, logical)| logical);
    let read = fs::read_dir(snapshots_dir)
        .map_err(|e| format!("Cannot read '{}': {e}", snapshots_dir.display()))?;
    for entry in read {
        let entry = entry.map_err(|e| format!("Cannot list '{}': {e}", snapshots_dir.display()))?;
        let path = entry.path();
        if path == lock_path {
            continue;
        }
        let ft = entry
            .file_type()
            .map_err(|e| format!("Cannot inspect '{}': {e}", path.display()))?;
        let remove_res = if ft.is_dir() {
            fs::remove_dir_all(&path)
        } else {
            fs::remove_file(&path)
        };
        if let Err(e) = remove_res {
            if e.kind() != std::io::ErrorKind::NotFound {
                return Err(format!("Cannot remove '{}': {e}", path.display()).into());
            }
        }
    }
    Ok(bytes)
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct TargetSnapshotMeta {
    source_root: String,
    source_target: String,
    signature: String,
    created_at_secs: u64,
}

/// Injective, filesystem-safe encoding of a relative Cargo target path so
/// distinct nested targets (e.g. `a/b/target` vs `a--b/target`) never collide.
fn snapshot_key(dir_name: &str) -> String {
    let normalized = dir_name.trim_matches(['/', '\\']).replace('\\', "/");
    let mut out = String::with_capacity(normalized.len());
    for byte in normalized.bytes() {
        match byte {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'.' => out.push(byte as char),
            b'_' => out.push_str("__"),
            b'/' => out.push_str("_s"),
            other => {
                use std::fmt::Write as _;
                let _ = write!(out, "_x{other:02x}");
            }
        }
    }
    if out.is_empty() {
        "target".to_string()
    } else {
        out
    }
}

fn mtime_tag(path: &Path) -> u128 {
    fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos())
}

/// Samples direct entries of `dir` (bounded to 256 entries) and returns
/// `(count, max_mtime_nanos, total_len)` so in-place file overwrites change
/// the signature even when the parent directory mtime does not.
fn sample_dir_freshness(dir: &Path) -> (usize, u128, u64) {
    let Ok(entries) = fs::read_dir(dir) else {
        return (0, 0, 0);
    };
    let mut count = 0usize;
    let mut max_mtime = 0u128;
    let mut total_len = 0u64;
    for entry in entries.take(256).flatten() {
        count += 1;
        if let Ok(meta) = entry.metadata() {
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            if mtime > max_mtime {
                max_mtime = mtime;
            }
            if meta.is_file() {
                total_len = total_len.saturating_add(meta.len());
            }
        }
    }
    (count, max_mtime, total_len)
}

/// Lightweight signature of a Cargo `target/` directory's profile mtimes and
/// sampled build/fingerprint entries so we avoid redundant snapshot refreshes
/// while still detecting in-place rebuilds.
fn target_freshness_signature(target_dir: &Path) -> Option<String> {
    let entries = fs::read_dir(target_dir).ok()?;
    let mut parts = Vec::new();
    for (index, entry) in entries.enumerate() {
        if index >= MAX_TARGET_PROFILES {
            return None;
        }
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !path.is_dir() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let mut lock_tags = Vec::with_capacity(CARGO_LOCK_FILES.len());
        for lock_name in CARGO_LOCK_FILES {
            lock_tags.push(mtime_tag(&path.join(lock_name)));
        }
        let profile_sample = sample_dir_freshness(&path);
        let deps_sample = sample_dir_freshness(&path.join("deps"));
        let build_sample = sample_dir_freshness(&path.join("build"));
        let fp_sample = sample_dir_freshness(&path.join(".fingerprint"));
        parts.push(format!(
            "{name}:{}:{}:{}:{:?}:{profile_sample:?}:{deps_sample:?}:{build_sample:?}:{fp_sample:?}",
            mtime_tag(&path),
            mtime_tag(&path.join("deps")),
            mtime_tag(&path.join("build")),
            lock_tags
        ));
    }
    parts.sort();
    Some(parts.join("|"))
}

fn open_snapshot_lock(snapshots_dir: &Path) -> Result<fs::File, std::io::Error> {
    if is_symlink_or_non_dir(snapshots_dir)? {
        return Err(std::io::Error::other(
            "snapshot directory must not be a symlink",
        ));
    }
    fs::create_dir_all(snapshots_dir)?;
    let lock_path = snapshots_dir.join(".snapshot.lock");
    if let Ok(meta) = lock_path.symlink_metadata() {
        if meta.file_type().is_symlink() {
            return Err(std::io::Error::other("snapshot lock must not be a symlink"));
        }
    }
    fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)
}

/// Best-effort refresh of a single CoW-reflinked clean snapshot under
/// `<git-common-dir>/gitpulse/target-snapshots/current/<key>/`.
fn maybe_refresh_target_snapshot(
    anchor_root: &Path,
    anchor_dir: &Path,
    dir_name: &str,
    caps: CowCaps,
    free_space: FreeSpace,
) {
    let Some(snapshots_dir) = target_snapshots_dir(anchor_root) else {
        return;
    };
    let Some(common_parent) = snapshots_dir.parent() else {
        return;
    };
    if is_symlink_or_non_dir(common_parent).unwrap_or(true)
        || is_symlink_or_non_dir(&snapshots_dir).unwrap_or(true)
    {
        return;
    }
    if !same_volume(anchor_dir, common_parent) {
        return;
    }
    if let Reading::Value(free) = read_free(free_space, common_parent) {
        if free < LOW_DISK_FLOOR {
            return;
        }
    }
    let Some(signature) = target_freshness_signature(anchor_dir) else {
        return;
    };
    let key = snapshot_key(dir_name);
    let current_root = snapshots_dir.join("current");
    let current_slot = current_root.join(&key);
    if is_symlink_or_non_dir(&current_root).unwrap_or(true)
        || is_symlink_or_non_dir(&current_slot).unwrap_or(true)
    {
        return;
    }
    let meta_path = current_slot.join("meta.json");
    let data_path = current_slot.join("target");
    if is_real_dir(&data_path) {
        if let Ok(raw) = fs::read_to_string(&meta_path) {
            if let Ok(existing) = serde_json::from_str::<TargetSnapshotMeta>(&raw) {
                if existing.signature == signature {
                    return;
                }
            }
        }
    }

    let Ok(lock_file) = open_snapshot_lock(&snapshots_dir) else {
        return;
    };
    // Only one lane refreshes at a time; concurrent lanes skip without waiting.
    if lock_file.try_lock().is_err() {
        return;
    }
    mark_macos_backup_excluded(&snapshots_dir);

    // Re-check freshness under the exclusive snapshot lock.
    if is_real_dir(&data_path) {
        if let Ok(raw) = fs::read_to_string(&meta_path) {
            if let Ok(existing) = serde_json::from_str::<TargetSnapshotMeta>(&raw) {
                if existing.signature == signature {
                    return;
                }
            }
        }
    }

    // Hold shared reader locks on the anchor target during the CoW copy so the
    // snapshot can never capture a torn mid-build tree.
    let Ok(anchor_locks) = hold_cargo_build_locks(anchor_dir) else {
        return;
    };
    static SNAPSHOT_SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SNAPSHOT_SEQ.fetch_add(1, Ordering::Relaxed);
    let staging_slot = snapshots_dir.join(format!(".staging-{}-{seq}", std::process::id()));
    let mut guard = StagingGuard {
        path: &staging_slot,
        armed: true,
    };
    if fs::create_dir_all(&staging_slot).is_err() {
        return;
    }
    let staging_target = staging_slot.join("target");
    let cloned = copy_dir_staged(
        anchor_dir,
        &staging_target,
        caps,
        CopyRules {
            require_clone: true,
            finish: None,
        },
    );
    drop(anchor_locks);
    if cloned.is_err() {
        return;
    }

    let (Some(source_root), Some(source_target)) = (anchor_root.to_str(), anchor_dir.to_str())
    else {
        return;
    };
    let meta = TargetSnapshotMeta {
        source_root: source_root.trim_end_matches(['/', '\\']).to_string(),
        source_target: source_target.trim_end_matches(['/', '\\']).to_string(),
        signature,
        created_at_secs: std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
    };
    let Ok(meta_json) = serde_json::to_vec(&meta) else {
        return;
    };
    if fs::write(staging_slot.join("meta.json"), meta_json).is_err() {
        return;
    }
    mark_macos_backup_excluded(&staging_slot);

    if fs::create_dir_all(&current_root).is_err() {
        return;
    }
    mark_macos_backup_excluded(&current_root);

    // Bounded to at most one active generation per target key: swap old out,
    // move staging in, delete old.
    let old_slot = snapshots_dir.join(format!(".old-{}-{seq}", std::process::id()));
    let moved_old = current_slot.exists() && fs::rename(&current_slot, &old_slot).is_ok();
    if fs::rename(&staging_slot, &current_slot).is_ok() {
        guard.armed = false;
        if moved_old {
            let _ = fs::remove_dir_all(&old_slot);
        }
    } else if moved_old {
        let _ = fs::rename(&old_slot, &current_slot);
    }

    // Reclaim any leftover `.staging-*` or `.old-*` from prior interrupted runs.
    if let Ok(entries) = fs::read_dir(&snapshots_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name_s = name.to_string_lossy();
            if name_s.starts_with(".staging-") || name_s.starts_with(".old-") {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
    }
}

/// Attempts to clone `dir_name` from a clean snapshot under
/// `<git-common-dir>/gitpulse/target-snapshots/` on the same volume.
fn try_clone_target_from_snapshot(
    anchor_root: &Path,
    worktree_root: &Path,
    dir_name: &str,
    worktree_dir: &Path,
    caps: CowCaps,
) -> Option<ReflinkResult> {
    let snapshots_dir = target_snapshots_dir(anchor_root)?;
    let current_root = snapshots_dir.join("current");
    let key = snapshot_key(dir_name);
    let slot = current_root.join(&key);
    let snapshot_target = slot.join("target");
    if !is_real_dir(&snapshots_dir)
        || !is_real_dir(&current_root)
        || !is_real_dir(&slot)
        || !is_real_dir(&snapshot_target)
    {
        return None;
    }
    let canon_snapshots = fs::canonicalize(&snapshots_dir).ok()?;
    let canon_target = fs::canonicalize(&snapshot_target).ok()?;
    if !canon_target.starts_with(&canon_snapshots) {
        return None;
    }
    if !same_volume(&canon_target, worktree_root) {
        return None;
    }
    let lock_file = open_snapshot_lock(&snapshots_dir).ok()?;
    if lock_file.try_lock_shared().is_err() {
        return None;
    }
    let meta: Option<TargetSnapshotMeta> = fs::read_to_string(slot.join("meta.json"))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok());
    let (rewrite_from_root, rewrite_from_target) = match meta {
        Some(m) => (PathBuf::from(m.source_root), PathBuf::from(m.source_target)),
        None => (anchor_root.to_path_buf(), anchor_root.join(dir_name)),
    };
    clone_cargo_target_with_locks(
        &canon_target,
        &rewrite_from_root,
        &rewrite_from_target,
        worktree_root,
        worktree_dir,
        caps,
        vec![lock_file],
    )
    .ok()
}

/// Attempts to clone `dir_name` from an idle linked sibling worktree on the
/// same volume whose Cargo locks permit `try_lock_shared()`.
fn try_clone_target_from_siblings(
    siblings: &[PathBuf],
    worktree_root: &Path,
    dir_name: &str,
    worktree_dir: &Path,
    caps: CowCaps,
) -> Option<ReflinkResult> {
    for sibling in siblings {
        let sibling_target = sibling.join(dir_name);
        if !sibling_target
            .symlink_metadata()
            .map(|m| m.file_type().is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        if !same_volume(&sibling_target, worktree_root) {
            continue;
        }
        if let Ok(res) =
            clone_cargo_target(sibling, worktree_root, &sibling_target, worktree_dir, caps)
        {
            return Some(res);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::File;
    use std::io::Write;
    use tempfile::tempdir;

    #[test]
    fn test_reflink_copy_roundtrip() {
        let temp = tempdir().unwrap();
        let src = temp.path().join("source_cache");
        let dst = temp.path().join("dest_cache");

        fs::create_dir_all(src.join("sub")).unwrap();
        // Written and closed, not held open: a directory listing on Windows
        // reports a file's length as of its last close, so the walk measured a
        // file still open here as empty and copied no bytes of it.
        fs::write(src.join("file1.txt"), "Hello CoW!\n").unwrap();
        fs::write(src.join("sub/file2.txt"), "Nested CoW!\n").unwrap();

        let result = reflink_copy_dir(&src, &dst).expect("reflink_copy_dir failed");
        assert_eq!(result.files_cloned, 2);
        assert!(dst.join("file1.txt").exists());
        assert!(dst.join("sub/file2.txt").exists());
        let content = fs::read_to_string(dst.join("file1.txt")).unwrap();
        assert_eq!(content.trim(), "Hello CoW!");
    }

    #[test]
    fn test_reflink_ignored_caches_selective() {
        let (main, _parent, worktree) = anchor_and_worktree(&["node_modules"]);
        let anchor = main.path().canonicalize().unwrap();

        fs::create_dir_all(anchor.join("node_modules/pkg")).unwrap();
        let mut pkg_f = File::create(anchor.join("node_modules/pkg/index.js")).unwrap();
        writeln!(pkg_f, "module.exports = true;").unwrap();

        let results =
            reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default()).unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].files_cloned, 1);
        assert!(worktree.join("node_modules/pkg/index.js").exists());

        // Second call should not overwrite existing
        let second =
            reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default()).unwrap();
        assert_eq!(second.len(), 0);
    }

    /// Entries directly under `dir`, so a test can say "nothing was left".
    fn entries(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    /// `levels` nested directories under `root`, with a file at the bottom.
    fn deep_tree(root: &Path, levels: usize) -> PathBuf {
        let mut dir = root.to_path_buf();
        for level in 1..=levels {
            dir = dir.join(format!("d{level}"));
        }
        fs::create_dir_all(&dir).unwrap();
        let leaf = dir.join("leaf.txt");
        fs::write(&leaf, "bottom").unwrap();
        leaf
    }

    /// A tree deeper than the walk's depth bound is copied whole or not at
    /// all: the walk used to skip the deeper directories, leave them empty,
    /// and report success.
    #[test]
    fn a_tree_past_the_depth_bound_is_copied_whole_or_not_at_all() {
        let temp = tempdir().unwrap();
        let src = temp.path().join("src");
        let leaf = deep_tree(&src, 13);
        let relative = leaf.strip_prefix(&src).unwrap().to_path_buf();

        // Under the default bounds a 13-deep tree is an ordinary one.
        let dst = temp.path().join("dst");
        let result = reflink_copy_dir(&src, &dst).expect("copied");
        assert!(dst.join(&relative).is_file(), "{result:?}");
        assert_eq!(result.files_cloned, 1);
        fs::remove_dir_all(&dst).unwrap();

        // Past the bound it is not copied at all, on either path (an APFS
        // clone that succeeded is discarded when it exceeds the bounds).
        let shallow = CowCaps {
            max_depth: 12,
            ..CowCaps::DEFAULT
        };
        let refused = reflink_copy_dir_bounded(&src, &dst, shallow, CopyRules::default());
        let error = refused.expect_err("a tree past the depth bound was reported copied");
        assert!(
            error.contains("12 directories deep"),
            "{error}",
            error = error.message()
        );
        assert_eq!(
            entries(temp.path()),
            ["src"],
            "a refused copy left something"
        );
    }

    /// The walk's own bound, without the APFS clone in front of it.
    #[test]
    fn the_fallback_walk_refuses_a_tree_past_its_depth_bound() {
        let temp = tempdir().unwrap();
        let src = temp.path().join("src");
        deep_tree(&src, 13);
        let dst = temp.path().join("dst");
        let shallow = CowCaps {
            max_depth: 12,
            ..CowCaps::DEFAULT
        };
        let error = fallback_reflink_copy(&src, &dst, shallow, false)
            .map(|tally| tally.files)
            .expect_err("past the bound");
        assert!(
            error.contains("12 directories deep"),
            "{error}",
            error = error.message()
        );
        let whole = temp.path().join("whole");
        let tally = fallback_reflink_copy(&src, &whole, CowCaps::DEFAULT, false).expect("copied");
        assert_eq!(tally.files, 1);
    }

    /// A tree with more entries than the cap yields an error and no
    /// destination, on the clone path and the walk alike.
    #[test]
    fn a_tree_past_the_entry_cap_leaves_no_destination() {
        let temp = tempdir().unwrap();
        let src = temp.path().join("src");
        fs::create_dir_all(src.join("pkg")).unwrap();
        for n in 0..5 {
            fs::write(src.join(format!("pkg/f{n}.js")), "x").unwrap();
        }
        let few = CowCaps {
            max_entries: 4,
            ..CowCaps::DEFAULT
        };
        let dst = temp.path().join("dst");
        let error = reflink_copy_dir_bounded(&src, &dst, few, CopyRules::default())
            .expect_err("past the cap");
        assert!(
            error.contains("more than 4 entries"),
            "{error}",
            error = error.message()
        );
        assert_eq!(entries(temp.path()), ["src"]);

        let walk = temp.path().join("walk");
        let error = fallback_reflink_copy(&src, &walk, few, false)
            .map(|tally| tally.files)
            .expect_err("past the cap");
        assert!(
            error.contains("more than 4 entries"),
            "{error}",
            error = error.message()
        );

        let roomy = CowCaps {
            max_entries: 6,
            ..CowCaps::DEFAULT
        };
        let result = reflink_copy_dir_bounded(&src, &dst, roomy, CopyRules::default())
            .expect("within the cap");
        assert_eq!(result.files_cloned, 5);
    }

    /// One unreadable file fails the copy, and the partial destination is
    /// removed rather than handed back as a cache that looks complete.
    #[cfg(unix)]
    #[test]
    fn an_unreadable_file_fails_the_copy_and_leaves_nothing() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempdir().unwrap();
        let src = temp.path().join("src");
        fs::create_dir_all(src.join("pkg")).unwrap();
        fs::write(src.join("pkg/a.js"), "a").unwrap();
        fs::write(src.join("pkg/locked.js"), "b").unwrap();
        fs::set_permissions(src.join("pkg/locked.js"), fs::Permissions::from_mode(0o000)).unwrap();
        let dst = temp.path().join("dst");
        let copied = reflink_copy_dir(&src, &dst);
        fs::set_permissions(src.join("pkg/locked.js"), fs::Permissions::from_mode(0o644)).unwrap();
        let error = copied.expect_err("a file that could not be read was reported copied");
        assert!(
            error.contains("locked.js"),
            "{error}",
            error = error.message()
        );
        assert_eq!(
            entries(temp.path()),
            ["src"],
            "the partial copy was left behind"
        );
    }

    /// A destination that is not valid UTF-8 is refused before anything is
    /// written: its lossy spelling names a different directory.
    #[cfg(unix)]
    #[test]
    fn a_path_that_is_not_utf8_is_refused_not_respelled() {
        use std::os::unix::ffi::OsStrExt;
        let temp = tempdir().unwrap();
        let src = temp.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("index.js"), "x").unwrap();
        let dst = temp.path().join(std::ffi::OsStr::from_bytes(b"cache-\xff"));
        let refused = reflink_copy_dir(&src, &dst);
        assert!(refused.is_err(), "{refused:?}");
        assert_eq!(entries(temp.path()), ["src"]);
    }

    /// A linked worktree of a fresh repository whose shared `info/exclude`
    /// ignores `ignored` (each a directory name).
    fn anchor_and_worktree(ignored: &[&str]) -> (tempfile::TempDir, tempfile::TempDir, PathBuf) {
        let (main, parent, linked) = crate::test_support::repo_with_worktrees(1);
        let rules: String = ignored.iter().map(|dir| format!("{dir}/\n")).collect();
        fs::create_dir_all(main.path().join(".git/info")).unwrap();
        fs::write(main.path().join(".git/info/exclude"), rules).unwrap();
        let worktree = linked.into_iter().next().unwrap();
        (main, parent, worktree)
    }

    /// A copy that failed is retried by the next sync instead of being
    /// skipped because its half-made destination now exists.
    #[cfg(unix)]
    #[test]
    fn a_failed_cache_copy_is_retried_by_the_next_sync() {
        use std::os::unix::fs::PermissionsExt;
        let (main, _parent, worktree) = anchor_and_worktree(&["node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        let locked = anchor.join("node_modules/pkg/locked.js");
        fs::create_dir_all(locked.parent().unwrap()).unwrap();
        fs::write(anchor.join("node_modules/pkg/index.js"), "i").unwrap();
        fs::write(&locked, "l").unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let first = reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default());
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(first.is_err(), "an incomplete copy was reported: {first:?}");
        assert!(!worktree.join("node_modules").exists());

        let second = reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default())
            .expect("retried");
        assert_eq!(second.len(), 1, "{second:?}");
        assert!(worktree.join("node_modules/pkg/locked.js").is_file());
        assert!(worktree.join("node_modules/pkg/index.js").is_file());
    }

    /// The directory names are candidates, not a licence: one the worktree's
    /// own ignore rules do not cover is never copied into it.
    #[test]
    fn a_cache_directory_git_does_not_ignore_is_not_copied() {
        let (main, _parent, worktree) = anchor_and_worktree(&[]);
        let anchor = main.path().canonicalize().unwrap();
        fs::create_dir_all(anchor.join("node_modules/pkg")).unwrap();
        fs::write(anchor.join("node_modules/pkg/index.js"), "i").unwrap();
        let copied =
            reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default()).expect("sync");
        assert!(copied.is_empty(), "{copied:?}");
        assert!(!worktree.join("node_modules").exists());
    }

    /// An ignore check that produced no answer is neither "ignored" nor
    /// "not ignored": nothing is copied, and the sync fails naming the cache.
    #[test]
    fn an_unanswered_ignore_check_fails_the_sync_and_copies_nothing() {
        let (main, _parent, worktree) = anchor_and_worktree(&["node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        fs::create_dir_all(anchor.join("node_modules/pkg")).unwrap();
        fs::write(anchor.join("node_modules/pkg/index.js"), "i").unwrap();
        let synced = crate::engine::process::with_forced_spawn_failure_of("check-ignore", || {
            reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default())
        });
        let error = synced.expect_err("an unchecked cache was copied or skipped silently");
        assert!(
            error.contains("node_modules"),
            "{error}",
            error = error.message()
        );
        assert!(!worktree.join("node_modules").exists());
    }

    /// A virtualenv embeds its own absolute path (`bin/activate`,
    /// `pyvenv.cfg`, script shebangs), so a copy runs the anchor's
    /// interpreter and installs into the anchor's environment.
    #[test]
    fn a_virtualenv_is_not_copied_by_default() {
        let (main, _parent, worktree) = anchor_and_worktree(&[".venv", "venv"]);
        let anchor = main.path().canonicalize().unwrap();
        simulated_venv(&anchor.join(".venv"));
        let copied =
            reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default()).expect("sync");
        assert!(copied.is_empty(), "{copied:?}");
        assert!(!worktree.join(".venv").exists());

        // A caller that asks for virtualenvs gets them.
        let opted_in = CacheSelection {
            include_virtualenvs: true,
            ..CacheSelection::default()
        };
        let copied = reflink_ignored_caches(&anchor, &worktree, &opted_in).expect("sync");
        assert_eq!(copied.len(), 1, "{copied:?}");
        assert!(worktree.join(".venv/pyvenv.cfg").is_file());
    }

    /// The layout `python -m venv` writes that matters here: the anchor's
    /// absolute path baked into the activation script and the config.
    /// Written by hand so the test does not depend on a Python on the host.
    fn simulated_venv(venv: &Path) {
        fs::create_dir_all(venv.join("bin")).unwrap();
        fs::write(
            venv.join("pyvenv.cfg"),
            format!(
                "home = /usr/bin\ncommand = /usr/bin/python3 -m venv {}\n",
                venv.display()
            ),
        )
        .unwrap();
        fs::write(
            venv.join("bin/activate"),
            format!("VIRTUAL_ENV=\"{}\"\nexport VIRTUAL_ENV\n", venv.display()),
        )
        .unwrap();
    }

    /// A worktree made on a branch without the anchor's tracked `vendor/`,
    /// beside an ignored virtualenv, starts with nothing git reports.
    #[test]
    fn a_new_worktree_gains_no_untracked_directories_from_the_anchor() {
        let (main, _parent, _linked) = crate::test_support::repo_with_worktrees(0);
        let anchor = main.path().canonicalize().unwrap();
        let base = crate::engine::git_cli::git_text(&anchor, &["rev-parse", "HEAD"]).unwrap();
        fs::create_dir_all(anchor.join("vendor/lib")).unwrap();
        fs::write(anchor.join("vendor/lib/mod.rs"), "pub fn f() {}\n").unwrap();
        crate::test_support::git_in(&anchor, &["add", "vendor"]);
        crate::test_support::git_in(&anchor, &["commit", "-q", "-m", "vendor"]);
        fs::write(anchor.join(".git/info/exclude"), ".venv/\nnode_modules/\n").unwrap();
        simulated_venv(&anchor.join(".venv"));
        fs::create_dir_all(anchor.join("node_modules/pkg")).unwrap();
        fs::write(anchor.join("node_modules/pkg/index.js"), "i").unwrap();

        let holder = tempdir().unwrap();
        let target = holder.path().join("lane");
        let created = crate::engine::worktree::add_worktree_extended(
            anchor.to_str().unwrap(),
            target.to_str().unwrap(),
            Some("before-vendor"),
            Some(base.trim()),
            false,
            true,
            false,
        )
        .expect("created");
        assert_eq!(created.cache_error, None);
        let status = crate::engine::git_cli::git_text(&target, &["status", "--porcelain"]).unwrap();
        assert_eq!(status.trim(), "", "the worktree starts with changes");
        assert!(target.join("node_modules/pkg/index.js").is_file());
        assert!(!target.join(".venv").exists());
        assert!(!target.join("vendor").exists());
    }

    /// An anchor whose ignored `target/` holds one build script's recorded
    /// output, written the way cargo writes it: absolute paths into the
    /// anchor's own target directory. Returns the anchor (canonical), the
    /// worktree, and the script's directory relative to `target/`.
    fn anchor_with_cargo_target() -> (
        tempfile::TempDir,
        tempfile::TempDir,
        PathBuf,
        PathBuf,
        PathBuf,
    ) {
        let (main, parent, worktree) = anchor_and_worktree(&["target", "node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        // Component by component: the tests compare this path's text with what
        // the rewrite wrote, and on Windows a `/` in a plain path stays a `/`.
        let script: PathBuf = "debug/build/ring-0f3a9c".split('/').collect();
        let out = anchor.join("target").join(&script).join("out");
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("libring_core.a"), "archive").unwrap();
        let out_text = out.to_str().unwrap();
        fs::write(
            anchor.join("target").join(&script).join("output"),
            format!(
                "cargo:rustc-link-lib=static=ring_core\ncargo:rustc-link-search=native={out_text}\n"
            ),
        )
        .unwrap();
        fs::write(
            anchor.join("target").join(&script).join("root-output"),
            out_text,
        )
        .unwrap();
        fs::create_dir_all(anchor.join("target/debug/deps")).unwrap();
        fs::write(anchor.join("target/debug/deps/libserde-1a2b.rlib"), "rlib").unwrap();
        fs::create_dir_all(anchor.join("node_modules/pkg")).unwrap();
        fs::write(anchor.join("node_modules/pkg/index.js"), "i").unwrap();
        (main, parent, anchor, worktree, script)
    }

    /// Measured 2026-11-14: `target` was cloned into every new worktree with
    /// no count or total budget. At the budget, a new worktree gets none and
    /// is told why; one more allowed and it is cloned as before.
    #[test]
    fn a_new_worktree_gets_no_cloned_target_once_the_clone_budget_is_reached() {
        with_emulated_clone(|| {
            let (main, _parent, linked) = crate::test_support::repo_with_worktrees(3);
            fs::create_dir_all(main.path().join(".git/info")).unwrap();
            fs::write(main.path().join(".git/info/exclude"), "target/\n").unwrap();
            let anchor = main.path().canonicalize().unwrap();
            fs::create_dir_all(anchor.join("target/debug/deps")).unwrap();
            fs::write(anchor.join("target/debug/deps/libserde-1a2b.rlib"), "rlib").unwrap();
            for held in &linked[..2] {
                fs::create_dir_all(held.join("target")).unwrap();
            }
            let fresh = &linked[2];

            let at_budget = CacheSelection {
                max_target_clones: 2,
                ..CacheSelection::default()
            };
            let report = clone_ignored_caches(&anchor, fresh, &at_budget).expect("synced");
            assert!(!fresh.join("target").exists(), "{report:?}");
            assert!(
                report.failures.is_empty(),
                "advice, not a failure: {report:?}"
            );
            let advice = report.clone_budget.expect("the skip is explained");
            assert!(advice.contains("2 other worktree(s)"), "{advice}");

            let roomier = CacheSelection {
                max_target_clones: 3,
                ..CacheSelection::default()
            };
            let report = clone_ignored_caches(&anchor, fresh, &roomier).expect("synced");
            assert!(report.clone_budget.is_none(), "{report:?}");
            assert!(fresh.join("target/debug/deps/libserde-1a2b.rlib").is_file());
        });
    }

    /// A cloned `target/` reuses the anchor's compiled dependencies, but
    /// cargo never reruns a registry build script, so the paths it recorded
    /// must name the clone's own out directories — not the anchor's, which
    /// a `cargo clean` there would pull out from under the worktree.
    #[test]
    fn a_cloned_cargo_target_records_its_own_paths_not_the_anchors() {
        with_emulated_clone(|| {
            let (_main, _parent, anchor, worktree, script) = anchor_with_cargo_target();
            let copied = reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default())
                .expect("synced");
            assert!(
                copied
                    .iter()
                    .any(|r| Path::new(&r.destination).file_name() == Some("target".as_ref())),
                "{copied:?}"
            );
            assert!(worktree
                .join("target/debug/deps/libserde-1a2b.rlib")
                .is_file());
            let anchor_target = anchor.join("target");
            let worktree_target = worktree.join("target");
            for name in ["output", "root-output"] {
                let cloned = fs::read_to_string(worktree_target.join(&script).join(name)).unwrap();
                assert_eq!(
                    cloned.matches(anchor_target.to_str().unwrap()).count(),
                    0,
                    "{name} still names the anchor: {cloned}"
                );
                assert!(
                    cloned.contains(worktree_target.join(&script).join("out").to_str().unwrap()),
                    "{name}: {cloned}"
                );
                let original = fs::read_to_string(anchor_target.join(&script).join(name)).unwrap();
                assert!(
                    original.contains(anchor_target.to_str().unwrap()),
                    "the anchor's own was rewritten"
                );
            }
        });
    }

    /// The anchor's `target/` as cargo >= 1.100 lays it out: no `deps/`; every unit has
    /// `build/<pkg>/<hash>/`, and a build-script run's recorded output is in `run/`
    /// (`stdout`, `stderr`, `root-output`) beside its `out/`. Returns the same tuple as
    /// [`anchor_with_cargo_target`], with the run unit's directory relative to `target/`.
    fn anchor_with_cargo_1_100_target() -> (
        tempfile::TempDir,
        tempfile::TempDir,
        PathBuf,
        PathBuf,
        PathBuf,
    ) {
        let (main, parent, worktree) = anchor_and_worktree(&["target", "node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        let unit: PathBuf = "debug/build/ring/0f3a9c11".split('/').collect();
        let unit_dir = anchor.join("target").join(&unit);
        let out = unit_dir.join("out");
        fs::create_dir_all(&out).unwrap();
        fs::create_dir_all(unit_dir.join("run")).unwrap();
        fs::create_dir_all(unit_dir.join("fingerprint")).unwrap();
        fs::write(out.join("libring_core.a"), "archive").unwrap();
        let out_text = out.to_str().unwrap();
        fs::write(
            unit_dir.join("run/stdout"),
            format!(
                "cargo:rustc-link-lib=static=ring_core\ncargo:rustc-link-search=native={out_text}\n"
            ),
        )
        .unwrap();
        fs::write(unit_dir.join("run/root-output"), out_text).unwrap();
        fs::write(unit_dir.join("run/stderr"), "").unwrap();
        // A compiled crate's unit: binary artifacts under `out/`, which are not read.
        let lib_out = anchor.join("target/debug/build/serde/aa11bb22/out");
        fs::create_dir_all(&lib_out).unwrap();
        fs::write(lib_out.join("libserde-aa11bb22.rlib"), "rlib").unwrap();
        fs::create_dir_all(anchor.join("node_modules/pkg")).unwrap();
        fs::write(anchor.join("node_modules/pkg/index.js"), "i").unwrap();
        assert!(
            !anchor.join("target/debug/deps").exists(),
            "this fixture is the layout with no deps/"
        );
        (main, parent, anchor, worktree, unit)
    }

    /// The 1.100 counterpart of the test above: the recorded output is
    /// `run/stdout` and `run/root-output` under `build/<pkg>/<hash>/`, and a clone that
    /// left them alone would hand cargo the anchor's `OUT_DIR` for a build script it
    /// will never rerun.
    #[test]
    fn a_cloned_cargo_1_100_target_records_its_own_paths_not_the_anchors() {
        with_emulated_clone(|| {
            let (_main, _parent, anchor, worktree, unit) = anchor_with_cargo_1_100_target();
            reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default()).expect("synced");
            let anchor_target = anchor.join("target");
            let worktree_target = worktree.join("target");
            assert!(worktree_target
                .join("debug/build/serde/aa11bb22/out/libserde-aa11bb22.rlib")
                .is_file());
            for name in ["run/stdout", "run/root-output"] {
                let cloned = fs::read_to_string(worktree_target.join(&unit).join(name)).unwrap();
                assert_eq!(
                    cloned.matches(anchor_target.to_str().unwrap()).count(),
                    0,
                    "{name} still names the anchor: {cloned}"
                );
                assert!(
                    cloned.contains(worktree_target.join(&unit).join("out").to_str().unwrap()),
                    "{name}: {cloned}"
                );
                let original = fs::read_to_string(anchor_target.join(&unit).join(name)).unwrap();
                assert!(
                    original.contains(anchor_target.to_str().unwrap()),
                    "the anchor's own {name} was rewritten"
                );
            }
            // The compiled crate's artifacts are cloned byte for byte, not rewritten.
            assert_eq!(
                fs::read(
                    worktree_target.join("debug/build/serde/aa11bb22/out/libserde-aa11bb22.rlib")
                )
                .unwrap(),
                b"rlib"
            );
        });
    }

    /// A cargo <= 1.99 script directory is not scanned for 1.100 units: a build script
    /// may generate any tree under its own `out/`, including a `run/stdout` that is not
    /// UTF-8, and that must neither be mistaken for a recorded output nor fail the clone.
    #[test]
    fn a_generated_run_directory_under_a_legacy_out_dir_is_not_a_cargo_1_100_unit() {
        with_emulated_clone(|| {
            let (_main, _parent, anchor, worktree, script) = anchor_with_cargo_target();
            let generated = anchor.join("target").join(&script).join("out/run");
            fs::create_dir_all(&generated).unwrap();
            fs::write(generated.join("stdout"), b"\xff\xfe").unwrap();
            reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default()).expect("synced");
            assert_eq!(
                fs::read(worktree.join("target").join(&script).join("out/run/stdout")).unwrap(),
                b"\xff\xfe"
            );
        });
    }

    /// An unrewritable `run/stdout` fails the clone whole, exactly as an unrewritable
    /// `output` does in the older layout.
    #[test]
    fn an_unrewritable_cargo_1_100_build_output_fails_the_target_clone_whole() {
        with_emulated_clone(|| {
            let (_main, _parent, anchor, worktree, unit) = anchor_with_cargo_1_100_target();
            fs::write(
                anchor.join("target").join(&unit).join("run/stdout"),
                b"cargo:x=\xff\n",
            )
            .unwrap();
            let error = reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default())
                .expect_err("an output that could not be rewritten was cloned");
            assert!(error.contains("target"), "{error}", error = error.message());
            assert!(!worktree.join("target").exists());
            assert!(worktree.join("node_modules/pkg/index.js").is_file());
        });
    }

    /// cargo >= 1.100 keeps `.cargo-build-lock` and `.cargo-artifact-lock` beside
    /// `.cargo-lock`. A build holding either one is a build in progress.
    #[test]
    fn a_cargo_1_100_build_lock_marks_the_anchor_build_in_progress() {
        with_emulated_clone(|| {
            for lock_name in CARGO_LOCK_FILES {
                let (_main, _parent, anchor, worktree, _unit) = anchor_with_cargo_1_100_target();
                let lock_path = anchor.join("target/debug").join(lock_name);
                fs::write(&lock_path, "").unwrap();
                let held = File::open(&lock_path).unwrap();
                held.lock().unwrap();
                let synced = reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default());
                held.unlock().unwrap();
                let error = synced.expect_err("a target/ under a held lock must be skipped");
                assert!(
                    error.contains("anchor build in progress") && error.contains(lock_name),
                    "{lock_name}: {error}",
                    error = error.message()
                );
                assert!(!worktree.join("target").exists(), "{lock_name}");

                reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default())
                    .expect("released, the next sync clones it");
                assert!(worktree.join("target/debug/build/ring").is_dir());
            }
        });
    }

    /// A build in progress in the anchor holds `target/debug/.cargo-lock`.
    /// The sync neither waits for it nor clones a half-written tree: target
    /// is skipped and the reason reported, and the other caches still land.
    #[test]
    fn a_cargo_target_mid_build_is_skipped_with_the_reason_and_without_waiting() {
        with_emulated_clone(|| {
            let (_main, _parent, anchor, worktree, _script) = anchor_with_cargo_target();
            let lock_path = anchor.join("target/debug/.cargo-lock");
            fs::write(&lock_path, "").unwrap();
            let held = File::open(&lock_path).unwrap();
            held.lock().unwrap();
            let started = Instant::now();
            let synced = reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default());
            let waited = started.elapsed();
            held.unlock().unwrap();
            let error = synced.expect_err("a skipped target/ must be reported");
            assert!(error.contains("target"), "{error}", error = error.message());
            assert!(
                error.contains("anchor build in progress"),
                "{error}",
                error = error.message()
            );
            assert!(
                waited < std::time::Duration::from_secs(10),
                "waited {waited:?}"
            );
            assert!(!worktree.join("target").exists());
            assert!(worktree.join("node_modules/pkg/index.js").is_file());

            // Released, the next sync clones it.
            reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default()).expect("synced");
            assert!(worktree
                .join("target/debug/deps/libserde-1a2b.rlib")
                .is_file());
        });
    }

    /// Multiple lanes provisioning simultaneously from an idle anchor share
    /// non-blocking reader locks (`try_lock_shared()`) and all clone `target/`
    /// in parallel with zero `WouldBlock` errors.
    #[test]
    fn concurrent_worktree_clones_share_cargo_reader_locks_without_would_block() {
        let (main, _parent, linked) = crate::test_support::repo_with_worktrees(4);
        fs::create_dir_all(main.path().join(".git/info")).unwrap();
        fs::write(main.path().join(".git/info/exclude"), "target/\n").unwrap();
        let anchor = main.path().canonicalize().unwrap();
        fs::create_dir_all(anchor.join("target/debug/deps")).unwrap();
        fs::write(anchor.join("target/debug/deps/libserde-1a2b.rlib"), "rlib").unwrap();
        for lock_name in CARGO_LOCK_FILES {
            fs::write(anchor.join("target/debug").join(lock_name), "").unwrap();
        }

        let barrier = std::sync::Arc::new(std::sync::Barrier::new(linked.len()));
        std::thread::scope(|scope| {
            let handles: Vec<_> = linked
                .iter()
                .map(|wt| {
                    let anchor = anchor.clone();
                    let wt = wt.clone();
                    let barrier = std::sync::Arc::clone(&barrier);
                    scope.spawn(move || {
                        with_emulated_clone(|| {
                            barrier.wait();
                            reflink_ignored_caches(&anchor, &wt, &CacheSelection::default())
                        })
                    })
                })
                .collect();
            for (idx, handle) in handles.into_iter().enumerate() {
                let copied = handle
                    .join()
                    .expect("worker thread panicked")
                    .unwrap_or_else(|e| panic!("lane {idx} failed: {}", e.message()));
                assert!(
                    copied
                        .iter()
                        .any(|r| Path::new(&r.destination).file_name() == Some("target".as_ref())),
                    "lane {idx} did not clone target: {copied:?}"
                );
                assert!(linked[idx]
                    .join("target/debug/deps/libserde-1a2b.rlib")
                    .is_file());
            }
        });
    }

    /// Cargo reader lock guards drop immediately after the CoW tree copy into
    /// staging completes and BEFORE `rewrite_build_outputs` runs, so an
    /// exclusive lock attempt on the anchor succeeds during path rewriting.
    #[test]
    fn cargo_reader_locks_drop_before_rewrite_build_outputs_runs() {
        with_emulated_clone(|| {
            let (_main, _parent, anchor, worktree, _script) = anchor_with_cargo_target();
            let lock_path = anchor.join("target/debug/.cargo-lock");
            fs::write(&lock_path, "").unwrap();

            let hook_ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let exclusive_ok = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let hook_ran_c = std::sync::Arc::clone(&hook_ran);
            let exclusive_ok_c = std::sync::Arc::clone(&exclusive_ok);
            let lock_path_c = lock_path.clone();

            BEFORE_REWRITE_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move |_staging| {
                    hook_ran_c.store(true, Ordering::SeqCst);
                    let f = File::open(&lock_path_c).unwrap();
                    if f.try_lock().is_ok() {
                        exclusive_ok_c.store(true, Ordering::SeqCst);
                        let _ = f.unlock();
                    }
                }));
            });
            let _reset = std::mem::DropGuard::new((), |()| {
                BEFORE_REWRITE_HOOK.with(|hook| {
                    *hook.borrow_mut() = None;
                });
            });

            let report = clone_ignored_caches(&anchor, &worktree, &CacheSelection::default())
                .expect("synced");
            assert!(report.failures.is_empty(), "{report:?}");
            assert_eq!(report.target_source, Some(TargetCacheSource::Anchor));
            assert!(
                hook_ran.load(Ordering::SeqCst),
                "rewrite_build_outputs was never invoked"
            );
            assert!(
                exclusive_ok.load(Ordering::SeqCst),
                "anchor Cargo lock was still held when rewrite_build_outputs ran"
            );
        });
    }

    /// When the anchor holds an exclusive Cargo build lock and an idle sibling
    /// worktree holds an unlocked `target/`, the new lane clones from the
    /// sibling and rewrites build-script paths to the new lane.
    #[test]
    fn mid_build_anchor_falls_back_to_idle_sibling_worktree_and_rewrites_paths() {
        with_emulated_clone(|| {
            let (main, _parent, linked) = crate::test_support::repo_with_worktrees(2);
            fs::create_dir_all(main.path().join(".git/info")).unwrap();
            fs::write(main.path().join(".git/info/exclude"), "target/\n").unwrap();
            let anchor = main.path().canonicalize().unwrap();
            let sibling = linked[0].canonicalize().unwrap();
            let fresh = linked[1].canonicalize().unwrap();

            // Anchor has an active build holding `.cargo-lock`.
            fs::create_dir_all(anchor.join("target/debug")).unwrap();
            let anchor_lock = anchor.join("target/debug/.cargo-lock");
            fs::write(&anchor_lock, "").unwrap();
            let held = File::open(&anchor_lock).unwrap();
            held.lock().unwrap();

            // Sibling has an idle, unlocked `target/` with build-script outputs naming sibling.
            let script: PathBuf = "debug/build/ring-0f3a9c".split('/').collect();
            let sibling_out = sibling.join("target").join(&script).join("out");
            fs::create_dir_all(&sibling_out).unwrap();
            fs::write(sibling_out.join("libring_core.a"), "archive").unwrap();
            let sibling_out_text = sibling_out.to_str().unwrap();
            fs::write(
                sibling.join("target").join(&script).join("output"),
                format!("cargo:rustc-link-search=native={sibling_out_text}\n"),
            )
            .unwrap();
            fs::write(
                sibling.join("target").join(&script).join("root-output"),
                sibling_out_text,
            )
            .unwrap();
            fs::write(sibling.join("target/debug/.cargo-lock"), "").unwrap();

            let report = clone_ignored_caches(&anchor, &fresh, &CacheSelection::default())
                .expect("synced via sibling");
            held.unlock().unwrap();

            assert!(report.failures.is_empty(), "{report:?}");
            assert_eq!(report.target_source, Some(TargetCacheSource::Sibling));
            assert!(fresh
                .join("target")
                .join(&script)
                .join("out/libring_core.a")
                .is_file());

            let fresh_target = fresh.join("target");
            let sibling_target = sibling.join("target");
            for name in ["output", "root-output"] {
                let rewritten = fs::read_to_string(fresh_target.join(&script).join(name)).unwrap();
                assert_eq!(
                    rewritten.matches(sibling_target.to_str().unwrap()).count(),
                    0,
                    "{name} still references sibling: {rewritten}"
                );
                assert!(
                    rewritten.contains(fresh_target.join(&script).join("out").to_str().unwrap()),
                    "{name} was not rewritten to fresh lane: {rewritten}"
                );
            }
        });
    }

    /// A warm clone from the anchor refreshes a single clean snapshot under
    /// `<git-common-dir>/gitpulse/target-snapshots/`. When the anchor later
    /// runs an active build, a new lane clones from that clean snapshot,
    /// rewrites paths to the new lane, and storage hygiene can reclaim it.
    #[test]
    fn warm_anchor_clone_refreshes_clean_snapshot_and_mid_build_falls_back_to_it() {
        with_emulated_clone(|| {
            let (main, _parent, linked) = crate::test_support::repo_with_worktrees(2);
            fs::create_dir_all(main.path().join(".git/info")).unwrap();
            fs::write(main.path().join(".git/info/exclude"), "target/\n").unwrap();
            let anchor = main.path().canonicalize().unwrap();
            let lane1 = linked[0].canonicalize().unwrap();
            let lane2 = linked[1].canonicalize().unwrap();

            let script: PathBuf = "debug/build/ring-0f3a9c".split('/').collect();
            let anchor_out = anchor.join("target").join(&script).join("out");
            fs::create_dir_all(&anchor_out).unwrap();
            fs::write(anchor_out.join("libring_core.a"), "archive").unwrap();
            let anchor_out_text = anchor_out.to_str().unwrap();
            fs::write(
                anchor.join("target").join(&script).join("output"),
                format!("cargo:rustc-link-search=native={anchor_out_text}\n"),
            )
            .unwrap();
            fs::write(
                anchor.join("target").join(&script).join("root-output"),
                anchor_out_text,
            )
            .unwrap();
            let anchor_lock = anchor.join("target/debug/.cargo-lock");
            fs::write(&anchor_lock, "").unwrap();

            // Warm clone from idle anchor creates the clean snapshot.
            let first = clone_ignored_caches(&anchor, &lane1, &CacheSelection::default())
                .expect("lane1 synced");
            assert!(first.failures.is_empty(), "{first:?}");
            assert_eq!(first.target_source, Some(TargetCacheSource::Anchor));

            let snapshots_dir = target_snapshots_dir(&anchor).expect("snapshots dir");
            assert!(
                snapshots_dir.join("current/target/target").is_dir(),
                "clean snapshot was not created under {}",
                snapshots_dir.display()
            );

            // Simulate an active build on the anchor; lane2 should fall back to
            // the clean snapshot (probed before idle siblings).
            let held = File::open(&anchor_lock).unwrap();
            held.lock().unwrap();
            let second = clone_ignored_caches(&anchor, &lane2, &CacheSelection::default())
                .expect("lane2 synced from snapshot");
            held.unlock().unwrap();

            assert!(second.failures.is_empty(), "{second:?}");
            assert_eq!(second.target_source, Some(TargetCacheSource::Snapshot));
            let lane2_target = lane2.join("target");
            let anchor_target = anchor.join("target");
            for name in ["output", "root-output"] {
                let rewritten = fs::read_to_string(lane2_target.join(&script).join(name)).unwrap();
                assert_eq!(
                    rewritten.matches(anchor_target.to_str().unwrap()).count(),
                    0,
                    "{name} still references anchor: {rewritten}"
                );
                assert!(
                    rewritten.contains(lane2_target.join(&script).join("out").to_str().unwrap()),
                    "{name} was not rewritten to lane2: {rewritten}"
                );
            }

            // Reclaim cleans up the snapshot payload while preserving the
            // stable `.snapshot.lock` coordination file.
            let freed = reclaim_target_snapshots(&snapshots_dir).expect("reclaimed");
            assert!(freed > 0);
            assert!(!snapshots_dir.join("current").exists());
            assert_ne!(snapshot_key("a/b/target"), snapshot_key("a--b/target"));
        });
    }

    /// A recorded build output that is not UTF-8 cannot be rewritten
    /// byte-exactly, so the target/ clone fails whole and nothing is left.
    #[test]
    fn an_unrewritable_build_output_fails_the_target_clone_whole() {
        with_emulated_clone(|| {
            let (_main, _parent, anchor, worktree, script) = anchor_with_cargo_target();
            fs::write(
                anchor.join("target").join(&script).join("output"),
                b"cargo:x=\xff\n",
            )
            .unwrap();
            let error = reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default())
                .expect_err("an output that could not be rewritten was cloned");
            assert!(error.contains("target"), "{error}", error = error.message());
            assert!(!worktree.join("target").exists());
            assert!(worktree.join("node_modules/pkg/index.js").is_file());
            assert_eq!(
                entries(&worktree)
                    .iter()
                    .filter(|name| name.contains("gitpulse-partial"))
                    .count(),
                0,
                "a staging tree was left"
            );
        });
    }

    /// Where nothing can be cloned (Windows, ext4, a cross-device FICLONE),
    /// target/ is skipped with the reason rather than byte-copied, and the
    /// other caches keep their byte-copy fallback.
    #[test]
    fn a_cargo_target_that_could_only_be_byte_copied_is_skipped_with_the_reason() {
        let (_main, _parent, anchor, worktree, _script) = anchor_with_cargo_target();
        let synced = with_forced_byte_copy(|| {
            reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default())
        });
        let error = synced.expect_err("a skipped target/ must be reported");
        assert!(
            error.contains("target: "),
            "{error}",
            error = error.message()
        );
        assert!(
            error.contains("never byte-copied"),
            "{error}",
            error = error.message()
        );
        assert!(
            error.contains("copied: node_modules"),
            "{error}",
            error = error.message()
        );
        assert!(!worktree.join("target").exists());
        assert!(worktree.join("node_modules/pkg/index.js").is_file());
        assert_eq!(
            entries(&worktree)
                .iter()
                .filter(|name| name.contains("gitpulse-partial"))
                .count(),
            0,
            "a staging tree was left"
        );
    }

    /// A target directory that is a link (a shared `CARGO_TARGET_DIR`) is not
    /// cloned: the clone would be the link, and the worktree would build in
    /// the anchor's directory.
    #[cfg(unix)]
    #[test]
    fn a_linked_cargo_target_is_skipped_with_the_reason() {
        let (main, _parent, worktree) = anchor_and_worktree(&["target"]);
        let anchor = main.path().canonicalize().unwrap();
        let shared = tempdir().unwrap();
        fs::create_dir_all(shared.path().join("debug")).unwrap();
        std::os::unix::fs::symlink(shared.path(), anchor.join("target")).unwrap();
        let error = reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default())
            .expect_err("a skipped target/ must be reported");
        assert!(
            error.contains("target: skipped"),
            "{error}",
            error = error.message()
        );
        assert!(worktree.join("target").symlink_metadata().is_err());
    }

    #[test]
    fn only_whole_path_prefixes_are_rewritten() {
        let from = "/w/a/target";
        let to = "/w/b/target";
        assert_eq!(
            replace_path_prefix(
                "x=/w/a/target/debug/out\ny=/w/a/target2/z\nroot=/w/a/target\n/w/a/target",
                from,
                to
            ),
            "x=/w/b/target/debug/out\ny=/w/a/target2/z\nroot=/w/b/target\n/w/b/target"
        );
        assert_eq!(
            replace_path_prefix("nothing here", from, to),
            "nothing here"
        );
    }

    #[test]
    fn nested_worktree_under_anchor_root_does_not_double_rewrite_target_paths() {
        let replacements = [
            (
                "/repo/src-tauri/target",
                "/repo/.gitpulse/worktrees/wt/src-tauri/target",
            ),
            ("/repo", "/repo/.gitpulse/worktrees/wt"),
        ];
        let input = concat!(
            "OUT=/repo/src-tauri/target/debug/build/pkg/out\n",
            "ROOT=/repo/src-tauri\n",
            "SIBLING=/repo2/target\n",
            "BARE=/repo/src-tauri/target\n",
        );
        let expected = concat!(
            "OUT=/repo/.gitpulse/worktrees/wt/src-tauri/target/debug/build/pkg/out\n",
            "ROOT=/repo/.gitpulse/worktrees/wt/src-tauri\n",
            "SIBLING=/repo2/target\n",
            "BARE=/repo/.gitpulse/worktrees/wt/src-tauri/target\n",
        );
        assert_eq!(replace_path_prefixes(input, &replacements), expected);
    }

    /// target/ passes the same ignore check as every other cache.
    #[test]
    fn a_cargo_target_git_does_not_ignore_is_not_cloned() {
        let (main, _parent, worktree) = anchor_and_worktree(&["node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        fs::create_dir_all(anchor.join("target/debug/deps")).unwrap();
        fs::write(anchor.join("target/debug/deps/liba.rlib"), "rlib").unwrap();
        let copied =
            reflink_ignored_caches(&anchor, &worktree, &CacheSelection::default()).expect("synced");
        assert!(copied.is_empty(), "{copied:?}");
        assert!(!worktree.join("target").exists());
    }

    fn roomy(_: &Path) -> Reading<u64> {
        Reading::Value(LOW_DISK_FLOOR + (400 << 30))
    }
    fn full(_: &Path) -> Reading<u64> {
        Reading::Value(LOW_DISK_FLOOR - 1)
    }
    fn tight(_: &Path) -> Reading<u64> {
        // Room for 4 bytes above the floor.
        Reading::Value(LOW_DISK_FLOOR + 4)
    }
    fn unreadable(_: &Path) -> Reading<u64> {
        Reading::Unavailable(crate::sysload::Why::Failed)
    }

    fn cache_with_file(anchor: &Path, bytes: usize) {
        fs::create_dir_all(anchor.join("node_modules/pkg")).unwrap();
        fs::write(anchor.join("node_modules/pkg/index.js"), vec![b'x'; bytes]).unwrap();
    }

    fn selection(free_space: FreeSpace) -> CacheSelection {
        CacheSelection {
            free_space,
            ..CacheSelection::default()
        }
    }

    /// Below the floor nothing is copied and nothing is left behind; the skip
    /// is typed and is not a failure.
    #[test]
    fn a_volume_below_the_floor_gets_no_copy_and_a_typed_low_disk() {
        let (main, _parent, worktree) = anchor_and_worktree(&["node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        cache_with_file(&anchor, 8);
        let report = clone_ignored_caches(&anchor, &worktree, &selection(full)).unwrap();
        assert!(
            report.copied.is_empty() && report.failures.is_empty(),
            "{report:?}"
        );
        let low = report.low_disk.expect("a typed low_disk");
        assert_eq!(low.cause, LowDiskCause::BelowFloor);
        assert_eq!(low.free_bytes, Some(LOW_DISK_FLOOR - 1));
        assert_eq!(low.skipped, vec!["node_modules".to_string()]);
        assert!(!worktree.join("node_modules").exists());
        assert!(entries(&worktree).iter().all(|n| !n.contains("partial")));
    }

    #[test]
    fn plenty_of_space_copies_and_reports_no_low_disk() {
        let (main, _parent, worktree) = anchor_and_worktree(&["node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        cache_with_file(&anchor, 8);
        let report = clone_ignored_caches(&anchor, &worktree, &selection(roomy)).unwrap();
        assert_eq!(report.copied.len(), 1);
        assert_eq!((report.low_disk, report.disk_unknown), (None, false));
        assert!(worktree.join("node_modules/pkg/index.js").is_file());
    }

    /// Unknown is its own state: the copy proceeds, and the report says the
    /// volume was not read rather than that it was fine.
    #[test]
    fn an_unreadable_volume_is_unknown_and_forces_no_skip() {
        let (main, _parent, worktree) = anchor_and_worktree(&["node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        cache_with_file(&anchor, 8);
        let report = clone_ignored_caches(&anchor, &worktree, &selection(unreadable)).unwrap();
        assert_eq!(report.copied.len(), 1, "{report:?}");
        assert!(report.low_disk.is_none());
        assert!(report.disk_unknown);
    }

    /// A byte-copied tree past the cap is not copied at all, the cap is
    /// named, and nothing is left behind.
    #[test]
    fn the_byte_cap_is_honoured_whole_or_nothing() {
        let (main, _parent, worktree) = anchor_and_worktree(&["node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        cache_with_file(&anchor, 100);
        let capped = CacheSelection {
            caps: CowCaps {
                max_bytes: 10,
                ..CowCaps::DEFAULT
            },
            free_space: roomy,
            ..CacheSelection::default()
        };
        let report =
            with_forced_byte_copy(|| clone_ignored_caches(&anchor, &worktree, &capped)).unwrap();
        assert!(
            report.copied.is_empty() && report.failures.is_empty(),
            "{report:?}"
        );
        let low = report.low_disk.expect("a typed low_disk");
        assert_eq!(low.cause, LowDiskCause::ByteCap);
        assert_eq!(low.cap_bytes, Some(10));
        assert!(low.message().contains("byte cap"));
        assert!(!worktree.join("node_modules").exists());
        assert!(entries(&worktree).iter().all(|n| !n.contains("partial")));
        // Under the cap the same tree copies.
        let ok =
            with_forced_byte_copy(|| clone_ignored_caches(&anchor, &worktree, &selection(roomy)))
                .unwrap();
        assert_eq!(ok.copied.len(), 1);
    }

    /// The cap is a typed stop, not state beside the copy: the same result
    /// comes back when the copy runs on a spawned thread.
    #[test]
    fn the_byte_cap_is_detected_when_the_copy_runs_on_a_spawned_thread() {
        let (main, _parent, worktree) = anchor_and_worktree(&["node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        cache_with_file(&anchor, 100);
        let capped = CacheSelection {
            caps: CowCaps {
                max_bytes: 10,
                ..CowCaps::DEFAULT
            },
            free_space: roomy,
            ..CacheSelection::default()
        };
        let report = std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    with_forced_byte_copy(|| clone_ignored_caches(&anchor, &worktree, &capped))
                })
                .join()
                .unwrap()
        })
        .unwrap();
        assert!(report.failures.is_empty(), "{report:?}");
        let low = report.low_disk.expect("a typed low_disk");
        assert_eq!(low.cause, LowDiskCause::ByteCap);
    }

    /// A copy that would leave the volume below the floor is skipped too,
    /// and says the floor, not the cap, bound it.
    #[test]
    fn a_copy_that_would_cross_the_floor_is_skipped() {
        let (main, _parent, worktree) = anchor_and_worktree(&["node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        cache_with_file(&anchor, 100);
        let report =
            with_forced_byte_copy(|| clone_ignored_caches(&anchor, &worktree, &selection(tight)))
                .unwrap();
        let low = report.low_disk.expect("a typed low_disk");
        assert_eq!(low.cause, LowDiskCause::BelowFloor);
        assert!(!worktree.join("node_modules").exists());
    }

    /// The legacy entry point reports a skip as an error, so a caller that
    /// only reads `Result` still hears it.
    #[test]
    fn the_result_entry_point_does_not_hide_a_low_disk_skip() {
        let (main, _parent, worktree) = anchor_and_worktree(&["node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        cache_with_file(&anchor, 8);
        let error = reflink_ignored_caches(&anchor, &worktree, &selection(full)).unwrap_err();
        assert!(
            error.contains("low disk"),
            "{error}",
            error = error.message()
        );
    }

    // ---- adversarial W4-L3 (adv-w4l3) ----

    fn staging_leftovers(dir: &Path) -> Vec<String> {
        entries(dir)
            .into_iter()
            .filter(|n| n.contains("gitpulse-partial"))
            .collect()
    }

    /// Attack 2: a panic mid-copy (here in the finish step) must not leave a
    /// staging directory beside the destination.
    #[test]
    fn adv_a_panic_mid_copy_leaves_no_staging_dir() {
        let parent = tempdir().unwrap();
        let src = parent.path().join("src");
        fs::create_dir_all(src.join("pkg")).unwrap();
        fs::write(src.join("pkg/a.js"), "a").unwrap();
        let dst = parent.path().join("dst");
        let boom = |_: &Path| -> Result<(), CommandError> { panic!("crash mid-copy") };
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            copy_dir_staged(
                &src,
                &dst,
                CowCaps::DEFAULT,
                CopyRules {
                    require_clone: false,
                    finish: Some(&boom),
                },
            )
        }));
        assert!(outcome.is_err());
        assert!(!dst.exists());
        assert_eq!(staging_leftovers(parent.path()), Vec::<String>::new());
    }

    /// Attack 2: a cap hit after many files were already written leaves
    /// neither destination nor staging.
    #[test]
    fn adv_a_cap_hit_after_many_files_leaves_nothing() {
        let parent = tempdir().unwrap();
        let src = parent.path().join("src");
        fs::create_dir_all(src.join("d")).unwrap();
        for i in 0..40 {
            fs::write(src.join("d").join(format!("f{i}")), [b'x'; 10]).unwrap();
        }
        let dst = parent.path().join("dst");
        let caps = CowCaps {
            max_bytes: 250,
            ..CowCaps::DEFAULT
        };
        let r = with_forced_byte_copy(|| copy_dir_staged(&src, &dst, caps, CopyRules::default()));
        assert!(matches!(r, Err(CopyStop::CapHit { .. })), "{r:?}");
        assert!(!dst.exists());
        assert_eq!(staging_leftovers(parent.path()), Vec::<String>::new());
    }

    /// Attack 2: an entry that is neither file, dir nor link (a FIFO) fails
    /// the copy after earlier files were written; nothing stays.
    #[cfg(unix)]
    #[test]
    fn adv_an_error_after_partial_progress_leaves_nothing() {
        let parent = tempdir().unwrap();
        let src = parent.path().join("src");
        fs::create_dir_all(&src).unwrap();
        for i in 0..5 {
            fs::write(src.join(format!("f{i}")), "x").unwrap();
        }
        let fifo = std::ffi::CString::new(src.join("zz-fifo").to_str().unwrap()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(fifo.as_ptr(), 0o600) }, 0);
        let dst = parent.path().join("dst");
        let r = with_forced_byte_copy(|| {
            copy_dir_staged(&src, &dst, CowCaps::DEFAULT, CopyRules::default())
        });
        assert!(r.is_err());
        assert!(!dst.exists());
        assert_eq!(staging_leftovers(parent.path()), Vec::<String>::new());
    }

    /// Attack 2: eight provisions race on the SAME destination (so the same
    /// parent): at least one wins, the winner is complete, nothing is left.
    #[test]
    fn adv_racing_copies_to_one_destination_leave_one_whole_copy_and_no_staging() {
        let parent = tempdir().unwrap();
        let src = parent.path().join("src");
        fs::create_dir_all(src.join("d")).unwrap();
        for i in 0..200 {
            fs::write(src.join("d").join(format!("f{i}")), [b'x'; 64]).unwrap();
        }
        let dst = parent.path().join("dst");
        let results: Vec<_> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    scope.spawn(|| {
                        with_forced_byte_copy(|| {
                            copy_dir_staged(&src, &dst, CowCaps::DEFAULT, CopyRules::default())
                        })
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).collect()
        });
        assert!(
            results.iter().filter(|r| r.is_ok()).count() >= 1,
            "{results:?}"
        );
        assert_eq!(fs::read_dir(dst.join("d")).unwrap().count(), 200);
        assert_eq!(staging_leftovers(parent.path()), Vec::<String>::new());
    }

    /// Attack 3, re-pointed when the cap became allocated-size accounting:
    /// 2000 one-byte files occupy a block each (megabytes on disk), so a
    /// 2000-byte cap REFUSES them, whole-or-nothing, rather than admitting a
    /// copy that is far over it.
    #[cfg(unix)]
    #[test]
    fn adv_the_cap_counts_physical_bytes_not_logical_length() {
        let parent = tempdir().unwrap();
        let src = parent.path().join("src");
        fs::create_dir_all(&src).unwrap();
        for i in 0..2000 {
            fs::write(src.join(format!("f{i}")), "x").unwrap();
        }
        let dst = parent.path().join("dst");
        let caps = CowCaps {
            max_bytes: 2000,
            ..CowCaps::DEFAULT
        };
        let r = with_forced_byte_copy(|| copy_dir_staged(&src, &dst, caps, CopyRules::default()));
        assert!(matches!(r, Err(CopyStop::CapHit { cap: 2000 })), "{r:?}");
        assert!(!dst.exists());
        assert_eq!(staging_leftovers(parent.path()), Vec::<String>::new());
    }

    /// Attack 3, re-pointed to allocated units: hard links are each written,
    /// so each name is counted. A cap just above two blocks admits the two
    /// small names; a cap of one block refuses them.
    #[cfg(unix)]
    #[test]
    fn adv_hard_links_are_counted_per_name() {
        use std::os::unix::fs::MetadataExt;
        let parent = tempdir().unwrap();
        let src = parent.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a"), [b'x'; 100]).unwrap();
        fs::hard_link(src.join("a"), src.join("b")).unwrap();
        let one_name = allocated(&fs::metadata(src.join("a")).unwrap(), None);
        let tight = CowCaps {
            max_bytes: one_name,
            ..CowCaps::DEFAULT
        };
        let d1 = parent.path().join("d1");
        let r = with_forced_byte_copy(|| copy_dir_staged(&src, &d1, tight, CopyRules::default()));
        assert!(matches!(r, Err(CopyStop::CapHit { .. })), "{r:?}");
        assert!(!d1.exists());
        let roomy = CowCaps {
            max_bytes: 2 * one_name,
            ..CowCaps::DEFAULT
        };
        let d2 = parent.path().join("d2");
        with_forced_byte_copy(|| copy_dir_staged(&src, &d2, roomy, CopyRules::default())).unwrap();
        assert_ne!(
            fs::metadata(d2.join("a")).unwrap().ino(),
            fs::metadata(d2.join("b")).unwrap().ino()
        );
    }

    /// Attack 3: a sparse file is counted by logical length (over-counts, the
    /// safe direction), so a sparse 64 MiB file trips a 10 MiB cap.
    #[cfg(unix)]
    #[test]
    fn adv_a_sparse_file_is_counted_by_logical_length() {
        let parent = tempdir().unwrap();
        let src = parent.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::File::create(src.join("s"))
            .unwrap()
            .set_len(64 << 20)
            .unwrap();
        let caps = CowCaps {
            max_bytes: 10 << 20,
            ..CowCaps::DEFAULT
        };
        let r = with_forced_byte_copy(|| {
            copy_dir_staged(&src, &parent.path().join("d"), caps, CopyRules::default())
        });
        assert!(matches!(r, Err(CopyStop::CapHit { .. })), "{r:?}");
    }

    /// Attack 3: symlinks (absolute, relative-escaping, to a directory) are
    /// copied as links: nothing outside the destination is written or read
    /// into the copy, and the link adds no bytes.
    #[cfg(unix)]
    #[test]
    fn adv_symlinks_in_a_cache_are_not_followed_and_nothing_escapes() {
        let parent = tempdir().unwrap();
        let outside = parent.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret"), [b'x'; 4096]).unwrap();
        let src = parent.path().join("src");
        fs::create_dir_all(src.join("sub")).unwrap();
        std::os::unix::fs::symlink(&outside, src.join("abs")).unwrap();
        std::os::unix::fs::symlink("../outside", src.join("sub/rel")).unwrap();
        std::os::unix::fs::symlink("sub", src.join("selfdir")).unwrap();
        let dst = parent.path().join("dst");
        let caps = CowCaps {
            max_bytes: 10,
            ..CowCaps::DEFAULT
        };
        with_forced_byte_copy(|| copy_dir_staged(&src, &dst, caps, CopyRules::default())).unwrap();
        assert!(dst
            .join("abs")
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(entries(&outside), vec!["secret".to_string()]);
        assert_eq!(fs::read_dir(&dst).unwrap().count(), 3);
    }

    /// Attack 3: a cache directory that is itself a symlink to an outside
    /// tree is walked through (followed) as the cache root, still capped.
    #[cfg(unix)]
    #[test]
    fn adv_a_symlinked_cache_root_is_followed_and_still_capped() {
        let parent = tempdir().unwrap();
        let outside = parent.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("big"), [b'x'; 100]).unwrap();
        let src = parent.path().join("node_modules");
        std::os::unix::fs::symlink(&outside, &src).unwrap();
        let caps = CowCaps {
            max_bytes: 10,
            ..CowCaps::DEFAULT
        };
        let r = with_forced_byte_copy(|| {
            copy_dir_staged(&src, &parent.path().join("d"), caps, CopyRules::default())
        });
        assert!(matches!(r, Err(CopyStop::CapHit { .. })), "{r:?}");
    }

    /// Attack 4: the free-space read is one snapshot per cache. A volume
    /// that fills after that read is never re-checked: the reader answers
    /// roomy once, then full, and the copy still runs to the end.
    #[test]
    fn adv_free_space_is_rechecked_during_a_copy() {
        use std::sync::atomic::AtomicUsize;
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn fills_after_first_read(_: &Path) -> Reading<u64> {
            if CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
                Reading::Value(LOW_DISK_FLOOR + 10_000)
            } else {
                Reading::Value(0)
            }
        }
        let (main, _parent, worktree) = anchor_and_worktree(&["node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        fs::create_dir_all(anchor.join("node_modules/p")).unwrap();
        for i in 0..50 {
            fs::write(anchor.join(format!("node_modules/p/f{i}")), [b'x'; 100]).unwrap();
        }
        // Where a volume has no block size to round files up to (Windows),
        // the fifty files plan 5,000 bytes against 10,000 of headroom and the
        // copy begins; only a re-check inside it stops it, and the real
        // 64 MiB interval would never be reached by 5 KB. Ten files of this
        // interval's worth is where the re-check falls.
        let report = with_recheck_every(1_000, || {
            with_forced_byte_copy(|| {
                clone_ignored_caches(&anchor, &worktree, &selection(fills_after_first_read))
            })
        })
        .unwrap();
        assert!(
            report.copied.is_empty(),
            "the copy ran to the end after the volume filled: free space is read once, not re-checked"
        );
    }

    /// Attack 4: lanes provisioning at once each read the same headroom and
    /// each spend all of it: 3 lanes x 800 B against 1000 B above the floor.
    #[test]
    fn adv_concurrent_lanes_cannot_jointly_cross_the_floor() {
        use std::sync::atomic::AtomicUsize;
        static ARRIVED: AtomicUsize = AtomicUsize::new(0);
        fn rendezvous(_: &Path) -> Reading<u64> {
            ARRIVED.fetch_add(1, Ordering::SeqCst);
            for _ in 0..50_000_000u64 {
                if ARRIVED.load(Ordering::SeqCst) >= 3 {
                    break;
                }
                std::thread::yield_now();
            }
            Reading::Value(LOW_DISK_FLOOR + 1000)
        }
        let lanes: Vec<_> = (0..3)
            .map(|_| anchor_and_worktree(&["node_modules"]))
            .collect();
        let written: u64 = std::thread::scope(|scope| {
            let handles: Vec<_> = lanes
                .iter()
                .map(|(main, _p, worktree)| {
                    scope.spawn(move || {
                        let anchor = main.path().canonicalize().unwrap();
                        cache_with_file(&anchor, 800);
                        with_forced_byte_copy(|| {
                            clone_ignored_caches(&anchor, worktree, &selection(rendezvous))
                        })
                        .unwrap()
                        .copied
                        .iter()
                        .map(|r| r.bytes_cloned)
                        .sum::<u64>()
                    })
                })
                .collect();
            handles.into_iter().map(|h| h.join().unwrap()).sum()
        });
        assert!(
            written <= 1000,
            "{written} B written against 1000 B of headroom"
        );
    }

    // ---- robustness and accounting (W4-L3 adversarial follow-up) ----

    /// A file that grew after it was measured is cut at the measured size.
    #[test]
    fn a_file_is_copied_only_up_to_the_size_it_was_measured_at() {
        let dir = tempdir().unwrap();
        fs::write(dir.path().join("grown"), [b'x'; 100]).unwrap();
        copy_bounded(
            &dir.path().join("grown"),
            &dir.path().join("out"),
            10,
            &mut || Ok(()),
        )
        .unwrap();
        assert_eq!(fs::metadata(dir.path().join("out")).unwrap().len(), 10);
    }

    /// Small files are charged what they occupy, so a cap in bytes is a cap
    /// on disk: two 1-byte files do not fit a cap of 2 bytes.
    #[cfg(unix)]
    #[test]
    fn small_files_are_charged_their_allocated_size() {
        let parent = tempdir().unwrap();
        let src = parent.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a"), "x").unwrap();
        fs::write(src.join("b"), "x").unwrap();
        let caps = CowCaps {
            max_bytes: 2,
            ..CowCaps::DEFAULT
        };
        let r = with_forced_byte_copy(|| {
            copy_dir_staged(&src, &parent.path().join("d"), caps, CopyRules::default())
        });
        assert!(matches!(r, Err(CopyStop::CapHit { .. })), "{r:?}");
    }

    /// Free space is read again as a long copy proceeds: a volume that fills
    /// after the first read ends the copy, whole-or-nothing.
    #[test]
    fn a_volume_that_fills_during_a_long_copy_ends_it_with_nothing_left() {
        use std::sync::atomic::AtomicUsize;
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        fn fills_after_first_read(_: &Path) -> Reading<u64> {
            if CALLS.fetch_add(1, Ordering::SeqCst) == 0 {
                Reading::Value(LOW_DISK_FLOOR + (4 << 30))
            } else {
                Reading::Value(0)
            }
        }
        // Seventy files of a sixty-fourth of the interval each: the run of
        // small files reaches a re-check before the last of them, as seventy
        // 1 MiB files did at the real 64 MiB interval.
        const EVERY: u64 = 1 << 20;
        let (main, _parent, worktree) = anchor_and_worktree(&["node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        fs::create_dir_all(anchor.join("node_modules/p")).unwrap();
        let part = vec![b'x'; (EVERY / 64) as usize];
        for i in 0..70 {
            fs::write(anchor.join(format!("node_modules/p/f{i}")), &part).unwrap();
        }
        let report = with_recheck_every(EVERY, || {
            with_forced_byte_copy(|| {
                clone_ignored_caches(&anchor, &worktree, &selection(fills_after_first_read))
            })
        })
        .unwrap();
        assert!(
            report.copied.is_empty() && report.failures.is_empty(),
            "{report:?}"
        );
        let low = report.low_disk.expect("a typed low_disk");
        assert_eq!(low.cause, LowDiskCause::BelowFloor);
        assert_eq!(low.free_bytes, Some(0));
        assert!(!worktree.join("node_modules").exists());
        assert!(staging_leftovers(&worktree).is_empty());
    }

    /// A reader that panics is an unreadable volume: the copy proceeds and
    /// the report says unknown.
    #[test]
    fn a_panicking_reader_is_an_unknown_volume() {
        fn boom(_: &Path) -> Reading<u64> {
            panic!("reader blew up")
        }
        let (main, _parent, worktree) = anchor_and_worktree(&["node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        cache_with_file(&anchor, 8);
        let report = clone_ignored_caches(&anchor, &worktree, &selection(boom)).unwrap();
        assert!(
            report.disk_unknown && report.low_disk.is_none(),
            "{report:?}"
        );
        assert_eq!(report.copied.len(), 1);
    }

    /// `copyfile(3)` can byte-copy across volumes without saying so; what it
    /// could write is counted first, against the cap, with no destination
    /// made.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_macos_copyfile_path_is_held_to_the_cap_before_it_runs() {
        let parent = tempdir().unwrap();
        let src = parent.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("big"), [b'x'; 100]).unwrap();
        let caps = CowCaps {
            max_bytes: 10,
            ..CowCaps::DEFAULT
        };
        let dst = parent.path().join("dst");
        let r = copy_dir_staged(&src, &dst, caps, CopyRules::default());
        assert!(matches!(r, Err(CopyStop::CapHit { .. })), "{r:?}");
        assert!(!dst.exists());
        assert!(staging_leftovers(parent.path()).is_empty());
    }
    // ---- round 2: dedupe-independent accounting, reservations, volumes ----

    /// A worktree that does not exist yet is on its nearest existing
    /// ancestor's volume, not on a shared key.
    #[cfg(unix)]
    #[test]
    fn a_missing_worktree_takes_its_ancestors_volume() {
        let dir = tempdir().unwrap();
        let missing = dir.path().join("a/b/c");
        assert_eq!(volume_of(&missing), volume_of(dir.path()));
        assert_ne!(volume_of(&missing), 0);
    }

    /// Allocated size follows the DESTINATION's block size: the same one-byte
    /// file is a 4 KiB charge on one volume and a 64 KiB charge on another.
    #[cfg(unix)]
    #[test]
    fn allocated_size_uses_the_destination_block_size() {
        let parent = tempdir().unwrap();
        let src = parent.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("a"), "x").unwrap();
        let meta = fs::metadata(src.join("a")).unwrap();
        assert_eq!(allocated(&meta, Some(1 << 16)), 1 << 16);
        assert!(allocated(&meta, Some(4096)) <= 4096.max(allocated(&meta, None)));
        // Through the copy: a cap that fits one 4 KiB block refuses the file
        // on a 64 KiB-block destination.
        let cap = 8192;
        let on_64k = CowCaps {
            max_bytes: cap,
            block_size: Some(1 << 16),
            ..CowCaps::DEFAULT
        };
        let r = with_forced_byte_copy(|| {
            copy_dir_staged(
                &src,
                &parent.path().join("d64"),
                on_64k,
                CopyRules::default(),
            )
        });
        assert!(matches!(r, Err(CopyStop::CapHit { .. })), "{r:?}");
        let on_4k = CowCaps {
            block_size: Some(4096),
            ..on_64k
        };
        with_forced_byte_copy(|| {
            copy_dir_staged(&src, &parent.path().join("d4"), on_4k, CopyRules::default())
        })
        .unwrap();
    }

    /// Concurrent copies' reservations are what a later copy is short of, and
    /// it says so rather than blaming the floor.
    #[test]
    fn a_shortfall_caused_by_concurrent_copies_names_that_reason() {
        const V: u64 = u64::MAX - 21;
        let first = Reservation::take(V, 1000, 800);
        let second = Reservation::take(V, 1000, 800);
        assert_eq!((first.bytes, first.contended), (800, false));
        assert_eq!((second.bytes, second.contended), (200, true));
        // A request the volume could never hold is the floor's, not a
        // reservation's.
        let third = Reservation::take(V, 100, 800);
        assert!(!third.contended);
        drop((first, second, third));
    }

    /// A clone-only tree (target/) writes nothing and so holds nothing.
    #[test]
    fn a_clone_only_copy_reserves_nothing() {
        const V: u64 = u64::MAX - 22;
        let held = Reservation::take(V, 1000, 0);
        assert_eq!((held.bytes, held.contended), (0, false));
        let other = Reservation::take(V, 1000, 1000);
        assert_eq!(other.bytes, 1000);
    }

    /// Sparse source, so the source tree is cheap: the destination is not,
    /// so the interval is 1 MiB rather than 64.
    #[test]
    fn a_huge_file_is_rechecked_between_chunks() {
        use std::sync::atomic::AtomicU64;
        const EVERY: u64 = 1 << 20;
        let parent = tempdir().unwrap();
        let src = parent.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::File::create(src.join("huge"))
            .unwrap()
            .set_len(3 * EVERY)
            .unwrap();
        let dst = parent.path().join("dst");
        let seen = AtomicU64::new(0);
        let recheck = || {
            // How much of the file is on disk when the volume is asked.
            let written = fs::read_dir(parent.path())
                .unwrap()
                .filter_map(Result::ok)
                .find(|e| e.file_name().to_string_lossy().contains("gitpulse-partial"))
                .and_then(|e| fs::metadata(e.path().join("huge")).ok())
                .map_or(0, |m| m.len());
            seen.store(written, Ordering::SeqCst);
            Reading::Value(0)
        };
        let r = with_recheck_every(EVERY, || {
            with_forced_byte_copy(|| {
                copy_dir_rechecked(
                    &src,
                    &dst,
                    CowCaps::DEFAULT,
                    CopyRules::default(),
                    Some(&recheck),
                )
            })
        });
        assert!(matches!(r, Err(CopyStop::BelowFloor { free: 0 })), "{r:?}");
        let at_stop = seen.load(Ordering::SeqCst);
        assert!(
            at_stop > 0 && at_stop < 3 * EVERY,
            "stopped after {at_stop} of {} bytes",
            3 * EVERY
        );
        assert!(!dst.exists());
        assert!(staging_leftovers(parent.path()).is_empty());
    }

    #[test]
    fn path_prefix_rewrite_handles_quotes_colons_and_lane_1_vs_lane_10_boundaries() {
        let from = "/w/lane-1";
        let to = "/w/lane-2";
        let input = concat!(
            "pub const OUT: &str = \"/w/lane-1/src-tauri/target/debug/build/pkg/out/gen.rs\";\n",
            "pub const SIBLING: &str = \"/w/lane-10/src-tauri/target\";\n",
            "pub const DASHED: &str = \"/w/lane-1-extra/target\";\n",
            "pub const DOTTED: &str = \"/w/lane-1.bak/target\";\n",
            "cargo:rustc-env=DIRS=/w/lane-1/a:/w/lane-10/b:/w/lane-1\n",
        );
        let expected = concat!(
            "pub const OUT: &str = \"/w/lane-2/src-tauri/target/debug/build/pkg/out/gen.rs\";\n",
            "pub const SIBLING: &str = \"/w/lane-10/src-tauri/target\";\n",
            "pub const DASHED: &str = \"/w/lane-1-extra/target\";\n",
            "pub const DOTTED: &str = \"/w/lane-1.bak/target\";\n",
            "cargo:rustc-env=DIRS=/w/lane-2/a:/w/lane-10/b:/w/lane-2\n",
        );
        assert_eq!(replace_path_prefix(input, from, to), expected);
    }

    #[test]
    fn cow_capability_classifiers_and_host_probe_report_backends_and_fallbacks() {
        let refs_ok = classify_windows_volume_caps("ReFS", 0x0800_0000);
        assert_eq!(refs_ok.backend, CowBackend::WindowsRefsDuplicateExtents);
        assert!(refs_ok.supported);
        assert_eq!(refs_ok.filesystem.as_deref(), Some("ReFS"));
        assert_eq!(refs_ok.fallback_reason, None);

        let refs_no_refcount = classify_windows_volume_caps("ReFS", 0);
        assert_eq!(refs_no_refcount.backend, CowBackend::ByteCopyFallback);
        assert!(!refs_no_refcount.supported);
        assert!(refs_no_refcount
            .fallback_reason
            .as_deref()
            .is_some_and(|r| r.contains("FILE_SUPPORTS_BLOCK_REFCOUNTING")));

        let ntfs = classify_windows_volume_caps("NTFS", 0);
        assert_eq!(ntfs.backend, CowBackend::ByteCopyFallback);
        assert!(!ntfs.supported);
        assert_eq!(ntfs.filesystem.as_deref(), Some("NTFS"));
        assert!(ntfs
            .fallback_reason
            .as_deref()
            .is_some_and(|r| r.contains("FSCTL_DUPLICATE_EXTENTS_TO_FILE")));

        let btrfs = classify_linux_fs_magic(0x9123_683E);
        assert_eq!(btrfs.backend, CowBackend::LinuxFiclone);
        assert!(btrfs.supported);
        let xfs = classify_linux_fs_magic(0x5846_5342);
        assert_eq!(xfs.backend, CowBackend::LinuxFiclone);
        assert!(xfs.supported);
        let ext4 = classify_linux_fs_magic(0xEF53);
        assert_eq!(ext4.backend, CowBackend::ByteCopyFallback);
        assert!(!ext4.supported);
        assert_eq!(ext4.filesystem.as_deref(), Some("ext4/ext3/ext2"));

        let apfs = classify_macos_fs_type("apfs");
        assert_eq!(apfs.backend, CowBackend::ApfsClonefile);
        assert!(apfs.supported);
        let hfs = classify_macos_fs_type("hfs");
        assert_eq!(hfs.backend, CowBackend::ByteCopyFallback);
        assert!(!hfs.supported);

        let dir = tempdir().unwrap();
        let host_probe = probe_cow_capability(&dir.path().join("nonexistent-child"));
        #[cfg(target_os = "macos")]
        {
            assert_eq!(host_probe.backend, CowBackend::ApfsClonefile);
            assert!(host_probe.supported);
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = host_probe.backend;
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn nested_cargo_targets_and_node_modules_clone_prune_incremental_rewrite_out_and_preserve_mtime(
    ) {
        let (main, _parent, worktree) =
            anchor_and_worktree(&["src-tauri/target", "rust/target", "frontend/node_modules"]);
        let anchor = main.path().canonicalize().unwrap();
        let wt = worktree.canonicalize().unwrap();

        // Create matching tracked workspace subdirectories in both anchor and worktree.
        for dir_base in [&anchor, &wt] {
            fs::create_dir_all(dir_base.join("src-tauri")).unwrap();
            fs::write(
                dir_base.join("src-tauri/Cargo.toml"),
                "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
            )
            .unwrap();
            fs::create_dir_all(dir_base.join("rust")).unwrap();
            fs::write(
                dir_base.join("rust/Cargo.toml"),
                "[package]\nname = \"engine\"\nversion = \"0.1.0\"\n",
            )
            .unwrap();
            fs::create_dir_all(dir_base.join("frontend")).unwrap();
            fs::write(dir_base.join("frontend/package.json"), "{}\n").unwrap();
        }

        let tauri_target = anchor.join("src-tauri/target");
        let build_pkg = tauri_target.join("debug/build/app-1234abcd");
        fs::create_dir_all(build_pkg.join("out")).unwrap();
        fs::create_dir_all(tauri_target.join("debug/incremental/app-sess")).unwrap();
        fs::write(
            tauri_target.join("debug/incremental/app-sess/dep-graph.bin"),
            b"stale-inc",
        )
        .unwrap();

        let output_file = build_pkg.join("output");
        fs::write(
            &output_file,
            format!(
                "cargo:rustc-link-search=native={}/out\ncargo:rerun-if-changed={}/src-tauri/tauri.conf.json\n",
                build_pkg.display(),
                anchor.display()
            ),
        )
        .unwrap();
        let gen_rs = build_pkg.join("out/generated.rs");
        fs::write(
            &gen_rs,
            format!(
                "pub const CONF: &str = \"{}/src-tauri/tauri.conf.json\";\npub const OUT: &str = \"{}/out\";\n",
                anchor.display(),
                build_pkg.display()
            ),
        )
        .unwrap();

        // Backdate `output` and `out/generated.rs` by 120 seconds so mtime preservation is observable.
        let past = std::time::SystemTime::now() - std::time::Duration::from_secs(120);
        for p in [&output_file, &gen_rs] {
            let f = fs::OpenOptions::new().write(true).open(p).unwrap();
            f.set_times(fs::FileTimes::new().set_modified(past))
                .unwrap();
        }
        let expected_mtime = fs::metadata(&gen_rs).unwrap().modified().unwrap();

        // Put a Mach-O 64-bit object inside `out/` containing the anchor path bytes; must NOT be corrupted.
        let macho_obj = build_pkg.join("out/native.o");
        let mut macho_bytes = vec![0xCF, 0xFA, 0xED, 0xFE, 0x00, 0x01];
        macho_bytes.extend_from_slice(anchor.to_string_lossy().as_bytes());
        fs::write(&macho_obj, &macho_bytes).unwrap();

        // Populate `rust/target` and `frontend/node_modules` as well.
        fs::create_dir_all(anchor.join("rust/target/debug/deps")).unwrap();
        fs::write(anchor.join("rust/target/debug/deps/libeng.rlib"), b"rlib").unwrap();
        fs::create_dir_all(anchor.join("frontend/node_modules/vite")).unwrap();
        fs::write(
            anchor.join("frontend/node_modules/vite/index.js"),
            b"export default 1;\n",
        )
        .unwrap();

        let report = clone_ignored_caches(&anchor, &wt, &selection(roomy)).unwrap();
        assert!(report.failures.is_empty(), "{report:?}");
        assert_eq!(report.copied.len(), 3, "{report:?}");

        // 1. `<profile>/incremental` was pruned from cloned target.
        assert!(!wt.join("src-tauri/target/debug/incremental").exists());
        assert!(wt.join("rust/target/debug/deps/libeng.rlib").is_file());
        assert!(wt.join("frontend/node_modules/vite/index.js").is_file());

        // 2. Both `output` and `out/generated.rs` rewrote target + root prefixes cleanly.
        let wt_build_pkg = wt.join("src-tauri/target/debug/build/app-1234abcd");
        let rewritten_output = fs::read_to_string(wt_build_pkg.join("output")).unwrap();
        assert!(
            !rewritten_output.contains(&*anchor.to_string_lossy()),
            "{rewritten_output}"
        );
        assert!(
            rewritten_output.contains(&format!("{}/src-tauri/tauri.conf.json", wt.display())),
            "{rewritten_output}"
        );
        let rewritten_gen = fs::read_to_string(wt_build_pkg.join("out/generated.rs")).unwrap();
        assert!(
            !rewritten_gen.contains(&*anchor.to_string_lossy()),
            "{rewritten_gen}"
        );
        assert!(
            rewritten_gen.contains(&format!("\"{}/out\"", wt_build_pkg.display())),
            "{rewritten_gen}"
        );

        // 3. `mtime` on rewritten `out/generated.rs` was preserved rather than bumped to `now()`.
        let actual_mtime = fs::metadata(wt_build_pkg.join("out/generated.rs"))
            .unwrap()
            .modified()
            .unwrap();
        let diff = actual_mtime
            .duration_since(expected_mtime)
            .unwrap_or_else(|e| e.duration());
        assert!(
            diff < std::time::Duration::from_secs(2),
            "mtime drifted by {diff:?}"
        );

        // 4. Mach-O object file inside `out/` was left byte-identical.
        assert_eq!(
            fs::read(wt_build_pkg.join("out/native.o")).unwrap(),
            macho_bytes
        );
    }
}

pub mod worktree_include;

/// Only the files the anchor's `.worktreeinclude` names, for a worktree made
/// without its build caches: the repository owner's list of local files is
/// not an optional cache, so every worktree GitPulse makes gets it.
/// [`clone_ignored_caches`] copies the same files after the caches.
pub fn copy_worktree_include(
    anchor: &Path,
    worktree: &Path,
    selection: &CacheSelection,
) -> CacheReport {
    let mut report = CacheReport::default();
    if anchor == worktree {
        return report;
    }
    let mut skipped = Vec::new();
    worktree_include::copy_included(anchor, worktree, selection, &mut report, &mut skipped);
    if !skipped.is_empty() {
        report.low_disk = Some(LowDisk {
            cause: LowDiskCause::BelowFloor,
            free_bytes: None,
            floor_bytes: LOW_DISK_FLOOR,
            cap_bytes: None,
            skipped,
        });
    }
    report
}

#[cfg(test)]
mod adv2;
