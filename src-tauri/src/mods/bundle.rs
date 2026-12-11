use super::css_sanitizer::MAX_MOD_CSS_BYTES;
use super::registry::{compute_mod_content_hash, sha256_hex_bytes};
use super::schema::{
    is_safe_relative_path, is_valid_mod_id, validate_manifest_json, ModManifest,
    MAX_MOD_MANIFEST_BYTES,
};
use crate::fs_entry::{read_bounded_nofollow, rename_noreplace, BoundedRead};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Hard cap on any sealed `.wmod` bundle file on disk (320 KiB total).
pub const MAX_BUNDLE_BYTES: usize = 320 * 1024;
/// Subdirectory under `mods_root` holding all sealed `<mod_id>.wmod` bundles.
pub const BUNDLES_DIR_NAME: &str = "bundles";
/// Canonical lockfile under `mods_root` indexing every installed bundle.
pub const REGISTRY_LOCK_FILE: &str = "registry.lock.json";
/// Subdirectory under `mods_root` holding quarantined legacy mod directories.
pub const QUARANTINE_DIR_NAME: &str = "quarantine";
/// Maximum size of `registry.lock.json` or `state.json` when read via bounded nofollow.
pub const MAX_METADATA_FILE_BYTES: usize = 1024 * 1024;

