// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Opens a repository or browsed-folder file for [`crate::asset`].
//!
//! The same admission as the text viewer (`GitReader::get_file_blob`,
//! `folder_browse::get_folder_file_blob`): the repository must be trusted or
//! the folder allowed, the path must stay inside it, and no link is followed.
//! Unlike that viewer the inspection reads headers in place, so a file of any
//! size can be described; only a preview loads content, up to [`MAX_ASSET_BYTES`].

use crate::asset::{self, AssetInspection, AssetKind, AssetPreview, ReadSeek, Source};
use crate::engine::budget;
use crate::engine::folder_browse::require_registered_folder;
use crate::engine::git_cli::{sandbox_join, sandbox_join_canonical, validate_repo_git_safe};
use crate::engine::git_reader::{build_file_blob, open_regular_pinned, read_index_blob, FileBlob};
use crate::ipc_error::CommandError;
use std::io::{Cursor, Read, Seek, SeekFrom};
use std::path::Path;

/// Largest file handed to the webview for playback or display. Raw bytes, not
/// JSON, so the message costs its own size and not the multiple
/// [`budget::MAX_FILE_BYTES`] is sized for.
pub const MAX_ASSET_BYTES: u64 = 64 * 1024 * 1024;

/// Bytes of an oversized binary the hex view gets: all it draws.
const HEX_PREFIX_BYTES: u64 = 16 * 1024;

fn open(root: &str, file_path: &str, folder: bool) -> Result<Box<dyn ReadSeek>, CommandError> {
    let root = if folder {
        require_registered_folder(root)?
    } else {
        validate_repo_git_safe(root)?
    };
    sandbox_join(&root, file_path)?;
    let dest = sandbox_join_canonical(&root, file_path)?;
    if dest.exists() {
        return Ok(Box::new(open_regular_pinned(&dest)?));
    }
    if folder {
        return Err(format!("File not found: '{file_path}'").into());
    }
    Ok(Box::new(Cursor::new(read_index_blob(&root, file_path)?)))
}

fn inspect_reader(
    file_path: &str,
    reader: &mut dyn ReadSeek,
) -> Result<AssetInspection, CommandError> {
    let mut source =
        Source::new(reader).map_err(|e| format!("Failed to read '{file_path}': {e}"))?;
    Ok(asset::inspect(file_path, &mut source))
}

/// Reads the whole file, refusing one over `max` before and while reading it.
fn read_whole(
    file_path: &str,
    reader: &mut dyn ReadSeek,
    max: u64,
) -> Result<Vec<u8>, CommandError> {
    let too_large = || {
        CommandError::from(format!(
            "'{file_path}' is over the {} MB preview limit",
            max / (1024 * 1024)
        ))
    };
    let failed =
        |e: std::io::Error| CommandError::from(format!("Failed to read '{file_path}': {e}"));
    let len = reader.seek(SeekFrom::End(0)).map_err(failed)?;
    if len > max {
        return Err(too_large());
    }
    reader.seek(SeekFrom::Start(0)).map_err(failed)?;
    let mut bytes = Vec::with_capacity(usize::try_from(len).unwrap_or(0));
    reader
        .take(max.saturating_add(1))
        .read_to_end(&mut bytes)
        .map_err(failed)?;
    if bytes.len() as u64 > max {
        return Err(too_large());
    }
    Ok(bytes)
}

/// What a file is, from its headers.
pub fn inspect_asset(
    root: &str,
    file_path: &str,
    folder: bool,
) -> Result<AssetInspection, CommandError> {
    inspect_reader(file_path, open(root, file_path, folder)?.as_mut())
}

/// The bytes of a file the webview can show itself. Anything else is refused:
/// the caller has no use for it, and a preview is all this grants.
pub fn read_asset_bytes(
    root: &str,
    file_path: &str,
    folder: bool,
) -> Result<Vec<u8>, CommandError> {
    let mut reader = open(root, file_path, folder)?;
    match inspect_reader(file_path, reader.as_mut())?.preview {
        AssetPreview::Audio | AssetPreview::Video | AssetPreview::Image | AssetPreview::Font => {
            read_whole(file_path, reader.as_mut(), MAX_ASSET_BYTES)
        }
        AssetPreview::None | AssetPreview::Texture | AssetPreview::Model => {
            Err(format!("'{file_path}' has no preview").into())
        }
    }
}

