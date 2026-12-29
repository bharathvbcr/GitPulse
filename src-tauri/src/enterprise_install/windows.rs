// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Installs the policy in `ProgramData`, where any user can create folders, own
//! them, and swap or turn them into links at any moment, also while an
//! administrator's program runs.
//!
//! No name is looked up twice. Each folder is opened, or created with its owner
//! and permissions already set, relative to the handle of the one above it. The
//! handle is what is checked, and what the next step starts from, so replacing a
//! name in between changes nothing. The handles do not share deletion either: the
//! folders cannot be renamed or removed until the policy is in place. That last
//! part is given up for a folder that somebody holds open for themselves alone,
//! or any user could keep a new policy out (see [`or_held`]).

use crate::enterprise_policy::ENTERPRISE_POLICY_FILE;
use crate::win_private::{
    admin_owned_contents_kept, admin_owned_non_writable, all_users_can_examine,
};
use std::ffi::{c_void, OsStr};
use std::fs::File;
use std::io::Write as _;
use std::os::windows::ffi::OsStrExt as _;
use std::os::windows::fs::{MetadataExt as _, OpenOptionsExt as _};
use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _};
use std::path::Path;
use windows_sys::Win32::Foundation::{LocalFree, RtlNtStatusToDosError, NTSTATUS, UNICODE_STRING};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_WRITE, FILE_LIST_DIRECTORY, FILE_READ_ATTRIBUTES,
    FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE, READ_CONTROL, SYNCHRONIZE,
};

/// Owned by Administrators; they and SYSTEM have full access, Users may read, and
/// nothing is inherited from above.
const FOLDER: &str = "O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)(A;OICI;0x1200a9;;;BU)";
const FILE: &str = "O:BAD:P(A;;FA;;;BA)(A;;FA;;;SY)(A;;0x1200a9;;;BU)";

const FILE_CREATE: u32 = 2;
const FILE_OPEN_IF: u32 = 3;
const FILE_DIRECTORY_FILE: u32 = 0x1;
const FILE_SYNCHRONOUS_IO_NONALERT: u32 = 0x20;
const FILE_NON_DIRECTORY_FILE: u32 = 0x40;
const FILE_COMPLETE_IF_OPLOCKED: u32 = 0x100;
const FILE_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
const OBJ_CASE_INSENSITIVE: u32 = 0x40;
const FILE_RENAME_INFORMATION: i32 = 10;
const FILE_DISPOSITION_INFORMATION: i32 = 13;
const FILE_RENAME_INFORMATION_EX: i32 = 65;
const REPLACE_IF_EXISTS: u32 = 0x1;
const POSIX_SEMANTICS: u32 = 0x2;
const IGNORE_READONLY_ATTRIBUTE: u32 = 0x40;

/// `ERROR_SHARING_VIOLATION`: somebody has it open in a way that rules this out.
const IN_USE: i32 = 32;

#[repr(C)]
struct ObjectAttributes {
    length: u32,
    root: *mut c_void,
    name: *const UNICODE_STRING,
    attributes: u32,
    security: *const c_void,
    quality_of_service: *const c_void,
}

#[repr(C)]
struct IoStatusBlock {
    status: *mut c_void,
    information: usize,
}

/// The room for the policy's name in [`Rename`], in UTF-16 units.
const RENAME_NAME: usize = 16;
// `rename_to_policy` would cut a longer name short and install the policy under
// the wrong one. A name never has more UTF-16 units than UTF-8 bytes.
const _: () = assert!(ENTERPRISE_POLICY_FILE.len() <= RENAME_NAME);

/// `FILE_RENAME_INFORMATION`, with room for the one name used here.
#[repr(C)]
struct Rename {
    flags: u32,
    root: *mut c_void,
    name_bytes: u32,
    name: [u16; RENAME_NAME],
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtCreateFile(
        handle: *mut *mut c_void,
        access: u32,
        object: *const ObjectAttributes,
        status: *mut IoStatusBlock,
        size: *const i64,
        attributes: u32,
        share: u32,
        disposition: u32,
        options: u32,
        ea: *const c_void,
        ea_length: u32,
    ) -> NTSTATUS;
    fn NtSetInformationFile(
        handle: *mut c_void,
        status: *mut IoStatusBlock,
        information: *const c_void,
        length: u32,
        class: i32,
    ) -> NTSTATUS;
}

