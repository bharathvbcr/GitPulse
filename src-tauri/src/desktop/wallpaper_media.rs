//! Video wallpaper probe, off-thread transcode pipeline, and scoped asset protocol.
//!
//! Storing raw 150 MB 4K videos in IndexedDB duplicates huge blobs per webview
//! and stalls Chromium/WebKit storage. Instead, this module:
//!
//! 1. Probes a user-selected video off the main UI thread (`ffprobe`) for
//!    dimensions, duration, frame rate, codec, and bitrate.
//! 2. Normalizes oversized clips to a bounded 1080p 30 fps H.264/MP4 asset
//!    inside `$APPDATA/wallpapers/` (`ffmpeg`) with a hard timeout and RAII
//!    temporary-file cleanup on failure.
//! 3. Serves ONLY normalized wallpaper assets from `$APPDATA/wallpapers/` over
//!    the `waylode-asset` custom Tauri URI scheme with HTTP `Range` support.
//! 4. Deletes the normalized asset from disk when the user removes the custom
//!    video wallpaper.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, Runtime};

use crate::procguard::{self, Ownership};

/// Custom Tauri URI scheme serving normalized wallpaper files from `$APPDATA/wallpapers/`.
pub const WALLPAPER_ASSET_SCHEME: &str = "waylode-asset";

/// Ceiling for normalized wallpaper video width.
pub const MAX_VIDEO_WIDTH: u32 = 1920;
/// Ceiling for normalized wallpaper video height.
pub const MAX_VIDEO_HEIGHT: u32 = 1080;
/// Ceiling for normalized wallpaper video frame rate.
pub const MAX_VIDEO_FPS: f64 = 30.0;
/// Bitrate ceiling (8 Mbps) above which clips are re-encoded even if <= 1080p 30fps.
pub const MAX_VIDEO_BITRATE_BPS: u64 = 8_000_000;
/// Maximum accepted input video file size (150 MB).
pub const MAX_SOURCE_VIDEO_BYTES: u64 = 150 * 1024 * 1024;
/// Hard timeout for `ffprobe`.
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// Hard timeout for `ffmpeg` transcoding.
pub const TRANSCODE_TIMEOUT: Duration = Duration::from_secs(60);

const WALLPAPER_SUBDIR: &str = "wallpapers";
const METADATA_FILE: &str = "video_wallpaper.json";
const ALLOWED_VIDEO_EXTENSIONS: &[&str] = &["mp4", "webm", "mov", "m4v"];

/// Probed properties of a video file.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VideoProbe {
    pub width: u32,
    pub height: u32,
    pub duration_secs: f64,
    pub fps: f64,
    pub codec: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bitrate: Option<u64>,
}

/// Normalized wallpaper video asset stored on disk and served via [`WALLPAPER_ASSET_SCHEME`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NormalizedWallpaperVideo {
    pub asset_url: String,
    pub file_name: String,
    pub width: u32,
    pub height: u32,
    pub duration_secs: f64,
    pub fps: f64,
    pub transcoded: bool,
    pub size_bytes: u64,
}

/// Persisted metadata for the active disk-backed wallpaper video.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredVideoMeta {
    stored_file: String,
    file_name: String,
    width: u32,
    height: u32,
    duration_secs: f64,
    fps: f64,
    transcoded: bool,
    size_bytes: u64,
}

/// RAII guard that removes a temporary file unless explicitly committed.
pub struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    pub fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Disarms the guard after the temp file has been atomically renamed into place.
    pub fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

/// Returns the platform-appropriate URL for a filename served by [`WALLPAPER_ASSET_SCHEME`].
pub fn asset_url_for_filename(filename: &str) -> String {
    #[cfg(target_os = "windows")]
    {
        format!("http://{WALLPAPER_ASSET_SCHEME}.localhost/{filename}")
    }
    #[cfg(not(target_os = "windows"))]
    {
        format!("{WALLPAPER_ASSET_SCHEME}://localhost/{filename}")
    }
}

