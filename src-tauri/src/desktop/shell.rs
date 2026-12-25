// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The one gate between the webview and "hand this path to the OS".
//!
//! Opening a path with its default application is the single most powerful
//! thing the frontend can ask for: on macOS and Windows, `open` on a bundle or
//! an executable *runs* it. So the decision of which paths qualify cannot live
//! in TypeScript, where it is one forgotten call away from being skipped —
//! which is exactly how it was: three of the four call sites joined the path
//! through `joinWorktreePath`, and the fourth interpolated `${repo}/${file}`
//! raw.
//!
//! These commands take the repository root and a repo-relative path as two
//! separate arguments and rebuild the absolute path here, so the frontend
//! never gets to name an absolute path at all. Containment is then proven
//! against the canonicalized root, which also closes the symlink escape a
//! textual prefix check cannot see: a repo can ship `link -> /Applications`,
//! and `"/repo/link".starts_with("/repo")` is true while the file it opens is
//! not in the repo.
//!
//! The plugin's own `open_path`/`reveal_item_in_dir` commands are deliberately
//! NOT granted in `capabilities/default.json`; they take an absolute path
//! straight from the webview and would make this gate optional.

use crate::ipc_error::CommandError;
use std::path::{Path, PathBuf};

use tauri::AppHandle;
use tauri_plugin_opener::OpenerExt;

/// Rebuilds `repo` + `relative` into an absolute path proven to sit inside the
/// repository, or explains which rule rejected it.
///
/// Every rejection names the situation rather than returning a bare bool: the
/// frontend surfaces these verbatim, and "Cannot open a path outside the
/// repository" for a merely-missing file sent users hunting for a permission
/// problem that was not there.
pub fn resolve_worktree_path(repo: &str, relative: &str) -> Result<PathBuf, String> {
    if repo.trim().is_empty() {
        return Err("No repository is open".to_string());
    }
    if relative.trim().is_empty() {
        return Err("No file path was given".to_string());
    }

    // Rejected before touching the filesystem: an absolute or drive-qualified
    // "relative" path would make `Path::join` discard the root entirely, and
    // `..` would walk out of it. Backslashes are normalized first so a Windows
    // -style payload cannot smuggle a separator past the segment scan on Unix,
    // where `\` is an ordinary filename character.
    let normalized = relative.replace('\\', "/");
    if normalized.starts_with('/') {
        return Err(format!("Not a repository-relative path: {relative}"));
    }
    let mut chars = normalized.chars();
    if let (Some(drive), Some(':')) = (chars.next(), chars.next()) {
        if drive.is_ascii_alphabetic() {
            return Err(format!("Not a repository-relative path: {relative}"));
        }
    }
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!("Not a repository-relative path: {relative}"));
        }
    }

    let root = Path::new(repo)
        .canonicalize()
        .map_err(|e| format!("Cannot read the repository at {repo}: {e}"))?;
    if !root.is_dir() {
        return Err(format!("Not a directory: {repo}"));
    }

    // Joined component-wise from the already-scanned segments rather than from
    // the raw string, so nothing that survived the scan can reintroduce a
    // separator the scan did not see.
    let mut joined = root.clone();
    for segment in normalized.split('/') {
        joined.push(segment);
    }

    let target = joined
        .canonicalize()
        .map_err(|e| format!("Cannot read {relative}: {e}"))?;

    // Canonicalized on both sides, so this compares real locations: a symlink
    // inside the repo that points out of it fails here.
    if !target.starts_with(&root) {
        return Err(format!(
            "Refusing to open a path outside the repository: {relative}"
        ));
    }
    // `starts_with` on `Path` is component-wise, so a sibling directory whose
    // name merely extends the root's ("/repo-backup" against "/repo") cannot
    // match. Proved by a test rather than assumed.
    Ok(target)
}

/// Extensions whose default application is the OS launcher, not a viewer.
///
/// `open` on these runs code: a `.command` or `.terminal` file starts Terminal
/// on macOS, a `.fileloc`/`.inetloc` navigates, an `.app` bundle launches, and
/// the Windows and desktop-Linux entries are launched by their shell handlers.
/// Files cloned from a repository carry no quarantine flag, so nothing else
/// would stop a one-click run.
const LAUNCHER_EXTENSIONS: &[&str] = &[
    "app", "command", "terminal", "fileloc", "inetloc", "webloc", "workflow", "action", "scpt",
    "scptd", "tool", "pkg", "mpkg", "dmg", "sh", "exe", "bat", "cmd", "com", "msi", "msp", "ps1",
    "scr", "lnk", "vbs", "vbe", "jse", "wsf", "hta", "reg", "jar", "url", "desktop", "appimage",
    "run",
];

