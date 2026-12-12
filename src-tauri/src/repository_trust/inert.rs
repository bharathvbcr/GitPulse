//! Inert admission: a repository whose own Git setup names no program to run.
//!
//! Git runs code a repository names: a hook in `.git/hooks`, a `core.fsmonitor`
//! or `core.hooksPath` or `alias` or `filter` or `credential.helper` in its
//! config, an `ext::` remote URL, a submodule's own configuration. A repository
//! with none of those cannot make Git run anything, so reading it needs no
//! decision from a person. This module answers that one question about the
//! repository's *own* files, with no Git process: Git is what is being kept from
//! running code, so it cannot be what decides.
//!
//! The test, all of it, every time (nothing is cached; a config that changes
//! between two admissions changes the next answer):
//!
//! * the common directory is a real directory owned by this user and writable
//!   by no one else (group write only for a group this user alone can be in,
//!   `fs_entry::writable_by_this_user_only`); so are `<common>/hooks`,
//!   `<common>/worktrees` and each entry in it;
//! * `<common>/config` is a regular file (never a symlink) owned by this user,
//!   under the same write rule, under [`MAX_CONFIG_BYTES`], parseable, with no
//!   `include` or `includeIf` and nothing outside [`allowed`] (a remote URL must
//!   be a shape Git speaks itself, and a branch's remote a plain name);
//! * no `config.worktree` exists in the common directory or in any
//!   `<common>/worktrees/<name>/`. Any such file at all is not inert, which is
//!   simpler than reading it and fails closed;
//! * `<common>/hooks` is absent, or a real directory of regular files that all
//!   end in `.sample`;
//! * `<common>/modules` does not exist;
//! * the working tree has no `.gitmodules`, and its index holds no gitlink (an
//!   embedded repository or submodule) and is in a shape this can read
//!   ([`assess_repository`]). Git reads a nested repository's own configuration
//!   and runs what it names during an ordinary `status`, so the outer
//!   repository being plain proves nothing about it.
//!
//! Anything this cannot read, bound or understand is "not inert", never inert.
//!
//! # What inert admission is not
//!
//! It admits Git and Waylode's own read tools. It never unlocks a script run, an
//! install, an agent or a terminal: those need a person (`repository_trust`).
//!
//! # Security impact
//!
//! This widens who can run Git in a repository without asking, but only against
//! a configuration that names no program. A process of the same user could
//! already write the trust store, so this is not a boundary against it.

use std::fs;
use std::path::Path;

/// Largest config file this reads. A larger one is not inert: it is either
/// something other than a Git config or something this will not parse.
pub(crate) const MAX_CONFIG_BYTES: u64 = 128 * 1024;
/// How many `<common>/worktrees/*` entries are examined for a `config.worktree`.
/// More than this fails closed rather than answering about a sample.
const MAX_WORKTREE_ENTRIES: usize = 4096;
/// How many `<common>/hooks` entries are examined.
const MAX_HOOK_ENTRIES: usize = 512;

/// Why a repository is not inert. Only ever shown to a person, never matched on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NotInert(pub(crate) String);

