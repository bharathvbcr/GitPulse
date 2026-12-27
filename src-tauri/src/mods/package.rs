// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::schema::{
    is_safe_relative_path, validate_manifest_json, ModManifest, MAX_MOD_MANIFEST_BYTES,
};
use crate::engine::git_writer::{CloneOptions, GitWriter};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

const MAX_ARCHIVE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_ARCHIVE_ENTRIES: usize = 64;
const MAX_UNCOMPRESSED_BYTES: usize = 2 * 1024 * 1024;
const MAX_TREE_ENTRIES: usize = 512;

/// Pure-Rust stored-ZIP (.wmod) extractor with bomb guards: enforces max entry
/// count, max total uncompressed size, method=0 (stored), no `..` traversal,
/// and no symlinks.
fn extract_stored_zip(archive_path: &Path, dest_dir: &Path) -> Result<(), String> {
    let meta = fs::metadata(archive_path).map_err(|e| e.to_string())?;
    if meta.len() > MAX_ARCHIVE_BYTES {
        return Err(format!(
            "Archive exceeds {MAX_ARCHIVE_BYTES} byte size limit"
        ));
    }
    let data = fs::read(archive_path).map_err(|e| e.to_string())?;
    let mut offset = 0usize;
    let mut count = 0usize;
    let mut total_uncompressed = 0usize;

    while offset + 30 <= data.len() {
        let sig = &data[offset..offset + 4];
        if sig == [0x50, 0x4b, 0x01, 0x02] || sig == [0x50, 0x4b, 0x05, 0x06] {
            break; // reached central directory / EOCD
        }
        if sig != [0x50, 0x4b, 0x03, 0x04] {
            return Err("Invalid ZIP/wmod local file header signature".into());
        }
        count += 1;
        if count > MAX_ARCHIVE_ENTRIES {
            return Err("Archive exceeds maximum entry count (64)".into());
        }

        let flags = u16::from_le_bytes([data[offset + 6], data[offset + 7]]);
        let method = u16::from_le_bytes([data[offset + 8], data[offset + 9]]);
        let compressed_size = u32::from_le_bytes([
            data[offset + 18],
            data[offset + 19],
            data[offset + 20],
            data[offset + 21],
        ]) as usize;
        let uncompressed_size = u32::from_le_bytes([
            data[offset + 22],
            data[offset + 23],
            data[offset + 24],
            data[offset + 25],
        ]) as usize;
        let name_len = u16::from_le_bytes([data[offset + 26], data[offset + 27]]) as usize;
        let extra_len = u16::from_le_bytes([data[offset + 28], data[offset + 29]]) as usize;

        if (flags & 0x08) != 0 {
            return Err("Streaming data-descriptor ZIP entries are not supported".into());
        }
        if method != 0 {
            return Err(format!(
                "Unsupported ZIP compression method {method}; store .wmod entries uncompressed (method 0) or unpack before installing"
            ));
        }

        let header_end = offset + 30;
        let name_end = header_end
            .checked_add(name_len)
            .and_then(|v| v.checked_add(extra_len))
            .ok_or_else(|| "Corrupt ZIP entry bounds".to_string())?;
        if name_end > data.len() {
            return Err("Truncated ZIP entry header".into());
        }
        let name = std::str::from_utf8(&data[header_end..header_end + name_len])
            .map_err(|_| "Non-UTF-8 entry name in archive".to_string())?;
        let payload_end = name_end
            .checked_add(compressed_size)
            .ok_or_else(|| "Archive payload overflow".to_string())?;
        if payload_end > data.len() {
            return Err("Truncated ZIP payload".into());
        }

        total_uncompressed = total_uncompressed
            .checked_add(uncompressed_size)
            .ok_or_else(|| "Archive uncompressed size overflow".to_string())?;
        if total_uncompressed > MAX_UNCOMPRESSED_BYTES || compressed_size != uncompressed_size {
            return Err("Archive exceeds uncompressed size safety budget".into());
        }

        let clean_name = name.trim_end_matches('/');
        if !clean_name.is_empty() {
            if !is_safe_relative_path(clean_name) {
                return Err(format!("Unsafe archive path rejected: '{name}'"));
            }
            let target = dest_dir.join(clean_name);
            // Belt and braces behind the name check: whatever a host's `join`
            // makes of the name, nothing is written outside the staging dir.
            if !target.starts_with(dest_dir) {
                return Err(format!("Unsafe archive path rejected: '{name}'"));
            }
            if name.ends_with('/') {
                fs::create_dir_all(&target).map_err(|e| e.to_string())?;
            } else {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
                }
                fs::write(&target, &data[name_end..payload_end]).map_err(|e| e.to_string())?;
            }
        }
        offset = payload_end;
    }

    if count == 0 {
        return Err("Archive contains no entries".into());
    }
    Ok(())
}