const MAX_ARCHIVE_ENTRIES: usize = 64;
const MAX_UNCOMPRESSED_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub struct LockedModEntry {
    pub mod_id: String,
    pub bundle_file: String,
    pub bundle_sha256: String,
    pub content_sha256: String,
    pub size_bytes: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub struct RegistryLock {
    #[serde(default = "default_lock_version")]
    pub version: u32,
    #[serde(default)]
    pub mods: BTreeMap<String, LockedModEntry>,
}

fn default_lock_version() -> u32 {
    1
}

impl Default for RegistryLock {
    fn default() -> Self {
        Self {
            version: default_lock_version(),
            mods: BTreeMap::new(),
        }
    }
}

/// Extracted contents of a sealed `.wmod` bundle.
pub struct SealedBundle {
    pub manifest: ModManifest,
    pub manifest_raw: String,
    pub css: Option<Vec<u8>>,
    pub content_sha256: String,
    pub bundle_sha256: String,
}

pub fn bundles_dir(mods_root: &Path) -> PathBuf {
    mods_root.join(BUNDLES_DIR_NAME)
}

pub fn bundle_path_for_id(mods_root: &Path, mod_id: &str) -> Result<PathBuf, String> {
    if !is_valid_mod_id(mod_id) {
        return Err("Invalid mod id".into());
    }
    Ok(bundles_dir(mods_root).join(format!("{mod_id}.wmod")))
}

pub fn lockfile_path(mods_root: &Path) -> PathBuf {
    mods_root.join(REGISTRY_LOCK_FILE)
}

pub fn quarantine_dir(mods_root: &Path) -> PathBuf {
    mods_root.join(QUARANTINE_DIR_NAME)
}

/// Computes standard IEEE 802.3 CRC-32 for ZIP framing without third-party crates.
fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

/// Packs `manifest.json` and optional `css_file` into a canonical stored-ZIP
/// (method 0, no compression, no data descriptors) bounded to `MAX_BUNDLE_BYTES`.
pub fn pack_canonical_bundle(
    manifest_raw: &str,
    css: Option<(&str, &[u8])>,
) -> Result<Vec<u8>, String> {
    if manifest_raw.len() > MAX_MOD_MANIFEST_BYTES {
        return Err(format!(
            "Manifest exceeds {} byte maximum ({} bytes)",
            MAX_MOD_MANIFEST_BYTES,
            manifest_raw.len()
        ));
    }
    let mut entries: Vec<(&str, &[u8])> = vec![("manifest.json", manifest_raw.as_bytes())];
    if let Some((css_rel, css_bytes)) = css {
        if !is_safe_relative_path(css_rel) || !css_rel.ends_with(".css") {
            return Err(format!("Invalid css_file path '{css_rel}'"));
        }
        if css_bytes.len() > MAX_MOD_CSS_BYTES {
            return Err("Mod CSS file exceeds 64 KiB limit".into());
        }
        entries.push((css_rel, css_bytes));
    }

    let mut out = Vec::new();
    let mut central_dir = Vec::new();

    for (name, payload) in &entries {
        let name_bytes = name.as_bytes();
        let name_len = u16::try_from(name_bytes.len())
            .map_err(|_| format!("Entry name too long: '{name}'"))?;
        let payload_len = u32::try_from(payload.len())
            .map_err(|_| format!("Entry payload too large: '{name}'"))?;
        let local_offset =
            u32::try_from(out.len()).map_err(|_| "Bundle offset overflow".to_string())?;
        let checksum = crc32(payload);

        // Local file header (30 bytes + name + payload).
        out.extend_from_slice(&[0x50, 0x4b, 0x03, 0x04]); // signature
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed (2.0)
        out.extend_from_slice(&0u16.to_le_bytes()); // general purpose flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method 0 = stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&checksum.to_le_bytes()); // crc-32
        out.extend_from_slice(&payload_len.to_le_bytes()); // compressed size
        out.extend_from_slice(&payload_len.to_le_bytes()); // uncompressed size
        out.extend_from_slice(&name_len.to_le_bytes()); // file name length
        out.extend_from_slice(&0u16.to_le_bytes()); // extra field length
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(payload);

        // Central directory header (46 bytes + name).
        central_dir.extend_from_slice(&[0x50, 0x4b, 0x01, 0x02]); // signature
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version made by
        central_dir.extend_from_slice(&20u16.to_le_bytes()); // version needed
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // flags
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // method 0 = stored
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod time
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // mod date
        central_dir.extend_from_slice(&checksum.to_le_bytes()); // crc-32
        central_dir.extend_from_slice(&payload_len.to_le_bytes()); // compressed size
        central_dir.extend_from_slice(&payload_len.to_le_bytes()); // uncompressed size
        central_dir.extend_from_slice(&name_len.to_le_bytes()); // file name length
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // extra length
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // comment length
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // disk number start
        central_dir.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
        central_dir.extend_from_slice(&0u32.to_le_bytes()); // external attrs
        central_dir.extend_from_slice(&local_offset.to_le_bytes()); // local header offset
        central_dir.extend_from_slice(name_bytes);
    }

    let cd_offset = u32::try_from(out.len()).map_err(|_| "Bundle offset overflow".to_string())?;
    let cd_size =
        u32::try_from(central_dir.len()).map_err(|_| "Central directory overflow".to_string())?;
    let entry_count =
        u16::try_from(entries.len()).map_err(|_| "Entry count overflow".to_string())?;

    out.extend_from_slice(&central_dir);

    // End of central directory record (22 bytes).
    out.extend_from_slice(&[0x50, 0x4b, 0x05, 0x06]); // EOCD signature
    out.extend_from_slice(&0u16.to_le_bytes()); // disk number
    out.extend_from_slice(&0u16.to_le_bytes()); // disk with CD
    out.extend_from_slice(&entry_count.to_le_bytes()); // entries on this disk
    out.extend_from_slice(&entry_count.to_le_bytes()); // total entries
    out.extend_from_slice(&cd_size.to_le_bytes()); // size of CD
    out.extend_from_slice(&cd_offset.to_le_bytes()); // offset of CD
    out.extend_from_slice(&0u16.to_le_bytes()); // comment length

    if out.len() > MAX_BUNDLE_BYTES {
        return Err(format!(
            "Sealed mod bundle exceeds {MAX_BUNDLE_BYTES} byte limit ({} bytes)",
            out.len()
        ));
    }
    Ok(out)
}

/// Parses a stored-ZIP (method 0) buffer in memory with bomb, path, and
/// duplicate-entry guards. Returns a map of validated relative file paths to
/// their raw payload bytes.
pub fn parse_stored_zip_entries(
    data: &[u8],
    max_total_uncompressed: usize,
) -> Result<HashMap<String, Vec<u8>>, String> {
    let mut offset = 0usize;
    let mut count = 0usize;
    let mut total_uncompressed = 0usize;
    let mut files: HashMap<String, Vec<u8>> = HashMap::new();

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
        if total_uncompressed > max_total_uncompressed.min(MAX_UNCOMPRESSED_BYTES)
            || compressed_size != uncompressed_size
        {
            return Err("Archive exceeds uncompressed size safety budget".into());
        }

        let clean_name = name.trim_end_matches('/');
        if !clean_name.is_empty() {
            if !is_safe_relative_path(clean_name) {
                return Err(format!("Unsafe archive path rejected: '{name}'"));
            }
            if !name.ends_with('/') {
                if files.contains_key(clean_name) {
                    return Err(format!("Duplicate archive entry rejected: '{clean_name}'"));
                }
                files.insert(clean_name.to_string(), data[name_end..payload_end].to_vec());
            }
        }
        offset = payload_end;
    }

    if count == 0 {
        return Err("Archive contains no entries".into());
    }
    Ok(files)
}

