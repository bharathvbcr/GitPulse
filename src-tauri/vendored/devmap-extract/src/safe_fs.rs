//! Descriptor-based access to managed files. Directory links are refused before
//! a child is opened or created; file opens never truncate before validation.
//! Unix uses openat/O_NOFOLLOW. Windows retains directory handles without delete
//! sharing and opens reparse points themselves. No guarantees are made against
//! privileged processes or another process already executing as the same user.

use std::ffi::{OsStr, OsString};
use std::fs::{File, Metadata};
use std::io::{self, Read, Seek, Write};
use std::ops::{Deref, DerefMut};
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    ReadWrite,
    Append,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Creation {
    Never,
    IfMissing,
    New,
}

fn refused(reason: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason.into())
}

/// How long a Windows rename waits for a transient refusal to pass.
#[cfg_attr(not(windows), allow(dead_code))]
const WINDOWS_RENAME_BUDGET: std::time::Duration = std::time::Duration::from_secs(2);

/// Windows refuses to rename a file another handle has open without delete
/// sharing: `ERROR_ACCESS_DENIED` (5), `ERROR_SHARING_VIOLATION` (32) or
/// `ERROR_LOCK_VIOLATION` (33). Opening a file only to check it, as
/// `session_log::rotate_live` does before claiming the live log, is enough to
/// cause this. POSIX renames an open file without complaint. The refusal ends
/// when that handle closes.
#[cfg_attr(not(windows), allow(dead_code))]
fn is_transient_windows_refusal(error: &io::Error) -> bool {
    matches!(error.raw_os_error(), Some(5 | 32 | 33))
}

/// Run `operation` on a name that a concurrent caller may be renaming, and
/// on Windows wait out the refusals that race gives (see
/// [`is_transient_windows_refusal`]) for at most two seconds. Elsewhere it
/// runs once: POSIX neither refuses a rename because of an open handle nor an
/// open because of a rename in flight.
///
/// The race goes both ways on Windows. A rename is refused while another
/// handle holds the file without delete sharing, which every `safe_fs` open
/// does. An open is refused while a rename is in flight, because `std`'s
/// rename holds the file with `DELETE` access and `safe_fs` opens do not
/// share delete. [`PinnedDir::rename_child`] runs its rename through this; a
/// caller that opens a name it then renames, such as
/// `session_log::rotate_live`, runs that open through it too.
pub fn through_a_racing_rename<T>(operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    #[cfg(windows)]
    {
        rename_through_transient_refusals(
            operation,
            is_transient_windows_refusal,
            WINDOWS_RENAME_BUDGET,
        )
    }
    #[cfg(not(windows))]
    {
        let mut operation = operation;
        operation()
    }
}

/// Run `rename`, repeating it while `transient` calls its error one that
/// passes by itself, for at most `budget`.
///
/// A refusal that is not transient, or one still standing when the budget
/// ends, is returned as the last attempt's error, so a destination that really
/// is refused fails (only after the wait) and never reads as success. When the
/// handle that blocked the rename belonged to a racer that then moved the
/// source away, the retry ends in `NotFound`, which callers already read as
/// "someone else claimed it".
#[cfg_attr(not(windows), allow(dead_code))]
fn rename_through_transient_refusals<T>(
    mut rename: impl FnMut() -> io::Result<T>,
    transient: impl Fn(&io::Error) -> bool,
    budget: std::time::Duration,
) -> io::Result<T> {
    let deadline = std::time::Instant::now() + budget;
    let mut delay = std::time::Duration::from_millis(1);
    loop {
        match rename() {
            Err(error) if transient(&error) && std::time::Instant::now() + delay < deadline => {
                std::thread::sleep(delay);
                delay = (delay * 2).min(std::time::Duration::from_millis(50));
            }
            result => return result,
        }
    }
}

fn check_child_name(name: &OsStr) -> io::Result<()> {
    let mut components = Path::new(name).components();
    if !matches!(components.next(), Some(Component::Normal(_))) || components.next().is_some() {
        return Err(refused("managed child must be one filename"));
    }
    check_name(name)
}

fn check_name(name: &OsStr) -> io::Result<()> {
    if name.is_empty() {
        return Err(refused("managed filename is empty"));
    }
    #[cfg(windows)]
    if name.to_string_lossy().contains(':') {
        return Err(refused("alternate data streams are not managed file paths"));
    }
    Ok(())
}

fn absolute(path: &Path) -> io::Result<PathBuf> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    // macOS exposes these fixed system-root aliases. Resolve only this prefix,
    // never arbitrary user/repository links or a path containing one later on.
    #[cfg(target_os = "macos")]
    for name in ["var", "tmp"] {
        let alias = PathBuf::from("/").join(name);
        if let Ok(rest) = path.strip_prefix(&alias) {
            let target = PathBuf::from("/private").join(name);
            let metadata = std::fs::symlink_metadata(&alias)?;
            if metadata.file_type().is_symlink() {
                use std::os::unix::fs::MetadataExt;
                let link = std::fs::read_link(&alias)?;
                let link = if link.is_absolute() {
                    link
                } else {
                    Path::new("/").join(link)
                };
                if metadata.uid() != 0 || link != target {
                    return Err(refused("unrecognized system-root alias"));
                }
                return Ok(target.join(rest));
            }
        }
    }
    Ok(path)
}

/// Directory handles remain alive through every operation on a child file.
#[derive(Debug)]
pub struct PinnedDir {
    path: PathBuf,
    chain: Vec<File>,
}

impl PinnedDir {
    pub fn open(path: &Path, create: bool) -> io::Result<Self> {
        let path = absolute(path)?;
        let mut pinned = Self {
            path: PathBuf::new(),
            chain: Vec::new(),
        };
        for component in path.components() {
            if pinned.chain.len() >= 256 {
                return Err(refused("managed path exceeds 256 directory components"));
            }
            match component {
                Component::Prefix(prefix) => {
                    if matches!(prefix.kind(), std::path::Prefix::DeviceNS(_)) {
                        return Err(refused("device namespaces are not managed file paths"));
                    }
                    pinned.path.push(prefix.as_os_str());
                }
                Component::RootDir => {
                    pinned.path.push(component.as_os_str());
                    pinned.chain.push(open_directory_root(&pinned.path)?);
                }
                Component::CurDir => {}
                Component::Normal(_) | Component::ParentDir => {
                    let name = component.as_os_str();
                    check_name(name)?;
                    let parent = pinned
                        .chain
                        .last()
                        .ok_or_else(|| refused("managed path has no filesystem root"))?;
                    let next_path = pinned.path.join(name);
                    let child = open_directory_child(parent, &next_path, name, create)
                        .map_err(|error| io::Error::new(error.kind(), format!("cannot open managed directory {} without following links: {error}; use its real path", next_path.display())))?;
                    pinned.path = next_path;
                    pinned.chain.push(child);
                }
            }
        }
        if pinned.chain.is_empty() {
            return Err(refused("managed directory is missing"));
        }
        Ok(pinned)
    }