impl std::fmt::Display for NotInert {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

fn no<T>(reason: impl Into<String>) -> Result<T, NotInert> {
    Err(NotInert(reason.into()))
}

/// Whether the repository whose common Git directory is `common` runs nothing
/// of its own, and if not, why not.
#[cfg(unix)]
pub(crate) fn assess(common: &Path) -> Result<(), NotInert> {
    assess_with(
        common,
        unsafe_effective_uid(),
        &crate::fs_entry::user_private_group,
    )
}

/// [`assess`] for the repository that `checkout` (with its own Git directory
/// `git_dir`) belongs to: the common directory's test, then the two things only
/// the working tree and its index can show, a submodule or an embedded
/// repository. Git reads such a nested repository's own configuration and runs
/// what it names (a clean filter, say) as part of an ordinary `status` or
/// `diff`, so the top-level `config` being plain says nothing about it.
///
/// Fails closed: an index that cannot be read, is too large, is split or sparse
/// (so a gitlink could be out of sight), or holds a gitlink at all, is not
/// inert. A repository whose submodules matter takes a person's approval.
pub(crate) fn assess_repository(
    common: &Path,
    git_dir: &Path,
    checkout: &Path,
) -> Result<(), NotInert> {
    assess(common)?;
    embedded(common, git_dir, checkout)
}

fn embedded(common: &Path, git_dir: &Path, checkout: &Path) -> Result<(), NotInert> {
    // No early return for `checkout == common`: a real bare repository has no
    // index (which `index_shape_supported` answers true for) and no
    // `.gitmodules`, while a directory laid out like one but holding an index
    // with a gitlink must not skip the check on the strength of its layout.
    if exists(&checkout.join(".gitmodules"))? {
        return no("the repository has a .gitmodules file (submodules)");
    }
    if !crate::storage::repo_tuning::index_file::index_shape_supported(git_dir, common) {
        return no(
            "the repository's index holds a submodule or embedded repository, or is in a shape \
             this cannot read",
        );
    }
    Ok(())
}

/// [`assess`] with the effective user and the group verdict stated, so every
/// refusal below is testable on a host whose users and groups cannot be
/// arranged (and as root, where ownership is not what a test means it to be).
#[cfg(unix)]
pub(crate) fn assess_with(
    common: &Path,
    euid: u32,
    group_holds_only_this_user: &dyn Fn(u32) -> bool,
) -> Result<(), NotInert> {
    use std::os::unix::fs::MetadataExt;
    let owned_and_private =
        |_path: &Path, meta: &fs::Metadata, what: &str| -> Result<(), NotInert> {
            if meta.uid() != euid {
                return no(format!("{what} is not owned by this user"));
            }
            if meta.mode() & 0o002 != 0 {
                return no(format!("{what} is writable by every user"));
            }
            if !crate::fs_entry::writable_by_this_user_only_with(meta, group_holds_only_this_user) {
                return no(format!(
                    "{what} is writable by a group other users can be in"
                ));
            }
            Ok(())
        };
    assess_with_ownership(common, &owned_and_private)
}

/// Platform-neutral repository tree, worktree, hook, and config checks.
/// Platform-specific ownership and write-exclusivity verification is injected
/// via `owned_and_private`.
fn assess_with_ownership(
    common: &Path,
    owned_and_private: &dyn Fn(&Path, &fs::Metadata, &str) -> Result<(), NotInert>,
) -> Result<(), NotInert> {
    let meta = match fs::symlink_metadata(common) {
        Ok(meta) if meta.is_dir() && !is_reparse_or_symlink(&meta) => meta,
        Ok(_) => return no("the Git directory is not a directory"),
        Err(error) => return no(format!("cannot inspect the Git directory: {error}")),
    };
    owned_and_private(common, &meta, "the Git directory")?;

    // `config.worktree` anywhere, then the registry of linked worktrees.
    if exists(&common.join("config.worktree"))? {
        return no("the repository has a config.worktree file");
    }
    let registry = common.join("worktrees");
    match fs::symlink_metadata(&registry) {
        Ok(meta) if meta.is_dir() && !is_reparse_or_symlink(&meta) => {
            owned_and_private(&registry, &meta, "the worktrees directory")?
        }
        Ok(_) => return no("worktrees is not a plain directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return no(format!("cannot inspect worktrees: {error}")),
    }
    match fs::read_dir(&registry) {
        Ok(entries) => {
            for (seen, entry) in entries.enumerate() {
                if seen >= MAX_WORKTREE_ENTRIES {
                    return no("the repository has too many worktree entries to examine");
                }
                let entry = entry.map_err(|e| NotInert(format!("cannot list worktrees: {e}")))?;
                let entry_path = entry.path();
                let entry_meta = fs::symlink_metadata(&entry_path)
                    .map_err(|e| NotInert(format!("cannot inspect a worktree entry: {e}")))?;
                if !entry_meta.is_dir() || is_reparse_or_symlink(&entry_meta) {
                    return no("a worktree registry entry is not a plain directory");
                }
                owned_and_private(&entry_path, &entry_meta, "a worktree registry entry")?;
                if exists(&entry_path.join("config.worktree"))? {
                    return no("a linked worktree has a config.worktree file");
                }
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return no(format!("cannot list worktrees: {error}")),
    }

    if exists(&common.join("modules"))? {
        return no("the repository has submodules (a modules directory)");
    }

    hooks(common, owned_and_private)?;

    // The config last: it is the one that needs reading.
    let path = common.join("config");
    match fs::symlink_metadata(&path) {
        Ok(meta) if is_reparse_or_symlink(&meta) => return no("config is a symlink"),
        Ok(meta) if !meta.is_file() => return no("config is not a regular file"),
        Ok(meta) => {
            owned_and_private(&path, &meta, "config")?;
            if meta.len() > MAX_CONFIG_BYTES {
                return no(format!("config is larger than {MAX_CONFIG_BYTES} bytes"));
            }
        }
        // No config file configures nothing.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return no(format!("cannot inspect config: {error}")),
    }
    let text = super::bounded_text(&path, MAX_CONFIG_BYTES)
        .map_err(|e| NotInert(format!("cannot read config: {}", e.message())))?;
    assess_config(&text)
}

fn is_reparse_or_symlink(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0000_0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Win32 access mask bits that grant write, delete, or ACL/ownership mutation.
#[cfg(any(windows, test))]
const WINDOWS_WRITE_ACCESS_MASK: u32 = 0x0000_0002 // FILE_WRITE_DATA
    | 0x0000_0004 // FILE_APPEND_DATA
    | 0x0000_0010 // FILE_WRITE_EA
    | 0x0000_0040 // FILE_DELETE_CHILD
    | 0x0000_0100 // FILE_WRITE_ATTRIBUTES
    | 0x0001_0000 // DELETE
    | 0x0004_0000 // WRITE_DAC
    | 0x0008_0000 // WRITE_OWNER
    | 0x4000_0000 // GENERIC_WRITE
    | 0x1000_0000; // GENERIC_ALL

#[cfg(any(windows, test))]
const WINDOWS_FILE_PERSISTENT_ACLS: u32 = 0x0000_0008;

#[cfg(any(windows, test))]
fn windows_access_mask_grants_write(mask: u32) -> bool {
    mask & WINDOWS_WRITE_ACCESS_MASK != 0
}

#[cfg(any(windows, test))]
fn is_windows_unc_path(path: &Path) -> bool {
    let raw = path.to_string_lossy();
    raw.starts_with(r"\\?\UNC\")
        || raw.starts_with(r"\\?\unc\")
        || (raw.starts_with(r"\\") && !raw.starts_with(r"\\?\"))
        || raw.starts_with("//")
}

#[cfg(any(windows, test))]
fn is_ntfs_volume_with_acls(fs_name: &str, fs_flags: u32) -> bool {
    fs_name.eq_ignore_ascii_case("NTFS") && (fs_flags & WINDOWS_FILE_PERSISTENT_ACLS != 0)
}

#[cfg(windows)]
pub(crate) fn assess(common: &Path) -> Result<(), NotInert> {
    windows_ntfs::verify_ntfs_volume(common)?;
    let user_sid = windows_ntfs::current_user_sid()?;
    let privileged_sids = windows_ntfs::allowed_system_sids()?;
    let owned_and_private =
        |path: &Path, _meta: &fs::Metadata, what: &str| -> Result<(), NotInert> {
            windows_ntfs::verify_owner_and_dacl(path, what, &user_sid, &privileged_sids)
        };
    assess_with_ownership(common, &owned_and_private)
}

#[cfg(windows)]
mod windows_ntfs {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS, HANDLE, HLOCAL};
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        AclSizeInformation, CreateWellKnownSid, EqualSid, GetAce, GetAclInformation,
        GetTokenInformation, IsValidSid, TokenUser, WinBuiltinAdministratorsSid,
        WinCreatorOwnerSid, WinLocalSystemSid, ACCESS_ALLOWED_ACE, ACE_HEADER, ACL,
        ACL_SIZE_INFORMATION, DACL_SECURITY_INFORMATION, OWNER_SECURITY_INFORMATION,
        PSECURITY_DESCRIPTOR, PSID, SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetDriveTypeW, GetVolumeInformationW, GetVolumePathNameW,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    // Standard Win32 ACE_HEADER::AceType values from <winnt.h>.
    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0x00;
    const ACCESS_DENIED_ACE_TYPE: u8 = 0x01;
    const DRIVE_UNKNOWN: u32 = 0;
    const DRIVE_NO_ROOT_DIR: u32 = 1;
    const DRIVE_REMOTE: u32 = 4;

    struct HandleGuard(HANDLE);
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: handle was opened by OpenProcessToken and is owned by this guard.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct LocalMemGuard(HLOCAL);
    impl Drop for LocalMemGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: pointer was allocated by GetNamedSecurityInfoW and must be freed via LocalFree.
                unsafe {
                    LocalFree(self.0);
                }
            }
        }
    }

    fn to_wide_nul(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    pub(super) fn verify_ntfs_volume(path: &Path) -> Result<(), NotInert> {
        if is_windows_unc_path(path) {
            return no("the repository is on a network share (UNC path)");
        }
        let canonical = fs::canonicalize(path)
            .map_err(|e| NotInert(format!("cannot resolve repository volume: {e}")))?;
        if is_windows_unc_path(&canonical) {
            return no("the repository resolves to a network share");
        }
        let wide_path = to_wide_nul(&canonical);
        let mut volume_root = vec![0u16; wide_path.len().max(260) + 1];
        // SAFETY: wide_path is NUL-terminated and volume_root has capacity volume_root.len().
        let got_root = unsafe {
            GetVolumePathNameW(
                wide_path.as_ptr(),
                volume_root.as_mut_ptr(),
                volume_root.len() as u32,
            )
        };
        if got_root == 0 {
            return no("cannot determine the repository's volume root");
        }
        // SAFETY: volume_root is NUL-terminated by GetVolumePathNameW.
        let drive_type = unsafe { GetDriveTypeW(volume_root.as_ptr()) };
        if matches!(drive_type, DRIVE_UNKNOWN | DRIVE_NO_ROOT_DIR | DRIVE_REMOTE) {
            return no("the repository is on an unsupported or network drive");
        }
        let mut fs_name = [0u16; 64];
        let mut fs_flags: u32 = 0;
        // SAFETY: volume_root is NUL-terminated; fs_name and fs_flags are valid out buffers.
        let ok = unsafe {
            GetVolumeInformationW(
                volume_root.as_ptr(),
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
            return no("cannot read filesystem information for the repository volume");
        }
        let nul_pos = fs_name
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(fs_name.len());
        let name = String::from_utf16_lossy(&fs_name[..nul_pos]);
        if !is_ntfs_volume_with_acls(&name, fs_flags) {
            return no(format!(
                "the repository volume filesystem ({name}) does not enforce NTFS ACLs"
            ));
        }
        Ok(())
    }

    pub(super) fn current_user_sid() -> Result<Vec<u8>, NotInert> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: GetCurrentProcess() returns a pseudo-handle valid for OpenProcessToken.
        let opened = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        if opened == 0 || token.is_null() {
            return no("cannot open current process token to verify ownership");
        }
        let _guard = HandleGuard(token);

        let mut needed: u32 = 0;
        // SAFETY: querying required buffer size with null buffer.
        unsafe {
            GetTokenInformation(token, TokenUser, std::ptr::null_mut(), 0, &mut needed);
        }
        if needed == 0 {
            return no("cannot query current user SID size");
        }
        let mut buf = vec![0u8; needed as usize];
        // SAFETY: buf has at least `needed` bytes and TokenUser writes TOKEN_USER + SID into it.
        let ok = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr() as *mut c_void,
                needed,
                &mut needed,
            )
        };
        if ok == 0 {
            return no("cannot read current user SID from process token");
        }
        // SAFETY: TOKEN_USER sits at the start of buf; User.Sid points inside buf.
        let sid_ptr = unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid };
        if sid_ptr.is_null() || unsafe { IsValidSid(sid_ptr) } == 0 {
            return no("current process user SID is invalid");
        }
        Ok(buf)
    }

    fn sid_from_token_buf(buf: &[u8]) -> PSID {
        // SAFETY: buf was populated by GetTokenInformation(TokenUser).
        unsafe { (*(buf.as_ptr() as *const TOKEN_USER)).User.Sid }
    }

    pub(super) fn allowed_system_sids() -> Result<Vec<Vec<u8>>, NotInert> {
        let mut out = Vec::with_capacity(3);
        for well_known in [
            WinLocalSystemSid,
            WinBuiltinAdministratorsSid,
            WinCreatorOwnerSid,
        ] {
            let mut size = SECURITY_MAX_SID_SIZE;
            let mut sid = vec![0u8; size as usize];
            // SAFETY: sid has capacity SECURITY_MAX_SID_SIZE.
            let ok = unsafe {
                CreateWellKnownSid(
                    well_known,
                    std::ptr::null_mut(),
                    sid.as_mut_ptr() as PSID,
                    &mut size,
                )
            };
            if ok == 0 {
                return no("cannot construct well-known Windows security identifiers");
            }
            sid.truncate(size as usize);
            out.push(sid);
        }
        Ok(out)
    }

    pub(super) fn verify_owner_and_dacl(
        path: &Path,
        what: &str,
        user_token_buf: &[u8],
        privileged_sids: &[Vec<u8>],
    ) -> Result<(), NotInert> {
        let wide = to_wide_nul(path);
        let mut owner_sid: PSID = std::ptr::null_mut();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();

        // SAFETY: wide is NUL-terminated; out pointers are valid and sd is freed via LocalMemGuard.
        let status = unsafe {
            GetNamedSecurityInfoW(
                wide.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner_sid,
                std::ptr::null_mut(),
                &mut dacl,
                std::ptr::null_mut(),
                &mut sd,
            )
        };
        let _sd_guard = LocalMemGuard(sd as HLOCAL);
        if status != ERROR_SUCCESS {
            return no(format!(
                "cannot read NTFS security descriptor for {what} (error {status})"
            ));
        }
        let user_sid = sid_from_token_buf(user_token_buf);
        // SAFETY: owner_sid and user_sid are valid SIDs for the duration of _sd_guard and user_token_buf.
        if owner_sid.is_null()
            || unsafe { IsValidSid(owner_sid) } == 0
            || unsafe { EqualSid(owner_sid, user_sid) } == 0
        {
            return no(format!("{what} is not owned by this user"));
        }
        // A NULL DACL grants Everyone full control: fail closed.
        if dacl.is_null() {
            return no(format!("{what} has no NTFS DACL (world-writable)"));
        }

        let mut acl_info = ACL_SIZE_INFORMATION {
            AceCount: 0,
            AclBytesInUse: 0,
            AclBytesFree: 0,
        };
        // SAFETY: dacl is non-null and valid for _sd_guard; acl_info matches AclSizeInformation.
        let got_info = unsafe {
            GetAclInformation(
                dacl,
                (&mut acl_info as *mut ACL_SIZE_INFORMATION).cast::<c_void>(),
                std::mem::size_of::<ACL_SIZE_INFORMATION>() as u32,
                AclSizeInformation,
            )
        };
        if got_info == 0 {
            return no(format!("cannot inspect NTFS DACL for {what}"));
        }

        for idx in 0..acl_info.AceCount {
            let mut ace_ptr: *mut c_void = std::ptr::null_mut();
            // SAFETY: idx < acl_info.AceCount and dacl is valid.
            if unsafe { GetAce(dacl, idx, &mut ace_ptr) } == 0 || ace_ptr.is_null() {
                return no(format!("cannot read NTFS ACE #{idx} for {what}"));
            }
            // SAFETY: every ACE begins with ACE_HEADER.
            let header = unsafe { &*(ace_ptr as *const ACE_HEADER) };
            match header.AceType {
                ACCESS_DENIED_ACE_TYPE => continue,
                ACCESS_ALLOWED_ACE_TYPE => {
                    // SAFETY: AceType == ACCESS_ALLOWED_ACE_TYPE; SidStart begins the inline SID.
                    let ace = unsafe { &*(ace_ptr as *const ACCESS_ALLOWED_ACE) };
                    if !windows_access_mask_grants_write(ace.Mask) {
                        continue;
                    }
                    let ace_sid = std::ptr::addr_of!(ace.SidStart) as PSID;
                    // SAFETY: ace_sid points to the SID embedded in the valid ACE.
                    let allowed_writer = unsafe {
                        IsValidSid(ace_sid) != 0
                            && (EqualSid(ace_sid, user_sid) != 0
                                || privileged_sids
                                    .iter()
                                    .any(|sys| EqualSid(ace_sid, sys.as_ptr() as PSID) != 0))
                    };
                    if !allowed_writer {
                        return no(format!("{what} is writable by another user or group"));
                    }
                }
                _ => {
                    // Unrecognized/object ACE types fail closed so exotic allow rules cannot slip past.
                    return no(format!("{what} has an unsupported NTFS ACL entry"));
                }
            }
        }
        Ok(())
    }
}

#[cfg(all(not(unix), not(windows)))]
pub(crate) fn assess(_common: &Path) -> Result<(), NotInert> {
    // Ownership and mode are what make a config this user's own, and this build
    // has no way to read them, so nothing here is inert.
    no("inert admission is not available on this platform")
}

#[cfg(unix)]
fn unsafe_effective_uid() -> u32 {
    // SAFETY: `geteuid` takes no arguments and cannot fail.
    unsafe { libc::geteuid() }
}

/// Whether `path` exists at all, a symlink (even a dangling one) included.
fn exists(path: &Path) -> Result<bool, NotInert> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => no(format!("cannot inspect {}: {error}", path.display())),
    }
}

fn hooks(
    common: &Path,
    owned_and_private: &dyn Fn(&Path, &fs::Metadata, &str) -> Result<(), NotInert>,
) -> Result<(), NotInert> {
    let dir = common.join("hooks");
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.is_dir() && !is_reparse_or_symlink(&meta) => {
            owned_and_private(&dir, &meta, "the hooks directory")?
        }
        Ok(_) => return no("hooks is not a plain directory"),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return no(format!("cannot inspect hooks: {error}")),
    }
    let entries = fs::read_dir(&dir).map_err(|e| NotInert(format!("cannot list hooks: {e}")))?;
    for (seen, entry) in entries.enumerate() {
        if seen >= MAX_HOOK_ENTRIES {
            return no("the hooks directory has too many entries to examine");
        }
        let entry = entry.map_err(|e| NotInert(format!("cannot list hooks: {e}")))?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let meta = fs::symlink_metadata(entry.path())
            .map_err(|e| NotInert(format!("cannot inspect hook {name}: {e}")))?;
        if !meta.is_file() || is_reparse_or_symlink(&meta) || !name.ends_with(".sample") {
            return no(format!("hooks/{name} is a hook, not a .sample file"));
        }
    }
    Ok(())
}

