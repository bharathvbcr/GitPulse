// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Atomic publication of a filesystem entry without replacing an existing one.
//! Shared by clone publication and conflict recovery; unsupported filesystems
//! fail closed rather than falling back to a check followed by an overwrite.
use std::io;
use std::path::Path;

#[cfg(unix)]
mod private_group;

/// Strips an ASCII `suffix` from the end of `text`, comparing ASCII
/// case-insensitively, and returns what is left.
///
/// Both file names and remote-URL paths are untrusted and may end in a
/// multi-byte character, so `text[text.len() - N..]` panics on them. This
/// compares bytes, and the cut it returns sits in front of a tail that matched
/// ASCII bytes, so it is always a character boundary. `suffix` must be ASCII;
/// anything else never matches.
pub(crate) fn strip_suffix_ascii_ci<'a>(text: &'a str, suffix: &str) -> Option<&'a str> {
    let cut = text.len().checked_sub(suffix.len())?;
    if !suffix.is_ascii() || !text.as_bytes()[cut..].eq_ignore_ascii_case(suffix.as_bytes()) {
        return None;
    }
    text.get(..cut)
}

/// Why a file named like a database is not opened.
pub(crate) const DATABASE_NOT_OPENED: &str =
    "database file: not opened, because that could drop the locks of a program using it";

/// Whether `name`, a path or a file name, is that of an SQLite database or of
/// one of its `-wal`, `-shm` and `-journal` files.
///
/// On Unix, closing any descriptor on a file drops every `fcntl` lock this
/// process holds on it, the locks of a live SQLite connection included; another
/// process may then write over a transaction in progress. So a repository file
/// is judged by its name BEFORE it is opened: looking at its header would
/// already be the open and close this prevents.
pub(crate) fn names_database(name: &[u8]) -> bool {
    fn strip<'a>(name: &'a [u8], suffix: &str) -> Option<&'a [u8]> {
        let cut = name.len().checked_sub(suffix.len())?;
        name[cut..]
            .eq_ignore_ascii_case(suffix.as_bytes())
            .then_some(&name[..cut])
    }
    let stem = ["-wal", "-shm", "-journal"]
        .iter()
        .find_map(|suffix| strip(name, suffix))
        .unwrap_or(name);
    [".sqlite", ".sqlite3", ".db"]
        .iter()
        .any(|extension| strip(stem, extension).is_some())
}

/// [`names_database`] for a path.
pub(crate) fn is_database_path(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| names_database(name.as_encoded_bytes()))
}

/// Refuses a path [`is_database_path`] names. Called by whatever opens a file
/// of a repository for its content.
pub(crate) fn refuse_database(path: &Path) -> io::Result<()> {
    if is_database_path(path) {
        return Err(io::Error::other(DATABASE_NOT_OPENED));
    }
    Ok(())
}

#[cfg(test)]
mod database_name_tests {
    use super::{is_database_path, names_database};
    use std::path::Path;

    #[test]
    fn a_database_and_its_side_files_are_known_by_name() {
        for name in [
            "state.sqlite",
            "state.sqlite-wal",
            "ledger.sqlite-shm",
            "a/b/devmap.SQLite",
            "x.sqlite3",
            "x.db",
            "x.db-journal",
            "X.DB-WAL",
            ".sqlite",
        ] {
            assert!(names_database(name.as_bytes()), "{name}");
        }
        for name in [
            "",
            "db",
            "sqlite",
            "sqlite.rs",
            "schema.sql",
            "db.ts",
            "notes-wal",
            "daily-journal",
            "state.sqlite.md",
            "state.sqlite-backup",
            "na\u{ef}ve",
        ] {
            assert!(!names_database(name.as_bytes()), "{name}");
        }
        // The file's own name counts, not a directory's.
        assert!(!is_database_path(Path::new("fixtures.db/readme.md")));
        assert!(is_database_path(Path::new("/r/.devcouncil/state.sqlite")));
    }
}

#[cfg(test)]
mod suffix_tests {
    use super::strip_suffix_ascii_ci;

    #[test]
    fn strips_in_any_case_and_refuses_the_rest() {
        assert_eq!(strip_suffix_ascii_ci("Repo.GIT", ".git"), Some("Repo"));
        assert_eq!(strip_suffix_ascii_ci("a.md", ".md"), Some("a"));
        assert_eq!(strip_suffix_ascii_ci(".md", ".md"), Some(""));
        assert_eq!(strip_suffix_ascii_ci("md", ".md"), None);
        assert_eq!(strip_suffix_ascii_ci("naïve", ".md"), None);
        assert_eq!(strip_suffix_ascii_ci("Mülle", ".git"), None);
        assert_eq!(strip_suffix_ascii_ci("日ab", ".git"), None);
        assert_eq!(strip_suffix_ascii_ci("x.git", "é"), None);
        assert_eq!(strip_suffix_ascii_ci("x", ""), Some("x"));
    }
}

#[cfg(unix)]
pub(crate) fn rename_noreplace_at(
    source_parent: &std::fs::File,
    source: &std::ffi::CStr,
    target_parent: &std::fs::File,
    target: &std::ffi::CStr,
) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    #[cfg(target_os = "macos")]
    // SAFETY: descriptors and terminated names remain valid for the syscall.
    let result = unsafe {
        libc::renameatx_np(
            source_parent.as_raw_fd(),
            source.as_ptr(),
            target_parent.as_raw_fd(),
            target.as_ptr(),
            libc::RENAME_EXCL,
        )
    };
    #[cfg(target_os = "linux")]
    // The call itself: the musl that Rust links against has no `renameat2` function.
    // SAFETY: descriptors and terminated names remain valid for the syscall.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            source_parent.as_raw_fd(),
            source.as_ptr(),
            target_parent.as_raw_fd(),
            target.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        if result == 0 {
            Ok(())
        } else {
            Err(io::Error::last_os_error())
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (source_parent.as_raw_fd(), source, target_parent, target);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Atomic no-replace publication is unavailable on this platform",
        ))
    }
}

#[cfg(unix)]
pub(crate) fn rename_noreplace(source: &Path, target: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let parts = |path: &Path| -> io::Result<(std::fs::File, CString)> {
        let parent = path.parent().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "Missing parent directory")
        })?;
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing entry name"))?;
        Ok((std::fs::File::open(parent)?, CString::new(name.as_bytes())?))
    };
    let (source_parent, source) = parts(source)?;
    let (target_parent, target) = parts(target)?;
    rename_noreplace_at(&source_parent, &source, &target_parent, &target)
}

#[cfg(windows)]
pub(crate) fn windows_path(path: &Path) -> io::Result<Vec<u16>> {
    use std::os::windows::ffi::OsStrExt;
    // Resolve only the parent: the final entry can be absent. Canonicalization
    // restores the verbatim namespace needed for descendants beyond MAX_PATH.
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing parent directory"))?
        .canonicalize()?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing entry name"))?;
    let mut value: Vec<u16> = parent.join(name).as_os_str().encode_wide().collect();
    if value.contains(&0) || value.len() >= 32_767 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Path contains NUL or exceeds the Windows path limit",
        ));
    }
    value.push(0);
    Ok(value)
}

