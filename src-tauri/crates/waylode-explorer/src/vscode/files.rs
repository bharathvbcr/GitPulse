// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The files of one extension, read on demand from the archive or a folder.

use crate::formats::zip::{read_directory, read_entry, show_size, ZipEntry};
use std::collections::{BTreeMap, HashMap};

/// Entries an extension archive may list. Icon packs run to a few thousand.
const MAX_ENTRIES: usize = 20_000;
/// Largest single file that is read.
const MAX_FILE_BYTES: usize = 4 * 1024 * 1024;
/// Bytes read from one extension in all, counting a file each time it is read.
const MAX_TOTAL_BYTES: usize = 48 * 1024 * 1024;

enum Source<'a> {
    Vsix {
        bytes: &'a [u8],
        entries: HashMap<String, ZipEntry>,
    },
    Folder(&'a BTreeMap<String, Vec<u8>>),
}

pub(super) struct Files<'a> {
    source: Source<'a>,
    left: usize,
}

impl<'a> Files<'a> {
    pub(super) fn from_vsix(bytes: &'a [u8]) -> Result<Self, String> {
        let directory = read_directory(bytes, MAX_ENTRIES)?;
        if directory.total > directory.entries.len() {
            return Err(format!(
                "The extension holds more than {MAX_ENTRIES} files."
            ));
        }
        let mut entries = HashMap::new();
        for entry in directory.entries {
            // Everything outside `extension/` is packaging metadata.
            let Some(name) = entry.name.strip_prefix("extension/") else {
                continue;
            };
            let name = name.to_string();
            if name.is_empty() || name.ends_with('/') {
                continue;
            }
            // Two files with one name read differently in different unpackers.
            if let Some(twice) = entries.insert(name, entry) {
                return Err(format!("The extension holds \"{}\" twice.", twice.name));
            }
        }
        Ok(Self {
            source: Source::Vsix { bytes, entries },
            left: MAX_TOTAL_BYTES,
        })
    }

    pub(super) fn from_folder(folder: &'a BTreeMap<String, Vec<u8>>) -> Self {
        Self {
            source: Source::Folder(folder),
            left: MAX_TOTAL_BYTES,
        }
    }

    /// The content of `path`, or `None` when the extension has no such file.
    pub(super) fn read(&mut self, path: &str) -> Result<Option<Vec<u8>>, String> {
        let cap = MAX_FILE_BYTES.min(self.left);
        let content = match &self.source {
            Source::Vsix { bytes, entries } => match entries.get(path) {
                None => return Ok(None),
                Some(entry) if entry.size > cap as u64 && cap < MAX_FILE_BYTES => {
                    return Err(over_total())
                }
                Some(entry) => match read_entry(bytes, entry, cap) {
                    Ok(content) => content,
                    Err(e) => {
                        // A refused entry still cost the work of inflating it.
                        let spent = usize::try_from(entry.size).unwrap_or(usize::MAX);
                        self.left = self.left.saturating_sub(spent.min(cap));
                        return Err(e);
                    }
                },
            },
            Source::Folder(folder) => match folder.get(path) {
                None => return Ok(None),
                Some(content) if content.len() > MAX_FILE_BYTES => {
                    return Err(format!(
                        "\"{path}\" is larger than {}.",
                        show_size(MAX_FILE_BYTES)
                    ))
                }
                Some(content) if content.len() > cap => return Err(over_total()),
                Some(content) => content.clone(),
            },
        };
        self.left -= content.len();
        Ok(Some(content))
    }
}

fn over_total() -> String {
    format!(
        "The extension's files add up to more than {}.",
        show_size(MAX_TOTAL_BYTES)
    )
}

/// `target` as written in a file inside `folder`, as a path from the
/// extension's root. `None` when it is absolute or leaves the extension.
pub(super) fn resolve(folder: &str, target: &str) -> Option<String> {
    let target = target.replace('\\', "/");
    let drive = target.as_bytes().get(1) == Some(&b':');
    if target.starts_with('/') || drive || target.contains('\0') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in folder.split('/').chain(target.split('/')) {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            part => parts.push(part),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::formats::testzip;

    #[test]
    fn paths_resolve_inside_the_extension_or_not_at_all() {
        let at = |folder, target| resolve(folder, target);
        assert_eq!(at("", "./themes/a.json").as_deref(), Some("themes/a.json"));
        assert_eq!(at("themes", "../b/./c.json").as_deref(), Some("b/c.json"));
        assert_eq!(at("themes", ".\\a.json").as_deref(), Some("themes/a.json"));
        for escape in [
            "../x",
            "a/../../x",
            "/etc/passwd",
            "C:\\x",
            "\\\\host\\x",
            "",
            "a\0",
        ] {
            assert_eq!(at("", escape), None, "{escape}");
        }
        assert_eq!(at("themes", "../../x"), None);
    }

    #[test]
    fn only_the_extension_folder_is_visible_and_twins_are_refused() {
        let zip = testzip::build(&[("[Content_Types].xml", b"x"), ("extension/a", b"1")]);
        let mut files = Files::from_vsix(&zip).unwrap();
        assert_eq!(files.read("a").unwrap().unwrap(), b"1");
        assert_eq!(files.read("../[Content_Types].xml").unwrap(), None);
        let twins = testzip::build(&[("extension/a", b"1"), ("extension/a", b"2")]);
        assert!(Files::from_vsix(&twins).err().unwrap().contains("twice"));
    }

    #[test]
    fn reads_stop_at_the_total_even_for_one_small_file_read_often() {
        let big = vec![b' '; MAX_FILE_BYTES];
        let zip = testzip::build(&[("extension/a", &big)]);
        let mut files = Files::from_vsix(&zip).unwrap();
        for _ in 0..MAX_TOTAL_BYTES / MAX_FILE_BYTES {
            files.read("a").unwrap();
        }
        assert!(files.read("a").unwrap_err().contains("add up"));
    }

    #[test]
    fn one_oversized_file_is_refused_in_both_forms() {
        let big = vec![b' '; MAX_FILE_BYTES + 1];
        let zip = testzip::build(&[("extension/a", &big)]);
        assert!(Files::from_vsix(&zip).unwrap().read("a").is_err());
        let folder = BTreeMap::from([("a".to_string(), big)]);
        assert!(Files::from_folder(&folder).read("a").is_err());
    }
}
