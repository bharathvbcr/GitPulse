//! Native disk-backed custom video wallpaper storage, container probing, and
//! scoped HTTP Range (`206 Partial Content`) response generation.
//!
//! Custom video wallpapers are stored at a single fixed slot inside Waylode's
//! app-data directory (`<app_data_dir>/wallpaper/custom.video` plus a small
//! `custom.meta.json` sidecar). The WebView never loads the raw video bytes
//! into JS heap or Blob URLs:
//!
//! 1. Import streams the picked file directly on disk via `std::io::copy` after
//!    probing container headers (MP4/MOV ISO BMFF or WebM/Matroska EBML) with
//!    bounded seeks and enforcing strict decode caps (max 2560 px edge, 30 fps,
//!    60 s duration, 12 Mbps bitrate, 150 MiB file size).
//! 2. Playback streams byte ranges over the scoped `waylode-wallpaper` custom
//!    URI scheme (`206 Partial Content` with `Accept-Ranges: bytes` and
//!    `Content-Range`) only for the exact `/custom` path.

use http::{header, Method, Request, Response, StatusCode};
use serde::{Deserialize, Serialize};
use std::fs::{self, File};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Custom URI scheme registered with Tauri for streaming the active video wallpaper.
pub const WALLPAPER_SCHEME: &str = "waylode-wallpaper";
/// The sole URI path served by the custom protocol handler.
pub const WALLPAPER_SLOT_PATH: &str = "/custom";

/// Fixed filenames inside `<app_data_dir>/wallpaper/`.
const VIDEO_FILENAME: &str = "custom.video";
const VIDEO_TMP_FILENAME: &str = "custom.video.tmp";
const META_FILENAME: &str = "custom.meta.json";
const META_TMP_FILENAME: &str = "custom.meta.json.tmp";

/// Strict media caps enforced natively during import.
pub const MAX_WALLPAPER_VIDEO_BYTES: u64 = 150 * 1024 * 1024;
pub const MAX_VIDEO_EDGE: u32 = 2560;
pub const MAX_VIDEO_FPS: f64 = 30.0;
/// Small rounding tolerance for container timescale ratios (e.g. 29.97 / 30.001).
const MAX_VIDEO_FPS_TOLERANCE: f64 = 30.05;
pub const MAX_VIDEO_DURATION_SECS: f64 = 60.0;
pub const MAX_VIDEO_BITRATE_BPS: u64 = 12_000_000;

/// Maximum bytes returned in a single HTTP Range response (2 MiB) so open-ended
/// requests like `Range: bytes=0-` never allocate the whole file in memory.
pub const MAX_RANGE_CHUNK_BYTES: u64 = 2 * 1024 * 1024;

/// Maximum metadata box / EBML section size read into memory while probing (8 MiB).
const MAX_PROBE_METADATA_BYTES: u64 = 8 * 1024 * 1024;
const MAX_CONTAINER_DEPTH: usize = 16;

/// Metadata persisted beside `custom.video` and returned to the frontend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WallpaperVideoMeta {
    pub name: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub width: u32,
    pub height: u32,
    pub duration_secs: f64,
    pub fps: f64,
    pub bitrate_bps: u64,
    pub revision: String,
    pub saved_at: u64,
    pub stream_url: String,
}

/// Probed container properties prior to cap enforcement.
#[derive(Debug, Clone, PartialEq)]
pub struct ProbedVideo {
    pub mime_type: String,
    pub size_bytes: u64,
    pub width: u32,
    pub height: u32,
    pub duration_secs: f64,
    pub fps: f64,
    pub bitrate_bps: u64,
}

/// Builds the platform-appropriate scoped custom protocol URL for the active slot.
pub fn stream_url_for_revision(revision: &str) -> String {
    let clean: String = revision
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let query = if clean.is_empty() {
        String::new()
    } else {
        format!("?v={clean}")
    };
    if cfg!(target_os = "windows") {
        format!("http://{WALLPAPER_SCHEME}.localhost{WALLPAPER_SLOT_PATH}{query}")
    } else {
        format!("{WALLPAPER_SCHEME}://localhost{WALLPAPER_SLOT_PATH}{query}")
    }
}

/// Returns the wallpaper storage directory under the given app-data directory.
pub fn wallpaper_dir_from_app_data(app_data_dir: &Path) -> PathBuf {
    app_data_dir.join("wallpaper")
}

fn video_path(dir: &Path) -> PathBuf {
    dir.join(VIDEO_FILENAME)
}

fn video_tmp_path(dir: &Path) -> PathBuf {
    dir.join(VIDEO_TMP_FILENAME)
}

fn meta_path(dir: &Path) -> PathBuf {
    dir.join(META_FILENAME)
}

fn meta_tmp_path(dir: &Path) -> PathBuf {
    dir.join(META_TMP_FILENAME)
}

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn is_allowed_mime(mime: &str) -> bool {
    matches!(mime, "video/mp4" | "video/webm" | "video/quicktime")
}

/// Probes a video file on disk without loading its media payload into RAM,
/// validating container headers and enforcing Waylode's decode caps.
pub fn probe_and_validate_video(source_path: &Path) -> Result<ProbedVideo, String> {
    let meta = fs::symlink_metadata(source_path)
        .map_err(|e| format!("Couldn't inspect the selected video file: {e}"))?;
    if !meta.file_type().is_file() {
        return Err("The selected wallpaper path is not a regular file.".to_string());
    }
    let size_bytes = meta.len();
    if size_bytes == 0 {
        return Err("The selected video file is empty.".to_string());
    }
    if size_bytes > MAX_WALLPAPER_VIDEO_BYTES {
        let max_mb = MAX_WALLPAPER_VIDEO_BYTES / (1024 * 1024);
        return Err(format!(
            "The video is larger than {max_mb} MB. Use a shorter or smaller copy."
        ));
    }

    let mut file = File::open(source_path)
        .map_err(|e| format!("Couldn't open the selected video file: {e}"))?;
    let mut magic = [0u8; 16];
    let n = file
        .read(&mut magic)
        .map_err(|e| format!("Couldn't read the video header: {e}"))?;
    if n < 8 {
        return Err(
            "The selected file is too small to be a valid MP4, WebM, or MOV video.".to_string(),
        );
    }
    file.seek(SeekFrom::Start(0))
        .map_err(|e| format!("Couldn't rewind the video file: {e}"))?;

    let probed = if &magic[0..4] == b"\x1A\x45\xDF\xA3" {
        probe_ebml_video(&mut file, size_bytes)?
    } else if &magic[4..8] == b"ftyp"
        || &magic[4..8] == b"moov"
        || &magic[4..8] == b"wide"
        || &magic[4..8] == b"free"
    {
        probe_isobmff_video(&mut file, size_bytes, source_path)?
    } else {
        return Err(
            "Unsupported video container. Use an MP4, WebM, or MOV video file.".to_string(),
        );
    };

    validate_probed_caps(&probed)?;
    Ok(probed)
}