#[cfg(windows)]
pub(crate) fn rename_noreplace(source: &Path, target: &Path) -> io::Result<()> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn MoveFileExW(source: *const u16, target: *const u16, flags: u32) -> i32;
    }
    let source = windows_path(source)?;
    let target = windows_path(target)?;
    // SAFETY: live, terminated UTF-16 paths. WRITE_THROUGH does not permit
    // replacement, cross-volume copying, or delayed publication.
    if unsafe { MoveFileExW(source.as_ptr(), target.as_ptr(), 8) } == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn rename_noreplace(_source: &Path, _target: &Path) -> io::Result<()> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "Atomic no-replace publication is unavailable on this platform",
    ))
}

/// Pin every ancestor without following symlinks. Optional parent creation
/// happens relative to the preceding pinned descriptor, never a path re-walk.
#[cfg(unix)]
pub(crate) fn pin_parent(path: &Path, create: bool) -> io::Result<std::fs::File> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected an absolute file path",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing parent"))?;
    open_dir_chain(parent, create, None).map(|pinned| pinned.dir)
}

/// [`pin_parent`] with creation, reporting the directories THIS call made (the
/// ones its own `mkdirat` succeeded for, never one that was already there or
/// that a concurrent creator won), outermost first. The list is filled even
/// when the walk fails part-way, so a caller whose later step fails can remove
/// exactly what it made.
#[cfg(unix)]
pub(crate) fn pin_parent_recording(
    path: &Path,
    created: &mut Vec<std::path::PathBuf>,
) -> io::Result<std::fs::File> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected an absolute file path",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing parent"))?;
    open_dir_chain(parent, true, Some(created)).map(|pinned| pinned.dir)
}

/// A pinned directory, and whether its *name* is beyond another user's reach.
#[cfg(unix)]
pub(crate) struct PinnedDir {
    pub(crate) dir: std::fs::File,
    /// True when no principal other than this user or root can rename any
    /// component of the path, so the name cannot be made to point somewhere
    /// else after it has been resolved. False whenever that cannot be
    /// established.
    ///
    /// Mode bits are the same signal Git's own `safe.directory` ownership
    /// check uses, with one addition: on Linux, group write counts as private
    /// when the group is this user's own and nobody else can be in it (see
    /// `private_group`), so the 775 directories a `umask 002` host makes are
    /// not refused. It does not model POSIX/NFSv4 ACLs: an ACL granting another
    /// user write on an ancestor would not show up here, so this answers
    /// "provably private", never "provably shared".
    pub(crate) exclusive: bool,
    /// The first directory that cost the path its exclusivity, so a refusal can
    /// name what to change instead of only saying no.
    pub(crate) shared_holder: Option<std::path::PathBuf>,
}

/// Pin `dir` itself, walking it component by component without following a
/// symlink at any of them.
///
/// The descriptor is bound to the directory's inode, so renaming or replacing
/// any component of the path afterwards cannot redirect work done through it.
/// That is the difference between validating a path and validating the object
/// a path happened to name a moment ago.
#[cfg(unix)]
/// The identity of the repository the pinned directory belongs to, read
/// through descriptors instead of names.
///
/// [`crate::engine::git_cli::find_git_root`] walks a *path*, so each step is a
/// fresh name lookup that a concurrent rename can redirect. This walks the same
/// tree with `openat(fd, "..")`, where the kernel derives the parent from the
/// object itself, so the answer describes the directory that was actually
/// pinned and no rename running alongside can change it.
///
/// The two tests mirror `find_git_root` exactly — a `.git` entry, resolved
/// through a symlink the way `Path::exists` does, or a bare layout of a `HEAD`
/// file or link beside an `objects` directory — so a legitimate checkout is never
/// classified differently by the two walks.
#[cfg(unix)]
pub(crate) fn repository_identity_of_pin(dir: &std::fs::File) -> io::Result<Option<(u64, u64)>> {
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::fs::MetadataExt;

    // A duplicate, so the caller keeps the descriptor it will hand the child.
    let mut current = dir.try_clone()?;
    for _ in 0..256 {
        let metadata = current.metadata()?;
        let here = (metadata.dev(), metadata.ino());
        if holds_a_repository(&current) {
            return Ok(Some(here));
        }
        // SAFETY: live directory descriptor and a NUL-terminated literal.
        let fd = unsafe {
            libc::openat(
                current.as_raw_fd(),
                c"..".as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful openat returned a newly owned descriptor.
        let parent = unsafe { std::fs::File::from_raw_fd(fd) };
        let above = parent.metadata()?;
        if (above.dev(), above.ino()) == here {
            // `..` of the filesystem root is itself; there is nowhere left.
            return Ok(None);
        }
        current = parent;
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        "File path exceeds the directory depth limit",
    ))
}

/// Does this directory look like the root of a repository?
#[cfg(unix)]
fn holds_a_repository(dir: &std::fs::File) -> bool {
    if entry_mode(dir, c".git", 0).is_some() {
        return true;
    }
    let is = |name: &std::ffi::CStr, flags: libc::c_int, kind: libc::mode_t| {
        entry_mode(dir, name, flags).is_some_and(|mode| mode & libc::S_IFMT == kind)
    };
    (is(c"HEAD", 0, libc::S_IFREG) || is(c"HEAD", libc::AT_SYMLINK_NOFOLLOW, libc::S_IFLNK))
        && is(c"objects", 0, libc::S_IFDIR)
}

/// `st_mode` of one entry under a pinned directory, or `None` when it cannot be
/// read for any reason — the same answer `Path::exists` gives, so this walk and
/// `find_git_root` agree on dangling links and unreadable entries too. A link is
/// followed unless `flags` holds `AT_SYMLINK_NOFOLLOW`.
#[cfg(unix)]
fn entry_mode(
    dir: &std::fs::File,
    name: &std::ffi::CStr,
    flags: libc::c_int,
) -> Option<libc::mode_t> {
    use std::os::fd::AsRawFd;
    let mut status: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: live directory descriptor and a NUL-terminated literal name.
    let rc = unsafe { libc::fstatat(dir.as_raw_fd(), name.as_ptr(), &mut status, flags) };
    (rc == 0).then_some(status.st_mode)
}

/// The no-follow pin is the unix half of this seam: [`PinnedDir`] and the
/// descriptor walk behind it are unix-only, and Windows pins a path through
/// [`pin_dir_chain`] instead. Without this gate the Windows build type-checks a
/// signature naming items that exist nowhere on that platform, so the failure
/// lands in the library rather than at the one caller that needs it — and
/// `pin_and_admit`, the only caller outside tests, is itself `#[cfg(unix)]`.
#[cfg(unix)]
pub(crate) fn pin_dir_nofollow(dir: &Path) -> io::Result<PinnedDir> {
    if !dir.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected an absolute directory path",
        ));
    }
    open_dir_chain(dir, false, None)
}

#[cfg(unix)]
fn held_by_a_trusted_owner(metadata: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    let owner = metadata.uid();
    // SAFETY: `geteuid` reads this process's own credentials and cannot fail.
    owner == unsafe { libc::geteuid() } || owner == 0
}