/// One `key = value` the config sets, as this module read it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Setting {
    /// Lower-cased.
    pub(crate) section: String,
    pub(crate) subsection: Option<String>,
    /// Lower-cased.
    pub(crate) key: String,
    /// `None` for a bare `key`, which is the boolean true.
    pub(crate) value: Option<String>,
}

/// The config text of one repository, judged by [`allowed`]. Split from
/// [`assess`] so every adversarial spelling is testable without a filesystem.
/// Every occurrence of every key is judged, not the last one: Git sees them all.
pub(crate) fn assess_config(text: &str) -> Result<(), NotInert> {
    for setting in settings(text)? {
        allowed(
            &setting.section,
            setting.subsection.as_deref(),
            &setting.key,
            setting.value.as_deref(),
        )?;
    }
    Ok(())
}

/// Every setting in `text`, in file order, with no include followed (an
/// `include` section is refused outright: nothing here reads another file).
pub(crate) fn settings(text: &str) -> Result<Vec<Setting>, NotInert> {
    use gix::config::parse::{EventRef, Events};
    let events = Events::from_bytes(text.as_bytes(), None)
        .map_err(|e| NotInert(format!("config does not parse: {e}")))?;
    // Anything before the first section header may only be comments and blanks.
    for event in events.iter() {
        match event {
            EventRef::SectionHeader { .. } => break,
            EventRef::SectionValueName(_) | EventRef::Value(_) | EventRef::KeyValueSeparator => {
                return no("config has a setting outside any section");
            }
            _ => {}
        }
    }
    let mut out = Vec::new();
    for (count, section) in events.sections().enumerate() {
        if count >= 4096 {
            return no("config has too many sections to examine");
        }
        let EventRef::SectionHeader {
            name,
            separator: _,
            subsection_name,
        } = section.header()
        else {
            return no("config section header is malformed");
        };
        let name = String::from_utf8_lossy(name).to_ascii_lowercase();
        let subsection = subsection_name.map(|s| String::from_utf8_lossy(s).into_owned());
        if matches!(name.as_str(), "include" | "includeif") {
            return no(format!("config has an [{name}] section"));
        }
        let mut pending: Option<Pending> = None;
        let finish = |pending: Option<Pending>, out: &mut Vec<Setting>| -> Result<(), NotInert> {
            let Some(pending) = pending else {
                return Ok(());
            };
            let value = if pending.separated {
                match unquote(&pending.raw) {
                    Some(value) => Some(value),
                    None => {
                        return no(format!(
                            "{name}.{} has a value this cannot read safely",
                            pending.key
                        ))
                    }
                }
            } else {
                None
            };
            out.push(Setting {
                section: name.clone(),
                subsection: subsection.clone(),
                key: pending.key.to_ascii_lowercase(),
                value,
            });
            Ok(())
        };
        for event in section.body() {
            match event {
                EventRef::SectionValueName(key) => {
                    finish(pending.take(), &mut out)?;
                    pending = Some(Pending {
                        key: key.to_string(),
                        separated: false,
                        continued: false,
                        raw: String::new(),
                    });
                }
                EventRef::KeyValueSeparator => {
                    if let Some(p) = pending.as_mut() {
                        p.separated = true;
                    }
                }
                EventRef::Value(v) | EventRef::ValueDone(v) => {
                    if let Some(p) = pending.as_mut() {
                        p.raw.push_str(&v.to_string());
                        p.continued = false;
                    }
                }
                // A backslash at the end of a line: the value goes on, and the
                // line break that follows belongs to it, not to the setting.
                EventRef::ValueNotDone(v) => {
                    if let Some(p) = pending.as_mut() {
                        p.raw.push_str(&v.to_string());
                        p.continued = true;
                    }
                }
                EventRef::Newline(_) => {
                    if !pending.as_ref().is_some_and(|p| p.continued) {
                        finish(pending.take(), &mut out)?;
                    }
                }
                EventRef::Comment { .. }
                | EventRef::Whitespace(_)
                | EventRef::SectionHeader { .. } => {}
            }
        }
        if pending.as_ref().is_some_and(|p| p.continued) {
            return no("config ends in the middle of a continued value");
        }
        finish(pending.take(), &mut out)?;
    }
    Ok(out)
}

