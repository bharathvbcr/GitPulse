// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! In-process `git diff HEAD --shortstat` via `gix` and `gix-diff`.
//!
//! Eliminates per-worktree `git diff HEAD --shortstat` subprocess spawns when
//! `diff_stamp` misses after an edit, while preserving exact parity with Git
//! (`files_changed`, `insertions`, `deletions`) across staged edits, unstaged
//! edits, combined HEAD-to-worktree edits, deletions, renames, binary files,
//! CRLF filters, and unborn `HEAD`.
//!
//! Any repository or changed path requiring features `gix` does not emulate
//! identically (submodules, binary-attribute overrides, custom diff drivers or
//! `textconv`, LFS/external filters, conflicts, typechanges, symlinks,
//! ambiguous unpaired rename sets, or blobs exceeding the in-memory byte
//! budget) returns [`GixShortstat::Fallback`] so `worktree::measure_diff_stat`
//! delegates transparently to `git_cli`.

use std::collections::HashMap;
use std::path::Path;

use gix::bstr::{BStr, BString, ByteSlice};
use gix::diff::blob::pipeline::{Mode as PipelineMode, WorktreeRoots};
use gix::diff::blob::platform::prepare_diff::Operation;
use gix::diff::blob::{Diff, ResourceKind};
use gix::object::tree::EntryKind;
use gix::objs::FindHeader;

use crate::engine::gix_pool;
use crate::engine::worktree::WorktreeDiffStat;
use crate::ipc_error::CommandError;

/// Per-file byte budget for in-process blob diffing (2 MiB).
pub(crate) const MAX_INPROCESS_BLOB_BYTES: usize = 2 * 1024 * 1024;

/// Total byte budget across all blobs in a single in-process shortstat pass (16 MiB).
pub(crate) const MAX_INPROCESS_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// Result of attempting in-process shortstat for a single worktree.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum GixShortstat {
    /// Computed `WorktreeDiffStat` matching `git diff HEAD --shortstat`.
    Measured(WorktreeDiffStat),
    /// `HEAD` is unborn (`git diff HEAD --shortstat` exits 128 -> `None`).
    Unborn,
    /// Caller should fall back to `git_cli` (reason for diagnostics/tests).
    #[cfg_attr(not(test), allow(dead_code))]
    Fallback(&'static str),
}

fn is_regular_file(mode: gix::index::entry::Mode) -> bool {
    matches!(
        mode,
        gix::index::entry::Mode::FILE | gix::index::entry::Mode::FILE_EXECUTABLE
    )
}

fn entry_kind_for_mode(mode: gix::index::entry::Mode) -> Option<EntryKind> {
    match mode {
        gix::index::entry::Mode::FILE => Some(EntryKind::Blob),
        gix::index::entry::Mode::FILE_EXECUTABLE => Some(EntryKind::BlobExecutable),
        _ => None,
    }
}

fn has_local_external_filter(repo: &gix::Repository) -> bool {
    let config = repo.config_snapshot();
    let found = config
        .plumbing()
        .sections_by_name("filter")
        .into_iter()
        .flatten()
        .any(|section| {
            matches!(
                section.meta().source,
                gix::config::Source::Local | gix::config::Source::Worktree
            ) && (section.value("clean").is_some()
                || section.value("smudge").is_some()
                || section.value("process").is_some())
        });
    found
}

fn has_unsupported_diff_config(repo: &gix::Repository) -> Option<&'static str> {
    let config = repo.config_snapshot();
    if config.string("diff.external").is_some() {
        return Some("diff_external");
    }
    if let Some(alg) = config.string("diff.algorithm") {
        let alg: &BStr = alg.as_ref();
        if !(alg.eq_ignore_ascii_case(b"myers")
            || alg.eq_ignore_ascii_case(b"default")
            || alg.eq_ignore_ascii_case(b"histogram"))
        {
            return Some("diff_algorithm");
        }
    }
    if let Some(renames) = config.string("diff.renames") {
        let renames: &BStr = renames.as_ref();
        if renames.eq_ignore_ascii_case(b"copies") || renames.eq_ignore_ascii_case(b"copy") {
            return Some("copy_detection");
        }
    }
    None
}