/// Whether nobody but this user can write `entry`: no other-write bit, and a
/// group-write bit only when the entry's group is a proven user-private group
/// ([`private_group`], the T-57 rule). Owner is the caller's question. One
/// predicate for every "is this ours alone" decision (inert admission, trusted
/// folders, the holder test below), so they cannot drift apart.
#[cfg(unix)]
pub(crate) fn writable_by_this_user_only(entry: &std::fs::Metadata) -> bool {
    writable_by_this_user_only_with(entry, private_group::is_private)
}

/// Whether `gid` is a group only this user can be in (the T-57 verdict), for
/// callers outside this module that state the group question themselves.
#[cfg(unix)]
pub(crate) fn user_private_group(gid: u32) -> bool {
    private_group::is_private(gid)
}

/// [`writable_by_this_user_only`] with the group verdict supplied, so a test can
/// state a group on a host whose groups cannot be arranged.
#[cfg(unix)]
pub(crate) fn writable_by_this_user_only_with(
    entry: &std::fs::Metadata,
    group_holds_only_this_user: impl FnOnce(u32) -> bool,
) -> bool {
    use std::os::unix::fs::MetadataExt;
    match entry.mode() & 0o022 {
        0 => true,
        0o020 => group_holds_only_this_user(entry.gid()),
        _ => false,
    }
}

/// Is `entry` beyond the reach of every principal but this user and root?
///
/// Answers the question the name asks, in the direction the name asks it:
/// `true` means nobody else can rename this entry away.
///
/// Renaming an entry needs write permission on the directory holding it, so
/// the holder decides — except when the holder is sticky, where only the
/// entry's own owner or root may rename it. That carve-out is what keeps a
/// world-writable `/tmp` or `/Users/Shared` usable: without it every checkout
/// under one would read as shared and be refused a terminal.
///
/// Group write alone does not cost privacy when the holder's group is one only
/// this user can be in: a `umask 002` host gives every directory mode 775 and
/// every user a group of their own, and refusing that would refuse every
/// checkout under the home directory. Other write always does.
#[cfg(unix)]
fn holder_keeps_entry_private(holder: &std::fs::Metadata, entry: &std::fs::Metadata) -> bool {
    holder_keeps_entry_private_with(holder, entry, private_group::is_private)
}

/// [`holder_keeps_entry_private`] with the group verdict supplied, so the
/// decision can be tested on a host whose groups cannot be arranged.
#[cfg(unix)]
fn holder_keeps_entry_private_with(
    holder: &std::fs::Metadata,
    entry: &std::fs::Metadata,
    group_holds_only_this_user: impl FnOnce(u32) -> bool,
) -> bool {
    use std::os::unix::fs::MetadataExt;
    if !held_by_a_trusted_owner(holder) {
        return false;
    }
    if writable_by_this_user_only_with(holder, group_holds_only_this_user) {
        return true;
    }
    holder.mode() & 0o1000 != 0 && held_by_a_trusted_owner(entry)
}

/// Shared walk behind [`pin_parent`] and [`pin_dir_nofollow`]: open each
/// component of `dir` relative to the previous descriptor, never re-walking a
/// path and never following a symlink.
#[cfg(unix)]
fn open_dir_chain(
    dir: &Path,
    create: bool,
    mut created: Option<&mut Vec<std::path::PathBuf>>,
) -> io::Result<PinnedDir> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;
    let mut directory = std::fs::File::open("/")?;
    // Optional throughout: this walk also backs `pin_parent`, which every file
    // save goes through, and an unreadable stat must cost the path its
    // exclusivity — never turn a save that used to work into an error.
    let mut holder = directory.metadata().ok();
    let mut walked = std::path::PathBuf::from("/");
    let mut shared_holder =
        (!holder.as_ref().is_some_and(held_by_a_trusted_owner)).then(|| walked.clone());
    for (depth, component) in dir.components().enumerate() {
        if depth >= 256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "File path exceeds the directory depth limit",
            ));
        }
        if component == Component::RootDir {
            continue;
        }
        let Component::Normal(part) = component else {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "File path must have normalized parents",
            ));
        };
        let name = CString::new(part.as_bytes())?;
        let open = || {
            // SAFETY: live directory fd and NUL-terminated single component.
            unsafe {
                libc::openat(
                    directory.as_raw_fd(),
                    name.as_ptr(),
                    libc::O_RDONLY
                        | libc::O_DIRECTORY
                        | libc::O_NOFOLLOW
                        | libc::O_CLOEXEC
                        | libc::O_NONBLOCK,
                )
            }
        };
        let mut fd = open();
        if fd < 0 && create && io::Error::last_os_error().kind() == io::ErrorKind::NotFound {
            // SAFETY: creates one name under the pinned parent. A raced entry
            // is inspected by the no-follow open below, never accepted blindly.
            // `0o777` so the process umask decides, as for `mkdir`.
            if unsafe { libc::mkdirat(directory.as_raw_fd(), name.as_ptr(), 0o777) } == 0 {
                if let Some(created) = created.as_deref_mut() {
                    created.push(walked.join(part));
                }
            } else if io::Error::last_os_error().kind() != io::ErrorKind::AlreadyExists {
                return Err(io::Error::last_os_error());
            }
            fd = open();
        }
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful openat returned a newly owned descriptor.
        directory = unsafe { std::fs::File::from_raw_fd(fd) };
        let entry = directory.metadata().ok();
        // Whether THIS component can be swapped is decided by the directory
        // holding it, not by the component itself. An unknown holder or entry
        // answers "not private", which is the safe direction.
        let private = match (&holder, &entry) {
            (Some(holder), Some(entry)) => holder_keeps_entry_private(holder, entry),
            _ => false,
        };
        if shared_holder.is_none() && !private {
            shared_holder = Some(walked.clone());
        }
        walked.push(part);
        holder = entry;
    }
    Ok(PinnedDir {
        dir: directory,
        exclusive: shared_holder.is_none(),
        shared_holder,
    })
}

#[cfg(windows)]
pub(crate) fn windows_file_identity(file: &std::fs::File) -> io::Result<(u64, [u8; 16])> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[repr(C)]
    #[derive(Default)]
    struct FileIdInfo {
        volume: u64,
        id: [u8; 16],
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            handle: *mut c_void,
            class: i32,
            info: *mut c_void,
            size: u32,
        ) -> i32;
    }
    let mut info = FileIdInfo::default();
    // SAFETY: File owns the live handle; class 18 is FILE_ID_INFO with the
    // documented repr(C) layout and exact output-buffer size. No fallback to
    // timestamps: callers must fail closed if the filesystem lacks file IDs.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            18,
            (&mut info as *mut FileIdInfo).cast(),
            std::mem::size_of::<FileIdInfo>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok((info.volume, info.id))
}