/// What `core.bare` is for the repository whose `config` reads `text`, when the
/// text alone decides it; `None` whenever Git could answer differently from what
/// this read, so the caller asks Git instead of guessing.
///
/// Reads through [`settings`], so it inherits every refusal that has: an
/// `[include]` or `[includeIf]` section (another file could set the key), a
/// config that does not parse, a value it cannot read. `extensions.worktreeConfig`
/// is refused too, because `config.worktree` is read after this file and can set
/// `core.bare` again, and so is `core.worktree`, which changes what Git calls a
/// work tree and so what it answers for bare-ness. Every occurrence of the key is read and the last wins, as in
/// Git; a bare `bare` key is true. An absent key is `Some(false)`: a repository
/// whose config does not say it is bare is not.
pub(crate) fn core_bare(text: &str) -> Option<bool> {
    let settings = settings(text).ok()?;
    let own = |setting: &&Setting, section: &str, key: &str| {
        setting.section == section && setting.subsection.is_none() && setting.key == key
    };
    if settings.iter().any(|setting| {
        own(&setting, "extensions", "worktreeconfig") || own(&setting, "core", "worktree")
    }) {
        return None;
    }
    let mut bare = false;
    for setting in settings.iter().filter(|s| own(s, "core", "bare")) {
        bare = match setting.value.as_deref() {
            None => true,
            Some(value) => git_bool(value)?,
        };
    }
    Some(bare)
}

/// A config boolean as Git reads one: `true`/`yes`/`on`, `false`/`no`/`off` and
/// the empty string, or an integer (zero is false). Anything else is `None`
/// rather than a guess, so the caller falls back to Git.
fn git_bool(value: &str) -> Option<bool> {
    let value = value.trim();
    match value.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Some(true),
        "false" | "no" | "off" | "" => Some(false),
        other => other.parse::<i64>().ok().map(|n| n != 0),
    }
}

/// One `key = value` line as the events delivered it.
struct Pending {
    key: String,
    separated: bool,
    /// The last value part ended in a backslash, so the value is not finished.
    continued: bool,
    raw: String,
}

/// A config value as Git reads it: quotes grouping, the five escapes, and a
/// comment starting outside a quote ending the value. `None` for anything else
/// (an unknown escape, an unclosed quote), which makes the key not inert.
pub(crate) fn unquote(raw: &str) -> Option<String> {
    let mut out = String::new();
    // Where the value ends if nothing else follows: unquoted whitespace at the
    // end is not part of it, quoted whitespace is.
    let mut keep = 0;
    let mut quoted = false;
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                match chars.next()? {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'b' => out.push('\u{8}'),
                    '\\' => out.push('\\'),
                    '"' => out.push('"'),
                    _ => return None,
                }
                keep = out.len();
            }
            '"' => {
                quoted = !quoted;
                keep = out.len();
            }
            '#' | ';' if !quoted => break,
            c if c.is_whitespace() && !quoted => {
                // Leading whitespace is dropped; the rest is kept until it is
                // known to be trailing.
                if !out.is_empty() {
                    out.push(c);
                }
            }
            c => {
                out.push(c);
                keep = out.len();
            }
        }
    }
    if quoted {
        return None;
    }
    out.truncate(keep);
    Some(out)
}