/// Validates that `filename` is a safe single path component with no traversal.
pub fn is_safe_asset_filename(filename: &str) -> bool {
    !filename.is_empty()
        && filename.len() <= 128
        && !filename.contains('/')
        && !filename.contains('\\')
        && !filename.contains("..")
        && filename
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// Parses a rational frame-rate string such as `"60000/1001"` or `"30/1"`.
pub fn parse_fps_rational(raw: &str) -> Option<f64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "0/0" {
        return None;
    }
    if let Some((num_s, den_s)) = trimmed.split_once('/') {
        let num: f64 = num_s.parse().ok()?;
        let den: f64 = den_s.parse().ok()?;
        if den <= 0.0 || !num.is_finite() || !den.is_finite() {
            return None;
        }
        let fps = num / den;
        if fps > 0.0 && fps.is_finite() {
            Some(fps)
        } else {
            None
        }
    } else {
        let fps: f64 = trimmed.parse().ok()?;
        if fps > 0.0 && fps.is_finite() {
            Some(fps)
        } else {
            None
        }
    }
}

/// Parses `ffprobe -v quiet -print_format json -show_format -show_streams` output.
pub fn parse_ffprobe_json(json_str: &str) -> Result<VideoProbe, String> {
    let value: serde_json::Value =
        serde_json::from_str(json_str).map_err(|err| format!("Invalid ffprobe JSON: {err}"))?;
    let streams = value
        .get("streams")
        .and_then(|s| s.as_array())
        .ok_or("ffprobe output contained no streams")?;
    let video_stream = streams
        .iter()
        .find(|s| s.get("codec_type").and_then(|t| t.as_str()) == Some("video"))
        .ok_or("No video stream found in file")?;

    let width = video_stream
        .get("width")
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&w| w > 0)
        .ok_or("Video stream has invalid width")?;
    let height = video_stream
        .get("height")
        .and_then(|v| v.as_u64())
        .and_then(|v| u32::try_from(v).ok())
        .filter(|&h| h > 0)
        .ok_or("Video stream has invalid height")?;

    let codec = video_stream
        .get("codec_name")
        .and_then(|v| v.as_str())
        .unwrap_or("unknown")
        .to_lowercase();

    let fps = video_stream
        .get("avg_frame_rate")
        .and_then(|v| v.as_str())
        .and_then(parse_fps_rational)
        .or_else(|| {
            video_stream
                .get("r_frame_rate")
                .and_then(|v| v.as_str())
                .and_then(parse_fps_rational)
        })
        .unwrap_or(30.0);

    let duration_secs = video_stream
        .get("duration")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| {
            value
                .get("format")
                .and_then(|f| f.get("duration"))
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<f64>().ok())
        })
        .filter(|d| d.is_finite() && *d >= 0.0)
        .unwrap_or(0.0);

    let bitrate = video_stream
        .get("bit_rate")
        .and_then(|v| v.as_str())
        .and_then(|s| s.parse::<u64>().ok())
        .or_else(|| {
            value
                .get("format")
                .and_then(|f| f.get("bit_rate"))
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse::<u64>().ok())
        });

    Ok(VideoProbe {
        width,
        height,
        duration_secs,
        fps,
        codec,
        bitrate,
    })
}

/// Returns whether a probed video must be transcoded to meet the 1080p 30 fps
/// H.264/MP4 ceiling.
pub fn needs_transcode(probe: &VideoProbe, source_ext: &str) -> bool {
    probe.width > MAX_VIDEO_WIDTH
        || probe.height > MAX_VIDEO_HEIGHT
        || probe.fps > MAX_VIDEO_FPS + 0.05
        || probe.bitrate.is_some_and(|bps| bps > MAX_VIDEO_BITRATE_BPS)
        || probe.codec != "h264"
        || !source_ext.eq_ignore_ascii_case("mp4")
}