fn path_has_unsupported_attrs(
    attrs: &mut gix::AttributeStack<'_>,
    outcome: &mut gix::attrs::search::Outcome,
    rela_path: &BStr,
) -> Option<&'static str> {
    let Ok(rel_path) = gix::path::from_bstr(rela_path) else {
        return Some("attr_path");
    };
    let Ok(entry) = attrs.at_path(rel_path.as_ref(), None) else {
        return Some("attr_lookup");
    };
    entry.matching_attributes(outcome);
    for m in outcome.iter_selected() {
        let name = m.assignment.name.as_str();
        let state = m.assignment.state;
        match name {
            "diff" if state.is_unset() || state.as_bstr().is_some() => {
                // Any explicit `-diff`, `binary`, or custom `diff=<driver>`
                // (e.g. textconv, external command, custom binary override)
                // falls back to `git_cli`.
                return Some("diff_attribute");
            }
            "binary" if state.is_set() => {
                return Some("binary_attribute");
            }
            "filter" if !state.is_unspecified() && !state.is_unset() => {
                return Some("filter_attribute");
            }
            "working-tree-encoding" if !state.is_unspecified() && !state.is_unset() => {
                return Some("working_tree_encoding");
            }
            _ => {}
        }
    }
    None
}

fn index_entry_info(
    index: &gix::index::State,
    rela_path: &BStr,
) -> Option<(gix::ObjectId, gix::index::entry::Mode)> {
    let entry = index.entry_by_path(rela_path)?;
    Some((entry.id, entry.mode))
}

#[derive(Clone, Debug)]
struct CombinedChange {
    /// `HEAD` side: `(blob_id, entry_kind, head_rela_path)`. `None` if newly added.
    head: Option<(gix::ObjectId, EntryKind, BString)>,
    /// Worktree side: `Some(entry_kind)` if file is present in worktree & tracked,
    /// `None` if deleted from HEAD/index/worktree.
    worktree_kind: Option<EntryKind>,
    /// True when `TreeIndex` paired this path as a rename from another path.
    is_rename: bool,
    /// True when the file mode (regular vs executable) differs between HEAD and worktree.
    mode_changed: bool,
}

fn worktree_entry_kind(wt_root: &Path, rela_path: &BStr) -> Option<EntryKind> {
    let rel = gix::path::from_bstr(rela_path).ok()?;
    let meta = std::fs::symlink_metadata(wt_root.join(rel)).ok()?;
    if !meta.file_type().is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 != 0 {
            Some(EntryKind::BlobExecutable)
        } else {
            Some(EntryKind::Blob)
        }
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        Some(EntryKind::Blob)
    }
}