/// How a remote URL reads to Git.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum UrlShape {
    /// A scheme Git speaks itself, an scp-like `host:path`, or a path.
    Plain,
    /// `<name>::<address>`: Git runs `git-remote-<name>` (`ext` and `fd` run
    /// whatever the address says).
    Helper,
    /// Anything else this will not guess at: an option-shaped value, control
    /// characters, a `scheme://` Git has no built-in handler for (so it, too,
    /// would be a helper program).
    Unknown,
}

/// The shape of a URL, as an allowlist rather than a list of known-bad schemes.
/// Not unix-only: `validate_clone_url` asks it on every platform.
pub(crate) fn url_shape(raw: &str) -> UrlShape {
    let v = raw.trim();
    if v.is_empty() || v.starts_with('-') || v.chars().any(char::is_control) {
        return UrlShape::Unknown;
    }
    let lower = v.to_ascii_lowercase();
    // Git's own test for a remote helper: a run of scheme characters, then `::`.
    let scheme_len = lower
        .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
        .unwrap_or(lower.len());
    if lower[scheme_len..].starts_with("::") {
        return UrlShape::Helper;
    }
    if let Some(at) = lower.find("://") {
        let scheme = &lower[..at];
        // `scheme://` with a name Git does not speak itself runs
        // `git-remote-<scheme>`.
        return if matches!(
            scheme,
            "https" | "http" | "ssh" | "git" | "file" | "ftp" | "ftps" | "git+ssh" | "ssh+git"
        ) {
            UrlShape::Plain
        } else {
            UrlShape::Unknown
        };
    }
    UrlShape::Plain
}

/// A remote's name as Git means a name: no scheme, no `::`, no option shape.
pub(crate) fn plain_nick(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('-')
        && !name.contains("::")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '/' | '@' | '+'))
}

