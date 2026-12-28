//! What one file publishes to the index entries of others, and whether an edit
//! moves any of it.
//!
//! [`Resolver::update_extractions_delta`] indexes the edited files again and no
//! other. Most of what an unedited file asks of an edited one is asked while it
//! is *resolved*, through tables whose reads are tracked. Three things are read
//! earlier, while the reader is *indexed*, and nothing tracks them:
//!
//! * what its imports bind: whether the file they name declares the name, lifts
//!   it out of another module, or is a package whose submodule has that name;
//! * the receivers it types by a class name, which hold only while one type of
//!   that name is indexed;
//! * the members of its object shapes, evaluated through the functions, values
//!   and types they name.
//!
//! An edit that moves an answer to one of those is refused here, and the caller
//! indexes the whole corpus. `Resolver::imported_names` holds which names of
//! which file are asked for, so an edit no other file can see stays cheap.

use std::collections::{BTreeMap, BTreeSet};

use devmap_extract::model::{CallIndex, ExtractedExport, Extraction, ReferenceKind, SymbolKind};

use super::deps::{self, Fingerprint};
use super::{LangFamily, ResolvedImportTarget, Resolver, STAR_IMPORT};

/// The name a file is asked for under when an import binds the module itself
/// (`import m`, `from p import m`): any class of it can then be written `m.K`.
const MODULE_HANDLE: &str = "";

/// The file whose import key says that some file of the corpus declares an
/// object shape. Kept or dropped, a shape is evaluated through the return types
/// and initializers of whatever it names, so without one those are not
/// published. `Resolver::structural_types` cannot say it: a shape that evaluates
/// to nothing leaves no entry there, and an edit can bring it back.
const ANY_SHAPE: &str = "";

/// A name with everything about it a reader's index entries may hold.
type Published = BTreeMap<String, Vec<String>>;

/// The key of `name` of the module `file` in `Resolver::imported_names`.
fn import_key(file: &str, name: &str) -> u64 {
    let mut h = deps::DetHasher::new();
    file.fingerprint(&mut h);
    name.fingerprint(&mut h);
    h.finish_non_zero()
}

/// Whether what a file of `language` asks of others is recorded, and what an
/// edit of it publishes compared by name. A Go file's declarations are all in
/// its surface hash already; a language the narrow update does not take has
/// every edit of its files index the corpus, but a file of one that it does
/// take can still be imported by any of these.
fn publishes_by_name(language: &str) -> bool {
    LangFamily::from_lang(language) != LangFamily::Go
        && super::delta::is_delta_supported_language(language)
}

/// The identifiers written in `text`.
fn identifiers(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '$'))
        .filter(|word| !word.is_empty())
}

/// Whether two files' published names are the same, and the first that is not.
fn moved_name(before: &Published, after: &Published) -> Option<String> {
    before
        .iter()
        .find(|(name, facts)| after.get(*name) != Some(*facts))
        .or_else(|| after.iter().find(|(name, _)| !before.contains_key(*name)))
        .map(|(name, _)| name.clone())
}

