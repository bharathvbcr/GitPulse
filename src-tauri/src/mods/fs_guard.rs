use super::schema::is_safe_relative_path;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read};
use std::path::{Component, Path, PathBuf};

pub const SYMLINK_DISALLOWED_MSG: &str = "Symlinks are disallowed inside installed mods";

/// Validates a single-segment mod directory name (no path separators, drive
/// prefixes, `.` or `..` segments, or NUL bytes).
pub fn is_valid_folder_name(name: &str) -> bool {
    if !is_safe_relative_path(name) || name.contains('/') {
        return false;
    }
    let mut components = Path::new(name).components();
    matches!(
        (components.next(), components.next()),
        (Some(Component::Normal(_)), None)
    )
}

/// Inspects `path` without following symlinks and rejects it if it is a symlink.
pub fn reject_symlink(path: &Path) -> Result<Metadata, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() {
        return Err(SYMLINK_DISALLOWED_MSG.into());
    }
    Ok(meta)
}

/// Verifies that neither `base` nor any component of `rel` under `base` is a
/// symlink, rejecting any non-normal path component in `rel`.
pub fn ensure_no_symlinks_under(base: &Path, rel: &Path) -> Result<PathBuf, String> {
    reject_symlink(base)?;
    let mut current = base.to_path_buf();
    for component in rel.components() {
        match component {
            Component::Normal(segment) => {
                current.push(segment);
                reject_symlink(&current)?;
            }
            _ => {
                return Err(format!(
                    "Unsafe relative path rejected: '{}'",
                    rel.display()
                ));
            }
        }
    }
    Ok(current)
}

fn open_options_no_follow() -> OpenOptions {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts
}

fn map_open_error(err: io::Error) -> String {
    #[cfg(unix)]
    if err.raw_os_error() == Some(libc::ELOOP) {
        return SYMLINK_DISALLOWED_MSG.into();
    }
    err.to_string()
}

/// Opens a regular file at `base/rel` without following any symlink along `base`
/// or `rel`, enforcing `O_NOFOLLOW` on Unix to close TOCTOU races.
pub fn open_file_no_follow(base: &Path, rel: &Path) -> Result<File, String> {
    let path = ensure_no_symlinks_under(base, rel)?;
    let file = open_options_no_follow()
        .open(&path)
        .map_err(map_open_error)?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err(format!("Expected a regular file at '{}'", rel.display()));
    }
    Ok(file)
}

