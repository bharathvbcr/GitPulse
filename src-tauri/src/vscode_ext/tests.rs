// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use super::*;

/// A one-entry stored zip: `extension/package.json` for `publisher.name`.
fn vsix(publisher: &str, name: &str, version: &str) -> Vec<u8> {
    let content = serde_json::json!({
        "publisher": publisher, "name": name, "version": version, "main": "./evil.js",
        "contributes": {"commands": [{"command": "x"}]}
    })
    .to_string();
    let entry = "extension/package.json";
    let mut crc = flate2::Crc::new();
    crc.update(content.as_bytes());
    let size = (content.len() as u32).to_le_bytes();
    let mut shared = vec![0u8; 8];
    shared.extend(crc.sum().to_le_bytes());
    shared.extend(size);
    shared.extend(size);
    shared.extend((entry.len() as u16).to_le_bytes());
    shared.extend([0, 0]);
    let mut out = b"PK\x03\x04\x14\0".to_vec();
    out.extend(&shared);
    out.extend(entry.as_bytes());
    out.extend(content.as_bytes());
    let start = out.len();
    out.extend(b"PK\x01\x02\x14\0\x14\0");
    out.extend(&shared);
    out.extend([0; 14]);
    out.extend(entry.as_bytes());
    let length = out.len() - start;
    out.extend(b"PK\x05\x06\0\0\0\0\x01\0\x01\0");
    out.extend((length as u32).to_le_bytes());
    out.extend((start as u32).to_le_bytes());
    out.extend([0, 0]);
    out
}

struct Fixture {
    dir: tempfile::TempDir,
}

fn fixture() -> Fixture {
    Fixture {
        dir: tempfile::tempdir().unwrap(),
    }
}

impl Fixture {
    fn root(&self) -> PathBuf {
        self.dir.path().join("vscode-extensions")
    }

    fn store(&self) -> ExtensionStore {
        ExtensionStore::load(&self.root())
    }

    fn source(&self, bytes: &[u8]) -> String {
        let path = self.dir.path().join("picked.vsix");
        fs::write(&path, bytes).unwrap();
        path.to_string_lossy().into_owned()
    }

    fn install(&self, version: &str) -> String {
        let source = self.source(&vsix("Acme", "Night", version));
        self.store().install(&source).unwrap()
    }

    fn only(&self) -> InstalledExtensionView {
        let mut all = self.store().snapshot_in(false).unwrap().extensions;
        assert_eq!(all.len(), 1);
        all.remove(0)
    }

    fn enable(&self) {
        let shown = self.only().content_sha256;
        self.store()
            .set_enabled("acme.night", true, Some(&shown))
            .unwrap();
    }
}

#[test]
fn an_installed_extension_is_off_and_keeps_its_original_bytes() {
    let at = fixture();
    assert!(at.store().snapshot_in(false).unwrap().extensions.is_empty());
    assert!(!at.root().exists(), "listing creates nothing");
    fs::create_dir(at.root()).unwrap();
    fs::write(at.root().join(".staging-1-1"), b"left by a crash").unwrap();
    assert_eq!(at.install("1.0.0"), "acme.night");
    let view = at.only();
    assert!(!view.enabled && !view.needs_consent && view.error.is_none());
    let bytes = vsix("Acme", "Night", "1.0.0");
    assert_eq!(view.content_sha256, sha256_hex_bytes(&bytes));
    // The archive is the only thing written: nothing is unpacked, no staging
    // file stays behind.
    let names: Vec<_> = fs::read_dir(at.root())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, ["acme.night.vsix"]);
    assert_eq!(fs::read(at.root().join("acme.night.vsix")).unwrap(), bytes);
}

#[test]
fn enabling_needs_the_hash_that_was_shown() {
    let at = fixture();
    at.install("1.0.0");
    let shown = at.only().content_sha256;
    let mut store = at.store();
    assert!(store.set_enabled("acme.night", true, None).is_err());
    let wrong = "0".repeat(64);
    assert!(store.set_enabled("acme.night", true, Some(&wrong)).is_err());
    assert!(!at.only().enabled);

    // The file is replaced between the card being drawn and the click.
    at.install("2.0.0");
    let error = store
        .set_enabled("acme.night", true, Some(&shown))
        .unwrap_err();
    assert!(error.contains("changed since it was shown"), "{error}");
    assert!(!at.only().enabled);

    at.enable();
    assert!(at.only().enabled);
    // Turning it off needs neither a hash nor a readable file.
    fs::write(at.root().join("acme.night.vsix"), b"junk").unwrap();
    at.store().set_enabled("acme.night", false, None).unwrap();
}

#[test]
fn a_changed_file_is_off_until_it_is_reviewed_again() {
    let at = fixture();
    at.install("1.0.0");
    at.enable();
    at.install("1.0.1");
    let view = at.only();
    assert!(!view.enabled && view.needs_consent);
    at.enable();
    assert!(at.only().enabled && !at.only().needs_consent);
}

