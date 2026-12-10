use super::bundle::{parse_stored_zip_entries, publish_bundle};
use super::css_sanitizer::MAX_MOD_CSS_BYTES;
use super::schema::{
    is_safe_relative_path, validate_manifest_json, ModManifest, MAX_MOD_MANIFEST_BYTES,
};
use crate::engine::git_cli::git_bytes_capped;
use crate::engine::git_writer::{CloneOptions, GitWriter};
use crate::fs_entry::{read_bounded_nofollow, BoundedRead};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

const MAX_ARCHIVE_BYTES: usize = 2 * 1024 * 1024;
const MAX_UNCOMPRESSED_BYTES: usize = 2 * 1024 * 1024;
const MAX_TREE_ENTRIES: usize = 512;
const MAX_LS_TREE_OUTPUT_BYTES: usize = 512 * 1024;

/// Validated mod payload ready to be sealed into a canonical `.wmod` bundle.
pub struct PreparedMod {
    pub manifest: ModManifest,
    pub manifest_raw: String,
    pub css: Option<(String, Vec<u8>)>,
}

struct StageDir(PathBuf);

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

fn map_bounded_read_error(err: BoundedRead, label: &str, cap_msg: &str) -> String {
    match err {
        BoundedRead::TooLarge | BoundedRead::Grew => cap_msg.to_string(),
        BoundedRead::NotRegular => {
            format!("Symlinks and non-regular files are disallowed inside installed mods ({label})")
        }
        BoundedRead::Io(e) => {
            #[cfg(unix)]
            if e.raw_os_error() == Some(libc::ELOOP) {
                return "Symlinks are disallowed inside installed mods".into();
            }
            format!("Cannot read {label}: {e}")
        }
    }
}

/// Ensures every intermediate component of `rel` under `root` is a real
/// directory (never a symlink) and reads the leaf via `read_bounded_nofollow`.
fn read_relative_file_nofollow(
    root: &Path,
    rel: &str,
    cap: usize,
    label: &str,
    cap_msg: &str,
) -> Result<Vec<u8>, String> {
    if !is_safe_relative_path(rel) {
        return Err(format!("Unsafe relative path rejected: '{rel}'"));
    }
    let mut cur = root.to_path_buf();
    let segments: Vec<&str> = rel.split('/').collect();
    for seg in &segments[..segments.len().saturating_sub(1)] {
        cur.push(seg);
        let meta = fs::symlink_metadata(&cur)
            .map_err(|e| format!("Cannot inspect path component '{seg}' for {label}: {e}"))?;
        if meta.file_type().is_symlink() {
            return Err("Symlinks are disallowed inside installed mods".into());
        }
        if !meta.is_dir() {
            return Err(format!("Expected directory at '{seg}' for {label}"));
        }
    }
    cur.push(segments[segments.len() - 1]);
    read_bounded_nofollow(&cur, cap).map_err(|err| map_bounded_read_error(err, label, cap_msg))
}

