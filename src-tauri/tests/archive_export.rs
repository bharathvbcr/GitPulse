// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

mod common;

use std::io::Read as _;
use std::path::Path;
use std::time::Instant;

use common::{run_git, trust_repo};
use waylode_lib::engine::git_writer::{sanitize_archive_prefix, ArchiveFormat, GitWriter};

fn read_zip_entries(bytes: &[u8]) -> Vec<String> {
    let eocd_pos = bytes
        .windows(4)
        .rposition(|w| w == b"PK\x05\x06")
        .expect("valid zip EOCD");
    let cd_size =
        u32::from_le_bytes(bytes[eocd_pos + 12..eocd_pos + 16].try_into().unwrap()) as usize;
    let cd_offset =
        u32::from_le_bytes(bytes[eocd_pos + 16..eocd_pos + 20].try_into().unwrap()) as usize;
    let cd = &bytes[cd_offset..cd_offset + cd_size];
    let mut entries = Vec::new();
    let mut pos = 0;
    while pos + 46 <= cd.len() && &cd[pos..pos + 4] == b"PK\x01\x02" {
        let name_len = u16::from_le_bytes([cd[pos + 28], cd[pos + 29]]) as usize;
        let extra_len = u16::from_le_bytes([cd[pos + 30], cd[pos + 31]]) as usize;
        let comment_len = u16::from_le_bytes([cd[pos + 32], cd[pos + 33]]) as usize;
        let name = String::from_utf8_lossy(&cd[pos + 46..pos + 46 + name_len]).into_owned();
        entries.push(name);
        pos += 46 + name_len + extra_len + comment_len;
    }
    entries
}

fn read_tar_gz_entries(bytes: &[u8]) -> Vec<String> {
    let mut decoder = flate2::read::GzDecoder::new(bytes);
    let mut tar = Vec::new();
    decoder.read_to_end(&mut tar).expect("valid gzip stream");
    let mut entries = Vec::new();
    let mut pos = 0;
    while pos + 512 <= tar.len() {
        let header = &tar[pos..pos + 512];
        if header.iter().all(|&b| b == 0) {
            break;
        }
        let raw_name = &header[..100];
        let name_end = raw_name.iter().position(|&b| b == 0).unwrap_or(100);
        let name = String::from_utf8_lossy(&raw_name[..name_end]);
        let raw_prefix = &header[345..500];
        let prefix_end = raw_prefix.iter().position(|&b| b == 0).unwrap_or(155);
        let prefix = String::from_utf8_lossy(&raw_prefix[..prefix_end]);
        let full_name = if prefix.is_empty() {
            name.into_owned()
        } else {
            format!("{prefix}/{name}")
        };
        let typeflag = header[156];
        if typeflag != b'x' && typeflag != b'g' && !full_name.is_empty() {
            entries.push(full_name);
        }
        let size_field = &header[124..136];
        let size_str = String::from_utf8_lossy(size_field)
            .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace())
            .to_owned();
        let size = usize::from_str_radix(&size_str, 8).unwrap_or(0);
        pos += 512 + size.div_ceil(512) * 512;
    }
    entries
}

fn setup_repo() -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    run_git(dir.path(), &["init", "-q", "-b", "main"]);
    run_git(dir.path(), &["config", "user.name", "Archive Tester"]);
    run_git(dir.path(), &["config", "user.email", "archive@example.com"]);
    run_git(dir.path(), &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.path().join("README.md"), "# Hello\n").unwrap();
    std::fs::create_dir_all(dir.path().join("src")).unwrap();
    std::fs::write(dir.path().join("src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(
        dir.path().join("secret.local"),
        "ignored by export-ignore\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join(".gitattributes"),
        "secret.local export-ignore\n",
    )
    .unwrap();
    run_git(dir.path(), &["add", "."]);
    run_git(dir.path(), &["commit", "-q", "-m", "initial commit"]);
    run_git(dir.path(), &["tag", "v1.0.0"]);
    trust_repo(dir.path());
    dir
}