/// A texture as `width`, `height` (little-endian `u32`) and RGBA8 pixels, the
/// layout `decodeTexturePayload` in `src/lib/files/assets.ts` reads.
pub fn read_asset_texture(
    root: &str,
    file_path: &str,
    folder: bool,
) -> Result<Vec<u8>, CommandError> {
    let mut reader = open(root, file_path, folder)?;
    let bytes = read_whole(file_path, reader.as_mut(), MAX_ASSET_BYTES)?;
    let image = asset::decode_picture(&bytes, &asset::extension(file_path))?;
    let mut out = Vec::with_capacity(8 + image.rgba.len());
    out.extend_from_slice(&image.width.to_le_bytes());
    out.extend_from_slice(&image.height.to_le_bytes());
    out.extend_from_slice(&image.rgba);
    Ok(out)
}

/// A 3D model as a vertex count and 1 when Z is up (little-endian `u32`), then
/// for all vertices positions (`f32` x3), normals (`i8` x4, the last unused) and
/// RGBA colours, the layout `decodeModelPayload` in `src/lib/files/assets.ts`
/// reads.
pub fn read_asset_model(
    root: &str,
    file_path: &str,
    folder: bool,
) -> Result<Vec<u8>, CommandError> {
    let mut reader = open(root, file_path, folder)?;
    let bytes = read_whole(file_path, reader.as_mut(), MAX_ASSET_BYTES)?;
    let mesh = asset::mesh::decode(&bytes, &asset::extension(file_path))?;
    drop(bytes);
    let vertices = mesh.positions.len() / 3;
    let count = u32::try_from(vertices).map_err(|_| format!("'{file_path}' is too detailed"))?;
    let mut out = Vec::with_capacity(8 + vertices * 20);
    out.extend_from_slice(&count.to_le_bytes());
    out.extend_from_slice(&u32::from(mesh.z_up).to_le_bytes());
    for value in &mesh.positions {
        out.extend_from_slice(&value.to_le_bytes());
    }
    for normal in mesh.normals.as_chunks::<3>().0 {
        for value in normal {
            out.extend_from_slice(&((value.clamp(-1.0, 1.0) * 127.0) as i8).to_le_bytes());
        }
        out.push(0);
    }
    out.extend_from_slice(&mesh.colors);
    Ok(out)
}