/// Computes the target dimensions when downscaling within 1920x1080 while
/// keeping aspect ratio and even pixel dimensions (required by H.264 yuv420p).
pub fn bounded_dimensions(width: u32, height: u32) -> (u32, u32) {
    if width <= MAX_VIDEO_WIDTH && height <= MAX_VIDEO_HEIGHT {
        return (width, height);
    }
    let scale_w = f64::from(MAX_VIDEO_WIDTH) / f64::from(width.max(1));
    let scale_h = f64::from(MAX_VIDEO_HEIGHT) / f64::from(height.max(1));
    let scale = scale_w.min(scale_h);
    let mut out_w = ((f64::from(width) * scale).round() as u32).max(2);
    let mut out_h = ((f64::from(height) * scale).round() as u32).max(2);
    if out_w % 2 != 0 {
        out_w = out_w.saturating_sub(1).max(2);
    }
    if out_h % 2 != 0 {
        out_h = out_h.saturating_sub(1).max(2);
    }
    (out_w, out_h)
}

/// Builds the `ffmpeg` argument list for normalizing a video to <= 1080p 30 fps MP4.
pub fn build_transcode_args(input: &Path, output: &Path) -> Vec<String> {
    let vf = format!(
        "scale='min({MAX_VIDEO_WIDTH},iw)':'min({MAX_VIDEO_HEIGHT},ih)':force_original_aspect_ratio=decrease:force_divisible_by=2,fps='min(source_fps,{MAX_VIDEO_FPS})'"
    );
    vec![
        "-y".to_string(),
        "-i".to_string(),
        input.to_string_lossy().into_owned(),
        "-an".to_string(),
        "-vf".to_string(),
        vf,
        "-c:v".to_string(),
        "libx264".to_string(),
        "-preset".to_string(),
        "veryfast".to_string(),
        "-crf".to_string(),
        "24".to_string(),
        "-maxrate".to_string(),
        "6M".to_string(),
        "-bufsize".to_string(),
        "12M".to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "-movflags".to_string(),
        "+faststart".to_string(),
        output.to_string_lossy().into_owned(),
    ]
}

/// Runs a subprocess through `procguard::spawn` with a hard timeout and capped output.
fn run_with_timeout(
    program: &str,
    args: &[String],
    timeout: Duration,
    label: &str,
) -> Result<(bool, Vec<u8>, Vec<u8>), String> {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let (mut child, registration) = procguard::spawn(&mut cmd, label, Ownership::Owned)
        .map_err(|err| format!("Failed to start {program}: {err}"))?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();

    let stdout_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let stderr_buf = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));

    let stdout_target = std::sync::Arc::clone(&stdout_buf);
    let stdout_handle =
        crate::supervisor::spawn_one_of_many("wallpaper-stdout", "wallpaper-media", move || {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stdout_pipe {
                let _ = pipe.take(2 * 1024 * 1024).read_to_end(&mut buf);
            }
            if let Ok(mut guard) = stdout_target.lock() {
                *guard = buf;
            }
        });
    let stderr_target = std::sync::Arc::clone(&stderr_buf);
    let stderr_handle =
        crate::supervisor::spawn_one_of_many("wallpaper-stderr", "wallpaper-media", move || {
            let mut buf = Vec::new();
            if let Some(ref mut pipe) = stderr_pipe {
                let _ = pipe.take(512 * 1024).read_to_end(&mut buf);
            }
            if let Ok(mut guard) = stderr_target.lock() {
                *guard = buf;
            }
        });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match registration.poll(|| child.try_wait()) {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = registration.stop_and_reap(&mut child, Duration::from_secs(2));
                    break None;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                let _ = registration.stop_and_reap(&mut child, Duration::from_secs(2));
                return Err(format!("Failed waiting for {program}: {err}"));
            }
        }
    };

    if let Ok(handle) = stdout_handle {
        let _ = handle.join();
    }
    if let Ok(handle) = stderr_handle {
        let _ = handle.join();
    }
    let stdout = stdout_buf
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();
    let stderr = stderr_buf
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default();

    match status {
        Some(exit) => Ok((exit.success(), stdout, stderr)),
        None => Err(format!(
            "{program} timed out after {} seconds",
            timeout.as_secs()
        )),
    }
}