impl Resolver {
    /// Every (file, name) the imports and re-exports of `ext` ask for, as
    /// [`import_key`]s. [`STAR_IMPORT`] stands for all the names of a file and
    /// [`MODULE_HANDLE`] for the module itself.
    pub(super) fn imported_keys(&self, ext: &Extraction) -> BTreeSet<u64> {
        let family = LangFamily::from_lang(&ext.language);
        let mut keys = BTreeSet::new();
        if !publishes_by_name(&ext.language) {
            return keys;
        }
        if !ext.structural_shapes.is_empty() {
            keys.insert(import_key(ANY_SHAPE, STAR_IMPORT));
        }
        let mut ask = |file: String, name: &str| {
            if file != ext.file_path {
                keys.insert(import_key(&file, name));
            }
        };
        let resolve = |specifier: &str| {
            self.resolve_import_path(&ext.file_path, &ext.language, specifier)
                .map(ResolvedImportTarget::into_path)
        };
        for imp in &ext.imports {
            if let Some(load) = &imp.path_load {
                if let Some(target) = self.resolve_loaded_module(ext, imp, load) {
                    ask(target, MODULE_HANDLE);
                }
                continue;
            }
            let every_name = match imp.alias.as_deref() {
                Some(STAR_IMPORT | ".") => true,
                // `const m = require('./m')`: the handle reaches every name.
                Some(_) => family == LangFamily::JsTs && imp.raw_import.contains("require"),
                None => false,
            };
            if every_name || imp.imported_names.is_empty() {
                let name = if every_name {
                    STAR_IMPORT
                } else {
                    MODULE_HANDLE
                };
                for target in self.resolve_import_targets_or_search_dirs(ext, imp) {
                    ask(target.into_path(), name);
                }
                // `import a.b` also binds the package `a`.
                if let (LangFamily::Python, Some((root, _))) =
                    (family, imp.module_specifier.split_once('.'))
                {
                    if let Some(package) = resolve(root) {
                        ask(package, MODULE_HANDLE);
                    }
                }
            }
            for name in imp.imported_names.iter().filter(|name| !name.is_empty()) {
                let specifier = Self::import_spec_for_name(&imp.module_specifier, name);
                let searched = |specifier: &str| {
                    self.resolve_via_search_dirs(ext, imp.span.start_byte, specifier)
                };
                for file in resolve(&specifier).into_iter().chain(searched(&specifier)) {
                    ask(file, name);
                }
                if family == LangFamily::Python {
                    let submodule = Self::python_submodule_spec(&imp.module_specifier, name);
                    for file in resolve(&submodule).into_iter().chain(searched(&submodule)) {
                        ask(file, MODULE_HANDLE);
                    }
                }
            }
        }
        for export in &ext.exports {
            let Some(target) = export.module_specifier.as_deref().and_then(resolve) else {
                continue;
            };
            let name = export
                .local_name
                .as_deref()
                .filter(|name| !name.is_empty() && export.exported_name != STAR_IMPORT)
                .unwrap_or(&export.exported_name);
            ask(target, name);
        }
        keys
    }

    /// Whether another file's import asks `file` for `name`.
    fn is_imported(&self, file: &str, name: &str) -> bool {
        self.imported_names.contains(&import_key(file, name))
    }

    /// Whether another file asks `file` for every name it has.
    pub(super) fn is_star_imported(&self, file: &str) -> bool {
        self.is_imported(file, STAR_IMPORT)
    }

    /// Whether any file of the corpus declares an object shape.
    fn has_object_shapes(&self) -> bool {
        self.is_imported(ANY_SHAPE, STAR_IMPORT)
    }

    /// Why an edit from `prior` to `next` moves a name another file's index
    /// entries were built from, if it does.
    pub(super) fn published_names_moved(
        &self,
        prior: &Extraction,
        next: &Extraction,
    ) -> Option<String> {
        let published = |ext: &Extraction| match LangFamily::from_lang(&ext.language) {
            LangFamily::JsTs => self.js_published(ext),
            LangFamily::Rust => self.rust_published(ext),
            LangFamily::Python => self.python_published(ext),
            LangFamily::Go => Published::new(),
            _ => self.declared_published(ext),
        };
        moved_name(&published(prior), &published(next))
            .map(|name| format!("`{name}`, which another file imports, changed"))
    }

    /// The names of a Rust file that an import of another file may bind: its
    /// root items, with the visibility that decides who sees each.
    fn rust_published(&self, ext: &Extraction) -> Published {
        let file = ext.file_path.as_str();
        let every_name = self.is_imported(file, STAR_IMPORT);
        let wanted = |name: &str| every_name || self.is_imported(file, name);
        let mut published = Published::new();
        let scope = super::rust_site_scope::RustFileScope::build(ext);
        for (name, vis) in scope.root_decls().filter(|(name, _)| wanted(name)) {
            published
                .entry(name.to_string())
                .or_default()
                .push(format!("{vis:?}"));
        }
        for sym in &ext.symbols {
            let at_file_level = sym.parent_symbol.as_deref().is_none_or(|p| p == file);
            if at_file_level && sym.kind != SymbolKind::File && wanted(&sym.name) {
                published
                    .entry(sym.name.clone())
                    .or_default()
                    .push(format!("{:?} {}", sym.kind, sym.is_exported));
            }
        }
        published
    }

    /// The names of a Python file another file's imports may bind: every symbol
    /// asked for by name, all of them under a star import, and the classes when
    /// the module itself is bound.
    fn python_published(&self, ext: &Extraction) -> Published {
        let file = ext.file_path.as_str();
        let every_name = self.is_imported(file, STAR_IMPORT);
        let handle = self.is_imported(file, MODULE_HANDLE);
        let mut published = Published::new();
        for sym in &ext.symbols {
            if sym.kind != SymbolKind::File
                && (every_name
                    || (handle && sym.kind == SymbolKind::Class)
                    || self.is_imported(file, &sym.name))
            {
                published
                    .entry(sym.name.clone())
                    .or_default()
                    .push(format!("{:?} {:?}", sym.kind, sym.parent_symbol));
            }
        }
        for facts in published.values_mut() {
            facts.sort();
        }
        published
    }

