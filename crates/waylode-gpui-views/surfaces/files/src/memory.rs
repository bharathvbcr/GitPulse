// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A host in memory, for tests and examples.

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use waylode_explorer::formats::FilePreview;
use waylode_explorer::margin::BlameLine as MarginBlame;
use waylode_explorer::tree::FileStatus as TreeStatus;
use waylode_gpui_views::explorer::backend::{
    AgentTarget, AtHead, FileChange, FileContent, HighlightSpan, HistoryPage, SaveError, Saved,
};
use waylode_gpui_views::explorer::{ExplorerBackend, InMemoryExplorerBackend};

use crate::backend::FilesBackend;
use crate::model::line_search::{find_in, SearchOptions};
use crate::wire::*;

type Files = BTreeMap<String, Vec<u8>>;

#[derive(Default)]
struct State {
    /// The files of each checkout or folder, by its path.
    roots: HashMap<String, Files>,
    statuses: Vec<FileStatus>,
    blame: HashMap<(String, Option<String>), Vec<BlameLine>>,
    coverage: HashMap<String, FileCoverage>,
    symbols: HashMap<String, FileSymbols>,
    backlinks: HashMap<String, Vec<Backlink>>,
    assets: HashMap<String, AssetInspection>,
    stashes: Vec<StashEntry>,
    stashed: HashMap<String, Files>,
    /// What each method answers instead, by its name.
    failures: HashMap<&'static str, String>,
    calls: Vec<String>,
    tray: Vec<(String, usize, usize)>,
    refuse_folder_edits: bool,
    diffs: HashMap<(String, String), DiffPayload>,
    remotes: Vec<Remote>,
    left_behind: bool,
}

#[derive(Clone, Default)]
pub struct MemoryBackend {
    state: Arc<Mutex<State>>,
    explorers: Arc<Mutex<HashMap<String, InMemoryExplorerBackend>>>,
}