fn validate_probed_caps(probed: &ProbedVideo) -> Result<(), String> {
    if probed.width == 0 || probed.height == 0 {
        return Err("The video has no readable video track dimensions.".to_string());
    }
    let longest_edge = probed.width.max(probed.height);
    if longest_edge > MAX_VIDEO_EDGE {
        return Err(format!(
            "Video resolution {}×{} exceeds the {}px maximum edge. Downscale it to 1080p or 1440p and try again.",
            probed.width, probed.height, MAX_VIDEO_EDGE
        ));
    }
    if !probed.duration_secs.is_finite() || probed.duration_secs <= 0.0 {
        return Err(
            "Couldn't determine the video duration. Re-export the clip and try again.".to_string(),
        );
    }
    if probed.duration_secs > MAX_VIDEO_DURATION_SECS {
        return Err(format!(
            "Video duration ({:.1}s) exceeds the {:.0}-second maximum. Trim the clip and try again.",
            probed.duration_secs, MAX_VIDEO_DURATION_SECS
        ));
    }
    if !probed.fps.is_finite() || probed.fps <= 0.0 {
        return Err(
            "Couldn't determine the video frame rate. Re-export the clip and try again."
                .to_string(),
        );
    }
    if probed.fps > MAX_VIDEO_FPS_TOLERANCE {
        return Err(format!(
            "Video frame rate ({:.1} fps) exceeds the {:.0} fps maximum. Re-export at 30 fps or lower.",
            probed.fps, MAX_VIDEO_FPS
        ));
    }
    if probed.bitrate_bps > MAX_VIDEO_BITRATE_BPS {
        let mbps = probed.bitrate_bps as f64 / 1_000_000.0;
        let max_mbps = MAX_VIDEO_BITRATE_BPS as f64 / 1_000_000.0;
        return Err(format!(
            "Video bitrate ({mbps:.1} Mbps) exceeds the {max_mbps:.0} Mbps maximum. Re-encode with a lower bitrate.",
        ));
    }
    Ok(())
}

/// Imports a custom video into `<wallpaper_dir>/custom.video` by probing headers
/// first and streaming bytes via `std::io::copy` (never loading the file into RAM).
pub fn import_video(
    wallpaper_dir: &Path,
    source_path: &Path,
) -> Result<WallpaperVideoMeta, String> {
    let probed = probe_and_validate_video(source_path)?;

    fs::create_dir_all(wallpaper_dir)
        .map_err(|e| format!("Couldn't prepare wallpaper storage directory: {e}"))?;

    let tmp_video = video_tmp_path(wallpaper_dir);
    let final_video = video_path(wallpaper_dir);

    let copy_result = (|| -> io::Result<u64> {
        let mut reader = File::open(source_path)?;
        let mut writer = File::create(&tmp_video)?;
        let copied = io::copy(&mut reader, &mut writer)?;
        writer.sync_all()?;
        Ok(copied)
    })();

    let copied_bytes = match copy_result {
        Ok(n) => n,
        Err(e) => {
            let _ = fs::remove_file(&tmp_video);
            return Err(format!("Couldn't copy the video into Waylode storage: {e}"));
        }
    };

    if copied_bytes == 0 || copied_bytes > MAX_WALLPAPER_VIDEO_BYTES {
        let _ = fs::remove_file(&tmp_video);
        return Err(
            "The video changed size during import and exceeded storage limits.".to_string(),
        );
    }

    let raw_name = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("wallpaper.mp4");
    let name: String = raw_name.chars().take(120).collect();
    let saved_at = now_millis();
    let revision = format!("{saved_at}-{copied_bytes}");
    let meta = WallpaperVideoMeta {
        name,
        mime_type: probed.mime_type,
        size_bytes: copied_bytes,
        width: probed.width,
        height: probed.height,
        duration_secs: probed.duration_secs,
        fps: probed.fps,
        bitrate_bps: probed.bitrate_bps,
        revision: revision.clone(),
        saved_at,
        stream_url: stream_url_for_revision(&revision),
    };

    if let Err(e) = fs::rename(&tmp_video, &final_video) {
        let _ = fs::remove_file(&tmp_video);
        return Err(format!(
            "Couldn't commit the wallpaper video to storage: {e}"
        ));
    }

    let tmp_meta = meta_tmp_path(wallpaper_dir);
    let final_meta = meta_path(wallpaper_dir);
    let json = serde_json::to_vec_pretty(&meta)
        .map_err(|e| format!("Couldn't serialize wallpaper metadata: {e}"))?;
    if let Err(e) = fs::write(&tmp_meta, &json).and_then(|_| fs::rename(&tmp_meta, &final_meta)) {
        let _ = fs::remove_file(&tmp_meta);
        return Err(format!("Couldn't save wallpaper metadata: {e}"));
    }

    Ok(meta)
}

/// Inspects stored wallpaper metadata without reading the video file bytes.
pub fn inspect_video(wallpaper_dir: &Path) -> Result<Option<WallpaperVideoMeta>, String> {
    let mp = meta_path(wallpaper_dir);
    let vp = video_path(wallpaper_dir);

    let video_stat = match fs::symlink_metadata(&vp) {
        Ok(stat) if stat.file_type().is_file() && stat.len() > 0 => stat,
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Couldn't inspect stored wallpaper video: {e}")),
    };

    let bytes = match fs::read(&mp) {
        Ok(b) => b,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("Couldn't read wallpaper metadata: {e}")),
    };

    let mut meta: WallpaperVideoMeta = serde_json::from_slice(&bytes)
        .map_err(|e| format!("Stored wallpaper metadata is invalid: {e}"))?;
    if !is_allowed_mime(&meta.mime_type) {
        return Ok(None);
    }
    meta.size_bytes = video_stat.len();
    meta.stream_url = stream_url_for_revision(&meta.revision);
    Ok(Some(meta))
}

/// Removes the stored custom wallpaper video and its metadata sidecar.
pub fn delete_video(wallpaper_dir: &Path) -> Result<(), String> {
    for path in [
        video_path(wallpaper_dir),
        video_tmp_path(wallpaper_dir),
        meta_path(wallpaper_dir),
        meta_tmp_path(wallpaper_dir),
    ] {
        match fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(format!(
                    "Couldn't remove stored wallpaper file {}: {e}",
                    path.display()
                ));
            }
        }
    }
    Ok(())
}