/// Refuses a local directory tree before reading its mod payload: more entries
/// or bytes than a declarative mod can need, a symlink, a submodule, or a Git
/// LFS filter. `.git` is not part of the package and is not counted.
fn check_tree_budget(root: &Path) -> Result<(), String> {
    let root_meta = fs::symlink_metadata(root).map_err(|e| e.to_string())?;
    if root_meta.file_type().is_symlink() {
        return Err("Symlinks are disallowed inside installed mods".into());
    }
    if !root_meta.is_dir() {
        return Err("Mod source directory is not a directory".into());
    }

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
            let file_type = entry.file_type().map_err(|e| e.to_string())?;
            if file_type.is_symlink() {
                return Err("Symlinks are disallowed inside installed mods".into());
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
            if meta.file_type().is_symlink() {
                return Err("Symlinks are disallowed inside installed mods".into());
            }
            *entries += 1;
            if *entries > MAX_TREE_ENTRIES {
                return Err(format!("Mod has more than {MAX_TREE_ENTRIES} files"));
            }
            if meta.is_dir() {
                walk(&path, depth + 1, entries, bytes)?;
            } else if meta.is_file() {
                *bytes = bytes.saturating_add(meta.len());
                if *bytes > MAX_UNCOMPRESSED_BYTES as u64 {
                    return Err("Mod directory exceeds 2 MiB size limit".into());
                }
                if name == ".gitmodules" {
                    return Err("Mods may not use Git submodules".into());
                }
                if name == ".gitattributes" {
                    let raw =
                        read_bounded_nofollow(&path, MAX_MOD_MANIFEST_BYTES).map_err(|err| {
                            map_bounded_read_error(
                                err,
                                ".gitattributes",
                                "Mod .gitattributes exceeds size limit",
                            )
                        })?;
                    let text = String::from_utf8_lossy(&raw);
                    if text.to_ascii_lowercase().contains("filter=lfs") {
                        return Err("Mods may not use Git LFS".into());
                    }
                }
            } else {
                return Err("Non-regular files are disallowed inside installed mods".into());
            }
        }
        Ok(())
    }
    walk(root, 0, &mut 0, &mut 0)
}

/// Validates and reads a mod from a local directory using bounded nofollow I/O.
/// Shared by `install_mod_from_source` and legacy unpacked directory migration.
pub fn read_mod_from_local_dir(dir: &Path) -> Result<PreparedMod, String> {
    check_tree_budget(dir)?;
    let manifest_bytes = read_relative_file_nofollow(
        dir,
        "manifest.json",
        MAX_MOD_MANIFEST_BYTES,
        "manifest.json",
        &format!("Manifest exceeds {MAX_MOD_MANIFEST_BYTES} byte maximum"),
    )
    .map_err(|err| {
        if err.contains("No such file") || err.contains("not found") || err.contains("cannot find")
        {
            "Mod package must contain a root manifest.json".to_string()
        } else {
            err
        }
    })?;
    let manifest_raw = String::from_utf8(manifest_bytes)
        .map_err(|_| "Mod manifest.json is not valid UTF-8".to_string())?;
    let manifest = validate_manifest_json(&manifest_raw).map_err(|errs| errs.join("; "))?;

    let css = match manifest.css_file.as_deref() {
        Some(rel) => {
            let bytes = read_relative_file_nofollow(
                dir,
                rel,
                MAX_MOD_CSS_BYTES,
                rel,
                "Mod CSS file exceeds 64 KiB limit",
            )?;
            Some((rel.to_string(), bytes))
        }
        None => None,
    };

    Ok(PreparedMod {
        manifest,
        manifest_raw,
        css,
    })
}

fn read_mod_from_json_file(src_path: &Path) -> Result<PreparedMod, String> {
    let manifest_bytes =
        read_bounded_nofollow(src_path, MAX_MOD_MANIFEST_BYTES).map_err(|err| {
            map_bounded_read_error(
                err,
                "manifest.json",
                &format!("Manifest exceeds {MAX_MOD_MANIFEST_BYTES} byte maximum"),
            )
        })?;
    let manifest_raw = String::from_utf8(manifest_bytes)
        .map_err(|_| "Mod manifest.json is not valid UTF-8".to_string())?;
    let manifest = validate_manifest_json(&manifest_raw).map_err(|errs| errs.join("; "))?;
    if let Some(rel) = &manifest.css_file {
        return Err(format!(
            "Standalone .json mod cannot reference css_file '{rel}'; install a directory or .wmod bundle"
        ));
    }
    Ok(PreparedMod {
        manifest,
        manifest_raw,
        css: None,
    })
}