fn probe_video_file(input: &Path) -> Result<VideoProbe, String> {
    let args = vec![
        "-v".to_string(),
        "quiet".to_string(),
        "-print_format".to_string(),
        "json".to_string(),
        "-show_format".to_string(),
        "-show_streams".to_string(),
        input.to_string_lossy().into_owned(),
    ];
    let (ok, stdout, stderr) =
        run_with_timeout("ffprobe", &args, PROBE_TIMEOUT, "wallpaper-probe")?;
    if !ok {
        let detail = String::from_utf8_lossy(&stderr);
        return Err(format!("ffprobe failed: {}", detail.trim()));
    }
    let text = String::from_utf8(stdout).map_err(|_| "ffprobe output was not UTF-8")?;
    parse_ffprobe_json(&text)
}

fn wallpaper_dir<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    let base = app
        .path()
        .app_data_dir()
        .map_err(|err| format!("Could not resolve app data directory: {err}"))?;
    Ok(base.join(WALLPAPER_SUBDIR))
}

fn clean_wallpaper_dir_videos(dir: &Path, keep_file: Option<&str>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if name_str == METADATA_FILE {
            continue;
        }
        if keep_file.is_some_and(|keep| keep == name_str) {
            continue;
        }
        let _ = fs::remove_file(entry.path());
    }
}

/// Core import pipeline parameterized by destination directory so unit tests can
/// exercise it directly without a Tauri runtime.
pub fn import_video_into_dir(
    source_path: &Path,
    dest_dir: &Path,
) -> Result<NormalizedWallpaperVideo, String> {
    let metadata =
        fs::metadata(source_path).map_err(|err| format!("Could not read video file: {err}"))?;
    if !metadata.is_file() {
        return Err("Selected wallpaper path is not a file".to_string());
    }
    if metadata.len() == 0 {
        return Err("The video file is empty.".to_string());
    }
    if metadata.len() > MAX_SOURCE_VIDEO_BYTES {
        return Err(format!(
            "The video is larger than {} MB. Use a shorter or smaller copy.",
            MAX_SOURCE_VIDEO_BYTES / (1024 * 1024)
        ));
    }

    let source_ext = source_path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if !ALLOWED_VIDEO_EXTENSIONS.contains(&source_ext.as_str()) {
        return Err("Unsupported video format. Use an MP4, WebM or MOV video.".to_string());
    }

    fs::create_dir_all(dest_dir)
        .map_err(|err| format!("Could not create wallpaper directory: {err}"))?;

    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let pid = std::process::id();
    let final_filename = format!("wallpaper-{pid}-{nonce}.mp4");
    let final_path = dest_dir.join(&final_filename);
    let temp_path = dest_dir.join(format!("wallpaper-{pid}-{nonce}.tmp.mp4"));
    let mut temp_guard = TempFileGuard::new(temp_path.clone());

    let probe = probe_video_file(source_path)?;
    let should_transcode = needs_transcode(&probe, &source_ext);

    let (width, height, fps, transcoded) = if should_transcode {
        let args = build_transcode_args(source_path, &temp_path);
        let (ok, _stdout, stderr) =
            run_with_timeout("ffmpeg", &args, TRANSCODE_TIMEOUT, "wallpaper-transcode")?;
        if !ok {
            let detail = String::from_utf8_lossy(&stderr);
            return Err(format!(
                "Could not optimize video wallpaper with ffmpeg: {}",
                detail.lines().last().unwrap_or("transcode failed").trim()
            ));
        }
        let (out_w, out_h) = bounded_dimensions(probe.width, probe.height);
        (out_w, out_h, probe.fps.min(MAX_VIDEO_FPS), true)
    } else {
        fs::copy(source_path, &temp_path)
            .map_err(|err| format!("Could not store video wallpaper: {err}"))?;
        (probe.width, probe.height, probe.fps, false)
    };

    fs::rename(&temp_path, &final_path)
        .map_err(|err| format!("Could not finalize video wallpaper: {err}"))?;
    temp_guard.disarm();

    let size_bytes = fs::metadata(&final_path).map(|m| m.len()).unwrap_or(0);
    let file_name = source_path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("wallpaper.mp4")
        .chars()
        .take(120)
        .collect::<String>();

    let stored_meta = StoredVideoMeta {
        stored_file: final_filename.clone(),
        file_name: file_name.clone(),
        width,
        height,
        duration_secs: probe.duration_secs,
        fps,
        transcoded,
        size_bytes,
    };
    let meta_path = dest_dir.join(METADATA_FILE);
    let meta_tmp = dest_dir.join("video_wallpaper.json.tmp");
    let mut meta_guard = TempFileGuard::new(meta_tmp.clone());
    let serialized = serde_json::to_string(&stored_meta)
        .map_err(|err| format!("Could not serialize wallpaper metadata: {err}"))?;
    fs::write(&meta_tmp, serialized)
        .map_err(|err| format!("Could not write wallpaper metadata: {err}"))?;
    fs::rename(&meta_tmp, &meta_path)
        .map_err(|err| format!("Could not finalize wallpaper metadata: {err}"))?;
    meta_guard.disarm();

    clean_wallpaper_dir_videos(dest_dir, Some(&final_filename));

    Ok(NormalizedWallpaperVideo {
        asset_url: asset_url_for_filename(&final_filename),
        file_name,
        width,
        height,
        duration_secs: probe.duration_secs,
        fps,
        transcoded,
        size_bytes,
    })
}