// --- Scoped HTTP Range Protocol Handler --------------------------------------

fn plain_response(status: StatusCode, body: &str) -> Response<Vec<u8>> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
        .header(header::CACHE_CONTROL, "no-store")
        .body(body.as_bytes().to_vec())
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ByteRange {
    start: u64,
    end: u64,
}

/// Parses a single HTTP `Range: bytes=...` header value against `file_len`.
/// Open-ended or oversized ranges are clamped to `MAX_RANGE_CHUNK_BYTES` per
/// response so memory stays bounded while WKWebView/WebKit/Chromium stream.
fn parse_byte_range(header_val: &str, file_len: u64) -> Option<ByteRange> {
    if file_len == 0 {
        return None;
    }
    let spec = header_val.trim().strip_prefix("bytes=")?;
    // Reject multi-range requests (comma-separated).
    if spec.contains(',') {
        return None;
    }
    let (start_str, end_str) = spec.split_once('-')?;
    let start_str = start_str.trim();
    let end_str = end_str.trim();

    if start_str.is_empty() {
        // Suffix byte range: `bytes=-N`
        let suffix: u64 = end_str.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let clamped_suffix = suffix.min(file_len).min(MAX_RANGE_CHUNK_BYTES);
        let start = file_len.saturating_sub(clamped_suffix);
        return Some(ByteRange {
            start,
            end: file_len - 1,
        });
    }

    let start: u64 = start_str.parse().ok()?;
    if start >= file_len {
        return None;
    }

    let requested_end = if end_str.is_empty() {
        file_len - 1
    } else {
        let parsed_end: u64 = end_str.parse().ok()?;
        if parsed_end < start {
            return None;
        }
        parsed_end.min(file_len - 1)
    };

    let max_end = start
        .saturating_add(MAX_RANGE_CHUNK_BYTES.saturating_sub(1))
        .min(file_len - 1);
    Some(ByteRange {
        start,
        end: requested_end.min(max_end),
    })
}

/// Serves a request on the `waylode-wallpaper` custom URI scheme.
/// Strictly scoped to `/custom`; any other path returns `403 Forbidden`.
pub fn serve_wallpaper_request(
    wallpaper_dir: &Path,
    request: &Request<Vec<u8>>,
) -> Response<Vec<u8>> {
    let method = request.method();
    if method != Method::GET && method != Method::HEAD {
        return Response::builder()
            .status(StatusCode::METHOD_NOT_ALLOWED)
            .header(header::ALLOW, "GET, HEAD")
            .header(header::CONTENT_TYPE, "text/plain; charset=utf-8")
            .body(b"Method Not Allowed".to_vec())
            .unwrap_or_else(|_| Response::new(Vec::new()));
    }

    // Strict single-slot path check: reject anything other than `/custom`.
    if request.uri().path() != WALLPAPER_SLOT_PATH {
        return plain_response(StatusCode::FORBIDDEN, "Forbidden");
    }

    let vp = video_path(wallpaper_dir);
    let stat = match fs::symlink_metadata(&vp) {
        Ok(s) if s.file_type().is_file() && s.len() > 0 => s,
        _ => return plain_response(StatusCode::NOT_FOUND, "Not Found"),
    };
    let file_len = stat.len();

    let mime_type = inspect_video(wallpaper_dir)
        .ok()
        .flatten()
        .map(|m| m.mime_type)
        .filter(|m| is_allowed_mime(m))
        .unwrap_or_else(|| "video/mp4".to_string());

    if let Some(range_header) = request.headers().get(header::RANGE) {
        let Ok(range_str) = range_header.to_str() else {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{file_len}"))
                .header(header::ACCEPT_RANGES, "bytes")
                .body(Vec::new())
                .unwrap_or_else(|_| Response::new(Vec::new()));
        };

        let Some(range) = parse_byte_range(range_str, file_len) else {
            return Response::builder()
                .status(StatusCode::RANGE_NOT_SATISFIABLE)
                .header(header::CONTENT_RANGE, format!("bytes */{file_len}"))
                .header(header::ACCEPT_RANGES, "bytes")
                .body(Vec::new())
                .unwrap_or_else(|_| Response::new(Vec::new()));
        };

        let content_len = range.end - range.start + 1;
        let body = if method == Method::HEAD {
            Vec::new()
        } else {
            match read_file_slice(&vp, range.start, content_len as usize) {
                Ok(buf) => buf,
                Err(_) => return plain_response(StatusCode::INTERNAL_SERVER_ERROR, "Read error"),
            }
        };

        return Response::builder()
            .status(StatusCode::PARTIAL_CONTENT)
            .header(header::CONTENT_TYPE, &mime_type)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(
                header::CONTENT_RANGE,
                format!("bytes {}-{}/{file_len}", range.start, range.end),
            )
            .header(header::CONTENT_LENGTH, content_len.to_string())
            .header(header::CACHE_CONTROL, "no-store")
            .body(body)
            .unwrap_or_else(|_| Response::new(Vec::new()));
    }

    // No Range header: for HEAD return metadata; for GET return 200 (bounded).
    if method == Method::HEAD {
        return Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, &mime_type)
            .header(header::ACCEPT_RANGES, "bytes")
            .header(header::CONTENT_LENGTH, file_len.to_string())
            .header(header::CACHE_CONTROL, "no-store")
            .body(Vec::new())
            .unwrap_or_else(|_| Response::new(Vec::new()));
    }

    if file_len > MAX_WALLPAPER_VIDEO_BYTES {
        return plain_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Wallpaper exceeds size limit",
        );
    }

    let body = match read_file_slice(&vp, 0, file_len as usize) {
        Ok(buf) => buf,
        Err(_) => return plain_response(StatusCode::INTERNAL_SERVER_ERROR, "Read error"),
    };

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, &mime_type)
        .header(header::ACCEPT_RANGES, "bytes")
        .header(header::CONTENT_LENGTH, body.len().to_string())
        .header(header::CACHE_CONTROL, "no-store")
        .body(body)
        .unwrap_or_else(|_| Response::new(Vec::new()))
}

fn read_file_slice(path: &Path, offset: u64, len: usize) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    file.seek(SeekFrom::Start(offset))?;
    let mut buf = vec![0u8; len];
    file.read_exact(&mut buf)?;
    Ok(buf)
}