/// More Windows shell handlers that run or load what they open: control-panel
/// applets, Microsoft Management Console snap-ins, compiled help, ClickOnce and
/// `.appref-ms` shortcuts, Windows Script Host files, PowerShell data and
/// console files, and setup information files.
#[rustfmt::skip]
const WINDOWS_LAUNCHER_EXTENSIONS: &[&str] = &[
    "cpl", "msc", "chm", "pif", "scf", "wsh", "wsc", "application", "appref-ms",
    "settingcontent-ms", "library-ms", "xbap", "gadget", "inf", "ins", "isp", "mde", "msh",
    "msh1", "msh2", "mshxml", "msh1xml", "msh2xml", "ps1xml", "ps2", "ps2xml", "psc1", "psc2",
    "shb", "shs", "vbscript",
];

/// Extensions Windows opens in a viewer or editor. Interpreted languages that
/// Windows runs through a registered host (`py`, `pyw`, `rb`, `pl`, `php`,
/// `js`) and anything browser-scripted (`html`, `svg`) are left off on purpose.
const WINDOWS_VIEWER_EXTENSIONS: &[&str] = &[
    "txt", "md", "markdown", "rst", "log", "json", "jsonc", "yaml", "yml", "toml", "csv", "tsv",
    "xml", "diff", "patch", "sql", "lock", "rs", "go", "c", "h", "cc", "cpp", "hpp", "cs", "java",
    "kt", "swift", "ts", "tsx", "jsx", "svelte", "vue", "css", "scss", "png", "jpg", "jpeg", "gif",
    "webp", "bmp", "ico", "tif", "tiff", "avif", "pdf",
];

/// The name-based half of [`execution_risk`], with the platform passed in so
/// the Windows rule is unit-tested on every host.
fn launcher_risk(file_name: &str, is_dir: bool, windows: bool) -> Option<String> {
    // Win32 drops trailing dots and spaces when it opens a path, so
    // "setup.js." runs as setup.js while Path::extension sees no extension.
    let name = if windows {
        file_name.trim_end_matches(['.', ' '])
    } else {
        file_name
    };
    let extension = Path::new(name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase());
    if let Some(extension) = extension
        .as_deref()
        .filter(|e| LAUNCHER_EXTENSIONS.contains(e) || WINDOWS_LAUNCHER_EXTENSIONS.contains(e))
    {
        return Some(format!(
            "a .{extension} file or bundle that the OS can launch"
        ));
    }
    if windows && !is_dir {
        // The deny-list above can never be complete on Windows, where any
        // registered script host (.js, .wsh, .cpl, ...) runs on open and there
        // is no execute bit to fall back on. So only extensions known to open
        // in a viewer or editor skip the prompt.
        let viewer = extension
            .as_deref()
            .is_some_and(|e| WINDOWS_VIEWER_EXTENSIONS.contains(&e));
        if !viewer {
            return Some(match extension {
                Some(extension) => format!("a .{extension} file that Windows may run"),
                None => "a file Windows may run".to_string(),
            });
        }
    }
    None
}

/// Why opening `target` would execute it rather than show it, if it would.
///
/// A file with any execute bit counts whatever its name: git preserves the
/// bit, so a repository can ship an executable called `README`.
fn execution_risk(target: &Path) -> Option<String> {
    let name = target
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if let Some(risk) = launcher_risk(&name, target.is_dir(), cfg!(windows)) {
        return Some(risk);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(target) {
            if meta.is_file() && meta.permissions().mode() & 0o111 != 0 {
                return Some("an executable file".to_string());
            }
        }
    }
    None
}

/// The two checks every hand-off of a repository path shares: the path stays
/// inside the repository, and the repository is trusted. An editor launch
/// ([`super::editor`]) stops here; handing a path to the OS goes on to
/// [`prepare_open`]'s confirmation, because the OS may run it.
pub(super) fn resolve_trusted(repo: &str, relative: &str) -> Result<PathBuf, CommandError> {
    let target = resolve_worktree_path(repo, relative)?;
    crate::repository_trust::require(Path::new(repo))?;
    Ok(target)
}