    /// The names of a script or data file another file's imports may bind: every
    /// symbol asked for by name, and all of them where the file is sourced
    /// whole (`. ./lib.sh`).
    fn declared_published(&self, ext: &Extraction) -> Published {
        let file = ext.file_path.as_str();
        let every_name = self.is_imported(file, STAR_IMPORT);
        let mut published = Published::new();
        for sym in &ext.symbols {
            if sym.kind != SymbolKind::File && (every_name || self.is_imported(file, &sym.name)) {
                published
                    .entry(sym.name.clone())
                    .or_default()
                    .push(format!("{:?} {:?}", sym.kind, sym.parent_symbol));
            }
        }
        for facts in published.values_mut() {
            facts.sort();
        }
        published
    }

    /// The names of a JS/TS file another file's index entries, or an object
    /// shape of any file, may be built from: those asked for by name, those the
    /// file exports under another name, those its object shapes mention, and
    /// what each of them is declared through, to the end of the chain. What a
    /// function returns and what a value starts as are read by shapes alone.
    fn js_published(&self, ext: &Extraction) -> Published {
        let file = ext.file_path.as_str();
        let has_shapes = self.has_object_shapes();
        let mut facts = Published::new();
        let mut note = |name: &str, fact: String| {
            facts.entry(name.to_string()).or_default().push(fact);
        };
        let every_name = self.is_imported(file, STAR_IMPORT);
        let mut pending: BTreeSet<String> = BTreeSet::new();
        for sym in ext.symbols.iter().filter(|s| s.kind != SymbolKind::File) {
            note(
                &sym.name,
                format!(
                    "{:?} {} {} {}",
                    sym.kind,
                    sym.is_exported,
                    sym.parent_symbol.as_deref().unwrap_or(file),
                    sym.return_type
                        .as_deref()
                        .filter(|_| has_shapes)
                        .unwrap_or("")
                ),
            );
            if every_name {
                pending.insert(sym.name.clone());
            }
        }
        for (scope, local) in &ext.scope_locals {
            note(local, format!("local of {scope}"));
        }
        for imp in &ext.imports {
            if let Some(alias) = &imp.alias {
                note(alias, format!("from {}", imp.module_specifier));
            }
            for (index, name) in imp.imported_names.iter().enumerate() {
                let local = imp.local_names.get(index).filter(|local| !local.is_empty());
                note(
                    local.unwrap_or(name),
                    format!("{name} from {}", imp.module_specifier),
                );
            }
        }
        let calls = CallIndex::new(&ext.calls);
        for reference in ext.references.iter().filter(|_| has_shapes) {
            let Some(name) = reference.assigned_to.as_deref() else {
                continue;
            };
            if matches!(
                reference.kind,
                ReferenceKind::Constructor | ReferenceKind::Call
            ) {
                note(
                    name,
                    format!(
                        "{} = {}",
                        reference.enclosing_symbol.as_deref().unwrap_or(""),
                        reference.initializer_shape(&calls).unwrap_or_default()
                    ),
                );
            }
        }

        // One published under its own name is read by whoever imports it alone.
        let renamed = |export: &&ExtractedExport| {
            export.local_name.as_deref() != Some(export.exported_name.as_str())
        };
        for export in ext.exports.iter().filter(renamed) {
            pending.extend(export.local_name.clone());
            pending.insert(export.exported_name.clone());
        }
        let shapes = format!("{:?}", ext.structural_shapes);
        pending.extend(identifiers(&shapes).map(str::to_string));
        pending.extend(
            facts
                .keys()
                .filter(|name| self.is_imported(file, name))
                .cloned(),
        );
        let mut published = Published::new();
        while let Some(name) = pending.pop_first() {
            if published.contains_key(&name) {
                continue;
            }
            let Some(said) = facts.get(&name) else {
                continue;
            };
            for word in said.iter().flat_map(|fact| identifiers(fact)) {
                if !published.contains_key(word) {
                    pending.insert(word.to_string());
                }
            }
            published.insert(name, said.clone());
        }
        published
    }