#[test]
fn export_archive_zip_and_tar_gz_include_prefix_and_honor_export_ignore() {
    let repo = setup_repo();
    let repo_str = repo.path().to_str().unwrap();
    let out_dir = tempfile::TempDir::new().unwrap();

    let zip_path = out_dir.path().join("my-repo-feat-login.zip");
    GitWriter::export_archive(
        repo_str,
        "HEAD",
        &zip_path,
        ArchiveFormat::Zip,
        "feat/login",
    )
    .expect("zip archive should succeed");
    let zip_entries = read_zip_entries(&std::fs::read(&zip_path).unwrap());
    assert!(
        zip_entries.iter().any(|e| e == "feat-login/README.md"),
        "zip missing prefixed README.md: {zip_entries:?}"
    );
    assert!(
        zip_entries.iter().any(|e| e == "feat-login/src/main.rs"),
        "zip missing prefixed src/main.rs: {zip_entries:?}"
    );
    assert!(
        !zip_entries.iter().any(|e| e.contains("secret.local")),
        "zip must exclude export-ignore file: {zip_entries:?}"
    );

    let tar_path = out_dir.path().join("my-repo-v1.0.0.tar.gz");
    GitWriter::export_archive(
        repo_str,
        "v1.0.0",
        &tar_path,
        ArchiveFormat::TarGz,
        "release/v1.0.0",
    )
    .expect("tar.gz archive should succeed");
    let tar_entries = read_tar_gz_entries(&std::fs::read(&tar_path).unwrap());
    assert!(
        tar_entries.iter().any(|e| e == "release-v1.0.0/README.md"),
        "tar.gz missing prefixed README.md: {tar_entries:?}"
    );
    assert!(
        tar_entries
            .iter()
            .any(|e| e == "release-v1.0.0/src/main.rs"),
        "tar.gz missing prefixed src/main.rs: {tar_entries:?}"
    );
    assert!(
        !tar_entries.iter().any(|e| e.contains("secret.local")),
        "tar.gz must exclude export-ignore file: {tar_entries:?}"
    );

    let leftover: Vec<_> = std::fs::read_dir(out_dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
        .collect();
    assert!(leftover.is_empty(), "leftover tmp files: {leftover:?}");
}

#[test]
fn export_archive_rejects_invalid_revisions_and_cleans_up_temp_files() {
    let repo = setup_repo();
    let repo_str = repo.path().to_str().unwrap();
    let out_dir = tempfile::TempDir::new().unwrap();
    let zip_path = out_dir.path().join("bad.zip");

    assert!(
        GitWriter::export_archive(repo_str, "-evil", &zip_path, ArchiveFormat::Zip, "bad").is_err()
    );
    assert!(GitWriter::export_archive(
        repo_str,
        "HEAD~1..HEAD",
        &zip_path,
        ArchiveFormat::Zip,
        "bad"
    )
    .is_err());
    assert!(GitWriter::export_archive(
        repo_str,
        "refs/heads/does-not-exist",
        &zip_path,
        ArchiveFormat::Zip,
        "bad"
    )
    .is_err());

    assert!(!zip_path.exists());
    assert_eq!(std::fs::read_dir(out_dir.path()).unwrap().count(), 0);
}

#[test]
fn export_archive_rejects_empty_repo_and_directory_target() {
    let empty_repo = tempfile::TempDir::new().unwrap();
    run_git(empty_repo.path(), &["init", "-q", "-b", "main"]);
    trust_repo(empty_repo.path());
    let out_dir = tempfile::TempDir::new().unwrap();
    let out_file = out_dir.path().join("empty.zip");
    assert!(GitWriter::export_archive(
        empty_repo.path().to_str().unwrap(),
        "HEAD",
        &out_file,
        ArchiveFormat::Zip,
        "empty"
    )
    .is_err());
    assert!(!out_file.exists());
    assert_eq!(std::fs::read_dir(out_dir.path()).unwrap().count(), 0);

    let repo = setup_repo();
    let dir_target = out_dir.path().join("already-a-folder.zip");
    std::fs::create_dir(&dir_target).unwrap();
    let err = GitWriter::export_archive(
        repo.path().to_str().unwrap(),
        "HEAD",
        &dir_target,
        ArchiveFormat::Zip,
        "repo",
    )
    .expect_err("directory target must be rejected");
    assert!(err.message().contains("already-a-folder.zip"));
    assert!(dir_target.is_dir());
}

#[cfg(unix)]
#[test]
fn export_archive_rejects_read_only_destination_folder() {
    use std::os::unix::fs::PermissionsExt;
    let repo = setup_repo();
    let out_dir = tempfile::TempDir::new().unwrap();
    let locked = out_dir.path().join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    let target = locked.join("archive.zip");
    let result = GitWriter::export_archive(
        repo.path().to_str().unwrap(),
        "HEAD",
        &target,
        ArchiveFormat::Zip,
        "repo",
    );
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    if let Err(err) = result {
        assert!(!err.message().is_empty());
        assert!(!target.exists());
    }
}

#[test]
fn archive_format_and_prefix_sanitization_handle_edge_cases() {
    assert_eq!(
        ArchiveFormat::from_path(Path::new("/tmp/a.tar.gz")),
        ArchiveFormat::TarGz
    );
    assert_eq!(
        ArchiveFormat::from_path(Path::new("/tmp/a.TGZ")),
        ArchiveFormat::TarGz
    );
    assert_eq!(
        ArchiveFormat::from_path(Path::new("/tmp/a.zip")),
        ArchiveFormat::Zip
    );
    assert_eq!(
        ArchiveFormat::from_path(Path::new("/tmp/no-ext")),
        ArchiveFormat::Zip
    );
    assert_eq!(sanitize_archive_prefix("feat/login"), "feat-login");
    assert_eq!(
        sanitize_archive_prefix("../../etc/passwd"),
        "-..-etc-passwd"
    );
    assert_eq!(sanitize_archive_prefix(".hidden"), "hidden");
    assert_eq!(sanitize_archive_prefix("   ...  "), "archive");
}

#[test]
fn export_archive_repeated_run_latency_on_repo() {
    let repo = setup_repo();
    let repo_str = repo.path().to_str().unwrap();
    let out_dir = tempfile::TempDir::new().unwrap();

    let mut zip_ms = Vec::with_capacity(6);
    for i in 0..6 {
        let out_path = out_dir.path().join(format!("bench-zip-{i}.zip"));
        let t0 = Instant::now();
        GitWriter::export_archive(repo_str, "HEAD", &out_path, ArchiveFormat::Zip, "bench")
            .expect("zip export");
        zip_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let mut zip_measured = zip_ms[1..].to_vec();
    zip_measured.sort_by(|a, b| a.total_cmp(b));

    let mut tar_ms = Vec::with_capacity(6);
    for i in 0..6 {
        let out_path = out_dir.path().join(format!("bench-tar-{i}.tar.gz"));
        let t0 = Instant::now();
        GitWriter::export_archive(repo_str, "HEAD", &out_path, ArchiveFormat::TarGz, "bench")
            .expect("tar.gz export");
        tar_ms.push(t0.elapsed().as_secs_f64() * 1000.0);
    }
    let mut tar_measured = tar_ms[1..].to_vec();
    tar_measured.sort_by(|a, b| a.total_cmp(b));

    eprintln!(
        "TIMING (fixture repo): zip median={:.2}ms spread=[{:.2}, {:.2}]ms samples={:?}",
        zip_measured[2], zip_measured[0], zip_measured[4], zip_measured
    );
    eprintln!(
        "TIMING (fixture repo): tar.gz median={:.2}ms spread=[{:.2}, {:.2}]ms samples={:?}",
        tar_measured[2], tar_measured[0], tar_measured[4], tar_measured
    );
    assert!(zip_measured[2] < 2000.0);
    assert!(tar_measured[2] < 2000.0);
}