#[test]
fn unreadable_approvals_switch_everything_off() {
    let at = fixture();
    at.install("1.0.0");
    at.enable();
    fs::write(at.root().join("state.json"), "{ not json").unwrap();
    let snapshot = at.store().snapshot_in(false).unwrap();
    assert!(snapshot.state_error.is_some());
    assert!(!snapshot.extensions[0].enabled);
    at.enable();
    let snapshot = at.store().snapshot_in(false).unwrap();
    assert!(snapshot.state_error.is_none() && snapshot.extensions[0].enabled);
}

#[test]
fn mods_safe_mode_switches_every_extension_off() {
    let at = fixture();
    at.install("1.0.0");
    at.enable();
    let snapshot = at.store().snapshot_in(true).unwrap();
    assert!(snapshot.safe_mode && !snapshot.extensions[0].enabled);
    assert!(at.only().enabled, "the approval itself is kept");
}

#[test]
fn uninstalling_removes_the_file_and_the_approval() {
    let at = fixture();
    at.install("1.0.0");
    at.enable();
    at.store().uninstall("acme.night").unwrap();
    assert!(at.store().snapshot_in(false).unwrap().extensions.is_empty());
    // The same bytes installed again start off: the old consent is gone.
    at.install("1.0.0");
    assert!(!at.only().enabled);
}

#[test]
fn only_an_absolute_vsix_file_that_reads_as_one_is_installed() {
    let at = fixture();
    let store = at.store();
    let good = vsix("Acme", "Night", "1.0.0");
    let text = at.dir.path().join("a.zip");
    fs::write(&text, &good).unwrap();
    for source in [
        "picked.vsix",
        "https://example.com/a.vsix",
        text.to_str().unwrap(),
        at.dir.path().to_str().unwrap(),
        at.dir.path().join("gone.vsix").to_str().unwrap(),
    ] {
        assert!(store.install(source).is_err(), "{source}");
    }
    assert!(store.install(&at.source(b"not a zip")).is_err());
    let escape = at.source(&vsix("..", "../../x", "1"));
    assert!(store.install(&escape).is_err());
    let big = at.source(b"");
    fs::File::options()
        .write(true)
        .open(&big)
        .unwrap()
        .set_len(MAX_VSIX_BYTES as u64 + 1)
        .unwrap();
    assert!(store.install(&big).unwrap_err().contains("32 MB"));
    assert!(!at.root().exists(), "a refused install writes nothing");
}

#[test]
fn ids_from_the_webview_never_reach_the_file_system_as_paths() {
    let at = fixture();
    let outside = at.dir.path().join("keep.vsix");
    fs::write(&outside, b"x").unwrap();
    let mut store = at.store();
    for id in ["../keep", "a", "", "A.b", "a.b/c", "a.b.c", "/etc.x"] {
        assert!(store.uninstall(id).is_err(), "{id}");
        assert!(store.set_enabled(id, false, None).is_err(), "{id}");
    }
    assert!(outside.exists());
}

#[test]
fn a_file_that_cannot_be_used_is_listed_with_the_reason() {
    let at = fixture();
    fs::create_dir_all(at.root()).unwrap();
    fs::write(at.root().join("a.b.vsix"), b"junk").unwrap();
    fs::write(at.root().join("c.d.vsix"), vsix("other", "id", "1")).unwrap();
    let all = at.store().snapshot_in(false).unwrap().extensions;
    assert!(all.iter().all(|view| !view.enabled && view.error.is_some()));
    assert!(all[1].error.as_ref().unwrap().contains("other.id"));
    let hash = all[0].content_sha256.clone();
    assert!(at.store().set_enabled("a.b", true, Some(&hash)).is_err());
}

#[test]
fn the_number_installed_is_limited_and_extra_files_say_they_were_not_read() {
    let at = fixture();
    for i in 0..MAX_INSTALLED {
        let source = at.source(&vsix("a", &format!("n{i:02}"), "1"));
        at.store().install(&source).unwrap();
    }
    let more = at.source(&vsix("z", "more", "1"));
    assert!(at.store().install(&more).unwrap_err().contains("limit"));
    // Replacing one that is there is still fine.
    let source = at.source(&vsix("a", "n00", "2"));
    at.store().install(&source).unwrap();
    fs::copy(&more, at.root().join("z.more.vsix")).unwrap();
    let all = at.store().snapshot_in(false).unwrap().extensions;
    assert!(all
        .last()
        .unwrap()
        .error
        .as_ref()
        .unwrap()
        .contains("Not read"));
}

#[cfg(unix)]
#[test]
fn a_link_planted_in_the_store_is_not_followed() {
    let at = fixture();
    let elsewhere = at.source(&vsix("acme", "night", "1"));
    fs::create_dir_all(at.root()).unwrap();
    std::os::unix::fs::symlink(&elsewhere, at.root().join("acme.night.vsix")).unwrap();
    let view = at.only();
    assert!(view.error.is_some() && view.content_sha256.is_empty());
}
