//! Saving text the app made (a theme file, a Pulse card, retained terminal
//! output) to a file the person picks in the native save panel.
//!
//! The webview cannot save on its own: WKWebView ignores `<a download>`, so a
//! browser-style download did nothing in the packaged app. This is the one
//! native path for every such export.
//!
//! The webview never names a path. It sends a closed [`ExportKind`], a
//! suggested file name and the text; the save panel is opened here and the
//! file is written only where the person chose. A pick-then-write pair of
//! commands would hand the webview a write-anywhere primitive, which is why
//! the dialog and the write are one command.

use std::io::{ErrorKind, Read};
use std::path::Path;

use serde::Deserialize;

use super::{guard, off_thread, Guarded};
use crate::engine::git_cli::{git_text, validate_repo};
use crate::engine::git_writer::{validate_oid_or_revision, GitWriter, PatchImportMode};
use crate::ipc_error::{CommandError, IpcError};

/// The most text one export may carry. Retained terminal output is the
/// largest real export; a theme or a card is a few kilobytes.
pub(crate) const MAX_EXPORT_BYTES: usize = 16 * 1024 * 1024;

/// Longest suggested name, in characters, before the extension. The panel
/// lets the person type anything; this bounds only what the webview proposes.
const MAX_SUGGESTED_STEM_CHARS: usize = 120;

/// What is being exported. Each kind fixes the panel's title, its file-type
/// filter and the extension, so none of those come from the webview.
///
/// Mirrored by `ExportKind` in src/lib/desktop/saveFile.ts, which
/// scripts/enum-variant-contract.test.ts pins in both directions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportKind {
    TerminalOutput,
    Theme,
    PulseCard,
    Patch,
}

/// The panel's fixed wording and the file type for one kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct ExportFormat {
    pub title: &'static str,
    pub filter: &'static str,
    pub extension: &'static str,
    pub default_stem: &'static str,
}

impl ExportKind {
    pub(crate) fn format(self) -> ExportFormat {
        match self {
            ExportKind::TerminalOutput => ExportFormat {
                title: "Export retained terminal output",
                filter: "Text",
                extension: "txt",
                default_stem: "terminal-output",
            },
            ExportKind::Theme => ExportFormat {
                title: "Export theme",
                filter: "Waylode theme",
                extension: "json",
                default_stem: "gitpulse-theme",
            },
            ExportKind::PulseCard => ExportFormat {
                title: "Export Pulse card",
                filter: "SVG image",
                extension: "svg",
                default_stem: "gitpulse-pulse-card",
            },
            ExportKind::Patch => ExportFormat {
                title: "Export patch",
                filter: "Git patch",
                extension: "patch",
                default_stem: "changes",
            },
        }
    }
}

/// What the panel will be opened with, once the request has been checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExportPlan {
    pub format: ExportFormat,
    pub file_name: String,
}

/// Checks an export before any panel opens: the size cap, and a suggested
/// name reduced to a bare file name with the kind's extension.
pub(crate) fn plan_export(
    kind: ExportKind,
    suggested: &str,
    data_len: usize,
) -> Result<ExportPlan, String> {
    if data_len > MAX_EXPORT_BYTES {
        return Err(format!(
            "The export is larger than {} MiB, which is more than Waylode writes to one file.",
            MAX_EXPORT_BYTES / (1024 * 1024)
        ));
    }
    let format = kind.format();
    Ok(ExportPlan {
        format,
        file_name: suggested_file_name(format, suggested),
    })
}