/// The allowlist: whether `section.[subsection.]key = value` names no program.
/// `value` is `None` for a bare `key` (boolean true). Section and key compare
/// case-insensitively; a subsection is case-sensitive and, where one is
/// allowed, any name.
pub(crate) fn allowed(
    section: &str,
    subsection: Option<&str>,
    key: &str,
    value: Option<&str>,
) -> Result<(), NotInert> {
    let section = section.to_ascii_lowercase();
    let key = key.to_ascii_lowercase();
    let fail = || {
        let shown = match subsection {
            Some(sub) => format!("{section}.{sub}.{key}"),
            None => format!("{section}.{key}"),
        };
        no(format!(
            "config sets {shown}, which is not on the inert allowlist"
        ))
    };
    let transport = |value: Option<&str>| -> Result<(), NotInert> {
        match value {
            Some(v) => match url_shape(v) {
                UrlShape::Plain => Ok(()),
                UrlShape::Helper => {
                    no(format!("{section}.{key} names a command-running transport"))
                }
                UrlShape::Unknown => no(format!(
                    "{section}.{key} has a URL shape this cannot vouch for"
                )),
            },
            None => no(format!("{section}.{key} has no value")),
        }
    };
    match (section.as_str(), subsection) {
        ("core", None) => match key.as_str() {
            "repositoryformatversion"
            | "filemode"
            | "bare"
            | "logallrefupdates"
            | "ignorecase"
            | "precomposeunicode"
            | "symlinks"
            | "autocrlf"
            | "safecrlf"
            | "eol"
            | "untrackedcache"
            | "checkstat"
            | "trustctime"
            | "sparsecheckout"
            | "sparsecheckoutcone"
            | "commitgraph"
            | "multipackindex" => Ok(()),
            // Git's built-in daemon, never a path or a program: anything that is
            // not a plain boolean word is read by Git as the program to run.
            "fsmonitor" => match value.map(str::to_ascii_lowercase).as_deref() {
                None | Some("true" | "false" | "yes" | "no" | "on" | "off") => Ok(()),
                Some(_) => no("the fsmonitor setting names a program, not a boolean"),
            },
            _ => fail(),
        },
        ("user", None) if matches!(key.as_str(), "name" | "email") => Ok(()),
        ("extensions", None)
            if matches!(
                key.as_str(),
                "objectformat" | "worktreeconfig" | "refstorage" | "preciousobjects" | "noop"
            ) =>
        {
            Ok(())
        }
        ("pull", None) if matches!(key.as_str(), "rebase" | "ff") => Ok(()),
        ("push", None) if matches!(key.as_str(), "default" | "autosetupremote") => Ok(()),
        ("fetch", None) if key == "prune" => Ok(()),
        ("init", None) if key == "defaultbranch" => Ok(()),
        ("index", None) if key == "version" => Ok(()),
        ("gc", None) if key == "auto" => Ok(()),
        ("lfs", None) if key == "repositoryformatversion" => Ok(()),
        ("feature", None) if key == "manyfiles" => Ok(()),
        ("remote", Some(nick)) if !plain_nick(nick) => no(format!(
            "remote.{nick}.{key}: the remote's name is not a plain name"
        )),
        ("remote", Some(_)) => match key.as_str() {
            "url" | "pushurl" => transport(value),
            "fetch" | "push" | "prune" | "prunetags" | "tagopt" | "mirror" | "promisor"
            | "partialclonefilter" | "skipdefaultupdate" | "skipfetchall" => Ok(()),
            _ => fail(),
        },
        // Git reads a branch's remote as a name or, failing that, as a URL, so
        // `ext::sh -c x` here runs a program as surely as `remote.*.url` does.
        ("branch", Some(_)) if matches!(key.as_str(), "remote" | "pushremote") => match value {
            Some(v) if plain_nick(v.trim()) => Ok(()),
            _ => no(format!("{section}.{key} is not a plain remote name")),
        },
        ("branch", Some(_))
            if matches!(
                key.as_str(),
                "merge"
                    | "rebase"
                    | "description"
                    | "vscode-merge-base"
                    | "gk-last-accessed"
                    | "github-pr-owner-number"
            ) =>
        {
            Ok(())
        }
        ("submodule", Some(_)) => match key.as_str() {
            "active" | "branch" => Ok(()),
            "url" => transport(value),
            _ => fail(),
        },
        ("lfs", Some(_)) if key == "access" => Ok(()),
        _ => fail(),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::os::unix::fs::PermissionsExt;

    /// What `git init` writes, plus the keys the owner's repositories carry.
    const PLAIN: &str =
        "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n\
        \tlogallrefupdates = true\n\tignorecase = true\n\tprecomposeunicode = true\n\
        [remote \"origin\"]\n\turl = https://example.com/a.git\n\
        \tfetch = +refs/heads/*:refs/remotes/origin/*\n\
        [branch \"main\"]\n\tremote = origin\n\tmerge = refs/heads/main\n\
        [user]\n\tname = T U\n\temail = t@example.com\n";

    fn refused(text: &str) -> String {
        match assess_config(text) {
            Ok(()) => panic!("expected {text:?} not to be inert"),
            Err(reason) => reason.0,
        }
    }

    #[test]
    fn a_plain_config_is_inert() {
        assess_config(PLAIN).expect("git init's own config is inert");
        assess_config("").expect("an empty config configures nothing");
        assess_config("# only a comment\n; and another\n").expect("comments configure nothing");
    }

    #[test]
    fn section_and_key_names_compare_case_insensitively() {
        assess_config(
            "[CORE]\n\tFileMode = true\n[Remote \"o\"]\n\tURL = https://x/y\n\tFetch = +a:b\n",
        )
        .expect("case does not change what a key is");
        // And the same spelling of a rejected key is rejected.
        assert!(refused("[CORE]\n\tHooksPath = hooks\n").contains("core.hookspath"));
        assert!(refused("[Alias]\n\tco = checkout\n").contains("alias.co"));
    }

    #[test]
    fn subsection_syntax_variants_are_read_as_git_reads_them() {
        assess_config("[remote \"o\"]\n\turl = https://x/y\n").expect("quoted subsection");
        // The deprecated `[section.subsection]` spelling: git accepts it and
        // lower-cases the subsection. It is the same remote.
        assess_config("[remote.o]\n\turl = https://x/y\n").expect("legacy dotted subsection");
        assert!(refused("[remote.o]\n\turl = ext::sh -c x\n").contains("transport"));
        // A section that never takes a subsection does not become allowed by
        // having one.
        assert!(refused("[core.x]\n\tfilemode = true\n").contains("core.x.filemode"));
        assert!(refused("[core \"x\"]\n\tfilemode = true\n").contains("core.x.filemode"));
        // And a section that needs one is not allowed without it.
        assert!(refused("[remote]\n\turl = https://x/y\n").contains("remote.url"));
    }

    #[test]
    fn every_class_of_program_naming_key_is_refused() {
        for (text, named) in [
            ("[core]\n\thooksPath = /tmp/h\n", "core.hookspath"),
            ("[core]\n\tfsmonitor = /tmp/hook\n", "fsmonitor"),
            ("[core]\n\tfsmonitor = 1\n", "fsmonitor"),
            ("[core]\n\tfsmonitor = hooks/watchman\n", "fsmonitor"),
            ("[core]\n\tsshCommand = sh\n", "core.sshcommand"),
            ("[core]\n\tpager = sh\n", "core.pager"),
            ("[core]\n\teditor = sh\n", "core.editor"),
            ("[alias]\n\tst = !sh -c x\n", "alias.st"),
            (
                "[filter \"lfs\"]\n\tclean = git-lfs clean\n",
                "filter.lfs.clean",
            ),
            ("[credential]\n\thelper = store\n", "credential.helper"),
            (
                "[credential \"https://x\"]\n\thelper = !x\n",
                "credential.https://x.helper",
            ),
            ("[diff]\n\texternal = sh\n", "diff.external"),
            ("[diff \"x\"]\n\ttextconv = sh\n", "diff.x.textconv"),
            ("[gpg]\n\tprogram = sh\n", "gpg.program"),
            (
                "[url \"ext::sh\"]\n\tinsteadOf = https://x\n",
                "url.ext::sh.insteadof",
            ),
            ("[include]\n\tpath = ../x\n", "include"),
            ("[includeIf \"gitdir:/\"]\n\tpath = ../x\n", "includeif"),
            ("[remote \"o\"]\n\turl = ext::sh -c x\n", "transport"),
            ("[remote \"o\"]\n\tpushurl = FD::3\n", "transport"),
            ("[remote \"o\"]\n\turl = \"ext::sh\"\n", "transport"),
            ("[remote \"o\"]\n\tuploadpack = sh\n", "remote.o.uploadpack"),
            ("[submodule \"s\"]\n\turl = ext::sh\n", "transport"),
            ("[submodule \"s\"]\n\tupdate = !sh\n", "submodule.s.update"),
            ("[sequence]\n\teditor = sh\n", "sequence.editor"),
            ("[core]\n\tworktree = /\n", "core.worktree"),
            (
                "[extensions]\n\tsomethingnew = 1\n",
                "extensions.somethingnew",
            ),
        ] {
            let reason = refused(text);
            assert!(
                reason.to_ascii_lowercase().contains(named),
                "{text:?} should be refused naming {named}, was: {reason}"
            );
        }
    }

    #[test]
    fn fsmonitor_is_inert_only_as_a_boolean() {
        for value in ["true", "false", "TRUE", "yes", "no", "on", "off"] {
            assess_config(&format!("[core]\n\tfsmonitor = {value}\n")).expect(value);
        }
        assess_config("[core]\n\tfsmonitor\n").expect("a bare key is the boolean true");
    }

    #[test]
    fn a_key_is_judged_at_every_occurrence_not_the_last() {
        // Git's last-wins would hide the first `hooksPath` from a lookup.
        let reason = refused("[core]\n\thooksPath = x\n[core]\n\thooksPath =\n");
        assert!(reason.contains("core.hookspath"));
        refused("[core]\n\tfilemode = true\n[alias]\n\ta = b\n[core]\n\tfilemode = false\n");
    }

    #[test]
    fn what_cannot_be_parsed_is_not_inert() {
        refused("[core\n\tfilemode = true\n");
        refused("filemode = true\n[core]\n");
        refused("[core]\n\tfilemode = \"true\n");
        refused("[core]\n\tfilemode = tr\\ue\n");
        refused("[core]\n\t= true\n");
        refused("[remote \"o\"]\n\turl\n");
    }

    #[test]
    fn a_comment_does_not_hide_a_value_and_does_not_become_one() {
        assess_config("[core]\n\tfilemode = true # git init wrote this\n")
            .expect("trailing comment");
        let reason = refused("[remote \"o\"]\n\turl = https://x # fine\n\tpushurl = ext::sh\n");
        assert!(reason.contains("transport"));
        // A `#` inside quotes is part of the value.
        assess_config("[user]\n\tname = \"a # b\"\n").expect("quoted hash");
    }

    /// Every setting this module reads, compared with what Git itself reads from
    /// the same file. Git is what the answer is about, so Git is the oracle: a
    /// differential here is a way for a program-naming key to pass.
    #[test]
    fn the_reader_agrees_with_git_on_adversarial_files() {
        let fixtures = [
            PLAIN,
            "[core]\n\tfilemode = true\n[alias]\n\tx = one \\\n\t two\n[user]\n\tname = z\n",
            "[remote \"o\"]\n\turl = \"ext::sh -c \\\"x\\\"\"\n",
            "[REMOTE \"O\"]\n\tURL = a\n[remote.o2]\n\turl = b\n",
            "[core]\n\tfsmonitor\n\thooksPath = \"a\\tb\" ; c\n",
            "[user]\n\tname = a \\\n b \\\n c\n\temail = e\n",
            "[core]\n\tfilemode = true\r\n\tbare = false\r\n[user]\r\n\tname = crlf\r\n",
            "[a]\n\tk = v # c\n\tk2 = \"v # c\"\n\tk3 =\n\tk4 = \" sp \"\n",
            "[x \"A B\"]\n\tK = 1\n[x \"a b\"]\n\tk = 2\n",
        ];
        for text in fixtures {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("config");
            std::fs::write(&file, text).unwrap();
            let out = std::process::Command::new("git")
                .args(["config", "--file"])
                .arg(&file)
                .args(["--list", "-z"])
                .current_dir(dir.path())
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .output_locked()
                .unwrap();
            assert!(
                out.status.success(),
                "git rejected {text:?}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let theirs: Vec<(String, Option<String>)> = out
                .stdout
                .split(|b| *b == 0)
                .filter(|record| !record.is_empty())
                .map(|record| {
                    let record = String::from_utf8_lossy(record).into_owned();
                    match record.split_once('\n') {
                        Some((key, value)) => (key.to_string(), Some(value.to_string())),
                        None => (record, None),
                    }
                })
                .collect();
            let ours: Vec<(String, Option<String>)> = settings(text)
                .unwrap_or_else(|e| panic!("could not read {text:?}: {e}"))
                .into_iter()
                .map(|s| {
                    let name = match &s.subsection {
                        Some(sub) => format!("{}.{sub}.{}", s.section, s.key),
                        None => format!("{}.{}", s.section, s.key),
                    };
                    (name, s.value)
                })
                .collect();
            assert_eq!(ours, theirs, "disagreement on {text:?}");
        }
    }

    struct Repo {
        _dir: tempfile::TempDir,
        common: std::path::PathBuf,
    }

    /// A plain `git init`: `test_support::git_in` would grant trust to it, and
    /// the point is that this one needs no grant.
    fn repo() -> Repo {
        let dir = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .arg(dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                crate::test_support::env::hermetic::pinned_git_config(),
            )
            .status_locked()
            .unwrap();
        assert!(status.success());
        let common = dir.path().canonicalize().unwrap().join(".git");
        Repo { _dir: dir, common }
    }

    fn append(repo: &Repo, text: &str) {
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(repo.common.join("config"))
            .unwrap()
            .write_all(text.as_bytes())
            .unwrap();
    }

    #[test]
    fn a_plain_git_init_is_inert() {
        let repo = repo();
        assess(&repo.common).expect("a fresh repository runs nothing of its own");
    }

    #[test]
    fn a_config_change_takes_effect_on_the_next_admission() {
        let repo = repo();
        assess(&repo.common).unwrap();
        append(&repo, "[core]\n\thooksPath = /tmp/h\n");
        assert!(assess(&repo.common)
            .unwrap_err()
            .0
            .contains("core.hookspath"));
        // And back: nothing is remembered, in either direction.
        let text = std::fs::read_to_string(repo.common.join("config")).unwrap();
        std::fs::write(
            repo.common.join("config"),
            text.replace("\thooksPath = /tmp/h\n", ""),
        )
        .unwrap();
        assess(&repo.common).expect("removing the key makes it inert again");
    }

    #[test]
    fn a_hook_that_is_not_a_sample_is_not_inert() {
        let repo = repo();
        let hooks = repo.common.join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        std::fs::write(hooks.join("pre-commit.sample"), "#!/bin/sh\n").unwrap();
        assess(&repo.common).expect("a sample is not run");
        std::fs::write(hooks.join("pre-commit"), "#!/bin/sh\n").unwrap();
        assert!(assess(&repo.common).unwrap_err().0.contains("pre-commit"));
    }

    #[test]
    fn a_symlinked_hook_or_hooks_directory_is_not_inert() {
        let repo = repo();
        let hooks = repo.common.join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        std::os::unix::fs::symlink("/bin/sh", hooks.join("evil.sample")).unwrap();
        assert!(
            assess(&repo.common).is_err(),
            "a .sample symlink can point anywhere"
        );
        std::fs::remove_dir_all(&hooks).unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(elsewhere.path(), &hooks).unwrap();
        assert!(assess(&repo.common).unwrap_err().0.contains("hooks"));
    }

    #[test]
    fn a_subdirectory_inside_hooks_is_not_inert() {
        let repo = repo();
        let hooks = repo.common.join("hooks");
        std::fs::create_dir_all(hooks.join("x.sample")).unwrap();
        assert!(assess(&repo.common).is_err());
    }

    #[test]
    fn a_config_worktree_anywhere_is_not_inert() {
        let repo = repo();
        std::fs::write(repo.common.join("config.worktree"), "").unwrap();
        assert!(assess(&repo.common)
            .unwrap_err()
            .0
            .contains("config.worktree"));
        std::fs::remove_file(repo.common.join("config.worktree")).unwrap();
        assess(&repo.common).unwrap();
        let linked = repo.common.join("worktrees").join("w");
        std::fs::create_dir_all(&linked).unwrap();
        assess(&repo.common).expect("a registry entry without a config.worktree is fine");
        std::fs::write(linked.join("config.worktree"), "[core]\n\thooksPath = /x\n").unwrap();
        assert!(assess(&repo.common)
            .unwrap_err()
            .0
            .contains("linked worktree"));
    }

    #[test]
    fn a_modules_directory_is_not_inert() {
        let repo = repo();
        std::fs::create_dir_all(repo.common.join("modules")).unwrap();
        assert!(assess(&repo.common).unwrap_err().0.contains("modules"));
    }

    #[test]
    fn an_oversize_or_unparseable_config_is_not_inert() {
        let repo = repo();
        let big = format!(
            "[user]\n\tname = {}\n",
            "a".repeat(MAX_CONFIG_BYTES as usize)
        );
        std::fs::write(repo.common.join("config"), big).unwrap();
        assert!(assess(&repo.common).unwrap_err().0.contains("larger"));
        std::fs::write(repo.common.join("config"), "[core\n").unwrap();
        assert!(assess(&repo.common).unwrap_err().0.contains("parse"));
        std::fs::write(repo.common.join("config"), [0xff, 0xfe, b'\n']).unwrap();
        assert!(
            assess(&repo.common).is_err(),
            "not UTF-8 is not something to guess at"
        );
    }

    #[test]
    fn a_world_writable_config_or_directory_is_not_inert() {
        let repo = repo();
        let config = repo.common.join("config");
        let mode = std::fs::metadata(&config).unwrap().permissions().mode();
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o666)).unwrap();
        assert!(assess(&repo.common)
            .unwrap_err()
            .0
            .contains("config is writable by every user"));
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(mode & 0o7755)).unwrap();
        assess(&repo.common).unwrap();
        let dir_mode = std::fs::metadata(&repo.common)
            .unwrap()
            .permissions()
            .mode();
        std::fs::set_permissions(&repo.common, std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(assess(&repo.common)
            .unwrap_err()
            .0
            .contains("Git directory"));
        std::fs::set_permissions(
            &repo.common,
            std::fs::Permissions::from_mode(dir_mode & 0o7755),
        )
        .unwrap();
    }

    #[test]
    fn a_symlinked_config_is_not_inert() {
        let repo = repo();
        let elsewhere = tempfile::tempdir().unwrap();
        let real = elsewhere.path().join("config");
        std::fs::write(&real, PLAIN).unwrap();
        std::fs::remove_file(repo.common.join("config")).unwrap();
        std::os::unix::fs::symlink(&real, repo.common.join("config")).unwrap();
        assert!(assess(&repo.common).unwrap_err().0.contains("symlink"));
    }

    #[test]
    fn a_missing_config_configures_nothing() {
        let repo = repo();
        std::fs::remove_file(repo.common.join("config")).unwrap();
        assess(&repo.common).expect("no file, no keys");
    }
    fn me() -> u32 {
        unsafe_effective_uid()
    }

    fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn group_write_is_private_only_for_a_proven_private_group() {
        let repo = repo();
        let config = repo.common.join("config");
        chmod(&config, 0o664);
        assess_with(&repo.common, me(), &|_| true).expect("a group only this user is in");
        let why = assess_with(&repo.common, me(), &|_| false).unwrap_err().0;
        assert!(why.contains("config") && why.contains("group"), "{why}");
        chmod(&config, 0o644);

        for (path, what) in [
            (repo.common.clone(), "Git directory"),
            (repo.common.join("hooks"), "hooks"),
        ] {
            let before = std::fs::metadata(&path).unwrap().permissions().mode();
            chmod(&path, 0o775);
            let why = assess_with(&repo.common, me(), &|_| false).unwrap_err().0;
            assert!(why.contains(what) && why.contains("group"), "{why}");
            assess_with(&repo.common, me(), &|_| true).expect("private group is fine");
            chmod(&path, before & 0o7777);
        }
    }

    /// The live verdict, not an injected one: on a host that cannot prove a
    /// private group (macOS answers "shared" always) a 664 config is refused.
    #[cfg(not(target_os = "linux"))]
    #[test]
    fn a_group_writable_config_is_not_inert_where_groups_cannot_be_proved() {
        let repo = repo();
        chmod(&repo.common.join("config"), 0o664);
        assert!(assess(&repo.common).unwrap_err().0.contains("group"));
    }

    #[test]
    fn the_worktree_registry_and_its_entries_must_be_private() {
        let repo = repo();
        let registry = repo.common.join("worktrees");
        let entry = registry.join("w");
        std::fs::create_dir_all(&entry).unwrap();
        assess_with(&repo.common, me(), &|_| false).expect("a private registry");
        chmod(&entry, 0o775);
        let why = assess_with(&repo.common, me(), &|_| false).unwrap_err().0;
        assert!(why.contains("worktree registry entry"), "{why}");
        chmod(&entry, 0o755);
        chmod(&registry, 0o777);
        assert!(assess_with(&repo.common, me(), &|_| true)
            .unwrap_err()
            .0
            .contains("worktrees directory"));
        chmod(&registry, 0o755);
        std::fs::write(registry.join("file"), "").unwrap();
        assert!(assess_with(&repo.common, me(), &|_| false)
            .unwrap_err()
            .0
            .contains("not a plain directory"));
    }

    #[test]
    fn another_owner_is_not_inert_whatever_the_mode() {
        let repo = repo();
        let why = assess_with(&repo.common, me().wrapping_add(1), &|_| true)
            .unwrap_err()
            .0;
        assert!(why.contains("not owned by this user"), "{why}");
    }

    #[test]
    fn an_unreadable_or_missing_git_directory_is_not_inert() {
        let repo = repo();
        assert!(assess(&repo.common.join("nowhere")).is_err());
        if me() != 0 {
            let config = repo.common.join("config");
            chmod(&config, 0o000);
            let why = assess(&repo.common).unwrap_err().0;
            assert!(why.contains("cannot read config"), "{why}");
            chmod(&config, 0o644);
        }
    }

    #[test]
    fn a_remote_url_is_judged_by_an_allowlist_of_shapes() {
        for plain in [
            "https://example.com/a.git",
            "HTTP://example.com/a.git",
            "ssh://git@example.com/a.git",
            "git@example.com:a/b.git",
            "/srv/git/a.git",
            "../sibling",
            "file:///srv/a.git",
        ] {
            assert_eq!(url_shape(plain), UrlShape::Plain, "{plain}");
        }
        for helper in ["ext::sh -c x", "EXT::sh", "fd::3", "foo::bar", "svn+x::y"] {
            assert_eq!(url_shape(helper), UrlShape::Helper, "{helper}");
        }
        for odd in [
            "",
            "-oProxyCommand=sh",
            "--upload-pack=sh",
            "svn://example.com/x",
            "weird://host/x",
            "https://a/\u{1b}[31m",
            "https://a/\nb",
        ] {
            assert_eq!(url_shape(odd), UrlShape::Unknown, "{odd:?}");
        }
        assert!(refused("[remote \"o\"]\n\turl = weird://x/y\n").contains("URL shape"));
        assert!(refused("[remote \"o\"]\n\tpushurl = foo::bar\n").contains("transport"));
        assert!(refused("[submodule \"s\"]\n\turl = ext::sh\n").contains("transport"));
    }

    #[test]
    fn a_branch_remote_must_be_a_name_not_a_url() {
        assess_config("[branch \"main\"]\n\tremote = origin\n\tpushremote = up/stream\n")
            .expect("plain names");
        assess_config("[branch \"main\"]\n\tremote = .\n").expect("the current repository");
        for bad in ["ext::sh -c x", "https://example.com/a.git", "-x", "a b", ""] {
            for key in ["remote", "pushremote"] {
                let text = format!("[branch \"main\"]\n\t{key} = \"{bad}\"\n");
                assert!(
                    assess_config(&text).is_err(),
                    "branch.main.{key} = {bad:?} must not be inert"
                );
            }
        }
        // A bare key is the boolean true, not a name.
        assert!(assess_config("[branch \"main\"]\n\tremote\n").is_err());
    }

    #[test]
    fn a_remote_named_like_a_url_is_not_inert() {
        assert!(refused("[remote \"ext::sh -c x\"]\n\tfetch = +a:b\n").contains("plain name"));
        assert!(refused("[remote \"-x\"]\n\tfetch = +a:b\n").contains("plain name"));
    }
}