/// Reads active normalized video metadata from `dest_dir`, if the asset still exists.
pub fn get_video_from_dir(dest_dir: &Path) -> Option<NormalizedWallpaperVideo> {
    let raw = fs::read_to_string(dest_dir.join(METADATA_FILE)).ok()?;
    let meta: StoredVideoMeta = serde_json::from_str(&raw).ok()?;
    if !is_safe_asset_filename(&meta.stored_file) {
        return None;
    }
    let asset_path = dest_dir.join(&meta.stored_file);
    if !asset_path.is_file() {
        return None;
    }
    Some(NormalizedWallpaperVideo {
        asset_url: asset_url_for_filename(&meta.stored_file),
        file_name: meta.file_name,
        width: meta.width,
        height: meta.height,
        duration_secs: meta.duration_secs,
        fps: meta.fps,
        transcoded: meta.transcoded,
        size_bytes: meta.size_bytes,
    })
}

/// Deletes all stored wallpaper video assets and metadata from `dest_dir`.
pub fn remove_video_from_dir(dest_dir: &Path) -> Result<bool, String> {
    if !dest_dir.exists() {
        return Ok(false);
    }
    let mut removed = false;
    let entries = fs::read_dir(dest_dir)
        .map_err(|err| format!("Could not read wallpaper directory: {err}"))?;
    for entry in entries.flatten() {
        if entry.path().is_file() {
            fs::remove_file(entry.path())
                .map_err(|err| format!("Could not remove wallpaper file: {err}"))?;
            removed = true;
        }
    }
    Ok(removed)
}

/// Parses a single `Range: bytes=start-end` header against `total_len`.
pub fn parse_range_header(header: &str, total_len: u64) -> Option<(u64, u64)> {
    if total_len == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    let (start_s, end_s) = spec.split_once('-')?;
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total_len.saturating_sub(suffix);
        Some((start, total_len - 1))
    } else {
        let start: u64 = start_s.parse().ok()?;
        if start >= total_len {
            return None;
        }
        let end = if end_s.is_empty() {
            total_len - 1
        } else {
            end_s.parse::<u64>().ok()?.min(total_len - 1)
        };
        if end < start {
            return None;
        }
        Some((start, end))
    }
}