/// A suggested name the panel can show as-is: no folder part, no control
/// characters, not hidden, bounded, and ending in the kind's extension.
fn suggested_file_name(format: ExportFormat, suggested: &str) -> String {
    let cleaned: String = suggested
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' => '-',
            c if c.is_control() => ' ',
            c => c,
        })
        .collect();
    let cleaned = cleaned.trim();
    let suffix = format!(".{}", format.extension);
    let stem = crate::fs_entry::strip_suffix_ascii_ci(cleaned, &suffix).unwrap_or(cleaned);
    let stem = stem.trim().trim_start_matches('.').trim();
    let stem: String = stem.chars().take(MAX_SUGGESTED_STEM_CHARS).collect();
    let stem = stem.trim();
    let stem = if stem.is_empty() {
        format.default_stem
    } else {
        stem
    };
    format!("{stem}{suffix}")
}

/// Writes the export to the path the person picked, replacing what is there
/// (the panel has already asked about replacing it).
pub(crate) fn write_export(path: &Path, data: &[u8]) -> Result<(), String> {
    std::fs::write(path, data).map_err(|error| write_failure(path, &error))
}

/// One plain sentence for a failed write, naming the file.
fn write_failure(path: &Path, error: &std::io::Error) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "the file".to_owned());
    match error.kind() {
        ErrorKind::PermissionDenied => {
            format!("Waylode isn't allowed to write {name} in that folder. Pick another folder.")
        }
        ErrorKind::NotFound => format!("The folder chosen for {name} no longer exists."),
        ErrorKind::ReadOnlyFilesystem => format!("{name} is on a disk that is read-only."),
        ErrorKind::StorageFull => format!("There isn't enough disk space to save {name}."),
        ErrorKind::IsADirectory => {
            format!("{name} is a folder, so it can't be replaced by a file.")
        }
        _ => format!("{name} could not be written ({error})."),
    }
}

/// Opens the native save panel for one export and writes the text where the
/// person chose. `Ok(Some(name))` is the saved file's name; `Ok(None)` is a
/// cancelled panel, which writes nothing and is not an error.
///
/// The write runs on the blocking pool through [`off_thread`], the seam every
/// command's file and process work goes through.
#[tauri::command(async)]
pub async fn cmd_save_export(
    kind: ExportKind,
    file_name: String,
    data: String,
) -> Result<Option<String>, IpcError> {
    let plan = plan_export(kind, &file_name, data.len()).map_err(IpcError::from)?;
    let Some(handle) = rfd::AsyncFileDialog::new()
        .set_title(plan.format.title)
        .set_file_name(&plan.file_name)
        .add_filter(plan.format.filter, &[plan.format.extension])
        .save_file()
        .await
    else {
        return Ok(None);
    };
    let path = handle.path().to_path_buf();
    let saved_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| plan.file_name.clone());
    off_thread(move || write_export(&path, data.as_bytes()).map_err(CommandError::from)).await?;
    Ok(Some(saved_name))
}

/// Formats a single commit as a mailbox `.patch` using `git format-patch -1 --stdout <oid>`.
pub(crate) fn format_commit_patch(
    repo_path: &str,
    commit_id: &str,
) -> Result<String, CommandError> {
    let repo = validate_repo(repo_path)?;
    validate_oid_or_revision(commit_id)?;
    let patch = git_text(&repo, &["format-patch", "-1", "--stdout", commit_id])?;
    if patch.trim().is_empty() {
        return Err(
            "This commit has no patch diff to export (for example, an empty or merge commit)."
                .into(),
        );
    }
    Ok(patch)
}

/// Generates a `.patch` for `commit_id` via `git format-patch -1 --stdout`,
/// opens the native save panel, and writes it where the person chose.
/// Returns `Ok(None)` when the person cancels the save panel.
#[tauri::command(async)]
pub async fn cmd_export_commit_patch(
    repo_path: String,
    commit_id: String,
    suggested_name: Option<String>,
) -> Result<Option<String>, IpcError> {
    let fallback_stem: String = commit_id.chars().take(12).collect();
    let patch = off_thread(move || format_commit_patch(&repo_path, &commit_id)).await?;
    let stem = suggested_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&fallback_stem);
    let plan = plan_export(ExportKind::Patch, stem, patch.len()).map_err(IpcError::from)?;
    let Some(handle) = rfd::AsyncFileDialog::new()
        .set_title(plan.format.title)
        .set_file_name(&plan.file_name)
        .add_filter(plan.format.filter, &[plan.format.extension])
        .save_file()
        .await
    else {
        return Ok(None);
    };
    let path = handle.path().to_path_buf();
    let saved_name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| plan.file_name.clone());
    off_thread(move || write_export(&path, patch.as_bytes()).map_err(CommandError::from)).await?;
    Ok(Some(saved_name))
}