    /// The re-export chains an edit of the Python file `next` changes, each
    /// with where it now ends (`None` when it ends nowhere), or why the edit
    /// cannot be taken by indexing the edited files alone.
    ///
    /// A Python module publishes every name it imports. A changed hop no file
    /// asks for is in no chain but its own, which ends at the file it names when
    /// that file declares the name. `edited` is every file of the edit, `asked`
    /// what those files now import.
    pub(super) fn python_edit_chains(
        &self,
        prior: &Extraction,
        next: &Extraction,
        edited: &[Extraction],
        asked: &BTreeSet<u64>,
    ) -> Result<Vec<(String, Option<String>)>, &'static str> {
        let file = next.file_path.as_str();
        let hops = |ext: &Extraction| {
            let mut hops = BTreeMap::new();
            self.python_import_hops(ext, &mut hops);
            hops
        };
        let (before, after) = (hops(prior), hops(next));
        let changed: BTreeSet<&String> = before
            .iter()
            .filter(|(key, hop)| after.get(*key) != Some(*hop))
            .chain(
                after
                    .iter()
                    .filter(|(key, hop)| before.get(*key) != Some(*hop)),
            )
            .map(|(key, _)| key)
            .collect();
        let mut chains = Vec::with_capacity(changed.len());
        for key in changed {
            let local = key.rsplit("::").next().unwrap_or(key);
            if self.is_imported(file, STAR_IMPORT)
                || self.is_imported(file, local)
                || asked.contains(&import_key(file, local))
            {
                return Err("a name another file imports is imported from elsewhere");
            }
            let end = match after.get(key) {
                None => None,
                Some((target, name)) => {
                    let edited_target = edited.iter().find(|ext| ext.file_path == *target);
                    let declares = match edited_target {
                        Some(ext) => ext.symbols.iter().any(|sym| sym.name == *name),
                        None => self
                            .file_symbols
                            .get(target)
                            .is_some_and(|names| names.contains(name)),
                    };
                    let end = format!("{target}::{name}");
                    if !declares
                        && (edited_target.is_some() || self.reexport_chains.contains_key(&end))
                    {
                        return Err("a name is imported from a module that imports it");
                    }
                    declares.then_some(end).filter(|end| end != key)
                }
            };
            chains.push((key.clone(), end));
        }
        Ok(chains)
    }

    /// A type name whose standing in the corpus the edit changes: one type of
    /// it is indexed before and not after, or the reverse. Files outside the
    /// edit hold receiver types filed on that condition. An object shape is also
    /// kept or dropped by whether its declared type names any indexed type, so
    /// while there are shapes a JS/TS type that appears or goes counts as well.
    pub(super) fn type_standing_moved(
        &self,
        prior: &[&Extraction],
        next: &[Extraction],
    ) -> Option<String> {
        #[derive(Default)]
        struct Held {
            /// Classes and structs, which a receiver can be typed by.
            nominal: [usize; 2],
            any: [usize; 2],
        }
        let is_nominal = |kind: SymbolKind| matches!(kind, SymbolKind::Class | SymbolKind::Struct);
        let is_type = |kind: SymbolKind| {
            is_nominal(kind) || matches!(kind, SymbolKind::Interface | SymbolKind::Trait)
        };
        let has_shapes = self.has_object_shapes();
        let edited: BTreeSet<&str> = next.iter().map(|ext| ext.file_path.as_str()).collect();
        let mut held: BTreeMap<(LangFamily, &str), Held> = BTreeMap::new();
        let sides = prior
            .iter()
            .map(|ext| (*ext, 0))
            .chain(next.iter().map(|ext| (ext, 1)));
        for (ext, side) in sides {
            let family = LangFamily::from_lang(&ext.language);
            for sym in ext.symbols.iter().filter(|sym| is_type(sym.kind)) {
                let held = held.entry((family, sym.name.as_str())).or_default();
                held.any[side] += 1;
                held.nominal[side] += usize::from(is_nominal(sym.kind));
            }
        }
        held.into_iter()
            .find(|((family, name), held)| {
                if held.nominal[0] == held.nominal[1] && held.any[0] == held.any[1] {
                    return false;
                }
                let mut elsewhere = Held::default();
                for (path, kind, candidate, _) in self
                    .symbol_index
                    .as_untracked()
                    .get(*name)
                    .into_iter()
                    .flatten()
                {
                    if edited.contains(path.as_str()) {
                        continue;
                    }
                    elsewhere.any[0] += usize::from(is_type(*kind));
                    elsewhere.nominal[0] +=
                        usize::from(is_nominal(*kind) && family.admits(*candidate));
                }
                let unique = |side: usize| elsewhere.nominal[0] + held.nominal[side] == 1;
                let exists = |side: usize| elsewhere.any[0] + held.any[side] > 0;
                unique(0) != unique(1) || (has_shapes && exists(0) != exists(1))
            })
            .map(|((_, name), _)| name.to_string())
    }
}