/// Everything that must hold before a repo-relative path is handed to the OS:
/// the path stays inside the repository, the repository is trusted, and an
/// executable or launcher is confirmed by the user in a dialog the page cannot
/// answer. `confirm` is [`confirm::native`] in production.
fn prepare_open(
    repo: &str,
    relative: &str,
    confirm: &dyn Fn(&str, &str) -> bool,
) -> Result<PathBuf, CommandError> {
    let target = resolve_trusted(repo, relative)?;
    if let Some(risk) = execution_risk(&target) {
        let message = format!(
            "{relative} is {risk}. Opening it can run code from this repository.\n\nOpen it anyway?"
        );
        if !confirm("Open a file that can run code?", &message) {
            return Err(
                format!("Not opened: {relative} can run code and was not confirmed").into(),
            );
        }
    }
    Ok(target)
}

/// Runs a shell hand-off on the blocking pool. Each of them resolves paths on
/// disk, may wait on a native confirmation dialog, and hands the path to the
/// OS (a process launch or a D-Bus call): none of that belongs on an async
/// runtime worker, where these bodies used to run as plain sync code.
async fn on_blocking_pool<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| format!("The request stopped unexpectedly: {error}"))?
}

/// Opens a repo-relative path with the OS default application.
#[tauri::command(async)]
pub async fn cmd_open_worktree_path(
    app: AppHandle,
    repo: String,
    relative: String,
) -> Result<(), String> {
    on_blocking_pool(move || {
        // This command answers in plain text, as it always has: no kind to keep.
        let target = prepare_open(&repo, &relative, &super::confirm::native)
            .map_err(CommandError::into_message)?;
        app.opener()
            .open_path(target.to_string_lossy().into_owned(), None::<&str>)
            .map_err(|e| format!("Could not open {relative}: {e}"))
    })
    .await
}

/// Reveals a repo-relative path in the OS file manager.
#[tauri::command(async)]
pub async fn cmd_reveal_worktree_path(
    app: AppHandle,
    repo: String,
    relative: String,
) -> Result<(), String> {
    on_blocking_pool(move || {
        let target = resolve_worktree_path(&repo, &relative)?;
        app.opener()
            .reveal_item_in_dir(&target)
            .map_err(|e| format!("Could not reveal {relative}: {e}"))
    })
    .await
}

/// Reveal the canonical repository root, including linked worktrees and bare repositories.
#[tauri::command(async)]
pub async fn cmd_reveal_repository(app: AppHandle, repo: String) -> Result<(), String> {
    on_blocking_pool(move || {
        let resolved = crate::engine::resolve_repo(&repo).map_err(CommandError::into_message)?;
        app.opener()
            .reveal_item_in_dir(std::path::Path::new(&resolved.path))
            .map_err(|error| format!("Could not reveal repository: {error}"))
    })
    .await
}

/// A directory this app owns, as something safe to hand to the file manager:
/// a real directory, not a link to somewhere else.
pub(crate) fn owned_directory(dir: &Path) -> Result<&Path, String> {
    match std::fs::symlink_metadata(dir) {
        Ok(metadata) if metadata.is_dir() => Ok(dir),
        Ok(_) => Err(format!("{} is not a plain directory", dir.display())),
        Err(error) => Err(format!("{}: {error}", dir.display())),
    }
}