/// Serves normalized wallpaper video files from `$APPDATA/wallpapers/` over
/// [`WALLPAPER_ASSET_SCHEME`] with HTTP Range support for `<video>` streaming.
pub fn handle_asset_protocol<R: Runtime>(
    ctx: tauri::UriSchemeContext<'_, R>,
    request: http::Request<Vec<u8>>,
) -> http::Response<Vec<u8>> {
    let filename = request.uri().path().trim_start_matches('/');
    if !is_safe_asset_filename(filename) {
        return http::Response::builder()
            .status(http::StatusCode::BAD_REQUEST)
            .body(Vec::new())
            .unwrap();
    }
    let Ok(dir) = wallpaper_dir(ctx.app_handle()) else {
        return http::Response::builder()
            .status(http::StatusCode::INTERNAL_SERVER_ERROR)
            .body(Vec::new())
            .unwrap();
    };
    let candidate = dir.join(filename);
    let Ok(canonical_dir) = fs::canonicalize(&dir) else {
        return http::Response::builder()
            .status(http::StatusCode::NOT_FOUND)
            .body(Vec::new())
            .unwrap();
    };
    let Ok(canonical_file) = fs::canonicalize(&candidate) else {
        return http::Response::builder()
            .status(http::StatusCode::NOT_FOUND)
            .body(Vec::new())
            .unwrap();
    };
    if !canonical_file.starts_with(&canonical_dir) {
        return http::Response::builder()
            .status(http::StatusCode::FORBIDDEN)
            .body(Vec::new())
            .unwrap();
    }
    let Ok(mut file) = File::open(&canonical_file) else {
        return http::Response::builder()
            .status(http::StatusCode::NOT_FOUND)
            .body(Vec::new())
            .unwrap();
    };
    let Ok(total_len) = file.metadata().map(|m| m.len()) else {
        return http::Response::builder()
            .status(http::StatusCode::INTERNAL_SERVER_ERROR)
            .body(Vec::new())
            .unwrap();
    };

    if let Some(range_val) = request
        .headers()
        .get(http::header::RANGE)
        .and_then(|v| v.to_str().ok())
    {
        if let Some((start, end)) = parse_range_header(range_val, total_len) {
            let chunk_len = (end - start + 1).min(4 * 1024 * 1024);
            let actual_end = start + chunk_len - 1;
            let mut buf = vec![0u8; chunk_len as usize];
            if file.seek(SeekFrom::Start(start)).is_ok() && file.read_exact(&mut buf).is_ok() {
                return http::Response::builder()
                    .status(http::StatusCode::PARTIAL_CONTENT)
                    .header(http::header::CONTENT_TYPE, "video/mp4")
                    .header(http::header::ACCEPT_RANGES, "bytes")
                    .header(
                        http::header::CONTENT_RANGE,
                        format!("bytes {start}-{actual_end}/{total_len}"),
                    )
                    .header(http::header::CONTENT_LENGTH, chunk_len.to_string())
                    .body(buf)
                    .unwrap();
            }
        }
    }

    let mut body = Vec::new();
    if file.read_to_end(&mut body).is_err() {
        return http::Response::builder()
            .status(http::StatusCode::INTERNAL_SERVER_ERROR)
            .body(Vec::new())
            .unwrap();
    }
    http::Response::builder()
        .status(http::StatusCode::OK)
        .header(http::header::CONTENT_TYPE, "video/mp4")
        .header(http::header::ACCEPT_RANGES, "bytes")
        .header(http::header::CONTENT_LENGTH, total_len.to_string())
        .body(body)
        .unwrap()
}

#[tauri::command]
pub async fn cmd_pick_wallpaper_video() -> Result<Option<String>, String> {
    let picked = rfd::AsyncFileDialog::new()
        .set_title("Choose wallpaper video")
        .add_filter("Video", ALLOWED_VIDEO_EXTENSIONS)
        .pick_file()
        .await;
    Ok(picked.map(|handle| handle.path().to_string_lossy().into_owned()))
}

#[tauri::command]
pub async fn cmd_import_wallpaper_video(
    app: AppHandle,
    source_path: String,
) -> Result<NormalizedWallpaperVideo, String> {
    let dest_dir = wallpaper_dir(&app)?;
    let source = PathBuf::from(source_path);
    tokio::task::spawn_blocking(move || import_video_into_dir(&source, &dest_dir))
        .await
        .map_err(|err| format!("Video optimization task failed: {err}"))?
}

#[tauri::command]
pub fn cmd_get_wallpaper_video(app: AppHandle) -> Result<Option<NormalizedWallpaperVideo>, String> {
    let dest_dir = wallpaper_dir(&app)?;
    Ok(get_video_from_dir(&dest_dir))
}