/// When NTFS last changed `file`'s data or metadata (`ChangeTime`), the stamp
/// Unix calls ctime. Unlike the last-write time, no user-level call can set it
/// back, so a write that restores the old mtime still moves it. Stable `std`
/// does not expose it (`windows_change_time` is unstable).
#[cfg(windows)]
pub(crate) fn windows_change_time(file: &std::fs::File) -> io::Result<std::time::SystemTime> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    /// `FILE_BASIC_INFO`.
    #[repr(C)]
    #[derive(Default)]
    struct FileBasicInfo {
        creation_time: i64,
        last_access_time: i64,
        last_write_time: i64,
        change_time: i64,
        file_attributes: u32,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetFileInformationByHandleEx(
            handle: *mut c_void,
            class: i32,
            info: *mut c_void,
            size: u32,
        ) -> i32;
    }
    /// 100 ns ticks between 1601-01-01 (the FILETIME epoch) and 1970-01-01.
    const UNIX_EPOCH_FILETIME: u64 = 116_444_736_000_000_000;
    let mut info = FileBasicInfo::default();
    // SAFETY: File owns the live handle; class 0 is FileBasicInfo with the
    // documented repr(C) layout and the exact output-buffer size.
    if unsafe {
        GetFileInformationByHandleEx(
            file.as_raw_handle(),
            0,
            (&mut info as *mut FileBasicInfo).cast(),
            std::mem::size_of::<FileBasicInfo>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let ticks = u64::try_from(info.change_time)
        .ok()
        .and_then(|ticks| ticks.checked_sub(UNIX_EPOCH_FILETIME))
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "ChangeTime before 1970"))?;
    Ok(std::time::UNIX_EPOCH + std::time::Duration::from_nanos(ticks.saturating_mul(100)))
}

#[cfg(windows)]
pub(crate) fn pin_directory(path: &Path) -> io::Result<std::fs::File> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    let file = std::fs::OpenOptions::new()
        // LIST_DIRECTORY | READ_ATTRIBUTES participates in share checks;
        // omitting SHARE_DELETE pins this directory against rename/removal.
        .access_mode(0x81)
        .share_mode(1 | 2)
        .custom_flags(0x0020_0000 | 0x0200_0000)
        .open(path)?;
    let metadata = file.metadata()?;
    if !metadata.is_dir() || metadata.file_attributes() & 0x400 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Parent must be a real directory, not a reparse point",
        ));
    }
    Ok(file)
}

#[cfg(windows)]
pub(crate) fn pin_parents(path: &Path, create: bool) -> io::Result<Vec<std::fs::File>> {
    pin_parents_recording(path, create, None)
}

/// [`pin_parents`] that also appends every directory it makes to `created`,
/// outermost first, so a create that then fails can remove exactly those
/// (as the unix walk does).
#[cfg(windows)]
pub(crate) fn pin_parents_recording(
    path: &Path,
    create: bool,
    created: Option<&mut Vec<std::path::PathBuf>>,
) -> io::Result<Vec<std::fs::File>> {
    if !path.is_absolute() || path.file_name().is_none() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected an absolute file path",
        ));
    }
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing parent"))?;
    pin_dir_chain_recording(parent, create, created)
}

/// Where `dest` is inside `folder`, with nothing on the way that leads elsewhere.
///
/// Every name below `folder` is a real directory or absent, and `dest` itself is a regular
/// file or absent. `folder` may be reached through links: it is the caller's own choice.
/// Nothing is written, so a caller with several files can check them all first.
pub(crate) fn check_inside(folder: &Path, dest: &Path) -> Result<std::path::PathBuf, String> {
    use std::path::Component;
    let outside = || format!("{} is not inside {}", dest.display(), folder.display());
    let inner = dest.strip_prefix(folder).map_err(|_| outside())?;
    let names: Vec<&std::ffi::OsStr> = inner
        .components()
        .map(|part| match part {
            Component::Normal(name) => Ok(name),
            _ => Err(outside()),
        })
        .collect::<Result<_, _>>()?;
    let (leaf, parents) = names.split_last().ok_or_else(outside)?;
    if names
        .iter()
        .any(|name| name.eq_ignore_ascii_case("repository-trust-v1"))
    {
        return Err(format!("{} is in the trust store", dest.display()));
    }
    let mut path = match folder.canonicalize() {
        Ok(folder) => folder,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(dest.to_path_buf()),
        Err(error) => return Err(format!("cannot resolve {}: {error}", folder.display())),
    };
    let look = |path: &Path, wants_dir: bool| match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(format!(
            "{} is a symbolic link; nothing is written through it",
            path.display()
        )),
        Ok(meta) if meta.is_dir() != wants_dir || !(meta.is_dir() || meta.is_file()) => {
            Err(format!("{} is not what belongs there", path.display()))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("cannot inspect {}: {error}", path.display())),
    };
    for parent in parents {
        path.push(parent);
        look(&path, true)?;
    }
    path.push(leaf);
    look(&path, false)?;
    Ok(path)
}

/// Makes the directory `dir` inside `folder`, following no link on the way.
pub(crate) fn make_dir_inside(folder: &Path, dir: &Path) -> Result<(), String> {
    let inside = check_inside(folder, &dir.join("entry"))?;
    #[cfg(unix)]
    let made = pin_parent(&inside, true).map(drop);
    #[cfg(windows)]
    let made = pin_parents(&inside, true).map(drop);
    made.map_err(|error| format!("cannot create {}: {error}", dir.display()))
}

/// Writes `source` to `dest` inside `folder` through a temporary file and a rename, with
/// `mode` on Unix (0600 when `None`). The rules are [`check_inside`]'s, and they are kept
/// while writing: the parent is held open, so a directory swapped for a link in between
/// does not redirect the write.
pub(crate) fn install_inside(
    folder: &Path,
    dest: &Path,
    source: &mut dyn io::Read,
    mode: Option<u32>,
) -> Result<(), String> {
    std::fs::create_dir_all(folder)
        .map_err(|error| format!("cannot create {}: {error}", folder.display()))?;
    write_inside(folder, dest, source, mode, true)
}

/// [`install_inside`] for a file that must not exist yet. One that does, or that appears in
/// the meantime, is left as it is, and that is not an error.
pub(crate) fn create_inside(
    folder: &Path,
    dest: &Path,
    source: &mut dyn io::Read,
    mode: Option<u32>,
) -> Result<(), String> {
    write_inside(folder, dest, source, mode, false)
}

fn write_inside(
    folder: &Path,
    dest: &Path,
    source: &mut dyn io::Read,
    mode: Option<u32>,
    replace: bool,
) -> Result<(), String> {
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = check_inside(folder, dest)?;
    let leaf = path.file_name().ok_or("a file needs a name")?;
    let temporary = format!(
        ".waylode-install-{}-{}",
        std::process::id(),
        SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    );
    match install_at(&path, leaf, &temporary, source, mode, replace) {
        Err(error) if !replace && error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        done => done.map_err(|error| format!("cannot write {}: {error}", dest.display())),
    }
}