impl MemoryBackend {
    pub fn new<B: Into<Vec<u8>>>(
        root: &str,
        files: impl IntoIterator<Item = (&'static str, B)>,
    ) -> Self {
        let this = Self::default();
        this.add_root(root, files);
        this
    }

    /// A second checkout, or a folder outside Git.
    pub fn add_root<B: Into<Vec<u8>>>(
        &self,
        root: &str,
        files: impl IntoIterator<Item = (&'static str, B)>,
    ) {
        let files = files.into_iter().map(|(path, it)| (path.into(), it.into()));
        self.lock().roots.insert(root.into(), files.collect());
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes the call, and fails it if it was told to.
    fn call(&self, method: &'static str, what: &str) -> Result<MutexGuard<'_, State>, String> {
        let mut state = self.lock();
        state
            .calls
            .push(format!("{method} {what}").trim_end().into());
        match state.failures.get(method) {
            Some(message) => Err(message.clone()),
            None => Ok(state),
        }
    }

    /// The editor's host for a root, to give it commits and agents.
    pub fn in_memory_explorer(&self, root: &str) -> InMemoryExplorerBackend {
        let mut all = self
            .explorers
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        all.entry(root.to_string()).or_default().clone()
    }

    /// Every later call of `method` fails with `message`, until `None`.
    pub fn fail(&self, method: &'static str, message: Option<&str>) {
        let mut state = self.lock();
        match message {
            Some(message) => state.failures.insert(method, message.into()),
            None => state.failures.remove(method),
        };
    }

    /// The calls so far, as `method argument`, and forgets them.
    pub fn take_calls(&self) -> Vec<String> {
        std::mem::take(&mut self.lock().calls)
    }

    pub fn file(&self, root: &str, path: &str) -> Option<String> {
        let state = self.lock();
        let bytes = state.roots.get(root)?.get(path)?;
        Some(String::from_utf8_lossy(bytes).into_owned())
    }

    /// Changes a file behind the view's back.
    pub fn write(&self, root: &str, path: &str, bytes: impl Into<Vec<u8>>) {
        let mut state = self.lock();
        let files = state.roots.entry(root.into()).or_default();
        files.insert(path.into(), bytes.into());
    }

    pub fn set_statuses(&self, statuses: Vec<FileStatus>) {
        self.lock().statuses = statuses;
    }

    pub fn set_blame(&self, path: &str, revision: Option<&str>, lines: Vec<BlameLine>) {
        let key = (path.to_string(), revision.map(str::to_string));
        self.lock().blame.insert(key, lines);
    }

    pub fn set_coverage(&self, path: &str, coverage: FileCoverage) {
        self.lock().coverage.insert(path.into(), coverage);
    }

    pub fn set_symbols(&self, path: &str, symbols: FileSymbols) {
        self.lock().symbols.insert(path.into(), symbols);
    }

    pub fn set_backlinks(&self, path: &str, links: Vec<Backlink>) {
        self.lock().backlinks.insert(path.into(), links);
    }

    pub fn set_asset(&self, path: &str, asset: AssetInspection) {
        self.lock().assets.insert(path.into(), asset);
    }

    /// What a commit changed in a file, as a patch.
    pub fn set_commit_diff(&self, commit: &str, path: &str, text: &str) {
        let diff = DiffPayload {
            text: text.into(),
            ..Default::default()
        };
        let key = (commit.to_string(), path.to_string());
        self.lock().diffs.insert(key, diff);
    }

    pub fn set_remotes(&self, remotes: Vec<Remote>) {
        self.lock().remotes = remotes;
    }

    pub fn refuse_folder_edits(&self) {
        self.lock().refuse_folder_edits = true;
    }

    /// Says after a delete that ignored files are still there.
    pub fn leave_ignored_files(&self) {
        self.lock().left_behind = true;
    }

    pub fn tray(&self) -> Vec<(String, usize, usize)> {
        self.lock().tray.clone()
    }
}

fn under(path: &str, folder: &str) -> bool {
    path == folder
        || path
            .strip_prefix(folder)
            .is_some_and(|it| it.starts_with('/'))
}

fn ok<T>(output: T) -> Guarded<T> {
    Guarded {
        checked: true,
        output,
    }
}

fn refused(message: String) -> FileWriteError {
    FileWriteError::Refused { message }
}

impl State {
    fn files(&self, root: &str) -> Result<&Files, String> {
        let files = self.roots.get(root);
        files.ok_or_else(|| format!("{root} is not open."))
    }

    fn bytes(&self, root: &str, path: &str) -> Result<&Vec<u8>, String> {
        let found = self.files(root)?.get(path);
        found.ok_or_else(|| format!("{path} does not exist."))
    }

    fn create(&mut self, root: &str, path: &str, text: &str) -> Result<(), FileWriteError> {
        let Some(files) = self.roots.get_mut(root) else {
            return Err(refused(format!("{root} is not open.")));
        };
        if files.contains_key(path) {
            return Err(FileWriteError::AlreadyExists {
                message: format!("{path} already exists. Nothing was written."),
                path: path.into(),
            });
        }
        files.insert(path.into(), text.into());
        Ok(())
    }
}

impl FilesBackend for MemoryBackend {
    fn explorer(&self, root: &Path, _folder: bool) -> Arc<dyn ExplorerBackend> {
        let root = root.to_string_lossy().into_owned();
        Arc::new(MemoryExplorer {
            inner: self.in_memory_explorer(&root),
            files: self.clone(),
            root,
        })
    }

    fn list_repo_files(&self, repo: &str) -> Result<Vec<String>, String> {
        let state = self.call("list_repo_files", repo)?;
        Ok(state.files(repo)?.keys().cloned().collect())
    }

    fn status(&self, repo: &str) -> Result<Vec<FileStatus>, String> {
        Ok(self.call("status", repo)?.statuses.clone())
    }

    fn list_folder_files(&self, folder: &str) -> Result<FolderFileListing, String> {
        let state = self.call("list_folder_files", folder)?;
        Ok(FolderFileListing {
            folder_path: folder.into(),
            files: state.files(folder)?.keys().cloned().collect(),
            truncated: false,
        })
    }

    fn resolve_path_target(
        &self,
        path: &str,
        _base_dir: Option<&str>,
    ) -> Result<ResolvedPathTarget, String> {
        let state = self.call("resolve_path_target", path)?;
        let path = path.trim_end_matches('/');
        let mut out = ResolvedPathTarget {
            target_kind: "missing".into(),
            canonical_path: path.into(),
            ..Default::default()
        };
        for (root, files) in &state.roots {
            let git = root.ends_with(".git") || root.contains("/repo");
            if path == root {
                out.exists = true;
                out.target_kind = "directory".into();
                out.folder_path = Some(root.clone());
                out.git_root = git.then(|| root.clone());
            } else if let Some(name) = path.strip_prefix(&format!("{root}/")) {
                if files.contains_key(name) {
                    out.exists = true;
                    out.target_kind = "file".into();
                    out.folder_path = Some(root.clone());
                    out.file_name = Some(name.into());
                    out.git_root = git.then(|| root.clone());
                    out.relative_to_git_root = git.then(|| name.into());
                } else {
                    out.folder_path = Some(root.clone());
                }
            }
        }
        Ok(out)
    }

    fn allow_folder_edits(&self, folder: &str) -> Result<bool, String> {
        Ok(!self.call("allow_folder_edits", folder)?.refuse_folder_edits)
    }

    fn file_blob(&self, root: &str, _folder: bool, path: &str) -> Result<FileBlob, String> {
        let state = self.call("file_blob", path)?;
        let bytes = state.bytes(root, path)?;
        let text = std::str::from_utf8(bytes)
            .ok()
            .filter(|it| !it.contains('\0'));
        Ok(FileBlob {
            path: path.into(),
            is_binary: text.is_none(),
            mime: "application/octet-stream".into(),
            text: text.map(str::to_string),
            ..Default::default()
        })
    }

    fn create_file(&self, repo: &str, path: &str) -> Result<Guarded<()>, FileWriteError> {
        let mut state = self.call("create_file", path).map_err(refused)?;
        state.create(repo, path, "").map(ok)
    }

    fn write_new_file(
        &self,
        repo: &str,
        path: &str,
        content: &str,
    ) -> Result<Guarded<()>, FileWriteError> {
        let mut state = self.call("write_new_file", path).map_err(refused)?;
        state.create(repo, path, content).map(ok)
    }

    fn move_path(&self, repo: &str, from: &str, to: &str) -> Result<Guarded<()>, String> {
        let mut state = self.call("move_path", &format!("{from} {to}"))?;
        let files = state
            .roots
            .get_mut(repo)
            .ok_or("The repository is not open.")?;
        if files.keys().any(|it| under(it, to)) {
            return Err(format!("{to} already exists."));
        }
        let moving: Vec<String> = files.keys().filter(|it| under(it, from)).cloned().collect();
        if moving.is_empty() {
            return Err(format!("{from} does not exist."));
        }
        for path in moving {
            if let Some(bytes) = files.remove(&path) {
                files.insert(format!("{to}{}", &path[from.len()..]), bytes);
            }
        }
        Ok(ok(()))
    }

    fn delete_path(&self, repo: &str, path: &str) -> Result<Guarded<DeleteOutcome>, String> {
        let mut state = self.call("delete_path", path)?;
        let left_behind = state.left_behind;
        let files = state
            .roots
            .get_mut(repo)
            .ok_or("The repository is not open.")?;
        let before = files.len();
        files.retain(|it, _| !under(it, path));
        if files.len() == before {
            return Err(format!("{path} does not exist."));
        }
        state.statuses.retain(|it| !under(&it.path, path));
        Ok(ok(DeleteOutcome {
            path: path.into(),
            tracked_removed: true,
            untracked_removed: false,
            left_behind,
        }))
    }

    fn change_index(
        &self,
        _repo: &str,
        paths: &[String],
        stage: bool,
    ) -> Result<Guarded<usize>, String> {
        let verb = if stage { "stage" } else { "unstage" };
        let mut state = self.call("change_index", &format!("{verb} {}", paths.join(",")))?;
        for status in &mut state.statuses {
            if paths.contains(&status.path) {
                status.is_staged = stage;
                status.status_code = if stage { "M " } else { " M" }.into();
            }
        }
        Ok(ok(paths.len()))
    }

    fn preview_discard(
        &self,
        repo: &str,
        new_only: bool,
        path: Option<&str>,
    ) -> Result<DiscardPlan, String> {
        let state = self.call("preview_discard", path.unwrap_or("*"))?;
        let asked = |it: &&FileStatus| path.is_none_or(|path| it.path == path);
        let mut plan = DiscardPlan {
            checkout: repo.into(),
            ..Default::default()
        };
        for status in state.statuses.iter().filter(asked) {
            let is_new = status.status_code.contains('?');
            if status.is_conflicted {
                plan.left.push(LeftFile {
                    path: status.path.clone(),
                    reason: "it has conflicts".into(),
                });
            } else if is_new || !new_only {
                plan.files.push(DiscardFile {
                    path: status.path.clone(),
                    kind: if is_new {
                        DiscardKind::New
                    } else {
                        DiscardKind::Modified
                    },
                    token: format!("token of {}", status.path),
                });
            }
        }
        Ok(plan)
    }

    fn discard_changes(&self, _repo: &str, path: &str) -> Result<Guarded<()>, String> {
        let mut state = self.call("discard_changes", path)?;
        state.statuses.retain(|it| it.path != path);
        Ok(ok(()))
    }

    fn discard_shown(&self, repo: &str, files: &[ShownFile]) -> Result<Guarded<Discarded>, String> {
        let names: Vec<&str> = files.iter().map(|it| it.path.as_str()).collect();
        let mut state = self.call("discard_shown", &names.join(","))?;
        if let Some(wrong) = files
            .iter()
            .find(|it| it.token != format!("token of {}", it.path))
        {
            return Err(format!("{} changed since it was shown.", wrong.path));
        }
        let oid = format!("stash-{}", state.stashes.len());
        let all = state.files(repo)?.clone();
        state.stashed.insert(oid.clone(), all);
        let new_files = state
            .statuses
            .iter()
            .filter(|it| names.contains(&it.path.as_str()) && it.status_code.contains('?'))
            .count();
        state
            .statuses
            .retain(|it| !names.contains(&it.path.as_str()));
        state.stashes.insert(
            0,
            StashEntry {
                index: 0,
                oid: oid.clone(),
            },
        );
        for (index, entry) in state.stashes.iter_mut().enumerate() {
            entry.index = index;
        }
        Ok(ok(Discarded {
            discarded: files.len(),
            new_files,
            stash_message: "Discarded in Waylode".into(),
            stash_oid: Some(oid),
            holds_staged: false,
            remaining: Some(Vec::new()),
        }))
    }

    fn stashes(&self, repo: &str) -> Result<Vec<StashEntry>, String> {
        Ok(self.call("stashes", repo)?.stashes.clone())
    }

    fn pop_stash(&self, repo: &str, entry: &StashEntry) -> Result<(), String> {
        let mut state = self.call("pop_stash", &entry.oid)?;
        let at = state.stashes.iter().position(|it| it == entry);
        let at = at.ok_or("The Stash list moved since.")?;
        state.stashes.remove(at);
        if let Some(files) = state.stashed.remove(&entry.oid) {
            state.roots.insert(repo.into(), files);
        }
        Ok(())
    }

    fn search_content(
        &self,
        repo: &str,
        pattern: &str,
        options: &ContentSearchOptions,
        cancel_token: &str,
    ) -> Result<ContentSearchReport, String> {
        let state = self.call("search_content", &format!("{pattern} {cancel_token}"))?;
        let search = SearchOptions {
            case_sensitive: !options.ignore_case,
            regex: !options.fixed_strings,
            whole_word: options.word_regexp,
            ..Default::default()
        };
        let mut report = ContentSearchReport {
            revision: options.revision.clone(),
            ..Default::default()
        };
        for (path, bytes) in state.files(repo)? {
            let wanted = |it: &String| path.starts_with(it.as_str());
            let only = &options.include_globs;
            if !only.is_empty() && !only.iter().any(wanted)
                || options.exclude_globs.iter().any(wanted)
            {
                continue;
            }
            let text = String::from_utf8_lossy(bytes);
            let lines: Vec<&str> = text.lines().collect();
            let before = report.matches.len();
            for found in find_in(&lines, pattern, search).matches {
                report.matches.push(ContentMatch {
                    path: path.clone(),
                    line: found.line as u64 + 1,
                    column: found.start as u64 + 1,
                    text: lines[found.line].to_string(),
                    text_clipped: false,
                });
            }
            report.files += usize::from(report.matches.len() > before);
        }
        Ok(report)
    }

    fn cancel(&self, cancel_token: &str) -> Result<bool, String> {
        self.call("cancel", cancel_token).map(|_| true)
    }

    fn blame(
        &self,
        _repo: &str,
        path: &str,
        revision: Option<&str>,
        ignore_whitespace: bool,
        ignore_revs: bool,
    ) -> Result<Vec<BlameLine>, String> {
        let mut what = format!("{path} {}", revision.unwrap_or("-"));
        for (on, word) in [(ignore_whitespace, " -w"), (ignore_revs, " -i")] {
            if on {
                what.push_str(word);
            }
        }
        let state = self.call("blame", &what)?;
        let key = (path.to_string(), revision.map(str::to_string));
        let lines = state.blame.get(&key).cloned();
        lines.ok_or_else(|| format!("{path} has no history here."))
    }

    fn commit_file_diff(
        &self,
        _repo: &str,
        commit: &str,
        path: &str,
    ) -> Result<DiffPayload, String> {
        let state = self.call("commit_file_diff", path)?;
        let key = (commit.to_string(), path.to_string());
        Ok(state.diffs.get(&key).cloned().unwrap_or_default())
    }

    fn restore_file(
        &self,
        repo: &str,
        commit: &str,
        path: &str,
        confirmed: Option<&str>,
    ) -> Result<Guarded<Option<RestoreLoss>>, String> {
        let token = self.file(repo, path).map(|it| format!("token of {it}"));
        drop(self.call("restore_file", &format!("{path} {commit}"))?);
        let explorer = self.in_memory_explorer(repo);
        let FileContent::Text { text, .. } = explorer.read_at(path, commit)? else {
            return Err(format!("{path} is not text there."));
        };
        let is_changed = self.lock().statuses.iter().any(|it| it.path == path);
        if let Some(token) = token.filter(|it| is_changed && confirmed != Some(it.as_str())) {
            return Ok(ok(Some(RestoreLoss {
                path: path.into(),
                saved: false,
                tracked: true,
                ignored: false,
                token,
            })));
        }
        self.write(repo, path, text);
        Ok(ok(None))
    }

    fn remotes(&self, repo: &str) -> Result<Vec<Remote>, String> {
        Ok(self.call("remotes", repo)?.remotes.clone())
    }

    fn file_coverage(&self, _repo: &str, path: &str) -> Result<FileCoverage, String> {
        let state = self.call("file_coverage", path)?;
        Ok(state.coverage.get(path).cloned().unwrap_or_default())
    }

    fn file_symbols(&self, _repo: &str, path: &str) -> Result<FileSymbols, String> {
        let state = self.call("file_symbols", path)?;
        Ok(state
            .symbols
            .get(path)
            .cloned()
            .unwrap_or_else(|| FileSymbols {
                reason: Some("No code index has been built.".into()),
                ..Default::default()
            }))
    }

    fn detect_language(&self, path: &str) -> Result<LanguageInfo, String> {
        drop(self.call("detect_language", path)?);
        let (name, color_hex) = match path.rsplit('.').next() {
            Some("rs") => ("Rust", "#dea584"),
            Some("md") => ("Markdown", "#083fa1"),
            _ => ("Text", "#888888"),
        };
        Ok(LanguageInfo {
            name: name.into(),
            color_hex: color_hex.into(),
            category: "programming".into(),
        })
    }

    fn inspect_asset(
        &self,
        root: &str,
        _folder: bool,
        path: &str,
    ) -> Result<AssetInspection, String> {
        let state = self.call("inspect_asset", path)?;
        let size_bytes = state.bytes(root, path)?.len() as u64;
        Ok(state.assets.get(path).cloned().unwrap_or(AssetInspection {
            kind: "unknown".into(),
            format: "Binary file".into(),
            mime: "application/octet-stream".into(),
            size_bytes,
            ..Default::default()
        }))
    }

    fn asset_bytes(&self, root: &str, _folder: bool, path: &str) -> Result<Vec<u8>, String> {
        Ok(self.call("asset_bytes", path)?.bytes(root, path)?.clone())
    }

    fn asset_texture(&self, root: &str, _folder: bool, path: &str) -> Result<Vec<u8>, String> {
        Ok(self.call("asset_texture", path)?.bytes(root, path)?.clone())
    }

    fn backlinks(&self, _repo: &str, path: &str) -> Result<Vec<Backlink>, String> {
        let state = self.call("backlinks", path)?;
        Ok(state.backlinks.get(path).cloned().unwrap_or_default())
    }

    fn open_in_editor(&self, _repo: &str, path: &str, line: Option<usize>) -> Result<(), String> {
        let line = line.map_or(String::new(), |it| format!(":{it}"));
        self.call("open_in_editor", &format!("{path}{line}"))
            .map(drop)
    }

    fn open_in_default_app(&self, _repo: &str, path: &str) -> Result<(), String> {
        self.call("open_in_default_app", path).map(drop)
    }

    fn add_to_tray(
        &self,
        _repo: &str,
        path: &str,
        first: usize,
        last: usize,
    ) -> Result<bool, String> {
        let mut state = self.call("add_to_tray", path)?;
        let entry = (path.to_string(), first, last);
        let is_new = !state.tray.contains(&entry);
        if is_new {
            state.tray.push(entry);
        }
        Ok(is_new)
    }
}

/// The editor's host over the same files.
struct MemoryExplorer {
    files: MemoryBackend,
    inner: InMemoryExplorerBackend,
    root: String,
}

impl MemoryExplorer {
    /// Gives the file as it is now to the host that reads it.
    fn refresh(&self, path: &str) -> Result<(), String> {
        let bytes = self.files.lock().bytes(&self.root, path)?.clone();
        self.inner.write(path, bytes);
        Ok(())
    }
}

impl ExplorerBackend for MemoryExplorer {
    fn name(&self) -> String {
        self.root.clone()
    }

    fn list_files(&self) -> Result<Vec<String>, String> {
        self.files.list_repo_files(&self.root)
    }

    fn statuses(&self) -> Result<HashMap<String, TreeStatus>, String> {
        self.inner.statuses()
    }

    fn read(&self, path: &str) -> Result<FileContent, String> {
        drop(self.files.call("read", path)?);
        self.refresh(path)?;
        self.inner.read(path)
    }

    fn save_unavailable(&self) -> Option<String> {
        self.inner.save_unavailable()
    }

    fn save(
        &self,
        path: &str,
        text: &str,
        base: Option<&str>,
        overwrite: bool,
    ) -> Result<Saved, SaveError> {
        drop(self.files.call("save", path).map_err(SaveError::Refused)?);
        self.refresh(path).map_err(SaveError::Refused)?;
        let saved = self.inner.save(path, text, base, overwrite)?;
        self.files.write(&self.root, path, text);
        Ok(saved)
    }

    fn change_since_head(&self, path: &str) -> Result<FileChange, String> {
        self.inner.change_since_head(path)
    }

    fn text_at_head(&self, path: &str) -> Result<AtHead<String>, String> {
        self.inner.text_at_head(path)
    }

    fn blame_at_head(&self, path: &str) -> Result<AtHead<Vec<MarginBlame>>, String> {
        self.inner.blame_at_head(path)
    }

    fn blame_at(&self, path: &str, commit: &str) -> Result<Vec<MarginBlame>, String> {
        self.inner.blame_at(path, commit)
    }

    fn read_at(&self, path: &str, commit: &str) -> Result<FileContent, String> {
        self.inner.read_at(path, commit)
    }

    fn history(
        &self,
        path: &str,
        revision: Option<&str>,
        skip: usize,
        limit: usize,
    ) -> Result<HistoryPage, String> {
        self.inner.history(path, revision, skip, limit)
    }

    fn commit_summary(&self, commit: &str) -> Result<String, String> {
        self.inner.commit_summary(commit)
    }

    fn highlight(&self, path: &str, text: &str) -> Result<Vec<HighlightSpan>, String> {
        self.inner.highlight(path, text)
    }

    fn preview(&self, path: &str) -> Result<FilePreview, String> {
        self.refresh(path)?;
        self.inner.preview(path)
    }

    fn agents(&self) -> Result<Vec<AgentTarget>, String> {
        self.inner.agents()
    }

    fn send_to_agent(&self, agent: &str, text: &str) -> Result<String, String> {
        self.inner.send_to_agent(agent, text)
    }
}