/// Decodes and validates a sealed `.wmod` bundle from raw bytes. Sealed bundles
/// may contain only `manifest.json` and the manifest's optional `css_file`.
pub fn read_sealed_bundle_bytes(data: &[u8]) -> Result<SealedBundle, String> {
    if data.len() > MAX_BUNDLE_BYTES {
        return Err(format!(
            "Sealed mod bundle exceeds {MAX_BUNDLE_BYTES} byte limit"
        ));
    }
    let bundle_sha256 = sha256_hex_bytes(data);
    let mut entries = parse_stored_zip_entries(data, MAX_BUNDLE_BYTES)?;
    let manifest_bytes = entries
        .remove("manifest.json")
        .ok_or_else(|| "Sealed bundle is missing manifest.json".to_string())?;
    let manifest_raw = String::from_utf8(manifest_bytes)
        .map_err(|_| "Mod manifest.json is not valid UTF-8".to_string())?;
    let manifest = validate_manifest_json(&manifest_raw).map_err(|errs| errs.join("; "))?;

    let css = match manifest.css_file.as_deref() {
        Some(rel) => {
            let bytes = entries
                .remove(rel)
                .ok_or_else(|| format!("Missing mod CSS file '{rel}' in bundle"))?;
            Some(bytes)
        }
        None => None,
    };

    if !entries.is_empty() {
        return Err("Sealed mod bundle contains unexpected extra entries".into());
    }

    let content_sha256 = compute_mod_content_hash(&manifest_raw, css.as_deref());
    Ok(SealedBundle {
        manifest,
        manifest_raw,
        css,
        content_sha256,
        bundle_sha256,
    })
}

/// Reads a sealed `.wmod` bundle from disk via bounded nofollow I/O (320 KiB cap).
pub fn read_sealed_bundle_file(path: &Path) -> Result<SealedBundle, String> {
    let bytes = read_bounded_nofollow(path, MAX_BUNDLE_BYTES).map_err(|err| match err {
        BoundedRead::TooLarge | BoundedRead::Grew => {
            format!("Sealed mod bundle exceeds {MAX_BUNDLE_BYTES} byte limit")
        }
        BoundedRead::NotRegular => "Sealed mod bundle is not a regular file".into(),
        BoundedRead::Io(e) => format!("Cannot read sealed mod bundle: {e}"),
    })?;
    read_sealed_bundle_bytes(&bytes)
}

/// Loads `registry.lock.json` via bounded nofollow I/O. Missing lockfile is an
/// empty fresh state; an unreadable or corrupt lockfile returns `Err` so
/// callers fail closed.
pub fn load_registry_lock(mods_root: &Path) -> Result<RegistryLock, String> {
    let path = lockfile_path(mods_root);
    match read_bounded_nofollow(&path, MAX_METADATA_FILE_BYTES) {
        Ok(bytes) => {
            let text = String::from_utf8(bytes)
                .map_err(|_| "registry.lock.json is not valid UTF-8".to_string())?;
            serde_json::from_str::<RegistryLock>(&text)
                .map_err(|e| format!("The mod registry lockfile could not be read ({e})"))
        }
        Err(BoundedRead::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
            Ok(RegistryLock::default())
        }
        Err(BoundedRead::NotRegular) => {
            Err("The mod registry lockfile is not a regular file".into())
        }
        Err(BoundedRead::TooLarge | BoundedRead::Grew) => {
            Err("The mod registry lockfile exceeds the maximum size".into())
        }
        Err(BoundedRead::Io(e)) => {
            Err(format!("The mod registry lockfile could not be read ({e})"))
        }
    }
}