#[cfg(unix)]
fn install_at(
    path: &Path,
    leaf: &std::ffi::OsStr,
    temporary: &str,
    source: &mut dyn io::Read,
    mode: Option<u32>,
    replace: bool,
) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::fs::PermissionsExt;
    let parent = pin_parent(path, true)?;
    let leaf = CString::new(leaf.as_bytes())?;
    let temporary = CString::new(temporary)?;
    // SAFETY: live directory descriptor and a NUL-terminated single name.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            temporary.as_ptr(),
            libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: successful openat returned a newly owned descriptor.
    let mut file = unsafe { std::fs::File::from_raw_fd(fd) };
    let written = (|| {
        io::copy(source, &mut file)?;
        file.set_permissions(std::fs::Permissions::from_mode(mode.unwrap_or(0o600)))?;
        file.sync_all()?;
        if !replace {
            return rename_noreplace_at(&parent, &temporary, &parent, &leaf);
        }
        // SAFETY: live directory descriptor and NUL-terminated single names. A rename
        // replaces the name itself and follows no link there.
        if unsafe {
            libc::renameat(
                parent.as_raw_fd(),
                temporary.as_ptr(),
                parent.as_raw_fd(),
                leaf.as_ptr(),
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    })();
    if written.is_err() {
        // SAFETY: as above; removes only the name this call made.
        unsafe { libc::unlinkat(parent.as_raw_fd(), temporary.as_ptr(), 0) };
    } else {
        let _ = parent.sync_all();
    }
    written
}

#[cfg(not(unix))]
fn install_at(
    path: &Path,
    _leaf: &std::ffi::OsStr,
    temporary: &str,
    source: &mut dyn io::Read,
    mode: Option<u32>,
    replace: bool,
) -> io::Result<()> {
    #[cfg(windows)]
    let _pins = pin_parents(path, true)?;
    let temporary = path.with_file_name(temporary);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)?;
    let written = (|| {
        io::copy(source, &mut file)?;
        file.sync_all()?;
        drop(file);
        if !replace && std::fs::symlink_metadata(path).is_ok() {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        // Windows refuses to replace a read-only file, as an earlier sealed base is.
        if let Ok(meta) = std::fs::metadata(path) {
            let mut permissions = meta.permissions();
            if permissions.readonly() {
                #[allow(clippy::permissions_set_readonly_false)]
                permissions.set_readonly(false);
                std::fs::set_permissions(path, permissions)?;
            }
        }
        std::fs::rename(&temporary, path)?;
        if mode.is_some_and(|mode| mode & 0o200 == 0) {
            let mut permissions = std::fs::metadata(path)?.permissions();
            permissions.set_readonly(true);
            std::fs::set_permissions(path, permissions)?;
        }
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// Pin `dir` and every ancestor. Windows has no `O_NOFOLLOW` walk, so the
/// guarantee comes from the handles themselves: [`pin_directory`] omits
/// `FILE_SHARE_DELETE`, so while these are held no component of the path can
/// be renamed or removed, and none of them may be a reparse point.
#[cfg(windows)]
pub(crate) fn pin_dir_chain(dir: &Path, create: bool) -> io::Result<Vec<std::fs::File>> {
    pin_dir_chain_recording(dir, create, None)
}

/// [`pin_dir_chain`] that records each directory it creates in `created`.
#[cfg(windows)]
pub(crate) fn pin_dir_chain_recording(
    dir: &Path,
    create: bool,
    mut created: Option<&mut Vec<std::path::PathBuf>>,
) -> io::Result<Vec<std::fs::File>> {
    use std::path::{Component, PathBuf};
    if !dir.is_absolute() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Expected an absolute directory path",
        ));
    }
    let mut current = PathBuf::new();
    let mut handles = Vec::new();
    for component in dir.components() {
        if handles.len() >= 256 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "File path exceeds the directory depth limit",
            ));
        }
        match component {
            Component::Prefix(_) => current.push(component),
            Component::RootDir | Component::Normal(_) => {
                current.push(component);
                let handle = match pin_directory(&current) {
                    Err(error) if create && error.kind() == io::ErrorKind::NotFound => {
                        match std::fs::create_dir(&current) {
                            Ok(()) => {
                                if let Some(created) = created.as_deref_mut() {
                                    created.push(current.clone());
                                }
                            }
                            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                            Err(error) => return Err(error),
                        }
                        pin_directory(&current)?
                    }
                    other => other?,
                };
                handles.push(handle);
            }
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "File path must have normalized parents",
                ))
            }
        }
    }
    Ok(handles)
}