fn checked(status: NTSTATUS) -> std::io::Result<()> {
    if status >= 0 {
        return Ok(());
    }
    // SAFETY: translates a number; there is no memory involved.
    let code = unsafe { RtlNtStatusToDosError(status) };
    Err(std::io::Error::from_raw_os_error(code.cast_signed()))
}

/// A security descriptor that Windows allocated.
struct Descriptor(*mut c_void);

impl Descriptor {
    fn new(sddl: &str) -> std::io::Result<Self> {
        let sddl: Vec<u16> = sddl.encode_utf16().chain(Some(0)).collect();
        let mut descriptor = std::ptr::null_mut();
        // SAFETY: `sddl` is NUL-terminated, the out-pointer is writable, and the
        // size is optional.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &raw mut descriptor,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(Self(descriptor))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: the conversion allocated it with `LocalAlloc`; freed once.
        unsafe { LocalFree(self.0) };
    }
}

struct Open {
    access: u32,
    share: u32,
    disposition: u32,
    options: u32,
}

/// Opens or creates `name` in the open folder `above`. A link is opened itself,
/// not what it leads to. `sddl` is for what is created, not for what is there.
fn open_in(above: &File, name: &OsStr, sddl: &str, how: &Open) -> std::io::Result<File> {
    let descriptor = Descriptor::new(sddl)?;
    let mut wide: Vec<u16> = name.encode_wide().collect();
    let bytes = u16::try_from(wide.len() * 2)
        .map_err(|_| std::io::Error::from(std::io::ErrorKind::InvalidInput))?;
    let name = UNICODE_STRING {
        Length: bytes,
        MaximumLength: bytes,
        Buffer: wide.as_mut_ptr(),
    };
    let object = ObjectAttributes {
        length: size_of::<ObjectAttributes>() as u32,
        root: above.as_raw_handle(),
        name: &raw const name,
        attributes: OBJ_CASE_INSENSITIVE,
        security: descriptor.0,
        quality_of_service: std::ptr::null(),
    };
    let mut handle = std::ptr::null_mut();
    let mut status = IoStatusBlock {
        status: std::ptr::null_mut(),
        information: 0,
    };
    // SAFETY: `object` and all it points to (the name's buffer, the descriptor,
    // the live handle of `above`) outlive the call; the out-pointers are writable.
    checked(unsafe {
        NtCreateFile(
            &raw mut handle,
            how.access | SYNCHRONIZE,
            &raw const object,
            &raw mut status,
            std::ptr::null(),
            FILE_ATTRIBUTE_NORMAL,
            how.share,
            how.disposition,
            how.options | FILE_SYNCHRONOUS_IO_NONALERT | FILE_OPEN_REPARSE_POINT,
            std::ptr::null(),
            0,
        )
    })?;
    // SAFETY: the call succeeded, so `handle` is open and nobody else closes it.
    Ok(unsafe { File::from_raw_handle(handle) })
}

/// What a folder is opened for: to be examined, and to have files made in it.
const FOLDER_ACCESS: u32 =
    FILE_LIST_DIRECTORY | FILE_TRAVERSE | FILE_READ_ATTRIBUTES | READ_CONTROL;
/// The part of it that Windows grants whatever others share.
const EXAMINE_ACCESS: u32 = FILE_READ_ATTRIBUTES | READ_CONTROL;

/// Opens a folder with [`FOLDER_ACCESS`], or only to be examined where somebody
/// has it open without sharing it, which every user who may read it can do. That
/// is enough: the owner and the DACL that are checked let nobody but an
/// administrator open the folder to move it, and files are made in it by the
/// rights of this process, not of the handle.
fn or_held(open: impl Fn(u32) -> std::io::Result<File>) -> std::io::Result<File> {
    match open(FOLDER_ACCESS) {
        Err(e) if e.raw_os_error() == Some(IN_USE) => open(EXAMINE_ACCESS),
        opened => opened,
    }
}

