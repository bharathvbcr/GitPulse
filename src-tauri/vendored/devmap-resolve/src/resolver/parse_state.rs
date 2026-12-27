//! What a file that stops parsing cleanly, or starts to, changes for others.
//!
//! An edit is often seen half-typed, so
//! [`Resolver::update_extractions_delta`] must not index the corpus for every
//! syntax error. Most readers of a file's parse state ask while a site is
//! *resolved*, through tables whose reads are tracked. These ask earlier, while
//! the reader is *indexed*, and nothing tracks them:
//!
//! * a Rust glob: a file that does not parse cleanly may publish a name the
//!   index never saw (`Resolver::rust_opaque_publishers`);
//! * a Rust macro that a glob or `#[macro_use]` of another crate may bring: a
//!   crate with such a file may export any (`CrateMacros::parse_gaps`);
//! * a Python star import: the lost part may hold `__all__`
//!   (`Resolver::python_dynamic_all`).
//!
//! An edit that changes the answer to one of those is refused here, where there
//! is anyone to ask it. A Go file's parse state decides for its whole package
//! and stays in the surface hash.

use std::collections::{BTreeMap, BTreeSet};

use devmap_extract::model::{Extraction, ParseOutcome};

use super::deps::NotedEntries;
use super::{pytypes, LangFamily, ResolvedImportTarget, Resolver};

fn is_clean(ext: &Extraction) -> bool {
    matches!(ext.parse_outcome, ParseOutcome::Clean)
}

impl Resolver {
    /// Why the parse state of the edited files, taken together, moves an index
    /// entry of a file outside the edit, if it does.
    pub(super) fn parse_state_moved(&self, next: &[Extraction]) -> Option<String> {
        let mut crates: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for ext in next {
            let file = ext.file_path.as_str();
            match LangFamily::from_lang(&ext.language) {
                LangFamily::Rust => {
                    let opaque = self.rust_opaque_publishers.as_untracked().contains(file);
                    if opaque != self.rust_file_is_opaque(ext) && self.is_rust_glob_target(file) {
                        return Some(format!(
                            "whether the globbed file {file} was read whole changed"
                        ));
                    }
                    let key = self.rust_crate_key(file);
                    let gaps = crates.entry(key).or_insert_with_key(|key| {
                        self.rust_crate_macros
                            .as_untracked()
                            .get(key)
                            .map(|env| env.parse_gaps.clone())
                            .unwrap_or_default()
                    });
                    if is_clean(ext) {
                        gaps.remove(file);
                    } else {
                        gaps.insert(file.to_string());
                    }
                }
                LangFamily::Python => {
                    let dynamic = self.python_dynamic_all.as_untracked().contains(file);
                    if dynamic != pytypes::python_all_is_dynamic(ext) && self.is_star_imported(file)
                    {
                        return Some(format!("what a star import takes from {file} changed"));
                    }
                }
                _ => {}
            }
        }
        for (key, gaps) in &crates {
            let had = self
                .rust_crate_macros
                .as_untracked()
                .get(key)
                .is_some_and(|env| !env.parse_gaps.is_empty());
            if had == gaps.is_empty() && self.may_ask_a_crate_for_macros(key) {
                return Some(format!(
                    "whether the crate at `{key}`, whose macros another crate may use, was read whole changed"
                ));
            }
        }
        None
    }

    /// Whether a file other than `file` globs it, wherever the glob is written.
    fn is_rust_glob_target(&self, file: &str) -> bool {
        self.is_star_imported(file)
            || self.is_glob_reexport_target(file)
            || self
                .rust_scope_globs
                .as_untracked()
                .values()
                .any(|targets| targets.iter().any(|target| target == file))
    }

    /// Whether a glob or a `#[macro_use]` of another crate names the crate `key`.
    /// Asked only when an edit breaks the crate's first file or mends its last.
    fn may_ask_a_crate_for_macros(&self, key: &str) -> bool {
        let by_extern = self.rust_crate_macros.as_untracked().values().any(|env| {
            env.externs
                .iter()
                .filter(|item| item.macro_use)
                .any(|item| {
                    env.extern_packages(&item.name)
                        .into_iter()
                        .flatten()
                        .any(|package| {
                            self.rust_crate_key_of_package(&package).as_deref() == Some(key)
                        })
                })
        });
        by_extern
            || self
                .rust_site_scope
                .as_untracked()
                .iter()
                .filter(|(file, _)| self.rust_crate_key(file) != key)
                .any(|(file, scope)| {
                    // Whatever root it starts at: a `#[path]` module puts another
                    // crate's file below `crate` and `super`.
                    scope.glob_specifiers().any(|specifier| {
                        self.resolve_import_path(file, "rust", specifier)
                            .map(ResolvedImportTarget::into_path)
                            .is_some_and(|target| self.rust_crate_key(&target) == key)
                    })
                })
    }

    /// Take the edited files' parse state into the tables that hold it, before
    /// any of them is indexed again. [`Self::parse_state_moved`] has accepted
    /// the edit. Returns the crates whose entry may have changed.
    pub(super) fn update_parse_state(
        &mut self,
        changed: &[Extraction],
        before: &mut NotedEntries,
    ) -> BTreeSet<String> {
        let mut crates = BTreeSet::new();
        for ext in changed {
            let file = ext.file_path.as_str();
            match LangFamily::from_lang(&ext.language) {
                // Its package's scope is in the table too, and other files of the
                // package speak for it. The surface hash holds both still.
                LangFamily::Go => continue,
                LangFamily::Rust => {
                    let key = self.rust_crate_key(file);
                    self.rust_crate_macros.note_fingerprint(&key, before);
                    if let Some(env) = self.rust_crate_macros.as_mut_untracked().get_mut(&key) {
                        if is_clean(ext) {
                            env.parse_gaps.remove(file);
                        } else {
                            env.parse_gaps.insert(file.to_string());
                        }
                    }
                    crates.insert(key);
                }
                LangFamily::Python => {
                    // The first pass puts it back where it still holds.
                    self.python_dynamic_all.note_fingerprint(file, before);
                    self.python_dynamic_all.remove(file);
                }
                _ => {}
            }
            // As above.
            self.declaration_loss_scopes.note_fingerprint(file, before);
            self.declaration_loss_scopes.remove(file);
        }
        crates
    }

    /// Say again which of the edited files may publish a name the index does not
    /// hold. Asked once all of them are indexed, as a re-export names another.
    pub(super) fn update_rust_opaque_publishers(
        &mut self,
        changed: &[Extraction],
        before: &mut NotedEntries,
    ) {
        for ext in changed {
            if LangFamily::from_lang(&ext.language) != LangFamily::Rust {
                continue;
            }
            let file = ext.file_path.as_str();
            let opaque = self.rust_file_is_opaque(ext);
            self.rust_opaque_publishers.note_fingerprint(file, before);
            if opaque {
                self.rust_opaque_publishers.insert(file.to_string());
            } else {
                self.rust_opaque_publishers.remove(file);
            }
        }
    }
}