/// Preserve Linux ownership and extended metadata before atomic publication.
/// Capability and set-id privileges are cleared, as they are by an ordinary
/// content write. Any unavailable metadata operation leaves the original intact.
#[cfg(target_os = "linux")]
pub(crate) fn preserve_metadata(source: &std::fs::File, target: &std::fs::File) -> io::Result<()> {
    use std::collections::BTreeMap;
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};

    fn attributes(file: &std::fs::File) -> io::Result<BTreeMap<CString, Vec<u8>>> {
        let mut names = vec![0u8; 64 * 1024];
        // SAFETY: writable bounded name buffer and a live file descriptor.
        let count =
            unsafe { libc::flistxattr(file.as_raw_fd(), names.as_mut_ptr().cast(), names.len()) };
        if count < 0 {
            let error = io::Error::last_os_error();
            return if error.raw_os_error() == Some(libc::ENOTSUP) {
                Ok(BTreeMap::new())
            } else {
                Err(error)
            };
        }
        names.truncate(count as usize);
        let mut entries = BTreeMap::new();
        let mut total = 0usize;
        for name in names
            .split(|byte| *byte == 0)
            .filter(|name| !name.is_empty())
        {
            if entries.len() >= 512 {
                return Err(io::Error::other("Too many file attributes to preserve"));
            }
            let name = CString::new(name)?;
            let mut value = vec![0u8; 64 * 1024];
            // SAFETY: terminated name, live descriptor and bounded value buffer.
            let count = unsafe {
                libc::fgetxattr(
                    file.as_raw_fd(),
                    name.as_ptr(),
                    value.as_mut_ptr().cast(),
                    value.len(),
                )
            };
            if count < 0 {
                return Err(io::Error::last_os_error());
            }
            value.truncate(count as usize);
            total += value.len();
            if total > 1024 * 1024 {
                return Err(io::Error::other(
                    "File metadata exceeds the 1 MiB preservation limit",
                ));
            }
            entries.insert(name, value);
        }
        Ok(entries)
    }

    let before = source.metadata()?;
    let saved = attributes(source)?;
    let target_meta = target.metadata()?;
    if (before.uid(), before.gid()) != (target_meta.uid(), target_meta.gid()) {
        // SAFETY: target is our private temporary file; IDs come from its source.
        if unsafe { libc::fchown(target.as_raw_fd(), before.uid(), before.gid()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    target.set_permissions(std::fs::Permissions::from_mode(before.mode() & 0o777))?;
    // A new file may inherit a directory ACL absent from the original. Remove
    // extra attributes instead of silently widening access through inheritance.
    let inherited = attributes(target)?;
    for name in inherited.keys() {
        if !saved.contains_key(name) || name.as_bytes() == b"security.capability" {
            // SAFETY: live descriptor and a terminated name read from this file.
            if unsafe { libc::fremovexattr(target.as_raw_fd(), name.as_ptr()) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    for (name, value) in &saved {
        if name.as_bytes() == b"security.capability" || inherited.get(name) == Some(value) {
            continue;
        }
        // SAFETY: live descriptors, terminated attribute name, exact byte length.
        if unsafe {
            libc::fsetxattr(
                target.as_raw_fd(),
                name.as_ptr(),
                value.as_ptr().cast(),
                value.len(),
                0,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
    }
    let after = source.metadata()?;
    if (
        before.uid(),
        before.gid(),
        before.mode(),
        before.ctime(),
        before.ctime_nsec(),
    ) != (
        after.uid(),
        after.gid(),
        after.mode(),
        after.ctime(),
        after.ctime_nsec(),
    ) || attributes(source)? != saved
    {
        return Err(io::Error::other(
            "File metadata changed while preparing the save",
        ));
    }
    Ok(())
}

/// Why [`read_bounded_nofollow`] refused a file.
#[derive(Debug)]
pub(crate) enum BoundedRead {
    /// Opening or reading failed; on Unix a symlink in the final component
    /// lands here.
    Io(io::Error),
    /// A directory, FIFO, socket or device — never opened for a blocking read
    /// — or, on Windows, a link (a symlink or junction), which is opened itself
    /// and never followed.
    NotRegular,
    /// Larger than the cap when opened.
    TooLarge,
    /// Within the cap when opened, past it by the time it was read.
    Grew,
}

impl std::fmt::Display for BoundedRead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::NotRegular => f.write_str("it is not a regular file"),
            Self::TooLarge | Self::Grew => f.write_str("it is too large"),
        }
    }
}

/// Read a regular file of at most `cap` bytes without following a symlink.
///
/// The open is non-blocking, so a FIFO substituted for the file cannot park
/// the caller, and the descriptor's own metadata decides "regular file" — not
/// a path check that a rename could invalidate before the open.
pub(crate) fn read_bounded_nofollow(path: &Path, cap: usize) -> Result<Vec<u8>, BoundedRead> {
    read_opened(open_regular_nofollow(path)?, cap)
}

/// [`read_bounded_nofollow`] for a file that may be reached through a symlink:
/// what the link leads to must still be a regular file within the cap.
pub(crate) fn read_bounded_regular(path: &Path, cap: usize) -> Result<Vec<u8>, BoundedRead> {
    read_opened(open_regular(path, true)?, cap)
}

fn read_opened((file, len): (std::fs::File, u64), cap: usize) -> Result<Vec<u8>, BoundedRead> {
    use std::io::Read;
    if len > cap as u64 {
        return Err(BoundedRead::TooLarge);
    }
    let mut bytes = Vec::new();
    file.take(cap as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(BoundedRead::Io)?;
    if bytes.len() > cap {
        return Err(BoundedRead::Grew);
    }
    Ok(bytes)
}

/// Open a regular file for reading without following a symlink, returning the
/// handle and the length it had when opened. The open is non-blocking and the
/// descriptor's own metadata decides "regular file"; see
/// [`read_bounded_nofollow`]. For a caller that reads a prefix of the file and
/// must not pay for the rest.
pub(crate) fn open_regular_nofollow(path: &Path) -> Result<(std::fs::File, u64), BoundedRead> {
    open_regular(path, false)
}

fn open_regular(path: &Path, follow: bool) -> Result<(std::fs::File, u64), BoundedRead> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let link = if follow { 0 } else { libc::O_NOFOLLOW };
        options.custom_flags(link | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // OPEN_REPARSE_POINT opens a link itself instead of its target, and
        // BACKUP_SEMANTICS lets a directory be opened at all (without it the
        // open fails with access denied, which would hide "not a regular
        // file" behind an I/O error). Both are classified from the handle.
        let link = if follow { 0 } else { 0x0020_0000 };
        options.custom_flags(link | 0x0200_0000);
    }
    let file = options.open(path).map_err(|err| {
        // Opening a socket fails (ENXIO, or EOPNOTSUPP on macOS) before there
        // is a descriptor to classify; it is still "not a regular file".
        #[cfg(unix)]
        if matches!(err.raw_os_error(), Some(libc::ENXIO | libc::EOPNOTSUPP)) {
            return BoundedRead::NotRegular;
        }
        BoundedRead::Io(err)
    })?;
    let meta = file.metadata().map_err(BoundedRead::Io)?;
    #[cfg(windows)]
    let is_link = {
        use std::os::windows::fs::MetadataExt;
        meta.file_attributes() & 0x400 != 0
    };
    #[cfg(not(windows))]
    let is_link = false;
    if is_link || !meta.is_file() {
        return Err(BoundedRead::NotRegular);
    }
    Ok((file, meta.len()))
}

/// Open an existing file for reading, non-blocking, refusing a symlink at ANY
/// component of the absolute `path` — the leaf and every directory above it.
///
/// [`open_regular_nofollow`] guards only the leaf: the directories above it are
/// resolved by name, so one swapped for a link after the caller validated the
/// path would redirect the read outside the tree. Here the parent chain is
/// pinned with a no-follow descriptor walk ([`pin_parent`]) and the leaf is
/// opened with `openat(O_NOFOLLOW)` relative to it. The handle can still be any
/// kind of file; the caller rechecks it with `fstat`. A database is refused by
/// name ([`refuse_database`]).
pub(crate) fn open_nofollow_pinned(path: &Path) -> io::Result<std::fs::File> {
    refuse_database(path)?;
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::fd::{AsRawFd, FromRawFd};
        use std::os::unix::ffi::OsStrExt;
        let parent = pin_parent(path, false)?;
        let name = path
            .file_name()
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Missing entry name"))?;
        let name = CString::new(name.as_bytes())?;
        // SAFETY: live pinned directory descriptor and a NUL-terminated
        // single component.
        let fd = unsafe {
            libc::openat(
                parent.as_raw_fd(),
                name.as_ptr(),
                libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC,
            )
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: successful openat returned a newly owned descriptor.
        Ok(unsafe { std::fs::File::from_raw_fd(fd) })
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // The handles keep every ancestor pinned (no `FILE_SHARE_DELETE`) and
        // reject reparse points for as long as they are held.
        let _pins = pin_parents(path, false)?;
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(0x0020_0000 | 0x0200_0000)
            .open(path)
    }
}

#[cfg(all(test, unix))]
mod private_dir_tests {
    use super::{ensure_private_dir, precreate_private_file};
    use std::os::unix::fs::PermissionsExt;

    fn mode(path: &std::path::Path) -> u32 {
        std::fs::metadata(path).unwrap().permissions().mode() & 0o777
    }

    /// The mode bits are set by the code, not left to the umask: a directory a
    /// permissive build made is tightened, and new levels are born `0700`.
    #[test]
    fn makes_every_new_level_private_and_tightens_a_loose_leaf() {
        let root = tempfile::tempdir().unwrap();
        let loose = root.path().join("loose");
        std::fs::create_dir(&loose).unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o755)).unwrap();
        ensure_private_dir(&loose).unwrap();
        assert_eq!(mode(&loose), 0o700);

        let deep = root.path().join("a/b/c");
        ensure_private_dir(&deep).unwrap();
        for level in ["a", "a/b", "a/b/c"] {
            assert_eq!(mode(&root.path().join(level)), 0o700, "{level}");
        }
        ensure_private_dir(&deep).unwrap();
    }

    #[test]
    fn refuses_a_symlinked_leaf_and_leaves_its_target_alone() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::set_permissions(outside.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let link = root.path().join("link");
        std::os::unix::fs::symlink(outside.path(), &link).unwrap();
        assert!(ensure_private_dir(&link).is_err());
        assert_eq!(mode(outside.path()), 0o755);
    }

    #[test]
    fn refuses_a_file_where_the_directory_belongs() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("f");
        std::fs::write(&file, "x").unwrap();
        assert!(ensure_private_dir(&file).is_err());
    }

    #[test]
    fn precreates_a_private_file_tightens_an_existing_one_and_refuses_a_link() {
        let root = tempfile::tempdir().unwrap();
        let fresh = root.path().join("fresh.sqlite");
        precreate_private_file(&fresh).unwrap();
        assert_eq!(mode(&fresh), 0o600);

        let loose = root.path().join("loose.sqlite");
        std::fs::write(&loose, "keep").unwrap();
        std::fs::set_permissions(&loose, std::fs::Permissions::from_mode(0o644)).unwrap();
        precreate_private_file(&loose).unwrap();
        assert_eq!(mode(&loose), 0o600);
        assert_eq!(std::fs::read_to_string(&loose).unwrap(), "keep");

        let outside = root.path().join("outside");
        std::fs::write(&outside, "o").unwrap();
        let link = root.path().join("link.sqlite");
        std::os::unix::fs::symlink(&outside, &link).unwrap();
        assert!(precreate_private_file(&link).is_err());
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "o");
    }
}