/// Computes `git diff HEAD --shortstat` in-process using `gix_pool` and
/// `gix::diff::blob`, or returns [`GixShortstat::Fallback`] when `dir` needs
/// features `gix` declines.
pub(crate) fn measure_diff_stat_inprocess(dir: &Path) -> Result<GixShortstat, CommandError> {
    #[cfg(test)]
    if crate::engine::process::forced_failure_matches_arg("diff")
        || crate::engine::process::forced_failure_matches_arg("--shortstat")
    {
        return Ok(GixShortstat::Fallback("forced_spawn_failure"));
    }

    let Some(repo) = gix_pool::open_repo(dir, "gix diff shortstat")? else {
        return Ok(GixShortstat::Fallback("gix_open"));
    };
    if repo.is_bare() {
        return Ok(GixShortstat::Fallback("bare"));
    }
    let Some(wt_root) = repo.workdir().map(Path::to_path_buf) else {
        return Ok(GixShortstat::Fallback("no_workdir"));
    };
    if has_local_external_filter(&repo) {
        return Ok(GixShortstat::Fallback("local_external_filter"));
    }
    if let Some(reason) = has_unsupported_diff_config(&repo) {
        return Ok(GixShortstat::Fallback(reason));
    }
    if repo.config_snapshot().boolean("core.splitIndex") == Some(true) {
        return Ok(GixShortstat::Fallback("split_index"));
    }
    let Ok(head) = repo.head() else {
        return Ok(GixShortstat::Fallback("head_read"));
    };
    if head.is_unborn() {
        return Ok(GixShortstat::Unborn);
    }

    let Ok(index) = repo.index_or_empty() else {
        return Ok(GixShortstat::Fallback("index_load"));
    };
    if index.is_sparse() || index.link().is_some() {
        return Ok(GixShortstat::Fallback("split_or_sparse_index"));
    }

    let Ok(platform) = repo.status(gix::progress::Discard) else {
        return Ok(GixShortstat::Fallback("status_platform"));
    };
    let platform = platform
        .index(gix::worktree::IndexPersistedOrInMemory::Persisted(
            index.clone(),
        ))
        .index_worktree_options_mut(|opts| {
            opts.dirwalk_options = None;
            opts.thread_limit = Some(2);
        })
        .untracked_files(gix::status::UntrackedFiles::None)
        .index_worktree_submodules(gix::status::Submodule::AsConfigured { check_dirty: true });

    let Ok(mut iter) = platform.into_iter(Vec::<BString>::new()) else {
        return Ok(GixShortstat::Fallback("status_iter"));
    };

    let mut changes: HashMap<BString, CombinedChange> = HashMap::new();
    let mut tree_index_rewrote_dest: HashMap<BString, bool> = HashMap::new();

    for item in &mut iter {
        let Ok(item) = item else {
            return Ok(GixShortstat::Fallback("status_item"));
        };
        match item {
            gix::status::Item::TreeIndex(change) => {
                use gix::diff::index::Change;
                match change {
                    Change::Addition {
                        location,
                        entry_mode,
                        ..
                    } => {
                        if entry_mode == gix::index::entry::Mode::COMMIT {
                            return Ok(GixShortstat::Fallback("submodule"));
                        }
                        let Some(kind) = entry_kind_for_mode(entry_mode) else {
                            return Ok(GixShortstat::Fallback("non_file_mode"));
                        };
                        changes.insert(
                            location.into_owned(),
                            CombinedChange {
                                head: None,
                                worktree_kind: Some(kind),
                                is_rename: false,
                                mode_changed: false,
                            },
                        );
                    }
                    Change::Deletion {
                        location,
                        entry_mode,
                        id,
                        ..
                    } => {
                        if entry_mode == gix::index::entry::Mode::COMMIT {
                            return Ok(GixShortstat::Fallback("submodule"));
                        }
                        let Some(kind) = entry_kind_for_mode(entry_mode) else {
                            return Ok(GixShortstat::Fallback("non_file_mode"));
                        };
                        let loc = location.into_owned();
                        changes.insert(
                            loc.clone(),
                            CombinedChange {
                                head: Some((id.into_owned(), kind, loc)),
                                worktree_kind: None,
                                is_rename: false,
                                mode_changed: false,
                            },
                        );
                    }
                    Change::Modification {
                        location,
                        previous_entry_mode,
                        previous_id,
                        entry_mode,
                        ..
                    } => {
                        if previous_entry_mode == gix::index::entry::Mode::COMMIT
                            || entry_mode == gix::index::entry::Mode::COMMIT
                        {
                            return Ok(GixShortstat::Fallback("submodule"));
                        }
                        let (Some(old_kind), Some(new_kind)) = (
                            entry_kind_for_mode(previous_entry_mode),
                            entry_kind_for_mode(entry_mode),
                        ) else {
                            return Ok(GixShortstat::Fallback("non_file_mode"));
                        };
                        let loc = location.into_owned();
                        changes.insert(
                            loc.clone(),
                            CombinedChange {
                                head: Some((previous_id.into_owned(), old_kind, loc)),
                                worktree_kind: Some(new_kind),
                                is_rename: false,
                                mode_changed: old_kind != new_kind,
                            },
                        );
                    }
                    Change::Rewrite {
                        source_location,
                        source_entry_mode,
                        source_id,
                        location,
                        entry_mode,
                        copy,
                        ..
                    } => {
                        if copy {
                            return Ok(GixShortstat::Fallback("copy_rewrite"));
                        }
                        if source_entry_mode == gix::index::entry::Mode::COMMIT
                            || entry_mode == gix::index::entry::Mode::COMMIT
                        {
                            return Ok(GixShortstat::Fallback("submodule"));
                        }
                        let (Some(old_kind), Some(new_kind)) = (
                            entry_kind_for_mode(source_entry_mode),
                            entry_kind_for_mode(entry_mode),
                        ) else {
                            return Ok(GixShortstat::Fallback("non_file_mode"));
                        };
                        let dest = location.into_owned();
                        tree_index_rewrote_dest.insert(dest.clone(), true);
                        changes.insert(
                            dest,
                            CombinedChange {
                                head: Some((
                                    source_id.into_owned(),
                                    old_kind,
                                    source_location.into_owned(),
                                )),
                                worktree_kind: Some(new_kind),
                                is_rename: true,
                                mode_changed: old_kind != new_kind,
                            },
                        );
                    }
                }
            }
            gix::status::Item::IndexWorktree(iw) => {
                use gix::status::index_worktree::{iter::Summary, Item as IwItem};
                use gix::status::plumbing::index_as_worktree::EntryStatus;
                if let IwItem::Modification {
                    status: EntryStatus::Conflict { .. },
                    ..
                } = &iw
                {
                    return Ok(GixShortstat::Fallback("conflict"));
                }
                if let IwItem::Modification { entry, .. } = &iw {
                    if entry.mode == gix::index::entry::Mode::COMMIT {
                        return Ok(GixShortstat::Fallback("submodule"));
                    }
                    if !is_regular_file(entry.mode) {
                        return Ok(GixShortstat::Fallback("non_file_mode"));
                    }
                }
                let Some(summary) = iw.summary() else {
                    continue;
                };
                let rela_path = iw.rela_path().to_owned();
                match summary {
                    Summary::Added => {
                        // Untracked files do not participate in `git diff HEAD --shortstat`.
                        continue;
                    }
                    Summary::Conflict => return Ok(GixShortstat::Fallback("conflict")),
                    Summary::TypeChange => return Ok(GixShortstat::Fallback("typechange")),
                    Summary::Renamed | Summary::Copied => {
                        return Ok(GixShortstat::Fallback("worktree_rewrite"));
                    }
                    Summary::IntentToAdd => {
                        // Intent-to-add (`git add -N`): treated as an addition in `git diff HEAD`.
                        let Some(kind) = worktree_entry_kind(&wt_root, rela_path.as_bstr()) else {
                            return Ok(GixShortstat::Fallback("intent_to_add_non_file"));
                        };
                        changes.entry(rela_path).or_insert(CombinedChange {
                            head: None,
                            worktree_kind: Some(kind),
                            is_rename: false,
                            mode_changed: false,
                        });
                    }
                    Summary::Removed => {
                        if tree_index_rewrote_dest.contains_key(&rela_path) {
                            return Ok(GixShortstat::Fallback("rename_then_removed"));
                        }
                        if let Some(existing) = changes.get_mut(&rela_path) {
                            existing.worktree_kind = None;
                        } else {
                            let Some((oid, mode)) = index_entry_info(&index, rela_path.as_bstr())
                            else {
                                return Ok(GixShortstat::Fallback("missing_index_entry"));
                            };
                            if mode == gix::index::entry::Mode::COMMIT {
                                return Ok(GixShortstat::Fallback("submodule"));
                            }
                            let Some(kind) = entry_kind_for_mode(mode) else {
                                return Ok(GixShortstat::Fallback("non_file_mode"));
                            };
                            changes.insert(
                                rela_path.clone(),
                                CombinedChange {
                                    head: Some((oid, kind, rela_path)),
                                    worktree_kind: None,
                                    is_rename: false,
                                    mode_changed: false,
                                },
                            );
                        }
                    }
                    Summary::Modified => {
                        if tree_index_rewrote_dest.contains_key(&rela_path) {
                            // A staged rename subsequently modified in the worktree can
                            // cross Git's 50% rename similarity threshold; delegate to
                            // `git_cli` for exact rename pairing.
                            return Ok(GixShortstat::Fallback("rename_then_modified"));
                        }
                        let wt_kind = worktree_entry_kind(&wt_root, rela_path.as_bstr());
                        let Some(wt_kind) = wt_kind else {
                            return Ok(GixShortstat::Fallback("worktree_non_file"));
                        };
                        if let Some(existing) = changes.get_mut(&rela_path) {
                            existing.worktree_kind = Some(wt_kind);
                            if let Some((_, head_kind, _)) = &existing.head {
                                existing.mode_changed = *head_kind != wt_kind;
                            }
                        } else {
                            let Some((oid, mode)) = index_entry_info(&index, rela_path.as_bstr())
                            else {
                                return Ok(GixShortstat::Fallback("missing_index_entry"));
                            };
                            if mode == gix::index::entry::Mode::COMMIT {
                                return Ok(GixShortstat::Fallback("submodule"));
                            }
                            let Some(head_kind) = entry_kind_for_mode(mode) else {
                                return Ok(GixShortstat::Fallback("non_file_mode"));
                            };
                            changes.insert(
                                rela_path.clone(),
                                CombinedChange {
                                    head: Some((oid, head_kind, rela_path)),
                                    worktree_kind: Some(wt_kind),
                                    is_rename: false,
                                    mode_changed: head_kind != wt_kind,
                                },
                            );
                        }
                    }
                }
            }
        }
    }

    if iter.into_outcome().is_none() {
        return Ok(GixShortstat::Fallback("incomplete_outcome"));
    }

    // Drop net no-ops (e.g. staged addition subsequently removed from worktree).
    changes.retain(|_, c| c.head.is_some() || c.worktree_kind.is_some());

    if changes.is_empty() {
        return Ok(GixShortstat::Measured(WorktreeDiffStat::default()));
    }

    // If the combined HEAD-to-worktree change set has both unpaired deletions
    // and unpaired additions and rename detection is enabled, `git diff HEAD`
    // may pair them as renames; fall back to `git_cli` for exact pairing.
    let renames_disabled = repo.config_snapshot().boolean("diff.renames") == Some(false);
    if !renames_disabled {
        let has_deletion = changes
            .values()
            .any(|c| c.head.is_some() && c.worktree_kind.is_none());
        let has_addition = changes
            .values()
            .any(|c| c.head.is_none() && c.worktree_kind.is_some());
        if has_deletion && has_addition {
            return Ok(GixShortstat::Fallback("unpaired_rename_candidates"));
        }
    }

    // Check gitattributes for every changed path before allocating blob buffers.
    let Ok(mut attr_platform) = repo.attributes_only(
        &index,
        gix::worktree::stack::state::attributes::Source::WorktreeThenIdMapping,
    ) else {
        return Ok(GixShortstat::Fallback("attributes_init"));
    };
    let mut attr_outcome = attr_platform.selected_attribute_matches([
        "diff",
        "binary",
        "filter",
        "working-tree-encoding",
    ]);
    for (dest_path, change) in &changes {
        if let Some(reason) =
            path_has_unsupported_attrs(&mut attr_platform, &mut attr_outcome, dest_path.as_bstr())
        {
            return Ok(GixShortstat::Fallback(reason));
        }
        if let Some((_, _, head_path)) = &change.head {
            if head_path != dest_path {
                if let Some(reason) = path_has_unsupported_attrs(
                    &mut attr_platform,
                    &mut attr_outcome,
                    head_path.as_bstr(),
                ) {
                    return Ok(GixShortstat::Fallback(reason));
                }
            }
        }
    }

    // Pre-check blob sizes against per-file and total memory budgets before
    // loading bytes into memory.
    let mut total_bytes: usize = 0;
    for (dest_path, change) in &changes {
        if let Some((oid, _, _)) = &change.head {
            let Ok(header) = repo.objects.try_header(oid) else {
                return Ok(GixShortstat::Fallback("odb_header"));
            };
            let Some(header) = header else {
                return Ok(GixShortstat::Fallback("odb_missing"));
            };
            let size = usize::try_from(header.size).unwrap_or(usize::MAX);
            if size > MAX_INPROCESS_BLOB_BYTES {
                return Ok(GixShortstat::Fallback("blob_size_budget"));
            }
            total_bytes = total_bytes.saturating_add(size);
            if total_bytes > MAX_INPROCESS_TOTAL_BYTES {
                return Ok(GixShortstat::Fallback("total_size_budget"));
            }
        }
        if change.worktree_kind.is_some() {
            let Ok(rel) = gix::path::from_bstr(dest_path.as_bstr()) else {
                return Ok(GixShortstat::Fallback("path_decode"));
            };
            let Ok(meta) = std::fs::symlink_metadata(wt_root.join(rel)) else {
                return Ok(GixShortstat::Fallback("worktree_stat"));
            };
            if !meta.file_type().is_file() {
                return Ok(GixShortstat::Fallback("worktree_non_file"));
            }
            let size = usize::try_from(meta.len()).unwrap_or(usize::MAX);
            if size > MAX_INPROCESS_BLOB_BYTES {
                return Ok(GixShortstat::Fallback("blob_size_budget"));
            }
            total_bytes = total_bytes.saturating_add(size);
            if total_bytes > MAX_INPROCESS_TOTAL_BYTES {
                return Ok(GixShortstat::Fallback("total_size_budget"));
            }
        }
    }

    let Ok(mut wt_cache) = repo.diff_resource_cache(
        PipelineMode::ToGit,
        WorktreeRoots {
            old_root: None,
            new_root: Some(wt_root),
        },
    ) else {
        return Ok(GixShortstat::Fallback("diff_cache"));
    };
    let mut odb_only_cache: Option<gix::diff::blob::Platform> = None;

    let mut stat = WorktreeDiffStat::default();

    for (dest_path, change) in &changes {
        let use_wt = change.worktree_kind.is_some();
        let cache = if use_wt {
            &mut wt_cache
        } else {
            if odb_only_cache.is_none() {
                let Ok(c) = repo.diff_resource_cache_for_tree_diff() else {
                    return Ok(GixShortstat::Fallback("diff_cache_odb"));
                };
                odb_only_cache = Some(c);
            }
            odb_only_cache.as_mut().unwrap()
        };
        cache.clear_resource_cache();

        let (old_id, old_kind, old_path) = match &change.head {
            Some((oid, kind, path)) => (Some(*oid), *kind, path.as_bstr()),
            None => (None, EntryKind::Blob, dest_path.as_bstr()),
        };
        let (new_id, new_kind) = match change.worktree_kind {
            Some(kind) => (None, kind),
            None => (None, EntryKind::Blob),
        };

        if cache
            .set_resource(
                old_id,
                old_kind,
                old_path,
                ResourceKind::OldOrSource,
                &repo.objects,
            )
            .is_err()
        {
            return Ok(GixShortstat::Fallback("set_old_resource"));
        }
        if cache
            .set_resource(
                new_id,
                new_kind,
                dest_path.as_bstr(),
                ResourceKind::NewOrDestination,
                &repo.objects,
            )
            .is_err()
        {
            return Ok(GixShortstat::Fallback("set_new_resource"));
        }

        let Ok(prep) = cache.prepare_diff() else {
            return Ok(GixShortstat::Fallback("prepare_diff"));
        };
        match prep.operation {
            Operation::NeitherExists => {}
            Operation::ExternalCommand { .. } => {
                return Ok(GixShortstat::Fallback("external_diff_command"));
            }
            Operation::SourceOrDestinationIsBinary => {
                // Binary file: count as changed if added/deleted/renamed/mode-changed
                // or if raw bytes differ. When both sides exist, check if bytes are
                // actually identical (e.g. staged binary edit reverted in worktree).
                let identical = match (prep.old.data, prep.new.data) {
                    (
                        gix::diff::blob::platform::resource::Data::Binary { .. },
                        gix::diff::blob::platform::resource::Data::Binary { .. },
                    ) if !change.is_rename && !change.mode_changed => {
                        // Compare actual bytes on binary modification to rule out
                        // staged+reverted no-ops.
                        binary_sides_identical(&repo, &change.head, dest_path.as_bstr())
                    }
                    _ => false,
                };
                if !identical {
                    stat.files_changed += 1;
                }
            }
            Operation::InternalDiff {
                algorithm,
                change: text_change,
            } => {
                // Keep line terminators (`ByteLines`) so unterminated final
                // lines match `git diff --shortstat` (`xdiff`) line counts
                // (e.g. `"seed"` -> `"seed\nand\nmore\n"` is +3/-1, not +2/-0).
                let (old_bytes, new_bytes) = text_change.patch_data();
                let input = gix::diff::blob::InternedInput::new(old_bytes, new_bytes);
                let diff = Diff::compute(algorithm, &input);
                let ins = diff.count_additions() as usize;
                let del = diff.count_removals() as usize;
                if ins > 0 || del > 0 || change.is_rename || change.mode_changed {
                    stat.files_changed += 1;
                    stat.insertions += ins;
                    stat.deletions += del;
                }
            }
        }
    }

    Ok(GixShortstat::Measured(stat))
}