/// Reads a patch file up to [`MAX_EXPORT_BYTES`], rejecting oversized or empty
/// files before invoking Git.
pub(crate) fn read_patch_bounded(path: &Path) -> Result<Vec<u8>, CommandError> {
    let meta = std::fs::metadata(path)
        .map_err(|e| CommandError::from(format!("Could not read the selected patch file: {e}")))?;
    if meta.len() > MAX_EXPORT_BYTES as u64 {
        return Err(format!(
            "The patch file is larger than {} MiB, which exceeds the import limit.",
            MAX_EXPORT_BYTES / (1024 * 1024)
        )
        .into());
    }
    let file = std::fs::File::open(path)
        .map_err(|e| CommandError::from(format!("Could not open the selected patch file: {e}")))?;
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(MAX_EXPORT_BYTES));
    file.take(MAX_EXPORT_BYTES as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| CommandError::from(format!("Could not read the selected patch file: {e}")))?;
    if bytes.len() > MAX_EXPORT_BYTES {
        return Err(format!(
            "The patch file is larger than {} MiB, which exceeds the import limit.",
            MAX_EXPORT_BYTES / (1024 * 1024)
        )
        .into());
    }
    if bytes.is_empty() {
        return Err("The selected patch file is empty.".into());
    }
    Ok(bytes)
}

/// Opens the native file picker for a `.patch` / `.diff` file, checks its size
/// against [`MAX_EXPORT_BYTES`], judges the exact `git apply --3way` or
/// `git am --3way` argv with the command gate, and pipes the bytes into Git.
/// Returns `Ok(None)` when the person cancels the file picker.
#[tauri::command(async)]
pub async fn cmd_import_patch(
    repo_path: String,
    mode: PatchImportMode,
) -> Result<Option<Guarded<String>>, IpcError> {
    let title = match mode {
        PatchImportMode::WorkingTree => "Apply patch to working tree",
        PatchImportMode::ApplyMailbox => "Apply patch as commit (git am)",
    };
    let Some(handle) = rfd::AsyncFileDialog::new()
        .set_title(title)
        .add_filter("Git patch", &["patch", "diff"])
        .pick_file()
        .await
    else {
        return Ok(None);
    };
    let path = handle.path().to_path_buf();
    off_thread(move || {
        let bytes = read_patch_bounded(&path)?;
        let argv = GitWriter::import_patch_argv(mode);
        let policy = guard(&repo_path, &argv)?;
        let output = GitWriter::import_patch(&repo_path, mode, &bytes)?;
        Ok(Some(Guarded { policy, output }))
    })
    .await
}

#[cfg(test)]
mod export_tests {
    use super::*;