fn read_mod_from_archive_file(src_path: &Path) -> Result<PreparedMod, String> {
    let data = read_bounded_nofollow(src_path, MAX_ARCHIVE_BYTES).map_err(|err| {
        map_bounded_read_error(
            err,
            "archive",
            &format!("Archive exceeds {MAX_ARCHIVE_BYTES} byte size limit"),
        )
    })?;
    let mut entries = parse_stored_zip_entries(&data, MAX_UNCOMPRESSED_BYTES)?;

    for (path, payload) in &entries {
        let depth = path.matches('/').count();
        if depth > 6 {
            return Err("Mod directory nesting exceeds maximum depth (6)".into());
        }
        if path == ".gitmodules" || path.ends_with("/.gitmodules") {
            return Err("Mods may not use Git submodules".into());
        }
        if path == ".gitattributes" || path.ends_with("/.gitattributes") {
            let text = String::from_utf8_lossy(payload);
            if text.to_ascii_lowercase().contains("filter=lfs") {
                return Err("Mods may not use Git LFS".into());
            }
        }
    }

    let manifest_bytes = entries
        .remove("manifest.json")
        .ok_or_else(|| "Mod package must contain a root manifest.json".to_string())?;
    if manifest_bytes.len() > MAX_MOD_MANIFEST_BYTES {
        return Err(format!(
            "Manifest exceeds {} byte maximum ({} bytes)",
            MAX_MOD_MANIFEST_BYTES,
            manifest_bytes.len()
        ));
    }
    let manifest_raw = String::from_utf8(manifest_bytes)
        .map_err(|_| "Mod manifest.json is not valid UTF-8".to_string())?;
    let manifest = validate_manifest_json(&manifest_raw).map_err(|errs| errs.join("; "))?;

    let css = match manifest.css_file.as_deref() {
        Some(rel) => {
            let bytes = entries
                .remove(rel)
                .ok_or_else(|| format!("Missing mod CSS file '{rel}' in archive"))?;
            if bytes.len() > MAX_MOD_CSS_BYTES {
                return Err("Mod CSS file exceeds 64 KiB limit".into());
            }
            Some((rel.to_string(), bytes))
        }
        None => None,
    };

    Ok(PreparedMod {
        manifest,
        manifest_raw,
        css,
    })
}

struct GitTreeBlob {
    oid: String,
    size: u64,
}