/// Reads at most `max_bytes + 1` bytes from `base/rel` without following symlinks,
/// so callers can detect oversized files without reading them in full.
pub fn read_capped_no_follow(base: &Path, rel: &Path, max_bytes: usize) -> Result<Vec<u8>, String> {
    let file = open_file_no_follow(base, rel)?;
    let mut bytes = Vec::new();
    file.take(max_bytes as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    Ok(bytes)
}

/// Reads a UTF-8 text file at `base/rel` without following symlinks, rejecting
/// files larger than `max_bytes`.
pub fn read_to_string_capped_no_follow(
    base: &Path,
    rel: &Path,
    max_bytes: usize,
) -> Result<String, String> {
    let bytes = read_capped_no_follow(base, rel, max_bytes)?;
    if bytes.len() > max_bytes {
        return Err(format!(
            "File '{}' exceeds {} byte maximum",
            rel.display(),
            max_bytes
        ));
    }
    String::from_utf8(bytes)
        .map_err(|e| format!("File '{}' is not valid UTF-8: {e}", rel.display()))
}

/// Copies a regular file at `src_base/src_rel` to `dst` without following symlinks
/// on the source path.
pub fn copy_file_no_follow(src_base: &Path, src_rel: &Path, dst: &Path) -> Result<u64, String> {
    let mut src = open_file_no_follow(src_base, src_rel)?;
    let mut dst_file = File::create(dst).map_err(|e| e.to_string())?;
    io::copy(&mut src, &mut dst_file).map_err(|e| e.to_string())
}

/// Removes a single validated mod directory `root/folder_name` after verifying
/// that neither `root` nor `root/folder_name` is a symlink. Missing targets
/// succeed without error.
pub fn remove_folder_no_symlinks(root: &Path, folder_name: &str) -> Result<(), String> {
    if !is_valid_folder_name(folder_name) {
        return Err("Invalid mod folder name".into());
    }
    match fs::symlink_metadata(root) {
        Ok(meta) if meta.file_type().is_symlink() => return Err(SYMLINK_DISALLOWED_MSG.into()),
        Ok(_) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e.to_string()),
    }
    let target = root.join(folder_name);
    match fs::symlink_metadata(&target) {
        Ok(meta) => {
            if meta.file_type().is_symlink() {
                return Err(SYMLINK_DISALLOWED_MSG.into());
            }
            if !meta.is_dir() {
                return Err(format!("Mod target '{folder_name}' is not a directory"));
            }
            fs::remove_dir_all(&target).map_err(|e| e.to_string())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_folder_name_accepts_single_normal_segments_and_rejects_traversal() {
        for ok in ["my-mod", "theme_v2", "MyMod Copy", "mod.1"] {
            assert!(is_valid_folder_name(ok), "{ok:?} should be valid");
        }
        for bad in [
            "",
            ".",
            "..",
            "a/b",
            "a\\b",
            "/etc",
            "C:mod",
            "C:/mod",
            "mod:stream",
            "../escape",
            "a\0b",
        ] {
            assert!(!is_valid_folder_name(bad), "{bad:?} should be rejected");
        }
    }

    #[cfg(unix)]
    #[test]
    fn rejects_symlinked_directory_manifest_nested_css_and_remove_target() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("secret.txt"), "top-secret").unwrap();
        fs::write(outside.join("manifest.json"), "{}").unwrap();
        fs::write(outside.join("theme.css"), ".gp-card { color: red }").unwrap();

        let mods_root = tmp.path().join("mods");
        fs::create_dir_all(&mods_root).unwrap();

        // 1. Symlinked mod directory
        let linked_dir = mods_root.join("linked-mod");
        symlink(&outside, &linked_dir).unwrap();
        let err = ensure_no_symlinks_under(&mods_root, Path::new("linked-mod")).unwrap_err();
        assert!(err.contains("Symlinks"), "{err}");

        // 2. remove_folder_no_symlinks refuses symlink target and leaves outside untouched
        let err = remove_folder_no_symlinks(&mods_root, "linked-mod").unwrap_err();
        assert!(err.contains("Symlinks"), "{err}");
        assert!(outside.join("secret.txt").exists());

        // 3. Real mod dir with symlinked manifest.json
        let mod_dir = mods_root.join("real-mod");
        fs::create_dir_all(&mod_dir).unwrap();
        symlink(outside.join("manifest.json"), mod_dir.join("manifest.json")).unwrap();
        let err = read_to_string_capped_no_follow(&mod_dir, Path::new("manifest.json"), 4096)
            .unwrap_err();
        assert!(err.contains("Symlinks"), "{err}");

        // 4. Nested CSS subpath where intermediate directory is a symlink
        symlink(&outside, mod_dir.join("styles")).unwrap();
        let err = read_capped_no_follow(&mod_dir, Path::new("styles/theme.css"), 4096).unwrap_err();
        assert!(err.contains("Symlinks"), "{err}");

        // 5. Nested CSS subpath where leaf file is a symlink
        fs::create_dir_all(mod_dir.join("real-styles")).unwrap();
        symlink(
            outside.join("theme.css"),
            mod_dir.join("real-styles/theme.css"),
        )
        .unwrap();
        let err =
            read_capped_no_follow(&mod_dir, Path::new("real-styles/theme.css"), 4096).unwrap_err();
        assert!(err.contains("Symlinks"), "{err}");
    }
}