    pub fn open_file(
        &self,
        name: &OsStr,
        access: Access,
        creation: Creation,
    ) -> io::Result<SafeFile> {
        let parent = Self {
            path: self.path.clone(),
            chain: self
                .chain
                .iter()
                .map(File::try_clone)
                .collect::<io::Result<_>>()?,
        };
        parent.into_file(name, access, creation)
    }

    /// [`Self::open_file`] for a caller done with the directory: the file keeps
    /// these handles instead of a duplicate of each.
    fn into_file(self, name: &OsStr, access: Access, creation: Creation) -> io::Result<SafeFile> {
        check_child_name(name)?;
        let file = open_regular_child(&self, name, access, creation)?;
        let initial = check_regular(&file, access != Access::Read)?;
        Ok(SafeFile {
            file,
            _parent: self,
            name: name.to_os_string(),
            initial,
            access,
        })
    }

    pub fn rename_child(&self, from: &OsStr, to: &OsStr) -> io::Result<()> {
        check_child_name(from)?;
        check_child_name(to)?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let parent = self
                .chain
                .last()
                .ok_or_else(|| refused("managed directory is missing"))?;
            let from = c_name(from)?;
            let to = c_name(to)?;
            // SAFETY: both names and the pinned directory descriptor are live.
            if unsafe {
                libc::renameat(
                    parent.as_raw_fd(),
                    from.as_ptr(),
                    parent.as_raw_fd(),
                    to.as_ptr(),
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            let (from, to) = (self.path.join(from), self.path.join(to));
            through_a_racing_rename(|| std::fs::rename(&from, &to))
        }
    }

    /// Create `to` in this directory as a copy-on-write clone of `source`: the
    /// new file shares every data block with it until one side is written.
    ///
    /// `source` is an already-open, already-validated file, so no path is
    /// resolved for it; `to` must not exist (the clone never replaces a name).
    /// macOS uses `fclonefileat`, Linux `FICLONE` on a descriptor created
    /// exclusively with `O_NOFOLLOW`. Anything else, or a filesystem without
    /// reflinks, returns an error and leaves no file at `to`, so a caller can
    /// fall back to a plain write.
    pub fn clone_file_to_child(&self, source: &File, to: &OsStr) -> io::Result<()> {
        check_child_name(to)?;
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::AsRawFd;
            let parent = self
                .chain
                .last()
                .ok_or_else(|| refused("managed directory is missing"))?;
            let to = c_name(to)?;
            // SAFETY: the source descriptor, the pinned directory descriptor and
            // the name are live for the call; the call fails with EEXIST rather
            // than replacing an existing name.
            if unsafe { libc::fclonefileat(source.as_raw_fd(), parent.as_raw_fd(), to.as_ptr(), 0) }
                != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(target_os = "linux")]
        {
            use std::os::fd::AsRawFd;
            // _IOW(0x94, 9, int)
            const FICLONE: u32 = 0x4004_9409;
            let created = open_regular_child(self, to, Access::ReadWrite, Creation::New)?;
            // SAFETY: both descriptors are open for the duration of the call.
            if unsafe { libc::ioctl(created.as_raw_fd(), FICLONE as _, source.as_raw_fd()) } != 0 {
                let error = io::Error::last_os_error();
                drop(created);
                let _ = self.remove_child(to);
                return Err(error);
            }
            Ok(())
        }
        #[cfg(not(any(target_os = "macos", target_os = "linux")))]
        {
            let _ = (source, to);
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "this platform has no copy-on-write file clone",
            ))
        }
    }

    pub fn remove_child(&self, name: &OsStr) -> io::Result<()> {
        check_child_name(name)?;
        #[cfg(unix)]
        {
            use std::os::fd::AsRawFd;
            let parent = self
                .chain
                .last()
                .ok_or_else(|| refused("managed directory is missing"))?;
            let name = c_name(name)?;
            // SAFETY: name and pinned directory descriptor are live; flags=0 removes a file.
            if unsafe { libc::unlinkat(parent.as_raw_fd(), name.as_ptr(), 0) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        }
        #[cfg(windows)]
        {
            std::fs::remove_file(self.path.join(name))
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn metadata(&self) -> io::Result<Metadata> {
        self.chain
            .last()
            .ok_or_else(|| refused("managed directory is missing"))?
            .metadata()
    }

    /// Used only for DevMap's generated Unix runtime directory, after ownership
    /// is established and before opening the lock or endpoint beneath it.
    #[cfg(unix)]
    pub fn make_private(&self) -> io::Result<()> {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let file = self
            .chain
            .last()
            .ok_or_else(|| refused("managed directory is missing"))?;
        let metadata = file.metadata()?;
        // SAFETY: geteuid has no preconditions.
        if metadata.uid() != unsafe { libc::geteuid() } {
            return Err(refused("managed runtime directory belongs to another user"));
        }
        file.set_permissions(std::fs::Permissions::from_mode(0o700))
    }
}

/// A regular file and the directory handles used to reach it. On Windows the
/// ancestors cannot be renamed while these handles are held.
#[derive(Debug)]
pub struct SafeFile {
    file: File,
    _parent: PinnedDir,
    name: OsString,
    initial: Metadata,
    access: Access,
}

/// Read source selected by a stored repository path. Source aliases are allowed
/// only when their canonical target stays in the selected repository; the final
/// open walks that target again without following links. A missing ordinary
/// path stays NotFound so previews can distinguish new files from refused reads.
pub fn read_repo_source(root: Option<&Path>, path: &str, limit: u64) -> io::Result<String> {
    use std::path::Component;
    let raw = Path::new(path);
    if path.is_empty()
        || raw
            .components()
            .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(refused("source path is empty or contains parent traversal"));
    }
    let recorded_root = root;
    let root = match root {
        Some(root) => root.canonicalize()?,
        None => std::env::current_dir()?.canonicalize()?,
    };
    let candidate = if raw.is_absolute() {
        let selected = recorded_root
            .ok_or_else(|| refused("absolute source path has no recorded repository root"))?;
        let relative = raw
            .strip_prefix(selected)
            .or_else(|_| raw.strip_prefix(&root))
            .map_err(|_| refused("source path is outside the repository"))?;
        root.join(relative)
    } else {
        root.join(raw)
    };
    let resolved = match candidate.canonicalize() {
        Ok(resolved) => resolved,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            // Do not turn a dangling alias or a linked ancestor into an absent
            // source revision. Opening without creation is nonblocking.
            return match SafeFile::open(&candidate, Access::Read, Creation::Never) {
                Err(error) => Err(error),
                Ok(_) => Err(refused("source changed during path resolution")),
            };
        }
        Err(error) => return Err(error),
    };
    if !resolved.starts_with(&root) {
        return Err(refused("source resolves outside the repository"));
    }
    let name = candidate.strip_prefix(&root).unwrap_or(&candidate);
    if crate::hides_a_secret_file(&root, &resolved, name) {
        return Err(refused("source is a link to a secret file"));
    }
    if names_a_database(&resolved) {
        return Err(refused("a SQLite database is not source"));
    }
    let limit = limit.min(crate::MAX_SOURCE_BYTES);
    let mut file = SafeFile::open(&resolved, Access::Read, Creation::Never)?;
    if file.metadata()?.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::FileTooLarge,
            format!("source exceeds {limit} byte read limit"),
        ));
    }
    file.read_text(limit)
}