    #[test]
    fn write_export_writes_the_bytes_and_replaces_an_existing_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("theme.json");
        std::fs::write(&path, b"old contents that are longer").expect("seed");
        write_export(&path, b"{\"schema\":\"gitpulse-theme/1\"}").expect("write");
        assert_eq!(
            std::fs::read(&path).expect("read back"),
            b"{\"schema\":\"gitpulse-theme/1\"}"
        );
    }

    #[test]
    fn write_export_into_a_missing_folder_is_one_plain_sentence() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("gone").join("card.svg");
        let error = write_export(&path, b"<svg/>").expect_err("missing folder");
        assert_eq!(error, "The folder chosen for card.svg no longer exists.");
        assert!(!path.exists());
    }

    #[test]
    fn write_export_over_a_folder_names_the_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("taken.svg");
        std::fs::create_dir(&path).expect("folder in the way");
        let error = write_export(&path, b"<svg/>").expect_err("a folder is in the way");
        assert!(error.contains("taken.svg"), "{error}");
        assert!(path.is_dir(), "the folder is left as it was");
    }

    #[cfg(unix)]
    #[test]
    fn write_export_to_a_folder_without_write_permission_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).expect("folder");
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555))
            .expect("read-only folder");
        let path = locked.join("theme.json");
        let result = write_export(&path, b"{}");
        // Restore before asserting so the tempdir can always be removed.
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).expect("restore");
        // Root ignores mode bits; only assert the sentence where the write was refused.
        if let Err(error) = result {
            assert_eq!(
                error,
                "Waylode isn't allowed to write theme.json in that folder. Pick another folder."
            );
        }
    }

    #[test]
    fn an_export_over_the_cap_is_refused_before_any_panel_opens() {
        let error = plan_export(ExportKind::TerminalOutput, "out.txt", MAX_EXPORT_BYTES + 1)
            .expect_err("over the cap");
        assert!(error.contains("16 MiB"), "{error}");
        assert!(plan_export(ExportKind::TerminalOutput, "out.txt", MAX_EXPORT_BYTES).is_ok());
    }

    #[test]
    fn each_kind_fixes_its_own_title_filter_and_extension() {
        let theme = plan_export(ExportKind::Theme, "Dusk.json", 10).expect("plan");
        assert_eq!(theme.format.extension, "json");
        assert_eq!(theme.file_name, "Dusk.json");
        let card = plan_export(ExportKind::PulseCard, "repo-pulse-card.svg", 10).expect("plan");
        assert_eq!(card.format.extension, "svg");
        assert_eq!(card.format.title, "Export Pulse card");
        let terminal =
            plan_export(ExportKind::TerminalOutput, "terminal-output.txt", 10).expect("plan");
        assert_eq!(terminal.format.extension, "txt");
        assert_eq!(terminal.file_name, "terminal-output.txt");
        let patch = plan_export(ExportKind::Patch, "0001-feat-test.patch", 10).expect("plan");
        assert_eq!(patch.format.extension, "patch");
        assert_eq!(patch.format.title, "Export patch");
        assert_eq!(patch.file_name, "0001-feat-test.patch");
    }

    #[test]
    fn read_patch_bounded_rejects_oversized_and_empty_files() {
        let dir = tempfile::tempdir().expect("tempdir");
        let empty = dir.path().join("empty.patch");
        std::fs::write(&empty, b"").expect("write empty");
        assert!(read_patch_bounded(&empty).is_err());

        let oversized = dir.path().join("huge.patch");
        let file = std::fs::File::create(&oversized).expect("create huge");
        file.set_len(MAX_EXPORT_BYTES as u64 + 1)
            .expect("set_len huge");
        let err = read_patch_bounded(&oversized).expect_err("oversized");
        assert!(err.message().contains("16 MiB"), "{err:?}");

        let ok_file = dir.path().join("ok.patch");
        std::fs::write(&ok_file, b"diff --git a/a b/a\n").expect("write ok");
        assert_eq!(
            read_patch_bounded(&ok_file).expect("ok"),
            b"diff --git a/a b/a\n"
        );
    }

    fn init_patch_test_repo() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().expect("tempdir");
        let run = |args: &[&str]| {
            let mut cmd = std::process::Command::new("git");
            crate::test_support::pin_git(&mut cmd);
            let out = cmd
                .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
                .args(args)
                .current_dir(dir.path())
                .output()
                .expect("git");
            assert!(
                out.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.name", "Test"]);
        run(&["config", "user.email", "test@example.com"]);
        std::fs::write(dir.path().join("hello.txt"), "line1\nline2\n").expect("seed");
        run(&["add", "hello.txt"]);
        run(&["commit", "-m", "initial"]);
        crate::test_support::trust_repo(dir.path());
        let path = dir.path().to_string_lossy().into_owned();
        (dir, path)
    }

    #[test]
    fn format_commit_patch_and_import_patch_working_tree_and_mailbox() {
        let (src_dir, src_path) = init_patch_test_repo();
        std::fs::write(src_dir.path().join("hello.txt"), "line1\nline2\nline3\n").expect("edit");
        // Stage and commit explicitly so we have a real diff to format-patch.
        let mut add = std::process::Command::new("git");
        crate::test_support::pin_git(&mut add);
        assert!(add
            .args(["add", "hello.txt"])
            .current_dir(src_dir.path())
            .status()
            .unwrap()
            .success());
        GitWriter::commit_with_policy(
            &src_path,
            "feat: add line3",
            false,
            crate::engine::git_writer::SecretPolicy::Enforce,
            crate::engine::CommitSignMode::NoSign,
        )
        .expect("commit");

        let mut rev = std::process::Command::new("git");
        crate::test_support::pin_git(&mut rev);
        let head = String::from_utf8(
            rev.args(["rev-parse", "HEAD"])
                .current_dir(src_dir.path())
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_string();

        let patch = format_commit_patch(&src_path, &head).expect("format-patch");
        assert!(
            patch.contains("Subject: [PATCH] feat: add line3"),
            "{patch}"
        );
        assert!(patch.contains("+line3"), "{patch}");

        // 1) Apply to working tree in a clean clone/fresh repo with the same base.
        let (wt_dir, wt_path) = init_patch_test_repo();
        GitWriter::import_patch(&wt_path, PatchImportMode::WorkingTree, patch.as_bytes())
            .expect("git apply --3way");
        assert_eq!(
            std::fs::read_to_string(wt_dir.path().join("hello.txt")).unwrap(),
            "line1\nline2\nline3\n"
        );

        // 2) Apply via mailbox (`git am --3way`) cleanly.
        let (am_dir, am_path) = init_patch_test_repo();
        GitWriter::import_patch(&am_path, PatchImportMode::ApplyMailbox, patch.as_bytes())
            .expect("git am --3way");
        assert_eq!(
            std::fs::read_to_string(am_dir.path().join("hello.txt")).unwrap(),
            "line1\nline2\nline3\n"
        );
        let mut log = std::process::Command::new("git");
        crate::test_support::pin_git(&mut log);
        let subject = String::from_utf8(
            log.args(["log", "-1", "--format=%s"])
                .current_dir(am_dir.path())
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap();
        assert_eq!(subject.trim(), "feat: add line3");

        // 3) Conflicting `git am --3way` is detected as OperationKind::ApplyMailbox.
        let (conflict_dir, conflict_path) = init_patch_test_repo();
        std::fs::write(
            conflict_dir.path().join("hello.txt"),
            "line1\nline2-diverged\n",
        )
        .expect("diverge");
        let mut cadd = std::process::Command::new("git");
        crate::test_support::pin_git(&mut cadd);
        assert!(cadd
            .args(["add", "hello.txt"])
            .current_dir(conflict_dir.path())
            .status()
            .unwrap()
            .success());
        GitWriter::commit_with_policy(
            &conflict_path,
            "diverge line2",
            false,
            crate::engine::git_writer::SecretPolicy::Enforce,
            crate::engine::CommitSignMode::NoSign,
        )
        .expect("commit diverge");

        let conflict_res = GitWriter::import_patch(
            &conflict_path,
            PatchImportMode::ApplyMailbox,
            patch.as_bytes(),
        );
        assert!(conflict_res.is_err(), "expected am conflict");
        let op = crate::engine::repo_op::detect(conflict_dir.path())
            .expect("detect_repo_operation")
            .expect("active operation");
        assert_eq!(op.kind, crate::engine::OperationKind::ApplyMailbox);
        assert!(op.has_conflicts());
        assert!(op.allows(crate::engine::OperationAction::Skip));
        assert!(op.allows(crate::engine::OperationAction::Abort));

        // Resolving the conflict unlocks Continue as well.
        std::fs::write(
            conflict_dir.path().join("hello.txt"),
            "line1\nline2-diverged\nline3\n",
        )
        .expect("resolve");
        let mut radd = std::process::Command::new("git");
        crate::test_support::pin_git(&mut radd);
        assert!(radd
            .args(["add", "hello.txt"])
            .current_dir(conflict_dir.path())
            .status()
            .unwrap()
            .success());
        let op_resolved = crate::engine::repo_op::detect(conflict_dir.path())
            .expect("detect after resolve")
            .expect("active operation after resolve");
        assert_eq!(op_resolved.kind, crate::engine::OperationKind::ApplyMailbox);
        assert!(op_resolved.allows(crate::engine::OperationAction::Continue));
        assert!(op_resolved.allows(crate::engine::OperationAction::Skip));
        assert!(op_resolved.allows(crate::engine::OperationAction::Abort));
    }

    #[test]
    fn a_suggested_name_cannot_carry_a_folder_or_hide_the_file() {
        let name = |kind, suggested| plan_export(kind, suggested, 0).expect("plan").file_name;
        assert_eq!(
            name(ExportKind::Theme, "../../etc/passwd"),
            "-..-etc-passwd.json"
        );
        assert_eq!(
            name(ExportKind::Theme, "C:\\Users\\x.json"),
            "C--Users-x.json"
        );
        assert_eq!(name(ExportKind::Theme, ".hidden.json"), "hidden.json");
        assert_eq!(name(ExportKind::Theme, "Dark/Light"), "Dark-Light.json");
        assert_eq!(name(ExportKind::Theme, "line\nbreak"), "line break.json");
    }

    #[test]
    fn a_suggested_name_gets_the_kind_extension_and_a_default_when_empty() {
        let name = |kind, suggested| plan_export(kind, suggested, 0).expect("plan").file_name;
        assert_eq!(name(ExportKind::PulseCard, "card"), "card.svg");
        assert_eq!(name(ExportKind::PulseCard, "card.SVG"), "card.svg");
        assert_eq!(name(ExportKind::PulseCard, "card.json"), "card.json.svg");
        // A multi-byte stem right before the extension: the cut must land on
        // the character boundary in front of ".svg", not inside "é".
        assert_eq!(name(ExportKind::PulseCard, "carte-é.SVG"), "carte-é.svg");
        assert_eq!(name(ExportKind::PulseCard, "é"), "é.svg");
        assert_eq!(name(ExportKind::PulseCard, ""), "gitpulse-pulse-card.svg");
        assert_eq!(name(ExportKind::Theme, "  .json "), "gitpulse-theme.json");
        assert_eq!(
            name(ExportKind::TerminalOutput, "..."),
            "terminal-output.txt"
        );
    }

    #[test]
    fn a_long_suggested_name_is_bounded() {
        let long = "é".repeat(500);
        let file_name = plan_export(ExportKind::Theme, &long, 0)
            .expect("plan")
            .file_name;
        assert_eq!(
            file_name.chars().count(),
            MAX_SUGGESTED_STEM_CHARS + ".json".len()
        );
        assert!(file_name.ends_with(".json"));
    }

    #[test]
    fn the_kind_arrives_in_snake_case() {
        let kinds: Vec<ExportKind> =
            serde_json::from_str(r#"["terminal_output","theme","pulse_card"]"#).expect("parse");
        assert_eq!(
            kinds,
            vec![
                ExportKind::TerminalOutput,
                ExportKind::Theme,
                ExportKind::PulseCard
            ]
        );
        assert!(serde_json::from_str::<ExportKind>(r#""anything_else""#).is_err());
    }
}