/// Inspects `HEAD` of a `--no-checkout` Git repository via `git ls-tree -r -l -z HEAD`
/// and reads `.gitattributes`, `manifest.json`, and optional `css_file` directly
/// from Git object storage via bounded `git cat-file` calls without ever checking
/// out a working tree.
fn read_mod_from_git_repo(repo_dir: &Path) -> Result<PreparedMod, String> {
    let (tree_bytes, incomplete) = git_bytes_capped(
        repo_dir,
        &["ls-tree", "-r", "-l", "-z", "HEAD"],
        MAX_LS_TREE_OUTPUT_BYTES,
    )
    .map_err(|err| {
        format!(
            "Failed to inspect Git repository tree: {}",
            err.into_message()
        )
    })?;
    if incomplete.is_some() {
        return Err("Mod repository tree listing exceeded safety budget".into());
    }

    let mut entries = 0usize;
    let mut total_bytes = 0u64;
    let mut blobs: HashMap<String, GitTreeBlob> = HashMap::new();
    let mut gitattributes_oids: Vec<(String, u64)> = Vec::new();

    for record in tree_bytes.split(|&b| b == 0) {
        if record.is_empty() {
            continue;
        }
        entries += 1;
        if entries > MAX_TREE_ENTRIES {
            return Err(format!("Mod has more than {MAX_TREE_ENTRIES} files"));
        }
        let Some(tab_pos) = record.iter().position(|&b| b == b'\t') else {
            return Err("Malformed git ls-tree output".into());
        };
        let meta_str = std::str::from_utf8(&record[..tab_pos])
            .map_err(|_| "Non-UTF-8 git ls-tree metadata".to_string())?;
        let path = std::str::from_utf8(&record[tab_pos + 1..])
            .map_err(|_| "Non-UTF-8 path in Git repository".to_string())?;

        if !is_safe_relative_path(path) {
            return Err(format!("Unsafe repository path rejected: '{path}'"));
        }
        if path.matches('/').count() > 6 {
            return Err("Mod directory nesting exceeds maximum depth (6)".into());
        }

        let parts: Vec<&str> = meta_str.split_whitespace().collect();
        if parts.len() != 4 {
            return Err("Malformed git ls-tree metadata".into());
        }
        let (mode, kind, oid, size_str) = (parts[0], parts[1], parts[2], parts[3]);

        if mode == "120000" {
            return Err("Symlinks are disallowed inside installed mods".into());
        }
        if mode == "160000" || kind == "commit" {
            return Err("Mods may not use Git submodules".into());
        }
        if path == ".gitmodules" || path.ends_with("/.gitmodules") {
            return Err("Mods may not use Git submodules".into());
        }
        if kind != "blob" {
            continue;
        }

        let size: u64 = size_str
            .parse()
            .map_err(|_| format!("Invalid blob size in git ls-tree for '{path}'"))?;
        total_bytes = total_bytes.saturating_add(size);
        if total_bytes > MAX_UNCOMPRESSED_BYTES as u64 {
            return Err("Mod directory exceeds 2 MiB size limit".into());
        }

        if path == ".gitattributes" || path.ends_with("/.gitattributes") {
            gitattributes_oids.push((oid.to_string(), size));
        }
        blobs.insert(
            path.to_string(),
            GitTreeBlob {
                oid: oid.to_string(),
                size,
            },
        );
    }

    for (oid, size) in gitattributes_oids {
        if size > MAX_MOD_MANIFEST_BYTES as u64 {
            return Err("Mod .gitattributes exceeds size limit".into());
        }
        let (raw, cut) = git_bytes_capped(
            repo_dir,
            &["cat-file", "blob", &oid],
            MAX_MOD_MANIFEST_BYTES + 1,
        )
        .map_err(|e| {
            format!(
                "Failed to read .gitattributes from Git object store: {}",
                e.into_message()
            )
        })?;
        if cut.is_some() || raw.len() > MAX_MOD_MANIFEST_BYTES {
            return Err("Mod .gitattributes exceeds size limit".into());
        }
        let text = String::from_utf8_lossy(&raw);
        if text.to_ascii_lowercase().contains("filter=lfs") {
            return Err("Mods may not use Git LFS".into());
        }
    }

    let manifest_blob = blobs
        .get("manifest.json")
        .ok_or_else(|| "Mod package must contain a root manifest.json".to_string())?;
    if manifest_blob.size > MAX_MOD_MANIFEST_BYTES as u64 {
        return Err(format!(
            "Manifest exceeds {} byte maximum ({} bytes)",
            MAX_MOD_MANIFEST_BYTES, manifest_blob.size
        ));
    }
    let (manifest_bytes, cut) = git_bytes_capped(
        repo_dir,
        &["cat-file", "blob", &manifest_blob.oid],
        MAX_MOD_MANIFEST_BYTES + 1,
    )
    .map_err(|e| {
        format!(
            "Failed to read manifest.json from Git object store: {}",
            e.into_message()
        )
    })?;
    if cut.is_some() || manifest_bytes.len() > MAX_MOD_MANIFEST_BYTES {
        return Err(format!(
            "Manifest exceeds {MAX_MOD_MANIFEST_BYTES} byte maximum"
        ));
    }
    let manifest_raw = String::from_utf8(manifest_bytes)
        .map_err(|_| "Mod manifest.json is not valid UTF-8".to_string())?;
    let manifest = validate_manifest_json(&manifest_raw).map_err(|errs| errs.join("; "))?;

    let css = match manifest.css_file.as_deref() {
        Some(rel) => {
            let css_blob = blobs
                .get(rel)
                .ok_or_else(|| format!("Missing mod CSS file '{rel}' in repository"))?;
            if css_blob.size > MAX_MOD_CSS_BYTES as u64 {
                return Err("Mod CSS file exceeds 64 KiB limit".into());
            }
            let (css_bytes, cut) = git_bytes_capped(
                repo_dir,
                &["cat-file", "blob", &css_blob.oid],
                MAX_MOD_CSS_BYTES + 1,
            )
            .map_err(|e| {
                format!(
                    "Failed to read '{rel}' from Git object store: {}",
                    e.into_message()
                )
            })?;
            if cut.is_some() || css_bytes.len() > MAX_MOD_CSS_BYTES {
                return Err("Mod CSS file exceeds 64 KiB limit".into());
            }
            Some((rel.to_string(), css_bytes))
        }
        None => None,
    };

    Ok(PreparedMod {
        manifest,
        manifest_raw,
        css,
    })
}