/// Atomically writes `registry.lock.json` via a sibling temp file and rename.
pub fn save_registry_lock(mods_root: &Path, lock: &RegistryLock) -> Result<(), String> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    fs::create_dir_all(mods_root).map_err(|e| e.to_string())?;
    let target = lockfile_path(mods_root);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let tmp = mods_root.join(format!(".registry.lock.{}-{seq}.tmp", std::process::id()));
    let body = serde_json::to_string_pretty(lock).map_err(|e| e.to_string())?;
    if let Err(e) = fs::write(&tmp, body) {
        let _ = fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    if let Err(e) = atomic_replace_file(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

/// Atomically installs `source` at `target`: uses `rename_noreplace` when
/// `target` does not yet exist, and replaces an existing file atomically (with
/// sibling-backup rollback on platforms without atomic overwrite rename).
pub fn atomic_replace_file(source: &Path, target: &Path) -> Result<(), String> {
    match rename_noreplace(source, target) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            #[cfg(unix)]
            {
                fs::rename(source, target)
                    .map_err(|e| format!("Cannot replace {}: {e}", target.display()))
            }
            #[cfg(not(unix))]
            {
                static NEXT: AtomicU64 = AtomicU64::new(1);
                let parent = target
                    .parent()
                    .ok_or_else(|| "Target file has no parent".to_string())?;
                let name = target
                    .file_name()
                    .and_then(|n| n.to_str())
                    .ok_or_else(|| "Target file has no name".to_string())?;
                let seq = NEXT.fetch_add(1, Ordering::Relaxed);
                let prev = parent.join(format!(".previous-{name}-{}-{seq}", std::process::id()));
                fs::rename(target, &prev)
                    .map_err(|e| format!("Cannot replace {}: {e}", target.display()))?;
                if let Err(e) = fs::rename(source, target) {
                    let _ = fs::rename(&prev, target);
                    return Err(format!("Cannot install {}: {e}", target.display()));
                }
                let _ = fs::remove_file(&prev);
                Ok(())
            }
        }
        Err(err) => Err(format!("Cannot publish {}: {err}", target.display())),
    }
}

/// Packs and atomically publishes a sealed `.wmod` bundle under
/// `mods_root/bundles/<mod_id>.wmod` and records it in `registry.lock.json`.
pub fn publish_bundle(
    mods_root: &Path,
    manifest: &ModManifest,
    manifest_raw: &str,
    css: Option<(&str, &[u8])>,
) -> Result<LockedModEntry, String> {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    let bundle_bytes = pack_canonical_bundle(manifest_raw, css)?;
    let bundle_sha256 = sha256_hex_bytes(&bundle_bytes);
    let content_sha256 = compute_mod_content_hash(manifest_raw, css.map(|(_, b)| b));

    let dir = bundles_dir(mods_root);
    fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let target = bundle_path_for_id(mods_root, &manifest.id)?;
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let incoming = dir.join(format!(
        ".incoming-{}-{}-{seq}.wmod",
        manifest.id,
        std::process::id()
    ));

    if let Err(e) = fs::write(&incoming, &bundle_bytes) {
        let _ = fs::remove_file(&incoming);
        return Err(e.to_string());
    }
    if let Err(e) = atomic_replace_file(&incoming, &target) {
        let _ = fs::remove_file(&incoming);
        return Err(e);
    }

    let entry = LockedModEntry {
        mod_id: manifest.id.clone(),
        bundle_file: format!("{}.wmod", manifest.id),
        bundle_sha256,
        content_sha256,
        size_bytes: bundle_bytes.len(),
    };

    let mut lock = load_registry_lock(mods_root)?;
    lock.mods.insert(manifest.id.clone(), entry.clone());
    save_registry_lock(mods_root, &lock)?;
    Ok(entry)
}