/// For a working-tree file too large for the text viewer: a blob holding only
/// what the hex view draws, when the file is binary. `None` leaves the caller
/// to its size error, which is still the right answer for a large text file.
pub(crate) fn oversized_binary_blob(
    file_path: &str,
    dest: &Path,
) -> Result<Option<FileBlob>, CommandError> {
    let mut file = open_regular_pinned(dest)?;
    let meta = file
        .metadata()
        .map_err(|e| format!("Cannot inspect open file: {e}"))?;
    let len = meta.len();
    if len <= budget::MAX_FILE_BYTES {
        return Ok(None);
    }
    let known = inspect_reader(file_path, &mut file)?.kind != AssetKind::Unknown;
    let read = |file: &mut std::fs::File| -> std::io::Result<Vec<u8>> {
        file.seek(SeekFrom::Start(0))?;
        let mut prefix = Vec::new();
        file.take(HEX_PREFIX_BYTES).read_to_end(&mut prefix)?;
        Ok(prefix)
    };
    let prefix = read(&mut file).map_err(|e| format!("Failed to read from disk: {e}"))?;
    if !known && !prefix.contains(&0) {
        return Ok(None);
    }
    let modified = meta
        .modified()
        .ok()
        .and_then(|at| at.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |at| at.as_nanos());
    Ok(Some(FileBlob {
        // The prefix is not a picture or a document whatever its header says,
        // so no reader may take it for one.
        is_binary: true,
        is_image: false,
        mime: "application/octet-stream".into(),
        text: None,
        base64: Some(crate::engine::git_reader::b64_encode(&prefix)),
        invalid_utf8_bytes: 0,
        eol: None,
        prefix_stamp: Some(format!("{len}:{modified}")),
        ..build_file_blob(file_path, &[], None)
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::GitReader;
    use crate::test_support::git_in;
    use std::fs;

    /// `seconds` of 8 kHz mono 8-bit silence.
    fn wav(seconds: u32) -> Vec<u8> {
        let data = 8000 * seconds;
        let mut out = b"RIFF".to_vec();
        out.extend((36 + data).to_le_bytes());
        out.extend(b"WAVEfmt ");
        out.extend(16u32.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(8000u32.to_le_bytes());
        out.extend(8000u32.to_le_bytes());
        out.extend(1u16.to_le_bytes());
        out.extend(8u16.to_le_bytes());
        out.extend(b"data");
        out.extend(data.to_le_bytes());
        out.resize(out.len() + data as usize, 0);
        out
    }

    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        git_in(dir.path(), &["init", "-q"]);
        dir
    }

    fn root(dir: &tempfile::TempDir) -> String {
        dir.path().to_string_lossy().into_owned()
    }

    #[test]
    fn inspects_and_reads_a_sound_from_the_working_tree() {
        let dir = repo();
        fs::write(dir.path().join("hit.wav"), wav(2)).unwrap();
        let asset = inspect_asset(&root(&dir), "hit.wav", false).unwrap();
        assert_eq!(asset.kind, AssetKind::Audio);
        assert_eq!(asset.preview, AssetPreview::Audio);
        assert_eq!(asset.size_bytes, 16_044);
        assert_eq!(
            read_asset_bytes(&root(&dir), "hit.wav", false).unwrap(),
            wav(2)
        );
    }

    #[test]
    fn a_file_deleted_from_the_working_tree_is_read_from_the_index() {
        let dir = repo();
        fs::write(dir.path().join("hit.wav"), wav(1)).unwrap();
        git_in(dir.path(), &["add", "hit.wav"]);
        fs::remove_file(dir.path().join("hit.wav")).unwrap();
        let asset = inspect_asset(&root(&dir), "hit.wav", false).unwrap();
        assert_eq!(asset.kind, AssetKind::Audio);
    }

    #[test]
    fn content_without_a_preview_is_not_handed_out() {
        let dir = repo();
        fs::write(dir.path().join("blob.bin"), [0u8, 1, 2, 3]).unwrap();
        let err = read_asset_bytes(&root(&dir), "blob.bin", false).unwrap_err();
        assert!(err.contains("no preview"), "{err}", err = err.message());
    }

    #[test]
    fn paths_outside_the_root_are_refused() {
        let dir = repo();
        for path in ["../x.wav", "/etc/passwd", ".git/config"] {
            assert!(inspect_asset(&root(&dir), path, false).is_err(), "{path}");
            assert!(
                read_asset_bytes(&root(&dir), path, false).is_err(),
                "{path}"
            );
            assert!(
                read_asset_texture(&root(&dir), path, false).is_err(),
                "{path}"
            );
            assert!(
                read_asset_model(&root(&dir), path, false).is_err(),
                "{path}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_repository_is_refused() {
        let dir = repo();
        let outside = tempfile::tempdir().unwrap();
        fs::write(outside.path().join("secret.wav"), wav(1)).unwrap();
        std::os::unix::fs::symlink(
            outside.path().join("secret.wav"),
            dir.path().join("link.wav"),
        )
        .unwrap();
        assert!(inspect_asset(&root(&dir), "link.wav", false).is_err());
        assert!(read_asset_bytes(&root(&dir), "link.wav", false).is_err());
    }

    #[test]
    fn a_folder_that_is_not_being_browsed_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("hit.wav"), wav(1)).unwrap();
        assert!(inspect_asset(&root(&dir), "hit.wav", true).is_err());
    }

    #[test]
    fn an_oversized_sound_opens_as_a_prefix_and_only_in_the_viewer() {
        let dir = repo();
        let big = wav(1100);
        assert!(big.len() as u64 > budget::MAX_FILE_BYTES);
        fs::write(dir.path().join("music.wav"), &big).unwrap();
        let blob = GitReader::get_file_blob(&root(&dir), "music.wav", None).unwrap();
        let stamp = blob.prefix_stamp.clone();
        assert!(stamp.is_some() && blob.is_binary && !blob.is_image);
        let stamp_now = || {
            GitReader::get_file_blob(&root(&dir), "music.wav", None)
                .unwrap()
                .prefix_stamp
        };
        assert_eq!(stamp_now(), stamp);
        assert_eq!(blob.mime, "application/octet-stream");
        assert_eq!(
            blob.base64.unwrap(),
            crate::engine::git_reader::b64_encode(&big[..16 * 1024])
        );
        assert!(GitReader::get_file_blob_view(&root(&dir), "music.wav", None).is_err());
        assert_eq!(
            read_asset_bytes(&root(&dir), "music.wav", false).unwrap(),
            big
        );
        let mut longer = big;
        longer.push(0);
        fs::write(dir.path().join("music.wav"), longer).unwrap();
        assert_ne!(stamp_now(), stamp);
    }

    #[test]
    fn an_oversized_text_file_keeps_its_size_error() {
        let dir = repo();
        let text = "line of text\n".repeat(700_000);
        assert!(text.len() as u64 > budget::MAX_FILE_BYTES);
        fs::write(dir.path().join("big.log"), text).unwrap();
        let err = GitReader::get_file_blob(&root(&dir), "big.log", None).unwrap_err();
        assert!(err.contains("size limit"), "{err}", err = err.message());
    }

    #[test]
    fn a_preview_over_the_cap_is_refused_before_it_is_read() {
        let mut reader = Cursor::new(vec![0u8; 11]);
        assert!(read_whole("a.wav", &mut reader, 10).is_err());
        assert_eq!(read_whole("a.wav", &mut reader, 11).unwrap().len(), 11);
    }

    #[test]
    fn a_texture_arrives_as_its_size_and_pixels() {
        let dir = repo();
        // 1x1 uncompressed 24-bit TGA; pixels are stored blue first.
        let mut tga = vec![0u8; 18];
        tga[2] = 2;
        tga[12] = 1;
        tga[14] = 1;
        tga[16] = 24;
        tga.extend([10, 20, 30]);
        fs::write(dir.path().join("t.tga"), tga).unwrap();
        assert_eq!(
            read_asset_texture(&root(&dir), "t.tga", false).unwrap(),
            [1, 0, 0, 0, 1, 0, 0, 0, 30, 20, 10, 255]
        );
    }

    #[test]
    fn a_model_arrives_as_counts_positions_normals_and_colours() {
        let dir = repo();
        // One triangle in the plane z = 0, as binary STL.
        let mut stl = vec![0u8; 80];
        stl.extend(1u32.to_le_bytes());
        let corners = [0f32, 0., 0., 1., 0., 0., 0., 1., 0.];
        for v in [0f32, 0., 1.].iter().chain(&corners) {
            stl.extend(v.to_le_bytes());
        }
        stl.extend([0, 0]);
        fs::write(dir.path().join("t.stl"), stl).unwrap();
        let asset = inspect_asset(&root(&dir), "t.stl", false).unwrap();
        assert_eq!(asset.preview, AssetPreview::Model);
        let sent = read_asset_model(&root(&dir), "t.stl", false).unwrap();
        assert_eq!(sent.len(), 8 + 3 * 20);
        assert_eq!(sent[..8], [3, 0, 0, 0, 1, 0, 0, 0]);
        let positions: Vec<f32> = sent[8..44]
            .as_chunks()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
        assert_eq!(positions, corners);
        assert_eq!(sent[44..56], [0, 0, 127, 0].repeat(3));
        assert_eq!(sent[56..], [255; 12]);
    }
}