/// Checks the open `folder` with `trusted`, given its owner and DACL. A link is
/// refused. Returns the DACL.
fn check(
    folder: &File,
    path: &Path,
    trusted: impl Fn(&[u8], Option<&[u8]>) -> bool,
) -> Result<Option<Vec<u8>>, String> {
    let attributes = folder
        .metadata()
        .map_err(|e| failed("examine", path, &e))?
        .file_attributes();
    if attributes & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(format!(
            "'{}' is a link and is refused, since others may be able to change where it leads",
            path.display()
        ));
    }
    let security = crate::win_private::sys::of_handle(folder.as_raw_handle())
        .ok_or_else(|| format!("failed to read the owner of '{}'", path.display()))?;
    if !trusted(&security.owner, security.dacl.as_deref()) {
        return Err(format!(
            "'{}' does not belong to an administrator, or others can change it",
            path.display()
        ));
    }
    Ok(security.dacl)
}

/// The folder that has the managed ones, which is Windows' own `ProgramData`.
/// Users may add to it. If one could also replace what is in it, they could take
/// the policy away later, and the reader would find none.
fn base_folder(path: &Path) -> Result<File, String> {
    let base = std::fs::OpenOptions::new()
        // No more, or somebody who holds it open could prevent this.
        .access_mode(EXAMINE_ACCESS | SYNCHRONIZE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|e| failed("open", path, &e))?;
    check(&base, path, admin_owned_contents_kept)?;
    Ok(base)
}

/// The folder `path`, whose parent is open as `above`: created if it is missing,
/// and refused if others can change it or users cannot examine it, which the
/// reader does as the person using Waylode. An existing one is never changed.
fn folder(above: &File, path: &Path) -> Result<File, String> {
    let name = path.file_name().ok_or("the policy folder has no name")?;
    let folder = or_held(|access| {
        let how = Open {
            access,
            // Not FILE_SHARE_DELETE: see the top of this file.
            share: FILE_SHARE_READ | FILE_SHARE_WRITE,
            disposition: FILE_OPEN_IF,
            // Who holds it can also ask to be told first, and never answer.
            // This does not wait for them.
            options: FILE_DIRECTORY_FILE | FILE_COMPLETE_IF_OPLOCKED,
        };
        open_in(above, name, FOLDER, &how)
    })
    .map_err(|e| failed("open", path, &e))?;
    let dacl = check(&folder, path, admin_owned_non_writable)
        .map_err(|e| format!("{e}. Look at what is in it, delete it and run this again"))?;
    if !all_users_can_examine(dacl.as_deref()) {
        return Err(format!(
            "users cannot open '{}', so they could not read the policy. Give Users read access to it and run this again",
            path.display()
        ));
    }
    Ok(folder)
}

fn failed(what: &str, path: &Path, e: &std::io::Error) -> String {
    /// `ERROR_INVALID_OWNER`: this process cannot give a file to Administrators.
    const INVALID_OWNER: i32 = 1307;
    let elevate =
        e.kind() == std::io::ErrorKind::PermissionDenied || e.raw_os_error() == Some(INVALID_OWNER);
    format!(
        "failed to {what} '{}': {e}{}",
        path.display(),
        if elevate {
            ". Run this as administrator"
        } else {
            ""
        }
    )
}

fn set<T>(file: &File, information: &T, class: i32) -> std::io::Result<()> {
    let mut status = IoStatusBlock {
        status: std::ptr::null_mut(),
        information: 0,
    };
    // SAFETY: the handle is open, and `information` is a live `T` of the size
    // given, laid out as `class` asks. Windows only reads it.
    checked(unsafe {
        NtSetInformationFile(
            file.as_raw_handle(),
            &raw mut status,
            std::ptr::from_ref(information).cast(),
            size_of::<T>() as u32,
            class,
        )
    })
}