/// [`read_repo_source`] for many files of one repository: the directories above
/// the root are opened once and stay pinned, instead of once per file.
pub struct RepoReader {
    root: PathBuf,
    pinned: Option<PinnedDir>,
}

impl RepoReader {
    pub fn new(root: &Path) -> Self {
        Self {
            root: root.to_path_buf(),
            pinned: root
                .canonicalize()
                .and_then(|root| PinnedDir::open(&root, false))
                .ok(),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The same answer as `read_repo_source(Some(root), path, limit)`. A path
    /// with a link anywhere in it, and every failure, is left to that function,
    /// so the containment rule and each refusal's wording have one owner.
    pub fn read(&self, path: &str, limit: u64) -> io::Result<String> {
        match self.read_unlinked(path, limit) {
            Some(text) => Ok(text),
            None => read_repo_source(Some(&self.root), path, limit),
        }
    }

    /// `None` unless every component below the root opened without following a
    /// link and the file read whole. No link followed means the target is under
    /// the pinned root, with nothing to canonicalize.
    fn read_unlinked(&self, path: &str, limit: u64) -> Option<String> {
        let mut parts = Vec::new();
        for part in Path::new(path).components() {
            match part {
                Component::Normal(name) => parts.push(name),
                _ => return None,
            }
        }
        let (name, directories) = parts.split_last()?;
        // Refused before it is opened: closing it again would drop the locks
        // of a store this process holds.
        if names_a_database(Path::new(name)) {
            return None;
        }
        let root = self.pinned.as_ref()?;
        let mut parent = PinnedDir {
            path: root.path.clone(),
            chain: Vec::with_capacity(directories.len().max(1)),
        };
        for directory in directories {
            parent.path.push(directory);
            let above = parent.chain.last().or(root.chain.last())?;
            let child = open_directory_child(above, &parent.path, directory, false).ok()?;
            parent.chain.push(child);
        }
        if parent.chain.is_empty() {
            parent.chain.push(root.chain.last()?.try_clone().ok()?);
        }
        parent
            .into_file(name, Access::Read, Creation::Never)
            .ok()?
            .read_text(limit.min(crate::MAX_SOURCE_BYTES))
            .ok()
    }
}

/// Whether `path` is named like a SQLite database or one of its WAL files.
///
/// Such a file may be the store this process is answering from, and a caller
/// can name it as if it were source. Opening it and closing it again would drop
/// the store's locks (see [`inspect_regular`]), so it is refused by name.
fn names_a_database(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let database = name
        .strip_suffix("-shm")
        .or_else(|| name.strip_suffix("-wal"))
        .unwrap_or(&name);
    [".sqlite", ".sqlite3", ".db"]
        .iter()
        .any(|extension| database.ends_with(extension))
}

impl Deref for SafeFile {
    type Target = File;
    fn deref(&self) -> &File {
        &self.file
    }
}
impl DerefMut for SafeFile {
    fn deref_mut(&mut self) -> &mut File {
        &mut self.file
    }
}

impl SafeFile {
    pub fn open(path: &Path, access: Access, creation: Creation) -> io::Result<Self> {
        let name = path
            .file_name()
            .ok_or_else(|| refused("managed file has no filename"))?;
        check_name(name)?;
        PinnedDir::open(
            path.parent().unwrap_or_else(|| Path::new(".")),
            creation != Creation::Never,
        )?
        .into_file(name, access, creation)
    }

    #[cfg(unix)]
    pub fn is_owned_by_current_user(&self) -> io::Result<bool> {
        use std::os::unix::fs::MetadataExt;
        // SAFETY: geteuid has no preconditions.
        Ok(self.file.metadata()?.uid() == unsafe { libc::geteuid() })
    }

    pub fn require_owned(&self) -> io::Result<()> {
        check_regular(&self.file, true).map(|_| ())
    }

    pub fn read_text(&mut self, limit: u64) -> io::Result<String> {
        if self.initial.len() > limit {
            return Err(refused(format!("file exceeds {limit} byte read limit")));
        }
        let mut bytes = Vec::with_capacity(self.initial.len() as usize);
        Read::by_ref(&mut self.file)
            .take(limit.saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > limit {
            return Err(refused(format!("file exceeds {limit} byte read limit")));
        }
        self.check_unchanged()?;
        String::from_utf8(bytes).map_err(|error| refused(error.to_string()))
    }

    /// Read the prefix of an append-only ledger that was there when it opened.
    ///
    /// [`read_text`](Self::read_text) treats any size change as tampering,
    /// which is right for a file only one process should be writing. A session
    /// ledger is appended by every daemon at once, so growth under the reader
    /// is its normal state, not an attack: measured on this tree, one
    /// concurrent writer had 134 of 400 reads refused. Because the rotation
    /// that retires the ledger only runs after a successful read, each refusal
    /// also left the file to grow, widening the window for the next one.
    ///
    /// So this reads the bytes present at open and ignores whatever arrived
    /// after: a prefix of an append-only file is a consistent snapshot of it,
    /// and because a record is appended in a single write, that prefix always
    /// ends on a record boundary. Replacement (a different inode) and
    /// truncation (it shrank) are still refused — those are what tampering
    /// looks like, and neither is something an appender does.
    pub fn read_text_prefix(&mut self, limit: u64) -> io::Result<String> {
        let snapshot = self.initial.len();
        if snapshot > limit {
            return Err(refused(format!("file exceeds {limit} byte read limit")));
        }
        let mut bytes = Vec::with_capacity(snapshot as usize);
        Read::by_ref(&mut self.file)
            .take(snapshot)
            .read_to_end(&mut bytes)?;
        self.check_appended_only()?;
        String::from_utf8(bytes).map_err(|error| refused(error.to_string()))
    }

    /// Identity check for a file other processes are expected to append to.
    ///
    /// The same checks [`check_unchanged`](Self::check_unchanged) makes, minus
    /// the equal-length requirement: the file may have grown, and may not have
    /// been swapped or truncated.
    fn check_appended_only(&self) -> io::Result<()> {
        let current = check_regular(&self.file, self.access != Access::Read)?;
        let named = open_regular_child(&self._parent, &self.name, Access::Read, Creation::Never)?;
        let named_metadata = check_regular(&named, self.access != Access::Read)?;
        if !same_identity(&self.file, &current, &named, &named_metadata)? {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "managed file was replaced while being examined",
            ));
        }
        if current.len() < self.initial.len() {
            return Err(refused("managed file was truncated while being examined"));
        }
        Ok(())
    }

    pub fn matches_contents(&mut self, contents: &[u8]) -> io::Result<bool> {
        if self.initial.len() != contents.len() as u64 {
            return Ok(false);
        }
        let mut buffer = [0u8; 8192];
        for chunk in contents.chunks(buffer.len()) {
            self.file.read_exact(&mut buffer[..chunk.len()])?;
            if &buffer[..chunk.len()] != chunk {
                return Ok(false);
            }
        }
        self.check_unchanged()?;
        Ok(true)
    }

    pub fn check_unchanged(&self) -> io::Result<()> {
        let current = check_regular(&self.file, self.access != Access::Read)?;
        let named = open_regular_child(&self._parent, &self.name, Access::Read, Creation::Never)?;
        let named_metadata = check_regular(&named, self.access != Access::Read)?;
        if !same_identity(&self.file, &current, &named, &named_metadata)? {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "managed file was replaced while being examined",
            ));
        }
        if named_metadata.len() != current.len()
            || named_metadata.modified()? != current.modified()?
        {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "managed file was replaced while being examined",
            ));
        }
        if current.len() != self.initial.len() || current.modified()? != self.initial.modified()? {
            return Err(refused("managed file changed while being examined"));
        }
        Ok(())
    }

    pub fn rewrite(&mut self, contents: &[u8]) -> io::Result<()> {
        if self.access != Access::ReadWrite {
            return Err(refused("managed file was not opened for replacement"));
        }
        self.check_unchanged()?;
        self.file.rewind()?;
        self.file.set_len(0)?;
        self.file.write_all(contents)?;
        self.file.flush()?;
        self.initial = self.file.metadata()?;
        Ok(())
    }
}