#[cfg(all(test, unix))]
mod pinned_open_tests {
    use super::open_nofollow_pinned;
    use std::io::Read;

    #[test]
    fn opens_a_plain_file_and_refuses_a_link_at_the_leaf_or_in_a_parent() {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().canonicalize().unwrap();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("f.txt"), "outside").unwrap();
        std::fs::create_dir(base.join("a")).unwrap();
        std::fs::write(base.join("a/f.txt"), "inside").unwrap();
        let mut text = String::new();
        open_nofollow_pinned(&base.join("a/f.txt"))
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "inside");

        std::os::unix::fs::symlink(outside.path().join("f.txt"), base.join("leaf")).unwrap();
        assert!(open_nofollow_pinned(&base.join("leaf")).is_err());

        std::os::unix::fs::symlink(outside.path(), base.join("dir")).unwrap();
        assert!(open_nofollow_pinned(&base.join("dir/f.txt")).is_err());
    }
}

#[cfg(test)]
mod bounded_read_tests {
    use super::{read_bounded_nofollow, BoundedRead};

    #[test]
    fn reads_a_file_at_the_cap_and_refuses_one_byte_past_it() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, b"abcd").unwrap();
        assert_eq!(read_bounded_nofollow(&path, 4).unwrap(), b"abcd");
        assert!(matches!(
            read_bounded_nofollow(&path, 3),
            Err(BoundedRead::TooLarge)
        ));
    }

    #[test]
    fn refuses_directories_and_missing_files() {
        let dir = tempfile::tempdir().unwrap();
        assert!(matches!(
            read_bounded_nofollow(dir.path(), 10),
            Err(BoundedRead::NotRegular)
        ));
        assert!(matches!(
            read_bounded_nofollow(&dir.path().join("absent"), 10),
            Err(BoundedRead::Io(_))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn refuses_a_symlink_and_never_blocks_on_a_fifo() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target");
        std::fs::write(&target, b"secret").unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(matches!(
            read_bounded_nofollow(&link, 100),
            Err(BoundedRead::Io(_))
        ));

        let fifo = dir.path().join("fifo");
        let name = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
        // SAFETY: a valid NUL-terminated path and a plain mode.
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        // No writer is attached: a blocking open would hang this test forever.
        assert!(matches!(
            read_bounded_nofollow(&fifo, 100),
            Err(BoundedRead::NotRegular)
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::rename_noreplace;

    /// Group write is private exactly when the group verdict says so, other
    /// write never is, and a holder with no group or other write is decided
    /// without asking about its group at all.
    #[cfg(unix)]
    #[test]
    fn group_write_is_private_only_when_the_group_holds_this_user_alone() {
        use std::cell::Cell;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let base = tempfile::tempdir().unwrap();
        let holder = base.path().join("holder");
        let entry = holder.join("entry");
        std::fs::create_dir_all(&entry).unwrap();
        let decide = |mode: u32, alone: bool| {
            std::fs::set_permissions(&holder, std::fs::Permissions::from_mode(mode)).unwrap();
            let holder_meta = std::fs::metadata(&holder).unwrap();
            let entry_meta = std::fs::metadata(&entry).unwrap();
            let asked = Cell::new(None);
            let private =
                super::holder_keeps_entry_private_with(&holder_meta, &entry_meta, |gid| {
                    asked.set(Some(gid));
                    alone
                });
            (private, asked.get())
        };
        let gid = std::fs::metadata(&holder).unwrap().gid();

        assert_eq!(decide(0o775, true), (true, Some(gid)));
        assert_eq!(decide(0o770, true), (true, Some(gid)));
        assert_eq!(decide(0o775, false), (false, Some(gid)));
        assert_eq!(
            decide(0o777, true),
            (false, None),
            "other write is never private"
        );
        assert_eq!(decide(0o757, true), (false, None));
        assert_eq!(
            decide(0o755, false),
            (true, None),
            "no group lookup for a 755 holder"
        );
        assert_eq!(
            decide(0o1777, false),
            (true, None),
            "the sticky carve-out is unchanged"
        );
        std::fs::set_permissions(&holder, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// Off Linux the group-of-one rule cannot be proved, so it never applies.
    #[cfg(all(unix, not(target_os = "linux")))]
    #[test]
    fn the_group_of_one_rule_never_applies_off_linux() {
        use std::os::unix::fs::MetadataExt;
        let home = tempfile::tempdir().unwrap();
        let gid = std::fs::metadata(home.path()).unwrap().gid();
        assert!(!super::private_group::is_private(gid));
        // SAFETY: `getegid` reads this process's own credentials and cannot fail.
        assert!(!super::private_group::is_private(unsafe {
            libc::getegid()
        }));
    }

    /// The real lookup, where it runs: the root group has root as a member by
    /// its own primary group, so it is never this (non-root) user's alone.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_root_group_is_never_held_by_this_user_alone() {
        // SAFETY: `geteuid` reads this process's own credentials and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        assert!(!super::private_group::is_private(0));
    }

    #[cfg(windows)]
    #[test]
    fn windows_identity_survives_rename_and_distinguishes_replacements() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("directory");
        let moved = root.path().join("moved");
        std::fs::create_dir(&path).unwrap();
        let before = super::windows_file_identity(&super::pin_directory(&path).unwrap()).unwrap();
        std::fs::rename(&path, &moved).unwrap();
        assert_eq!(
            before,
            super::windows_file_identity(&super::pin_directory(&moved).unwrap()).unwrap()
        );
        std::fs::create_dir(&path).unwrap();
        assert_ne!(
            before,
            super::windows_file_identity(&super::pin_directory(&path).unwrap()).unwrap()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn ordinary_saves_preserve_linux_attributes_and_permissions() {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("file");
        std::fs::write(&path, b"old").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o640)).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let before = file.metadata().unwrap();
        let value = b"preserve this attribute";
        // SAFETY: live fixture fd, terminated key and exact byte length.
        assert_eq!(
            unsafe {
                libc::fsetxattr(
                    file.as_raw_fd(),
                    c"user.gitpulse-test".as_ptr(),
                    value.as_ptr().cast(),
                    value.len(),
                    0,
                )
            },
            0
        );
        crate::diff::write_regular_expecting(&path, crate::diff::Expect::Any, |_| {
            Ok(b"new".to_vec())
        })
        .unwrap();
        let saved = std::fs::File::open(&path).unwrap();
        let after = saved.metadata().unwrap();
        let mut actual = [0u8; 64];
        // SAFETY: live fixture fd, terminated key and writable bounded buffer.
        let count = unsafe {
            libc::fgetxattr(
                saved.as_raw_fd(),
                c"user.gitpulse-test".as_ptr(),
                actual.as_mut_ptr().cast(),
                actual.len(),
            )
        };
        assert_eq!(count, value.len() as isize);
        assert_eq!(&actual[..value.len()], value);
        assert_eq!(
            (before.uid(), before.gid(), before.mode() & 0o777),
            (after.uid(), after.gid(), after.mode() & 0o777)
        );
        assert_eq!(std::fs::read(path).unwrap(), b"new");
    }
    #[test]
    fn publication_preserves_existing_files_and_empty_directories() {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        let target = root.path().join("target");
        std::fs::write(&source, "new").unwrap();
        std::fs::write(&target, "old").unwrap();
        assert!(rename_noreplace(&source, &target).is_err());
        assert_eq!(std::fs::read_to_string(&target).unwrap(), "old");
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "new");
        std::fs::remove_file(&source).unwrap();
        std::fs::remove_file(&target).unwrap();
        std::fs::create_dir(&source).unwrap();
        std::fs::create_dir(&target).unwrap();
        assert!(rename_noreplace(&source, &target).is_err());
        assert!(source.is_dir() && target.is_dir());
        std::fs::remove_dir(&target).unwrap();
        rename_noreplace(&source, &target).unwrap();
        assert!(!source.exists() && target.is_dir());
    }
}

/// Opens (creating if absent, never truncating) a small per-user record that
/// several GitPulse processes share — the spawn budget, the host-load
/// snapshot and its writer lock — refusing one that is not a regular file
/// this user alone owns and can read.
///
/// A symlink planted at the path would otherwise redirect the writes; with
/// `O_NOFOLLOW` the open fails instead. The owner and mode are checked on the
/// opened descriptor, not the path, so nothing can be swapped in between.
pub(crate) fn open_private_record(path: &Path) -> Result<std::fs::File, String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("could not open {}: {e}", path.display()))?;
    verify_private_owner(&file, path)?;
    Ok(file)
}

/// Makes `dir` (and what is missing above it, each level `0700`) and leaves it
/// a real directory this user owns, mode `0700`.
///
/// The one owner of "a private per-user directory". The leaf is opened with
/// `O_NOFOLLOW | O_DIRECTORY` and inspected and tightened through that
/// descriptor, so a symlink planted there is refused rather than followed and
/// a directory another user made is refused rather than adopted. A loose mode
/// left by an older build, or by an umask, is repaired (the error is
/// propagated, never discarded). Ancestors that already exist are not touched.
pub(crate) fn ensure_private_dir(dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)
            .map_err(|e| format!("could not create {}: {e}", dir.display()))?;
        let handle = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_DIRECTORY | libc::O_CLOEXEC)
            .open(dir)
            .map_err(|e| {
                format!(
                    "{} is not a plain directory (a symlink is refused): {e}",
                    dir.display()
                )
            })?;
        let meta = handle
            .metadata()
            .map_err(|e| format!("could not inspect {}: {e}", dir.display()))?;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        if meta.uid() != me {
            return Err(format!(
                "{} is owned by uid {}, not this user (uid {me})",
                dir.display(),
                meta.uid()
            ));
        }
        if meta.mode() & 0o777 != 0o700 {
            handle
                .set_permissions(std::fs::Permissions::from_mode(0o700))
                .map_err(|e| format!("could not make {} private: {e}", dir.display()))?;
        }
        Ok(())
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))
    }
}