/// Gives the open `file` the policy's name in the folder it is in, in one step
/// that replaces the policy that is there, also one that is marked read-only.
fn rename_to_policy(file: &File) -> std::io::Result<()> {
    let mut rename = Rename {
        flags: 0,
        // A name alone stays in the file's own folder. With a folder here, that
        // one is opened again, and somebody who holds it could prevent it.
        root: std::ptr::null_mut(),
        name_bytes: 0,
        name: [0; RENAME_NAME],
    };
    for (to, from) in rename
        .name
        .iter_mut()
        .zip(ENTERPRISE_POLICY_FILE.encode_utf16())
    {
        *to = from;
        rename.name_bytes += 2;
    }
    // POSIX semantics replace a policy that Waylode is reading right now. Older
    // Windows and other file systems do not have them, or not the read-only flag.
    let replace = REPLACE_IF_EXISTS | POSIX_SEMANTICS;
    let mut refused = std::io::Error::from(std::io::ErrorKind::Unsupported);
    for (flags, class) in [
        (
            replace | IGNORE_READONLY_ATTRIBUTE,
            FILE_RENAME_INFORMATION_EX,
        ),
        (replace, FILE_RENAME_INFORMATION_EX),
        (REPLACE_IF_EXISTS, FILE_RENAME_INFORMATION),
    ] {
        rename.flags = flags;
        match set(file, &rename, class) {
            Ok(()) => return Ok(()),
            // The first real reason is the one to report: an older way says no
            // more than "access denied" for a file in use. Windows that does not
            // know a way says so with one of these three.
            Err(e) if matches!(refused.raw_os_error(), None | Some(1 | 50 | 87)) => refused = e,
            Err(_) => {}
        }
    }
    Err(refused)
}

/// Creates the file `name` in the open folder `dir`, to become the policy.
fn stage(dir: &File, name: &str) -> std::io::Result<File> {
    let open = Open {
        access: FILE_GENERIC_WRITE | DELETE,
        // It has the policy's name before it is closed, and has to be readable
        // from then on. Users cannot change it: they may only open it to read.
        share: FILE_SHARE_READ | FILE_SHARE_DELETE,
        disposition: FILE_CREATE,
        options: FILE_NON_DIRECTORY_FILE,
    };
    open_in(dir, OsStr::new(name), FILE, &open)
}