/// On a build that cannot read ownership and mode, nothing is inert.
#[cfg(all(test, not(unix), not(windows)))]
mod non_unix_tests {
    use super::*;

    #[test]
    fn nothing_is_inert_on_a_platform_that_cannot_read_ownership() {
        let reason = assess(Path::new("C:\\repository\\.git")).unwrap_err();
        assert!(reason.0.contains("not available on this platform"));
    }
}

#[cfg(test)]
mod windows_policy_tests {
    use super::*;

    #[test]
    fn windows_write_mask_flags_write_and_allows_read_only() {
        assert!(!windows_access_mask_grants_write(0x0012_00A9)); // FILE_GENERIC_READ | FILE_GENERIC_EXECUTE
        assert!(windows_access_mask_grants_write(0x0000_0002)); // FILE_WRITE_DATA
        assert!(windows_access_mask_grants_write(0x0000_0004)); // FILE_APPEND_DATA
        assert!(windows_access_mask_grants_write(0x0001_0000)); // DELETE
        assert!(windows_access_mask_grants_write(0x0004_0000)); // WRITE_DAC
        assert!(windows_access_mask_grants_write(0x4000_0000)); // GENERIC_WRITE
        assert!(windows_access_mask_grants_write(0x1000_0000)); // GENERIC_ALL
    }