/// Creates `path` empty with mode `0600` when it is absent, and tightens one
/// that exists, so a SQLite database opened next (and the `-wal` / `-shm`
/// files SQLite derives from its mode) is never born with the umask's mode.
/// Never truncates, never follows a symlink at `path`, refuses anything that
/// is not a regular file this user owns.
pub(crate) fn precreate_private_file(path: &Path) -> Result<(), String> {
    let mut options = std::fs::OpenOptions::new();
    options.append(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(path)
        .map_err(|e| format!("could not create {}: {e}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = file
            .metadata()
            .map_err(|e| format!("could not inspect {}: {e}", path.display()))?;
        // SAFETY: geteuid has no preconditions and cannot fail.
        let me = unsafe { libc::geteuid() };
        if !meta.is_file() || meta.uid() != me {
            return Err(format!(
                "{} is not a regular file owned by this user",
                path.display()
            ));
        }
        if meta.mode() & 0o777 != 0o600 {
            file.set_permissions(std::fs::Permissions::from_mode(0o600))
                .map_err(|e| format!("could not make {} private: {e}", path.display()))?;
        }
    }
    drop(file);
    Ok(())
}

/// Opens an existing record [`open_private_record`] wrote, read-only, with the
/// same refusals. `Ok(None)` when there is no record at `path`: a reader must
/// never be what creates the file a writer is supposed to own.
pub(crate) fn open_private_record_readonly(path: &Path) -> Result<Option<std::fs::File>, String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("could not open {}: {error}", path.display())),
    };
    verify_private_owner(&file, path)?;
    Ok(Some(file))
}

#[cfg(unix)]
fn verify_private_owner(file: &std::fs::File, path: &Path) -> Result<(), String> {
    use std::os::unix::fs::MetadataExt;
    let meta = file
        .metadata()
        .map_err(|e| format!("could not inspect {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    if meta.uid() != me {
        return Err(format!(
            "{} is owned by uid {}, not this user (uid {me})",
            path.display(),
            meta.uid()
        ));
    }
    if meta.mode() & 0o077 != 0 {
        return Err(format!(
            "{} is accessible to other users (mode {:o})",
            path.display(),
            meta.mode() & 0o777
        ));
    }
    Ok(())
}

/// The per-user `APPDATA` directory is already private to its owner.
#[cfg(not(unix))]
fn verify_private_owner(file: &std::fs::File, path: &Path) -> Result<(), String> {
    let meta = file
        .metadata()
        .map_err(|e| format!("could not inspect {}: {e}", path.display()))?;
    if meta.is_file() {
        Ok(())
    } else {
        Err(format!("{} is not a regular file", path.display()))
    }
}