/// Writes the policy to the managed folder `dir`. `before_write` runs once both
/// folders are open and checked; tests use it to try to swap them.
pub(super) fn write(dir: &Path, bytes: &[u8], before_write: impl FnOnce()) -> Result<(), String> {
    let parent = dir.parent().ok_or("the policy folder has no parent")?;
    let base = parent.parent().ok_or("the policy folder has no parent")?;
    let above = base_folder(base)?;
    let waylode = folder(&above, parent)?;
    let managed = folder(&waylode, dir)?;
    before_write();

    let name = format!("{ENTERPRISE_POLICY_FILE}.{}", std::process::id());
    let staged = dir.join(&name);
    let mut file = stage(&managed, &name).map_err(|e| failed("create", &staged, &e))?;
    let written = file
        .write_all(bytes)
        .and_then(|()| file.sync_all())
        .map_err(|e| failed("write", &staged, &e))
        .and_then(|()| {
            // Not `failed`: a refusal here is a file in use, not a missing right.
            rename_to_policy(&file).map_err(|e| {
                let policy = dir.join(ENTERPRISE_POLICY_FILE);
                let hint = match e.raw_os_error() {
                    Some(IN_USE) => ". A program on this machine, of any user, has it open. Close that program or restart the machine, and run this again",
                    // What older Windows says for both.
                    Some(5) => ". It may be open in a program, or marked read-only",
                    _ => "",
                };
                format!("failed to replace '{}': {e}{hint}", policy.display())
            })
        });
    if written.is_err() {
        // Deletes it when it is closed.
        let _ = set(&file, &1u8, FILE_DISPOSITION_INFORMATION);
    }
    written
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win_private::sys::{is_admin_owned_non_writable, make_private};
    use std::path::PathBuf;

    struct Place {
        root: tempfile::TempDir,
        waylode: PathBuf,
        managed: PathBuf,
        policy: PathBuf,
    }

    /// Makes the folder `name` in `above` with the owner and permissions in `sddl`.
    fn make(above: &Path, name: &str, sddl: &str) -> std::io::Result<()> {
        let above = std::fs::OpenOptions::new()
            .access_mode(FOLDER_ACCESS | SYNCHRONIZE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(above)?;
        let how = Open {
            access: FOLDER_ACCESS,
            share: FILE_SHARE_READ,
            disposition: FILE_CREATE,
            options: FILE_DIRECTORY_FILE,
        };
        open_in(&above, OsStr::new(name), sddl, &how).map(drop)
    }

    /// A stand-in for `ProgramData`, where users can add files and folders.
    /// `None` where this process cannot give a folder to Administrators, which it
    /// can on the machines that run these tests for a pull request.
    fn place() -> Option<Place> {
        let root = tempfile::tempdir().unwrap();
        let sddl = format!("{FOLDER}(A;CI;0x116;;;BU)");
        if let Err(e) = make(root.path(), "ProgramData", &sddl) {
            assert_eq!(e.raw_os_error(), Some(1307), "{e}");
            assert!(std::env::var_os("CI").is_none(), "not elevated: {e}");
            eprintln!("not run: {e}");
            return None;
        }
        let waylode = root.path().join("ProgramData").join("Waylode");
        let managed = waylode.join("managed");
        Some(Place {
            policy: managed.join(ENTERPRISE_POLICY_FILE),
            waylode,
            managed,
            root,
        })
    }

    fn names(dir: &Path) -> Vec<String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect()
    }

    #[test]
    fn what_it_makes_passes_the_check_of_the_reader() {
        let Some(place) = place() else { return };
        for text in ["one", "two"] {
            write(&place.managed, text.as_bytes(), || {}).unwrap();
            assert_eq!(std::fs::read_to_string(&place.policy).unwrap(), text);
            for path in [&place.waylode, &place.managed, &place.policy] {
                assert_eq!(is_admin_owned_non_writable(path), Ok(true), "{path:?}");
            }
        }
        assert_eq!(names(&place.managed), [ENTERPRISE_POLICY_FILE]);
    }

    #[test]
    fn replaces_a_policy_that_is_being_read() {
        let Some(place) = place() else { return };
        write(&place.managed, b"old", || {}).unwrap();
        let _reader = File::open(&place.policy).unwrap();
        write(&place.managed, b"new", || {}).unwrap();
        assert_eq!(std::fs::read_to_string(&place.policy).unwrap(), "new");
    }

    /// Every user may open these folders to read them, and not share that.
    #[test]
    fn a_folder_somebody_holds_open_does_not_keep_a_new_policy_out() {
        let Some(place) = place() else { return };
        write(&place.managed, b"old", || {}).unwrap();
        let base = place.waylode.parent().unwrap();
        for held in [&place.managed, &place.waylode, base] {
            let holder = std::fs::OpenOptions::new()
                .access_mode(FILE_LIST_DIRECTORY | SYNCHRONIZE)
                .share_mode(0)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
                .open(held)
                .unwrap();
            let text = held.display().to_string();
            write(&place.managed, text.as_bytes(), || {}).unwrap();
            drop(holder);
            assert_eq!(std::fs::read_to_string(&place.policy).unwrap(), text);
            assert_eq!(names(&place.managed), [ENTERPRISE_POLICY_FILE]);
        }
    }

    #[test]
    fn a_policy_somebody_holds_open_stays_and_the_reason_is_given() {
        let Some(place) = place() else { return };
        write(&place.managed, b"old", || {}).unwrap();
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&place.policy)
            .unwrap();
        let error = write(&place.managed, b"new", || {}).unwrap_err();
        assert!(error.contains("has it open"), "{error}");
        assert_eq!(names(&place.managed), [ENTERPRISE_POLICY_FILE]);
        drop(holder);
        assert_eq!(std::fs::read_to_string(&place.policy).unwrap(), "old");
        write(&place.managed, b"new", || {}).unwrap();
        assert_eq!(std::fs::read_to_string(&place.policy).unwrap(), "new");
    }

    #[test]
    fn replaces_a_policy_that_is_marked_read_only() {
        let Some(place) = place() else { return };
        write(&place.managed, b"old", || {}).unwrap();
        let mut marked = std::fs::metadata(&place.policy).unwrap().permissions();
        marked.set_readonly(true);
        std::fs::set_permissions(&place.policy, marked).unwrap();
        write(&place.managed, b"new", || {}).unwrap();
        assert_eq!(std::fs::read_to_string(&place.policy).unwrap(), "new");
    }

    #[test]
    fn the_checked_folders_cannot_be_swapped_before_the_write() {
        let Some(place) = place() else { return };
        write(&place.managed, b"old", || {}).unwrap();
        let aside = place.root.path().join("aside");
        write(&place.managed, b"new", || {
            // Even as an administrator, which a user is not.
            assert!(std::fs::rename(&place.waylode, &aside).is_err());
            assert!(std::fs::rename(&place.managed, &aside).is_err());
        })
        .unwrap();
        assert!(!aside.exists());
        assert_eq!(std::fs::read_to_string(&place.policy).unwrap(), "new");
        // It was the open handles that prevented it.
        std::fs::rename(&place.waylode, &aside).unwrap();
    }

    #[test]
    fn a_folder_others_can_change_is_refused_and_not_changed() {
        let Some(place) = place() else { return };
        write(&place.managed, b"old", || {}).unwrap();
        for folder in [&place.managed, &place.waylode] {
            // Gives this process's own user full access.
            make_private(folder).unwrap();
            let before = crate::win_private::sys::of_path(folder).unwrap();
            assert_eq!(is_admin_owned_non_writable(folder), Ok(false));
            let error = write(&place.managed, b"new", || {}).unwrap_err();
            assert!(error.contains("others can change it"), "{error}");
            let after = crate::win_private::sys::of_path(folder).unwrap();
            assert!(before.owner == after.owner && before.dacl == after.dacl);
            assert_eq!(std::fs::read_to_string(&place.policy).unwrap(), "old");
            assert_eq!(names(&place.managed), [ENTERPRISE_POLICY_FILE]);
        }
    }

    #[test]
    fn a_base_folder_whose_contents_others_can_replace_is_refused() {
        let Some(place) = place() else { return };
        let base = place.waylode.parent().unwrap();
        make_private(base).unwrap();
        let error = write(&place.managed, b"new", || {}).unwrap_err();
        assert!(error.contains("others can change it"), "{error}");
        assert!(names(base).is_empty());
    }

    #[test]
    fn a_folder_that_users_cannot_open_is_refused() {
        let Some(place) = place() else { return };
        let admins_only = "O:BAD:P(A;OICI;FA;;;BA)(A;OICI;FA;;;SY)";
        make(place.waylode.parent().unwrap(), "Waylode", admins_only).unwrap();
        let error = write(&place.managed, b"new", || {}).unwrap_err();
        assert!(error.contains("users cannot open"), "{error}");
        assert!(names(&place.waylode).is_empty());
    }

    #[test]
    fn the_new_policy_can_be_read_before_the_installer_closes_it() {
        let Some(place) = place() else { return };
        write(&place.managed, b"old", || {}).unwrap();
        let above = base_folder(place.waylode.parent().unwrap()).unwrap();
        let waylode = folder(&above, &place.waylode).unwrap();
        let managed = folder(&waylode, &place.managed).unwrap();
        let mut file = stage(&managed, "staged").unwrap();
        file.write_all(b"new").unwrap();
        rename_to_policy(&file).unwrap();
        assert_eq!(std::fs::read_to_string(&place.policy).unwrap(), "new");
    }

    #[test]
    fn a_link_is_refused_and_not_followed() {
        let Some(place) = place() else { return };
        let elsewhere = place.root.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        std::os::windows::fs::symlink_dir(&elsewhere, &place.waylode).unwrap();
        let error = write(&place.managed, b"new", || {}).unwrap_err();
        assert!(error.contains("is a link"), "{error}");
        assert!(names(&elsewhere).is_empty());
    }

    #[test]
    fn a_policy_that_cannot_be_replaced_leaves_no_copy() {
        let Some(place) = place() else { return };
        write(&place.managed, b"old", || {}).unwrap();
        std::fs::remove_file(&place.policy).unwrap();
        std::fs::create_dir_all(place.policy.join("in the way")).unwrap();
        assert!(write(&place.managed, b"new", || {}).is_err());
        assert_eq!(names(&place.managed), [ENTERPRISE_POLICY_FILE]);
    }
}