/// No directory or file is created by this check. A missing component is safe
/// to create later through PinnedDir; a linked/unreadable component is refused.
pub fn preflight_write(path: &Path) -> io::Result<()> {
    match SafeFile::open(path, Access::Read, Creation::Never).and_then(|file| file.require_owned())
    {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

pub fn write(path: &Path, contents: &[u8]) -> io::Result<()> {
    SafeFile::open(path, Access::ReadWrite, Creation::IfMissing)?.rewrite(contents)
}

/// Preserve a final database-file alias while refusing linked ancestors. Both
/// the alias's parent and every target parent are checked before canonicalizing.
pub fn resolve_file_alias(path: &Path) -> io::Result<PathBuf> {
    let mut path = absolute(path)?;
    for links in 0..40 {
        match PinnedDir::open(path.parent().unwrap_or_else(|| Path::new(".")), false) {
            Ok(_parent) => {}
            Err(error) if links == 0 && error.kind() == io::ErrorKind::NotFound => return Ok(path),
            Err(error) => return Err(error),
        }
        match std::fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let target = std::fs::read_link(&path)?;
                path = if target.is_absolute() {
                    absolute(&target)?
                } else {
                    path.parent().unwrap_or_else(|| Path::new(".")).join(target)
                };
            }
            Ok(_) => {
                // Refuses a non-regular file, and on Windows a non-symlink
                // reparse point. Not an open: the path is a live store, and a
                // handle dropped here would release this process's SQLite
                // locks on it — see `inspect_regular`.
                inspect_regular(&path)?;
                return path.canonicalize();
            }
            Err(error) if links == 0 && error.kind() == io::ErrorKind::NotFound => return Ok(path),
            Err(error) => return Err(error),
        }
    }
    Err(refused("database alias chain exceeds 40 links"))
}

/// What a regular file's directory entry says, read without opening it.
///
/// `links`, `len` and `modified` on every platform; owner, mode and identity
/// only where they exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EntryStatus {
    pub links: u64,
    pub len: u64,
    pub modified: std::time::SystemTime,
    #[cfg(unix)]
    pub uid: u32,
    #[cfg(unix)]
    pub mode: u32,
    #[cfg(unix)]
    pub dev: u64,
    #[cfg(unix)]
    pub ino: u64,
}

impl EntryStatus {
    #[cfg(unix)]
    pub fn is_owned_by_current_user(&self) -> bool {
        // SAFETY: geteuid has no preconditions.
        self.uid == unsafe { libc::geteuid() }
    }

    /// Whether both name one file with one owner and link count. Size, time and
    /// mode may differ: a live database changes under its readers.
    #[cfg(unix)]
    pub fn is_same_file(&self, other: &Self) -> bool {
        (self.dev, self.ino, self.uid, self.links) == (other.dev, other.ino, other.uid, other.links)
    }
}

/// Add the owner-write bit to `path`, which [`inspect_regular`] reported as
/// `expected`, without opening it: see there for why a live SQLite file must
/// not be opened and closed.
///
/// Only the current user's own file, reached without following a link. A name
/// that is another file before or after the change is refused; changing the name
/// in between takes write access to the directory, which already allows
/// replacing the file outright.
#[cfg(unix)]
pub fn grant_owner_write(path: &Path, expected: &EntryStatus) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    const OWNER_WRITE: u32 = 0o200;
    let name = path
        .file_name()
        .ok_or_else(|| refused("managed file has no filename"))?;
    let parent = PinnedDir::open(path.parent().unwrap_or_else(|| Path::new(".")), false)?;
    let before = parent.inspect_child(name)?;
    if !before.is_same_file(expected) {
        return Err(refused("managed file was replaced while being examined"));
    }
    if !before.is_owned_by_current_user() {
        return Err(refused("managed file belongs to another user"));
    }
    let directory = parent
        .chain
        .last()
        .ok_or_else(|| refused("managed directory is missing"))?;
    let c_name = c_name(name)?;
    let mode = (before.mode & 0o7777) | OWNER_WRITE;
    // SAFETY: the directory descriptor and the NUL-terminated name are live for
    // the call, which follows no link.
    let status = unsafe {
        libc::fchmodat(
            directory.as_raw_fd(),
            c_name.as_ptr(),
            mode as libc::mode_t,
            libc::AT_SYMLINK_NOFOLLOW,
        )
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    let after = parent.inspect_child(name)?;
    if !after.is_same_file(&before) || after.mode & OWNER_WRITE == 0 {
        return Err(refused("managed file was replaced while being examined"));
    }
    Ok(())
}