#[tauri::command]
pub fn cmd_remove_wallpaper_video(app: AppHandle) -> Result<bool, String> {
    let dest_dir = wallpaper_dir(&app)?;
    remove_video_from_dir(&dest_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ffprobe_json_for_4k_60fps_clip() {
        let sample = r#"{
            "streams": [
                {
                    "codec_type": "video",
                    "codec_name": "hevc",
                    "width": 3840,
                    "height": 2160,
                    "avg_frame_rate": "60000/1001",
                    "duration": "12.5",
                    "bit_rate": "25000000"
                }
            ],
            "format": { "duration": "12.5", "bit_rate": "25000000" }
        }"#;
        let probe = parse_ffprobe_json(sample).expect("parses probe");
        assert_eq!(probe.width, 3840);
        assert_eq!(probe.height, 2160);
        assert_eq!(probe.codec, "hevc");
        assert!((probe.fps - 59.94).abs() < 0.05);
        assert_eq!(probe.bitrate, Some(25_000_000));
        assert!(needs_transcode(&probe, "mp4"));
    }

    #[test]
    fn skips_transcode_when_already_bounded_h264_mp4() {
        let probe = VideoProbe {
            width: 1920,
            height: 1080,
            duration_secs: 10.0,
            fps: 30.0,
            codec: "h264".to_string(),
            bitrate: Some(4_000_000),
        };
        assert!(!needs_transcode(&probe, "mp4"));
        assert!(needs_transcode(&probe, "mov"));
    }

    #[test]
    fn bounded_dimensions_scales_4k_to_1080p_even() {
        assert_eq!(bounded_dimensions(3840, 2160), (1920, 1080));
        assert_eq!(bounded_dimensions(1920, 1080), (1920, 1080));
        let (w, h) = bounded_dimensions(2560, 1600);
        assert!(w <= 1920 && h <= 1080);
        assert_eq!(w % 2, 0);
        assert_eq!(h % 2, 0);
    }

    #[test]
    fn temp_file_guard_cleans_up_on_drop_unless_disarmed() {
        let dir =
            std::env::temp_dir().join(format!("waylode-wallpaper-guard-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);

        let doomed = dir.join("doomed.tmp.mp4");
        fs::write(&doomed, b"partial").unwrap();
        {
            let _guard = TempFileGuard::new(doomed.clone());
        }
        assert!(!doomed.exists(), "temp file must be deleted on drop");

        let kept = dir.join("kept.tmp.mp4");
        fs::write(&kept, b"complete").unwrap();
        {
            let mut guard = TempFileGuard::new(kept.clone());
            guard.disarm();
        }
        assert!(kept.exists(), "disarmed file must survive");

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn rejects_path_traversal_in_asset_filename() {
        assert!(is_safe_asset_filename("wallpaper-123-456.mp4"));
        assert!(!is_safe_asset_filename("../secret.mp4"));
        assert!(!is_safe_asset_filename("sub/file.mp4"));
        assert!(!is_safe_asset_filename(""));
    }

    #[test]
    fn parses_http_byte_ranges() {
        assert_eq!(parse_range_header("bytes=0-1023", 4096), Some((0, 1023)));
        assert_eq!(parse_range_header("bytes=100-", 4096), Some((100, 4095)));
        assert_eq!(parse_range_header("bytes=-500", 4096), Some((3596, 4095)));
        assert_eq!(parse_range_header("bytes=5000-6000", 4096), None);
    }

    #[test]
    fn remove_video_from_dir_deletes_assets_and_metadata() {
        let dir = std::env::temp_dir().join(format!("waylode-wallpaper-rm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("wallpaper-1.mp4"), b"video").unwrap();
        fs::write(dir.join(METADATA_FILE), b"{}").unwrap();

        assert!(remove_video_from_dir(&dir).unwrap());
        assert!(!dir.join("wallpaper-1.mp4").exists());
        assert!(!dir.join(METADATA_FILE).exists());
        assert!(!remove_video_from_dir(&dir).unwrap());

        let _ = fs::remove_dir_all(&dir);
    }
}