fn binary_sides_identical(
    repo: &gix::Repository,
    head: &Option<(gix::ObjectId, EntryKind, BString)>,
    dest_path: &BStr,
) -> bool {
    let Some((oid, _, _)) = head else {
        return false;
    };
    let Some(wt_root) = repo.workdir() else {
        return false;
    };
    let Ok(rel) = gix::path::from_bstr(dest_path) else {
        return false;
    };
    let Ok(wt_bytes) = std::fs::read(wt_root.join(rel)) else {
        return false;
    };
    let Ok(obj) = repo.find_object(*oid) else {
        return false;
    };
    obj.data == wt_bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::git_cli::git_text;
    use crate::engine::process::spawn_labels_during;
    use crate::engine::worktree::{measure_diff_stat, parse_shortstat};
    use crate::procguard::LockedSpawn;

    fn git_in(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output_locked()
            .expect("git command");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn init_trusted_repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().expect("tempdir");
        git_in(dir.path(), &["init", "-q", "-b", "main"]);
        git_in(dir.path(), &["config", "commit.gpgsign", "false"]);
        git_in(dir.path(), &["config", "user.name", "Test"]);
        git_in(dir.path(), &["config", "user.email", "test@example.com"]);
        let path = dir.path().to_str().unwrap();
        let preview = crate::repository_trust::inspect(path).expect("inspect");
        crate::repository_trust::grant(path, &preview.identity, false).expect("trust");
        dir
    }

    fn cli_shortstat(dir: &Path) -> Option<WorktreeDiffStat> {
        let stdout = git_text(dir, &["diff", "HEAD", "--shortstat"]).ok()?;
        parse_shortstat(&stdout)
    }

    fn assert_shortstat_parity_zero_spawn(dir: &Path, label: &str) {
        let expected = cli_shortstat(dir);
        let (actual, labels) = spawn_labels_during(|| measure_diff_stat(dir));
        assert_eq!(actual, expected, "shortstat mismatch on {label}");
        let shortstat_spawns = labels
            .iter()
            .filter(|l| l.contains("diff") && l.contains("--shortstat"))
            .count();
        assert_eq!(
            shortstat_spawns, 0,
            "expected 0 --shortstat spawns on {label}, saw {labels:?}"
        );
    }

    #[test]
    fn shortstat_parity_and_zero_spawns_across_edit_scenarios() {
        let dir = init_trusted_repo();
        let p = dir.path();

        // 1. Unborn HEAD -> None with 0 spawns.
        assert_shortstat_parity_zero_spawn(p, "unborn HEAD");

        // Initial commit.
        std::fs::write(p.join("a.txt"), "line1\nline2\nline3\n").unwrap();
        std::fs::write(p.join("b.txt"), "one\ntwo\nthree\nfour\n").unwrap();
        std::fs::write(p.join("c.txt"), "keep\nremove\n").unwrap();
        std::fs::write(p.join("bin.dat"), [0u8, 1, 2, 3, 4]).unwrap();
        git_in(p, &["add", "-A"]);
        git_in(p, &["commit", "-q", "-m", "init"]);

        // 2. Clean tree.
        assert_shortstat_parity_zero_spawn(p, "clean");

        // 3. Unstaged edit.
        std::fs::write(p.join("a.txt"), "line1\nline2-edited\nline3\nline4\n").unwrap();
        assert_shortstat_parity_zero_spawn(p, "unstaged edit");

        // 4. Staged edit.
        git_in(p, &["add", "a.txt"]);
        assert_shortstat_parity_zero_spawn(p, "staged edit");

        // 5. Combined HEAD-to-worktree edit (staged + further unstaged edit).
        std::fs::write(p.join("a.txt"), "line1\nline2-wt\nline3\nline4\nline5\n").unwrap();
        assert_shortstat_parity_zero_spawn(p, "combined staged+unstaged edit");

        // 6. Combined staged + reverted back to HEAD content (net 0).
        std::fs::write(p.join("a.txt"), "line1\nline2\nline3\n").unwrap();
        assert_shortstat_parity_zero_spawn(p, "staged then reverted to HEAD");
        git_in(p, &["reset", "-q", "HEAD", "a.txt"]);

        // 7. Deletion (worktree delete + git rm).
        std::fs::remove_file(p.join("c.txt")).unwrap();
        assert_shortstat_parity_zero_spawn(p, "worktree deletion");
        git_in(p, &["rm", "-q", "c.txt"]);
        assert_shortstat_parity_zero_spawn(p, "staged deletion");
        git_in(p, &["checkout", "-q", "HEAD", "--", "c.txt"]);

        // 8. Pure staged rename.
        git_in(p, &["mv", "b.txt", "b_renamed.txt"]);
        assert_shortstat_parity_zero_spawn(p, "staged rename");
        git_in(p, &["reset", "-q", "--hard", "HEAD"]);

        // 9. Binary modification.
        std::fs::write(p.join("bin.dat"), [0u8, 9, 8, 7, 6, 5]).unwrap();
        assert_shortstat_parity_zero_spawn(p, "binary edit");
        git_in(p, &["checkout", "-q", "HEAD", "--", "bin.dat"]);

        // 10. CRLF line endings with core.autocrlf=true.
        git_in(p, &["config", "core.autocrlf", "true"]);
        std::fs::write(p.join("a.txt"), "line1\r\nline2-crlf\r\nline3\r\n").unwrap();
        assert_shortstat_parity_zero_spawn(p, "CRLF edit with autocrlf=true");
    }

    #[test]
    fn fallback_safety_for_textconv_binary_attr_oversized_blob_and_submodule() {
        // 1. Custom textconv diff driver.
        {
            let dir = init_trusted_repo();
            let p = dir.path();
            std::fs::write(p.join(".gitattributes"), "*.custom diff=myconv\n").unwrap();
            std::fs::write(p.join("doc.custom"), "alpha\nbeta\n").unwrap();
            git_in(p, &["add", "-A"]);
            git_in(p, &["commit", "-q", "-m", "init"]);
            git_in(p, &["config", "diff.myconv.textconv", "cat"]);
            std::fs::write(p.join("doc.custom"), "alpha\ngamma\ndelta\n").unwrap();

            let res = measure_diff_stat_inprocess(p).expect("inprocess");
            assert_eq!(res, GixShortstat::Fallback("diff_attribute"));
            assert_eq!(measure_diff_stat(p), cli_shortstat(p));
        }

        // 2. Binary attribute override (`-diff`).
        {
            let dir = init_trusted_repo();
            let p = dir.path();
            std::fs::write(p.join(".gitattributes"), "*.opaque -diff\n").unwrap();
            std::fs::write(p.join("data.opaque"), "one\ntwo\n").unwrap();
            git_in(p, &["add", "-A"]);
            git_in(p, &["commit", "-q", "-m", "init"]);
            std::fs::write(p.join("data.opaque"), "one\nthree\nfour\n").unwrap();

            let res = measure_diff_stat_inprocess(p).expect("inprocess");
            assert_eq!(res, GixShortstat::Fallback("diff_attribute"));
            assert_eq!(measure_diff_stat(p), cli_shortstat(p));
        }

        // 3. Oversized blob exceeding MAX_INPROCESS_BLOB_BYTES.
        {
            let dir = init_trusted_repo();
            let p = dir.path();
            std::fs::write(p.join("big.txt"), "seed\n").unwrap();
            git_in(p, &["add", "-A"]);
            git_in(p, &["commit", "-q", "-m", "init"]);
            let big = "x".repeat(MAX_INPROCESS_BLOB_BYTES + 1024);
            std::fs::write(p.join("big.txt"), format!("{big}\n")).unwrap();

            let res = measure_diff_stat_inprocess(p).expect("inprocess");
            assert_eq!(res, GixShortstat::Fallback("blob_size_budget"));
            assert_eq!(measure_diff_stat(p), cli_shortstat(p));
        }

        // 4. Dirty submodule.
        {
            let sub = init_trusted_repo();
            std::fs::write(sub.path().join("s.txt"), "sub1\n").unwrap();
            git_in(sub.path(), &["add", "-A"]);
            git_in(sub.path(), &["commit", "-q", "-m", "sub init"]);

            let parent = init_trusted_repo();
            let p = parent.path();
            std::fs::write(p.join("root.txt"), "root\n").unwrap();
            git_in(p, &["add", "-A"]);
            git_in(p, &["commit", "-q", "-m", "root init"]);
            git_in(
                p,
                &[
                    "-c",
                    "protocol.file.allow=always",
                    "submodule",
                    "add",
                    "-q",
                    sub.path().to_str().unwrap(),
                    "submod",
                ],
            );
            git_in(p, &["commit", "-q", "-m", "add submodule"]);

            // Advance submodule commit so parent sees a dirty submodule.
            let sub_wt = p.join("submod");
            std::fs::write(sub_wt.join("s.txt"), "sub2\n").unwrap();
            git_in(&sub_wt, &["add", "-A"]);
            git_in(&sub_wt, &["commit", "-q", "-m", "sub2"]);

            let res = measure_diff_stat_inprocess(p).expect("inprocess");
            assert_eq!(res, GixShortstat::Fallback("submodule"));
            assert_eq!(measure_diff_stat(p), cli_shortstat(p));
        }
    }
}