// --- Pure-Rust ISO BMFF (MP4 / MOV) Prober -----------------------------------

fn read_u16_be(buf: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_be_bytes(buf.get(off..off + 2)?.try_into().ok()?))
}

fn read_u32_be(buf: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_be_bytes(buf.get(off..off + 4)?.try_into().ok()?))
}

fn read_u64_be(buf: &[u8], off: usize) -> Option<u64> {
    Some(u64::from_be_bytes(buf.get(off..off + 8)?.try_into().ok()?))
}

#[derive(Default)]
struct IsoBmffInfo {
    is_quicktime: bool,
    movie_duration_secs: Option<f64>,
    video_width: u32,
    video_height: u32,
    video_duration_secs: Option<f64>,
    video_fps: Option<f64>,
}

fn probe_isobmff_video(
    file: &mut File,
    file_len: u64,
    source_path: &Path,
) -> Result<ProbedVideo, String> {
    let mut info = IsoBmffInfo::default();
    let mut offset: u64 = 0;
    let mut saw_ftyp = false;
    let mut saw_moov = false;

    while offset + 8 <= file_len {
        file.seek(SeekFrom::Start(offset))
            .map_err(|e| format!("Couldn't seek MP4/MOV container: {e}"))?;
        let mut hdr = [0u8; 8];
        file.read_exact(&mut hdr)
            .map_err(|e| format!("Couldn't read MP4/MOV box header: {e}"))?;
        let size32 = u32::from_be_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let box_type = [hdr[4], hdr[5], hdr[6], hdr[7]];

        let (box_size, header_len): (u64, u64) = if size32 == 1 {
            if offset + 16 > file_len {
                break;
            }
            let mut ext = [0u8; 8];
            file.read_exact(&mut ext)
                .map_err(|e| format!("Couldn't read extended MP4/MOV box size: {e}"))?;
            (u64::from_be_bytes(ext), 16)
        } else if size32 == 0 {
            (file_len - offset, 8)
        } else {
            (u64::from(size32), 8)
        };

        if box_size < header_len || offset.saturating_add(box_size) > file_len {
            break;
        }
        let payload_len = box_size - header_len;

        if &box_type == b"ftyp" {
            saw_ftyp = true;
            let read_len = payload_len.min(64) as usize;
            let mut buf = vec![0u8; read_len];
            if file.read_exact(&mut buf).is_ok() && buf.len() >= 4 {
                if &buf[0..4] == b"qt  " {
                    info.is_quicktime = true;
                }
            }
        } else if &box_type == b"moov" {
            saw_moov = true;
            if payload_len > MAX_PROBE_METADATA_BYTES {
                return Err("The video's metadata header is unexpectedly large.".to_string());
            }
            let mut moov = vec![0u8; payload_len as usize];
            file.read_exact(&mut moov)
                .map_err(|e| format!("Couldn't read MP4/MOV metadata: {e}"))?;
            parse_moov(&moov, &mut info);
        }

        offset = offset.saturating_add(box_size);
        if saw_ftyp && saw_moov {
            break;
        }
    }

    if !saw_moov {
        return Err(
            "Couldn't find MP4/MOV movie metadata (`moov`). The file may be corrupt or incomplete."
                .to_string(),
        );
    }

    let duration_secs = info
        .video_duration_secs
        .or(info.movie_duration_secs)
        .unwrap_or(0.0);
    let fps = info.video_fps.unwrap_or(0.0);
    let bitrate_bps = if duration_secs > 0.0 {
        ((file_len as f64 * 8.0) / duration_secs).round() as u64
    } else {
        0
    };
    let ext_is_mov = source_path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("mov"));
    let mime_type = if info.is_quicktime || ext_is_mov {
        "video/quicktime".to_string()
    } else {
        "video/mp4".to_string()
    };

    Ok(ProbedVideo {
        mime_type,
        size_bytes: file_len,
        width: info.video_width,
        height: info.video_height,
        duration_secs,
        fps,
        bitrate_bps,
    })
}

fn iter_boxes(data: &[u8]) -> impl Iterator<Item = ([u8; 4], &[u8])> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        if pos + 8 > data.len() {
            return None;
        }
        let size32 = read_u32_be(data, pos)?;
        let box_type: [u8; 4] = data[pos + 4..pos + 8].try_into().ok()?;
        let (box_size, header_len) = if size32 == 1 {
            let s64 = read_u64_be(data, pos + 8)? as usize;
            (s64, 16usize)
        } else if size32 == 0 {
            (data.len() - pos, 8usize)
        } else {
            (size32 as usize, 8usize)
        };
        if box_size < header_len || pos + box_size > data.len() {
            return None;
        }
        let payload = &data[pos + header_len..pos + box_size];
        pos += box_size;
        Some((box_type, payload))
    })
}

fn parse_moov(moov: &[u8], info: &mut IsoBmffInfo) {
    for (box_type, payload) in iter_boxes(moov) {
        if &box_type == b"mvhd" {
            if let Some(dur) = parse_mvhd_duration(payload) {
                info.movie_duration_secs = Some(dur);
            }
        } else if &box_type == b"trak" {
            parse_trak(payload, info);
        }
    }
}

fn parse_mvhd_duration(payload: &[u8]) -> Option<f64> {
    let version = *payload.first()?;
    let (timescale, duration) = if version == 1 {
        let ts = read_u32_be(payload, 20)?;
        let dur = read_u64_be(payload, 24)?;
        (u64::from(ts), dur)
    } else {
        let ts = read_u32_be(payload, 12)?;
        let dur = read_u32_be(payload, 16)?;
        (u64::from(ts), u64::from(dur))
    };
    if timescale == 0 || duration == 0 {
        return None;
    }
    Some(duration as f64 / timescale as f64)
}