    #[test]
    fn windows_unc_and_ntfs_volume_checks_fail_closed() {
        assert!(is_windows_unc_path(Path::new(r"\\server\share\repo")));
        assert!(is_windows_unc_path(Path::new(r"\\?\UNC\server\share\repo")));
        assert!(!is_windows_unc_path(Path::new(r"C:\Users\dev\repo")));
        assert!(!is_windows_unc_path(Path::new(r"\\?\C:\Users\dev\repo")));

        assert!(is_ntfs_volume_with_acls(
            "NTFS",
            WINDOWS_FILE_PERSISTENT_ACLS
        ));
        assert!(is_ntfs_volume_with_acls(
            "ntfs",
            WINDOWS_FILE_PERSISTENT_ACLS
        ));
        assert!(!is_ntfs_volume_with_acls("NTFS", 0));
        assert!(!is_ntfs_volume_with_acls(
            "FAT32",
            WINDOWS_FILE_PERSISTENT_ACLS
        ));
        assert!(!is_ntfs_volume_with_acls(
            "exFAT",
            WINDOWS_FILE_PERSISTENT_ACLS
        ));
    }

    #[test]
    fn config_allowlist_works_cross_platform() {
        assess_config("[core]\n\trepositoryformatversion = 0\n\tbare = false\n")
            .expect("plain config is inert on all platforms");
        assert!(assess_config("[core]\n\thooksPath = hooks\n").is_err());
        assert_eq!(core_bare("[core]\n\tbare = true\n"), Some(true));
        assert_eq!(core_bare("[core]\n\tbare = false\n"), Some(false));
    }
}