fn copy_dir_no_symlinks(
    src: &Path,
    dst: &Path,
    depth: usize,
    total_bytes: &mut usize,
) -> Result<(), String> {
    if depth > 6 {
        return Err("Mod directory nesting exceeds maximum depth (6)".into());
    }
    fs::create_dir_all(dst).map_err(|e| e.to_string())?;
    for entry in fs::read_dir(src).map_err(|e| e.to_string())? {
        let entry = entry.map_err(|e| e.to_string())?;
        let meta = entry.metadata().map_err(|e| e.to_string())?;
        if meta.file_type().is_symlink() {
            return Err("Symlinks are disallowed inside installed mods".into());
        }
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == ".git" {
            continue;
        }
        let target = dst.join(&name);
        if meta.is_dir() {
            copy_dir_no_symlinks(&entry.path(), &target, depth + 1, total_bytes)?;
        } else {
            *total_bytes = total_bytes.saturating_add(meta.len() as usize);
            if *total_bytes > MAX_UNCOMPRESSED_BYTES {
                return Err("Mod directory exceeds 2 MiB size limit".into());
            }
            fs::copy(entry.path(), target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

struct StageDir(std::path::PathBuf);

impl StageDir {
    fn create_in(parent: &Path) -> Result<Self, String> {
        static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = parent.join(format!(".staging-{}-{id}", std::process::id()));
        if dir.exists() {
            let _ = fs::remove_dir_all(&dir);
        }
        fs::create_dir(&dir).map_err(|e| e.to_string())?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for StageDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Opens a mod's file and says how long it is. Rejects symlinks, FIFOs, device
/// nodes, and directories before calling `open`, so special files cannot block
/// the thread.
pub(super) fn open_regular_file(path: &Path) -> std::io::Result<(fs::File, u64)> {
    let meta = fs::symlink_metadata(path)?;
    let file_type = meta.file_type();
    if file_type.is_symlink() {
        return Err(std::io::Error::other(
            "Symlinks are disallowed inside installed mods",
        ));
    }
    if !file_type.is_file() {
        return Err(std::io::Error::other(format!(
            "Mod files must be regular files: '{}'",
            path.display()
        )));
    }
    let mut open_opts = fs::OpenOptions::new();
    open_opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        open_opts.custom_flags(libc::O_NOFOLLOW);
    }
    Ok((open_opts.open(path)?, meta.len()))
}

/// Reads a regular UTF-8 file without following symlinks and without allocating
/// more than `max_bytes + 1` bytes.
pub(super) fn read_bounded_regular_file(
    path: &Path,
    max_bytes: usize,
    missing_error: Option<&str>,
) -> Result<String, String> {
    let (file, len) = match open_regular_file(path) {
        Ok(opened) => opened,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(missing_error
                .map(str::to_string)
                .unwrap_or_else(|| e.to_string()));
        }
        Err(e) => return Err(e.to_string()),
    };
    if len > max_bytes as u64 {
        return Err(format!(
            "Manifest exceeds {max_bytes} byte maximum ({len} bytes)"
        ));
    }
    let mut buf = Vec::new();
    file.take((max_bytes as u64).saturating_add(1))
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    if buf.len() > max_bytes {
        return Err(format!("Manifest exceeds {max_bytes} byte maximum"));
    }
    String::from_utf8(buf).map_err(|e| format!("Mod manifest is not valid UTF-8: {e}"))
}

pub fn install_mod_from_source(source: &str, mods_root: &Path) -> Result<ModManifest, String> {
    fs::create_dir_all(mods_root).map_err(|e| e.to_string())?;
    let staging = StageDir::create_in(mods_root)?;
    let stage_path = staging.path();

    let trimmed = source.trim();
    // Where the package's files are once fetched: the staging directory for a
    // local source, the clone inside it for a repository.
    let mut content_root: PathBuf = stage_path.to_path_buf();
    if trimmed.starts_with("https://") {
        // The repository's guarded git seam: the URL is validated, git runs
        // through `engine::process` with a scrubbed environment, a deadline and
        // an output cap, and the clone is published only when it succeeded.
        // Submodules are never fetched, and Git LFS objects are not smudged in
        // (GIT_LFS_SKIP_SMUDGE=1 reaches git through the guarded seam). A
        // repository that asks for LFS (a `filter=lfs` attribute) is also
        // refused after the clone by `check_tree_budget`.
        let options = CloneOptions {
            depth: Some(1),
            recurse_submodules: false,
            skip_lfs_smudge: true,
            ..CloneOptions::default()
        };
        let cloned = GitWriter::clone_repo_with(
            trimmed,
            &stage_path.to_string_lossy(),
            &options,
            &mut |_| {},
        )
        .map_err(|error| format!("git clone failed: {}", error.into_message()))?;
        content_root = PathBuf::from(cloned);
    } else {
        let src_path = Path::new(trimmed);
        if !src_path.exists() {
            return Err(format!("Mod source path does not exist: '{trimmed}'"));
        }
        if src_path.is_dir() {
            let mut total = 0usize;
            copy_dir_no_symlinks(src_path, stage_path, 0, &mut total)?;
        } else if trimmed.ends_with(".json") {
            let raw = read_bounded_regular_file(src_path, MAX_MOD_MANIFEST_BYTES, None)?;
            fs::write(stage_path.join("manifest.json"), raw).map_err(|e| e.to_string())?;
        } else if trimmed.ends_with(".wmod") || trimmed.ends_with(".zip") {
            extract_stored_zip(src_path, stage_path)?;
        } else {
            return Err(
                "Unsupported mod source (expected directory, .json, .wmod/.zip, or https:// repo)"
                    .into(),
            );
        }
    }

    check_tree_budget(&content_root)?;

    let manifest_path = content_root.join("manifest.json");
    let raw = read_bounded_regular_file(
        &manifest_path,
        MAX_MOD_MANIFEST_BYTES,
        Some("Mod package must contain a root manifest.json"),
    )?;
    let manifest = validate_manifest_json(&raw).map_err(|errs| errs.join("; "))?;

    publish_dir(&content_root, &mods_root.join(&manifest.id))?;
    Ok(manifest)
}

/// Refuses a fetched tree before any of it is copied: more entries or bytes
/// than a declarative mod can need, a symlink, a submodule, or a Git LFS
/// filter. `.git` is not part of the package and is not counted.
fn check_tree_budget(root: &Path) -> Result<(), String> {
    fn walk(dir: &Path, depth: usize, entries: &mut usize, bytes: &mut u64) -> Result<(), String> {
        if depth > 6 {
            return Err("Mod directory nesting exceeds maximum depth (6)".into());
        }
        for entry in fs::read_dir(dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let name = entry.file_name();
            if name == ".git" {
                continue;
            }
            let meta = entry.metadata().map_err(|e| e.to_string())?;
            if meta.file_type().is_symlink() {
                return Err("Symlinks are disallowed inside installed mods".into());
            }
            *entries += 1;
            if *entries > MAX_TREE_ENTRIES {
                return Err(format!("Mod has more than {MAX_TREE_ENTRIES} files"));
            }
            if meta.is_dir() {
                walk(&entry.path(), depth + 1, entries, bytes)?;
            } else {
                *bytes = bytes.saturating_add(meta.len());
                if *bytes > MAX_UNCOMPRESSED_BYTES as u64 {
                    return Err("Mod directory exceeds 2 MiB size limit".into());
                }
                if name == ".gitmodules" {
                    return Err("Mods may not use Git submodules".into());
                }
                if name == ".gitattributes" {
                    let text = fs::read_to_string(entry.path()).unwrap_or_default();
                    if text.to_ascii_lowercase().contains("filter=lfs") {
                        return Err("Mods may not use Git LFS".into());
                    }
                }
            }
        }
        Ok(())
    }
    walk(root, 0, &mut 0, &mut 0)
}

/// Puts `content_root` at `final_dir` without ever leaving `final_dir` empty:
/// the copy lands in a sibling directory first, and only a complete copy is
/// renamed over the old one. When anything fails the old install is untouched.
fn publish_dir(content_root: &Path, final_dir: &Path) -> Result<(), String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let parent = final_dir.parent().ok_or("Mod directory has no parent")?;
    let name = final_dir
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or("Mod directory has no name")?;
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tag = format!("{name}-{}-{n}", std::process::id());
    let incoming = parent.join(format!(".incoming-{tag}"));
    let previous = parent.join(format!(".previous-{tag}"));
    let _ = fs::remove_dir_all(&incoming);

    let mut copied = 0usize;
    if let Err(error) = copy_dir_no_symlinks(content_root, &incoming, 0, &mut copied) {
        let _ = fs::remove_dir_all(&incoming);
        return Err(error);
    }
    let had_old = final_dir.exists();
    if had_old {
        if let Err(error) = fs::rename(final_dir, &previous) {
            let _ = fs::remove_dir_all(&incoming);
            return Err(format!("Cannot replace the installed mod: {error}"));
        }
    }
    if let Err(error) = fs::rename(&incoming, final_dir) {
        if had_old {
            let _ = fs::rename(&previous, final_dir);
        }
        let _ = fs::remove_dir_all(&incoming);
        return Err(format!("Cannot install the mod: {error}"));
    }
    if had_old {
        let _ = fs::remove_dir_all(&previous);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::schema::MOD_SCHEMA_ID;

    #[test]
    fn a_malformed_repository_url_is_refused_by_the_clone_seam_before_any_spawn() {
        let tmp = tempfile::tempdir().unwrap();
        let mods_root = tmp.path().join("mods");
        let error = install_mod_from_source("https://example.invalid/x\ny", &mods_root)
            .expect_err("a control character in the URL must be refused");
        assert!(error.contains("Invalid clone URL"), "{error}");
        assert!(!mods_root.join("x").exists());
    }

    /// One stored (method 0) ZIP local entry.
    fn stored_entry(name: &str, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0x50, 0x4b, 0x03, 0x04];
        out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]); // version, flags, method, time, date
        out.extend_from_slice(&[0; 4]); // crc is not checked by the extractor
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(payload);
        out
    }

    #[test]
    fn a_drive_qualified_archive_entry_is_refused_before_anything_is_written() {
        // Windows `Path::join` discards the base for `C:/x`, so the entry would
        // land anywhere. The refusal must hold on every host.
        for name in ["C:/x.txt", "C:x.txt", "dir/a:b", "\\\\?\\C:\\x"] {
            let tmp = tempfile::tempdir().unwrap();
            let archive = tmp.path().join("evil.wmod");
            fs::write(&archive, stored_entry(name, b"pwn")).unwrap();
            let dest = tmp.path().join("stage");
            fs::create_dir_all(&dest).unwrap();
            let err = extract_stored_zip(&archive, &dest)
                .expect_err("a drive-qualified entry name must be refused");
            assert!(err.contains("Unsafe archive path"), "{name:?}: {err}");
            assert_eq!(fs::read_dir(&dest).unwrap().count(), 0, "{name:?}");
        }
    }

    #[test]
    fn installs_valid_single_json_manifest_mod() {
        let tmp = tempfile::tempdir().unwrap();
        let src_json = tmp.path().join("nord.waylode-mod.json");
        let manifest = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "nord-clean",
            "name": "Nord Clean",
            "version": "1.0.0",
            "tier": 1
        });
        fs::write(&src_json, serde_json::to_string(&manifest).unwrap()).unwrap();
        let mods_root = tmp.path().join("mods");
        let installed = install_mod_from_source(src_json.to_str().unwrap(), &mods_root).unwrap();
        assert_eq!(installed.id, "nord-clean");
        assert!(mods_root.join("nord-clean/manifest.json").exists());
    }

    fn write_mod_dir(root: &Path, name: &str, css: &str) -> PathBuf {
        let dir = root.join(name);
        fs::create_dir_all(&dir).unwrap();
        let manifest = serde_json::json!({
            "schema": MOD_SCHEMA_ID, "id": "keeper", "name": "Keeper",
            "version": "1.0.0", "css_file": "theme.css"
        });
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(dir.join("theme.css"), css).unwrap();
        dir
    }

    fn leftovers(mods_root: &Path) -> Vec<String> {
        fs::read_dir(mods_root)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".incoming-") || n.starts_with(".previous-"))
            .collect()
    }

    #[test]
    fn a_reinstall_replaces_the_old_copy_and_leaves_no_temporary_directories() {
        let tmp = tempfile::tempdir().unwrap();
        let mods_root = tmp.path().join("mods");
        let v1 = write_mod_dir(tmp.path(), "src-v1", ".gp-card { color: red }");
        install_mod_from_source(v1.to_str().unwrap(), &mods_root).unwrap();
        let v2 = write_mod_dir(tmp.path(), "src-v2", ".gp-card { color: blue }");
        install_mod_from_source(v2.to_str().unwrap(), &mods_root).unwrap();
        let css = fs::read_to_string(mods_root.join("keeper/theme.css")).unwrap();
        assert!(css.contains("blue"));
        assert!(leftovers(&mods_root).is_empty());
    }

    #[test]
    fn a_failed_reinstall_keeps_the_old_install() {
        let tmp = tempfile::tempdir().unwrap();
        let mods_root = tmp.path().join("mods");
        let v1 = write_mod_dir(tmp.path(), "src-v1", ".gp-card { color: red }");
        install_mod_from_source(v1.to_str().unwrap(), &mods_root).unwrap();

        // Too big: refused before anything of the old install is touched.
        let big = write_mod_dir(tmp.path(), "src-big", ".gp-card { color: blue }");
        fs::write(big.join("blob.bin"), vec![0u8; 3 * 1024 * 1024]).unwrap();
        let error = install_mod_from_source(big.to_str().unwrap(), &mods_root).unwrap_err();
        assert!(error.contains("2 MiB"), "{error}");

        // A copy that fails part way (a symlink) must not cost the old copy.
        #[cfg(unix)]
        {
            let linked = write_mod_dir(tmp.path(), "src-link", ".gp-card { color: blue }");
            std::os::unix::fs::symlink("/etc/hosts", linked.join("evil")).unwrap();
            let error = install_mod_from_source(linked.to_str().unwrap(), &mods_root).unwrap_err();
            assert!(error.contains("Symlinks"), "{error}");
        }
        let css = fs::read_to_string(mods_root.join("keeper/theme.css")).unwrap();
        assert!(css.contains("red"), "the old install survived");
        assert!(mods_root.join("keeper/manifest.json").exists());
        assert!(leftovers(&mods_root).is_empty());
    }

    #[test]
    fn publish_dir_restores_the_old_copy_when_the_swap_cannot_complete() {
        let tmp = tempfile::tempdir().unwrap();
        let old = tmp.path().join("mods/keeper");
        fs::create_dir_all(&old).unwrap();
        fs::write(old.join("manifest.json"), "old").unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(&src).unwrap();
        fs::write(src.join("manifest.json"), "new").unwrap();
        // A source that vanished mid-install fails the copy, not the swap.
        let missing = tmp.path().join("gone");
        assert!(publish_dir(&missing, &old).is_err());
        assert_eq!(
            fs::read_to_string(old.join("manifest.json")).unwrap(),
            "old"
        );
        publish_dir(&src, &old).unwrap();
        assert_eq!(
            fs::read_to_string(old.join("manifest.json")).unwrap(),
            "new"
        );
    }

    #[test]
    fn a_fetched_tree_with_submodules_lfs_or_too_many_files_is_refused_before_copying() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::write(sub.join(".gitmodules"), "[submodule \"x\"]").unwrap();
        assert!(check_tree_budget(&sub).unwrap_err().contains("submodules"));

        let lfs = tmp.path().join("lfs");
        fs::create_dir_all(&lfs).unwrap();
        fs::write(lfs.join(".gitattributes"), "*.css FILTER=LFS diff=lfs").unwrap();
        assert!(check_tree_budget(&lfs).unwrap_err().contains("LFS"));

        let many = tmp.path().join("many");
        fs::create_dir_all(&many).unwrap();
        for i in 0..=MAX_TREE_ENTRIES {
            fs::write(many.join(format!("f{i}.txt")), "x").unwrap();
        }
        assert!(check_tree_budget(&many).unwrap_err().contains("more than"));

        // .git is not part of the package: neither counted nor measured.
        let ok = tmp.path().join("ok");
        fs::create_dir_all(ok.join(".git")).unwrap();
        fs::write(ok.join(".git/pack"), vec![0u8; 3 * 1024 * 1024]).unwrap();
        fs::write(ok.join("manifest.json"), "{}").unwrap();
        check_tree_budget(&ok).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlinked_manifest_json_is_rejected_before_reading() {
        let tmp = tempfile::tempdir().unwrap();
        let mods_root = tmp.path().join("mods");
        let target_manifest = tmp.path().join("outside.json");
        let manifest = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "symlink-mod",
            "name": "Symlink Mod",
            "version": "1.0.0",
            "tier": 1
        });
        fs::write(&target_manifest, manifest.to_string()).unwrap();

        // Directory with a symlinked manifest.json.
        let dir = tmp.path().join("symlink-dir");
        fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(&target_manifest, dir.join("manifest.json")).unwrap();
        let err = install_mod_from_source(dir.to_str().unwrap(), &mods_root).unwrap_err();
        assert!(err.contains("Symlinks"), "{err}");

        // Direct bounded reader check on both live and dangling symlinks.
        let err =
            read_bounded_regular_file(&dir.join("manifest.json"), MAX_MOD_MANIFEST_BYTES, None)
                .unwrap_err();
        assert!(err.contains("Symlinks"), "{err}");

        let dangling = tmp.path().join("dangling.json");
        std::os::unix::fs::symlink(tmp.path().join("does-not-exist.json"), &dangling).unwrap();
        let err = read_bounded_regular_file(&dangling, MAX_MOD_MANIFEST_BYTES, None).unwrap_err();
        assert!(err.contains("Symlinks"), "{err}");

        // Local .json source that is a symlink to a valid manifest.
        let linked_json = tmp.path().join("linked.json");
        std::os::unix::fs::symlink(&target_manifest, &linked_json).unwrap();
        let err = install_mod_from_source(linked_json.to_str().unwrap(), &mods_root).unwrap_err();
        assert!(err.contains("Symlinks"), "{err}");
    }

    #[test]
    fn oversized_manifest_json_in_directory_is_rejected_by_bounded_read() {
        let tmp = tempfile::tempdir().unwrap();
        let mods_root = tmp.path().join("mods");
        let dir = tmp.path().join("oversized-dir");
        fs::create_dir_all(&dir).unwrap();
        // Exceeds MAX_MOD_MANIFEST_BYTES (256 KiB) while staying under the 2 MiB tree budget.
        // Not UTF-8, so only a check made before the content is decoded names the size.
        let oversized = vec![0xff; MAX_MOD_MANIFEST_BYTES + 1];
        fs::write(dir.join("manifest.json"), &oversized).unwrap();

        let err = install_mod_from_source(dir.to_str().unwrap(), &mods_root).unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
        assert!(err.contains(&MAX_MOD_MANIFEST_BYTES.to_string()), "{err}");
    }

    #[test]
    fn oversized_local_json_source_is_rejected_before_reading() {
        let tmp = tempfile::tempdir().unwrap();
        let mods_root = tmp.path().join("mods");
        let big_json = tmp.path().join("huge.waylode-mod.json");
        let oversized = vec![0xff; MAX_MOD_MANIFEST_BYTES + 1];
        fs::write(&big_json, &oversized).unwrap();

        let err = install_mod_from_source(big_json.to_str().unwrap(), &mods_root).unwrap_err();
        assert!(err.contains("exceeds"), "{err}");
        assert!(err.contains(&MAX_MOD_MANIFEST_BYTES.to_string()), "{err}");
    }
}