/// Clones a Git repository with `-c core.symlinks=false` and `--no-checkout`,
/// inspects `HEAD` purely from object storage, and publishes a sealed `.wmod`
/// bundle without ever checking out a working tree to disk.
fn install_mod_from_git_url(url: &str, mods_root: &Path) -> Result<ModManifest, String> {
    fs::create_dir_all(mods_root).map_err(|e| e.to_string())?;
    let staging = StageDir::create_in(mods_root)?;
    let options = CloneOptions {
        depth: Some(1),
        recurse_submodules: false,
        skip_lfs_smudge: true,
        disable_symlinks: true,
        no_checkout: true,
        ..CloneOptions::default()
    };
    let cloned = GitWriter::clone_repo_with(
        url,
        &staging.path().to_string_lossy(),
        &options,
        &mut |_| {},
    )
    .map_err(|error| format!("git clone failed: {}", error.into_message()))?;
    let prepared = read_mod_from_git_repo(Path::new(&cloned))?;
    publish_bundle(
        mods_root,
        &prepared.manifest,
        &prepared.manifest_raw,
        prepared
            .css
            .as_ref()
            .map(|(rel, bytes)| (rel.as_str(), bytes.as_slice())),
    )?;
    Ok(prepared.manifest)
}

pub fn install_mod_from_source(source: &str, mods_root: &Path) -> Result<ModManifest, String> {
    fs::create_dir_all(mods_root).map_err(|e| e.to_string())?;
    let trimmed = source.trim();
    if trimmed.starts_with("https://") {
        return install_mod_from_git_url(trimmed, mods_root);
    }

    let src_path = Path::new(trimmed);
    let meta = fs::symlink_metadata(src_path)
        .map_err(|_| format!("Mod source path does not exist: '{trimmed}'"))?;
    if meta.file_type().is_symlink() {
        return Err("Symlinks are disallowed inside installed mods".into());
    }

    let prepared = if meta.is_dir() {
        read_mod_from_local_dir(src_path)?
    } else if trimmed.ends_with(".json") {
        read_mod_from_json_file(src_path)?
    } else if trimmed.ends_with(".wmod") || trimmed.ends_with(".zip") {
        read_mod_from_archive_file(src_path)?
    } else {
        return Err(
            "Unsupported mod source (expected directory, .json, .wmod/.zip, or https:// repo)"
                .into(),
        );
    };

    publish_bundle(
        mods_root,
        &prepared.manifest,
        &prepared.manifest_raw,
        prepared
            .css
            .as_ref()
            .map(|(rel, bytes)| (rel.as_str(), bytes.as_slice())),
    )?;
    Ok(prepared.manifest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mods::bundle::{
        bundle_path_for_id, bundles_dir, load_registry_lock, read_sealed_bundle_file,
    };
    use crate::mods::schema::MOD_SCHEMA_ID;
    use std::process::Command;

    #[test]
    fn a_malformed_repository_url_is_refused_by_the_clone_seam_before_any_spawn() {
        let tmp = tempfile::tempdir().unwrap();
        let mods_root = tmp.path().join("mods");
        let error = install_mod_from_source("https://example.invalid/x\ny", &mods_root)
            .expect_err("a control character in the URL must be refused");
        assert!(error.contains("Invalid clone URL"), "{error}");
        assert!(!bundles_dir(&mods_root).join("x.wmod").exists());
    }

    /// One stored (method 0) ZIP local entry.
    fn stored_entry(name: &str, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0x50, 0x4b, 0x03, 0x04];
        out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&[0; 4]);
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
        for name in ["C:/x.txt", "C:x.txt", "dir/a:b", "\\\\?\\C:\\x"] {
            let tmp = tempfile::tempdir().unwrap();
            let archive = tmp.path().join("evil.wmod");
            fs::write(&archive, stored_entry(name, b"pwn")).unwrap();
            let mods_root = tmp.path().join("mods");
            let err = install_mod_from_source(archive.to_str().unwrap(), &mods_root)
                .expect_err("a drive-qualified entry name must be refused");
            assert!(err.contains("Unsafe archive path"), "{name:?}: {err}");
            assert!(!bundles_dir(&mods_root).exists(), "{name:?}");
        }
    }

    #[test]
    fn installs_valid_single_json_manifest_mod_as_sealed_bundle() {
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
        let bundle_path = bundle_path_for_id(&mods_root, "nord-clean").unwrap();
        assert!(bundle_path.exists());
        assert!(!mods_root.join("nord-clean").exists());
        let sealed = read_sealed_bundle_file(&bundle_path).unwrap();
        assert_eq!(sealed.manifest.id, "nord-clean");
        assert!(sealed.css.is_none());
        let lock = load_registry_lock(&mods_root).unwrap();
        assert!(lock.mods.contains_key("nord-clean"));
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

    fn leftovers(dir: &Path) -> Vec<String> {
        if !dir.exists() {
            return Vec::new();
        }
        fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.starts_with(".incoming-") || n.starts_with(".previous-"))
            .collect()
    }

    #[test]
    fn a_reinstall_replaces_the_old_bundle_and_leaves_no_temporary_files() {
        let tmp = tempfile::tempdir().unwrap();
        let mods_root = tmp.path().join("mods");
        let v1 = write_mod_dir(tmp.path(), "src-v1", ".gp-card { color: red }");
        install_mod_from_source(v1.to_str().unwrap(), &mods_root).unwrap();
        let v2 = write_mod_dir(tmp.path(), "src-v2", ".gp-card { color: blue }");
        install_mod_from_source(v2.to_str().unwrap(), &mods_root).unwrap();
        let sealed =
            read_sealed_bundle_file(&bundle_path_for_id(&mods_root, "keeper").unwrap()).unwrap();
        let css = String::from_utf8(sealed.css.unwrap()).unwrap();
        assert!(css.contains("blue"));
        assert!(leftovers(&bundles_dir(&mods_root)).is_empty());
    }

    #[test]
    fn a_failed_reinstall_keeps_the_old_bundle() {
        let tmp = tempfile::tempdir().unwrap();
        let mods_root = tmp.path().join("mods");
        let v1 = write_mod_dir(tmp.path(), "src-v1", ".gp-card { color: red }");
        install_mod_from_source(v1.to_str().unwrap(), &mods_root).unwrap();

        // Too big: refused before anything of the old bundle is touched.
        let big = write_mod_dir(tmp.path(), "src-big", ".gp-card { color: blue }");
        fs::write(big.join("blob.bin"), vec![0u8; 3 * 1024 * 1024]).unwrap();
        let error = install_mod_from_source(big.to_str().unwrap(), &mods_root).unwrap_err();
        assert!(error.contains("2 MiB"), "{error}");

        // Oversized CSS: refused before anything of the old bundle is touched.
        let big_css = write_mod_dir(
            tmp.path(),
            "src-big-css",
            &"a".repeat(MAX_MOD_CSS_BYTES + 1),
        );
        let error = install_mod_from_source(big_css.to_str().unwrap(), &mods_root).unwrap_err();
        assert!(error.contains("64 KiB"), "{error}");

        // Oversized manifest: refused before publishing.
        let big_json = tmp.path().join("huge.json");
        fs::write(&big_json, " ".repeat(MAX_MOD_MANIFEST_BYTES + 10)).unwrap();
        let error = install_mod_from_source(big_json.to_str().unwrap(), &mods_root).unwrap_err();
        assert!(error.contains("Manifest exceeds"), "{error}");

        // Duplicate command IDs: refused before publishing.
        let dup = tmp.path().join("src-dup");
        fs::create_dir_all(&dup).unwrap();
        let dup_manifest = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "keeper",
            "name": "Keeper",
            "version": "2.0.0",
            "palette_commands": [
                { "id": "same", "label": "A", "action_id": "view.code" },
                { "id": "same", "label": "B", "action_id": "view.work" }
            ]
        });
        fs::write(dup.join("manifest.json"), dup_manifest.to_string()).unwrap();
        let error = install_mod_from_source(dup.to_str().unwrap(), &mods_root).unwrap_err();
        assert!(error.contains("Duplicate palette_command id"), "{error}");

        #[cfg(unix)]
        {
            let linked = write_mod_dir(tmp.path(), "src-link", ".gp-card { color: blue }");
            std::os::unix::fs::symlink("/etc/hosts", linked.join("evil")).unwrap();
            let error = install_mod_from_source(linked.to_str().unwrap(), &mods_root).unwrap_err();
            assert!(error.contains("Symlinks"), "{error}");
        }

        let sealed =
            read_sealed_bundle_file(&bundle_path_for_id(&mods_root, "keeper").unwrap()).unwrap();
        let css = String::from_utf8(sealed.css.unwrap()).unwrap();
        assert!(css.contains("red"), "the old bundle survived");
        assert!(leftovers(&bundles_dir(&mods_root)).is_empty());
    }

    #[test]
    fn a_fetched_tree_with_submodules_lfs_or_too_many_files_is_refused() {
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

    fn run_git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output()
            .expect("git must run");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn git_install_packs_bundle_from_no_checkout_clone_without_working_tree_or_symlinks() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("remote-mod");
        fs::create_dir_all(&repo).unwrap();
        run_git(&repo, &["init", "-b", "main"]);
        let manifest = serde_json::json!({
            "schema": MOD_SCHEMA_ID,
            "id": "git-packed",
            "name": "Git Packed",
            "version": "1.0.0",
            "css_file": "styles/theme.css"
        });
        fs::create_dir_all(repo.join("styles")).unwrap();
        fs::write(repo.join("manifest.json"), manifest.to_string()).unwrap();
        fs::write(repo.join("styles/theme.css"), ".gp-card { color: green }").unwrap();
        fs::write(repo.join("README.md"), "not packed into sealed bundle").unwrap();
        run_git(&repo, &["add", "."]);
        run_git(&repo, &["commit", "-m", "init"]);

        // First verify the clone itself creates zero working-tree files.
        let inspect_stage = tmp.path().join("inspect-stage");
        fs::create_dir_all(&inspect_stage).unwrap();
        let url = format!("file://{}", repo.display());
        let cloned = GitWriter::clone_repo_with(
            &url,
            &inspect_stage.to_string_lossy(),
            &CloneOptions {
                depth: Some(1),
                recurse_submodules: false,
                skip_lfs_smudge: true,
                disable_symlinks: true,
                no_checkout: true,
                ..CloneOptions::default()
            },
            &mut |_| {},
        )
        .unwrap();
        let cloned_path = Path::new(&cloned);
        let top_entries: Vec<String> = fs::read_dir(cloned_path)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(top_entries, vec![".git"], "no working tree checked out");

        // Now run the full git install pipeline.
        let mods_root = tmp.path().join("mods");
        let installed = install_mod_from_git_url(&url, &mods_root).unwrap();
        assert_eq!(installed.id, "git-packed");
        let bundle =
            read_sealed_bundle_file(&bundle_path_for_id(&mods_root, "git-packed").unwrap())
                .unwrap();
        assert_eq!(bundle.manifest.id, "git-packed");
        assert_eq!(
            String::from_utf8(bundle.css.unwrap()).unwrap(),
            ".gp-card { color: green }"
        );
    }

    #[test]
    fn git_install_rejects_symlinks_submodules_and_lfs_in_object_store() {
        let tmp = tempfile::tempdir().unwrap();
        let mods_root = tmp.path().join("mods");

        // 1. Symlink entry (120000) in HEAD tree.
        #[cfg(unix)]
        {
            let repo = tmp.path().join("symlink-repo");
            fs::create_dir_all(&repo).unwrap();
            run_git(&repo, &["init", "-b", "main"]);
            let manifest = serde_json::json!({
                "schema": MOD_SCHEMA_ID,
                "id": "sym-mod",
                "name": "Sym Mod",
                "version": "1.0.0"
            });
            fs::write(repo.join("manifest.json"), manifest.to_string()).unwrap();
            std::os::unix::fs::symlink("/etc/passwd", repo.join("leak")).unwrap();
            run_git(&repo, &["add", "."]);
            run_git(&repo, &["commit", "-m", "sym"]);
            let err = install_mod_from_git_url(&format!("file://{}", repo.display()), &mods_root)
                .unwrap_err();
            assert!(err.contains("Symlinks"), "{err}");
            assert!(!bundle_path_for_id(&mods_root, "sym-mod").unwrap().exists());
        }

        // 2. .gitattributes with filter=lfs.
        {
            let repo = tmp.path().join("lfs-repo");
            fs::create_dir_all(&repo).unwrap();
            run_git(&repo, &["init", "-b", "main"]);
            let manifest = serde_json::json!({
                "schema": MOD_SCHEMA_ID,
                "id": "lfs-mod",
                "name": "LFS Mod",
                "version": "1.0.0"
            });
            fs::write(repo.join("manifest.json"), manifest.to_string()).unwrap();
            fs::write(repo.join(".gitattributes"), "*.css filter=lfs diff=lfs").unwrap();
            run_git(&repo, &["add", "."]);
            run_git(&repo, &["commit", "-m", "lfs"]);
            let err = install_mod_from_git_url(&format!("file://{}", repo.display()), &mods_root)
                .unwrap_err();
            assert!(err.contains("LFS"), "{err}");
            assert!(!bundle_path_for_id(&mods_root, "lfs-mod").unwrap().exists());
        }

        // 3. .gitmodules.
        {
            let repo = tmp.path().join("sub-repo");
            fs::create_dir_all(&repo).unwrap();
            run_git(&repo, &["init", "-b", "main"]);
            let manifest = serde_json::json!({
                "schema": MOD_SCHEMA_ID,
                "id": "sub-mod",
                "name": "Sub Mod",
                "version": "1.0.0"
            });
            fs::write(repo.join("manifest.json"), manifest.to_string()).unwrap();
            fs::write(repo.join(".gitmodules"), "[submodule \"x\"]\n").unwrap();
            run_git(&repo, &["add", "."]);
            run_git(&repo, &["commit", "-m", "sub"]);
            let err = install_mod_from_git_url(&format!("file://{}", repo.display()), &mods_root)
                .unwrap_err();
            assert!(err.contains("submodules"), "{err}");
            assert!(!bundle_path_for_id(&mods_root, "sub-mod").unwrap().exists());
        }
    }
}