/// Opens a directory the app itself owns (its log folder) in the OS file
/// manager. The path comes from the backend, never the webview, so the
/// repository containment rules above do not apply; what is checked is that it
/// is a real directory, because `open_path` on a file would run it.
pub(crate) fn open_owned_directory(app: &AppHandle, dir: &Path) -> Result<(), String> {
    let dir = owned_directory(dir)?;
    app.opener()
        .open_path(dir.to_string_lossy().into_owned(), None::<&str>)
        .map_err(|error| format!("Could not open {}: {error}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::procguard::LockedSpawn;
    use std::fs;

    fn repo_with(files: &[&str]) -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("temp dir");
        for file in files {
            let path = dir.path().join(file);
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent).expect("parent");
            }
            fs::write(&path, b"x").expect("write");
        }
        dir
    }

    #[test]
    fn only_a_plain_directory_is_handed_to_the_file_manager() {
        let dir = tempfile::tempdir().expect("temp dir");
        let file = dir.path().join("a.log");
        fs::write(&file, b"x").expect("write");
        assert!(owned_directory(dir.path()).is_ok());
        assert!(owned_directory(&file).is_err(), "a file would be executed");
        assert!(owned_directory(&dir.path().join("absent")).is_err());
        #[cfg(unix)]
        {
            let link = dir.path().join("link");
            std::os::unix::fs::symlink(dir.path(), &link).expect("link");
            assert!(owned_directory(&link).is_err(), "a link is not followed");
        }
    }

    #[test]
    fn resolves_a_plain_repo_relative_file() {
        let repo = repo_with(&["src/main.rs"]);
        let root = repo.path().to_string_lossy().into_owned();
        let resolved = resolve_worktree_path(&root, "src/main.rs").expect("inside the repo");
        assert!(resolved.ends_with("src/main.rs"), "{resolved:?}");
        assert!(
            resolved.starts_with(repo.path().canonicalize().expect("root")),
            "{resolved:?}"
        );
    }

    /// The traversal class, swept rather than spot-checked: every one of these
    /// shapes must be refused before the filesystem is touched.
    #[test]
    fn refuses_every_shape_that_leaves_the_repository() {
        let repo = repo_with(&["src/main.rs"]);
        let root = repo.path().to_string_lossy().into_owned();
        for escape in [
            "../outside.txt",
            "..",
            "src/../../outside.txt",
            "src/./../../outside.txt",
            "/etc/passwd",
            "//etc/passwd",
            "C:/Windows/System32/calc.exe",
            "c:/Windows/System32/calc.exe",
            "..\\outside.txt",
            "src\\..\\..\\outside.txt",
            "\\\\server\\share\\file",
            "src//main.rs",
            "./src/main.rs",
            "",
            "   ",
        ] {
            let err = resolve_worktree_path(&root, escape)
                .expect_err(&format!("{escape:?} must be refused"));
            assert!(
                !err.is_empty(),
                "{escape:?} must be refused with a reason, got an empty message"
            );
        }
    }

    #[test]
    fn refuses_a_missing_file_without_claiming_it_escaped() {
        let repo = repo_with(&["src/main.rs"]);
        let root = repo.path().to_string_lossy().into_owned();
        let err = resolve_worktree_path(&root, "src/absent.rs").expect_err("missing");
        assert!(
            err.contains("Cannot read"),
            "a missing file must not be reported as an escape: {err}"
        );
    }

    #[test]
    fn refuses_an_empty_repository_root() {
        for root in ["", "   "] {
            let err = resolve_worktree_path(root, "src/main.rs").expect_err("no repo");
            assert!(err.contains("No repository"), "{err}");
        }
    }

    /// A sibling directory whose name merely extends the root's must not pass
    /// containment. `starts_with` on `Path` is component-wise, which is what
    /// makes this safe; a string prefix check would let it through.
    #[test]
    fn a_sibling_directory_sharing_the_roots_name_prefix_is_outside() {
        let parent = tempfile::tempdir().expect("temp dir");
        let repo = parent.path().join("repo");
        let sibling = parent.path().join("repo-backup");
        fs::create_dir_all(&repo).expect("repo");
        fs::create_dir_all(&sibling).expect("sibling");
        fs::write(sibling.join("secret.txt"), b"x").expect("write");

        let root = repo.to_string_lossy().into_owned();
        resolve_worktree_path(&root, "../repo-backup/secret.txt")
            .expect_err("a sibling with a shared name prefix is still outside");
    }

    /// A repository can ship a symlink pointing out of itself. A textual
    /// prefix check calls that contained; canonicalizing both sides does not.
    #[cfg(unix)]
    #[test]
    fn refuses_a_symlink_that_escapes_the_repository() {
        let parent = tempfile::tempdir().expect("temp dir");
        let repo = parent.path().join("repo");
        fs::create_dir_all(&repo).expect("repo");
        let outside = parent.path().join("outside.txt");
        fs::write(&outside, b"secret").expect("write");
        std::os::unix::fs::symlink(&outside, repo.join("link.txt")).expect("symlink");

        let root = repo.to_string_lossy().into_owned();
        let err = resolve_worktree_path(&root, "link.txt")
            .expect_err("a symlink out of the repo is not inside it");
        assert!(err.contains("outside the repository"), "{err}");
    }

    /// The mirror of the above: a symlink that stays inside must still work,
    /// so the containment rule is not just "reject all symlinks".
    #[cfg(unix)]
    #[test]
    fn allows_a_symlink_that_stays_inside_the_repository() {
        let repo = repo_with(&["src/main.rs"]);
        std::os::unix::fs::symlink(repo.path().join("src/main.rs"), repo.path().join("link.rs"))
            .expect("symlink");
        let root = repo.path().to_string_lossy().into_owned();
        let resolved = resolve_worktree_path(&root, "link.rs").expect("inside");
        assert!(resolved.ends_with("main.rs"), "{resolved:?}");
    }

    /// Unicode paths are ordinary here — the crash this audit started from was
    /// a byte-index split on multi-byte text, so no path rule may index bytes.
    #[test]
    fn handles_multibyte_path_segments() {
        let repo = repo_with(&["日本語/ファイル—名.txt"]);
        let root = repo.path().to_string_lossy().into_owned();
        let resolved = resolve_worktree_path(&root, "日本語/ファイル—名.txt").expect("inside");
        assert!(resolved.exists(), "{resolved:?}");
    }

    #[cfg(unix)]
    fn trusted_repo_with(files: &[(&str, u32)]) -> tempfile::TempDir {
        use std::os::unix::fs::PermissionsExt;
        let dir = repo_with(&[]);
        let init = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(dir.path())
            .status_locked()
            .expect("git init");
        assert!(init.success());
        for (file, mode) in files {
            let path = dir.path().join(file);
            fs::create_dir_all(path.parent().expect("parent")).expect("parent");
            fs::write(&path, b"x").expect("write");
            fs::set_permissions(&path, fs::Permissions::from_mode(*mode)).expect("mode");
        }
        crate::test_support::trust_repo(dir.path());
        dir
    }

    /// An untrusted clone must not get anything opened, however harmless the
    /// file looks; the refusal carries the marker the desktop already handles.
    #[cfg(unix)]
    #[test]
    fn open_refuses_an_untrusted_repository_without_asking() {
        let dir = repo_with(&["notes.txt"]);
        let init = std::process::Command::new("git")
            .args(["init", "-q", "-b", "main"])
            .current_dir(dir.path())
            .status_locked()
            .expect("git init");
        assert!(init.success());
        let root = dir.path().to_string_lossy().into_owned();
        let err = prepare_open(&root, "notes.txt", &|_, _| panic!("must not prompt"))
            .expect_err("untrusted");
        assert!(
            err.contains(crate::repository_trust::REQUIRED),
            "{err}",
            err = err.message()
        );
    }

    /// Launchers and executables need a native Yes; a No refuses; plain
    /// documents open without a prompt.
    #[test]
    fn windows_confirms_launchers_the_deny_list_misses_and_anything_unknown() {
        for risky in [
            "setup.js",
            "setup.JS",
            "a.cpl",
            "a.msc",
            "a.chm",
            "a.wsh",
            "a.scf",
            "a.application",
            "a.appref-ms",
            "a.settingcontent-ms",
            "a.library-ms",
            "a.xbap",
            "a.inf",
            "a.shs",
            "a.ps1xml",
            "a.psc1",
            "a.py",
            "a.html",
            "a.unknownext",
            "README",
            "setup.js.",
            "setup.js ",
            "setup.js. .",
        ] {
            assert!(
                launcher_risk(risky, false, true).is_some(),
                "{risky} must be confirmed on Windows"
            );
        }
        for viewed in [
            "notes.txt",
            "README.md",
            "src/main.rs",
            "a.PNG",
            "doc.pdf",
            "c.json",
        ] {
            let name = viewed.rsplit('/').next().expect("name");
            assert!(
                launcher_risk(name, false, true).is_none(),
                "{viewed} opens in a viewer"
            );
        }
        assert!(
            launcher_risk("folder.js", true, true).is_none(),
            "a directory"
        );
    }

    #[test]
    fn other_platforms_keep_the_deny_list_only() {
        assert!(launcher_risk("setup.js", false, false).is_none());
        assert!(launcher_risk("README", false, false).is_none());
        for risky in ["a.cpl", "a.wsh", "run.command", "a.inf"] {
            assert!(launcher_risk(risky, false, false).is_some(), "{risky}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn open_confirms_launchers_and_executables_but_not_documents() {
        let repo = trusted_repo_with(&[
            ("docs/readme.md", 0o644),
            ("run.command", 0o644),
            ("Tool.APP/Contents/x", 0o644),
            ("README", 0o755),
            ("x.fileloc", 0o644),
            ("x.terminal", 0o644),
        ]);
        let root = repo.path().to_string_lossy().into_owned();
        prepare_open(&root, "docs/readme.md", &|_, _| {
            panic!("a document must not prompt")
        })
        .expect("plain document");
        for risky in ["run.command", "README", "x.fileloc", "x.terminal"] {
            let asked = std::cell::Cell::new(false);
            let refused = prepare_open(&root, risky, &|_, _| {
                asked.set(true);
                false
            })
            .expect_err(risky);
            assert!(asked.get(), "{risky} must raise a confirmation");
            assert!(
                refused.contains("not confirmed"),
                "{refused}",
                refused = refused.message()
            );
            prepare_open(&root, risky, &|_, _| true).expect("confirmed");
        }
        assert!(execution_risk(&repo.path().join("Tool.APP")).is_some());
    }
}