/// Check that `path` names a regular file reached without following a link,
/// and report its entry — without ever holding a descriptor on the file.
///
/// The same refusals as [`SafeFile::open`]: every ancestor is pinned and must
/// not be a link, the final name is not followed, and anything but a regular
/// file is refused. What differs is that nothing is opened on unix, and that
/// matters for one kind of file in particular: a SQLite database or its WAL
/// sidecars.
///
/// POSIX record locks belong to the process and the inode, so `close()` on
/// *any* descriptor for a file releases every lock the process holds on it.
/// SQLite's own VFS never closes a descriptor while another connection in the
/// process has the file open, but it cannot know about one opened beside it.
/// Opening a live store's database or `-shm` to inspect it and then dropping
/// the handle silently stripped every connection in the process of its locks,
/// after which another process could checkpoint over pages a reader's snapshot
/// still used: the reader then answered from a mix of two generations, or with
/// "database disk image is malformed" (SQLite's "How To Corrupt An SQLite
/// Database File", §2.2). `fstatat` answers the same questions with no
/// descriptor to close.
///
/// Windows has no such semantics — its byte-range locks belong to the handle
/// that took them — and reparse points can only be told apart from an open
/// handle, so there it opens as [`SafeFile::open`] does.
pub fn inspect_regular(path: &Path) -> io::Result<EntryStatus> {
    let name = path
        .file_name()
        .ok_or_else(|| refused("managed file has no filename"))?;
    check_name(name)?;
    let parent = PinnedDir::open(path.parent().unwrap_or_else(|| Path::new(".")), false)?;
    parent.inspect_child(name)
}

impl PinnedDir {
    /// Status of the child `name` by `fstatat(AT_SYMLINK_NOFOLLOW)` on the
    /// pinned directory; `NotFound` when it is absent, refused when it is not
    /// a regular file.
    #[cfg(unix)]
    pub fn inspect_child(&self, name: &OsStr) -> io::Result<EntryStatus> {
        use std::os::fd::AsRawFd;
        check_child_name(name)?;
        let directory = self
            .chain
            .last()
            .ok_or_else(|| refused("managed directory is missing"))?;
        let name = c_name(name)?;
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: the directory descriptor and NUL-terminated name are live, and
        // `stat` is a valid destination that fstatat fully initializes on success.
        let status = unsafe {
            libc::fstatat(
                directory.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if status != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: fstatat returned 0, so it wrote the whole struct.
        let stat = unsafe { stat.assume_init() };
        // `st_mode`'s width differs by platform (u16 on macOS, u32 on Linux).
        #[allow(clippy::unnecessary_cast)]
        let mode = stat.st_mode as u32;
        #[allow(clippy::unnecessary_cast)]
        if mode & (libc::S_IFMT as u32) != (libc::S_IFREG as u32) {
            return Err(refused("managed file is not a regular file"));
        }
        let seconds = u64::try_from(stat.st_mtime)
            .map_err(|_| refused("managed file is stamped before 1970"))?;
        #[allow(clippy::unnecessary_cast)]
        let nanos = stat.st_mtime_nsec as u32;
        let modified = std::time::UNIX_EPOCH + std::time::Duration::new(seconds, nanos);
        #[allow(clippy::unnecessary_cast)]
        Ok(EntryStatus {
            links: stat.st_nlink as u64,
            len: stat.st_size.max(0) as u64,
            modified,
            uid: stat.st_uid as u32,
            mode,
            dev: stat.st_dev as u64,
            ino: stat.st_ino as u64,
        })
    }

    #[cfg(windows)]
    pub fn inspect_child(&self, name: &OsStr) -> io::Result<EntryStatus> {
        let file = self.open_file(name, Access::Read, Creation::Never)?;
        let metadata = file.metadata()?;
        Ok(EntryStatus {
            links: file_link_count(&file)?,
            len: metadata.len(),
            modified: metadata.modified()?,
        })
    }
}

pub fn file_link_count(file: &File) -> io::Result<u64> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Ok(file.metadata()?.nlink())
    }
    #[cfg(windows)]
    {
        let links = windows_information(file)?.links;
        if links == 0 {
            Err(refused("file link count is unavailable"))
        } else {
            Ok(u64::from(links))
        }
    }
}

fn check_regular(file: &File, owned: bool) -> io::Result<Metadata> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(refused("managed file is not a regular file"));
    }
    #[cfg(unix)]
    if owned {
        use std::os::unix::fs::MetadataExt;
        if metadata.nlink() == 0 {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "managed file was unlinked during examination",
            ));
        }
        // SAFETY: geteuid has no preconditions.
        if metadata.uid() != unsafe { libc::geteuid() } || metadata.nlink() != 1 {
            return Err(refused(
                "managed file must have one link and belong to the current user",
            ));
        }
    }
    #[cfg(windows)]
    {
        let information = windows_information(file)?;
        if information.attributes & 0x400 != 0
            || information.links == 0
            || (owned && information.links != 1)
        {
            return Err(refused(
                "managed file is a reparse point or has an unsafe link count",
            ));
        }
    }
    Ok(metadata)
}

#[cfg(unix)]
fn open_directory_root(path: &Path) -> io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
}

#[cfg(unix)]
fn c_name(name: &OsStr) -> io::Result<std::ffi::CString> {
    use std::os::unix::ffi::OsStrExt;
    std::ffi::CString::new(name.as_bytes()).map_err(|_| refused("managed path contains NUL"))
}

#[cfg(unix)]
fn open_directory_child(
    parent: &File,
    _path: &Path,
    name: &OsStr,
    create: bool,
) -> io::Result<File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let name = c_name(name)?;
    let open = || {
        // SAFETY: the directory descriptor and NUL-terminated name remain live.
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            // SAFETY: successful openat returned a new descriptor owned here.
            Ok(unsafe { File::from_raw_fd(fd) })
        }
    };
    match open() {
        Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
            // SAFETY: parent/name are live; mode is supplied for the new directory.
            if unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), 0o700) } != 0 {
                let error = io::Error::last_os_error();
                if error.kind() != io::ErrorKind::AlreadyExists {
                    return Err(error);
                }
            }
            open()
        }
        result => result,
    }
}