fn parse_trak(trak: &[u8], info: &mut IsoBmffInfo) {
    let mut tkhd_dims: Option<(u32, u32)> = None;
    let mut is_video = false;
    let mut mdhd_timescale: Option<u64> = None;
    let mut mdhd_duration_secs: Option<f64> = None;
    let mut stsd_dims: Option<(u32, u32)> = None;
    let mut stts_samples: u64 = 0;
    let mut stts_ticks: u64 = 0;

    for (box_type, payload) in iter_boxes(trak) {
        if &box_type == b"tkhd" {
            tkhd_dims = parse_tkhd_dims(payload);
        } else if &box_type == b"mdia" {
            for (mtype, mpay) in iter_boxes(payload) {
                if &mtype == b"hdlr" && mpay.len() >= 12 && &mpay[8..12] == b"vide" {
                    is_video = true;
                } else if &mtype == b"mdhd" {
                    if let Some((ts, dur)) = parse_mdhd(mpay) {
                        mdhd_timescale = Some(ts);
                        if ts > 0 && dur > 0 {
                            mdhd_duration_secs = Some(dur as f64 / ts as f64);
                        }
                    }
                } else if &mtype == b"minf" {
                    for (itype, ipay) in iter_boxes(mpay) {
                        if &itype == b"stbl" {
                            for (stype, spay) in iter_boxes(ipay) {
                                if &stype == b"stsd" {
                                    stsd_dims = parse_stsd_video_dims(spay);
                                } else if &stype == b"stts" {
                                    if let Some((samples, ticks)) = parse_stts(spay) {
                                        stts_samples = samples;
                                        stts_ticks = ticks;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    if !is_video {
        return;
    }
    if let Some((w, h)) = stsd_dims.or(tkhd_dims) {
        if w > 0 && h > 0 {
            info.video_width = w;
            info.video_height = h;
        }
    }
    if let Some(dur) = mdhd_duration_secs {
        info.video_duration_secs = Some(dur);
    }
    if stts_samples > 0 && stts_ticks > 0 {
        if let Some(ts) = mdhd_timescale.filter(|&t| t > 0) {
            let stts_dur_secs = stts_ticks as f64 / ts as f64;
            if info.video_duration_secs.is_none() && stts_dur_secs > 0.0 {
                info.video_duration_secs = Some(stts_dur_secs);
            }
            if stts_dur_secs > 0.0 {
                info.video_fps = Some(stts_samples as f64 / stts_dur_secs);
            }
        }
    }
}

fn parse_tkhd_dims(payload: &[u8]) -> Option<(u32, u32)> {
    let version = *payload.first()?;
    let dims_off = if version == 1 { 88 } else { 76 };
    let w_fixed = read_u32_be(payload, dims_off)?;
    let h_fixed = read_u32_be(payload, dims_off + 4)?;
    let w = w_fixed >> 16;
    let h = h_fixed >> 16;
    if w > 0 && h > 0 {
        Some((w, h))
    } else {
        None
    }
}

fn parse_mdhd(payload: &[u8]) -> Option<(u64, u64)> {
    let version = *payload.first()?;
    if version == 1 {
        let ts = read_u32_be(payload, 20)?;
        let dur = read_u64_be(payload, 24)?;
        Some((u64::from(ts), dur))
    } else {
        let ts = read_u32_be(payload, 12)?;
        let dur = read_u32_be(payload, 16)?;
        Some((u64::from(ts), u64::from(dur)))
    }
}

fn parse_stsd_video_dims(payload: &[u8]) -> Option<(u32, u32)> {
    // FullBox (4 bytes) + entry_count (4 bytes) + VisualSampleEntry:
    // size(4) + format(4) + reserved(6) + data_ref_idx(2) + pre_defined/reserved(16) + width(2) + height(2)
    // Total offset from start of stsd payload to width: 8 + 32 = 40.
    let entry_count = read_u32_be(payload, 4)?;
    if entry_count == 0 {
        return None;
    }
    let w = u32::from(read_u16_be(payload, 40)?);
    let h = u32::from(read_u16_be(payload, 42)?);
    if w > 0 && h > 0 {
        Some((w, h))
    } else {
        None
    }
}

fn parse_stts(payload: &[u8]) -> Option<(u64, u64)> {
    // FullBox (4 bytes) + entry_count (4 bytes) + entries (count u32, delta u32)
    let entry_count = read_u32_be(payload, 4)? as usize;
    let mut total_samples: u64 = 0;
    let mut total_ticks: u64 = 0;
    let max_entries = ((payload.len().saturating_sub(8)) / 8).min(entry_count);
    for i in 0..max_entries {
        let off = 8 + i * 8;
        let count = u64::from(read_u32_be(payload, off)?);
        let delta = u64::from(read_u32_be(payload, off + 4)?);
        total_samples = total_samples.saturating_add(count);
        total_ticks = total_ticks.saturating_add(count.saturating_mul(delta));
    }
    if total_samples > 0 && total_ticks > 0 {
        Some((total_samples, total_ticks))
    } else {
        None
    }
}

// --- Pure-Rust Matroska / WebM (EBML) Prober ---------------------------------

fn read_ebml_vint_id(buf: &[u8], pos: usize) -> Option<(u32, usize)> {
    let first = *buf.get(pos)?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 4 || pos + len > buf.len() {
        return None;
    }
    let mut val = 0u32;
    for b in &buf[pos..pos + len] {
        val = (val << 8) | u32::from(*b);
    }
    Some((val, len))
}

fn read_ebml_vint_size(buf: &[u8], pos: usize) -> Option<(u64, usize, bool)> {
    let first = *buf.get(pos)?;
    if first == 0 {
        return None;
    }
    let len = first.leading_zeros() as usize + 1;
    if len > 8 || pos + len > buf.len() {
        return None;
    }
    let mask = if len == 8 { 0 } else { (1u8 << (8 - len)) - 1 };
    let mut val = u64::from(first & mask);
    let mut all_ones = (first & mask) == mask;
    for &b in &buf[pos + 1..pos + len] {
        val = (val << 8) | u64::from(b);
        if b != 0xFF {
            all_ones = false;
        }
    }
    Some((val, len, all_ones))
}

fn read_ebml_uint(data: &[u8]) -> Option<u64> {
    if data.is_empty() || data.len() > 8 {
        return None;
    }
    let mut val = 0u64;
    for &b in data {
        val = (val << 8) | u64::from(b);
    }
    Some(val)
}

fn read_ebml_float(data: &[u8]) -> Option<f64> {
    match data.len() {
        4 => Some(f64::from(f32::from_be_bytes(data.try_into().ok()?))),
        8 => Some(f64::from_be_bytes(data.try_into().ok()?)),
        _ => None,
    }
}

fn read_ebml_header_from_file(
    file: &mut File,
    offset: u64,
    file_len: u64,
) -> Option<(u32, u64, u64, bool)> {
    if offset >= file_len {
        return None;
    }
    file.seek(SeekFrom::Start(offset)).ok()?;
    let to_read = (file_len - offset).min(12) as usize;
    let mut buf = [0u8; 12];
    file.read_exact(&mut buf[..to_read]).ok()?;
    let (id, id_len) = read_ebml_vint_id(&buf[..to_read], 0)?;
    let (size, size_len, unknown) = read_ebml_vint_size(&buf[..to_read], id_len)?;
    Some((id, (id_len + size_len) as u64, size, unknown))
}

fn probe_ebml_video(file: &mut File, file_len: u64) -> Result<ProbedVideo, String> {
    // 1. EBML Header (0x1A45DFA3)
    let (ebml_id, ebml_hdr_len, ebml_size, _) = read_ebml_header_from_file(file, 0, file_len)
        .ok_or_else(|| "Couldn't read WebM/EBML header.".to_string())?;
    if ebml_id != 0x1A45_DFA3 || ebml_size > 1024 * 1024 {
        return Err("Invalid WebM/EBML header.".to_string());
    }
    let mut ebml_buf = vec![0u8; ebml_size as usize];
    file.seek(SeekFrom::Start(ebml_hdr_len))
        .and_then(|_| file.read_exact(&mut ebml_buf))
        .map_err(|e| format!("Couldn't read WebM header payload: {e}"))?;
    let doctype = find_ebml_string(&ebml_buf, 0x4282);
    if let Some(ref dt) = doctype {
        if dt != "webm" && dt != "matroska" {
            return Err(format!("Unsupported EBML document type: {dt}"));
        }
    }

    // 2. Segment (0x18538067)
    let seg_off = ebml_hdr_len + ebml_size;
    let (seg_id, seg_hdr_len, seg_size, seg_unknown) =
        read_ebml_header_from_file(file, seg_off, file_len)
            .ok_or_else(|| "Couldn't find WebM Segment element.".to_string())?;
    if seg_id != 0x1853_8067 {
        return Err("Missing WebM Segment element.".to_string());
    }
    let seg_end = if seg_unknown {
        file_len
    } else {
        seg_off
            .saturating_add(seg_hdr_len)
            .saturating_add(seg_size)
            .min(file_len)
    };

    let mut timestamp_scale_ns: u64 = 1_000_000;
    let mut raw_duration: Option<f64> = None;
    let mut width: u32 = 0;
    let mut height: u32 = 0;
    let mut default_duration_ns: Option<u64> = None;

    let mut pos = seg_off + seg_hdr_len;
    let mut saw_info = false;
    let mut saw_tracks = false;
    let mut scanned = 0usize;

    while pos < seg_end && scanned < 256 {
        scanned += 1;
        let Some((id, hdr_len, size, unknown)) = read_ebml_header_from_file(file, pos, seg_end)
        else {
            break;
        };
        let payload_off = pos + hdr_len;
        if id == 0x1549_A966 && !unknown && size <= MAX_PROBE_METADATA_BYTES {
            // Segment Info
            let mut buf = vec![0u8; size as usize];
            if file
                .seek(SeekFrom::Start(payload_off))
                .and_then(|_| file.read_exact(&mut buf))
                .is_ok()
            {
                parse_ebml_info(&buf, &mut timestamp_scale_ns, &mut raw_duration);
                saw_info = true;
            }
        } else if id == 0x1654_AE6B && !unknown && size <= MAX_PROBE_METADATA_BYTES {
            // Tracks
            let mut buf = vec![0u8; size as usize];
            if file
                .seek(SeekFrom::Start(payload_off))
                .and_then(|_| file.read_exact(&mut buf))
                .is_ok()
            {
                parse_ebml_tracks(&buf, &mut width, &mut height, &mut default_duration_ns);
                saw_tracks = true;
            }
        }
        if saw_info && saw_tracks {
            break;
        }
        if unknown {
            break;
        }
        pos = payload_off.saturating_add(size);
    }

    let duration_secs = raw_duration
        .map(|d| (d * timestamp_scale_ns as f64) / 1_000_000_000.0)
        .unwrap_or(0.0);
    let fps = default_duration_ns
        .filter(|&ns| ns > 0)
        .map(|ns| 1_000_000_000.0 / ns as f64)
        .unwrap_or(0.0);
    let bitrate_bps = if duration_secs > 0.0 {
        ((file_len as f64 * 8.0) / duration_secs).round() as u64
    } else {
        0
    };

    Ok(ProbedVideo {
        mime_type: "video/webm".to_string(),
        size_bytes: file_len,
        width,
        height,
        duration_secs,
        fps,
        bitrate_bps,
    })
}

fn iter_ebml(data: &[u8]) -> impl Iterator<Item = (u32, &[u8])> {
    let mut pos = 0usize;
    std::iter::from_fn(move || {
        if pos >= data.len() {
            return None;
        }
        let (id, id_len) = read_ebml_vint_id(data, pos)?;
        let (size, size_len, unknown) = read_ebml_vint_size(data, pos + id_len)?;
        let payload_start = pos + id_len + size_len;
        if unknown || payload_start + (size as usize) > data.len() {
            return None;
        }
        let payload = &data[payload_start..payload_start + (size as usize)];
        pos = payload_start + (size as usize);
        Some((id, payload))
    })
}

fn find_ebml_string(data: &[u8], target_id: u32) -> Option<String> {
    for (id, payload) in iter_ebml(data) {
        if id == target_id {
            return std::str::from_utf8(payload)
                .ok()
                .map(|s| s.trim_end_matches('\0').to_string());
        }
    }
    None
}

fn parse_ebml_info(data: &[u8], timestamp_scale_ns: &mut u64, duration: &mut Option<f64>) {
    for (id, payload) in iter_ebml(data) {
        if id == 0x2AD7_B1 {
            if let Some(scale) = read_ebml_uint(payload).filter(|&s| s > 0) {
                *timestamp_scale_ns = scale;
            }
        } else if id == 0x4489 {
            *duration = read_ebml_float(payload);
        }
    }
}

fn parse_ebml_tracks(
    data: &[u8],
    width: &mut u32,
    height: &mut u32,
    default_duration_ns: &mut Option<u64>,
) {
    parse_ebml_tracks_depth(data, width, height, default_duration_ns, 0);
}

fn parse_ebml_tracks_depth(
    data: &[u8],
    width: &mut u32,
    height: &mut u32,
    default_duration_ns: &mut Option<u64>,
    depth: usize,
) {
    if depth >= MAX_CONTAINER_DEPTH {
        return;
    }
    for (id, payload) in iter_ebml(data) {
        if id != 0xAE {
            continue;
        }
        let mut is_video = false;
        let mut track_default_dur: Option<u64> = None;
        let mut track_w: u32 = 0;
        let mut track_h: u32 = 0;
        for (cid, cpay) in iter_ebml(payload) {
            match cid {
                0x83 => {
                    if read_ebml_uint(cpay) == Some(1) {
                        is_video = true;
                    }
                }
                0x23E3_83 => {
                    track_default_dur = read_ebml_uint(cpay);
                }
                0xE0 => {
                    for (vid, vpay) in iter_ebml(cpay) {
                        if vid == 0xB0 {
                            track_w = read_ebml_uint(vpay).unwrap_or(0) as u32;
                        } else if vid == 0xBA {
                            track_h = read_ebml_uint(vpay).unwrap_or(0) as u32;
                        }
                    }
                }
                _ => {}
            }
        }
        if is_video && track_w > 0 && track_h > 0 {
            *width = track_w;
            *height = track_h;
            *default_duration_ns = track_default_dur;
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
        let len = (8 + payload.len()) as u32;
        let mut out = Vec::with_capacity(len as usize);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(kind);
        out.extend_from_slice(payload);
        out
    }

    fn build_synthetic_mp4(
        width: u16,
        height: u16,
        fps: u32,
        duration_secs: u32,
        mdat_size: usize,
    ) -> Vec<u8> {
        let timescale: u32 = 1000;
        let dur_ticks = timescale * duration_secs;
        let sample_count = fps * duration_secs;
        let sample_delta = timescale / fps.max(1);

        let ftyp = mp4_box(b"ftyp", b"isom\x00\x00\x02\x00isommp41");

        // mvhd v0
        let mut mvhd_payload = vec![0u8; 100];
        mvhd_payload[12..16].copy_from_slice(&timescale.to_be_bytes());
        mvhd_payload[16..20].copy_from_slice(&dur_ticks.to_be_bytes());
        let mvhd = mp4_box(b"mvhd", &mvhd_payload);

        // tkhd v0
        let mut tkhd_payload = vec![0u8; 84];
        tkhd_payload[76..80].copy_from_slice(&(u32::from(width) << 16).to_be_bytes());
        tkhd_payload[80..84].copy_from_slice(&(u32::from(height) << 16).to_be_bytes());
        let tkhd = mp4_box(b"tkhd", &tkhd_payload);

        // mdhd v0
        let mut mdhd_payload = vec![0u8; 24];
        mdhd_payload[12..16].copy_from_slice(&timescale.to_be_bytes());
        mdhd_payload[16..20].copy_from_slice(&dur_ticks.to_be_bytes());
        let mdhd = mp4_box(b"mdhd", &mdhd_payload);

        // hdlr (vide)
        let mut hdlr_payload = vec![0u8; 24];
        hdlr_payload[8..12].copy_from_slice(b"vide");
        let hdlr = mp4_box(b"hdlr", &hdlr_payload);

        // stsd with visual sample entry
        let mut stsd_payload = vec![0u8; 48];
        stsd_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        stsd_payload[40..42].copy_from_slice(&width.to_be_bytes());
        stsd_payload[42..44].copy_from_slice(&height.to_be_bytes());
        let stsd = mp4_box(b"stsd", &stsd_payload);

        // stts
        let mut stts_payload = vec![0u8; 16];
        stts_payload[4..8].copy_from_slice(&1u32.to_be_bytes());
        stts_payload[8..12].copy_from_slice(&sample_count.to_be_bytes());
        stts_payload[12..16].copy_from_slice(&sample_delta.to_be_bytes());
        let stts = mp4_box(b"stts", &stts_payload);

        let stbl = mp4_box(b"stbl", &[stsd, stts].concat());
        let minf = mp4_box(b"minf", &stbl);
        let mdia = mp4_box(b"mdia", &[mdhd, hdlr, minf].concat());
        let trak = mp4_box(b"trak", &[tkhd, mdia].concat());
        let moov = mp4_box(b"moov", &[mvhd, trak].concat());
        let mdat = mp4_box(b"mdat", &vec![0xAB; mdat_size]);

        [ftyp, mdat, moov].concat()
    }

    fn ebml_vint_size(len: usize) -> Vec<u8> {
        if len < 0x7F {
            vec![(0x80 | len) as u8]
        } else {
            let v = 0x4000u16 | (len as u16);
            v.to_be_bytes().to_vec()
        }
    }

    fn ebml_elem(id: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(id);
        out.extend_from_slice(&ebml_vint_size(payload.len()));
        out.extend_from_slice(payload);
        out
    }

    fn build_synthetic_webm(width: u16, height: u16, fps: f64, duration_secs: f64) -> Vec<u8> {
        let doctype = ebml_elem(&[0x42, 0x82], b"webm");
        let ebml = ebml_elem(&[0x1A, 0x45, 0xDF, 0xA3], &doctype);

        let ts_scale = ebml_elem(&[0x2A, 0xD7, 0xB1], &1_000_000u32.to_be_bytes());
        let dur_ms = (duration_secs * 1000.0) as f32;
        let dur = ebml_elem(&[0x44, 0x89], &dur_ms.to_be_bytes());
        let info = ebml_elem(&[0x15, 0x49, 0xA9, 0x66], &[ts_scale, dur].concat());

        let track_type = ebml_elem(&[0x83], &[1]);
        let def_dur_ns = (1_000_000_000.0 / fps).round() as u32;
        let def_dur = ebml_elem(&[0x23, 0xE3, 0x83], &def_dur_ns.to_be_bytes());
        let pw = ebml_elem(&[0xB0], &width.to_be_bytes());
        let ph = ebml_elem(&[0xBA], &height.to_be_bytes());
        let video = ebml_elem(&[0xE0], &[pw, ph].concat());
        let entry = ebml_elem(&[0xAE], &[track_type, def_dur, video].concat());
        let tracks = ebml_elem(&[0x16, 0x54, 0xAE, 0x6B], &entry);

        let segment = ebml_elem(&[0x18, 0x53, 0x80, 0x67], &[info, tracks].concat());
        [ebml, segment].concat()
    }

    #[test]
    fn probes_valid_mp4_and_webm_within_caps() {
        let tmp = TempDir::new().unwrap();
        let mp4_path = tmp.path().join("clip.mp4");
        fs::write(&mp4_path, build_synthetic_mp4(1920, 1080, 25, 10, 4096)).unwrap();
        let probed = probe_and_validate_video(&mp4_path).expect("valid mp4");
        assert_eq!(probed.width, 1920);
        assert_eq!(probed.height, 1080);
        assert_eq!(probed.mime_type, "video/mp4");
        assert!((probed.duration_secs - 10.0).abs() < 0.1);
        assert!((probed.fps - 25.0).abs() < 0.1);

        let webm_path = tmp.path().join("loop.webm");
        fs::write(&webm_path, build_synthetic_webm(1920, 1080, 30.0, 15.0)).unwrap();
        let probed_w = probe_and_validate_video(&webm_path).expect("valid webm");
        assert_eq!(probed_w.width, 1920);
        assert_eq!(probed_w.height, 1080);
        assert_eq!(probed_w.mime_type, "video/webm");
        assert!((probed_w.duration_secs - 15.0).abs() < 0.1);
        assert!((probed_w.fps - 30.0).abs() < 0.1);
    }

    #[test]
    fn rejects_oversized_resolution_fps_duration_and_bitrate() {
        let tmp = TempDir::new().unwrap();

        let uhd = tmp.path().join("4k.mp4");
        fs::write(&uhd, build_synthetic_mp4(3840, 2160, 25, 10, 1024)).unwrap();
        let err = probe_and_validate_video(&uhd).unwrap_err();
        assert!(err.contains("3840×2160") && err.contains("2560px"), "{err}");

        let high_fps = tmp.path().join("60fps.mp4");
        fs::write(&high_fps, build_synthetic_mp4(1920, 1080, 60, 10, 1024)).unwrap();
        let err = probe_and_validate_video(&high_fps).unwrap_err();
        assert!(err.contains("30 fps"), "{err}");

        let too_long = tmp.path().join("long.mp4");
        fs::write(&too_long, build_synthetic_mp4(1920, 1080, 25, 65, 1024)).unwrap();
        let err = probe_and_validate_video(&too_long).unwrap_err();
        assert!(err.contains("60-second"), "{err}");

        // 2 seconds at > 12 Mbps requires > 3 MB
        let high_bitrate = tmp.path().join("heavy.mp4");
        fs::write(
            &high_bitrate,
            build_synthetic_mp4(1920, 1080, 25, 2, 3_200_000),
        )
        .unwrap();
        let err = probe_and_validate_video(&high_bitrate).unwrap_err();
        assert!(err.contains("12 Mbps"), "{err}");
    }

    #[test]
    fn import_inspect_delete_and_range_streaming_work_end_to_end() {
        let tmp = TempDir::new().unwrap();
        let storage = tmp.path().join("wallpaper");
        let src = tmp.path().join("sample.mp4");
        let bytes = build_synthetic_mp4(1280, 720, 25, 5, 4096);
        fs::write(&src, &bytes).unwrap();

        assert!(inspect_video(&storage).unwrap().is_none());

        let meta = import_video(&storage, &src).expect("import succeeds");
        assert_eq!(meta.name, "sample.mp4");
        assert_eq!(meta.width, 1280);
        assert_eq!(meta.height, 720);
        assert_eq!(meta.size_bytes, bytes.len() as u64);
        assert!(meta.stream_url.contains("/custom?v="));

        let inspected = inspect_video(&storage).unwrap().expect("meta present");
        assert_eq!(inspected.revision, meta.revision);

        // 403 for any path outside `/custom`
        for bad_uri in [
            "waylode-wallpaper://localhost/",
            "waylode-wallpaper://localhost/other",
            "waylode-wallpaper://localhost/custom/extra",
            "waylode-wallpaper://localhost/../etc/passwd",
        ] {
            let req = Request::builder().uri(bad_uri).body(Vec::new()).unwrap();
            let resp = serve_wallpaper_request(&storage, &req);
            assert_eq!(resp.status(), StatusCode::FORBIDDEN, "uri={bad_uri}");
        }

        // 405 for non-GET/HEAD
        let post_req = Request::builder()
            .method(Method::POST)
            .uri("waylode-wallpaper://localhost/custom")
            .body(Vec::new())
            .unwrap();
        assert_eq!(
            serve_wallpaper_request(&storage, &post_req).status(),
            StatusCode::METHOD_NOT_ALLOWED
        );

        // WKWebView 2-byte initial probe: Range: bytes=0-1 -> 206 Partial Content
        let probe_req = Request::builder()
            .uri("waylode-wallpaper://localhost/custom?v=123")
            .header(header::RANGE, "bytes=0-1")
            .body(Vec::new())
            .unwrap();
        let probe_resp = serve_wallpaper_request(&storage, &probe_req);
        assert_eq!(probe_resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(
            probe_resp.headers().get(header::ACCEPT_RANGES).unwrap(),
            "bytes"
        );
        assert_eq!(
            probe_resp.headers().get(header::CONTENT_RANGE).unwrap(),
            &format!("bytes 0-1/{}", bytes.len())
        );
        assert_eq!(
            probe_resp.headers().get(header::CONTENT_LENGTH).unwrap(),
            "2"
        );
        assert_eq!(probe_resp.body(), &bytes[0..2]);

        // Open-ended Range: bytes=10-
        let open_req = Request::builder()
            .uri("waylode-wallpaper://localhost/custom")
            .header(header::RANGE, "bytes=10-")
            .body(Vec::new())
            .unwrap();
        let open_resp = serve_wallpaper_request(&storage, &open_req);
        assert_eq!(open_resp.status(), StatusCode::PARTIAL_CONTENT);
        assert_eq!(open_resp.body(), &bytes[10..]);

        // Out-of-bounds range -> 416
        let oob_req = Request::builder()
            .uri("waylode-wallpaper://localhost/custom")
            .header(header::RANGE, format!("bytes={}-", bytes.len() + 100))
            .body(Vec::new())
            .unwrap();
        assert_eq!(
            serve_wallpaper_request(&storage, &oob_req).status(),
            StatusCode::RANGE_NOT_SATISFIABLE
        );

        // Delete -> 404
        delete_video(&storage).unwrap();
        assert!(inspect_video(&storage).unwrap().is_none());
        let after_del = Request::builder()
            .uri("waylode-wallpaper://localhost/custom")
            .body(Vec::new())
            .unwrap();
        assert_eq!(
            serve_wallpaper_request(&storage, &after_del).status(),
            StatusCode::NOT_FOUND
        );
    }

    #[test]
    fn failed_import_preserves_existing_wallpaper() {
        let tmp = TempDir::new().unwrap();
        let storage = tmp.path().join("wallpaper");
        let good = tmp.path().join("good.mp4");
        fs::write(&good, build_synthetic_mp4(1280, 720, 25, 5, 2048)).unwrap();
        let first = import_video(&storage, &good).expect("first import");

        let bad = tmp.path().join("4k.mp4");
        fs::write(&bad, build_synthetic_mp4(3840, 2160, 25, 5, 2048)).unwrap();
        assert!(import_video(&storage, &bad).is_err());

        let still_there = inspect_video(&storage).unwrap().expect("preserved");
        assert_eq!(still_there.revision, first.revision);
    }
}