#[cfg(unix)]
fn open_regular_child(
    parent: &PinnedDir,
    name: &OsStr,
    access: Access,
    creation: Creation,
) -> io::Result<File> {
    use std::os::fd::{AsRawFd, FromRawFd};
    let name = c_name(name)?;
    let mut flags = libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    flags |= match access {
        Access::Read => libc::O_RDONLY,
        Access::ReadWrite => libc::O_RDWR,
        Access::Append => libc::O_WRONLY | libc::O_APPEND,
    };
    flags |= match creation {
        Creation::Never => 0,
        Creation::IfMissing => libc::O_CREAT,
        Creation::New => libc::O_CREAT | libc::O_EXCL,
    };
    let directory = parent
        .chain
        .last()
        .ok_or_else(|| refused("managed directory is missing"))?;
    let mut retries = 0;
    loop {
        // SAFETY: directory/name are live and a creation mode is always provided.
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags, 0o600) };
        if fd >= 0 {
            // SAFETY: successful openat returned a new descriptor owned here.
            return Ok(unsafe { File::from_raw_fd(fd) });
        }
        let error = io::Error::last_os_error();
        // Concurrent O_CREAT | O_NOFOLLOW opens can report ENOENT on macOS
        // while a peer creates the same name. Retry only that creation race,
        // at most 16 opens, retaining the pinned parent and every safety flag.
        if creation != Creation::IfMissing
            || error.kind() != io::ErrorKind::NotFound
            || retries == 15
        {
            return Err(error);
        }
        retries += 1;
    }
}

/// Which file a handle or a path names: the volume and the file's index on it.
///
/// Unix reads device and inode. Windows reads the volume serial number and the
/// 128-bit file id (`FILE_ID_INFO`); a volume that cannot answer that falls
/// back to the 64-bit index `GetFileInformationByHandle` gives. A rename keeps
/// it and a copy, a replacement by rename or a delete-and-recreate does not,
/// which is what separates "the same file" from "a file that looks the same"
/// when length and modification time cannot (`CopyFile` keeps the time, and
/// NTFS stamps writes coarsely). This is the one owner: callers that need to
/// know whether a file was replaced take it from here rather than from
/// `std::os::unix::fs::MetadataExt`, which is absent on Windows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct FileIdentity {
    volume: u64,
    index: u128,
}

impl FileIdentity {
    /// The identity of an open file.
    pub fn of_file(file: &File) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = file.metadata()?;
            Ok(Self {
                volume: metadata.dev(),
                index: u128::from(metadata.ino()),
            })
        }
        #[cfg(windows)]
        {
            windows_identity(file)
        }
    }

    /// The identity of the file at `path` (symlinks followed, as
    /// `std::fs::metadata` does). On Windows the file is opened for attribute
    /// access only, with every share mode, so asking never blocks a rename or
    /// delete of it by another process.
    pub fn of_path(path: &Path) -> io::Result<Self> {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = std::fs::metadata(path)?;
            Ok(Self {
                volume: metadata.dev(),
                index: u128::from(metadata.ino()),
            })
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            // FILE_READ_ATTRIBUTES; FILE_SHARE_READ | WRITE | DELETE;
            // FILE_FLAG_BACKUP_SEMANTICS so a directory can be asked too.
            let file = std::fs::OpenOptions::new()
                .access_mode(0x80)
                .share_mode(0x1 | 0x2 | 0x4)
                .custom_flags(0x0200_0000)
                .open(path)?;
            windows_identity(&file)
        }
    }

    /// The identity as `(device, index low 64 bits, index high 64 bits)`, for
    /// a record that stores the three as plain integers. The high half is zero
    /// on Unix and on NTFS.
    pub fn parts(&self) -> (u64, u64, u64) {
        (self.volume, self.index as u64, (self.index >> 64) as u64)
    }

    /// The inverse of [`parts`](Self::parts).
    pub fn from_parts(volume: u64, index_low: u64, index_high: u64) -> Self {
        Self {
            volume,
            index: (u128::from(index_high) << 64) | u128::from(index_low),
        }
    }
}

#[cfg(windows)]
fn windows_identity(file: &File) -> io::Result<FileIdentity> {
    use std::os::windows::io::AsRawHandle;
    // FILE_ID_INFO: the volume serial number and a 128-bit file id.
    #[repr(C)]
    struct FileIdInfo {
        volume_serial_number: u64,
        file_id: [u8; 16],
    }
    // FILE_INFO_BY_HANDLE_CLASS::FileIdInfo (18 in windows-sys); the struct is
    // a u64 and a FILE_ID_128, 24 bytes.
    const FILE_ID_INFO_CLASS: i32 = 18;
    const _: [(); 24] = [(); std::mem::size_of::<FileIdInfo>()];
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandleEx(
            handle: *mut std::ffi::c_void,
            class: i32,
            information: *mut std::ffi::c_void,
            size: u32,
        ) -> i32;
    }
    let mut information = std::mem::MaybeUninit::<FileIdInfo>::uninit();
    // SAFETY: File owns a live handle; `information` is writable storage of
    // exactly the size passed, and is read only after the call succeeded.
    let answered = unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            FILE_ID_INFO_CLASS,
            information.as_mut_ptr().cast(),
            std::mem::size_of::<FileIdInfo>() as u32,
        )
    } != 0;
    if answered {
        // SAFETY: the successful call initialized every field.
        let information = unsafe { information.assume_init() };
        return Ok(FileIdentity {
            volume: information.volume_serial_number,
            index: u128::from_le_bytes(information.file_id),
        });
    }
    // A filesystem that has no 128-bit id still has the 64-bit index.
    let information = windows_information(file)?;
    Ok(FileIdentity {
        volume: u64::from(information.volume),
        index: (u128::from(information.index_high) << 32) | u128::from(information.index_low),
    })
}

/// Whether the handle held and the file now at the name are one file.
///
/// unix compares device and inode. Windows compares volume serial and file
/// index, from the handles: before this the check was unix-only, so on
/// Windows a managed file swapped for another between open and use was not
/// noticed, and the name's metadata was computed and then dropped unused.
#[cfg(unix)]
fn same_identity(
    _held_file: &File,
    held: &std::fs::Metadata,
    _named_file: &File,
    named: &std::fs::Metadata,
) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    Ok(held.dev() == named.dev() && held.ino() == named.ino())
}

#[cfg(windows)]
fn same_identity(
    held_file: &File,
    _held: &std::fs::Metadata,
    named_file: &File,
    _named: &std::fs::Metadata,
) -> io::Result<bool> {
    Ok(FileIdentity::of_file(held_file)? == FileIdentity::of_file(named_file)?)
}

#[cfg(windows)]
fn windows_options() -> std::fs::OpenOptions {
    use std::os::windows::fs::OpenOptionsExt;
    let mut options = std::fs::OpenOptions::new();
    // FILE_SHARE_READ | FILE_SHARE_WRITE; no FILE_SHARE_DELETE. The held parent
    // handles deny rename/delete while the leaf operation is in progress.
    options
        .share_mode(0x1 | 0x2)
        .custom_flags(0x00200000 | 0x02000000);
    options
}

#[cfg(windows)]
fn open_directory_root(path: &Path) -> io::Result<File> {
    let file = windows_options().read(true).open(path)?;
    if !file.metadata()?.is_dir() || windows_information(&file)?.attributes & 0x400 != 0 {
        return Err(refused("managed directory is not an ordinary directory"));
    }
    Ok(file)
}

#[cfg(windows)]
fn open_directory_child(
    _parent: &File,
    path: &Path,
    _name: &OsStr,
    create: bool,
) -> io::Result<File> {
    match open_directory_root(path) {
        Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
            match std::fs::create_dir(path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
            open_directory_root(path)
        }
        result => result,
    }
}

#[cfg(windows)]
fn open_regular_child(
    parent: &PinnedDir,
    name: &OsStr,
    access: Access,
    creation: Creation,
) -> io::Result<File> {
    let mut options = windows_options();
    match access {
        Access::Read => {
            options.read(true);
        }
        Access::ReadWrite => {
            options.read(true).write(true);
        }
        Access::Append => {
            options.append(true);
        }
    }
    match creation {
        Creation::Never => {}
        Creation::IfMissing => {
            options.create(true);
        }
        Creation::New => {
            options.create_new(true);
        }
    }
    options.open(parent.path.join(name))
}

#[cfg(windows)]
#[repr(C)]
struct WindowsInformation {
    attributes: u32,
    created: [u32; 2],
    accessed: [u32; 2],
    written: [u32; 2],
    volume: u32,
    size_high: u32,
    size_low: u32,
    links: u32,
    index_high: u32,
    index_low: u32,
}

#[cfg(windows)]
fn windows_information(file: &File) -> io::Result<WindowsInformation> {
    use std::os::windows::io::AsRawHandle;
    const _: [(); 52] = [(); std::mem::size_of::<WindowsInformation>()];
    #[link(name = "kernel32")]
    extern "system" {
        fn GetFileInformationByHandle(
            handle: *mut std::ffi::c_void,
            information: *mut WindowsInformation,
        ) -> i32;
    }
    let mut information = std::mem::MaybeUninit::uninit();
    // SAFETY: File owns a live handle and information is aligned ABI-sized storage.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), information.as_mut_ptr()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the successful call initialized every field.
    Ok(unsafe { information.assume_init() })
}

#[cfg(test)]
mod rename_retry_tests {
    use super::*;
    use std::cell::Cell;
    use std::time::Duration;

    fn sharing_violation() -> io::Error {
        io::Error::from_raw_os_error(32)
    }

    #[test]
    fn a_transient_refusal_is_waited_out_and_the_rename_then_succeeds() {
        let calls = Cell::new(0);
        let result = rename_through_transient_refusals(
            || {
                calls.set(calls.get() + 1);
                if calls.get() < 4 {
                    Err(sharing_violation())
                } else {
                    Ok(())
                }
            },
            is_transient_windows_refusal,
            Duration::from_secs(2),
        );
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            calls.get(),
            4,
            "succeeds on the first attempt after the refusal passes"
        );
    }

    #[test]
    fn a_refusal_that_outlasts_the_budget_is_the_error_never_success() {
        let calls = Cell::new(0);
        let started = std::time::Instant::now();
        let error = rename_through_transient_refusals(
            || {
                calls.set(calls.get() + 1);
                Err::<(), _>(sharing_violation())
            },
            is_transient_windows_refusal,
            Duration::from_millis(100),
        )
        .expect_err("a refusal that never passes must fail");
        assert_eq!(error.raw_os_error(), Some(32));
        assert!(calls.get() > 1, "it retried");
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "bounded by its budget: {:?}",
            started.elapsed()
        );
    }

    #[test]
    fn a_racer_that_moved_the_source_ends_the_retry_as_not_found() {
        let calls = Cell::new(0);
        let error = rename_through_transient_refusals(
            || {
                calls.set(calls.get() + 1);
                if calls.get() == 1 {
                    Err::<(), _>(sharing_violation())
                } else {
                    Err(io::Error::from(io::ErrorKind::NotFound))
                }
            },
            is_transient_windows_refusal,
            Duration::from_secs(2),
        )
        .expect_err("the source is gone");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(calls.get(), 2);
    }

    /// An open that meets a rename in flight is retried like a rename is, and
    /// hands back what it opened: `rotate_live` checks the live log through
    /// this before claiming it, and that open was the step overlapping
    /// SessionEnd reports failed on with os error 32.
    #[test]
    fn an_open_that_meets_a_rename_in_flight_is_waited_out_and_returns_its_value() {
        let calls = Cell::new(0);
        let opened = rename_through_transient_refusals(
            || {
                calls.set(calls.get() + 1);
                if calls.get() < 3 {
                    Err(sharing_violation())
                } else {
                    Ok("the opened file")
                }
            },
            is_transient_windows_refusal,
            Duration::from_secs(2),
        )
        .expect("the open succeeds once the rename has finished");
        assert_eq!(opened, "the opened file");
        assert_eq!(calls.get(), 3);
    }

    /// Off Windows the operation runs once: a POSIX open or rename is never
    /// refused for a racing handle, so an error there is the answer.
    #[cfg(not(windows))]
    #[test]
    fn off_windows_a_racing_rename_is_not_retried() {
        let calls = Cell::new(0);
        let error = through_a_racing_rename(|| -> io::Result<()> {
            calls.set(calls.get() + 1);
            Err(sharing_violation())
        })
        .expect_err("returned as is");
        assert_eq!(error.raw_os_error(), Some(32));
        assert_eq!(calls.get(), 1);
    }

    #[test]
    fn only_access_sharing_and_lock_refusals_are_transient() {
        for code in [5, 32, 33] {
            assert!(is_transient_windows_refusal(&io::Error::from_raw_os_error(
                code
            )));
        }
        let not_transient = [
            io::Error::from_raw_os_error(2),
            io::Error::from(io::ErrorKind::NotFound),
            io::Error::other("anything else"),
        ];
        for error in not_transient {
            assert!(!is_transient_windows_refusal(&error), "{error:?}");
        }
    }
}

#[cfg(test)]
mod file_identity_tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "devmap-fileid-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Naming the store, one of its WAL files, or a link to it as source must
    /// not open it. An absent file keeps its own answer.
    #[test]
    fn a_database_is_refused_as_source_and_an_absent_one_is_still_absent() {
        let dir = scratch("database-source");
        let root = dir.canonicalize().unwrap();
        std::fs::write(root.join("code.py"), "x = 1\n").unwrap();
        for name in [
            "devmap.sqlite",
            "devmap.sqlite-wal",
            "devmap.sqlite-shm",
            "a.DB",
        ] {
            std::fs::write(root.join(name), "readable text").unwrap();
            let error = read_repo_source(Some(&root), name, 1024).unwrap_err();
            assert!(error.to_string().contains("not source"), "{name}: {error}");
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("devmap.sqlite", root.join("alias.py")).unwrap();
            let error = read_repo_source(Some(&root), "alias.py", 1024).unwrap_err();
            assert!(error.to_string().contains("not source"), "alias: {error}");
        }
        let absent = read_repo_source(Some(&root), "absent.sqlite", 1024).unwrap_err();
        assert_eq!(absent.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            read_repo_source(Some(&root), "code.py", 1024).unwrap(),
            "x = 1\n"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn owner_write_is_granted_to_the_inspected_file_only() {
        use std::os::unix::fs::PermissionsExt;
        let dir = scratch("owner-write");
        let root = dir.canonicalize().unwrap();
        let (path, other) = (root.join("side"), root.join("other"));
        for file in [&path, &other] {
            std::fs::write(file, "x").unwrap();
            std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o440)).unwrap();
        }
        let mode = |file: &Path| std::fs::metadata(file).unwrap().permissions().mode() & 0o777;
        let entry = inspect_regular(&path).unwrap();
        grant_owner_write(&path, &entry).unwrap();
        assert_eq!(mode(&path), 0o640, "group and other bits stay as they were");

        std::fs::rename(&other, &path).unwrap();
        assert!(
            grant_owner_write(&path, &entry).is_err(),
            "another file now"
        );
        assert_eq!(mode(&path), 0o440);
        std::fs::remove_file(&path).unwrap();
        std::os::unix::fs::symlink("elsewhere", &path).unwrap();
        assert!(
            grant_owner_write(&path, &entry).is_err(),
            "a link is refused"
        );
        std::fs::remove_file(&path).unwrap();
        let gone = grant_owner_write(&path, &entry).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_copy_with_the_same_length_and_time_is_another_file() {
        let dir = scratch("copy");
        let original = dir.join("a.bin");
        std::fs::write(&original, b"same bytes").unwrap();
        let copy = dir.join("b.bin");
        // `std::fs::copy` keeps the modification time on Windows and the
        // length everywhere: nothing the metadata shows tells them apart.
        std::fs::copy(&original, &copy).unwrap();
        assert_ne!(
            FileIdentity::of_path(&original).unwrap(),
            FileIdentity::of_path(&copy).unwrap()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_rename_keeps_the_identity_and_a_replacement_by_rename_changes_it() {
        let dir = scratch("rename");
        let original = dir.join("a.bin");
        std::fs::write(&original, b"first").unwrap();
        let before = FileIdentity::of_path(&original).unwrap();
        let moved = dir.join("moved.bin");
        std::fs::rename(&original, &moved).unwrap();
        assert_eq!(before, FileIdentity::of_path(&moved).unwrap());

        let impostor = dir.join("impostor.bin");
        std::fs::write(&impostor, b"first").unwrap();
        // The original stays on disk under another name, so its index cannot
        // be reused by the replacement.
        std::fs::rename(&impostor, dir.join("a.bin")).unwrap();
        assert_ne!(before, FileIdentity::of_path(&dir.join("a.bin")).unwrap());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_handle_and_its_path_agree_and_a_missing_path_is_an_error() {
        let dir = scratch("handle");
        let path = dir.join("a.bin");
        std::fs::write(&path, b"x").unwrap();
        let file = File::open(&path).unwrap();
        assert_eq!(
            FileIdentity::of_file(&file).unwrap(),
            FileIdentity::of_path(&path).unwrap()
        );
        assert!(FileIdentity::of_path(&dir.join("absent")).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_parts_round_trip_including_a_128_bit_index() {
        let identity = FileIdentity::from_parts(7, 0x1111_2222_3333_4444, 0x5555_6666_7777_8888);
        assert_eq!(
            identity.parts(),
            (7, 0x1111_2222_3333_4444, 0x5555_6666_7777_8888)
        );
        assert_ne!(
            identity,
            FileIdentity::from_parts(7, 0x1111_2222_3333_4444, 0)
        );
    }
}

#[cfg(all(test, unix))]
mod repo_reader_tests {
    use super::{read_repo_source, RepoReader};
    use std::os::unix::fs::symlink;

    /// `RepoReader` answers most reads without the function it stands in for,
    /// so every shape a manifest path can take is asked of both.
    #[test]
    fn a_pinned_reader_answers_as_the_unpinned_read_does() {
        let dir = std::env::temp_dir().join(format!("devmap-repo-reader-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let root = dir.join("repo");
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join("top.toml"), "top").unwrap();
        std::fs::write(root.join("a/b/deep.toml"), "deep").unwrap();
        std::fs::write(root.join("a/latin1.toml"), b"\xff\xfe").unwrap();
        std::fs::write(root.join("a/empty.toml"), "").unwrap();
        std::fs::write(root.join("a/long.toml"), "0123456789").unwrap();
        std::fs::write(root.join("store.sqlite"), "store").unwrap();
        std::fs::write(root.join("a/store.DB-wal"), "wal").unwrap();
        std::fs::write(dir.join("outside.toml"), "secret").unwrap();
        symlink("a/store.DB-wal", root.join("store-link.toml")).unwrap();
        symlink("a/b/deep.toml", root.join("inside-link.toml")).unwrap();
        symlink("a/b", root.join("linked-dir")).unwrap();
        symlink("../outside.toml", root.join("escape.toml")).unwrap();
        symlink("..", root.join("escape-dir")).unwrap();
        symlink("gone.toml", root.join("dangling.toml")).unwrap();
        symlink("loop.toml", root.join("loop.toml")).unwrap();

        let reader = RepoReader::new(&root);
        let mut read = 0;
        for path in [
            "top.toml",
            "a/b/deep.toml",
            "./a/b/deep.toml",
            "a/latin1.toml",
            "a/empty.toml",
            "a/long.toml",
            "a/b",
            "store.sqlite",
            "a/store.DB-wal",
            "store-link.toml",
            "a/missing.sqlite",
            "a/missing.toml",
            "missing/deep.toml",
            "top.toml/below",
            "inside-link.toml",
            "linked-dir/deep.toml",
            "escape.toml",
            "escape-dir/outside.toml",
            "dangling.toml",
            "loop.toml",
            "../outside.toml",
            "",
        ] {
            let plain = read_repo_source(Some(&root), path, 9);
            let pinned = reader.read(path, 9);
            match (plain, pinned) {
                (Ok(plain), Ok(pinned)) => {
                    assert_eq!(plain, pinned, "{path}");
                    assert_ne!(plain, "secret", "{path}");
                    read += 1;
                }
                (Err(plain), Err(pinned)) => {
                    assert_eq!(plain.kind(), pinned.kind(), "{path}");
                    assert_eq!(plain.to_string(), pinned.to_string(), "{path}");
                }
                (plain, pinned) => panic!("{path}: {plain:?} against {pinned:?}"),
            }
        }
        assert_eq!(read, 6, "the readable shapes were read");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
